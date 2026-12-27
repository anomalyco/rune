//! Compact per-node storage for [`super::Scene`]: 28-byte [`LastPose`] with sparse
//! [`PresentedExtra`], 8-byte [`PresenceSlot`] backed by [`PresenceSlab`], and a dense recycled
//! [`HotTrackSlab`] (indexed by 4-byte `Node::hot_slot`) plus a `u16` presence bitmask backed by
//! a sparse cold-track table.

mod slab;

use super::*;

pub(super) use self::slab::{PresenceSlab, PresenceSlot};

pub(super) const HOT_TRACK_COUNT: usize = 4;

pub(super) const HOT_PROPS: [PropId; HOT_TRACK_COUNT] = [
    prop::OPACITY.id,
    prop::FRAME.id,
    prop::OFFSET.id,
    prop::PRESENCE.id,
];

pub(super) const HOT_TRACK_MASK: u16 = (1 << prop::OPACITY.id.0)
    | (1 << prop::FRAME.id.0)
    | (1 << prop::OFFSET.id.0)
    | (1 << prop::PRESENCE.id.0);

pub(super) const ALL_BUILTIN_MASK: u16 = (1 << B) - 1;
pub(super) const COLD_TRACK_MASK: u16 = ALL_BUILTIN_MASK & !HOT_TRACK_MASK;

const _: () = assert!(B < 16);
const _: () = assert!(prop::OPACITY.id.0 == 0);
const _: () = assert!(prop::FRAME.id.0 == 1);
const _: () = assert!(prop::OFFSET.id.0 == 2);
const _: () = assert!(prop::PRESENCE.id.0 == 10);

#[inline]
pub(super) const fn hot_track_index(p: PropId) -> Option<usize> {
    match p.0 {
        0 => Some(0),
        1 => Some(1),
        2 => Some(2),
        10 => Some(3),
        _ => None,
    }
}

#[inline]
pub(super) const fn cold_track_key(slot: u32, p: PropId) -> u64 {
    ((slot as u64) << 4) | (p.0 as u64)
}

#[inline]
pub(super) const fn split_cold_track_key(key: u64) -> (u32, PropId) {
    ((key >> 4) as u32, PropId((key & 0xf) as u16))
}

const LAST_PHASE_MASK: u8 = 0b11;
const LAST_PHASE_NONE: u8 = 0;
const LAST_PHASE_PRESENT: u8 = 1;
const LAST_PHASE_ENTERING: u8 = 2;
const LAST_PHASE_EXITING: u8 = 3;
const LAST_IN_FLOW: u8 = 1 << 2;
const LAST_HAS_EXTRA: u8 = 1 << 3;

/// Compact 28-byte snapshot of the non-derived fields of the last [`Presented`] frame.
/// Geometry (`rect`, `anchor`) and base visuals (`radius`, `fill`, `mask`) reconstruct from
/// `Node::{world, origin, visual}` and sparse `Scene::anchors` plus [`PresentedExtra`] entries
/// when non-default visuals, a mask, a pre-frame anchor change, or an exiting generation apply.
#[derive(Clone, Copy, Debug)]
pub(super) struct LastPose {
    pub(super) opacity: f32,
    pub(super) scale: f32,
    pub(super) rotate: f32,
    pub(super) blur: f32,
    pub(super) draw: f32,
    pub(super) flags: u32,
    bits: u8,
    cascaded_intent: u8,
}

const _: () = assert!(core::mem::size_of::<LastPose>() == 28);

impl LastPose {
    pub(super) const NONE: Self = Self {
        opacity: 1.0,
        scale: 1.0,
        rotate: 0.0,
        blur: 0.0,
        draw: 1.0,
        flags: 0,
        bits: LAST_PHASE_NONE,
        cascaded_intent: 0,
    };

    #[inline]
    pub(super) const fn from_presented_resting(opacity: f32, flags: u32) -> Self {
        Self {
            opacity,
            scale: 1.0,
            rotate: 0.0,
            blur: 0.0,
            draw: 1.0,
            flags,
            bits: LAST_PHASE_PRESENT | LAST_IN_FLOW,
            cascaded_intent: (((flags >> 8) & 0xff) | ((flags >> 16) & 0xff)) as u8,
        }
    }

