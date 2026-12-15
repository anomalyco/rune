//! CPU effect slot surface, backdrop snapshot scratch, barrier batch execution, and isolated
//! effect-layer pre-rendering for `El::effect` / `El::effect_backdrop(true)` slots.

use super::bin::{Bins, Show, TILE_H, TILE_W};
use super::blend;
use super::raster::{self, Exec, RunScratch};
use super::shade::{self, Clip};
use super::{Scene, Target};
use crate::render::{BlendMode, Instance, Kind, effect_mark};

/// Pixel memory layout of [`CpuBackdrop`] and [`CpuEffectTarget`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CpuPixelFormat {
    /// Premultiplied sRGB B, G, R, A bytes (`4` bytes per pixel), matching `Bgra8Unorm`.
    Bgra8Premul,
}

/// Immutable snapshot of target pixels painted below an `El::effect_backdrop(true)` slot.
///
/// Present on [`CpuEffectSite::backdrop`] **only** when the slot opts into
/// `El::effect_backdrop(true)` (`instance.params[0] != 0.0`). For bounded slots
/// (`El::effect_backdrop_bounded(true)` or `El::effect_backdrop_rect`), `rect()` matches
/// `site.scissor` so hooks can never read stale uncopied texels outside the bounded region.
#[derive(Clone, Copy, Debug)]
pub struct CpuBackdrop<'a> {
    pixels: &'a [u8],
    rect: [u32; 4],
    stride: usize,
    format: CpuPixelFormat,
}

impl<'a> CpuBackdrop<'a> {
    #[inline]
    pub(super) fn new(pixels: &'a [u8], rect: [u32; 4], stride: usize) -> Self {
        Self {
            pixels,
            rect,
            stride,
            format: CpuPixelFormat::Bgra8Premul,
        }
    }

    /// Pixel format of this backdrop snapshot.
    #[inline]
    pub const fn format(&self) -> CpuPixelFormat {
        self.format
    }

    /// Target-local `[x, y, width, height]` region covered by this snapshot.
    #[inline]
    pub const fn rect(&self) -> [u32; 4] {
        self.rect
    }

    /// Width of the snapshot in pixels.
    #[inline]
    pub const fn width(&self) -> u32 {
        self.rect[2]
    }

    /// Height of the snapshot in pixels.
    #[inline]
    pub const fn height(&self) -> u32 {
        self.rect[3]
    }

    /// Distance in bytes from one snapshot row to the next.
    #[inline]
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Raw tightly- or stride-packed snapshot bytes starting at `(rect[0], rect[1])`.
    #[inline]
    pub const fn pixels(&self) -> &'a [u8] {
        self.pixels
    }

    /// Target-local row `y` sliced to `rect[0]..rect[0] + rect[2]` (`width * 4` bytes), or `None`
    /// if `y` lies outside `rect`.
    #[inline]
    pub fn row(&self, y: u32) -> Option<&'a [u8]> {
        let [_, ry, rw, rh] = self.rect;
        if rw == 0 || rh == 0 || y < ry || y >= ry + rh {
            return None;
        }
        let off = (y - ry) as usize * self.stride;
        let len = rw as usize * 4;
        self.pixels.get(off..off + len)
    }

    /// Reads premultiplied `[b, g, r, a]` bytes at target-local `(x, y)`, or `None` outside `rect`.
    #[inline]
    pub fn get_bgra(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let [rx, ry, rw, rh] = self.rect;
        if x < rx || x >= rx + rw || y < ry || y >= ry + rh {
            return None;
        }
        let off = (y - ry) as usize * self.stride + (x - rx) as usize * 4;
        let p = self.pixels.get(off..off + 4)?;
        Some([p[0], p[1], p[2], p[3]])
    }

    /// Reads premultiplied `[r, g, b, a]` in `0.0..=1.0` at target-local `(x, y)`, or `None`
    /// outside `rect`.
    #[inline]
    pub fn get_premul_rgba(&self, x: u32, y: u32) -> Option<[f32; 4]> {
        let [b, g, r, a] = self.get_bgra(x, y)?;
        Some([
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            a as f32 / 255.0,
        ])
    }

    /// Reads premultiplied `[b, g, r, a]` clamping `(x, y)` to `rect` edges (`[0; 4]` if empty).
    #[inline]
    pub fn sample_bgra_clamped(&self, x: i32, y: i32) -> [u8; 4] {
        let [rx, ry, rw, rh] = self.rect;
        if rw == 0 || rh == 0 {
            return [0; 4];
        }
        let cx = x.clamp(rx as i32, (rx + rw - 1) as i32) as u32;
        let cy = y.clamp(ry as i32, (ry + rh - 1) as i32) as u32;
        self.get_bgra(cx, cy).unwrap_or([0; 4])
    }

    /// Reads premultiplied `[r, g, b, a]` in `0.0..=1.0` clamping `(x, y)` to `rect` edges.
    #[inline]
    pub fn sample_premul_rgba_clamped(&self, x: i32, y: i32) -> [f32; 4] {
        let [b, g, r, a] = self.sample_bgra_clamped(x, y);
        [
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            a as f32 / 255.0,
        ]
    }
}

