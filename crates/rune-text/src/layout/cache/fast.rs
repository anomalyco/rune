//! Identity 64-bit hasher for pre-avalanched [`super::super::hash::KeyHasher`] keys and a
//! 64-slot direct-mapped L1 hit table backed by [`std::rc::Weak`] so warm lookups stay L1-resident
//! without altering `Rc::strong_count` (preserving SLRU pinning, in-place re-break, and recycling).

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::rc::{Rc, Weak};

use crate::BrokenParagraph;

/// Identity hasher for 64-bit keys already produced by [`crate::layout::hash::KeyHasher`].
#[derive(Clone, Copy, Default)]
pub(crate) struct NoHash64Hasher(u64);

impl Hasher for NoHash64Hasher {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        debug_assert!(false, "NoHash64Hasher expects u64 keys");
        for &b in bytes {
            self.0 = self.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (b as u64);
        }
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }
}

/// Zero-overhead [`BuildHasher`] for pre-mixed 64-bit layout cache keys.
#[derive(Clone, Copy, Default)]
pub(crate) struct NoHash64;

impl BuildHasher for NoHash64 {
    type Hasher = NoHash64Hasher;

    #[inline(always)]
    fn build_hasher(&self) -> Self::Hasher {
        NoHash64Hasher(0)
    }
}

/// `HashMap<u64, V>` keyed by pre-mixed 64-bit layout/shape hashes with identity hashing.
pub(crate) type KeyMap<V> = HashMap<u64, V, NoHash64>;

/// Number of direct-mapped L1 hit slots (power of two; `64 * 24 B = 1,536 B`, L1-resident).
pub(crate) const L1_SLOTS: usize = 64;
const L1_MASK: usize = L1_SLOTS - 1;

struct L1Slot {
    key: u64,
    used_gen: u32,
    epoch: u32,
    weak: Weak<BrokenParagraph>,
}

impl L1Slot {
    #[inline]
    fn empty() -> Self {
        Self {
            key: 0,
            used_gen: 0,
            epoch: 0,
            weak: Weak::new(),
        }
    }
}

/// 64-slot direct-mapped L1 warm-hit table for `Cache<Rc<BrokenParagraph>>`.
///
/// Stores `Weak<BrokenParagraph>` rather than `Rc` so cached layouts keep `Rc::strong_count == 1`
/// when unmounted, preserving in-place re-break, SLRU eviction, and `LayoutPool` recycling.
pub(crate) struct L1Cache {
    epoch: u32,
    slots: [L1Slot; L1_SLOTS],
}

impl L1Cache {
    pub(crate) fn new() -> Box<Self> {
        Box::new(Self {
            epoch: 1,
            slots: std::array::from_fn(|_| L1Slot::empty()),
        })
    }

    /// Returns a cloned `Rc<BrokenParagraph>` on an exact `(key, used_gen, epoch)` match in O(1).
    /// Only matches hits within the same commit generation `g` so cross-commit hits still run
    /// `Entry::touch(g)` for SLRU promotion.
    #[inline(always)]
    pub(crate) fn get(&self, key: u64, g: u32) -> Option<Rc<BrokenParagraph>> {
        let slot = &self.slots[(key as usize) & L1_MASK];
        if slot.key == key && slot.used_gen == g && slot.epoch == self.epoch {
            return slot.weak.upgrade();
        }
        None
    }

    #[inline(always)]
    pub(crate) fn put(&mut self, key: u64, g: u32, rc: &Rc<BrokenParagraph>) {
        let slot = &mut self.slots[(key as usize) & L1_MASK];
        slot.key = key;
        slot.used_gen = g;
        slot.epoch = self.epoch;
        slot.weak = Rc::downgrade(rc);
    }

