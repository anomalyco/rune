//! Per-glyph linear gradient shading and bounded RGBA cache for [`El::text_gradient`].
//!
//! Clips a [`Gradient`](crate::Gradient) to each glyph's coverage mask across the text element's
//! full content box (matching CSS `background: linear-gradient(...); background-clip: text`),
//! caching the shaded RGBA [`Pixels`](crate::pixels::Pixels) by relative box placement so scroll
//! translation, opacity animation, and steady frames reuse existing `ImageAtlas` slots with zero
//! re-rasterization and zero shader changes.

use std::hash::{Hash, Hasher};

use super::*;
use crate::Gradient;
use crate::color::srgb_encode;
use crate::gradient::MAX_GRADIENT_STOPS;

/// Maximum cached gradient-shaded glyph RGBA entries per runtime.
#[doc(hidden)] pub const MAX_GRADIENT_GLYPH_ENTRIES: usize = 1024;
/// Maximum cached decoded RGBA pixel bytes across gradient-shaded glyphs (8 MiB).
#[doc(hidden)] pub const MAX_GRADIENT_GLYPH_BYTES: usize = 8 * 1024 * 1024;
/// Unused frames before `rest()` prunes an idle gradient glyph entry (matching `TextQuads`).
const IDLE_PRUNE_FRAMES: u64 = 64;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GradientGlyphKey {
    atlas_clock: u64,
    page: u16,
    ux: u16,
    uy: u16,
    w: u16,
    h: u16,
    lcd: bool,
    srgb: bool,
    rel_x_q: i32,
    rel_y_q: i32,
    box_w_q: u32,
    box_h_q: u32,
    grad_hash: u64,
    gamma_bits: u32,
}

struct CacheEntry {
    pixels: crate::pixels::Pixels,
    bytes: usize,
    last_frame: u64,
}

/// Bounded per-runtime cache of gradient-shaded glyph RGBA buffers (`PaintState::gradient_glyphs`).
#[doc(hidden)] pub struct GradientGlyphCache {
    entries: HashMap<GradientGlyphKey, CacheEntry>,
    bytes: usize,
    frame: u64,
    last_atlas_clock: u64,
    max_entries: usize,
    max_bytes: usize,
    mask_scratch: Vec<u8>,
}

impl GradientGlyphCache {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            entries: HashMap::default(),
            bytes: 0,
            frame: 0,
            last_atlas_clock: 0,
            max_entries: MAX_GRADIENT_GLYPH_ENTRIES,
            max_bytes: MAX_GRADIENT_GLYPH_BYTES,
            mask_scratch: Vec::new(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// Drops every cached shaded glyph image and scratch buffer, freeing their heap storage.
    #[doc(hidden)] pub fn clear(&mut self) {
        self.entries = HashMap::default();
        self.bytes = 0;
        self.mask_scratch = Vec::new();
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        if !self.entries.is_empty() {
            let cutoff = self.frame.saturating_sub(IDLE_PRUNE_FRAMES);
            let mut bytes = self.bytes;
            self.entries.retain(|_, e| {
                let keep = e.last_frame >= cutoff;
                if !keep {
                    bytes = bytes.saturating_sub(e.bytes);
                }
                keep
            });
            self.bytes = bytes;
            crate::runtime::rest::shrink_map(&mut self.entries, 32);
        }
        crate::runtime::rest::shrink_clear(&mut self.mask_scratch, 1024);
    }

