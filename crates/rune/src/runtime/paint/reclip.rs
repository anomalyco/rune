//! Outer-clip edge checks and patching for `PaintKeep` subtree reuse when an enclosing clipped
//! or scrollable container resizes without moving an interior subtree's own geometry.

use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::runtime::paint::inh::InhCold;
use crate::runtime::rect::intersect;

/// Clip edge magnitude at or past which an edge represents open `NO_CLIP` and never shifts.
pub(super) const OPEN_EDGE: f32 = 1e6;

/// Bitmask of axes whose outer logical or paint clip edge changed: bit 0 = X, bit 1 = Y.
#[inline(always)]
pub(super) fn changed_axes(old_c: [f32; 4], new_c: [f32; 4], old_pc: [f32; 4], new_pc: [f32; 4]) -> u8 {
    let x = old_c[0].to_bits() != new_c[0].to_bits()
        || old_c[2].to_bits() != new_c[2].to_bits()
        || old_pc[0].to_bits() != new_pc[0].to_bits()
        || old_pc[2].to_bits() != new_pc[2].to_bits();
    let y = old_c[1].to_bits() != new_c[1].to_bits()
        || old_c[3].to_bits() != new_c[3].to_bits()
        || old_pc[1].to_bits() != new_pc[1].to_bits()
        || old_pc[3].to_bits() != new_pc[3].to_bits();
    u8::from(x) | (u8::from(y) << 1)
}

/// True when node `i` may have its inherited paint clip overridden by an enclosing sticky band,
/// so `k.inh[parent]` does not faithfully capture its previous `pinh.paint_clip`.
#[inline(always)]
pub(super) fn blocked_by_sticky(rt: &RuntimeCore, i: usize) -> bool {
    rt.tree.has_sticky
        && (rt.tree.nodes[i].sticky.is_some()
            || rt.scroll.sticky_bands.iter().any(|b| Some(b.0) == rt.tree.nodes[i].parent()))
}

/// Bitmask of axes whose inherited hit or paint fade origin changed: bit 0 = X, bit 1 = Y.
#[inline(always)]
pub(super) fn fade_origin_changed_axes(
    old_fo: [f32; 4],
    new_fo: [f32; 4],
    old_pfo: [f32; 4],
    new_pfo: [f32; 4],
) -> u8 {
    let x = old_fo[0].to_bits() != new_fo[0].to_bits()
        || old_fo[2].to_bits() != new_fo[2].to_bits()
        || old_pfo[0].to_bits() != new_pfo[0].to_bits()
        || old_pfo[2].to_bits() != new_pfo[2].to_bits();
    let y = old_fo[1].to_bits() != new_fo[1].to_bits()
        || old_fo[3].to_bits() != new_fo[3].to_bits()
        || old_pfo[1].to_bits() != new_pfo[1].to_bits()
        || old_pfo[3].to_bits() != new_pfo[3].to_bits();
    u8::from(x) | (u8::from(y) << 1)
}