    /// Drops the single L1 slot matching `key` immediately so `Rc::make_mut` / `Rc::try_unwrap`
    /// observes `weak_count == 0`.
    #[inline]
    pub(crate) fn evict_slot(&mut self, key: u64) {
        let slot = &mut self.slots[(key as usize) & L1_MASK];
        if slot.key == key && slot.epoch == self.epoch {
            slot.epoch = 0;
            slot.weak = Weak::new();
        }
    }

    /// Invalidates every L1 slot and drops all held `Weak` handles.
    #[inline]
    pub(crate) fn invalidate_all(&mut self) {
        for slot in &mut self.slots {
            if slot.epoch != 0 {
                slot.epoch = 0;
                slot.weak = Weak::new();
            }
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
        }
    }
}
/// Deferred-touch state machine for [`TextSystem::touch_kept_layouts`], amortizing steady-state
/// O(N) cache scans while guaranteeing an immediate flush before eviction or trimming.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum KeptTouchState {
    #[default]
    Untouched,
    Fresh {
        last_gen: u32,
    },
    Deferred {
        last_gen: u32,
        pending_gen: u32,
    },
}

/// `shape_key -> layout_key` index for width-only re-breaks, attributing its hashbrown bucket
/// capacity to `rune.text.caches` (`CACHES_GAUGE`).
#[derive(Default)]
pub(crate) struct ShapeIndex {
    pub(super) map: KeyMap<u64>,
    lease: super::CacheLease,
    pub(super) evict_debt: usize,
    /// Set whenever `layouts` drops entries without notifying `ShapeIndex` (such as generic
    /// `layouts.retain(...)` during `rest()`), forcing the next `retain_shapes` or superseded pass
    /// to run a full retain+repoint sweep even if `map.len() == layouts.len()`.
    pub(super) untracked: bool,
    kept_touch: KeptTouchState,
}

pub(crate) struct ShapeEntry<'a> {
    index: &'a mut ShapeIndex,
    key: u64,
}

impl ShapeEntry<'_> {
    #[inline]
    pub(crate) fn or_insert(self, default: u64) {
        let prev_cap = self.index.map.capacity();
        self.index.map.entry(self.key).or_insert(default);
        if self.index.map.capacity() != prev_cap {
            self.index.sync_gauge();
        }
    }
}

impl ShapeIndex {
    #[inline]
    pub(crate) fn map_bytes(&self) -> usize {
        super::hashbrown_map_bytes(self.map.capacity(), std::mem::size_of::<(u64, u64)>())
    }

