//! Outer-clip edge checks and patching for `PaintKeep` subtree reuse when an enclosing clipped
//! or scrollable container resizes without moving an interior subtree's own geometry.

use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::runtime::paint::inh::InhCold;
use crate::runtime::rect::intersect;

#[path = "reclip/rest.rs"]
#[doc(hidden)] pub mod rest;

#[doc(hidden)] pub use rest::shrink_live_vec;
#[doc(hidden)] pub use rest::{
    headroom_for, rest_paint_state, shrink_tight_clear, shrink_tight_vec,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use rest::{LARGE_ALLOC_BYTES, headroom_1_125};

/// Clip edge magnitude at or past which an edge represents open `NO_CLIP` and never shifts.
#[doc(hidden)] pub const OPEN_EDGE: f32 = 1e6;

/// Bitmask of outer logical or paint clip edges that changed: bit `e` = edge `e` (0=L, 1=T, 2=R, 3=B).
#[inline(always)]
#[doc(hidden)] pub fn changed_edges(old_c: [f32; 4], new_c: [f32; 4], old_pc: [f32; 4], new_pc: [f32; 4]) -> u8 {
    let mut mask = 0u8;
    for e in 0..4 {
        if old_c[e].to_bits() != new_c[e].to_bits() || old_pc[e].to_bits() != new_pc[e].to_bits() {
            mask |= 1 << e;
        }
    }
    mask
}

/// True when node `i` may have its inherited paint clip overridden by an enclosing sticky band,
/// so `k.inh[parent]` does not faithfully capture its previous paint clip.
#[inline(always)]
#[doc(hidden)] pub fn blocked_by_sticky(rt: &RuntimeCore, i: usize) -> bool {
    rt.tree.has_sticky
        && (rt.tree.node(i).sticky.is_some()
            || (rt.scroll.sticky_frame.has_below_sticky_x()
                && rt.scroll.sticky_frame.sticky_x_ancestor_mask(i) != 0)
            || rt.tree.node(i).parent().is_some_and(|p| crate::runtime::scroll::edge::sticky_band_for(&rt.scroll.sticky_bands, p).is_some()))
}

/// Bitmask of inherited hit or paint fade-origin edges that changed: bit `e` = edge `e` (0=L, 1=T, 2=R, 3=B).
#[inline(always)]
#[doc(hidden)] pub fn fade_origin_changed_edges(
    old_fo: [f32; 4],
    new_fo: [f32; 4],
    old_pfo: [f32; 4],
    new_pfo: [f32; 4],
) -> u8 {
    let mut mask = 0u8;
    for e in 0..4 {
        if old_fo[e].to_bits() != new_fo[e].to_bits() || old_pfo[e].to_bits() != new_pfo[e].to_bits() {
            mask |= 1 << e;
        }
    }
    mask
}

/// Shrinks `safe` away from the soft-edge fade bands defined by `(fade, origin)`.
#[inline(always)]
#[doc(hidden)] pub fn inset_fade_safe(mut safe: [f32; 4], fade: [f32; 4], origin: [f32; 4]) -> [f32; 4] {
    let w = fade.map(crate::runtime::paint::soft_edges::fade_extent);
    if w[0] > 0.0 { safe[0] = safe[0].max(origin[0] + w[0]); }
    if w[1] > 0.0 { safe[1] = safe[1].max(origin[1] + w[1]); }
    if w[2] > 0.0 { safe[2] = safe[2].min(origin[2] - w[2]); }
    if w[3] > 0.0 { safe[3] = safe[3].min(origin[3] - w[3]); }
    safe
}