    #[inline]
    pub(super) const fn is_presented(self) -> bool {
        (self.bits & LAST_PHASE_MASK) != LAST_PHASE_NONE
    }

    #[inline]
    pub(super) const fn in_flow(self) -> bool {
        (self.bits & LAST_IN_FLOW) != 0
    }

    #[inline]
    pub(super) const fn has_extra(self) -> bool {
        (self.bits & LAST_HAS_EXTRA) != 0
    }

    #[inline]
    pub(super) fn set_has_extra(&mut self) {
        self.bits |= LAST_HAS_EXTRA;
    }

    #[inline]
    pub(super) const fn phase_tag(self) -> u8 {
        self.bits & LAST_PHASE_MASK
    }

    #[inline]
    pub(super) const fn is_present(self) -> bool {
        self.phase_tag() == LAST_PHASE_PRESENT
    }

    #[inline]
    pub(super) const fn parent_intent_bits(self) -> u32 {
        if self.is_presented() {
            ((self.flags >> 8) & 0xff) | ((self.flags >> 16) & 0xff)
        } else {
            0
        }
    }

    #[inline]
    pub(super) const fn cascaded_intent_bits(self) -> u32 {
        if self.is_presented() { self.cascaded_intent as u32 } else { 0 }
    }

    #[inline]
    pub(super) fn from_presented(p: &Presented, has_extra: bool, cascaded_intent: u8) -> Self {
        let phase_bits = match p.phase {
            Phase::Present => LAST_PHASE_PRESENT,
            Phase::Entering => LAST_PHASE_ENTERING,
            Phase::Exiting { .. } => LAST_PHASE_EXITING,
        };
        let mut bits = phase_bits;
        if p.in_flow {
            bits |= LAST_IN_FLOW;
        }
        if has_extra {
            bits |= LAST_HAS_EXTRA;
        }
        Self {
            opacity: p.opacity,
            scale: p.transform.scale.x,
            rotate: p.transform.rotate,
            blur: p.blur,
            draw: p.draw,
            flags: p.flags,
            bits,
            cascaded_intent,
        }
    }
}

/// Sparse side entry stored on [`Scene::presented_extras`] only when a node's last presented
/// `radius`, `fill`, `mask`, `anchor`, or `Phase::Exiting { generation }` cannot be derived
/// directly from `Node`'s inline fields.
#[derive(Clone, Copy, Debug)]
pub(super) struct PresentedExtra {
    pub(super) radius: Corners,
    pub(super) fill: Color,
    pub(super) mask: Mask,
    pub(super) anchor: Vec2,
    pub(super) exiting_gen: u32,
}

/// Compact snapshot of a node's previous presented pose captured before `Scene::compute` so
/// unchanged cascaded descendants are detected without rebuilding a 160-byte [`Presented`].
#[derive(Clone, Copy)]
pub(super) struct PrevPaintPose {
    pub(super) last: LastPose,
    pub(super) extra: Option<PresentedExtra>,
    pub(super) world: Rect,
    pub(super) origin: Vec2,
    pub(super) rest: Rest,
    pub(super) scale: f32,
}

#[inline]
fn rect_bits_eq(a: Rect, b: Rect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
}

#[inline]
fn vec2_bits_eq(a: Vec2, b: Vec2) -> bool {
    a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits()
}