/// Mutable destination view for a CPU effect slot, strictly clamped to `scissor` even when the
/// underlying target's `stride` exceeds `scissor[2] * 4`.
pub struct CpuEffectTarget<'a> {
    pixels: &'a mut [u8],
    scissor: [u32; 4],
    stride: usize,
    format: CpuPixelFormat,
}

impl<'a> CpuEffectTarget<'a> {
    pub(crate) fn new(pixels: &'a mut [u8], stride: usize, scissor: [u32; 4]) -> Self {
        let [sx, sy, sw, sh] = scissor;
        if sw == 0 || sh == 0 {
            return Self {
                pixels: &mut [],
                scissor: [sx, sy, 0, 0],
                stride,
                format: CpuPixelFormat::Bgra8Premul,
            };
        }
        let row_bytes = (sw as usize).saturating_mul(4);
        let start = (sy as usize)
            .saturating_mul(stride)
            .saturating_add((sx as usize).saturating_mul(4));
        let span = (sh as usize - 1)
            .saturating_mul(stride)
            .saturating_add(row_bytes);
        let slice = match start.checked_add(span) {
            Some(end) if end <= pixels.len() && stride >= row_bytes => &mut pixels[start..end],
            _ => {
                return Self {
                    pixels: &mut [],
                    scissor: [sx, sy, 0, 0],
                    stride,
                    format: CpuPixelFormat::Bgra8Premul,
                };
            }
        };
        Self {
            pixels: slice,
            scissor,
            stride,
            format: CpuPixelFormat::Bgra8Premul,
        }
    }

    /// Pixel format of this destination buffer.
    #[inline]
    pub const fn format(&self) -> CpuPixelFormat {
        self.format
    }

    /// Clamped target-local scissor `[x, y, width, height]`.
    #[inline]
    pub const fn scissor(&self) -> [u32; 4] {
        self.scissor
    }

    /// Row stride in bytes of the backing buffer (`>= scissor[2] * 4`).
    #[inline]
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Mutable row slice for target-local `y`, strictly limited to columns
    /// `scissor[0]..scissor[0] + scissor[2]` (`scissor[2] * 4` bytes), or `None` outside `scissor`.
    #[inline]
    pub fn row_mut(&mut self, y: u32) -> Option<&mut [u8]> {
        let [_, sy, sw, sh] = self.scissor;
        if sw == 0 || sh == 0 || y < sy || y >= sy + sh {
            return None;
        }
        let off = (y - sy) as usize * self.stride;
        let len = sw as usize * 4;
        self.pixels.get_mut(off..off + len)
    }

    /// Reads current destination `[b, g, r, a]` at target-local `(x, y)`, or `None` outside `scissor`.
    #[inline]
    pub fn get_bgra(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let [sx, sy, sw, sh] = self.scissor;
        if x < sx || x >= sx + sw || y < sy || y >= sy + sh {
            return None;
        }
        let off = (y - sy) as usize * self.stride + (x - sx) as usize * 4;
        let p = self.pixels.get(off..off + 4)?;
        Some([p[0], p[1], p[2], p[3]])
    }

    /// Overwrites destination pixel `(x, y)` with premultiplied `[b, g, r, a]`, returning `false`
    /// without writing when `(x, y)` lies outside `scissor`.
    #[inline]
    pub fn write_bgra(&mut self, x: u32, y: u32, bgra: [u8; 4]) -> bool {
        let [sx, sy, sw, sh] = self.scissor;
        if x < sx || x >= sx + sw || y < sy || y >= sy + sh {
            return false;
        }
        let off = (y - sy) as usize * self.stride + (x - sx) as usize * 4;
        if let Some(dst) = self.pixels.get_mut(off..off + 4) {
            dst.copy_from_slice(&bgra);
            true
        } else {
            false
        }
    }

