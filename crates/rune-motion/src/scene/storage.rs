//! Compact per-node storage for [`super::Scene`]: 28-byte [`LastPose`] with sparse
//! [`PresentedExtra`], 8-byte [`PresenceSlot`] backed by [`PresenceSlab`], and 4 inline hot
//! tracks plus a `u16` presence bitmask backed by a sparse cold-track table.

use super::*;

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
/// `Node::{world, origin, anchor, radius, fill}` plus sparse [`PresentedExtra`] entries when
/// non-default visuals, a mask, a pre-frame anchor change, or an exiting generation apply.
#[derive(Clone, Copy, Debug)]
pub(super) struct LastPose {
    pub(super) opacity: f32,
    pub(super) scale: f32,
    pub(super) rotate: f32,
    pub(super) blur: f32,
    pub(super) draw: f32,
    pub(super) flags: u32,
    bits: u8,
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
    };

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
    pub(super) const fn parent_intent_bits(self) -> u32 {
        if self.is_presented() {
            ((self.flags >> 8) & 0xff) | ((self.flags >> 16) & 0xff)
        } else {
            0
        }
    }

    #[inline]
    pub(super) fn from_presented(p: &Presented, has_extra: bool) -> Self {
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

/// Explicit compact presence state stored inline on every [`Node`] (8 B vs 92 B for inline
/// [`Presence`]). Resting nodes with identity or transition-derived insertion effects use zero
/// side-slab storage; active `Entering`/`Exiting` nodes and custom/revived pairs index
/// [`Scene::presences`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresenceSlot {
    /// `Presence::Present { at0: FX_ID, at1: FX_ID }`.
    LandedIdentity,
    /// `Presence::Present { at0: fx_of(&node_transition.insertion.kit_rules(false)), at1: FX_ID }`.
    LandedTransition,
    /// Index into [`PresenceSlab::entries`].
    Active(u32),
}

const _: () = assert!(core::mem::size_of::<PresenceSlot>() == 8);

/// Dense side slab holding [`Presence`] pairs for nodes whose [`PresenceSlot`] is
/// [`PresenceSlot::Active`].
pub(super) struct PresenceSlab {
    entries: Vec<Presence>,
    free: Vec<u32>,
}

impl PresenceSlab {
    pub(super) const fn new() -> Self {
        Self { entries: Vec::new(), free: Vec::new() }
    }

    #[inline]
    pub(super) fn get(&self, idx: u32) -> &Presence {
        &self.entries[idx as usize]
    }

    #[inline]
    pub(super) fn set(&mut self, idx: u32, p: Presence) {
        self.entries[idx as usize] = p;
    }

    pub(super) fn alloc(&mut self, p: Presence) -> u32 {
        if let Some(idx) = self.free.pop() {
            self.entries[idx as usize] = p;
            idx
        } else {
            let idx = self.entries.len() as u32;
            self.entries.push(p);
            idx
        }
    }

    #[inline]
    pub(super) fn free(&mut self, idx: u32) {
        debug_assert!((idx as usize) < self.entries.len(), "PresenceSlab::free out-of-bounds idx {idx}");
        debug_assert!(!self.free.contains(&idx), "PresenceSlab::free double-free idx {idx}");
        self.free.push(idx);
    }

    #[inline]
    pub(super) fn live_len(&self) -> usize {
        self.entries.len().saturating_sub(self.free.len())
    }

    pub(super) fn compact(&mut self, nodes: &mut [Node]) {
        let live = self.live_len();
        if live == 0 {
            if self.entries.capacity() > 0 {
                self.entries = Vec::new();
            }
            if self.free.capacity() > 0 {
                self.free = Vec::new();
            }
            return;
        }
        let floor = (live.saturating_mul(2)).max(16);
        let sparse = self.entries.capacity() > floor
            || self.free.capacity() > 16
            || (!self.free.is_empty() && self.entries.len() > floor);
        if !sparse {
            return;
        }
        let mut next = Vec::with_capacity(live);
        for node in nodes.iter_mut() {
            if !node.alive {
                continue;
            }
            if let PresenceSlot::Active(old_idx) = node.presence {
                let new_idx = next.len() as u32;
                next.push(self.entries[old_idx as usize]);
                node.presence = PresenceSlot::Active(new_idx);
            }
        }
        self.entries = next;
        self.free = Vec::new();
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(size_of::<Presence>())
            .saturating_add(self.free.capacity().saturating_mul(size_of::<u32>()))
    }

    #[cfg(test)]
    pub(super) fn entries_capacity(&self) -> usize {
        self.entries.capacity()
    }
}

