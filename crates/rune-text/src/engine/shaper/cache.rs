//! Borrowed lookup keys (`InstanceKeyRef`, `PlanKeyRef`, `MetricsKeyRef`) and bounded
//! [`SmallLru`] cache backing [`super::Shaper`].
//!
//! Cache hits and in-place overwrites compare borrowed stack slices directly against owned
//! entries without allocating temporary `Vec` or `String` keys; owned keys are materialized
//! solely on cache misses or new insertions.

#![forbid(unsafe_code)]

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_font::{F2Dot14, Feature, FontRef, Tag, UnicodeBuffer};

use crate::fonts::collection::FamilyId;

use super::super::Variation;
use super::{
    AsciiTableState, EST_SHAPE_PLAN_BYTES, EST_SHAPER_DATA_BYTES, LIVE_ENGINE_SHAPER_BYTES, Shaper,
    window,
};

static EXACT_MASKS_EPOCH: AtomicUsize = AtomicUsize::new(0);

/// Records that a cached `AsciiShapeTable` lazily populated its `exact_masks` `OnceLock` outside
/// `Shaper`, prompting the next [`Shaper::sync_retained_bytes`] to rescan LRU table bytes.
#[inline]
pub(crate) fn note_ascii_exact_masks_init() {
    EXACT_MASKS_EPOCH.fetch_add(1, Ordering::Release);
}

#[cfg(test)]
#[inline]
pub(super) fn exact_masks_epoch() -> usize {
    EXACT_MASKS_EPOCH.load(Ordering::Acquire)
}

/// Borrowed, stack-only `Copy` key capable of matching a stored owned key without heap
/// allocation and materializing the owned form solely on cache miss / insertion.
pub(super) trait LookupKey<Owned>: Copy {
    fn matches(self, stored: &Owned) -> bool;
    fn to_owned_key(self) -> Owned;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct DataKey {
    pub(super) blob_id: u64,
    pub(super) index: u32,
}

impl LookupKey<DataKey> for DataKey {
    #[inline]
    fn matches(self, stored: &DataKey) -> bool {
        self == *stored
    }