/// Bit-exact equivalence of every `Scene` field read by paint for a child only visited through an
/// ancestor cascade (`!own`), matching a full `presented_slot` comparison without reconstructing
/// [`Presented`] or calling `snap_rect` when `(origin, world)` and `scale` are unchanged.
/// Ignores transient `flags` except `ANIMATED | ANCESTOR_ANIMATED` when `cr.moving` is true.
///
/// Caller invariant: `cur.rect == snap_rect(Rect::new(co.x, co.y, cw.w, cw.h), cur_scale)`, and
/// when `cur_matches_base` is `true`, `cur`'s `radius`, `fill`, `mask`, and `anchor` match
/// `base_visual`, `Mask::default()`, and `(co, cw)` with `node_anchor` bitwise.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn same_paint_pose_compact(
    prev: &PrevPaintPose,
    cur: &Presented,
    cw: Rect,
    co: Vec2,
    cr: Rest,
    cur_scale: f32,
    base_visual: (Corners, Color),
    node_anchor: Vec2,
    exiting_gen_fallback: u32,
    cur_matches_base: bool,
) -> bool {
    const ANIM_MASK: u32 = flags::ANIMATED | flags::ANCESTOR_ANIMATED;
    let pl = prev.last;
    let pr = prev.rest;
    if !(rect_bits_eq(prev.world, cw)
        && vec2_bits_eq(prev.origin, co)
        && pr.origin_x.to_bits() == cr.origin_x.to_bits()
        && pr.origin_y.to_bits() == cr.origin_y.to_bits()
        && pr.moving == cr.moving
        && (!cr.moving
            || (pr.w.to_bits() == cr.w.to_bits()
                && pr.h.to_bits() == cr.h.to_bits()
                && pr.rest_x.to_bits() == cr.rest_x.to_bits()
                && pr.rest_y.to_bits() == cr.rest_y.to_bits()
                && (pl.flags & ANIM_MASK != 0) == (cur.flags & ANIM_MASK != 0)))
        && pl.opacity.to_bits() == cur.opacity.to_bits()
        && cur.transform.translate.x.to_bits() == 0
        && cur.transform.translate.y.to_bits() == 0
        && pl.scale.to_bits() == cur.transform.scale.x.to_bits()
        && pl.scale.to_bits() == cur.transform.scale.y.to_bits()
        && pl.rotate.to_bits() == cur.transform.rotate.to_bits()
        && pl.blur.to_bits() == cur.blur.to_bits()
        && pl.in_flow() == cur.in_flow
        && pl.draw.to_bits() == cur.draw.to_bits())
    {
        return false;
    }
    let phase_eq = match (pl.phase_tag(), cur.phase) {
        (LAST_PHASE_PRESENT, Phase::Present) | (LAST_PHASE_ENTERING, Phase::Entering) => true,
        (LAST_PHASE_EXITING, Phase::Exiting { generation }) => {
            generation == prev.extra.map_or(exiting_gen_fallback, |e| e.exiting_gen)
        }
        _ => false,
    };
    if !phase_eq {
        return false;
    }
    if cur_scale != prev.scale
        && !rect_bits_eq(
            snap_rect(Rect::new(prev.origin.x, prev.origin.y, prev.world.w, prev.world.h), prev.scale),
            cur.rect,
        )
    {
        return false;
    }
    match prev.extra {
        Some(e) => {
            vec2_bits_eq(e.anchor, cur.anchor)
                && arr4_bits_eq(e.radius.0, cur.radius.0)
                && color_bits_eq(e.fill, cur.fill)
                && arr4_bits_eq(e.mask.inset.0, cur.mask.inset.0)
                && arr4_bits_eq(e.mask.feather.0, cur.mask.feather.0)
        }
        None => {
            cur_matches_base
                || (vec2_bits_eq(
                    Vec2::new(
                        prev.origin.x + node_anchor.x * prev.world.w,
                        prev.origin.y + node_anchor.y * prev.world.h,
                    ),
                    cur.anchor,
                ) && arr4_bits_eq(base_visual.0.0, cur.radius.0)
                    && color_bits_eq(base_visual.1, cur.fill)
                    && mask_is_zero_bits(cur.mask))
        }
    }
}