impl Scene {
    #[inline]
    pub(super) fn node_track_parts(
        nodes: &[Node],
        cold_tracks: &FxMap<u64, TrackId>,
        i: usize,
        p: PropId,
    ) -> Option<TrackId> {
        if let Some(h) = hot_track_index(p) {
            nodes[i].hot_tracks[h]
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
        cold_tracks: &mut FxMap<u64, TrackId>,
        i: usize,
        p: PropId,
        id: TrackId,
    ) {
        if let Some(h) = hot_track_index(p) {
            nodes[i].hot_tracks[h] = Some(id);
            nodes[i].track_mask |= 1u16 << p.0;
        } else if (p.0 as usize) < B {
            nodes[i].track_mask |= 1u16 << p.0;
            cold_tracks.insert(cold_track_key(i as u32, p), id);
        }
    }

    #[inline]
    pub(super) fn node_track(&self, i: usize, p: PropId) -> Option<TrackId> {
        Self::node_track_parts(&self.nodes, &self.cold_tracks, i, p)
    }

    #[inline]
    pub(super) fn set_node_track(&mut self, i: usize, p: PropId, id: TrackId) {
        Self::set_node_track_parts(&mut self.nodes, &mut self.cold_tracks, i, p, id);
    }

    #[inline]
    pub(super) fn clear_node_track(&mut self, i: usize, p: PropId) {
        if let Some(h) = hot_track_index(p) {
            self.nodes[i].hot_tracks[h] = None;
            self.nodes[i].track_mask &= !(1u16 << p.0);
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
        self.nodes[i].hot_tracks = [None; HOT_TRACK_COUNT];
        self.nodes[i].track_mask = 0;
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
            || Vec2::new(shown.x + n.anchor.x * shown.w, shown.y + n.anchor.y * shown.h),
            |e| e.anchor,
        );
        let (radius, fill, mask, exiting_gen) = extra.map_or(
            (n.radius, n.fill, Mask::default(), n.generation),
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
            rect: snap_rect(shown, self.presented_scale),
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

    pub(super) fn store_last_pose(&mut self, i: usize, p: &Presented) {
        let (base_radius, base_fill, had_extra) = {
            let n = &self.nodes[i];
            (n.radius, n.fill, n.last.has_extra())
        };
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
            if let Some(slot) = self.presented_extras.get_mut(&(i as u32)) {
                *slot = extra;
            } else {
                self.presented_extras.insert(i as u32, extra);
            }
        } else if had_extra {
            self.presented_extras.remove(&(i as u32));
        }
        self.nodes[i].last = LastPose::from_presented(p, needs_extra);
    }

    pub(super) fn snapshot_anchor_before_change(&mut self, i: usize, next_anchor: Vec2) {
        let n = &self.nodes[i];
        if !n.last.is_presented()
            || n.last.has_extra()
            || (n.anchor.x.to_bits() == next_anchor.x.to_bits()
                && n.anchor.y.to_bits() == next_anchor.y.to_bits())
        {
            return;
        }
        let shown = Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h);
        let anchor = Vec2::new(shown.x + n.anchor.x * shown.w, shown.y + n.anchor.y * shown.h);
        let extra = PresentedExtra {
            radius: n.radius,
            fill: n.fill,
            mask: Mask::default(),
            anchor,
            exiting_gen: 0,
        };
        self.presented_extras.insert(i as u32, extra);
        self.nodes[i].last.set_has_extra();
    }

    #[inline]
    pub(super) fn presence_entering(&self, i: usize) -> bool {
        matches!(self.nodes[i].presence, PresenceSlot::Active(idx) if self.presences.get(idx).entering())
    }

    #[inline]
    pub(super) fn presence_exiting_parts(nodes: &[Node], presences: &PresenceSlab, i: usize) -> bool {
        matches!(nodes[i].presence, PresenceSlot::Active(idx) if presences.get(idx).exiting())
    }

    #[inline]
    pub(super) fn presence_exiting(&self, i: usize) -> bool {
        Self::presence_exiting_parts(&self.nodes, &self.presences, i)
    }

    #[inline]
    pub(super) fn presence_resting(&self, i: usize) -> bool {
        match self.nodes[i].presence {
            PresenceSlot::LandedIdentity | PresenceSlot::LandedTransition => true,
            PresenceSlot::Active(idx) => self.presences.get(idx).resting(),
        }
    }

    #[inline]
    pub(super) fn presence_public(&self, i: usize) -> Phase {
        match self.nodes[i].presence {
            PresenceSlot::LandedIdentity | PresenceSlot::LandedTransition => Phase::Present,
            PresenceSlot::Active(idx) => self.presences.get(idx).public(self.nodes[i].generation),
        }
    }

    pub(super) fn presence_pair(&self, i: usize) -> (phase::Fx, phase::Fx) {
        match self.nodes[i].presence {
            PresenceSlot::LandedIdentity => (phase::FX_ID, phase::FX_ID),
            PresenceSlot::LandedTransition => {
                (phase::fx_of(&self.node_transition(i).insertion.kit_rules(false)), phase::FX_ID)
            }
            PresenceSlot::Active(idx) => self.presences.get(idx).looks(),
        }
    }

    #[inline]
    pub(super) fn sample_presence_fx(&self, i: usize, p_spatial: f32, p_fx: f32, reduced: bool) -> phase::Fx {
        match self.nodes[i].presence {
            PresenceSlot::LandedIdentity => phase::FX_ID,
            PresenceSlot::LandedTransition => {
                if p_spatial == 1.0 && p_fx == 1.0 {
                    phase::FX_ID
                } else {
                    let at0 = phase::fx_of(&self.node_transition(i).insertion.kit_rules(false));
                    sample_fx_split(&at0, &phase::FX_ID, p_spatial, p_fx, reduced)
                }
            }
            PresenceSlot::Active(idx) => {
                let (at0, at1) = self.presences.get(idx).pair();
                sample_fx_split(at0, at1, p_spatial, p_fx, reduced)
            }
        }
    }

    fn classify_landed_presence_parts(
        transitions: &TransitionTable,
        state: Presence,
        transition: TransitionId,
        id: NodeId,
    ) -> Option<PresenceSlot> {
        let Presence::Present { at0, at1 } = state else { return None };
        if !fx_bits_eq(&at1, &phase::FX_ID) {
            return None;
        }
        if fx_bits_eq(&at0, &phase::FX_ID) {
            return Some(PresenceSlot::LandedIdentity);
        }
        let trans_fx = phase::fx_of(&transitions.get(transition, id).insertion.kit_rules(false));
        if fx_bits_eq(&at0, &trans_fx) {
            return Some(PresenceSlot::LandedTransition);
        }
        None
    }

    pub(super) fn alloc_presence_slot(
        &mut self,
        state: Presence,
        transition: TransitionId,
        id: NodeId,
    ) -> PresenceSlot {
        if let Some(landed) = Self::classify_landed_presence_parts(&self.transitions, state, transition, id) {
            landed
        } else {
            PresenceSlot::Active(self.presences.alloc(state))
        }
    }

    fn set_presence_value_parts(
        nodes: &mut [Node],
        presences: &mut PresenceSlab,
        transitions: &TransitionTable,
        i: usize,
        state: Presence,
    ) {
        let transition = nodes[i].transition;
        let id = nodes[i].id;
        let landed = Self::classify_landed_presence_parts(transitions, state, transition, id);
        match (nodes[i].presence, landed) {
            (PresenceSlot::Active(idx), Some(slot)) => {
                presences.free(idx);
                nodes[i].presence = slot;
            }
            (_, Some(slot)) => {
                nodes[i].presence = slot;
            }
            (PresenceSlot::Active(idx), None) => {
                presences.set(idx, state);
            }
            (_, None) => {
                let idx = presences.alloc(state);
                nodes[i].presence = PresenceSlot::Active(idx);
            }
        }
    }

    pub(super) fn phase_step_parts(
        nodes: &mut [Node],
        presences: &mut PresenceSlab,
        transitions: &TransitionTable,
        exiting: &mut Vec<NodeId>,
        i: usize,
        event: PhaseEvent,
    ) -> phase::Acts {
        let mut state = match nodes[i].presence {
            PresenceSlot::LandedIdentity => Presence::LANDED,
            PresenceSlot::LandedTransition => Presence::Present {
                at0: phase::fx_of(&transitions.get(nodes[i].transition, nodes[i].id).insertion.kit_rules(false)),
                at1: phase::FX_ID,
            },
            PresenceSlot::Active(idx) => *presences.get(idx),
        };
        let was_exiting = state.exiting();
        let acts = phase::step(&mut state, &mut nodes[i].generation, event);
        let now_exiting = state.exiting();
        let id = nodes[i].id;
        if !was_exiting && now_exiting {
            exiting.push(id);
        } else if was_exiting && !now_exiting
            && let Some(k) = exiting.iter().position(|&x| x == id)
        {
            exiting.swap_remove(k);
        }
        Self::set_presence_value_parts(nodes, presences, transitions, i, state);
        acts
    }

    /// Moves node `i`'s presence one event on, updating `exiting` and compact presence storage,
    /// and returns the acts the scene should carry out.
    pub(super) fn phase_step(&mut self, i: usize, event: PhaseEvent) -> phase::Acts {
        Self::phase_step_parts(
            &mut self.nodes,
            &mut self.presences,
            &self.transitions,
            &mut self.exiting,
            i,
            event,
        )
    }

    pub(super) fn release_presence_slot(&mut self, i: usize) {
        if let PresenceSlot::Active(idx) = self.nodes[i].presence {
            self.presences.free(idx);
            self.nodes[i].presence = PresenceSlot::LandedIdentity;
        }
    }
}