/// Shrinks `safe` away from the soft-edge fade bands defined by `(fade, origin)`.
#[inline(always)]
pub(super) fn inset_fade_safe(mut safe: [f32; 4], fade: [f32; 4], origin: [f32; 4]) -> [f32; 4] {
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
#[inline(always)]
pub(super) fn blocked_by_mask_or_fade(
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
pub(super) fn safe_with_old(safe: [f32; 4], old_c: [f32; 4], old_pc: [f32; 4]) -> [f32; 4] {
    intersect(safe, intersect(old_c, old_pc))
}

/// Updates an instance's clip edges when the outer paint clip changed (and shifts any inner clip
/// edges when also translating).
#[inline(always)]
pub(super) fn patch_instance_clip(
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
#[inline(always)]
pub(super) fn patch_inh_clips(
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
#[cfg(any(debug_assertions, test))]
#[inline(always)]
pub(super) fn near_coord(a: f32, b: f32, ref_mag: f32) -> bool {
    if !a.is_finite() || !b.is_finite() { return false; }
    let mag = a.abs().max(b.abs()).max(if ref_mag.is_finite() { ref_mag.abs() } else { 0.0 });
    let ulp = if mag < f32::MAX { mag.next_up() - mag } else { mag - mag.next_down() };
    (a - b).abs() <= 1e-4_f32.max(4.0 * ulp)
}

#[cfg(any(debug_assertions, test))]
#[inline(always)]
pub(super) fn near_rect(a: [f32; 4], b: [f32; 4], ref_r: [f32; 4], pow2: bool) -> bool {
    if pow2 { (0..4).all(|e| a[e].is_finite() && a[e] == b[e]) } else { (0..4).all(|e| near_coord(a[e], b[e], ref_r[e])) }
}

/// Shrinks `v` to `(v.len() * 3 / 2).max(floor)` when oversized, eliminating 4x double-hysteresis
/// across ping-ponged twin buffers.
#[inline]
pub(in crate::runtime::paint) fn shrink_tight_vec<T>(v: &mut Vec<T>, floor: usize) {
    let target = v.len().saturating_add(v.len() / 2).max(floor);
    if v.capacity() > target {
        v.shrink_to(target);
    }
}

/// Clears `v` and shrinks its capacity to `floor` when oversized.
#[inline]
pub(in crate::runtime::paint) fn shrink_tight_clear<T>(v: &mut Vec<T>, floor: usize) {
    v.clear();
    if v.capacity() > floor {
        v.shrink_to(floor);
    }
}

/// Shrinks `m` to `(m.len() * 3 / 2).max(floor)` when oversized.
#[inline]
pub(super) fn shrink_tight_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(
    m: &mut std::collections::HashMap<K, V, S>,
    floor: usize,
) {
    let target = m.len().saturating_add(m.len() / 2).max(floor);
    if m.capacity() > target {
        m.shrink_to(target);
    }
}

impl super::PaintRec {
    #[inline(always)]
    pub(super) fn fits(self) -> bool {
        (self.flags & super::REC_FLAG_FITS) != 0
    }

    #[inline(always)]
    pub(super) fn set_fits(&mut self, fits: bool) {
        if fits { self.flags |= super::REC_FLAG_FITS; } else { self.flags &= !super::REC_FLAG_FITS; }
    }

    #[inline(always)]
    pub(in crate::runtime::paint) fn own_hit(self) -> bool {
        (self.flags & super::REC_FLAG_OWN_HIT) != 0
    }

    #[inline(always)]
    pub(super) fn set_own_hit(&mut self, own_hit: bool) {
        if own_hit { self.flags |= super::REC_FLAG_OWN_HIT; } else { self.flags &= !super::REC_FLAG_OWN_HIT; }
    }

    #[inline(always)]
    pub(in crate::runtime::paint) fn range(self, extras: &[[u32; 2]], bit: u8) -> [u32; 2] {
        if (self.range_mask & bit) == 0 {
            [0, 0]
        } else {
            let off = (self.range_mask & (bit - 1)).count_ones() as usize;
            extras[self.extra_base as usize + off]
        }
    }

    #[cfg(all(test, debug_assertions))]
    #[inline(always)]
    pub(in crate::runtime::paint) fn range_mut<'a>(&self, extras: &'a mut [[u32; 2]], bit: u8) -> Option<&'a mut [u32; 2]> {
        if (self.range_mask & bit) == 0 {
            None
        } else {
            let off = (self.range_mask & (bit - 1)).count_ones() as usize;
            extras.get_mut(self.extra_base as usize + off)
        }
    }

    #[inline(always)]
    pub(in crate::runtime::paint) fn hits(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_HITS) }
    #[inline(always)]
    pub(in crate::runtime::paint) fn wheel(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_WHEEL) }
    #[inline(always)]
    pub(in crate::runtime::paint) fn overlay(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_OVERLAY) }
    #[inline(always)]
    pub(in crate::runtime::paint) fn help(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_HELP) }
    #[inline(always)]
    pub(in crate::runtime::paint) fn drop_hits(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_DROP) }
    #[inline(always)]
    pub(in crate::runtime::paint) fn pages(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_PAGES) }
    #[inline(always)]
    pub(in crate::runtime::paint) fn images(self, extras: &[[u32; 2]]) -> [u32; 2] { self.range(extras, super::RANGE_IMAGES) }

    /// Start offsets `[hits, wheel, overlay, help, drop, pages, images]` for rebasing descendants.
    #[inline]
    pub(super) fn extra_starts(self, extras: &[[u32; 2]]) -> [u32; 7] {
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

    /// Packs non-empty secondary ranges into `extras`, always preserving `hits` whenever `help`
    /// or `drop` is non-empty so hit-sequence rebasing has the exact `hits[0]` base.
    #[inline]
    pub(super) fn store_ranges(&mut self, extras: &mut Vec<[u32; 2]>, ranges: [[u32; 2]; 7]) {
        const BITS: [u8; 7] = [
            super::RANGE_HITS, super::RANGE_WHEEL, super::RANGE_OVERLAY,
            super::RANGE_HELP, super::RANGE_DROP, super::RANGE_PAGES, super::RANGE_IMAGES,
        ];
        let mut mask = 0u8;
        for (bit, r) in BITS.into_iter().zip(ranges) {
            if r[1] > r[0] { mask |= bit; }
        }
        if (mask & (super::RANGE_HELP | super::RANGE_DROP)) != 0 {
            mask |= super::RANGE_HITS;
        }
        if mask == 0 {
            self.extra_base = super::NONE;
            self.range_mask = 0;
            return;
        }
        self.extra_base = extras.len() as u32;
        self.range_mask = mask;
        for (bit, r) in BITS.into_iter().zip(ranges) {
            if (mask & bit) != 0 { extras.push(r); }
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rebase(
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
        let sh = |a: [u32; 2], from: u32, to: usize| a.map(|v| v - from + to as u32);
        let extra_base = if self.range_mask == 0 {
            super::NONE
        } else {
            let new_base = cur_extras.len() as u32;
            let mut src = self.extra_base as usize;
            let mut rem = self.range_mask;
            while rem != 0 {
                let idx = rem.trailing_zeros() as usize;
                cur_extras.push(sh(prev_extras[src], root_starts[idx], b[idx + 1]));
                src += 1;
                rem &= rem - 1;
            }
            new_base
        };
        super::PaintRec {
            up,
            inh,
            end: self.end - o as u32 + i as u32,
            inst: sh(self.inst, root_inst0, b[0]),
            extra_base,
            capture_slot: if self.capture_slot == 0 { 0 } else { super::super::retained::keep::ACTIVE_CAPTURE_SLOT },
            ..self
        }
    }

    /// Subtracts retained-capture start offsets `[hits, wheel, overlay, help, drop]` from every
    /// present hit-list range in `extras` (leaving `pages` and `images` untouched).
    #[inline]
    pub(in crate::runtime::paint) fn rebase_retained_hit_ranges(&self, extras: &mut [[u32; 2]], bases: [u32; 5]) {
        let mut rem = self.range_mask & super::RANGE_HIT_ANY;
        if rem == 0 { return; }
        let mut slot = self.extra_base as usize;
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
    pub(in crate::runtime::paint) fn clamp_retained_hit_ends(&self, extras: &mut [[u32; 2]], ends: [u32; 5]) {
        let mut rem = self.range_mask & super::RANGE_HIT_ANY;
        if rem == 0 { return; }
        let mut slot = self.extra_base as usize;
        while rem != 0 {
            let idx = rem.trailing_zeros() as usize;
            let r = &mut extras[slot];
            r[1] = r[1].min(ends[idx]);
            slot += 1;
            rem &= rem - 1;
        }
    }
}

impl super::PaintKeep {
    /// Invalidates cached keep records so the next paint repaints fresh rather than copying
    /// against discarded side buffers (such as cleared `marks`).
    #[inline]
    pub(in crate::runtime) fn invalidate(&mut self) {
        self.off_once = true;
        self.key = None;
    }

    /// Releases excess capacity in `PaintKeep`'s live record arrays (1.5x target, 64 floor) and
    /// trims cleared previous-frame twins: on periodic active `trim_unused` (`idle_rest = false`),
    /// cleared twins keep 1.5x of the current working set so steady scenes avoid 30s sawtooth
    /// reallocations while post-spike scenes shrink immediately; on idle `rest` (`idle_rest = true`),
    /// cleared twins drop to tight 64/0 floors.
    pub(in crate::runtime) fn rest(
        &mut self,
        live_nodes: usize,
        live_inst: usize,
        live_hits: (usize, usize),
        live_marks: usize,
        idle_rest: bool,
    ) {
        let twin_target = |len: usize, floor: usize| {
            if idle_rest { floor } else { len.saturating_add(len / 2).max(floor) }
        };
        let node_floor = twin_target(live_nodes, 64);
        let recs_floor = twin_target(self.recs.len().max(live_nodes), 64);
        let extras_floor = twin_target(self.rec_extras.len(), 64);
        let shift_floor = twin_target(self.shift.len().max(live_nodes), 64);
        let pages_floor = twin_target(self.pages.len(), 64);
        let images_floor = twin_target(self.images.len(), 64);
        let dot_floor = twin_target(self.dot_cycles.len(), 16);
        let inst_floor = twin_target(live_inst, 64);
        let hits_floor = twin_target(live_hits.0, 64);
        let wheel_floor = twin_target(live_hits.1, 32);
        shrink_tight_vec(&mut self.recs, 64);
        shrink_tight_vec(&mut self.rec_extras, 64);
        shrink_tight_vec(&mut self.shift, 64);
        shrink_tight_vec(&mut self.pages, 64);
        shrink_tight_vec(&mut self.images, 64);
        shrink_tight_vec(&mut self.dot_cycles, 16);
        shrink_tight_vec(&mut self.moved, 64);
        shrink_tight_clear(&mut self.prev, recs_floor);
        shrink_tight_clear(&mut self.prev_rec_extras, extras_floor);
        shrink_tight_clear(&mut self.prev_shift, shift_floor);
        shrink_tight_clear(&mut self.prev_pages, pages_floor);
        shrink_tight_clear(&mut self.prev_images, images_floor);
        shrink_tight_clear(&mut self.prev_dot_cycles, dot_floor);
        shrink_tight_clear(&mut self.instances, inst_floor);
        if live_marks > 0 {
            shrink_tight_clear(&mut self.marks, twin_target(live_marks, 64));
        } else {
            self.marks = Vec::new();
        }
        shrink_tight_clear(&mut self.hits, hits_floor);
        shrink_tight_clear(&mut self.wheel, wheel_floor);
        shrink_tight_clear(&mut self.overlay, 32);
        shrink_tight_clear(&mut self.help, 32);
        shrink_tight_clear(&mut self.drop, 32);
        shrink_tight_clear(&mut self.drawn, node_floor);
        shrink_tight_clear(&mut self.drawn_scale, node_floor);
        shrink_tight_clear(&mut self.inh, node_floor);
        shrink_tight_clear(&mut self.inh_cold, 32);
        shrink_tight_clear(&mut self.sticky_frame, 32);
        self.seen.shrink_tight_clear(node_floor);
        for v in [
            &mut self.moved_at,
            &mut self.clean,
            &mut self.fits,
            &mut self.ranged,
            &mut self.keep_at,
            &mut self.lifted_excl,
        ] {
            shrink_tight_clear(v, node_floor);
        }
        for v in [&mut self.old, &mut self.end] { shrink_tight_clear(v, node_floor); }
        shrink_tight_clear(&mut self.own_at, node_floor);
        shrink_tight_clear(&mut self.open, 64);
        shrink_tight_clear(&mut self.open_starts, 64);
        self.fits_stamp = None;
        self.base_cache = None;
        self.by_id.clear();
        shrink_tight_map(&mut self.by_id, if idle_rest { 0 } else { 64 });
        self.retained.rest(idle_rest);
        #[cfg(debug_assertions)]
        {
            shrink_tight_clear(&mut self.verify, node_floor);
            shrink_tight_clear(&mut self.verify_shift, node_floor);
        }
        self.cycles.rest();
    }

    /// O(1) retained heap bytes of `PaintKeep`'s swap arenas, hit/geometry buffers, and scan tables.
    #[inline]
    pub(in crate::runtime) fn retained_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
        #[cfg(debug_assertions)] let dbg = vb(&self.verify) + vb(&self.verify_shift);
        #[cfg(not(debug_assertions))] let dbg = 0;
        vb(&self.instances) + vb(&self.marks)
            + vb(&self.recs) + vb(&self.prev) + vb(&self.rec_extras) + vb(&self.prev_rec_extras)
            + vb(&self.shift) + vb(&self.prev_shift)
            + vb(&self.hits) + vb(&self.wheel) + vb(&self.overlay) + vb(&self.help) + vb(&self.drop)
            + vb(&self.drawn) + vb(&self.drawn_scale) + self.seen.heap_bytes() + vb(&self.inh) + vb(&self.inh_cold) + vb(&self.sticky_frame)
            + vb(&self.pages) + vb(&self.prev_pages) + vb(&self.images) + vb(&self.prev_images) + vb(&self.dot_cycles) + vb(&self.prev_dot_cycles)
            + vb(&self.moved) + vb(&self.moved_at) + self.prev_focus.as_ref().map_or(0, String::capacity)
            + vb(&self.old) + vb(&self.end) + vb(&self.clean) + vb(&self.fits) + vb(&self.ranged) + vb(&self.own_at) + vb(&self.keep_at) + vb(&self.lifted_excl) + vb(&self.open) + vb(&self.open_starts)
            + self.by_id.capacity().saturating_mul(std::mem::size_of::<(rune_motion::NodeId, u32)>() + 1)
            + self.retained.retained_bytes()
            + dbg
    }

    /// Drops all retained paint-keep swap arenas, records, and scratch buffers when the window
    /// releases its GPU while hidden (`RuntimeCore::release_hidden`), preserving frame/cycle
    /// counters and debug/test verification flags.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) fn release_hidden(&mut self) {
        let frame = self.frame;
        let mut cycles = std::mem::take(&mut self.cycles);
        cycles.rest();
        #[cfg(debug_assertions)]
        let (check_mismatches, verify_mismatches, strict_check) =
            (self.check_mismatches, self.verify_mismatches, self.strict_check);
        #[cfg(any(test, debug_assertions))]
        let force_copy = self.force_copy;
        #[cfg(test)]
        let allow_check_mismatch = self.allow_check_mismatch;
        *self = Self::default();
        self.frame = frame;
        self.cycles = cycles;
        #[cfg(debug_assertions)]
        {
            self.check_mismatches = check_mismatches;
            self.verify_mismatches = verify_mismatches;
            self.strict_check = strict_check;
        }
        #[cfg(any(test, debug_assertions))]
        {
            self.force_copy = force_copy;
        }
        #[cfg(test)]
        {
            self.allow_check_mismatch = allow_check_mismatch;
        }
    }
}

pub(in crate::runtime::paint) fn rest_paint_state(
    ps: &mut crate::runtime::paint::state::PaintState,
    live_nodes: usize,
    live_inst: usize,
    live_hits: (usize, usize),
    live_marks: usize,
    idle_rest: bool,
    tree: &crate::runtime::types::TreeState,
) {
    use crate::runtime::rest::{shrink_map, shrink_set};
    shrink_tight_vec(&mut ps.inh_scratch, 64);
    shrink_tight_vec(&mut ps.inh_cold, 32);
    shrink_tight_vec(&mut ps.drawn, 64);
    shrink_tight_vec(&mut ps.element_shaders, 16);
    shrink_tight_vec(&mut ps.layer_masks, 16);
    shrink_tight_vec(&mut ps.layer_motion_blurs, 16);
    shrink_tight_vec(&mut ps.layer_scroll_fade_blurs, 16);
    shrink_tight_vec(&mut ps.backdrop_filters, 16);
    shrink_tight_vec(&mut ps.open_sfb_exempt, 8);
    for v in [&mut ps.row_dy, &mut ps.row_h, &mut ps.row_mask, &mut ps.drawn_scale] { shrink_tight_vec(v, 64); }
    ps.edge_top.retain(|id, _| tree.node_index.contains_key(id));
    shrink_map(&mut ps.edge_top, 32);
    ps.seen.shrink_tight(64);
    shrink_tight_vec(&mut ps.turn_scratch, 16);
    shrink_tight_vec(&mut ps.unturned_drawn, 16);
    shrink_tight_vec(&mut ps.self_origin_delta, 16);
    shrink_tight_vec(&mut ps.offset_snap_now, 16);
    shrink_tight_vec(&mut ps.row_lifts, 16);
    shrink_tight_vec(&mut ps.layer_paint_order, 32);
    shrink_tight_vec(&mut ps.lifted_anchors, 16);
    shrink_tight_vec(&mut ps.dissolve_scratch, 32);
    shrink_tight_clear(&mut ps.glyph_scratch, 64);
    shrink_tight_clear(&mut ps.deco_scratch, 32);
    shrink_tight_clear(&mut ps.piece_spans_scratch, 32);
    shrink_tight_clear(&mut ps.pill_icons_scratch, 16);
    shrink_tight_clear(&mut ps.pill_images_scratch, 16);
    for v in [&mut ps.bare_scratch, &mut ps.bare_all_scratch] { shrink_tight_clear(v, 16); }
    shrink_tight_clear(&mut ps.pages_scratch, 16);
    shrink_tight_clear(&mut ps.quad_inst_scratch, 64);
    shrink_tight_clear(&mut ps.extra_carets_scratch, 8);
    for v in [&mut ps.order_first, &mut ps.order_next, &mut ps.order_base_rank] { shrink_tight_clear(v, 32); }
    for v in [&mut ps.order_lifted, &mut ps.order_above] { shrink_tight_clear(v, 16); }
    shrink_tight_clear(&mut ps.order_ranks, 32);
    shrink_tight_clear(&mut ps.order_lifted_pos, 32);
    shrink_tight_vec(&mut ps.layer_scratch, 32);
    for v in [&mut ps.cache_live_scratch, &mut ps.cache_check_scratch, &mut ps.cache_inside_scratch] { v.shrink_tight(32); }
    shrink_tight_vec(&mut ps.cache_paint_scratch, 32);
    shrink_tight_vec(&mut ps.materials, 16);
    shrink_tight_vec(&mut ps.web_images, 16);
    shrink_tight_vec(&mut ps.native_views, 16);
    shrink_tight_vec(&mut ps.ca_dot_candidates, 16);
    shrink_tight_vec(&mut ps.host_dot_cycles, 16);
    shrink_tight_vec(&mut ps.wayland_material_blurs, 16);
    shrink_tight_vec(&mut ps.material_fallbacks, 16);
    shrink_tight_vec(&mut ps.icon_aprons, 16);
    shrink_tight_vec(&mut ps.pixel_probes, 16);
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    shrink_tight_vec(&mut ps.windows_material_draws, 16);
    if let Some(rank) = ps.paint_rank.as_mut() { shrink_tight_vec(rank, 64); }
    shrink_map(&mut ps.node_caches, 16);
    shrink_map(&mut ps.text_rows, 16);
    shrink_map(&mut ps.static_scales, 16);
    shrink_map(&mut ps.icon_anim_clocks, 16);
    shrink_map(&mut ps.last_anchor_targets, 16);
    ps.unresolved_anchor_warnings.retain(|(path, _)| {
        tree.path_ids.get(path.as_str()).is_some_and(|id| tree.node_index.contains_key(id))
    });
    while ps.unresolved_anchor_warnings.len() > crate::runtime::paint::state::MAX_UNRESOLVED_ANCHOR_WARNINGS {
        let Some(victim) = ps.unresolved_anchor_warnings.iter().next().cloned() else { break };
        ps.unresolved_anchor_warnings.remove(&victim);
    }
    shrink_set(&mut ps.unresolved_anchor_warnings, 16);
    ps.pixel_snap.rest(&tree.node_index);
    if idle_rest {
        ps.text_quads.rest(true, |id| {
            tree.node_index.get(&id).is_some_and(|&i| ps.seen.get(i).copied().unwrap_or(false))
        });
    } else {
        ps.text_quads.trim_unused(
            |id| tree.node_index.contains_key(&id),
            |id| tree.node_index.get(&id).is_some_and(|&i| ps.seen.get(i).copied().unwrap_or(false)),
        );
    }
    ps.gradient_glyphs.rest();
    ps.fast.rest(tree);
    ps.keep.rest(live_nodes, live_inst, live_hits, live_marks, idle_rest);
}