/// Bit-exact specialization of [`same_paint_pose_compact`] for plain active nodes when
/// `prev.extra.is_none()` and `scale == prev.scale`, avoiding [`Presented`], `snap_rect`,
/// `visuals.get`, and `anchor` construction after the snapshot limit is reached.
#[inline]
pub(super) fn same_paint_pose_plain(
    prev: &PrevPaintPose,
    cw: Rect,
    co: Vec2,
    cr: Rest,
    opacity: f32,
    fl: u32,
) -> bool {
    const ANIM_MASK: u32 = flags::ANIMATED | flags::ANCESTOR_ANIMATED;
    let pl = prev.last;
    let pr = prev.rest;
    debug_assert!(prev.extra.is_none());
    rect_bits_eq(prev.world, cw)
        && vec2_bits_eq(prev.origin, co)
        && pr.origin_x.to_bits() == cr.origin_x.to_bits()
        && pr.origin_y.to_bits() == cr.origin_y.to_bits()
        && pr.moving == cr.moving
        && (!cr.moving
            || (pr.w.to_bits() == cr.w.to_bits()
                && pr.h.to_bits() == cr.h.to_bits()
                && pr.rest_x.to_bits() == cr.rest_x.to_bits()
                && pr.rest_y.to_bits() == cr.rest_y.to_bits()
                && (pl.flags & ANIM_MASK != 0) == (fl & ANIM_MASK != 0)))
        && pl.opacity.to_bits() == opacity.to_bits()
        && pl.scale.to_bits() == 1.0f32.to_bits()
        && pl.rotate.to_bits() == 0
        && pl.blur.to_bits() == 0
        && pl.in_flow()
        && pl.draw.to_bits() == 1.0f32.to_bits()
        && pl.phase_tag() == LAST_PHASE_PRESENT
}

#[inline]
fn arr4_bits_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0].to_bits() == b[0].to_bits()
        && a[1].to_bits() == b[1].to_bits()
        && a[2].to_bits() == b[2].to_bits()
        && a[3].to_bits() == b[3].to_bits()
}

#[inline]
fn color_bits_eq(a: Color, b: Color) -> bool {
    a.r.to_bits() == b.r.to_bits()
        && a.g.to_bits() == b.g.to_bits()
        && a.b.to_bits() == b.b.to_bits()
        && a.a.to_bits() == b.a.to_bits()
}

#[inline]
fn mask_is_zero_bits(m: Mask) -> bool {
    m.inset.0.iter().all(|x| x.to_bits() == 0) && m.feather.0.iter().all(|x| x.to_bits() == 0)
}

#[inline]
pub(super) fn fx_bits_eq(a: &phase::Fx, b: &phase::Fx) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

/// Dense recycled slab holding `[Option<TrackId>; HOT_TRACK_COUNT]` arrays for nodes with at
/// least one cached hot built-in track (`OPACITY`, `FRAME`, `OFFSET`, `PRESENCE`). Resting nodes
/// hold `Node::hot_slot == NONE` and consume zero slab memory.
pub(super) struct HotTrackSlab {
    slots: Vec<[Option<TrackId>; HOT_TRACK_COUNT]>,
    free: Vec<u32>,
}

impl HotTrackSlab {
    pub(super) const fn new() -> Self {
        Self { slots: Vec::new(), free: Vec::new() }
    }

    #[inline]
    pub(super) fn get(&self, slot: u32, h: usize) -> Option<TrackId> {
        self.slots[slot as usize][h]
    }

    #[inline]
    pub(super) fn slot_mut(&mut self, slot: u32) -> &mut [Option<TrackId>; HOT_TRACK_COUNT] {
        &mut self.slots[slot as usize]
    }

    pub(super) fn alloc(&mut self) -> u32 {
        if let Some(idx) = self.free.pop() {
            self.slots[idx as usize] = [None; HOT_TRACK_COUNT];
            idx
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push([None; HOT_TRACK_COUNT]);
            idx
        }
    }

    #[inline]
    pub(super) fn free(&mut self, idx: u32) {
        debug_assert!((idx as usize) < self.slots.len(), "HotTrackSlab::free out-of-bounds idx {idx}");
        debug_assert!(self.free.len() < self.slots.len(), "HotTrackSlab::free exceeds allocated slots");
        self.slots[idx as usize] = [None; HOT_TRACK_COUNT];
        self.free.push(idx);
    }