    /// Overwrites destination pixel `(x, y)` with premultiplied `[r, g, b, a]` in `0.0..=1.0`,
    /// rounded ties-to-even (`blend::q` / `MAGIC`) to premultiplied `Bgra8`.
    #[inline]
    pub fn write_premul_rgba(&mut self, x: u32, y: u32, rgba: [f32; 4]) -> bool {
        self.write_bgra(x, y, blend::opaque(rgba))
    }

    /// Blends premultiplied `[r, g, b, a]` in `0.0..=1.0` source-over into destination pixel
    /// `(x, y)` using GPU-matching `Bgra8Unorm` premultiplied source-over math.
    #[inline]
    pub fn blend_over_rgba(&mut self, x: u32, y: u32, rgba: [f32; 4]) -> bool {
        let [sx, sy, sw, sh] = self.scissor;
        if x < sx || x >= sx + sw || y < sy || y >= sy + sh {
            return false;
        }
        let off = (y - sy) as usize * self.stride + (x - sx) as usize * 4;
        if let Some(dst) = self.pixels.get_mut(off..off + 4) {
            blend::over_rgba(dst, rgba);
            true
        } else {
            false
        }
    }

    /// Blends premultiplied `[r, g, b, a]` in `0.0..=1.0` into destination pixel `(x, y)` using
    /// W3C [`BlendMode`] math, strictly clamped to `scissor`.
    #[inline]
    pub fn blend_mode_rgba(&mut self, x: u32, y: u32, rgba: [f32; 4], mode: BlendMode) -> bool {
        let [sx, sy, sw, sh] = self.scissor;
        if x < sx || x >= sx + sw || y < sy || y >= sy + sh {
            return false;
        }
        let off = (y - sy) as usize * self.stride + (x - sx) as usize * 4;
        if let Some(dst) = self.pixels.get_mut(off..off + 4) {
            blend::blend_rgba(dst, rgba, mode);
            true
        } else {
            false
        }
    }
}

/// CPU-side counterpart to [`crate::render::EffectSite`], handed to a [`CpuEffectHook`] at each
/// visible `El::effect` slot in painter order with disjoint `backdrop` and `target` views.
pub struct CpuEffectSite<'a> {
    pub index: u32,
    pub instance: &'a Instance,
    pub mark: u32,
    pub data: [f32; 4],
    pub scale: f32,
    pub opacity: f32,
    pub slant: f32,
    pub format: CpuPixelFormat,
    pub origin: [f32; 2],
    pub size: [u32; 2],
    pub scissor: [u32; 4],
    pub in_layer: bool,
    pub srgb_blend: bool,
    pub fade_stops: [f32; 2],
    pub backdrop: Option<CpuBackdrop<'a>>,
    pub target: CpuEffectTarget<'a>,
}

impl CpuEffectSite<'_> {
    /// Evaluates Rune's rounded/faded ancestor clip alpha at window device-pixel coordinate `p`
    /// (`[origin[0] + x as f32 + 0.5, origin[1] + y as f32 + 0.5]`).
    #[inline]
    pub fn clip_alpha(&self, p: [f32; 2]) -> f32 {
        Clip::of_stops(self.instance, self.fade_stops).alpha(p)
    }

    /// Evaluates the slot's rounded/slanted box coverage at window device-pixel coordinate `p`
    /// (`[origin[0] + x as f32 + 0.5, origin[1] + y as f32 + 0.5]`).
    #[inline]
    pub fn box_coverage(&self, p: [f32; 2]) -> f32 {
        let r = self.instance.rect;
        if !(r[2] > 0.0 && r[3] > 0.0) {
            return 0.0;
        }
        let half = [r[2] * 0.5, r[3] * 0.5];
        let rel = [p[0] - (r[0] + half[0]), p[1] - (r[1] + half[1])];
        if self.slant != 0.0 && self.slant.is_finite() {
            (0.5 - shade::sd_slanted(rel, half, self.instance.radii, self.slant)).clamp(0.0, 1.0)
        } else {
            shade::box_cov(rel, half, self.instance.radii)
        }
    }

    /// Paints this slot's packed `El::effect_fallback` / `El::effect_fallback_border` rectangle
    /// into `self.target` within `self.scissor`. Returns `true` if a fallback was painted.
    pub fn paint_fallback(&mut self) -> bool {
        let Some(fb) = self.instance.effect_fallback_rect() else {
            return false;
        };
        let clip = Clip::of_stops(&fb, self.fade_stops);
        let [sx, sy, sw, sh] = self.scissor;
        for y in sy..sy + sh {
            let py = self.origin[1] + y as f32 + 0.5;
            for x in sx..sx + sw {
                let p = [self.origin[0] + x as f32 + 0.5, py];
                let c = shade::boxes(&fb, Kind::Rect, p);
                if c == [0.0; 4] {
                    continue;
                }
                let a = clip.alpha(p);
                if a > 0.0 {
                    self.target.blend_over_rgba(x, y, c.map(|v| v * a));
                }
            }
        }
        true
    }
}

