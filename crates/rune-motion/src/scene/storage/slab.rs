//! Compact presence storage for [`super::super::Scene`]: the 8-byte inline [`PresenceSlot`],
//! its dense [`PresenceSlab`] side table, and the scene's presence accessors and phase steps.

use super::*;

/// Explicit compact presence state stored inline on every [`Node`] (8 B vs 92 B for inline
/// [`Presence`]). Resting nodes with identity or transition-derived insertion effects use zero
/// side-slab storage; active `Entering`/`Exiting` nodes and custom/revived pairs index
/// [`Scene::presences`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::scene) enum PresenceSlot {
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
pub(in crate::scene) struct PresenceSlab {
    entries: Vec<Presence>,
    free: Vec<u32>,
    active_blurs: usize,
}

impl PresenceSlab {
    pub(in crate::scene) const fn new() -> Self {
        Self { entries: Vec::new(), free: Vec::new(), active_blurs: 0 }
    }

    #[inline]
    pub(in crate::scene) fn active_blurs(&self) -> usize {
        self.active_blurs
    }

    #[inline]
    pub(in crate::scene) fn get(&self, idx: u32) -> &Presence {
        &self.entries[idx as usize]
    }

    #[inline]
    pub(in crate::scene) fn set(&mut self, idx: u32, p: Presence) {
        let was = self.entries[idx as usize].has_active_blur();
        let now = p.has_active_blur();
        if was && !now {
            self.active_blurs = self.active_blurs.saturating_sub(1);
        } else if !was && now {
            self.active_blurs += 1;
        }
        self.entries[idx as usize] = p;
    }

    pub(in crate::scene) fn alloc(&mut self, p: Presence) -> u32 {
        if p.has_active_blur() {
            self.active_blurs += 1;
        }
        if let Some(idx) = self.free.pop() {
            debug_assert!(!self.entries[idx as usize].has_active_blur());
            self.entries[idx as usize] = p;
            idx
        } else {
            let idx = self.entries.len() as u32;
            self.entries.push(p);
            idx
        }
    }

    #[inline]
    pub(in crate::scene) fn free(&mut self, idx: u32) {
        debug_assert!((idx as usize) < self.entries.len(), "PresenceSlab::free out-of-bounds idx {idx}");
        debug_assert!(!self.free.contains(&idx), "PresenceSlab::free double-free idx {idx}");
        if self.entries[idx as usize].has_active_blur() {
            self.active_blurs = self.active_blurs.saturating_sub(1);
        }
        self.entries[idx as usize] = Presence::LANDED;
        self.free.push(idx);
    }

    #[inline]
    pub(in crate::scene) fn live_len(&self) -> usize {
        self.entries.len().saturating_sub(self.free.len())
    }

    pub(in crate::scene) fn compact(&mut self, nodes: &mut [Node]) {
        let live = self.live_len();
        if live == 0 {
            debug_assert_eq!(self.active_blurs, 0);
            self.active_blurs = 0;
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
        let mut active_blurs = 0usize;
        for node in nodes.iter_mut() {
            if !node.is_alive() {
                continue;
            }
            if let PresenceSlot::Active(old_idx) = node.presence {
                let entry = self.entries[old_idx as usize];
                if entry.has_active_blur() {
                    active_blurs += 1;
                }
                let new_idx = next.len() as u32;
                next.push(entry);
                node.presence = PresenceSlot::Active(new_idx);
            }
        }
        debug_assert_eq!(self.active_blurs, active_blurs);
        self.active_blurs = active_blurs;
        self.entries = next;
        self.free = Vec::new();
    }

    pub(in crate::scene) fn estimated_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(size_of::<Presence>())
            .saturating_add(self.free.capacity().saturating_mul(size_of::<u32>()))
    }

    #[cfg(test)]
    pub(in crate::scene) fn entries_capacity(&self) -> usize {
        self.entries.capacity()
    }
}

impl Scene {
    #[inline]
    pub(in crate::scene) fn presence_entering(&self, i: usize) -> bool {
        matches!(self.nodes[i].presence, PresenceSlot::Active(idx) if self.presences.get(idx).entering())
    }

    #[inline]
    pub(in crate::scene) fn presence_exiting_parts(nodes: &[Node], presences: &PresenceSlab, i: usize) -> bool {
        matches!(nodes[i].presence, PresenceSlot::Active(idx) if presences.get(idx).exiting())
    }

    #[inline]
    pub(in crate::scene) fn presence_exiting(&self, i: usize) -> bool {
        Self::presence_exiting_parts(&self.nodes, &self.presences, i)
    }

    #[inline]
    pub(in crate::scene) fn presence_has_active_blur(&self, i: usize) -> bool {
        matches!(self.nodes[i].presence, PresenceSlot::Active(idx) if self.presences.get(idx).has_active_blur())
    }

    #[inline]
    pub(in crate::scene) fn presence_resting(&self, i: usize) -> bool {
        match self.nodes[i].presence {
            PresenceSlot::LandedIdentity | PresenceSlot::LandedTransition => true,
            PresenceSlot::Active(idx) => self.presences.get(idx).resting(),
        }
    }

    #[inline]
    pub(in crate::scene) fn presence_public(&self, i: usize) -> Phase {
        match self.nodes[i].presence {
            PresenceSlot::LandedIdentity | PresenceSlot::LandedTransition => Phase::Present,
            PresenceSlot::Active(idx) => self.presences.get(idx).public(self.nodes[i].generation),
        }
    }

    pub(in crate::scene) fn presence_pair(&self, i: usize) -> (phase::Fx, phase::Fx) {
        match self.nodes[i].presence {
            PresenceSlot::LandedIdentity => (phase::FX_ID, phase::FX_ID),
            PresenceSlot::LandedTransition => {
                (phase::fx_of(&self.node_transition(i).insertion.kit_rules(false)), phase::FX_ID)
            }
            PresenceSlot::Active(idx) => self.presences.get(idx).looks(),
        }
    }

    #[inline]
    pub(in crate::scene) fn sample_presence_fx(&self, i: usize, p_spatial: f32, p_fx: f32, reduced: bool) -> phase::Fx {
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
        // A settled entrance whose mount-time opacity (under a fading ancestor) and/or transient
        // blur (under the blur cap or reduced-motion `FadeIn`) were suppressed still compacts back
        // to `LandedTransition` so settled nodes leak zero `PresenceSlab` entries.
        let mut suppressed = trans_fx;
        let mut changed = false;
        if at0[0] == 1.0 && trans_fx[0] < 1.0 {
            suppressed[0] = 1.0;
            changed = true;
        }
        if at0[6] == 0.0 && trans_fx[6] > 0.0 {
            suppressed[6] = 0.0;
            changed = true;
        }
        if changed && fx_bits_eq(&at0, &suppressed) {
            return Some(PresenceSlot::LandedTransition);
        }
        None
    }

    pub(in crate::scene) fn alloc_presence_slot(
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

    pub(in crate::scene) fn phase_step_parts(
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
    pub(in crate::scene) fn phase_step(&mut self, i: usize, event: PhaseEvent) -> phase::Acts {
        Self::phase_step_parts(
            &mut self.nodes,
            &mut self.presences,
            &self.transitions,
            &mut self.exiting,
            i,
            event,
        )
    }

    pub(in crate::scene) fn release_presence_slot(&mut self, i: usize) {
        if let PresenceSlot::Active(idx) = self.nodes[i].presence {
            self.presences.free(idx);
            self.nodes[i].presence = PresenceSlot::LandedIdentity;
        }
    }
}