    #[inline]
    pub(super) fn live_len(&self) -> usize {
        self.slots.len().saturating_sub(self.free.len())
    }

    pub(super) fn compact(&mut self, nodes: &mut [Node]) {
        #[cfg(debug_assertions)]
        if !self.slots.is_empty() {
            let mut seen = vec![false; self.slots.len()];
            for &idx in &self.free {
                debug_assert!(!seen[idx as usize], "HotTrackSlab duplicate free idx {idx}");
                seen[idx as usize] = true;
            }
            for node in nodes.iter() {
                if node.is_alive() && node.hot_slot != NONE {
                    let idx = node.hot_slot as usize;
                    debug_assert!(
                        idx < self.slots.len() && !seen[idx],
                        "HotTrackSlab slot {idx} out-of-bounds or both live and free/aliased"
                    );
                    seen[idx] = true;
                }
            }
        }
        let live = self.live_len();
        if live == 0 {
            if self.slots.capacity() > 0 {
                self.slots = Vec::new();
            }
            if self.free.capacity() > 0 {
                self.free = Vec::new();
            }
            return;
        }
        let floor = (live.saturating_mul(2)).max(16);
        let sparse = self.slots.capacity() > floor
            || self.free.capacity() > 16
            || (!self.free.is_empty() && self.slots.len() > floor);
        if !sparse {
            return;
        }
        let mut next = Vec::with_capacity(live);
        for node in nodes.iter_mut() {
            if !node.is_alive() || node.hot_slot == NONE {
                continue;
            }
            let new_idx = next.len() as u32;
            next.push(self.slots[node.hot_slot as usize]);
            node.hot_slot = new_idx;
        }
        self.slots = next;
        self.free = Vec::new();
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        self.slots
            .capacity()
            .saturating_mul(size_of::<[Option<TrackId>; HOT_TRACK_COUNT]>())
            .saturating_add(self.free.capacity().saturating_mul(size_of::<u32>()))
    }

    #[cfg(test)]
    pub(super) fn slots_capacity(&self) -> usize {
        self.slots.capacity()
    }
}

