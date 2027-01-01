//! Stroke anti-aliasing helpers: curved round-join detection, sub-pixel boundary sliver routing
//! onto the cached `rune-svg::aaa` coverage mask, and a translation-invariant stroke-mask cache
//! keyed on unquantized `points[0]`-relative coordinates so strokes moving by arbitrary sub-pixel
//! steps (e.g. `0.27 px/frame`) skip triangulation, contour expansion, rasterization, and uploads.

use std::cell::RefCell;

use crate::pixels::{ImageAtlas, Pixels};
use crate::render::Instance;
use crate::shape::{FillRule, LineCap, LineJoin, StrokeStyle};

use super::super::{ShapeCtx, mask};

const MAX_STROKE_MASK_ENTRIES: usize = 64;
const MAX_STROKE_MASK_PTS: usize = 2048;
/// Matches `mask::MAX_MASK_CACHE_BYTES`; `Pixels` buffers are `Arc`-shared with `PATH_MASK_CACHE`.
const MAX_STROKE_MASK_BYTES: usize = 32 * 1024 * 1024;
const MAX_STROKE_MASK_ENTRY_BYTES: usize = (mask::MAX_MASK_PIXELS as usize) * 4;
const STALE_FRAMES: u64 = 16;
const TRIM_STALE_FRAMES: u64 = 4;
/// Tolerance (device px) on unquantized `points[0]`-relative coordinates: absorbs `f32` translation
/// ULP drift and avoids rounding-boundary flips while rejecting real rotation, scale, or morphing.
const REL_TOL_PX: f32 = 1e-2;

struct StrokeMaskEntry {
    closed: bool,
    width_bits: u32,
    cap: LineCap,
    join: LineJoin,
    miter_bits: u32,
    dash_offset_bits: u32,
    dash_array: Vec<f32>,
    /// Unquantized `[(p[0] - p0[0]) * k[0], (p[1] - p0[1]) * k[1]]`.
    rel_pts: Vec<[f32; 2]>,
    /// Mask top-left offset relative to `origin + p0 * k` (device px).
    off: [f64; 2],
    mw: u32,
    mh: u32,
    pixels: Pixels,
    bytes: usize,
    last_frame: u64,
}

impl StrokeMaskEntry {
    fn matches(&self, points: &[[f32; 2]], k: [f32; 2], closed: bool, width_bits: u32, style: &StrokeStyle) -> bool {
        if self.closed != closed
            || self.width_bits != width_bits
            || self.cap != style.cap()
            || self.join != style.join()
            || self.miter_bits != style.miter_limit().to_bits()
            || self.dash_offset_bits != style.dash_offset().to_bits()
            || self.rel_pts.len() != points.len()
            || self.dash_array.len() != style.dash_array().len()
        {
            return false;
        }
        if self.dash_array.iter().zip(style.dash_array()).any(|(a, b)| a.to_bits() != b.to_bits()) {
            return false;
        }
        let p0 = points[0];
        let (kx, ky) = (k[0], k[1]);
        self.rel_pts.iter().zip(points).all(|(&[rx, ry], &[px, py])| {
            let dx = (px - p0[0]) * kx;
            let dy = (py - p0[1]) * ky;
            (dx - rx).abs() <= REL_TOL_PX && (dy - ry).abs() <= REL_TOL_PX
        })
    }
}

#[derive(Default)]
struct StrokeMaskCache {
    entries: Vec<StrokeMaskEntry>,
    bytes: usize,
    frame: u64,
}

impl StrokeMaskCache {
    fn prune(&mut self, max_age: u64) {
        if self.entries.is_empty() {
            return;
        }
        let cutoff = self.frame.saturating_sub(max_age);
        let mut bytes = self.bytes;
        self.entries.retain(|e| {
            let keep = e.last_frame >= cutoff;
            if !keep {
                bytes = bytes.saturating_sub(e.bytes);
            }
            keep
        });
        self.bytes = bytes;
    }

    fn insert(&mut self, entry: StrokeMaskEntry) {
        if entry.bytes > MAX_STROKE_MASK_ENTRY_BYTES {
            return;
        }
        while (self.entries.len() >= MAX_STROKE_MASK_ENTRIES
            || self.bytes.saturating_add(entry.bytes) > MAX_STROKE_MASK_BYTES)
            && !self.entries.is_empty()
        {
            let Some((idx, _)) = self.entries.iter().enumerate().min_by_key(|(_, e)| e.last_frame) else {
                break;
            };
            let removed = self.entries.swap_remove(idx);
            self.bytes = self.bytes.saturating_sub(removed.bytes);
        }
        self.bytes = self.bytes.saturating_add(entry.bytes);
        self.entries.push(entry);
    }