/// True when visible outer-clip or fade-origin reuse is unsafe because `round_clip_corners`
/// (`fade[3]`) or a moving faded edge in `pack_fade` (`fade[2]`) couples emitted instance metadata
/// to the clip rect. `pack_fade` computes each edge independently from `clip[e]`, `width[e]`, and
/// `origin[e]`, so an orthogonal fade stays reusable, and a moving faded edge stays bit-exact when
/// the subtree has no inner clip or layer and `clip[e] == origin[e]` on both frames (`distance == 0`)
/// while `shift::plan` keeps `sr.bounds` strictly clear of both old and new fade bands.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn blocked_by_mask_or_fade(
    pcold: &InhCold,
    (old_c, new_c): ([f32; 4], [f32; 4]),
    (old_pc, new_pc): ([f32; 4], [f32; 4]),
    (old_fo, old_pfo): ([f32; 4], [f32; 4]),
    no_inner_clip_or_layer: bool,
) -> bool {
    if pcold.rounded.is_some() {
        return true;
    }
    (0..4).any(|e| {
        let origin_changed = old_fo[e].to_bits() != pcold.fade_origin[e].to_bits()
            || old_pfo[e].to_bits() != pcold.paint_fade_origin[e].to_bits();
        let clip_edge_changed = old_pc[e].to_bits() != new_pc[e].to_bits()
            || old_c[e].to_bits() != new_c[e].to_bits();
        if !origin_changed && !clip_edge_changed {
            return false;
        }
        if origin_changed && !no_inner_clip_or_layer {
            return true;
        }
        let has_paint_fade = pcold.paint_fade[e] != 0.0;
        let has_hit_fade = pcold.fade[e] != 0.0;
        if !has_paint_fade && !has_hit_fade {
            return false;
        }
        if !no_inner_clip_or_layer {
            return true;
        }
        let paint_ok = !has_paint_fade
            || (old_pc[e].is_finite()
                && new_pc[e].is_finite()
                && old_pc[e] == old_pfo[e]
                && new_pc[e] == pcold.paint_fade_origin[e]);
        let hit_ok = !has_hit_fade
            || (old_c[e].is_finite()
                && new_c[e].is_finite()
                && old_c[e] == old_fo[e]
                && new_c[e] == pcold.fade_origin[e]);
        !(paint_ok && hit_ok)
    })
}

/// Shrinks `safe` to also stay inside the previous outer clips when any outer clip edge moved.
#[inline(always)]
#[doc(hidden)] pub fn safe_with_old(safe: [f32; 4], old_c: [f32; 4], old_pc: [f32; 4]) -> [f32; 4] {
    intersect(safe, intersect(old_c, old_pc))
}

/// Updates an instance's clip edges when the outer paint clip changed (and shifts any inner clip
/// edges when also translating).
#[inline(always)]
#[doc(hidden)] pub fn patch_instance_clip(
    q: &mut Instance,
    old_pc: [f32; 4],
    new_pc: [f32; 4],
    has_inner: bool,
    shift_x: f32,
    shift_y: f32,
) {
    for e in 0..4 {
        if q.clip[e].to_bits() == old_pc[e].to_bits() {
            q.clip[e] = new_pc[e];
        } else if has_inner && q.clip[e].abs() < OPEN_EDGE {
            q.clip[e] += if e % 2 == 0 { shift_x } else { shift_y };
        }
    }
}

/// Updates a visible descendant's stored `clip` / `paint_clip` edges when the outer clip changed.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn patch_inh_clips(
    clip: &mut [f32; 4],
    paint_clip: &mut [f32; 4],
    old_c: [f32; 4],
    new_c: [f32; 4],
    old_pc: [f32; 4],
    new_pc: [f32; 4],
    has_inner: bool,
    shift_x: f32,
    shift_y: f32,
) {
    for e in 0..4 {
        let delta = if e % 2 == 0 { shift_x } else { shift_y };
        if clip[e].to_bits() == old_c[e].to_bits() {
            clip[e] = new_c[e];
        } else if has_inner && clip[e].abs() < OPEN_EDGE {
            clip[e] += delta;
        }
        if paint_clip[e].to_bits() == old_pc[e].to_bits() {
            paint_clip[e] = new_pc[e];
        } else if has_inner && paint_clip[e].abs() < OPEN_EDGE {
            paint_clip[e] += delta;
        }
    }
}

