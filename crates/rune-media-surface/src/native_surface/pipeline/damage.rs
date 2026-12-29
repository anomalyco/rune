//! Per-surface `(revision, painter_order, enclosing_layer, geometry)` tracking and screen-space
//! dirty-rectangle mapping for [`super::SurfaceRenderer`].

use super::super::{
    ByteFrameDelta, ColorInfo, Format, Frame, ImageFilter, Orient, SurfaceDraw, SurfaceFit,
    SurfacePlace,
};
use super::byte_ring::clamp_dirty_rect;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SurfaceGeomStamp {
    pub(super) place: SurfacePlace,
    pub(super) filter: ImageFilter,
    pub(super) fit: SurfaceFit,
    pub(super) rect: [u32; 4],
    pub(super) radii: [u32; 4],
    pub(super) clip: [u32; 4],
    pub(super) fade: [u32; 4],
    pub(super) opacity: u32,
    pub(super) upright_size: [u32; 2],
    pub(super) crop_bits: [u32; 4],
    pub(super) orient: Orient,
    pub(super) mirrored: bool,
    pub(super) format_tag: u8,
    pub(super) color: ColorInfo,
    pub(super) hdr_peak_bits: u32,
    pub(super) punch: bool,
}

#[derive(Clone)]
pub(super) struct TrackedSurfaceDraw {
    pub(super) key: usize,
    pub(super) draw_index: usize,
    pub(super) before_instance: u32,
    pub(super) enclosing_scope: u64,
    pub(super) in_plain_scope: bool,
    pub(super) revision: u64,
    pub(super) frame_id: u64,
    pub(super) geom: SurfaceGeomStamp,
    pub(super) rect: [f32; 4],
    pub(super) clip: [f32; 4],
    pub(super) image_rect: [f32; 4],
    pub(super) coded_size: [u32; 2],
    pub(super) biplanar: bool,
    pub(super) is_full_crop: bool,
    pub(super) exact: bool,
    pub(super) screen_bounds: Option<[u32; 4]>,
    pub(super) byte_delta: Option<ByteFrameDelta>,
}

impl TrackedSurfaceDraw {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_prepared(
        key: usize,
        draw_index: usize,
        d: &SurfaceDraw,
        f: &Frame,
        revision: u64,
        mirrored: bool,
        punch: bool,
        image_rect: [f32; 4],
        exact: bool,
        viewport: (u32, u32),
        byte_delta: Option<ByteFrameDelta>,
    ) -> Self {
        let display = f.meta.display;
        let upright = display.display_size();
        let crop = display.crop();
        let crop_px = display.crop_pixel_rect();
        let is_full_crop =
            crop.x == 0 && crop.y == 0 && crop.width == f.size[0] && crop.height == f.size[1];
        let format_tag = match f.format {
            Format::Bgra => 0,
            Format::Rgba16Float => 1,
            Format::Nv12Video => 2,
            Format::Nv12Full => 3,
            Format::P010Video => 4,
            Format::P010Full => 5,
            Format::Rgbx => 6,
            Format::Bgrx => 7,
            Format::AyuvVideo => 8,
            Format::AyuvFull => 9,
            Format::Y410Video => 10,
            Format::Y410Full => 11,
        } | (u8::from(f.premultiplied_alpha) << 7);
        Self {
            key,
            draw_index,
            before_instance: d.before_instance,
            enclosing_scope: 0,
            in_plain_scope: true,
            revision,
            frame_id: f.id,
            geom: SurfaceGeomStamp {
                place: d.place,
                filter: d.filter,
                fit: d.fit,
                rect: d.rect.map(f32::to_bits),
                radii: d.radii.map(f32::to_bits),
                clip: d.clip.map(f32::to_bits),
                fade: d.fade,
                opacity: d.opacity.to_bits(),
                upright_size: upright,
                crop_bits: crop_px.map(f32::to_bits),
                orient: f.orient,
                mirrored,
                format_tag,
                color: f.color,
                hdr_peak_bits: f.hdr_peak_nits.map_or(u32::MAX, f32::to_bits),
                punch,
            },
            rect: d.rect,
            clip: d.clip,
            image_rect,
            coded_size: f.size,
            biplanar: f.format.biplanar_bpc().is_some(),
            is_full_crop,
            exact,
            screen_bounds: surface_quad_bounds(
                d.rect[0],
                d.rect[1],
                d.rect[0] + d.rect[2],
                d.rect[1] + d.rect[3],
                d.clip,
                viewport,
            ),
            byte_delta,
        }
    }
}

