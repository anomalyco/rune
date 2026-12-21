//! Interned [`Transition`] and base `(Corners, Color)` visual tables for [`super::Scene`].
//!
//! Apps typically use fewer than 16 distinct transitions and a small set of base corner/fill
//! pairs (85%+ default `(Corners::ZERO, Color::TRANSPARENT)`). Storing 2-byte [`TransitionId`]
//! and [`VisualId`] handles on each scene node instead of inline values trims node memory without
//! extra indirection on steady frames. Beyond the `u16` table capacity, lossless overflow maps
//! keyed by [`NodeId`] keep insertion panic-free.

use crate::props::NodeId;
use crate::spring::{Spring, SpringPair};
use crate::store::FxMap;
use crate::transition::{Effect, Reveal, Transition};
use crate::value::{Color, Corners};

/// Linear-scan threshold before lazily populating the hash lookup index.
const LINEAR_SCAN_LIMIT: usize = 32;

/// Stack-backed slot-remap threshold for table compaction before spilling to the heap.
const REMAP_INLINE: usize = 64;

const _: () = assert!(LINEAR_SCAN_LIMIT > 1 && LINEAR_SCAN_LIMIT < u16::MAX as usize);

fn alloc_remap<'a>(
    inline: &'a mut [u16; REMAP_INLINE],
    heap: &'a mut Vec<u16>,
    old_len: usize,
    node_count: usize,
) -> &'a mut [u16] {
    if old_len <= REMAP_INLINE {
        &mut inline[..old_len]
    } else if node_count > old_len {
        heap.resize(old_len, u16::MAX);
        heap.as_mut_slice()
    } else {
        &mut []
    }
}

const DEFAULT_EFFECT: Effect = Effect { opacity: 0.0, ..Effect::IDENTITY };