/// Fractional-scale rounding tolerance for `check_shifted`: preserves the `1e-4` pt floor near
/// the origin and scales by 4 `f32` ULPs of the dominant coordinate magnitude so ordinary rounding
/// on large coordinates does not false-trip while real subpixel shifts remain rejected.
#[cfg(any(debug_assertions, any(test, feature = "test-helpers")))]
#[inline(always)]
#[doc(hidden)] pub fn near_coord(a: f32, b: f32, ref_mag: f32) -> bool {
    if !a.is_finite() || !b.is_finite() { return false; }
    let mag = a.abs().max(b.abs()).max(if ref_mag.is_finite() { ref_mag.abs() } else { 0.0 });
    let ulp = if mag < f32::MAX { mag.next_up() - mag } else { mag - mag.next_down() };
    (a - b).abs() <= 1e-4_f32.max(4.0 * ulp)
}

#[cfg(any(debug_assertions, any(test, feature = "test-helpers")))]
#[inline(always)]
#[doc(hidden)] pub fn near_rect(a: [f32; 4], b: [f32; 4], ref_r: [f32; 4], pow2: bool) -> bool {
    if pow2 { (0..4).all(|e| a[e].is_finite() && a[e] == b[e]) } else { (0..4).all(|e| near_coord(a[e], b[e], ref_r[e])) }
}

impl super::PaintRec {
    #[inline(always)]
    #[doc(hidden)] pub const fn pack_extra_base_and_slot(extra_base: u32, capture_slot: u8) -> u32 {
        (extra_base & super::EXTRA_BASE_MASK) | ((capture_slot as u32) << super::CAPTURE_SLOT_SHIFT)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn extra_base(self) -> u32 {
        self.extra_base_and_slot & super::EXTRA_BASE_MASK
    }