/// Computes integer device-pixel bounds `[x0, y0, x1, y1]` for `[qx0, qy0, qx1, qy1]` clipped by
/// `clip` (`[cx0, cy0, cx1, cy1]`) inside `viewport`, padded by 1 px for shader edge AA (matching
/// `rune::window::surface::damage::bounds_from_quad`).
#[inline]
pub(super) fn surface_quad_bounds(
    qx0: f32,
    qy0: f32,
    qx1: f32,
    qy1: f32,
    clip: [f32; 4],
    viewport: (u32, u32),
) -> Option<[u32; 4]> {
    if !qx0.is_finite()
        || !qy0.is_finite()
        || !qx1.is_finite()
        || !qy1.is_finite()
        || !clip.iter().all(|v| v.is_finite())
        || qx1 <= qx0
        || qy1 <= qy0
        || viewport.0 == 0
        || viewport.1 == 0
    {
        return None;
    }
    let x0 = (qx0.max(clip[0]) - 1.0).floor().max(0.0);
    let y0 = (qy0.max(clip[1]) - 1.0).floor().max(0.0);
    let x1 = (qx1.min(clip[2]) + 1.0).ceil().min(viewport.0 as f32);
    let y1 = (qy1.min(clip[3]) + 1.0).ceil().min(viewport.1 as f32);
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

/// Maps a buffer-space `[dx, dy, dw, dh]` sub-rectangle to screen-space `[x0, y0, x1, y1]` for an
/// upright, unmirrored, uncropped draw (`Orient::UP`), expanding 4:2:0 biplanar (`NV12`/`P010`)
/// rects outward to `2x2` chroma macro-pixels and their bilinear chroma filter support first.
fn map_subrect_to_screen(
    draw: &TrackedSurfaceDraw,
    sub: [u32; 4],
    viewport: (u32, u32),
) -> Option<[u32; 4]> {
    let [fw, fh] = draw.coded_size;
    if fw == 0 || fh == 0 {
        return None;
    }
    let [dx0, dy0, dw, dh] = clamp_dirty_rect(sub, fw, fh, draw.biplanar)?;
    let [ix, iy, iw, ih] = draw.image_rect;
    if !(iw.is_finite() && ih.is_finite() && iw > 0.0 && ih > 0.0) {
        return None;
    }
    // In `video.wgsl`, `u.sampling.x > 0.5` (`draw.exact`) uses integer `textureLoad(plane0, texel)`
    // and `textureLoad(plane1, texel / 2)` with zero bilinear interpolation across neighbors.
    let (sx0, sy0, sx1, sy1) = if draw.exact {
        (
            ix + dx0 as f32,
            iy + dy0 as f32,
            ix + (dx0 + dw) as f32,
            iy + (dy0 + dh) as f32,
        )
    } else {
        // Cover bilinear filter support (±0.5 luma texel for single-plane; ±0.5 chroma texel ==
        // ±1.0 luma texel for 4:2:0 NV12/P010 under Linear) plus `video.wgsl` downscale
        // supersampling (±0.5 screen px).
        let texel_pad = if draw.biplanar && draw.geom.filter == ImageFilter::Linear {
            1.0
        } else {
            0.5
        };
        let scale_x = iw / (fw as f32);
        let scale_y = ih / (fh as f32);
        (
            ix + (dx0 as f32 - texel_pad) * scale_x - 0.5,
            iy + (dy0 as f32 - texel_pad) * scale_y - 0.5,
            ix + ((dx0 + dw) as f32 + texel_pad) * scale_x + 0.5,
            iy + ((dy0 + dh) as f32 + texel_pad) * scale_y + 0.5,
        )
    };
    let rx0 = draw.rect[0];
    let ry0 = draw.rect[1];
    let rx1 = rx0 + draw.rect[2];
    let ry1 = ry0 + draw.rect[3];
    surface_quad_bounds(
        sx0.max(rx0),
        sy0.max(ry0),
        sx1.min(rx1),
        sy1.min(ry1),
        draw.clip,
        viewport,
    )
}

#[derive(Default)]
pub(super) struct SurfaceDamageTracker {
    committed: Vec<TrackedSurfaceDraw>,
    latest: Vec<TrackedSurfaceDraw>,
    scratch: Vec<TrackedSurfaceDraw>,
    committed_mode: Option<(bool, u32, (u32, u32))>,
    latest_mode: Option<(bool, u32, (u32, u32))>,
    committed_flag: AtomicBool,
    submit_epoch: AtomicU64,
    active_rects: Vec<[u32; 4]>,
    removed_rects: Vec<[u32; 4]>,
    active_bounds: Vec<[i32; 4]>,
    changed_befores: Vec<u32>,
    force_whole: bool,
}

impl SurfaceDamageTracker {
    #[inline]
    pub(super) fn mark_committed(&self) {
        self.committed_flag.store(true, Ordering::Relaxed);
        self.submit_epoch.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn submit_epoch(&self) -> u64 {
        self.submit_epoch.load(Ordering::Relaxed)
    }

    #[inline]
    pub(super) fn take_scratch(&mut self, cap: usize) -> Vec<TrackedSurfaceDraw> {
        let mut buf = std::mem::take(&mut self.scratch);
        buf.clear();
        buf.reserve(cap);
        buf
    }

    pub(super) fn trim_unused(&mut self) {
        self.scratch.clear();
        self.scratch.shrink_to_fit();
        for buf in [&mut self.committed, &mut self.latest] {
            if buf.is_empty() {
                buf.shrink_to_fit();
            }
        }
        for buf in [&mut self.active_rects, &mut self.removed_rects] {
            if buf.is_empty() {
                buf.shrink_to_fit();
            }
        }
        if self.active_bounds.is_empty() {
            self.active_bounds.shrink_to_fit();
        }
        if self.changed_befores.is_empty() {
            self.changed_befores.shrink_to_fit();
        }
    }

    #[inline]
    pub(super) fn active_rects(&self) -> &[[u32; 4]] {
        &self.active_rects
    }

    #[inline]
    pub(super) fn removed_rects(&self) -> &[[u32; 4]] {
        &self.removed_rects
    }

    #[inline]
    pub(super) fn changed_befores(&self) -> &[u32] {
        &self.changed_befores
    }

    #[inline]
    pub(super) fn force_whole(&self) -> bool {
        self.force_whole
    }

    #[inline]
    pub(super) fn any_draw_overlaps_i32(&self, rects: &[[i32; 4]]) -> bool {
        if self.active_bounds.is_empty() || rects.is_empty() {
            return false;
        }
        self.active_bounds.iter().any(|b| {
            rects
                .iter()
                .any(|r| b[0] < r[2] && r[0] < b[2] && b[1] < r[3] && r[1] < b[3])
        })
    }

    /// Updates per-frame surface damage against the last submitted baseline, returning `true`
    /// when zero surface draws changed or were added/removed on this `prepare`.
    pub(super) fn update(
        &mut self,
        next_draws: Vec<TrackedSurfaceDraw>,
        srgb_blend: bool,
        edr_headroom: f32,
        viewport: (u32, u32),
    ) -> bool {
        let mut retired = std::mem::replace(&mut self.latest, next_draws);
        if std::mem::replace(self.committed_flag.get_mut(), false) {
            self.committed_mode = self.latest_mode;
            retired = std::mem::replace(&mut self.committed, retired);
        }
        retired.clear();
        if retired.capacity() > self.scratch.capacity() {
            self.scratch = retired;
        }
        let mode = (srgb_blend, edr_headroom.to_bits(), viewport);
        self.latest_mode = Some(mode);
        self.recompute()
    }

    /// Attaches enclosing `Kind::Layer` stack signatures `(scope_sig, in_plain_scope)` computed by
    /// `rune-render` for each prepared surface draw, recomputing damage if any scope changed.
    pub(super) fn sync_enclosing_scopes(&mut self, scopes: &[(u64, bool)]) -> bool {
        let mut changed = false;
        for (draw, &(sig, plain)) in self.latest.iter_mut().zip(scopes) {
            if draw.enclosing_scope != sig || draw.in_plain_scope != plain {
                draw.enclosing_scope = sig;
                draw.in_plain_scope = plain;
                changed = true;
            }
        }
        if changed {
            self.recompute()
        } else {
            self.changed_befores.is_empty() && !self.force_whole
        }
    }

    fn recompute(&mut self) -> bool {
        let Some(mode) = self.latest_mode else {
            return true;
        };
        let viewport = mode.2;
        self.active_rects.clear();
        self.removed_rects.clear();
        self.active_bounds.clear();
        self.changed_befores.clear();

        for curr in &self.latest {
            if let Some([x0, y0, x1, y1]) = curr.screen_bounds {
                self.active_bounds
                    .push([x0 as i32, y0 as i32, x1 as i32, y1 as i32]);
            }
        }

        let mode_changed = self.committed_mode.is_some_and(|m| m != mode)
            && (!self.committed.is_empty() || !self.latest.is_empty());
        let any_punched =
            self.latest.iter().any(|d| d.geom.punch) || self.committed.iter().any(|d| d.geom.punch);
        let mut scope_forces_whole = false;
        if mode_changed {
            for p in &self.committed {
                self.changed_befores.push(p.before_instance);
            }
            for c in &self.latest {
                self.changed_befores.push(c.before_instance);
            }
        }

        let mut matched_prev: rune_core::SmallVec<bool, 16> =
            std::iter::repeat_n(false, self.committed.len()).collect();
        for (idx, curr) in self.latest.iter().enumerate() {
            let match_idx = if self
                .committed
                .get(idx)
                .is_some_and(|p| !matched_prev[idx] && p.key == curr.key)
            {
                Some(idx)
            } else {
                self.committed
                    .iter()
                    .enumerate()
                    .position(|(i, p)| !matched_prev[i] && p.key == curr.key)
            };

            let Some(pi) = match_idx else {
                scope_forces_whole |= !curr.in_plain_scope;
                self.changed_befores.push(curr.before_instance);
                if let Some(b) = curr.screen_bounds {
                    self.active_rects.push(b);
                }
                continue;
            };
            matched_prev[pi] = true;
            let prev = &self.committed[pi];

            // Painter-order index, UI `before_instance` anchor, and enclosing `Kind::Layer` scope
            // are all part of a surface draw's composited identity.
            let placement_changed = prev.draw_index != curr.draw_index
                || prev.before_instance != curr.before_instance
                || prev.enclosing_scope != curr.enclosing_scope
                || prev.in_plain_scope != curr.in_plain_scope
                || prev.geom != curr.geom;

            if !placement_changed && prev.revision == curr.revision {
                continue;
            }

            scope_forces_whole |= !prev.in_plain_scope || !curr.in_plain_scope;
            self.changed_befores.push(prev.before_instance);
            self.changed_befores.push(curr.before_instance);

            if placement_changed {
                if let Some(ob) = prev.screen_bounds {
                    self.removed_rects.push(ob);
                }
                if let Some(nb) = curr.screen_bounds {
                    self.active_rects.push(nb);
                }
                continue;
            }

            // Same painter order, enclosing layer, and geometry, new revision: map dirty sub-rects
            // when sequential on an upright uncropped frame.
            let can_subrect = curr.geom.orient == Orient::UP
                && !curr.geom.mirrored
                && curr.is_full_crop
                && curr.byte_delta.as_ref().is_some_and(|d| {
                    d.predecessor_frame_id == Some(prev.frame_id) && d.dirty_rects.is_some()
                });
            if can_subrect {
                let sub_rects = curr
                    .byte_delta
                    .as_ref()
                    .and_then(|d| d.dirty_rects.as_deref())
                    .unwrap_or(&[]);
                for &sub in sub_rects {
                    if let Some(mapped) = map_subrect_to_screen(curr, sub, viewport) {
                        self.active_rects.push(mapped);
                    }
                }
            } else if let Some(nb) = curr.screen_bounds {
                self.active_rects.push(nb);
            }
        }

        for (pi, prev) in self.committed.iter().enumerate() {
            if !matched_prev[pi] {
                scope_forces_whole |= !prev.in_plain_scope;
                self.changed_befores.push(prev.before_instance);
                if let Some(ob) = prev.screen_bounds {
                    self.removed_rects.push(ob);
                }
            }
        }

        self.force_whole = any_punched || mode_changed || scope_forces_whole;
        rune_core::sort::sort_u32(&mut self.changed_befores);
        self.changed_befores.dedup();

        !mode_changed && !scope_forces_whole && self.changed_befores.is_empty()
    }
}

const NO_SLOT: usize = usize::MAX;

/// Lazy, reusable `O(N)` index mapping unmatched `Prepared` slots by `surface.key()` and
/// imported-payload address across in-place swaps and tail-parked inserts during `prepare`.
#[derive(Default)]
pub(super) struct DrawSlotIndex {
    base: usize,
    old_pos: Vec<usize>,
    cur_id: Vec<usize>,
    key_head: rune_core::FxHashMap<usize, usize>,
    ptr_head: rune_core::FxHashMap<usize, usize>,
    key_next: Vec<usize>,
    ptr_next: Vec<usize>,
}

impl DrawSlotIndex {
    /// Returns the relative offset in `slots[start..]` to reuse, checking `slots[start]` first,
    /// then exact `target.0` (surface key) before falling back to `target.1` (imported payload
    /// address). Stays allocation-free linear when the remaining tail is `<= 16` or unshifted.
    #[inline]
    pub(super) fn match_slot<T>(
        &mut self,
        built: &mut bool,
        slots: &[T],
        start: usize,
        target: (usize, usize),
        mut meta: impl FnMut(&T) -> (usize, usize),
    ) -> Option<usize> {
        let tail = slots.get(start..)?;
        if meta(tail.first()?).0 == target.0 {
            return Some(0);
        }
        if *built {
            return self.take_match(start, target.0, target.1);
        }
        if tail.len() > super::LIVE_KEY_SET_THRESHOLD {
            self.build(slots, start, meta);
            *built = true;
            return self.take_match(start, target.0, target.1);
        }
        if let Some(rel) = tail.iter().position(|p| meta(p).0 == target.0) {
            return Some(rel);
        }
        tail.iter().position(|p| meta(p).1 == target.1)
    }

    fn build<T>(&mut self, slots: &[T], base: usize, mut meta: impl FnMut(&T) -> (usize, usize)) {
        let n = slots.len().saturating_sub(base);
        self.base = base;
        self.old_pos.clear();
        self.old_pos.extend(base..base + n);
        self.cur_id.clear();
        self.cur_id.extend(0..n);
        self.key_next.clear();
        self.key_next.resize(n, NO_SLOT);
        self.ptr_next.clear();
        self.ptr_next.resize(n, NO_SLOT);
        self.key_head.clear();
        self.key_head.reserve(n);
        self.ptr_head.clear();
        self.ptr_head.reserve(n);
        for id in (0..n).rev() {
            let (key, ptr) = meta(&slots[base + id]);
            if let Some(prev) = self.key_head.insert(key, id) {
                self.key_next[id] = prev;
            }
            if let Some(prev) = self.ptr_head.insert(ptr, id) {
                self.ptr_next[id] = prev;
            }
        }
    }

    #[inline]
    fn take_match(&mut self, start: usize, key: usize, ptr: usize) -> Option<usize> {
        pop_slot_head(&mut self.key_head, &self.key_next, &self.old_pos, key, start)
            .or_else(|| pop_slot_head(&mut self.ptr_head, &self.ptr_next, &self.old_pos, ptr, start))
    }

    #[inline]
    pub(super) fn on_swap(&mut self, a: usize, b: usize) {
        let (ia, ib) = (a - self.base, b - self.base);
        self.cur_id.swap(ia, ib);
        let (id_a, id_b) = (self.cur_id[ia], self.cur_id[ib]);
        if id_a != NO_SLOT {
            self.old_pos[id_a] = a;
        }
        if id_b != NO_SLOT {
            self.old_pos[id_b] = b;
        }
    }

    #[inline]
    pub(super) fn on_insert(&mut self, index: usize, last: usize, keep_displaced: bool) {
        if index < last && !keep_displaced {
            self.cur_id[index - self.base] = NO_SLOT;
            return;
        }
        self.cur_id.push(NO_SLOT);
        if index < last {
            self.on_swap(index, last);
        }
    }

    pub(super) fn trim_unused(&mut self) {
        self.key_head.clear();
        self.key_head.shrink_to_fit();
        self.ptr_head.clear();
        self.ptr_head.shrink_to_fit();
        for buf in [&mut self.old_pos, &mut self.cur_id, &mut self.key_next, &mut self.ptr_next] {
            buf.clear();
            buf.shrink_to_fit();
        }
        self.base = 0;
    }
}

#[inline]
fn pop_slot_head(
    heads: &mut rune_core::FxHashMap<usize, usize>,
    next: &[usize],
    old_pos: &[usize],
    lookup: usize,
    start: usize,
) -> Option<usize> {
    let std::collections::hash_map::Entry::Occupied(mut entry) = heads.entry(lookup) else {
        return None;
    };
    let mut id = *entry.get();
    while id != NO_SLOT {
        let next_id = next[id];
        let pos = old_pos[id];
        if pos >= start {
            if next_id == NO_SLOT {
                entry.remove();
            } else {
                entry.insert(next_id);
            }
            return Some(pos - start);
        }
        id = next_id;
    }
    entry.remove();
    None
}

#[inline]
pub(super) fn insert_draw_slot<T>(slots: &mut Vec<T>, index: usize, value: T, keep_displaced: bool) {
    let last = slots.len();
    if index < last && !keep_displaced {
        slots[index] = value;
        return;
    }
    slots.push(value);
    if index < last {
        slots.swap(index, last);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ColorInfo, ImageFilter, Orient, SurfaceDamageTracker, SurfaceFit, SurfaceGeomStamp,
        SurfacePlace, TrackedSurfaceDraw,
    };

    fn sample_draw(
        key: usize,
        draw_index: usize,
        before_instance: u32,
        revision: u64,
        x: u32,
    ) -> TrackedSurfaceDraw {
        let rect = [x as f32, 0.0, 10.0, 10.0];
        let clip = [0.0, 0.0, 1000.0, 100.0];
        TrackedSurfaceDraw {
            key,
            draw_index,
            before_instance,
            enclosing_scope: 0,
            in_plain_scope: true,
            revision,
            frame_id: revision,
            geom: SurfaceGeomStamp {
                place: SurfacePlace::CENTRED,
                filter: ImageFilter::Linear,
                fit: SurfaceFit::Fit,
                rect: rect.map(f32::to_bits),
                radii: [0.0f32; 4].map(f32::to_bits),
                clip: clip.map(f32::to_bits),
                fade: [0; 4],
                opacity: 1.0f32.to_bits(),
                upright_size: [10, 10],
                crop_bits: [0.0f32, 0.0, 10.0, 10.0].map(f32::to_bits),
                orient: Orient::UP,
                mirrored: false,
                format_tag: 0,
                color: ColorInfo::default(),
                hdr_peak_bits: u32::MAX,
                punch: false,
            },
            rect,
            clip,
            image_rect: [0.0, 0.0, 10.0, 10.0],
            coded_size: [10, 10],
            biplanar: false,
            is_full_crop: true,
            exact: true,
            screen_bounds: Some([x, 0, x + 10, 10]),
            byte_delta: None,
        }
    }

    fn fill_pair(buf: &mut Vec<TrackedSurfaceDraw>, rev_a: u64, rev_b: u64) {
        buf.push(sample_draw(1, 0, 1, rev_a, 0));
        buf.push(sample_draw(2, 1, 2, rev_b, 12));
    }

    #[test]
    fn scratch_swap_preserves_uncommitted_baseline_and_recycles_buffers() {
        let mut tracker = SurfaceDamageTracker::default();
        let empty = tracker.take_scratch(0);
        assert!(empty.is_empty());
        assert_eq!(empty.capacity(), 0);

        let mut buf = tracker.take_scratch(2);
        fill_pair(&mut buf, 1, 1);
        assert!(!tracker.update(buf, false, 1.0, (1000, 100)));
        assert_eq!(tracker.changed_befores(), &[1, 2]);
        tracker.mark_committed();

        // Consecutive uncommitted prepares compare against the committed (1, 1) baseline.
        let mut buf = tracker.take_scratch(2);
        let first_uncommitted_addr = buf.as_ptr().addr();
        fill_pair(&mut buf, 2, 1);
        assert!(!tracker.update(buf, false, 1.0, (1000, 100)));
        assert_eq!(tracker.changed_befores(), &[1]);
        assert_eq!(tracker.active_rects(), &[[0, 0, 10, 10]]);

        let mut buf = tracker.take_scratch(2);
        assert!(buf.is_empty());
        assert!(buf.capacity() >= 2);
        fill_pair(&mut buf, 1, 1);
        assert!(tracker.update(buf, false, 1.0, (1000, 100)));
        assert!(tracker.changed_befores().is_empty());
        assert!(tracker.active_rects().is_empty());
        assert!(tracker.removed_rects().is_empty());

        let mut buf = tracker.take_scratch(2);
        assert_eq!(buf.as_ptr().addr(), first_uncommitted_addr);
        fill_pair(&mut buf, 1, 2);
        assert!(!tracker.update(buf, false, 1.0, (1000, 100)));
        assert_eq!(tracker.changed_befores(), &[2]);
        assert_eq!(tracker.active_rects(), &[[12, 0, 22, 10]]);

        // Committing rotates latest (1, 2) into committed and cycles the 3 backing allocations.
        tracker.mark_committed();
        let mut addrs = Vec::new();
        for _ in 0..4 {
            let mut buf = tracker.take_scratch(2);
            addrs.push(buf.as_ptr().addr());
            fill_pair(&mut buf, 1, 2);
            assert!(tracker.update(buf, false, 1.0, (1000, 100)));
            tracker.mark_committed();
        }
        assert_ne!(addrs[0], addrs[1]);
        assert_ne!(addrs[1], addrs[2]);
        assert_ne!(addrs[0], addrs[2]);
        assert_eq!(addrs[3], addrs[0]);

        // trim_unused releases scratch while preserving the committed (1, 2) baseline.
        tracker.trim_unused();
        assert_eq!(tracker.scratch.capacity(), 0);
        let mut buf = tracker.take_scratch(2);
        fill_pair(&mut buf, 1, 1);
        assert!(!tracker.update(buf, false, 1.0, (1000, 100)));
        assert_eq!(tracker.changed_befores(), &[2]);

        // Once both latest and committed are empty, trim_unused releases their backing buffers.
        assert!(!tracker.update(Vec::new(), false, 1.0, (1000, 100)));
        tracker.mark_committed();
        assert!(tracker.update(Vec::new(), false, 1.0, (1000, 100)));
        tracker.trim_unused();
        assert_eq!(tracker.committed.capacity(), 0);
        assert_eq!(tracker.latest.capacity(), 0);
        assert_eq!(tracker.scratch.capacity(), 0);
    }

    #[test]
    fn draw_slot_index_handles_linear_priority_duplicates_and_linear_time_prepends() {
        use super::{DrawSlotIndex, insert_draw_slot};

        #[derive(Clone, Copy)]
        struct Slot {
            key: usize,
            imp: usize,
            id: usize,
        }
        let meta = |s: &Slot| (s.key, s.imp);
        let mut index = DrawSlotIndex::default();

        // Linear path (<= 16): shifted reuse, key-over-ptr priority, and duplicate separation.
        let mut built = false;
        let mut slots = [
            Slot { key: 1, imp: 10, id: 1 },
            Slot { key: 2, imp: 20, id: 2 },
            Slot { key: 3, imp: 30, id: 3 },
        ];
        assert_eq!(index.match_slot(&mut built, &slots, 0, (2, 20), meta), Some(1));
        slots.swap(0, 1);
        assert_eq!(index.match_slot(&mut built, &slots, 1, (3, 30), meta), Some(1));
        slots.swap(1, 2);
        assert!(!built);
        assert_eq!([slots[0].id, slots[1].id, slots[2].id], [2, 3, 1]);

        let priority = [Slot { key: 99, imp: 7, id: 1 }, Slot { key: 10, imp: 8, id: 2 }];
        assert_eq!(index.match_slot(&mut built, &priority, 0, (10, 7), meta), Some(1));
        assert_eq!(index.match_slot(&mut built, &priority, 0, (42, 7), meta), Some(0));
        assert_eq!(index.match_slot(&mut built, &priority, 0, (42, 99), meta), None);

        let dups = [
            Slot { key: 10, imp: 1, id: 100 },
            Slot { key: 10, imp: 1, id: 101 },
            Slot { key: 20, imp: 2, id: 200 },
        ];
        assert_eq!(index.match_slot(&mut built, &dups, 0, (10, 1), meta), Some(0));
        assert_eq!(index.match_slot(&mut built, &dups, 1, (10, 1), meta), Some(0));
        assert_eq!(index.match_slot(&mut built, &dups, 2, (10, 1), meta), None);
        assert_eq!(index.match_slot(&mut built, &dups, 9, (10, 1), meta), None);

        // Large steady frame (> 16): stays lazy without building the index.
        let n = 64usize;
        let steady: Vec<_> = (1..=n).map(|i| Slot { key: i, imp: i * 10, id: i }).collect();
        let mut built = false;
        let mut calls = 0usize;
        for i in 0..n {
            let rel = index.match_slot(&mut built, &steady, i, (i + 1, (i + 1) * 10), |s| {
                calls += 1;
                (s.key, s.imp)
            });
            assert_eq!(rel, Some(0));
        }
        assert!(!built);
        assert_eq!(calls, n);

        // Large prepend (> 16): builds once lazily and matches all 64 shifted slots in O(N).
        let mut prepended = steady.clone();
        let mut built = false;
        let mut calls = 0usize;
        let miss = index.match_slot(&mut built, &prepended, 0, (999, 9990), |s| {
            calls += 1;
            (s.key, s.imp)
        });
        assert_eq!(miss, None);
        assert!(built);
        let last = prepended.len();
        insert_draw_slot(&mut prepended, 0, Slot { key: 999, imp: 9990, id: 999 }, true);
        index.on_insert(0, last, true);
        for i in 0..n {
            let count = i + 1;
            let rel = index
                .match_slot(&mut built, &prepended, count, (i + 1, (i + 1) * 10), |s| {
                    calls += 1;
                    (s.key, s.imp)
                })
                .expect("surviving slot must match");
            if rel > 0 {
                prepended.swap(count, count + rel);
                index.on_swap(count, count + rel);
            }
        }
        assert!(calls <= n * 3, "expected O(N) lookups, got {calls}");
        assert_eq!(prepended[0].id, 999);
        assert!((1..=n).all(|i| prepended[i].id == i));

        // Indexed path: key-over-ptr priority, duplicates, and overwrite of dead slot.
        let mut mixed: Vec<_> = (0..20).map(|i| Slot { key: 100 + i, imp: 1000 + i, id: i }).collect();
        mixed[1] = Slot { key: 500, imp: 77, id: 501 };
        mixed[10] = Slot { key: 42, imp: 88, id: 420 };
        mixed[15] = Slot { key: 42, imp: 88, id: 421 };
        let mut built = false;
        assert_eq!(index.match_slot(&mut built, &mixed, 0, (8888, 8888), meta), None);
        assert!(built);
        let last = mixed.len();
        insert_draw_slot(&mut mixed, 0, Slot { key: 8888, imp: 8888, id: 8888 }, false);
        index.on_insert(0, last, false);
        assert_eq!(mixed.len(), 20);
        let rel = index.match_slot(&mut built, &mixed, 1, (42, 77), meta).unwrap();
        assert_eq!(mixed[1 + rel].id, 420);
        mixed.swap(1, 1 + rel);
        index.on_swap(1, 1 + rel);
        let rel2 = index.match_slot(&mut built, &mixed, 2, (42, 77), meta).unwrap();
        assert_eq!(mixed[2 + rel2].id, 421);
        mixed.swap(2, 2 + rel2);
        index.on_swap(2, 2 + rel2);
        let rel_ptr = index.match_slot(&mut built, &mixed, 3, (9999, 77), meta).unwrap();
        assert_eq!(mixed[3 + rel_ptr].id, 501);
        mixed.swap(3, 3 + rel_ptr);
        index.on_swap(3, 3 + rel_ptr);
        assert_eq!(index.match_slot(&mut built, &mixed, 4, (500, 9999), meta), None);

        index.trim_unused();
        assert_eq!(index.key_head.capacity(), 0);
        assert_eq!(index.old_pos.capacity(), 0);
    }
}