impl Scene {
    #[inline]
    pub(super) fn node_track_parts(
        nodes: &[Node],
        hot_tracks: &HotTrackSlab,
        cold_tracks: &FxMap<u64, TrackId>,
        i: usize,
        p: PropId,
    ) -> Option<TrackId> {
        if let Some(h) = hot_track_index(p) {
            let slot = nodes[i].hot_slot;
            if slot == NONE { None } else { hot_tracks.get(slot, h) }
        } else if (p.0 as usize) < B {
            if (nodes[i].track_mask & (1u16 << p.0)) == 0 {
                None
            } else {
                cold_tracks.get(&cold_track_key(i as u32, p)).copied()
            }
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn set_node_track_parts(
        nodes: &mut [Node],
        hot_tracks: &mut HotTrackSlab,
        cold_tracks: &mut FxMap<u64, TrackId>,
        i: usize,
        p: PropId,
        id: TrackId,
    ) {
        if let Some(h) = hot_track_index(p) {
            let slot = if nodes[i].hot_slot == NONE {
                let s = hot_tracks.alloc();
                nodes[i].hot_slot = s;
                s
            } else {
                nodes[i].hot_slot
            };
            hot_tracks.slot_mut(slot)[h] = Some(id);
            nodes[i].track_mask |= 1u16 << p.0;
        } else if (p.0 as usize) < B {
            nodes[i].track_mask |= 1u16 << p.0;
            cold_tracks.insert(cold_track_key(i as u32, p), id);
        }
    }

    #[inline]
    pub(super) fn node_track(&self, i: usize, p: PropId) -> Option<TrackId> {
        Self::node_track_parts(&self.nodes, &self.hot_tracks, &self.cold_tracks, i, p)
    }

    #[inline]
    pub(super) fn set_node_track(&mut self, i: usize, p: PropId, id: TrackId) {
        Self::set_node_track_parts(&mut self.nodes, &mut self.hot_tracks, &mut self.cold_tracks, i, p, id);
    }

    #[inline]
    pub(super) fn clear_node_track(&mut self, i: usize, p: PropId) {
        if let Some(h) = hot_track_index(p) {
            let slot = self.nodes[i].hot_slot;
            if slot != NONE {
                self.hot_tracks.slot_mut(slot)[h] = None;
                self.nodes[i].track_mask &= !(1u16 << p.0);
                if (self.nodes[i].track_mask & HOT_TRACK_MASK) == 0 {
                    self.hot_tracks.free(slot);
                    self.nodes[i].hot_slot = NONE;
                }
            }
        } else if (p.0 as usize) < B && (self.nodes[i].track_mask & (1u16 << p.0)) != 0 {
            self.nodes[i].track_mask &= !(1u16 << p.0);
            self.cold_tracks.remove(&cold_track_key(i as u32, p));
        }
    }

    pub(super) fn clear_all_node_tracks(&mut self, i: usize) {
        let mut cold = self.nodes[i].track_mask & COLD_TRACK_MASK;
        while cold != 0 {
            let k = cold.trailing_zeros() as u16;
            cold &= cold - 1;
            self.cold_tracks.remove(&cold_track_key(i as u32, PropId(k)));
        }
        let slot = self.nodes[i].hot_slot;
        if slot != NONE {
            self.hot_tracks.free(slot);
            self.nodes[i].hot_slot = NONE;
        }
        self.nodes[i].track_mask = 0;
    }

    #[inline]
    pub(super) fn set_presented_scale(&mut self, scale: f32) {
        self.presented_scale = scale;
        self.presented_snap = SnapScale::new(scale);
    }

    /// Cached [`SnapScale`] matching the pixel scale at which this scene was last presented.
    #[inline]
    #[doc(hidden)]
    pub fn presented_snap(&self) -> SnapScale {
        self.presented_snap
    }

    pub(super) fn presented_slot(&self, i: usize) -> Option<Presented> {
        let n = &self.nodes[i];
        if !n.last.is_presented() {
            return None;
        }
        let extra = n
            .last
            .has_extra()
            .then(|| self.presented_extras.get(&(i as u32)).copied())
            .flatten();
        let shown = Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h);
        let anchor = extra.map_or_else(
            || {
                let a = self.node_anchor(i);
                Vec2::new(shown.x + a.x * shown.w, shown.y + a.y * shown.h)
            },
            |e| e.anchor,
        );
        let (radius, fill, mask, exiting_gen) = extra.map_or_else(
            || {
                let (radius, fill) = self.node_visual(i);
                (radius, fill, Mask::default(), n.generation)
            },
            |e| (e.radius, e.fill, e.mask, e.exiting_gen),
        );
        let phase = match n.last.phase_tag() {
            LAST_PHASE_PRESENT => Phase::Present,
            LAST_PHASE_ENTERING => Phase::Entering,
            LAST_PHASE_EXITING => Phase::Exiting { generation: exiting_gen },
            _ => return None,
        };
        Some(Presented {
            node: n.id,
            parent: (n.parent != NONE).then(|| self.nodes[n.parent as usize].id),
            rect: self.presented_snap.snap_rect(shown),
            opacity: n.last.opacity,
            transform: Transform {
                translate: Vec2::ZERO,
                scale: Vec2::new(n.last.scale, n.last.scale),
                rotate: n.last.rotate,
            },
            anchor,
            blur: n.last.blur,
            radius,
            fill,
            mask,
            phase,
            in_flow: n.last.in_flow(),
            flags: n.last.flags,
            draw: n.last.draw,
        })
    }

    #[inline]
    pub(super) fn capture_prev_paint_pose(&self, i: usize) -> Option<PrevPaintPose> {
        let n = &self.nodes[i];
        n.last.is_presented().then(|| {
            let extra = n
                .last
                .has_extra()
                .then(|| self.presented_extras.get(&(i as u32)).copied())
                .flatten();
            PrevPaintPose {
                last: n.last,
                extra,
                world: n.world,
                origin: n.origin,
                rest: self.rests[i],
                scale: self.presented_scale,
            }
        })
    }

    #[inline]
    pub(super) fn store_last_pose_plain(&mut self, i: usize, opacity: f32, flags: u32, cascaded: bool) {
        let prev_last = self.nodes[i].last;
        if prev_last.has_extra() {
            self.presented_extras.remove(&(i as u32));
        }
        let cascaded_intent = if cascaded || !prev_last.is_presented() {
            (((flags >> 8) & 0xff) | ((flags >> 16) & 0xff)) as u8
        } else {
            prev_last.cascaded_intent
        };
        self.nodes[i].last = LastPose {
            opacity,
            scale: 1.0,
            rotate: 0.0,
            blur: 0.0,
            draw: 1.0,
            flags,
            bits: LAST_PHASE_PRESENT | LAST_IN_FLOW,
            cascaded_intent,
        };
    }

    pub(super) fn store_last_pose(
        &mut self,
        i: usize,
        p: &Presented,
        cascaded: bool,
        base_visual: (Corners, Color),
    ) {
        let (base_radius, base_fill) = base_visual;
        let prev_last = self.nodes[i].last;
        let had_extra = prev_last.has_extra();
        let exiting_gen = match p.phase {
            Phase::Exiting { generation } => Some(generation),
            Phase::Present | Phase::Entering => None,
        };
        let needs_extra = exiting_gen.is_some()
            || !arr4_bits_eq(p.radius.0, base_radius.0)
            || !color_bits_eq(p.fill, base_fill)
            || !mask_is_zero_bits(p.mask);
        if needs_extra {
            let extra = PresentedExtra {
                radius: p.radius,
                fill: p.fill,
                mask: p.mask,
                anchor: p.anchor,
                exiting_gen: exiting_gen.unwrap_or(0),
            };
            self.presented_extras.insert(i as u32, extra);
        } else if had_extra {
            self.presented_extras.remove(&(i as u32));
        }
        let cascaded_intent = if cascaded || !prev_last.is_presented() {
            (((p.flags >> 8) & 0xff) | ((p.flags >> 16) & 0xff)) as u8
        } else {
            prev_last.cascaded_intent
        };
        self.nodes[i].last = LastPose::from_presented(p, needs_extra, cascaded_intent);
    }

    pub(super) fn snapshot_anchor_before_change(&mut self, i: usize, next_anchor: Vec2) {
        let cur_anchor = self.node_anchor(i);
        let n = &self.nodes[i];
        if !n.last.is_presented()
            || n.last.has_extra()
            || (cur_anchor.x.to_bits() == next_anchor.x.to_bits()
                && cur_anchor.y.to_bits() == next_anchor.y.to_bits())
        {
            return;
        }
        let shown = Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h);
        let anchor = Vec2::new(shown.x + cur_anchor.x * shown.w, shown.y + cur_anchor.y * shown.h);
        let (radius, fill) = self.node_visual(i);
        let extra = PresentedExtra {
            radius,
            fill,
            mask: Mask::default(),
            anchor,
            exiting_gen: 0,
        };
        self.presented_extras.insert(i as u32, extra);
        self.nodes[i].last.set_has_extra();
    }

    pub(super) fn snapshot_visual_before_change(
        &mut self,
        i: usize,
        next_radius: Corners,
        next_fill: Color,
    ) {
        let (cur_radius, cur_fill) = self.node_visual(i);
        let n = &self.nodes[i];
        if !n.last.is_presented()
            || n.last.has_extra()
            || (arr4_bits_eq(cur_radius.0, next_radius.0) && color_bits_eq(cur_fill, next_fill))
        {
            return;
        }
        let shown = Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h);
        let cur_anchor = self.node_anchor(i);
        let anchor = Vec2::new(shown.x + cur_anchor.x * shown.w, shown.y + cur_anchor.y * shown.h);
        let extra = PresentedExtra {
            radius: cur_radius,
            fill: cur_fill,
            mask: Mask::default(),
            anchor,
            exiting_gen: 0,
        };
        self.presented_extras.insert(i as u32, extra);
        self.nodes[i].last.set_has_extra();
    }
}