    /// Retained heap bytes of the gradient glyph cache map table and mask scratch buffer
    /// (individual `Pixels` RGBA frames lease their own bytes directly on `rune.image.caches`).
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(GradientGlyphKey, CacheEntry)>() + 1)
            .saturating_add(self.mask_scratch.capacity())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_limits(&mut self, max_entries: usize, max_bytes: usize) {
        self.max_entries = max_entries;
        self.max_bytes = max_bytes;
        self.evict_to_fit(0);
    }

    fn evict_to_fit(&mut self, incoming_bytes: usize) {
        while (self.entries.len() > self.max_entries
            || (incoming_bytes > 0 && self.entries.len() >= self.max_entries)
            || self.bytes.saturating_add(incoming_bytes) > self.max_bytes)
            && !self.entries.is_empty()
        {
            let Some((&oldest_key, _)) = self.entries.iter().min_by_key(|(_, e)| e.last_frame) else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn get_or_shade(
        &mut self,
        key: GradientGlyphKey,
        q: &GlyphQuad,
        sampler: &LinearSampler,
        rel_x: f32,
        rel_y: f32,
        gamma: f32,
        text: &TextSystem,
    ) -> Option<crate::pixels::Pixels> {
        if self.last_atlas_clock != key.atlas_clock {
            self.entries.clear();
            self.bytes = 0;
            self.last_atlas_clock = key.atlas_clock;
        }
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_frame = self.frame;
            return Some(entry.pixels.clone());
        }
        let (w, h) = text.copy_glyph_mask(q, &mut self.mask_scratch)?;
        let rgba = sampler.shade_glyph_rgba(&self.mask_scratch, w, h, rel_x, rel_y, gamma);
        let pixel_bytes = rgba.len();
        let pixels = crate::pixels::Pixels::new();
        pixels.set(w, h, rgba);
        if self.max_entries > 0 && pixel_bytes <= self.max_bytes {
            self.evict_to_fit(pixel_bytes);
            if self.entries.len() < self.max_entries && self.bytes.saturating_add(pixel_bytes) <= self.max_bytes {
                self.bytes += pixel_bytes;
                self.entries.insert(key, CacheEntry { pixels: pixels.clone(), bytes: pixel_bytes, last_frame: self.frame });
            }
        }
        Some(pixels)
    }
}

/// Precomputed per-text-piece linear gradient evaluator in `r_origin` device-pixel space.
#[doc(hidden)] pub struct LinearSampler {
    stops: [(f32, [f32; 4]); MAX_GRADIENT_STOPS],
    stop_count: usize,
    grad_hash: u64,
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    cx: f32,
    cy: f32,
    gx: f32,
    gy: f32,
    srgb: bool,
}

impl LinearSampler {
    /// Builds a sampler over `grad_box` (`[x, y, w, h]` in the same coordinate space as `q.rect`).
    #[doc(hidden)] pub fn new(grad: &Gradient, grad_box: [f32; 4], srgb: bool) -> Option<Self> {
        let raw = grad.stops();
        if raw.is_empty() {
            return None;
        }
        let mut stops = [(0.0, [0.0; 4]); MAX_GRADIENT_STOPS];
        let stop_count = raw.len().min(MAX_GRADIENT_STOPS);
        for (dst, &(t, c)) in stops.iter_mut().zip(raw.iter().take(stop_count)) {
            *dst = (t, premul(c, 1.0, srgb));
        }
        let mut h = rune_motion::Fx::default();
        grad.hash(&mut h);
        let grad_hash = h.finish();

