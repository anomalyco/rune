//! Cached embedded raster image emission (`Op::Image`) inside `push_shape`.
//!
//! Decodes shared `Arc<[u8]>` image payloads (such as Lottie `ty: 2` picture layers) once into
//! straight-alpha [`Pixels`] keyed by `Weak<[u8]>` allocation identity, places them in
//! [`ImageAtlas`], and emits either a direct `KIND_IMAGE` quad (axis-aligned positive scale) or
//! an affine-transformed `KIND_LAYER` wrapping the upright `KIND_IMAGE` quad.

use std::cell::RefCell;
use std::sync::{Arc, Weak};

use crate::pixels::{ImageAtlas, Pixels};
use crate::render::{Instance, KIND_IMAGE, LayerSpec, NO_CLIP, pack_fade};
use crate::runtime::paint::helpers::placed_image_flags;
use crate::shape::ImageOp;

use super::ShapeCtx;

const MAX_IMAGE_SIDE: u32 = 4096;
const MAX_IMAGE_PIXELS: u64 = 4 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 32;
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_CACHE_ENTRY_BYTES: usize = MAX_CACHE_BYTES / 2;
const STALE_FRAMES: u64 = 32;
const TRIM_STALE_FRAMES: u64 = 8;

struct CachedImage {
    src: Weak<[u8]>,
    pixels: Option<Pixels>,
    dims: [u32; 2],
    bytes: usize,
    last_frame: u64,
}

#[derive(Default)]
struct ShapeImageCache {
    entries: Vec<CachedImage>,
    bytes: usize,
    frame: u64,
}

impl ShapeImageCache {
    #[inline]
    fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    fn prune(&mut self, max_age: u64) {
        if self.entries.is_empty() {
            return;
        }
        let cutoff = self.frame.saturating_sub(max_age);
        let mut bytes = self.bytes;
        self.entries.retain(|e| {
            let keep = e.last_frame >= cutoff && e.src.strong_count() > 0;
            if !keep {
                bytes = bytes.saturating_sub(e.bytes);
            }
            keep
        });
        self.bytes = bytes;
    }

    fn get(&mut self, src: &Arc<[u8]>) -> Option<(Option<Pixels>, [u32; 2])> {
        let ptr = Arc::as_ptr(src);
        for e in &mut self.entries {
            if std::ptr::eq(e.src.as_ptr(), ptr) && e.src.strong_count() > 0 {
                e.last_frame = self.frame;
                return Some((e.pixels.clone(), e.dims));
            }
        }
        None
    }

    fn insert(&mut self, src: &Arc<[u8]>, pixels: Option<Pixels>, dims: [u32; 2], entry_bytes: usize) {
        if entry_bytes > MAX_CACHE_ENTRY_BYTES {
            return;
        }
        self.prune(STALE_FRAMES);
        while (self.entries.len() >= MAX_CACHE_ENTRIES
            || self.bytes.saturating_add(entry_bytes) > MAX_CACHE_BYTES)
            && !self.entries.is_empty()
        {
            if let Some((idx, _)) = self.entries.iter().enumerate().min_by_key(|(_, e)| e.last_frame) {
                let removed = self.entries.swap_remove(idx);
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            } else {
                break;
            }
        }
        self.bytes = self.bytes.saturating_add(entry_bytes);
        self.entries.push(CachedImage {
            src: Arc::downgrade(src),
            pixels,
            dims,
            bytes: entry_bytes,
            last_frame: self.frame,
        });
    }

    fn clear(&mut self) {
        self.entries = Vec::new();
        self.bytes = 0;
    }
}

rune_core::tls::thread_local! {
    static SHAPE_IMAGE_CACHE: RefCell<ShapeImageCache> = RefCell::new(ShapeImageCache::default());
}

#[inline]
pub(super) fn begin_image_frame() {
    SHAPE_IMAGE_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.begin_frame();
        }
    });
}

#[inline]
pub(super) fn end_image_frame() {
    SHAPE_IMAGE_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.prune(STALE_FRAMES);
        }
    });
}

pub(super) fn trim_image_cache() {
    SHAPE_IMAGE_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.prune(TRIM_STALE_FRAMES);
            if cache.entries.is_empty() && cache.entries.capacity() > 0 {
                cache.entries = Vec::new();
            }
        }
    });
}

pub(super) fn clear_image_cache() {
    SHAPE_IMAGE_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.clear();
        }
    });
}

fn resolve_pixels(src: &Arc<[u8]>) -> Option<(Pixels, [u32; 2])> {
    if let Some((hit, dims)) = SHAPE_IMAGE_CACHE.with(|c| c.try_borrow_mut().ok().and_then(|mut m| m.get(src))) {
        return hit.map(|p| (p, dims));
    }
    let decoded = rune_image::decode_embedded_raster_rgba(src, MAX_IMAGE_SIDE, MAX_IMAGE_PIXELS);
    let (pixels, dims, bytes) = match decoded {
        Some((w, h, rgba)) => {
            let len = rgba.len();
            (Some(Pixels::from_rgba(w, h, rgba)), [w, h], len)
        }
        None => (None, [0, 0], 0),
    };
    SHAPE_IMAGE_CACHE.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.insert(src, pixels.clone(), dims, bytes);
        }
    });
    pixels.map(|p| (p, dims))
}