/// Default `Transition::opacity()` value cached in [`TransitionTable`] for O(1) interning.
pub(super) const DEFAULT_TRANSITION: Transition = Transition {
    insertion: DEFAULT_EFFECT,
    removal: DEFAULT_EFFECT,
    pop_layout: true,
    springs: crate::tokens::pair::SETTLE,
};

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
    const fn from_effect(e: &Effect) -> Self {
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
        let reveal_key = match reveal {
            Some(Reveal { edge, feather }) => Some((edge as u8, feather.to_bits())),
            None => None,
        };
        Self {
            opacity: opacity.to_bits(),
            scale: scale.to_bits(),
            anchor: [anchor.x.to_bits(), anchor.y.to_bits()],
            offset: [offset.x.to_bits(), offset.y.to_bits()],
            offset_fraction: [offset_fraction.x.to_bits(), offset_fraction.y.to_bits()],
            blur: blur.to_bits(),
            reveal: reveal_key,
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
    const DEFAULT: Self = Self::from_transition(&DEFAULT_TRANSITION);

    #[inline]
    const fn from_transition(t: &Transition) -> Self {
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
    /// Cached slot of `Transition::opacity()` (`TransitionKey::DEFAULT`) once interned, almost
    /// always `Some(0)`, giving O(1) default interning without hashing or scanning.
    default_slot: Option<u16>,
    removed_since_compact: bool,
}

impl TransitionTable {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            keys: Vec::new(),
            lookup: FxMap::default(),
            overflow: FxMap::default(),
            default_slot: None,
            removed_since_compact: false,
        }
    }

    /// O(1) fast path for interning `Transition::opacity()` on a brand-new node (not in `overflow`).
    #[inline]
    pub(super) fn intern_default_fresh(&mut self, node_id: NodeId) -> TransitionId {
        if let Some(idx) = self.default_slot {
            return TransitionId(idx);
        }
        self.intern_with_key(node_id, DEFAULT_TRANSITION, TransitionKey::DEFAULT)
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
        if key == TransitionKey::DEFAULT && let Some(idx) = self.default_slot {
            if !self.overflow.is_empty() {
                self.overflow.remove(&node_id.0);
            }
            return TransitionId(idx);
        }
        if !self.lookup.is_empty() {
            // Use `entry` only while spare capacity remains and the `u16` table is not full, so
            // lookup hits and overflow spills never allocate or rehash `lookup`.
            if self.entries.len() < u16::MAX as usize
                && self.lookup.len() < self.lookup.capacity()
            {
                let idx = *self.lookup.entry(key).or_insert_with(|| {
                    let idx = self.entries.len() as u16;
                    self.entries.push(transition);
                    self.keys.push(key);
                    if key == TransitionKey::DEFAULT {
                        self.default_slot = Some(idx);
                    }
                    idx
                });
                if !self.overflow.is_empty() {
                    self.overflow.remove(&node_id.0);
                }
                return TransitionId(idx);
            }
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
            if key == TransitionKey::DEFAULT {
                self.default_slot = Some(idx);
            }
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
    #[cfg(test)]
    pub(super) fn compact(&mut self, nodes: &mut [super::Node]) {
        self.compact_with_resting(nodes, &mut []);
    }

    pub(super) fn compact_with_resting(
        &mut self,
        nodes: &mut [super::Node],
        resting: &mut [super::resting::RestingNode],
    ) {
        if !self.is_sparse() {
            return;
        }
        let mut fresh = Self::new();
        let mut inline_remap = [u16::MAX; REMAP_INLINE];
        let mut heap_remap = Vec::new();
        let remap = alloc_remap(
            &mut inline_remap,
            &mut heap_remap,
            self.entries.len(),
            nodes.len().saturating_add(resting.len()),
        );
        let mut remap_id = |id: TransitionId, node_id: NodeId| -> TransitionId {
            let idx = id.0 as usize;
            if id != TransitionId::OVERFLOW && idx < self.entries.len() {
                if let Some(&mapped) = remap.get(idx) && mapped != u16::MAX {
                    if !fresh.overflow.is_empty() {
                        fresh.overflow.remove(&node_id.0);
                    }
                    return TransitionId(mapped);
                }
                let next = fresh.intern_with_key(node_id, self.entries[idx], self.keys[idx]);
                if next != TransitionId::OVERFLOW && let Some(slot) = remap.get_mut(idx) {
                    *slot = next.0;
                }
                return next;
            }
            let transition = self.get(id, node_id);
            fresh.intern(node_id, transition)
        };
        for node in nodes.iter_mut() {
            if node.is_alive() {
                node.transition = remap_id(node.transition, node.id);
            }
        }
        for rn in resting.iter_mut() {
            if rn.is_alive() {
                rn.transition = remap_id(rn.transition, rn.id);
            }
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

    #[inline]
    pub(super) fn node_visual(&self, i: usize) -> (Corners, Color) {
        let n = &self.nodes[i];
        self.visuals.get(n.visual, n.id)
    }
}

/// Compact 2-byte handle into [`VisualTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VisualId(u16);

const _: () = assert!(core::mem::size_of::<VisualId>() == 2);

impl VisualId {
    /// Pre-seeded slot `0` holding `(Corners::ZERO, Color::TRANSPARENT)`.
    pub(super) const DEFAULT: Self = Self(0);
    /// Sentinel indicating the node's base `(Corners, Color)` lives in [`VisualTable::overflow`].
    pub(super) const OVERFLOW: Self = Self(u16::MAX);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct VisualKey {
    radius: [u32; 4],
    fill: [u32; 4],
}

impl VisualKey {
    const DEFAULT: Self = Self { radius: [0; 4], fill: [0; 4] };

    #[inline]
    fn from_visual(radius: Corners, fill: Color) -> Self {
        Self {
            radius: radius.0.map(f32::to_bits),
            fill: [fill.r.to_bits(), fill.g.to_bits(), fill.b.to_bits(), fill.a.to_bits()],
        }
    }
}

/// Deduplicated base `(Corners, Color)` storage owned by [`super::Scene`].
///
/// [`VisualId::DEFAULT`] (`0`) always represents `(Corners::ZERO, Color::TRANSPARENT)` with zero
/// heap allocation while a scene only uses default visuals, and seeds slot `0` on the first
/// non-default insertion. Up to `65,534` custom entries live in `entries[1..=65534]`; beyond that,
/// [`VisualId::OVERFLOW`] (`u16::MAX`) spills losslessly into `overflow` keyed by [`NodeId`].
pub(super) struct VisualTable {
    entries: Vec<(Corners, Color)>,
    lookup: FxMap<VisualKey, u16>,
    overflow: FxMap<u64, (Corners, Color)>,
    removed_since_compact: bool,
}

impl VisualTable {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            lookup: FxMap::default(),
            overflow: FxMap::default(),
            removed_since_compact: false,
        }
    }

    /// O(1) fast path for interning a brand-new node's base visual (not in `overflow`).
    #[inline]
    pub(super) fn intern_fresh(&mut self, node_id: NodeId, radius: Corners, fill: Color) -> VisualId {
        let key = VisualKey::from_visual(radius, fill);
        if key == VisualKey::DEFAULT {
            VisualId::DEFAULT
        } else {
            self.intern_non_default(node_id, radius, fill, key)
        }
    }

    pub(super) fn intern(&mut self, node_id: NodeId, radius: Corners, fill: Color) -> VisualId {
        let key = VisualKey::from_visual(radius, fill);
        if key == VisualKey::DEFAULT {
            if !self.overflow.is_empty() {
                self.overflow.remove(&node_id.0);
            }
            return VisualId::DEFAULT;
        }
        self.intern_non_default(node_id, radius, fill, key)
    }

    fn intern_non_default(
        &mut self,
        node_id: NodeId,
        radius: Corners,
        fill: Color,
        key: VisualKey,
    ) -> VisualId {
        if !self.lookup.is_empty() {
            // Use `entry` only while spare capacity remains and the `u16` table is not full, so
            // lookup hits and overflow spills never allocate or rehash `lookup`.
            if self.entries.len() < u16::MAX as usize
                && self.lookup.len() < self.lookup.capacity()
            {
                let idx = *self.lookup.entry(key).or_insert_with(|| {
                    let idx = self.entries.len() as u16;
                    self.entries.push((radius, fill));
                    idx
                });
                if !self.overflow.is_empty() {
                    self.overflow.remove(&node_id.0);
                }
                return VisualId(idx);
            }
            if let Some(&idx) = self.lookup.get(&key) {
                if !self.overflow.is_empty() {
                    self.overflow.remove(&node_id.0);
                }
                return VisualId(idx);
            }
        } else if let Some(idx) = self
            .entries
            .get(1..)
            .and_then(|custom| custom.iter().position(|&(r, c)| VisualKey::from_visual(r, c) == key))
        {
            return VisualId((idx + 1) as u16);
        }

        if self.entries.is_empty() {
            self.entries.push((Corners::ZERO, Color::TRANSPARENT));
        }
        if self.entries.len() < u16::MAX as usize {
            let idx = self.entries.len() as u16;
            self.entries.push((radius, fill));
            if !self.lookup.is_empty() {
                self.lookup.insert(key, idx);
            } else if self.entries.len() >= LINEAR_SCAN_LIMIT {
                // Slot 0 is always `VisualKey::DEFAULT`, handled before `intern_non_default`.
                self.lookup.reserve(self.entries.len() - 1);
                for (k, &(r, c)) in self.entries.iter().enumerate().skip(1) {
                    self.lookup.insert(VisualKey::from_visual(r, c), k as u16);
                }
            }
            if !self.overflow.is_empty() {
                self.overflow.remove(&node_id.0);
            }
            return VisualId(idx);
        }

        self.overflow.insert(node_id.0, (radius, fill));
        VisualId::OVERFLOW
    }

    #[inline]
    pub(super) fn get(&self, id: VisualId, node_id: NodeId) -> (Corners, Color) {
        if id == VisualId::DEFAULT {
            (Corners::ZERO, Color::TRANSPARENT)
        } else if id != VisualId::OVERFLOW {
            self.entries.get(id.0 as usize).copied().unwrap_or((Corners::ZERO, Color::TRANSPARENT))
        } else {
            self.overflow.get(&node_id.0).copied().unwrap_or((Corners::ZERO, Color::TRANSPARENT))
        }
    }

    #[inline]
    pub(super) fn release(&mut self, id: VisualId, node_id: NodeId) {
        if id == VisualId::OVERFLOW {
            if !self.overflow.is_empty() {
                self.overflow.remove(&node_id.0);
            }
            self.removed_since_compact = true;
        } else if id != VisualId::DEFAULT {
            self.removed_since_compact = true;
        }
    }

    pub(super) fn is_sparse(&self) -> bool {
        self.removed_since_compact
            || self.entries.capacity() > (self.entries.len().saturating_mul(2)).max(64)
            || self.lookup.capacity() > (self.lookup.len().saturating_mul(2)).max(64)
            || self.overflow.capacity() > (self.overflow.len().saturating_mul(2)).max(16)
    }

    /// Rebuilds the table around base visuals still referenced by live nodes and rewrites each
    /// live node's [`VisualId`]. Idempotent when called twice in a row.
    #[cfg(test)]
    pub(super) fn compact(&mut self, nodes: &mut [super::Node]) {
        self.compact_with_resting(nodes, &mut []);
    }

    pub(super) fn compact_with_resting(
        &mut self,
        nodes: &mut [super::Node],
        resting: &mut [super::resting::RestingNode],
    ) {
        if !self.is_sparse() {
            return;
        }
        let mut fresh = Self::new();
        let mut inline_remap = [u16::MAX; REMAP_INLINE];
        let mut heap_remap = Vec::new();
        let remap = alloc_remap(
            &mut inline_remap,
            &mut heap_remap,
            self.entries.len(),
            nodes.len().saturating_add(resting.len()),
        );
        let mut remap_id = |id: VisualId, node_id: NodeId| -> VisualId {
            let idx = id.0 as usize;
            if id != VisualId::OVERFLOW && idx < self.entries.len() {
                if let Some(&mapped) = remap.get(idx) && mapped != u16::MAX {
                    if !fresh.overflow.is_empty() {
                        fresh.overflow.remove(&node_id.0);
                    }
                    return VisualId(mapped);
                }
                let (radius, fill) = self.entries[idx];
                let next = fresh.intern(node_id, radius, fill);
                if next != VisualId::OVERFLOW && let Some(slot) = remap.get_mut(idx) {
                    *slot = next.0;
                }
                return next;
            }
            let (radius, fill) = self.get(id, node_id);
            fresh.intern(node_id, radius, fill)
        };
        for node in nodes.iter_mut() {
            if node.is_alive() && node.visual != VisualId::DEFAULT {
                node.visual = remap_id(node.visual, node.id);
            }
        }
        for rn in resting.iter_mut() {
            if rn.is_alive() && rn.visual != VisualId::DEFAULT {
                rn.visual = remap_id(rn.visual, rn.id);
            }
        }
        *self = fresh;
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(size_of::<(Corners, Color)>())
            .saturating_add(
                self.lookup
                    .capacity()
                    .saturating_mul(size_of::<(VisualKey, u16)>() + 1),
            )
            .saturating_add(
                self.overflow
                    .capacity()
                    .saturating_mul(size_of::<(u64, (Corners, Color))>() + 1),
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

    #[cfg(test)]
    pub(super) fn entries_capacity(&self) -> usize {
        self.entries.capacity()
    }
}