    #[inline(always)]
    fn set_extra_base(&mut self, base: u32) {
        debug_assert!(base <= super::EXTRA_NONE);
        self.extra_base_and_slot =
            (self.extra_base_and_slot & !super::EXTRA_BASE_MASK) | (base & super::EXTRA_BASE_MASK);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn capture_slot(self) -> u8 {
        (self.extra_base_and_slot >> super::CAPTURE_SLOT_SHIFT) as u8
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_capture_slot(&mut self, slot: u8) {
        self.extra_base_and_slot =
            (self.extra_base_and_slot & super::EXTRA_BASE_MASK) | (u32::from(slot) << super::CAPTURE_SLOT_SHIFT);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn keep(self) -> bool {
        (self.flags & super::REC_FLAG_KEEP) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_keep(&mut self, keep: bool) {
        if keep { self.flags |= super::REC_FLAG_KEEP; } else { self.flags &= !super::REC_FLAG_KEEP; }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_elided(self) -> bool {
        (self.flags & super::REC_FLAG_TEXT_ELIDED) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_text_elided(&mut self, elided: bool) {
        if elided { self.flags |= super::REC_FLAG_TEXT_ELIDED; } else { self.flags &= !super::REC_FLAG_TEXT_ELIDED; }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_marker(self) -> bool {
        (self.flags & super::REC_FLAG_HAS_MARKER) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_has_marker(&mut self, has_marker: bool) {
        if has_marker { self.flags |= super::REC_FLAG_HAS_MARKER; } else { self.flags &= !super::REC_FLAG_HAS_MARKER; }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn sub_err(self) -> bool {
        (self.flags & super::REC_FLAG_SUB_ERR) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_sub_err(&mut self, sub_err: bool) {
        if sub_err { self.flags |= super::REC_FLAG_SUB_ERR; } else { self.flags &= !super::REC_FLAG_SUB_ERR; }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn fits(self) -> bool {
        (self.flags & super::REC_FLAG_FITS) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_fits(&mut self, fits: bool) {
        if fits { self.flags |= super::REC_FLAG_FITS; } else { self.flags &= !super::REC_FLAG_FITS; }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn own_hit(self) -> bool {
        (self.flags & super::REC_FLAG_OWN_HIT) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_own_hit(&mut self, own_hit: bool) {
        if own_hit { self.flags |= super::REC_FLAG_OWN_HIT; } else { self.flags &= !super::REC_FLAG_OWN_HIT; }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn kept_copy(self) -> bool {
        (self.flags & super::REC_FLAG_KEPT_COPY) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_kept_copy(&mut self, kept: bool) {
        if kept { self.flags |= super::REC_FLAG_KEPT_COPY; } else { self.flags &= !super::REC_FLAG_KEPT_COPY; }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn range(self, extras: &[[u32; 2]], bit: u8) -> [u32; 2] {
        if (self.range_mask & bit) == 0 {
            [0, 0]
        } else {
            let off = (self.range_mask & (bit - 1)).count_ones() as usize;
            extras[self.extra_base() as usize + off]
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn range_mut<'a>(&self, extras: &'a mut [[u32; 2]], bit: u8) -> Option<&'a mut [u32; 2]> {
        if (self.range_mask & bit) == 0 {
            None
        } else {
            let off = (self.range_mask & (bit - 1)).count_ones() as usize;
            extras.get_mut(self.extra_base() as usize + off)
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn inst_end(self, extras: &[[u32; 2]]) -> u32 {
        if self.inst_len == super::INST_LEN_OVERFLOW {
            self.range(extras, super::RANGE_GLYPHS)[1]
        } else {
            self.inst_start + u32::from(self.inst_len)
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn inst_empty(self) -> bool { self.inst_len == 0 }

    #[inline(always)]
    #[doc(hidden)] pub fn inst(self, extras: &[[u32; 2]]) -> [u32; 2] {
        [self.inst_start, self.inst_end(extras)]
    }

    #[inline(always)]
    #[doc(hidden)] pub fn glyphs(self, extras: &[[u32; 2]]) -> u32 {
        if (self.range_mask & super::RANGE_GLYPHS) == 0 {
            0
        } else {
            self.range(extras, super::RANGE_GLYPHS)[0]
        }
    }

    /// Updates `inst_end` in place, spilling into `RANGE_GLYPHS` if `new_end - inst_start >= u16::MAX`.
    /// Returns `true` when `extra_base` was relocated to the end of `extras` (callers must clear
    /// `REC_FLAG_KEPT_COPY` on this record and every ancestor).
    #[must_use]
    #[inline]
    #[doc(hidden)] pub fn set_inst_end(&mut self, extras: &mut Vec<[u32; 2]>, new_end: u32) -> bool {
        let len = new_end.saturating_sub(self.inst_start);
        if len < u32::from(super::INST_LEN_OVERFLOW) {
            self.inst_len = len as u16;
            if let Some(slot) = self.range_mut(extras, super::RANGE_GLYPHS) {
                slot[1] = new_end;
            }
            return false;
        }
        self.inst_len = super::INST_LEN_OVERFLOW;
        if let Some(slot) = self.range_mut(extras, super::RANGE_GLYPHS) {
            slot[1] = new_end;
            return false;
        }
        if extras.len() >= super::EXTRA_NONE as usize {
            self.set_keep(false);
            self.inst_len = 0;
            return false;
        }
        let new_base = extras.len() as u32;
        if self.range_mask != 0 {
            let count = self.range_mask.count_ones() as usize;
            let src = self.extra_base() as usize;
            extras.extend_from_within(src..src + count);
        }
        extras.push([0, new_end]);
        self.set_extra_base(new_base);
        self.range_mask |= super::RANGE_GLYPHS;
        true
    }

    /// Shifts both `inst_start` and `inst_end` by `delta` without changing span length.
    #[inline]
    #[doc(hidden)] pub fn shift_inst(&mut self, extras: &mut [[u32; 2]], delta: isize) {
        self.inst_start = (self.inst_start as isize + delta) as u32;
        if self.inst_len == super::INST_LEN_OVERFLOW
            && let Some(slot) = self.range_mut(extras, super::RANGE_GLYPHS)
        {
            slot[1] = (slot[1] as isize + delta) as u32;
        }
    }

    /// Subtracts retained-capture instance base `base` from `[inst_start, inst_end]`.
    #[inline]
    #[doc(hidden)] pub fn sub_inst_base(&mut self, extras: &mut [[u32; 2]], base: u32) {
        let old_end = self.inst_end(extras);
        self.inst_start = self.inst_start.saturating_sub(base);
        let new_end = old_end.saturating_sub(base);
        let len = new_end.saturating_sub(self.inst_start);
        if len < u32::from(super::INST_LEN_OVERFLOW) {
            self.inst_len = len as u16;
        }
        if let Some(slot) = self.range_mut(extras, super::RANGE_GLYPHS) {
            slot[1] = new_end;
        }
    }

    /// Clamps `inst_end` to `max_end` on a closing retained capture root (shrinking never spills).
    #[inline]
    #[doc(hidden)] pub fn clamp_inst_end(&mut self, extras: &mut [[u32; 2]], max_end: u32) {
        let cur_end = self.inst_end(extras);
        let new_end = cur_end.min(max_end);
        let len = new_end.saturating_sub(self.inst_start);
        if len < u32::from(super::INST_LEN_OVERFLOW) {
            self.inst_len = len as u16;
        }
        if let Some(slot) = self.range_mut(extras, super::RANGE_GLYPHS) {
            slot[1] = new_end;
        }
    }

    /// Adjusts recorded instance indices after a folded layer removed its marker at `start`.
    #[inline]
    #[doc(hidden)] pub fn unmark_inst_after(&mut self, extras: &mut [[u32; 2]], start: usize) {
        let mut s = self.inst_start;
        let mut e = self.inst_end(extras);
        if s as usize > start { s -= 1; }
        if e as usize > start { e -= 1; }
        self.inst_start = s;
        let len = e.saturating_sub(s);
        if len < u32::from(super::INST_LEN_OVERFLOW) {
            self.inst_len = len as u16;
        }
        if let Some(slot) = self.range_mut(extras, super::RANGE_GLYPHS) {
            slot[1] = e;
        }
        if s < e && (e as usize) > start {
            self.set_keep(false);
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn hits(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_HITS) }
    #[inline(always)]
    #[doc(hidden)] pub fn wheel(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_WHEEL) }
    #[inline(always)]
    #[doc(hidden)] pub fn overlay(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_OVERLAY) }
    #[inline(always)]
    #[doc(hidden)] pub fn help(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_HELP) }
    #[inline(always)]
    #[doc(hidden)] pub fn drop_hits(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_DROP) }
    #[inline(always)]
    #[doc(hidden)] pub fn pages(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_PAGES) }
    #[inline(always)]
    #[doc(hidden)] pub fn images(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_IMAGES) }

    /// Start offsets `[hits, wheel, overlay, help, drop, pages, images]` for rebasing descendants.
    #[inline]
    #[doc(hidden)] pub fn extra_starts(self, extras: &[[u32; 2]]) -> [u32; 7] {
        [
            self.hits(extras)[0],
            self.wheel(extras)[0],
            self.overlay(extras)[0],
            self.help(extras)[0],
            self.drop_hits(extras)[0],
            self.pages(extras)[0],
            self.images(extras)[0],
        ]
    }

    /// Packs non-empty secondary ranges, non-zero `glyphs`, and overflowing `inst_end` into
    /// `extras`, always preserving `hits` whenever `help` or `drop` is non-empty.
    #[inline]
    #[doc(hidden)] pub fn store_ranges(
        &mut self,
        extras: &mut Vec<[u32; 2]>,
        ranges: [[u32; 2]; 7],
        glyphs: u32,
        inst_end: u32,
    ) {
        const BITS: [u8; 7] = [
            super::RANGE_HITS, super::RANGE_WHEEL, super::RANGE_OVERLAY,
            super::RANGE_HELP, super::RANGE_DROP, super::RANGE_PAGES, super::RANGE_IMAGES,
        ];
        let span = inst_end.saturating_sub(self.inst_start);
        let overflow = span >= u32::from(super::INST_LEN_OVERFLOW);
        self.inst_len = if overflow { super::INST_LEN_OVERFLOW } else { span as u16 };
        let mut mask = 0u8;
        for (bit, r) in BITS.into_iter().zip(ranges) {
            if r[1] > r[0] { mask |= bit; }
        }
        if (mask & (super::RANGE_HELP | super::RANGE_DROP)) != 0 {
            mask |= super::RANGE_HITS;
        }
        if glyphs > 0 || overflow {
            mask |= super::RANGE_GLYPHS;
        }
        if mask == 0 {
            self.set_extra_base(super::EXTRA_NONE);
            self.range_mask = 0;
            return;
        }
        if extras.len() >= super::EXTRA_NONE as usize {
            self.set_keep(false);
            self.set_extra_base(super::EXTRA_NONE);
            self.range_mask = 0;
            if overflow { self.inst_len = 0; }
            return;
        }
        self.set_extra_base(extras.len() as u32);
        self.range_mask = mask;
        for (bit, r) in BITS.into_iter().zip(ranges) {
            if (mask & bit) != 0 { extras.push(r); }
        }
        if (mask & super::RANGE_GLYPHS) != 0 {
            extras.push([glyphs, inst_end]);
        }
    }

    /// Rebases this record using precomputed subtree [`RebaseDeltas`], preserving `RANGE_GLYPHS`
    /// glyph counts verbatim and rebasing spilled `inst_end` when `inst_len == INST_LEN_OVERFLOW`.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)] pub fn rebase_with_deltas(
        self,
        deltas: &RebaseDeltas,
        prev_extras: &[[u32; 2]],
        cur_extras: &mut Vec<[u32; 2]>,
        up: u32,
        inh: u64,
        kept_copy: bool,
    ) -> Self {
        let overflow = self.inst_len == super::INST_LEN_OVERFLOW;
        let mut range_mask = self.range_mask;
        let mut inst_len = self.inst_len;
        let mut flags = if kept_copy {
            self.flags | super::REC_FLAG_KEPT_COPY
        } else {
            self.flags & !super::REC_FLAG_KEPT_COPY
        };
        let extra_base = if range_mask == 0 {
            super::EXTRA_NONE
        } else if cur_extras.len() >= super::EXTRA_NONE as usize {
            flags &= !super::REC_FLAG_KEEP;
            range_mask = 0;
            if overflow { inst_len = 0; }
            super::EXTRA_NONE
        } else {
            let new_base = cur_extras.len() as u32;
            let count = range_mask.count_ones() as usize;
            let src = self.extra_base() as usize;
            let src_slice = &prev_extras[src..src + count];
            if deltas.extras_zero && (!overflow || deltas.inst == 0) {
                cur_extras.extend_from_slice(src_slice);
            } else {
                let mut tmp = [[0u32; 2]; 8];
                let mut rem = range_mask & super::RANGE_STD_MASK;
                let mut out_i = 0usize;
                while rem != 0 {
                    let idx = rem.trailing_zeros() as usize;
                    let delta = deltas.extras[idx];
                    let pair = src_slice[out_i];
                    tmp[out_i] = [pair[0].wrapping_add(delta), pair[1].wrapping_add(delta)];
                    out_i += 1;
                    rem &= rem - 1;
                }
                if (range_mask & super::RANGE_GLYPHS) != 0 {
                    let pair = src_slice[out_i];
                    let new_end = if overflow { pair[1].wrapping_add(deltas.inst) } else { pair[1] };
                    tmp[out_i] = [pair[0], new_end];
                }
                cur_extras.extend_from_slice(&tmp[..count]);
            }
            new_base
        };
        let new_slot = if self.capture_slot() == 0 { 0 } else { super::super::retained::keep::ACTIVE_CAPTURE_SLOT };
        super::PaintRec {
            up,
            inh,
            end: self.end.wrapping_add(deltas.node),
            inst_start: self.inst_start.wrapping_add(deltas.inst),
            extra_base_and_slot: Self::pack_extra_base_and_slot(extra_base, new_slot),
            inst_len,
            range_mask,
            flags,
            ..self
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn rebase(
        self,
        root_inst0: u32,
        root_starts: [u32; 7],
        b: super::KeepBases,
        prev_extras: &[[u32; 2]],
        cur_extras: &mut Vec<[u32; 2]>,
        o: usize,
        i: usize,
        up: u32,
        inh: u64,
    ) -> Self {
        let deltas = RebaseDeltas::new(root_inst0, root_starts, b, o, i);
        self.rebase_with_deltas(&deltas, prev_extras, cur_extras, up, inh, false)
    }

    /// Subtracts retained-capture start offsets `[hits, wheel, overlay, help, drop]` from every
    /// present hit-list range in `extras` (leaving `pages`, `images`, and `glyphs` untouched).
    #[inline]
    #[doc(hidden)] pub fn rebase_retained_hit_ranges(&self, extras: &mut [[u32; 2]], bases: [u32; 5]) {
        let mut rem = self.range_mask & super::RANGE_HIT_ANY;
        if rem == 0 { return; }
        let mut slot = self.extra_base() as usize;
        while rem != 0 {
            let idx = rem.trailing_zeros() as usize;
            let b = bases[idx];
            let r = &mut extras[slot];
            r[0] = r[0].saturating_sub(b);
            r[1] = r[1].saturating_sub(b);
            slot += 1;
            rem &= rem - 1;
        }
    }

    /// Clamps closing ends of `[hits, wheel, overlay, help, drop]` to the capture start on a
    /// closing retained capture root.
    #[inline]
    #[doc(hidden)] pub fn clamp_retained_hit_ends(&self, extras: &mut [[u32; 2]], ends: [u32; 5]) {
        let mut rem = self.range_mask & super::RANGE_HIT_ANY;
        if rem == 0 { return; }
        let mut slot = self.extra_base() as usize;
        while rem != 0 {
            let idx = rem.trailing_zeros() as usize;
            let r = &mut extras[slot];
            r[1] = r[1].min(ends[idx]);
            slot += 1;
            rem &= rem - 1;
        }
    }
}

/// Precomputed wrapping index deltas for rebasing every [`super::PaintRec`] in a kept subtree.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct RebaseDeltas {
    node: u32,
    inst: u32,
    extras: [u32; 7],
    extras_zero: bool,
}

impl RebaseDeltas {
    #[inline(always)]
    #[doc(hidden)] pub fn new(
        root_inst0: u32,
        root_starts: [u32; 7],
        b: super::KeepBases,
        o: usize,
        i: usize,
    ) -> Self {
        let extras = core::array::from_fn(|idx| (b[idx + 1] as u32).wrapping_sub(root_starts[idx]));
        let extras_zero = extras == [0; 7];
        Self {
            node: (i as u32).wrapping_sub(o as u32),
            inst: (b[0] as u32).wrapping_sub(root_inst0),
            extras,
            extras_zero,
        }
    }
}

impl super::PaintKeep {
    /// Remaps `ShiftRec::origin_id` across `self.shift[i..i + len]` from `prev_shift_origins`
    /// into `shift_origins` using `origin_remap`, skipping the scan when `prev_shift_origins` is
    /// empty or already matches the leading prefix of `shift_origins` bit-for-bit, and skipping
    /// stores when `mapped == old`.
    #[inline]
    #[doc(hidden)] pub fn remap_shift_origins_range(&mut self, i: usize, len: usize) {
        let prev_len = self.prev_shift_origins.len();
        if prev_len == 0 || len == 0 { return; }
        let shared = prev_len.min(self.shift_origins.len());
        let id_prefix = if shared > 0 && (shared <= 64 || shared < len) {
            self.prev_shift_origins[..shared]
                .iter()
                .zip(&self.shift_origins[..shared])
                .take_while(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits))
                .count()
        } else {
            0
        };
        if id_prefix == prev_len { return; }
        let id_prefix = id_prefix as u32;
        let mut last = (0u32, 0u32);
        for ps in &mut self.shift[i..i + len] {
            let old = ps.origin_id;
            if old <= id_prefix { continue; }
            let mapped = if old == last.0 {
                last.1
            } else if let Some(&cached) = self.origin_remap.get(old as usize - 1) && cached != 0 {
                last = (old, cached);
                cached
            } else {
                let m = super::shift::intern_shift_origin(&mut self.shift_origins, self.prev_shift_origins[old as usize - 1]);
                if let Some(slot) = self.origin_remap.get_mut(old as usize - 1) { *slot = m; }
                last = (old, m);
                m
            };
            if mapped != old {
                ps.origin_id = mapped;
            }
        }
    }

    /// Invalidates cached keep records so the next paint repaints fresh rather than copying
    /// against discarded side buffers (such as cleared `marks`).
    #[inline]
    #[doc(hidden)] pub fn invalidate(&mut self) {
        self.off_once = true;
        self.key = None;
        self.clear_clean_inst_spans();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn has_key(&self) -> bool {
        self.key.is_some()
    }
}