/// Emits an embedded raster image (`Op::Image`) into `out`.
#[cold]
#[inline(never)]
pub(super) fn push_shape_image(
    out: &mut Vec<Instance>,
    op: &ImageOp,
    ctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
    needs_images: &mut bool,
) {
    let eff_a = if op.opacity.is_finite() { (op.opacity.clamp(0.0, 1.0) * ctx.opacity).clamp(0.0, 1.0) } else { 0.0 };
    if eff_a <= 0.0005 || op.bytes.is_empty() || !op.transform.iter().all(|v| v.is_finite()) {
        return;
    }
    let Some(images) = images else {
        *needs_images = true;
        return;
    };
    let Some((pixels, [pw, ph])) = resolve_pixels(&op.bytes) else {
        return;
    };
    let lw = if op.size[0].is_finite() && op.size[0] > 0.0 { op.size[0] } else { pw as f32 };
    let lh = if op.size[1].is_finite() && op.size[1] > 0.0 { op.size[1] } else { ph as f32 };
    if !(lw > 0.0 && lh > 0.0) {
        return;
    }

    // Compose column-major local->shape affine with shape->device (origin, k, direct_turn).
    let [la, lb, lc, ld, ltx, lty] = op.transform;
    let mut a = la * ctx.k[0];
    let mut b = lb * ctx.k[1];
    let mut c = lc * ctx.k[0];
    let mut d = ld * ctx.k[1];
    let mut tx = ctx.origin[0] + ltx * ctx.k[0];
    let mut ty = ctx.origin[1] + lty * ctx.k[1];
    if let Some((sin, cos, pivot)) = ctx.turn_sc {
        let (na, nb) = (cos * a - sin * b, sin * a + cos * b);
        let (nc, nd) = (cos * c - sin * d, sin * c + cos * d);
        let (dx, dy) = (tx - pivot[0], ty - pivot[1]);
        (a, b, c, d) = (na, nb, nc, nd);
        tx = pivot[0] + cos * dx - sin * dy;
        ty = pivot[1] + sin * dx + cos * dy;
    }
    if ![a, b, c, d, tx, ty].iter().all(|v| v.is_finite()) {
        return;
    }
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() <= 1e-8 {
        return;
    }

    let sx = a.hypot(b) * lw;
    let sy = c.hypot(d) * lh;
    if !(sx > 0.01 && sy > 0.01) {
        return;
    }
    rune_core::render_used::mark_image_upload();
    let Some(placed) = images.place(&pixels, [sx.min(pw as f32).max(1.0), sy.min(ph as f32).max(1.0)]) else {
        return;
    };
    let flags = placed_image_flags(&placed);
    let uv = placed.rect.map(|v| v as f32);

    if b.abs() <= 1e-5 && c.abs() <= 1e-5 && a > 0.0 && d > 0.0 {
        let (bw, bh) = (lw * a, lh * d);
        if bw > 0.0 && bh > 0.0 && bw.is_finite() && bh.is_finite() {
            out.push(Instance {
                rect: [tx, ty, bw, bh],
                radii: [0.0; 4],
                fill: [0.0, 0.0, 0.0, eff_a],
                border: [0.0; 4],
                params: [placed.page as f32, KIND_IMAGE, flags as f32, 1.0],
                uv,
                clip: ctx.clip,
                fade: pack_fade(ctx.fade, ctx.clip, ctx.clip),
            });
        }
        return;
    }

    // General affine (rotation, skew, flip, or 3D orthographic turn): draw upright into an
    // offscreen layer sized to the placed texels (capped to MAX_IMAGE_SIDE) and attach the
    // row-major device-pixel affine `[a', c', b', d', tx, ty]`.
    let tw = sx.ceil().clamp(1.0, (pw as f32).min(MAX_IMAGE_SIDE as f32).max(1.0));
    let th = sy.ceil().clamp(1.0, (ph as f32).min(MAX_IMAGE_SIDE as f32).max(1.0));
    let (ux, uy) = (lw / tw, lh / th);
    let row_major = [a * ux, c * uy, b * ux, d * uy, tx, ty];
    if !row_major.iter().all(|v| v.is_finite()) {
        return;
    }
    // Affine layers require LAYER_SHADER_EFFECTS_HOOK, not just layer isolation.
    rune_core::render_used::mark_layer_effects();
    let mut marker = Instance::begin_layer(
        [0.0, 0.0, tw, th],
        ctx.clip,
        LayerSpec { opacity: eff_a, ..Default::default() },
    )
    .affine(row_major);
    marker.fade = pack_fade(ctx.fade, ctx.clip, ctx.clip);
    out.push(marker);
    out.push(Instance {
        rect: [0.0, 0.0, tw, th],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [placed.page as f32, KIND_IMAGE, flags as f32, 1.0],
        uv,
        clip: NO_CLIP,
        fade: [0; 4],
    });
    out.push(Instance::end_layer());
}