/// Callback invoked for each visible `El::effect` slot during [`super::paint_with`] or
/// [`super::CpuPainter::paint_with`].
pub type CpuEffectHook<'h> = dyn FnMut(&mut CpuEffectSite<'_>) + 'h;

/// Rust-heap breakdown gauge tracking retained CPU effect-backdrop snapshot scratch.
pub(crate) static CPU_EFFECT_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.render.cpu_effect");

/// Maximum retained snapshot buffer capacity (`1 MiB`) kept across frames; oversized snapshots
/// release immediately at [`CpuEffectScratch::end_frame`].
pub(super) const MAX_RETAINED_EFFECT_BUF_BYTES: usize = 1024 * 1024;

/// Reusable snapshot scratch owned by [`super::CpuPainter`]; stays zero-capacity until an
/// `El::effect_backdrop(true)` slot actually snapshots, releases `> 1 MiB` buffers at
/// `end_frame()`, applies 2× hysteresis on `trim_unused()`, and zeroes on `release_all()`.
pub(super) struct CpuEffectScratch {
    buf: Vec<u8>,
    slots: Vec<Option<(usize, [u32; 4])>>,
    gauge: procwatch::Lease,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    used_since_trim: bool,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_bytes: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_slots: usize,
}

impl Default for CpuEffectScratch {
    fn default() -> Self {
        Self {
            buf: Vec::new(),
            slots: Vec::new(),
            gauge: procwatch::Lease::empty(&CPU_EFFECT_GAUGE),
            used_since_trim: false,
            peak_bytes: 0,
            peak_slots: 0,
        }
    }
}

impl CpuEffectScratch {
    fn snapshot_batch(
        &mut self,
        pixels: &[u8],
        stride: usize,
        members: &[EffectMember],
        shown_mask: &[bool],
    ) {
        let mut total_bytes = 0usize;
        for (m, &shown) in members.iter().zip(shown_mask) {
            if shown && m.needs_backdrop {
                total_bytes = total_bytes
                    .saturating_add((m.snapshot_rect[2] as usize).saturating_mul(m.snapshot_rect[3] as usize).saturating_mul(4));
            }
        }
        if total_bytes == 0 {
            self.slots.clear();
            return;
        }
        self.used_since_trim = true;
        self.buf.clear();
        self.buf.reserve(total_bytes.saturating_sub(self.buf.len()));
        self.slots.clear();
        self.slots.reserve(members.len().saturating_sub(self.slots.len()));
        for (m, &shown) in members.iter().zip(shown_mask) {
            if !shown || !m.needs_backdrop {
                self.slots.push(None);
                continue;
            }
            let [rx, ry, rw, rh] = m.snapshot_rect;
            if rw == 0 || rh == 0 {
                self.slots.push(None);
                continue;
            }
            let start = self.buf.len();
            let row_bytes = rw as usize * 4;
            for y in ry..ry + rh {
                let src = y as usize * stride + rx as usize * 4;
                self.buf.extend_from_slice(&pixels[src..src + row_bytes]);
            }
            self.slots.push(Some((start, m.snapshot_rect)));
        }
        self.peak_bytes = self.peak_bytes.max(self.buf.len());
        self.peak_slots = self.peak_slots.max(self.slots.len());
        self.sync_gauge();
    }