    #[inline]
    pub(crate) fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.map_bytes());
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }

    #[inline]
    pub(crate) fn entry(&mut self, key: u64) -> ShapeEntry<'_> {
        ShapeEntry { index: self, key }
    }

    #[inline]
    pub(crate) fn insert(&mut self, k: u64, v: u64) -> Option<u64> {
        let prev_cap = self.map.capacity();
        let prev = self.map.insert(k, v);
        if self.map.capacity() != prev_cap {
            self.sync_gauge();
        }
        prev
    }

    #[inline]
    pub(crate) fn remove(&mut self, k: &u64) -> Option<u64> {
        let removed = self.map.remove(k);
        if removed.is_some() {
            self.evict_debt = self.evict_debt.saturating_add(1);
        }
        removed
    }

    #[inline]
    pub(super) fn note_evicted(&mut self, shape: u64, key: u64) {
        if self.map.get(&shape) == Some(&key) {
            self.map.remove(&shape);
        }
        self.evict_debt = self.evict_debt.saturating_add(1);
    }

    #[inline]
    pub(crate) fn evict_debt(&self) -> usize {
        self.evict_debt
    }

    #[inline]
    pub(super) fn mark_untracked(&mut self) {
        self.untracked = true;
    }

    #[inline]
    pub(super) fn is_untracked(&self) -> bool {
        self.untracked
    }

    /// True when every entry in `self.map` is known live in `layouts` (no untracked `retain`) and
    /// `self.map.len() == layouts_len`, establishing an exact 1-to-1 bijection between `shapes`
    /// and `layouts`.
    #[inline]
    pub(super) fn is_exact(&self, layouts_len: usize) -> bool {
        !self.untracked && self.map.len() == layouts_len
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.evict_debt = 0;
        self.untracked = false;
        self.kept_touch = KeptTouchState::Untouched;
        self.sync_gauge();
    }

    #[inline]
    pub(super) fn try_defer_kept_touch(&mut self, g: u32, max_commits: u32) -> bool {
        match self.kept_touch {
            KeptTouchState::Fresh { last_gen } | KeptTouchState::Deferred { last_gen, .. }
                if g.wrapping_sub(last_gen) < max_commits =>
            {
                self.kept_touch = KeptTouchState::Deferred {
                    last_gen,
                    pending_gen: g,
                };
                true
            }
            _ => false,
        }
    }

    #[inline]
    pub(super) fn mark_kept_touch_fresh(&mut self, g: u32) {
        self.kept_touch = KeptTouchState::Fresh { last_gen: g };
    }

    #[inline]
    pub(super) fn pending_kept_touch_gen(&self) -> Option<u32> {
        match self.kept_touch {
            KeptTouchState::Deferred { pending_gen, .. } => Some(pending_gen),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn take_pending_kept_touch(&mut self) -> Option<(u32, u32)> {
        match self.kept_touch {
            KeptTouchState::Deferred {
                last_gen,
                pending_gen,
            } => {
                self.kept_touch = KeptTouchState::Fresh {
                    last_gen: pending_gen,
                };
                Some((last_gen, pending_gen))
            }
            _ => None,
        }
    }

    #[inline]
    pub(super) fn reset_kept_touch(&mut self) {
        self.kept_touch = KeptTouchState::Untouched;
    }

    #[inline]
    pub(crate) fn shrink_to_floor(&mut self, floor: usize) {
        let cap = self.map.len().saturating_mul(2).max(floor);
        if self.map.capacity() > crate::hash_usable_cap(cap) {
            self.map.shrink_to(cap);
            self.sync_gauge();
        }
    }
}

impl std::ops::Deref for ShapeIndex {
    type Target = KeyMap<u64>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl<T> super::Cache<T> {
    #[inline]
    pub(super) fn has_probationary(&self) -> bool {
        self.has_probationary
    }

    #[inline]
    pub(super) fn used_gen_bytes(&self, g: u32) -> u64 {
        if self.used_gen == g {
            self.used_gen_bytes
        } else {
            0
        }
    }

    #[inline]
    pub(super) fn oldest_prob_gen(&self) -> u32 {
        self.oldest_prob_gen
    }

    #[inline]
    pub(super) fn prob_bytes(&self) -> u64 {
        if self.has_probationary {
            self.prob_bytes
        } else {
            0
        }
    }

    #[inline]
    pub(super) fn sync_prob_scan(&mut self, has_prob: bool, oldest_prob_gen: u32, prob_bytes: u64) {
        self.has_probationary = has_prob;
        self.oldest_prob_gen = oldest_prob_gen;
        self.prob_bytes = if has_prob { prob_bytes } else { 0 };
        if !has_prob {
            self.reset_prob_ring();
        }
    }

    #[inline]
    pub(super) fn note_used_after_insert(&mut self, g: u32, cost: u32) {
        if self.map.len() == 1 {
            self.used_gen = g;
            self.used_gen_bytes = cost as u64;
        } else if self.used_gen == g {
            self.used_gen_bytes = self.used_gen_bytes.saturating_add(cost as u64);
        } else if g.wrapping_sub(self.used_gen) < (1u32 << 31) {
            self.used_gen = g;
            self.used_gen_bytes = cost as u64;
        }
    }

    #[inline]
    pub(crate) fn note_used_touch(&mut self, g: u32, cost: u32, was_promoted: bool) {
        if self.used_gen == g {
            self.used_gen_bytes = self.used_gen_bytes.saturating_add(cost as u64);
        } else if g.wrapping_sub(self.used_gen) < (1u32 << 31) {
            self.used_gen = g;
            self.used_gen_bytes = cost as u64;
        }
        if !was_promoted {
            self.prob_bytes = self.prob_bytes.saturating_sub(cost as u64);
        }
    }

    /// Touches the cached entry at `key` for commit `g`, updating `used_gen_bytes` and
    /// `prob_bytes` accounting, and returns a mutable reference to it.
    #[inline]
    pub(crate) fn get_mut_touch(&mut self, key: &u64, g: u32) -> Option<&mut super::Entry<T>> {
        let entry = self.map.get_mut(key)?;
        let (was_used, was_promoted, cost) = (entry.used, entry.is_promoted(), entry.cost);
        entry.touch(g);
        if was_used != g {
            if self.used_gen == g {
                self.used_gen_bytes = self.used_gen_bytes.saturating_add(cost as u64);
            } else if g.wrapping_sub(self.used_gen) < (1u32 << 31) {
                self.used_gen = g;
                self.used_gen_bytes = cost as u64;
            }
            if !was_promoted {
                self.prob_bytes = self.prob_bytes.saturating_sub(cost as u64);
            }
        }
        Some(entry)
    }

    #[inline]
    pub(super) fn note_prob_entry(&mut self, key: u64, used: u32, cost: u32) {
        if !self.has_probationary {
            self.has_probationary = true;
            self.oldest_prob_gen = used;
            self.prob_bytes = cost as u64;
        } else {
            let diff = self.oldest_prob_gen.wrapping_sub(used);
            if diff != 0 && diff < (1u32 << 31) {
                self.oldest_prob_gen = used;
            }
            self.prob_bytes = self.prob_bytes.saturating_add(cost as u64);
        }
        self.push_prob_ring(key, used);
    }

    #[inline]
    pub(super) fn note_removed_entry(&mut self, used: u32, cost: u32, promoted: bool) {
        if used == self.used_gen {
            self.used_gen_bytes = self.used_gen_bytes.saturating_sub(cost as u64);
        }
        if !promoted {
            self.prob_bytes = self.prob_bytes.saturating_sub(cost as u64);
        }
    }

    #[inline]
    pub(super) fn touch_where(&mut self, g: u32, mut pred: impl FnMut(&T, u32, bool) -> bool) {
        if self.map.is_empty() {
            return;
        }
        let target_gen = if self.used_gen.wrapping_sub(g) < (1u32 << 31) {
            self.used_gen
        } else {
            g
        };
        let mut used_g = 0u64;
        let mut has_prob = false;
        let mut oldest_prob = 0u32;
        let mut prob_bytes = 0u64;
        for e in self.map.values_mut() {
            let advance = g.wrapping_sub(e.used);
            if advance != 0 && advance < (1u32 << 31) && pred(&e.value, e.used, e.is_promoted()) {
                e.touch(g);
            }
            if e.used == target_gen {
                used_g = used_g.saturating_add(e.cost as u64);
            }
            if !e.is_promoted() {
                if !has_prob
                    || target_gen.wrapping_sub(e.used) > target_gen.wrapping_sub(oldest_prob)
                {
                    has_prob = true;
                    oldest_prob = e.used;
                }
                prob_bytes = prob_bytes.saturating_add(e.cost as u64);
            }
        }
        self.used_gen = target_gen;
        self.used_gen_bytes = used_g;
        self.sync_prob_scan(has_prob, oldest_prob, prob_bytes);
    }
}

/// ABA-safe 64-byte inline L0 front-cache for repeated short plain `TextSystem::layout_rich`
/// lookups (such as measure -> paint). Stores exact key fields and an inline byte copy (never raw
/// pointers) plus precomputed `(raw_sk, shape_key, layout_key)` so hits skip `plain_layout_keys`
/// hashing while retrieving the `Rc<BrokenParagraph>` through `Cache::get_hit_rc` (preserving
/// `L1Cache` weak-ref invariants, `Rc::strong_count == 1` for in-place re-break/recycling, and
/// cross-generation SLRU touch tracking).
pub(crate) struct PlainHitL0 {
    text_buf: [u8; 64],
    text_len: u8,
    style: rune_core::tok::TextStyle,
    scale_bits: u32,
    max_width_bits: Option<u32>,
    family_features_hash: u64,
    pub(crate) raw_sk: u64,
    pub(crate) shape_key: u64,
    pub(crate) layout_key: u64,
}

impl PlainHitL0 {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_keys(
        text: &str,
        style: rune_core::tok::TextStyle,
        scale: f32,
        max_width: Option<f32>,
        family_features_hash: u64,
        raw_sk: u64,
        shape_key: u64,
        layout_key: u64,
    ) -> Self {
        let mut text_buf = [0u8; 64];
        let bytes = text.as_bytes();
        text_buf[..bytes.len()].copy_from_slice(bytes);
        Self {
            text_buf,
            text_len: bytes.len() as u8,
            style,
            scale_bits: scale.to_bits(),
            max_width_bits: max_width.map(f32::to_bits),
            family_features_hash,
            raw_sk,
            shape_key,
            layout_key,
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        text: &str,
        style: rune_core::tok::TextStyle,
        scale: f32,
        max_width: Option<f32>,
        family_features_hash: u64,
        raw_sk: u64,
        shape_key: u64,
        layout_key: u64,
    ) {
        let bytes = text.as_bytes();
        self.text_buf[..bytes.len()].copy_from_slice(bytes);
        self.text_len = bytes.len() as u8;
        self.style = style;
        self.scale_bits = scale.to_bits();
        self.max_width_bits = max_width.map(f32::to_bits);
        self.family_features_hash = family_features_hash;
        self.raw_sk = raw_sk;
        self.shape_key = shape_key;
        self.layout_key = layout_key;
    }

    #[inline]
    pub(crate) fn matches(
        &self,
        text: &str,
        style: rune_core::tok::TextStyle,
        scale: f32,
        max_width: Option<f32>,
        family_features_hash: u64,
    ) -> bool {
        let bytes = text.as_bytes();
        usize::from(self.text_len) == bytes.len()
            && self.scale_bits == scale.to_bits()
            && self.max_width_bits == max_width.map(f32::to_bits)
            && self.family_features_hash == family_features_hash
            && style_bits_eq(self.style, style)
            && &self.text_buf[..bytes.len()] == bytes
    }
}

#[inline]
fn style_bits_eq(a: rune_core::tok::TextStyle, b: rune_core::tok::TextStyle) -> bool {
    a.size.to_bits() == b.size.to_bits()
        && a.weight.to_bits() == b.weight.to_bits()
        && a.line_height.to_bits() == b.line_height.to_bits()
        && a.tracking.to_bits() == b.tracking.to_bits()
        && a.italic == b.italic
        && a.family == b.family
        && optical_size_bits_eq(a.optical_size, b.optical_size)
        && a.variations == b.variations
        && a.features == b.features
}

#[inline]
fn optical_size_bits_eq(
    a: rune_core::tok::OpticalSize,
    b: rune_core::tok::OpticalSize,
) -> bool {
    use rune_core::tok::OpticalSize;
    match (a, b) {
        (OpticalSize::Auto, OpticalSize::Auto)
        | (OpticalSize::FontDefault, OpticalSize::FontDefault) => true,
        (OpticalSize::Fixed(x), OpticalSize::Fixed(y)) => x.to_bits() == y.to_bits(),
        _ => false,
    }
}

#[cfg(test)]
#[path = "fast_tests.rs"]
mod fast_tests;