    #[inline]
    fn to_owned_key(self) -> DataKey {
        self
    }
}

const INLINE_VAR_SETTINGS: usize = 16;
const INLINE_VAR_COORDS: usize = 8;

/// Stack-backed canonical normalized `F2Dot14` coordinates (empty for static faces or all-zero
/// default instances), keeping warmed hits allocation-free for faces with `<= 8` axes and
/// `<= 16` combined variation settings.
pub(super) struct NormalizedCoords {
    inline: [F2Dot14; INLINE_VAR_COORDS],
    heap: Vec<F2Dot14>,
    len: usize,
}

impl NormalizedCoords {
    /// Normalizes `synth` followed by `vars` (last-wins on duplicate tags, unknown tags ignored,
    /// applying `avar` when present) against `font`'s `fvar` table.
    pub(super) fn resolve(
        font: Option<&FontRef<'_>>,
        synth: &[([u8; 4], f32)],
        vars: &[Variation],
    ) -> Self {
        let mut out = Self { inline: [F2Dot14::ZERO; INLINE_VAR_COORDS], heap: Vec::new(), len: 0 };
        let total = synth.len() + vars.len();
        if total == 0 {
            return out;
        }
        let Some(font) = font else {
            return out;
        };
        let Ok(Some(fvar)) = font.fvar() else {
            return out;
        };
        let axis_count = usize::from(fvar.axis_count());
        if axis_count == 0 {
            return out;
        }
        let Ok(avar) = font.avar() else {
            return out;
        };
        let mut inline_settings = [(Tag::new([0; 4]), 0.0_f32); INLINE_VAR_SETTINGS];
        let mut heap_settings = Vec::new();
        let settings: &[(Tag, f32)] = if total <= INLINE_VAR_SETTINGS {
            let mut i = 0;
            for &(tag, val) in synth {
                inline_settings[i] = (Tag::new(tag), val);
                i += 1;
            }
            for v in vars {
                inline_settings[i] = (Tag::new(v.tag), v.value);
                i += 1;
            }
            &inline_settings[..i]
        } else {
            heap_settings.reserve(total);
            heap_settings.extend(synth.iter().map(|&(tag, val)| (Tag::new(tag), val)));
            heap_settings.extend(vars.iter().map(|v| (Tag::new(v.tag), v.value)));
            &heap_settings
        };
        if axis_count <= INLINE_VAR_COORDS {
            let written = fvar.normalize_coords_into_slice(
                avar.as_ref(),
                settings,
                &mut out.inline[..axis_count],
            );
            if written == axis_count && out.inline[..written].iter().any(|c| c.to_raw() != 0) {
                out.len = written;
            }
        } else if rune_font::normalize_coords(&fvar, avar.as_ref(), settings, &mut out.heap).is_ok()
            && out.heap.iter().any(|c| c.to_raw() != 0)
        {
            out.len = out.heap.len();
        } else {
            out.heap.clear();
        }
        out
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[F2Dot14] {
        if self.heap.is_empty() { &self.inline[..self.len] } else { &self.heap[..self.len] }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct InstanceKey {
    pub(super) blob_id: u64,
    pub(super) index: u32,
    pub(super) coords: Vec<i16>,
}

impl InstanceKey {
    pub(super) fn heap_bytes(&self) -> usize {
        self.coords.capacity() * std::mem::size_of::<i16>()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct InstanceKeyRef<'a> {
    pub(super) blob_id: u64,
    pub(super) index: u32,
    pub(super) coords: &'a [F2Dot14],
}

impl LookupKey<InstanceKey> for InstanceKeyRef<'_> {
    #[inline]
    fn matches(self, stored: &InstanceKey) -> bool {
        self.blob_id == stored.blob_id
            && self.index == stored.index
            && self.coords.len() == stored.coords.len()
            && self
                .coords
                .iter()
                .zip(stored.coords.iter())
                .all(|(c, &st)| c.to_raw() == st)
    }

    fn to_owned_key(self) -> InstanceKey {
        #[cfg(test)]
        test_counters::note_instance_owned();
        InstanceKey {
            blob_id: self.blob_id,
            index: self.index,
            coords: self.coords.iter().map(|c| c.to_raw()).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PlanKey {
    pub(super) instance: InstanceKey,
    pub(super) dir: u8,
    pub(super) script: [u8; 4],
    pub(super) lang: Option<String>,
    pub(super) features: Vec<([u8; 4], u32)>,
}

impl PlanKey {
    pub(super) fn heap_bytes(&self) -> usize {
        self.instance.heap_bytes()
            + self.lang.as_ref().map_or(0, String::capacity)
            + self.features.capacity() * std::mem::size_of::<([u8; 4], u32)>()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PlanKeyRef<'a> {
    pub(super) instance: InstanceKeyRef<'a>,
    pub(super) dir: u8,
    pub(super) script: [u8; 4],
    pub(super) lang: Option<&'a str>,
    pub(super) features: &'a [Feature],
}

impl LookupKey<PlanKey> for PlanKeyRef<'_> {
    #[inline]
    fn matches(self, stored: &PlanKey) -> bool {
        self.dir == stored.dir
            && self.script == stored.script
            && self.lang == stored.lang.as_deref()
            && self.features.len() == stored.features.len()
            && self.instance.matches(&stored.instance)
            && self
                .features
                .iter()
                .zip(stored.features.iter())
                .all(|(f, &(st, sv))| f.tag.to_bytes() == st && f.value == sv)
    }

    fn to_owned_key(self) -> PlanKey {
        #[cfg(test)]
        test_counters::note_plan_owned();
        PlanKey {
            instance: self.instance.to_owned_key(),
            dir: self.dir,
            script: self.script,
            lang: self.lang.map(str::to_owned),
            features: self.features.iter().map(|f| (f.tag.to_bytes(), f.value)).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct MetricsKey {
    pub(super) blob_id: u64,
    pub(super) index: u32,
    pub(super) size_bits: u32,
    pub(super) coords: Vec<i16>,
}

impl MetricsKey {
    pub(super) fn heap_bytes(&self) -> usize {
        self.coords.capacity() * std::mem::size_of::<i16>()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MetricsKeyRef<'a> {
    pub(super) blob_id: u64,
    pub(super) index: u32,
    pub(super) size_bits: u32,
    pub(super) coords: &'a [F2Dot14],
}

impl LookupKey<MetricsKey> for MetricsKeyRef<'_> {
    #[inline]
    fn matches(self, stored: &MetricsKey) -> bool {
        self.blob_id == stored.blob_id
            && self.index == stored.index
            && self.size_bits == stored.size_bits
            && self.coords.len() == stored.coords.len()
            && self
                .coords
                .iter()
                .zip(stored.coords.iter())
                .all(|(c, &st)| c.to_raw() == st)
    }

    fn to_owned_key(self) -> MetricsKey {
        #[cfg(test)]
        test_counters::note_metrics_owned();
        MetricsKey {
            blob_id: self.blob_id,
            index: self.index,
            size_bits: self.size_bits,
            coords: self.coords.iter().map(|c| c.to_raw()).collect(),
        }
    }
}

pub(super) struct SmallLru<K, V> {
    pub(super) entries: Vec<(K, V, u64)>,
    cap: usize,
    tick: u64,
    dirty: bool,
}

impl<K, V> SmallLru<K, V> {
    pub(super) fn new(cap: usize) -> Self {
        Self { entries: Vec::with_capacity(cap.min(16)), cap, tick: 0, dirty: false }
    }

    #[inline]
    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub(super) fn take_dirty(&mut self) -> bool {
        if self.dirty {
            self.dirty = false;
            true
        } else {
            false
        }
    }

    #[inline]
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    #[inline]
    fn evict_slot(&self) -> usize {
        self.entries
            .iter()
            .enumerate()
            .min_by_key(|(_, (_, _, stamp))| *stamp)
            .map_or(0, |(idx, _)| idx)
    }

    /// Returns a mutable reference to an existing value without marking the table's retained-byte
    /// total dirty; callers must not change `V`'s retained heap allocation size through this hook.
    pub(super) fn get_mut<Q: LookupKey<K>>(&mut self, key: Q) -> Option<&mut V> {
        let pos = self.entries.iter().position(|(k, _, _)| key.matches(k))?;
        let t = self.next_tick();
        self.entries[pos].2 = t;
        Some(&mut self.entries[pos].1)
    }

    pub(super) fn get_or_insert_with<Q: LookupKey<K>>(
        &mut self,
        key: Q,
        f: impl FnOnce() -> V,
    ) -> (&mut V, bool) {
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| key.matches(k)) {
            let t = self.next_tick();
            self.entries[pos].2 = t;
            return (&mut self.entries[pos].1, false);
        }
        let t = self.next_tick();
        self.dirty = true;
        if self.entries.len() >= self.cap {
            let slot = self.evict_slot();
            self.entries[slot] = (key.to_owned_key(), f(), t);
            return (&mut self.entries[slot].1, true);
        }
        let slot = self.entries.len();
        self.entries.push((key.to_owned_key(), f(), t));
        (&mut self.entries[slot].1, true)
    }

    pub(super) fn try_get_or_insert_with<Q: LookupKey<K>, E>(
        &mut self,
        key: Q,
        f: impl FnOnce() -> Result<V, E>,
    ) -> Result<(&mut V, bool), E> {
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| key.matches(k)) {
            let t = self.next_tick();
            self.entries[pos].2 = t;
            return Ok((&mut self.entries[pos].1, false));
        }
        let val = f()?;
        let t = self.next_tick();
        self.dirty = true;
        if self.entries.len() >= self.cap {
            let slot = self.evict_slot();
            self.entries[slot] = (key.to_owned_key(), val, t);
            return Ok((&mut self.entries[slot].1, true));
        }
        let slot = self.entries.len();
        self.entries.push((key.to_owned_key(), val, t));
        Ok((&mut self.entries[slot].1, true))
    }

    pub(super) fn insert<Q: LookupKey<K>>(&mut self, key: Q, val: V) {
        self.dirty = true;
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| key.matches(k)) {
            let t = self.next_tick();
            self.entries[pos].1 = val;
            self.entries[pos].2 = t;
            return;
        }
        let t = self.next_tick();
        if self.entries.len() >= self.cap {
            let slot = self.evict_slot();
            self.entries[slot] = (key.to_owned_key(), val, t);
            return;
        }
        self.entries.push((key.to_owned_key(), val, t));
    }

    pub(super) fn clear(&mut self) {
        if !self.entries.is_empty() {
            self.dirty = true;
        }
        self.entries.clear();
        self.tick = 0;
    }

    #[cfg(test)]
    pub(super) fn ordered_entries(&self) -> Vec<(K, V)>
    where
        K: Clone,
        V: Clone,
    {
        let mut by_recency: Vec<(u64, K, V)> = self
            .entries
            .iter()
            .map(|(k, v, t)| (*t, k.clone(), v.clone()))
            .collect();
        by_recency.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        by_recency.into_iter().map(|(_, k, v)| (k, v)).collect()
    }
}

impl Shaper {
    pub(super) fn lru_retained_bytes(&self) -> usize {
        let ascii_bytes: usize = self
            .ascii_cache
            .entries
            .iter()
            .map(|(k, v, _)| {
                k.heap_bytes()
                    + match v {
                        AsciiTableState::Ready(t, seed) => t.heap_bytes() + seed.as_deref().map_or(0, super::super::ascii_table::PunctSeed::heap_bytes),
                        AsciiTableState::Cold(_) | AsciiTableState::Ineligible => 0,
                    }
            })
            .sum();
        let inst_key_bytes: usize =
            self.instance_cache.entries.iter().map(|(k, _, _)| k.heap_bytes()).sum();
        let plan_key_bytes: usize =
            self.plan_cache.entries.iter().map(|(k, _, _)| k.heap_bytes()).sum();
        let metrics_key_bytes: usize =
            self.metrics_cache.entries.iter().map(|(k, _, _)| k.heap_bytes()).sum();
        self.data_cache.entries.len() * EST_SHAPER_DATA_BYTES
            + self.plan_cache.entries.len() * EST_SHAPE_PLAN_BYTES
            + self.instance_cache.entries.len() * 128
            + self.metrics_cache.entries.len() * 96
            + inst_key_bytes
            + plan_key_bytes
            + metrics_key_bytes
            + ascii_bytes
            + self.face_audit_cache.heap_bytes()
    }

    pub(super) fn scratch_retained_bytes(&self) -> usize {
        let unicode_buffer_bytes = self.buffer.as_ref().map_or(0, UnicodeBuffer::allocated_bytes);
        self.seg_scratch.retained_bytes()
            + self.features_scratch.capacity() * std::mem::size_of::<Feature>()
            + self.cluster_scratch.chars.capacity() * std::mem::size_of::<(char, bool, bool)>()
            + self.family_scratch.capacity() * std::mem::size_of::<FamilyId>()
            + self.face_buckets.retained_bytes()
            + self.char_bytes_scratch.capacity() * std::mem::size_of::<u32>()
            + self.char_offsets_scratch.capacity() * std::mem::size_of::<usize>()
            + self.segments_scratch.capacity() * std::mem::size_of::<window::ItemizedSegment>()
            + self.box_splits_scratch.capacity() * std::mem::size_of::<usize>()
            + self.pre_trak_scratch.capacity() * std::mem::size_of::<(Range<usize>, f32)>()
            + unicode_buffer_bytes
            + self.window_builder_retained_bytes()
    }

    #[inline]
    fn take_lru_dirty(&mut self) -> bool {
        let epoch = EXACT_MASKS_EPOCH.load(Ordering::Acquire);
        let masks_changed = if epoch != self.exact_masks_epoch {
            self.exact_masks_epoch = epoch;
            !self.ascii_cache.entries.is_empty()
        } else {
            false
        };
        self.data_cache.take_dirty()
            | self.instance_cache.take_dirty()
            | self.plan_cache.take_dirty()
            | self.metrics_cache.take_dirty()
            | self.ascii_cache.take_dirty()
            | self.face_audit_cache.take_dirty()
            | masks_changed
    }

    /// Refreshes `LIVE_ENGINE_SHAPER_BYTES`, rescanning the `SmallLru` tables only when a table
    /// mutated (insert, in-place replace, eviction, clear) or a cached `AsciiShapeTable` lazily
    /// initialized its `exact_masks`.
    #[inline]
    pub(super) fn sync_retained_bytes(&mut self) {
        if self.take_lru_dirty() {
            #[cfg(test)]
            test_counters::note_lru_retained_walk();
            self.cached_lru_bytes = self.lru_retained_bytes();
        }
        #[cfg(debug_assertions)]
        {
            let live_lru = self.lru_retained_bytes();
            if EXACT_MASKS_EPOCH.load(Ordering::Acquire) == self.exact_masks_epoch {
                debug_assert_eq!(
                    self.cached_lru_bytes, live_lru,
                    "Shaper cached_lru_bytes drifted from SmallLru tables",
                );
            }
        }
        let now = self.cached_lru_bytes + self.scratch_retained_bytes();
        let prev = self.last_reported_bytes;
        if now != prev {
            if now > prev {
                LIVE_ENGINE_SHAPER_BYTES.fetch_add(now - prev, Ordering::Relaxed);
            } else {
                LIVE_ENGINE_SHAPER_BYTES.fetch_sub(prev - now, Ordering::Relaxed);
            }
            self.last_reported_bytes = now;
        }
    }
}

#[cfg(test)]
pub(super) mod test_counters {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(in crate::engine::shaper) struct KeyMaterializations {
        pub(in crate::engine::shaper) instance: usize,
        pub(in crate::engine::shaper) plan: usize,
        pub(in crate::engine::shaper) metrics: usize,
    }

    thread_local! {
        static INSTANCE_OWNED: Cell<usize> = const { Cell::new(0) };
        static PLAN_OWNED: Cell<usize> = const { Cell::new(0) };
        static METRICS_OWNED: Cell<usize> = const { Cell::new(0) };
        static LRU_RETAINED_WALKS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn note_lru_retained_walk() {
        LRU_RETAINED_WALKS.with(|c| c.set(c.get().saturating_add(1)));
    }

    pub(in crate::engine::shaper) fn take_lru_retained_walks() -> usize {
        LRU_RETAINED_WALKS.with(|c| c.replace(0))
    }

    pub(super) fn note_instance_owned() {
        INSTANCE_OWNED.with(|c| c.set(c.get().saturating_add(1)));
    }

    pub(super) fn note_plan_owned() {
        PLAN_OWNED.with(|c| c.set(c.get().saturating_add(1)));
    }

    pub(super) fn note_metrics_owned() {
        METRICS_OWNED.with(|c| c.set(c.get().saturating_add(1)));
    }

    pub(in crate::engine::shaper) fn snapshot() -> KeyMaterializations {
        KeyMaterializations {
            instance: INSTANCE_OWNED.with(Cell::get),
            plan: PLAN_OWNED.with(Cell::get),
            metrics: METRICS_OWNED.with(Cell::get),
        }
    }

    pub(in crate::engine::shaper) fn delta(before: KeyMaterializations) -> KeyMaterializations {
        let after = snapshot();
        KeyMaterializations {
            instance: after.instance.saturating_sub(before.instance),
            plan: after.plan.saturating_sub(before.plan),
            metrics: after.metrics.saturating_sub(before.metrics),
        }
    }
}