    #[inline]
    fn backdrop_for(&self, idx: usize) -> Option<CpuBackdrop<'_>> {
        let (off, rect) = (*self.slots.get(idx)?)?;
        let row_bytes = rect[2] as usize * 4;
        let len = row_bytes.saturating_mul(rect[3] as usize);
        let slice = self.buf.get(off..off + len)?;
        Some(CpuBackdrop::new(slice, rect, row_bytes))
    }

    /// Clears transient batch slices and immediately frees oversized (`> 1 MiB`) snapshot buffers.
    pub(super) fn end_frame(&mut self) {
        self.buf.clear();
        self.slots.clear();
        if self.buf.capacity() > MAX_RETAINED_EFFECT_BUF_BYTES {
            super::clear_and_release(&mut self.buf);
        }
        self.sync_gauge();
    }

    /// Periodic soft trim during active drawing: drops everything when idle since the last trim,
    /// otherwise shrinks post-burst slack using 2× hysteresis.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    pub(super) fn trim_unused(&mut self) {
        if !self.used_since_trim {
            self.release_all();
            return;
        }
        self.used_since_trim = false;
        let peak_b = self.peak_bytes;
        let peak_s = self.peak_slots;
        self.peak_bytes = 0;
        self.peak_slots = 0;
        super::shrink_hysteresis(&mut self.buf, peak_b);
        super::shrink_hysteresis(&mut self.slots, peak_s);
        self.sync_gauge();
    }

    /// Releases all retained snapshot memory to zero capacity (`give_back` / `forget`).
    pub(super) fn release_all(&mut self) {
        self.used_since_trim = false;
        self.peak_bytes = 0;
        self.peak_slots = 0;
        super::clear_and_release(&mut self.buf);
        super::clear_and_release(&mut self.slots);
        self.sync_gauge();
    }

    #[inline]
    pub(super) fn retained_bytes(&self) -> usize {
        self.buf.capacity()
            + self.slots.capacity() * std::mem::size_of::<Option<(usize, [u32; 4])>>()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.retained_bytes());
        }
    }
}

/// One planned top-level CPU effect slot inside a [`super::bin::Barrier::Effect`] batch.
#[derive(Clone, Copy, Debug)]
pub(super) struct EffectMember {
    pub local_idx: u32,
    pub scissor: [u32; 4],
    pub needs_backdrop: bool,
    pub snapshot_rect: [u32; 4],
}

/// One pre-rendered unturned isolated `Show::Render` layer containing `Kind::Effect`.
pub(super) struct CpuEffectLayer {
    pub bounds: [i32; 4],
    pub px: Vec<u8>,
}

/// Iterator over tile indices overlapping target-local pixel rect `[x, y, w, h]`.
pub(super) fn rect_tiles(r: [u32; 4], cols: u32, rows: u32) -> impl Iterator<Item = usize> {
    let [x, y, w, h] = r;
    let (tx0, tx1, ty0, ty1) = if w == 0 || h == 0 || cols == 0 || rows == 0 {
        (0, 0, 0, 0)
    } else {
        (
            (x / TILE_W).min(cols),
            x.saturating_add(w).div_ceil(TILE_W).min(cols),
            (y / TILE_H).min(rows),
            y.saturating_add(h).div_ceil(TILE_H).min(rows),
        )
    };
    (ty0..ty1).flat_map(move |ty| (tx0..tx1).map(move |tx| (ty * cols + tx) as usize))
}

/// Whether any tile index in `tiles` overlaps `[x0, y0, x1, y1)`.
#[inline]
pub(super) fn tiles_overlap_bounds(tiles: &[u32], cols: u32, b: [i32; 4]) -> bool {
    if b[2] <= b[0] || b[3] <= b[1] || cols == 0 {
        return false;
    }
    tiles.iter().any(|&t| {
        let (tx, ty) = (t % cols, t / cols);
        ((tx * TILE_W) as i32) < b[2]
            && (((tx + 1) * TILE_W) as i32) > b[0]
            && ((ty * TILE_H) as i32) < b[3]
            && (((ty + 1) * TILE_H) as i32) > b[1]
    })
}