        let box_w = grad_box[2].max(1.0);
        let box_h = grad_box[3].max(1.0);
        let (sin, cos) = grad.angle().sin_cos();
        let (dx, dy) = (sin, -cos);
        let span = (dx.abs() * box_w + dy.abs() * box_h).max(1e-3);
        Some(Self {
            stops,
            stop_count,
            grad_hash,
            box_x: grad_box[0],
            box_y: grad_box[1],
            box_w,
            box_h,
            cx: box_w * 0.5,
            cy: box_h * 0.5,
            gx: dx / span,
            gy: dy / span,
            srgb,
        })
    }

    #[inline]
    fn sample_t(&self, t: f32) -> [f32; 4] {
        let stops = &self.stops[..self.stop_count];
        let t = t.clamp(0.0, 1.0);
        if t <= stops[0].0 {
            return stops[0].1;
        }
        for w in stops.windows(2) {
            let (t0, a) = w[0];
            let (t1, b) = w[1];
            if t <= t1 {
                if t1 <= t0 + 1e-6 {
                    return b;
                }
                let u = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
                return std::array::from_fn(|k| a[k] + (b[k] - a[k]) * u);
            }
        }
        stops[self.stop_count - 1].1
    }

    #[inline]
    fn sample_rel(&self, rel_x: f32, rel_y: f32) -> [f32; 4] {
        let t = 0.5 + (rel_x - self.cx) * self.gx + (rel_y - self.cy) * self.gy;
        self.sample_t(t)
    }

    fn shade_glyph_rgba(&self, mask: &[u8], w: u32, h: u32, rel_x: f32, rel_y: f32, gamma: f32) -> Vec<u8> {
        let cov_lut: [f32; 256] = if (gamma - 1.0).abs() < 1e-5 {
            std::array::from_fn(|v| v as f32 / 255.0)
        } else {
            std::array::from_fn(|v| (v as f32 / 255.0).powf(gamma))
        };
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for ly in 0..h {
            let py = rel_y + ly as f32 + 0.5;
            let t_y = 0.5 + (py - self.cy) * self.gy;
            let row = (ly * w) as usize;
            for lx in 0..w {
                let m = mask[row + lx as usize];
                if m == 0 {
                    continue;
                }
                let cov = cov_lut[m as usize];
                let px = rel_x + lx as f32 + 0.5;
                let pm = self.sample_t(t_y + (px - self.cx) * self.gx);
                let pa = pm[3];
                let a = (pa * cov).clamp(0.0, 1.0);
                if a <= 0.0 || pa <= 1e-6 {
                    continue;
                }
                let inv = 1.0 / pa;
                let mut r = (pm[0] * inv).clamp(0.0, 1.0);
                let mut g = (pm[1] * inv).clamp(0.0, 1.0);
                let mut b = (pm[2] * inv).clamp(0.0, 1.0);
                if !self.srgb {
                    r = srgb_encode(r);
                    g = srgb_encode(g);
                    b = srgb_encode(b);
                }
                let dst = (row + lx as usize) * 4;
                rgba[dst] = (r * 255.0).round() as u8;
                rgba[dst + 1] = (g * 255.0).round() as u8;
                rgba[dst + 2] = (b * 255.0).round() as u8;
                rgba[dst + 3] = (a * 255.0).round() as u8;
            }
        }
        rgba
    }
}

/// Shades `q` with `sampler` (reusing `cache` across frames) and emits a `KIND_IMAGE` instance
/// carrying `alpha` (element opacity × reveal fade).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn emit_gradient_glyph(
    q: &GlyphQuad,
    sampler: &LinearSampler,
    alpha: f32,
    clip: [f32; 4],
    fade: [f32; 4],
    text: &TextSystem,
    cache: &mut GradientGlyphCache,
    images: &mut crate::pixels::ImageAtlas,
) -> Option<Instance> {
    if alpha <= 0.0 || q.rect[2] <= 0.0 || q.rect[3] <= 0.0 {
        return None;
    }
    let rel_x = q.rect[0] - sampler.box_x;
    let rel_y = q.rect[1] - sampler.box_y;
    let center_fill = sampler.sample_rel(rel_x + q.rect[2] * 0.5, rel_y + q.rect[3] * 0.5);
    let gamma = text.coverage_exponent(center_fill);
    let [ux, uy] = q.atlas_uv();
    let quant = |v: f32| (v * 16.0).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    let key = GradientGlyphKey {
        atlas_clock: text.atlas.clock(),
        page: q.atlas_page() as u16,
        ux: ux.max(0.0) as u16,
        uy: uy.max(0.0) as u16,
        w: q.rect[2].round().max(0.0) as u16,
        h: q.rect[3].round().max(0.0) as u16,
        lcd: q.lcd,
        srgb: sampler.srgb,
        rel_x_q: quant(rel_x),
        rel_y_q: quant(rel_y),
        box_w_q: (sampler.box_w * 16.0).round().max(1.0) as u32,
        box_h_q: (sampler.box_h * 16.0).round().max(1.0) as u32,
        grad_hash: sampler.grad_hash,
        gamma_bits: gamma.to_bits(),
    };
    let pixels = cache.get_or_shade(key, q, sampler, rel_x, rel_y, gamma, text)?;
    let image = images.place(&pixels, [q.rect[2], q.rect[3]])?;
    Some(Instance {
        rect: q.rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, alpha],
        border: [0.0; 4],
        params: [image.page as f32, KIND_IMAGE, crate::runtime::paint::helpers::placed_image_flags(&image) as f32, 1.0],
        uv: image.rect.map(|v| v as f32),
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    })
}