    fn clear(&mut self) {
        self.entries = Vec::new();
        self.bytes = 0;
    }
}

rune_core::tls::thread_local! {
    static STROKE_MASK_CACHE: RefCell<StrokeMaskCache> = RefCell::new(StrokeMaskCache::default());
}

#[inline]
pub(super) fn begin_frame() {
    STROKE_MASK_CACHE.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.frame = m.frame.wrapping_add(1);
        }
    });
}

#[inline]
pub(super) fn end_frame() {
    STROKE_MASK_CACHE.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.prune(STALE_FRAMES);
        }
    });
}

pub(super) fn trim_unused() {
    STROKE_MASK_CACHE.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.prune(TRIM_STALE_FRAMES);
            if m.entries.is_empty() && m.entries.capacity() > 0 {
                m.entries = Vec::new();
            }
        }
    });
}

pub(super) fn clear() {
    STROKE_MASK_CACHE.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.clear();
        }
    });
}

/// Fast-path lookup in `STROKE_MASK_CACHE` before any stroke quantization, expansion, or
/// triangulation. Returns `true` when the stroke was emitted directly from its cached AAA mask.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_cached_stroke_mask(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width_px: f32,
    dev_style: &StrokeStyle,
    eff_fill: [f32; 4],
    mctx: &ShapeCtx,
    images: &mut ImageAtlas,
) -> bool {
    if mctx.turn_sc.is_some() || points.len() < 2 || points.len() > MAX_STROKE_MASK_PTS {
        return false;
    }
    let width_bits = width_px.to_bits();
    let hit = STROKE_MASK_CACHE.with(|c| {
        let mut cache = c.try_borrow_mut().ok()?;
        let frame = cache.frame;
        let entry = cache
            .entries
            .iter_mut()
            .find(|e| e.matches(points, mctx.k, closed, width_bits, dev_style))?;
        entry.last_frame = frame;
        Some((entry.pixels.clone(), entry.off, entry.mw, entry.mh))
    });
    let Some((pixels, off, mw, mh)) = hit else {
        return false;
    };
    let p0 = points[0];
    let ox = f64::from(mctx.origin[0]) + f64::from(p0[0]) * f64::from(mctx.k[0]) + off[0];
    let oy = f64::from(mctx.origin[1]) + f64::from(p0[1]) * f64::from(mctx.k[1]) + off[1];
    if !(ox.is_finite() && oy.is_finite()) {
        return false;
    }
    mask::emit_mask_quad(out, &pixels, ox, oy, mw, mh, true, eff_fill, mctx, images)
}

/// Returns `true` when a multi-segment opaque round-join polyline looks like a flattened curve
/// (at least 4 segments with a shallow bend or short segment) whose per-segment `KIND_SEGMENT`
/// AA fringes would visibly double-blend at joints.
pub(in super::super) fn has_curved_round_joints(points: &[[f32; 2]], closed: bool, k: [f32; 2]) -> bool {
    let n = points.len();
    let count = if closed { n } else { n.saturating_sub(1) };
    if count < 4 {
        return false;
    }
    let joints = if closed { n } else { n - 2 };
    for i in 0..joints {
        let p0 = points[i];
        let p1 = points[(i + 1) % n];
        let p2 = points[(i + 2) % n];
        let (ax, ay) = ((p1[0] - p0[0]) * k[0], (p1[1] - p0[1]) * k[1]);
        let (bx, by) = ((p2[0] - p1[0]) * k[0], (p2[1] - p1[1]) * k[1]);
        let (la, lb) = (ax.hypot(ay), bx.hypot(by));
        if !(la.is_finite() && lb.is_finite() && la > 1e-4 && lb > 1e-4) {
            continue;
        }
        if la < 8.0 || lb < 8.0 {
            return true;
        }
        let cos_t = (ax * bx + ay * by) / (la * lb);
        if cos_t > 0.5 && cos_t < 0.999_95 {
            return true;
        }
    }
    false
}

/// Returns `true` when an expanded stroke mesh (already in origin-relative device pixels) has a
/// sub-pixel boundary sliver triangle whose hard interior edge would clip the 1 px AA ramp.
#[inline]
pub(super) fn has_stroke_aa_sliver(verts: &[[f32; 2]], tris: &[([usize; 3], u32)]) -> bool {
    mask::has_aa_sliver_triangle(verts, tris, [1.0, 1.0])
}