/// Snapshots backdrop rects (if any member requested `effect_backdrop(true)`) and invokes `hook`
/// for every dirty member of one coalesced or single-slot [`super::bin::Barrier::Effect`] batch.
pub(super) fn run_effect_batch(
    scene: &Scene<'_>,
    members: &[EffectMember],
    barrier_tiles: &[u32],
    cols: u32,
    target: &mut Target<'_>,
    scratch: &mut CpuEffectScratch,
    hook: &mut CpuEffectHook<'_>,
) {
    let mut shown_buf = [false; rune_render::effect_backdrop::MAX_EFFECT_BACKDROP_BATCH];
    let mut shown_vec: Vec<bool>;
    let shown_mask: &mut [bool] = if members.len() <= shown_buf.len() {
        &mut shown_buf[..members.len()]
    } else {
        shown_vec = vec![false; members.len()];
        &mut shown_vec
    };
    let mut any_shown = false;
    let mut any_backdrop = false;
    for (idx, m) in members.iter().enumerate() {
        let b = [
            m.scissor[0] as i32,
            m.scissor[1] as i32,
            (m.scissor[0] + m.scissor[2]) as i32,
            (m.scissor[1] + m.scissor[3]) as i32,
        ];
        if tiles_overlap_bounds(barrier_tiles, cols, b) {
            shown_mask[idx] = true;
            any_shown = true;
            any_backdrop |= m.needs_backdrop;
        }
    }
    if !any_shown {
        return;
    }
    if any_backdrop {
        scratch.snapshot_batch(target.pixels, target.stride, members, shown_mask);
    }
    let stride = target.stride;
    let size = [scene.size.0, scene.size.1];
    for (idx, m) in members.iter().enumerate() {
        if !shown_mask[idx] {
            continue;
        }
        let backdrop = if m.needs_backdrop {
            scratch.backdrop_for(idx)
        } else {
            None
        };
        let (root_idx, root_inst) = scene.root_instance(m.local_idx);
        let mut site = CpuEffectSite {
            index: root_idx,
            instance: root_inst,
            mark: effect_mark(root_inst),
            data: root_inst.uv,
            scale: root_inst.params[3],
            opacity: root_inst.fill[3],
            slant: root_inst.border[2],
            format: CpuPixelFormat::Bgra8Premul,
            origin: scene.origin,
            size,
            scissor: m.scissor,
            in_layer: scene.in_layer,
            srgb_blend: scene.srgb_blend,
            fade_stops: scene.fade_stops,
            backdrop,
            target: CpuEffectTarget::new(target.pixels, stride, m.scissor),
        };
        hook(&mut site);
    }
}

/// Pre-renders every outermost unturned isolated `Show::Render` layer containing `Kind::Effect`
/// (`l.cpu_effect == true && l.turn.is_none()`) whose `LayerEnd` touches `tiles`, mirroring
/// `raster::turn::prerender` with a cleared `[0.0; 4]` CSS Backdrop Root and layer-local `origin`.
pub(super) fn prerender_effect_layers(
    scene: &Scene<'_>,
    bins: &Bins,
    tiles: &[u32],
    exec: &dyn Exec,
    wide: &dyn Exec,
    effect_scratch: &mut CpuEffectScratch,
    mut effect_hook: Option<&mut CpuEffectHook<'_>>,
) -> Vec<Option<CpuEffectLayer>> {
    let mut out: Vec<Option<CpuEffectLayer>> = Vec::new();
    if !scene.cpu_effects {
        return out;
    }
    for (p, l) in bins.layers.iter().enumerate() {
        if !l.cpu_effect || l.turn.is_some() || l.show != Show::Render {
            continue;
        }
        if bins
            .layers
            .iter()
            .any(|o| (o.turn.is_some() || o.cpu_effect) && o.show == Show::Render && o.begin < l.begin && l.end < o.end)
        {
            continue;
        }
        let b = bins.bounds[l.end as usize];
        if !tiles_overlap_bounds(tiles, bins.cols, b) {
            continue;
        }
        let t = l.bounds;
        if t[2] <= t[0] || t[3] <= t[1] {
            continue;
        }
        let (w, h) = ((t[2] - t[0]) as u32, (t[3] - t[1]) as u32);
        let d = [-t[0] as f32, -t[1] as f32];
        let moved: Vec<Instance> = scene.instances[l.begin as usize + 1..l.end as usize]
            .iter()
            .map(|i| {
                let mut m = *i;
                m.translate(d[0], d[1]);
                m
            })
            .collect();
        let layer_origin = [scene.origin[0] + t[0] as f32, scene.origin[1] + t[1] as f32];
        let part = scene.part_at(&moved, (w, h), l.begin + 1, layer_origin);
        let part_bins = Bins::of(&part);
        let mut px = vec![0u8; w as usize * h as usize * 4];
        let all: Vec<u32> = (0..part_bins.tile_count() as u32).collect();
        let ctx = RunScratch {
            cached: None,
            blur: None,
            effect_scratch: Some(&mut *effect_scratch),
            effect_hook: effect_hook.as_deref_mut(),
        };
        let _ = raster::run_with_cache(
            &part,
            &part_bins,
            &mut Target::new(&mut px, w, h),
            &all,
            exec,
            wide,
            ctx,
        );
        if out.is_empty() {
            out.resize_with(bins.layers.len(), || None);
        }
        out[p] = Some(CpuEffectLayer { bounds: t, px });
    }
    out
}