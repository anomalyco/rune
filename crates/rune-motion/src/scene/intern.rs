//! Interned [`Transition`] table for [`super::Scene`].
//!
//! Apps typically use fewer than 16 distinct transitions; storing a 2-byte [`TransitionId`] on
//! each scene node instead of an inline 140-byte [`Transition`] trims node memory without extra
//! indirection on steady frames. Beyond 65,535 distinct entries, an overflow map keyed by
//! [`NodeId`] keeps insertion lossless and panic-free.

use crate::props::NodeId;
use crate::spring::{Spring, SpringPair};
use crate::store::FxMap;
use crate::transition::{Effect, Reveal, Transition};

/// Linear-scan threshold before lazily populating the hash lookup index.
const LINEAR_SCAN_LIMIT: usize = 32;

/// Compact 2-byte handle into [`TransitionTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TransitionId(u16);

impl TransitionId {
    /// Sentinel indicating the node's transition lives in [`TransitionTable::overflow`].
    pub(super) const OVERFLOW: Self = Self(u16::MAX);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct EffectKey {
    opacity: u32,
    scale: u32,
    anchor: [u32; 2],
    offset: [u32; 2],
    offset_fraction: [u32; 2],
    blur: u32,
    reveal: Option<(u8, u32)>,
    small_scale: bool,
    draw: u32,
    opacity_window: [u32; 2],
}

impl EffectKey {
    #[inline]
    fn from_effect(e: &Effect) -> Self {
        let Effect {
            opacity,
            scale,
            anchor,
            offset,
            offset_fraction,
            blur,
            reveal,
            small_scale,
            draw,
            opacity_window,
        } = *e;
        Self {
            opacity: opacity.to_bits(),
            scale: scale.to_bits(),
            anchor: [anchor.x.to_bits(), anchor.y.to_bits()],
            offset: [offset.x.to_bits(), offset.y.to_bits()],
            offset_fraction: [offset_fraction.x.to_bits(), offset_fraction.y.to_bits()],
            blur: blur.to_bits(),
            reveal: reveal.map(|Reveal { edge, feather }| (edge as u8, feather.to_bits())),
            small_scale,
            draw: draw.to_bits(),
            opacity_window: [opacity_window.0.to_bits(), opacity_window.1.to_bits()],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TransitionKey {
    insertion: EffectKey,
    removal: EffectKey,
    pop_layout: bool,
    springs: [u32; 4],
}

impl TransitionKey {
    #[inline]
    fn from_transition(t: &Transition) -> Self {
        let Transition {
            insertion,
            removal,
            pop_layout,
            springs: SpringPair {
                enter: Spring { duration: ed, bounce: eb },
                exit: Spring { duration: xd, bounce: xb },
            },
        } = *t;
        Self {
            insertion: EffectKey::from_effect(&insertion),
            removal: EffectKey::from_effect(&removal),
            pop_layout,
            springs: [ed.to_bits(), eb.to_bits(), xd.to_bits(), xb.to_bits()],
        }
    }
}

/// Deduplicated [`Transition`] storage owned by [`super::Scene`].
pub(super) struct TransitionTable {
    entries: Vec<Transition>,
    /// Precomputed bitwise keys parallel to `entries` so linear scans and fast-path identity
    /// checks in `set_transition` never recompute `TransitionKey` for existing entries.
    keys: Vec<TransitionKey>,
    lookup: FxMap<TransitionKey, u16>,
    overflow: FxMap<u64, Transition>,
    removed_since_compact: bool,
}

impl TransitionTable {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            keys: Vec::new(),
            lookup: FxMap::default(),
            overflow: FxMap::default(),
            removed_since_compact: false,
        }
    }

    #[inline]
    fn matches(&self, id: TransitionId, node_id: NodeId, key: &TransitionKey) -> bool {
        if id != TransitionId::OVERFLOW {
            self.keys.get(id.0 as usize) == Some(key)
        } else {
            self.overflow
                .get(&node_id.0)
                .is_some_and(|existing| TransitionKey::from_transition(existing) == *key)
        }
    }

    pub(super) fn intern(&mut self, node_id: NodeId, transition: Transition) -> TransitionId {
        let key = TransitionKey::from_transition(&transition);
        self.intern_with_key(node_id, transition, key)
    }

    fn intern_with_key(
        &mut self,
        node_id: NodeId,
        transition: Transition,
        key: TransitionKey,
    ) -> TransitionId {
        if !self.lookup.is_empty() {
            if let Some(&idx) = self.lookup.get(&key) {
                if !self.overflow.is_empty() {
                    self.overflow.remove(&node_id.0);
                }
                return TransitionId(idx);
            }
        } else if let Some(idx) = self.keys.iter().position(|existing| *existing == key) {
            return TransitionId(idx as u16);
        }

        if self.entries.len() < u16::MAX as usize {
            let idx = self.entries.len() as u16;
            self.entries.push(transition);
            self.keys.push(key);
            if !self.lookup.is_empty() {
                self.lookup.insert(key, idx);
            } else if self.entries.len() >= LINEAR_SCAN_LIMIT {
                self.lookup.reserve(self.keys.len());
                for (k, &existing_key) in self.keys.iter().enumerate() {
                    self.lookup.insert(existing_key, k as u16);
                }
            }
            if !self.overflow.is_empty() {
                self.overflow.remove(&node_id.0);
            }
            return TransitionId(idx);
        }

        self.overflow.insert(node_id.0, transition);
        TransitionId::OVERFLOW
    }

    #[inline]
    pub(super) fn get(&self, id: TransitionId, node_id: NodeId) -> Transition {
        if id != TransitionId::OVERFLOW {
            self.entries.get(id.0 as usize).copied().unwrap_or_default()
        } else {
            self.overflow.get(&node_id.0).copied().unwrap_or_default()
        }
    }

    #[inline]
    pub(super) fn release(&mut self, id: TransitionId, node_id: NodeId) {
        if id == TransitionId::OVERFLOW {
            if !self.overflow.is_empty() {
                self.overflow.remove(&node_id.0);
            }
            self.removed_since_compact = true;
        } else if self.entries.len() > LINEAR_SCAN_LIMIT {
            self.removed_since_compact = true;
        }
    }

    pub(super) fn is_sparse(&self) -> bool {
        (self.removed_since_compact && self.entries.len() > LINEAR_SCAN_LIMIT)
            || self.entries.capacity() > (self.entries.len().saturating_mul(2)).max(64)
            || self.keys.capacity() > (self.keys.len().saturating_mul(2)).max(64)
            || self.lookup.capacity() > (self.lookup.len().saturating_mul(2)).max(64)
            || self.overflow.capacity() > (self.overflow.len().saturating_mul(2)).max(16)
    }

    /// Rebuilds the table around transitions still referenced by live nodes and rewrites each live
    /// node's [`TransitionId`]. Idempotent when called twice in a row.
    pub(super) fn compact(&mut self, nodes: &mut [super::Node]) {
        if !self.is_sparse() {
            return;
        }
        let mut fresh = Self::new();
        for node in nodes.iter_mut() {
            if !node.alive {
                continue;
            }
            let transition = self.get(node.transition, node.id);
            node.transition = fresh.intern(node.id, transition);
        }
        *self = fresh;
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(size_of::<Transition>())
            .saturating_add(self.keys.capacity().saturating_mul(size_of::<TransitionKey>()))
            .saturating_add(
                self.lookup
                    .capacity()
                    .saturating_mul(size_of::<(TransitionKey, u16)>() + 1),
            )
            .saturating_add(
                self.overflow
                    .capacity()
                    .saturating_mul(size_of::<(u64, Transition)>() + 1),
            )
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn overflow_len(&self) -> usize {
        self.overflow.len()
    }
}

impl super::Scene {
    #[inline]
    pub(super) fn node_transition(&self, i: usize) -> Transition {
        let n = &self.nodes[i];
        self.transitions.get(n.transition, n.id)
    }

    #[inline]
    pub(super) fn set_node_transition(&mut self, i: usize, transition: Transition) {
        let id = self.nodes[i].id;
        let old = self.nodes[i].transition;
        let key = TransitionKey::from_transition(&transition);
        if self.transitions.matches(old, id, &key) {
            return;
        }
        // Snapshot the previous insertion look BEFORE `intern_with_key`, which removes or
        // overwrites `overflow[id.0]` when `old == TransitionId::OVERFLOW`.
        let old_fx = matches!(self.nodes[i].presence, super::PresenceSlot::LandedTransition)
            .then(|| super::phase::fx_of(&self.transitions.get(old, id).insertion.kit_rules(false)));
        let next = self.transitions.intern_with_key(id, transition, key);
        let new_fx = super::phase::fx_of(&transition.insertion.kit_rules(false));
        match self.nodes[i].presence {
            super::PresenceSlot::LandedTransition => {
                if let Some(old_fx) = old_fx && !super::storage::fx_bits_eq(&old_fx, &new_fx) {
                    let state = super::Presence::Present { at0: old_fx, at1: super::phase::FX_ID };
                    let idx = self.presences.alloc(state);
                    self.nodes[i].presence = super::PresenceSlot::Active(idx);
                }
            }
            super::PresenceSlot::Active(idx) => {
                if let super::Presence::Present { at0, at1 } = *self.presences.get(idx)
                    && super::storage::fx_bits_eq(&at1, &super::phase::FX_ID)
                    && super::storage::fx_bits_eq(&at0, &new_fx)
                {
                    self.presences.free(idx);
                    self.nodes[i].presence = super::PresenceSlot::LandedTransition;
                }
            }
            super::PresenceSlot::LandedIdentity => {}
        }
        if old != next {
            self.transitions.release(old, id);
            self.nodes[i].transition = next;
        }
    }
}