/// Rasterizes a stroke's `NonZero` contours directly into the cached AAA mask (without
/// triangulating), using unquantized `points[0]`-relative coordinates when upright so the mask
/// can be cached in `STROKE_MASK_CACHE` across arbitrary sub-pixel translations.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_stroke_mask_direct(
    out: &mut Vec<Instance>,
    raw_points: &[[f32; 2]],
    local_px: &[[f32; 2]],
    closed: bool,
    width_px: f32,
    dev_style: &StrokeStyle,
    eff_fill: [f32; 4],
    mctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
) -> bool {
    let Some(images) = images else {
        return false;
    };
    if mctx.turn_sc.is_none() && (2..=MAX_STROKE_MASK_PTS).contains(&raw_points.len()) {
        let p0 = raw_points[0];
        let (kx, ky) = (mctx.k[0], mctx.k[1]);
        let rel_pts: Vec<[f32; 2]> = raw_points
            .iter()
            .map(|&[px, py]| [(px - p0[0]) * kx, (py - p0[1]) * ky])
            .collect();
        let contours = crate::shape::expand_stroke_contours(&rel_pts, closed, width_px, dev_style);
        if contours.is_empty() {
            return false;
        }
        let base_x = f64::from(mctx.origin[0]) + f64::from(p0[0]) * f64::from(kx);
        let base_y = f64::from(mctx.origin[1]) + f64::from(p0[1]) * f64::from(ky);
        let dev_ctx = ShapeCtx {
            origin: [base_x as f32, base_y as f32],
            k: [1.0, 1.0],
            quantize: false,
            ..*mctx
        };
        let (handled, captured) = mask::try_push_fill_mask_forced_capture(
            out, &contours, FillRule::NonZero, eff_fill, &dev_ctx, Some(images),
        );
        if let Some(cap) = captured {
            let bytes = (cap.mw as usize).saturating_mul(cap.mh as usize).saturating_mul(4);
            STROKE_MASK_CACHE.with(|c| {
                if let Ok(mut cache) = c.try_borrow_mut() {
                    let frame = cache.frame;
                    cache.insert(StrokeMaskEntry {
                        closed,
                        width_bits: width_px.to_bits(),
                        cap: dev_style.cap(),
                        join: dev_style.join(),
                        miter_bits: dev_style.miter_limit().to_bits(),
                        dash_offset_bits: dev_style.dash_offset().to_bits(),
                        dash_array: dev_style.dash_array().to_vec(),
                        rel_pts,
                        off: [cap.ox - f64::from(dev_ctx.origin[0]), cap.oy - f64::from(dev_ctx.origin[1])],
                        mw: cap.mw,
                        mh: cap.mh,
                        pixels: cap.pixels,
                        bytes,
                        last_frame: frame,
                    });
                }
            });
        }
        return handled;
    }
    let contours = crate::shape::expand_stroke_contours(local_px, closed, width_px, dev_style);
    if contours.is_empty() {
        return false;
    }
    let dev_ctx = ShapeCtx { k: [1.0, 1.0], quantize: false, ..*mctx };
    mask::try_push_fill_mask_forced_capture(out, &contours, FillRule::NonZero, eff_fill, &dev_ctx, Some(images)).0
}

/// Attempts to rasterize an expanded stroke's `NonZero` contours through the cached AAA mask when
/// its triangulated mesh contains a sub-pixel boundary sliver.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_stroke_sliver_mask(
    out: &mut Vec<Instance>,
    raw_points: &[[f32; 2]],
    local_px: &[[f32; 2]],
    closed: bool,
    width_px: f32,
    dev_style: &StrokeStyle,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    eff_fill: [f32; 4],
    mctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
    needs_images: &mut bool,
) -> bool {
    if !has_stroke_aa_sliver(verts, tris) {
        return false;
    }
    if images.is_none() {
        *needs_images = true;
        return false;
    }
    try_push_stroke_mask_direct(out, raw_points, local_px, closed, width_px, dev_style, eff_fill, mctx, images)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn push_expanded_shape_stroke(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    fill: [f32; 4],
    ctx: &ShapeCtx,
    images: Option<&mut ImageAtlas>,
    needs_images: &mut bool,
) -> bool {
    super::push_expanded_stroke_inner(
        out, points, closed, width, style, ctx.origin, ctx.k, ctx.stroke_k_px,
        ctx.quantize, ctx.turn_sc, fill, ctx.clip, ctx.cull_clip, ctx.fade,
        Some(ctx), images, needs_images,
    )
}