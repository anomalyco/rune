//! Keyed lookup, insertion, and eviction for compiled, resident, and rejected paths.

use std::mem::size_of;

use super::{
    CachedEntry, CompiledDiagramPath, DiagramBuildStats, DiagramPathCache, DiagramPathSpec,
    MAX_REJECTED_ENTRIES, PathBudget, PathCommand, PathFallbackReason, RejectKey, RejectedEntry,
    ResidentRecord,
};

#[inline]
fn canonical_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else if v.is_nan() { f32::NAN.to_bits() } else { v.to_bits() }
}

/// Independent 64-bit FNV-1a digest over `spec.commands()` so the negative cache identifies
/// rejected paths by 128-bit fingerprint without retaining large caller command buffers.
fn reject_key(spec: &DiagramPathSpec) -> RejectKey {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(PRIME);
        }
    };
    let mix_pt = |h: &mut u64, p: [f32; 2]| {
        mix(h, &canonical_bits(p[0]).to_le_bytes());
        mix(h, &canonical_bits(p[1]).to_le_bytes());
    };
    let cmds = spec.commands();
    mix(&mut h, &(cmds.len() as u64).to_le_bytes());
    for &cmd in cmds {
        match cmd {
            PathCommand::MoveTo(p) => { mix(&mut h, &[1]); mix_pt(&mut h, p); }
            PathCommand::LineTo(p) => { mix(&mut h, &[2]); mix_pt(&mut h, p); }
            PathCommand::QuadTo(c, p) => { mix(&mut h, &[3]); mix_pt(&mut h, c); mix_pt(&mut h, p); }
            PathCommand::CubicTo(c1, c2, p) => {
                mix(&mut h, &[4]);
                mix_pt(&mut h, c1);
                mix_pt(&mut h, c2);
                mix_pt(&mut h, p);
            }
            PathCommand::Close => mix(&mut h, &[5]),
        }
    }
    RejectKey { path: spec.key(), secondary_hash: h, command_len: cmds.len() }
}

fn cacheable_reject_sig(reason: PathFallbackReason, budget: &PathBudget) -> Option<Option<(usize, usize, usize)>> {
    match reason {
        PathFallbackReason::EmptyPath
        | PathFallbackReason::NonFiniteGeometry
        | PathFallbackReason::OpenContour
        | PathFallbackReason::SelfIntersecting => Some(None),
        PathFallbackReason::TotalCurveBudgetExceeded
        | PathFallbackReason::BandCurveBudgetExceeded
        | PathFallbackReason::RecordOffsetOverflow => Some(Some((
            budget.max_total_curves,
            budget.max_curves_per_band,
            budget.effective_max_record_texels(),
        ))),
        _ => None,
    }
}

impl DiagramPathCache {
    /// Returns whether `spec` is cached with a matching command slice (without updating LRU).
    pub fn contains(&self, spec: &DiagramPathSpec) -> bool {
        self.index
            .get(&spec.key())
            .and_then(|&idx| self.entries.get(idx))
            .is_some_and(|e| e.spec.commands() == spec.commands())
    }

    #[inline]
    fn entry_byte_sizes(spec: &DiagramPathSpec, compiled: &CompiledDiagramPath) -> (usize, usize) {
        let payload_bytes = compiled.heap_bytes().saturating_add(spec.heap_bytes());
        let entry_bytes = size_of::<CachedEntry>().saturating_add(payload_bytes);
        (entry_bytes, payload_bytes)
    }

    /// Whether `compiled` can fit inside the cache's entry and byte caps (checked **before**
    /// uploading texels into [`super::OutlineStore`] so uncacheable paths never leave orphaned texels).
    #[inline]
    pub(in crate::outline) fn can_cache(&self, spec: &DiagramPathSpec, compiled: &CompiledDiagramPath) -> bool {
        if self.max_entries == 0 {
            return false;
        }
        let (entry_bytes, _) = Self::entry_byte_sizes(spec, compiled);
        entry_bytes <= self.max_bytes
    }

    /// Whether a new current-generation resident handle for `spec` fits under `max_residents`.
    #[inline]
    pub(in crate::outline) fn can_track_resident(&self, spec: &DiagramPathSpec) -> bool {
        self.max_residents > 0
            && (self.residents.len() < self.max_residents || self.residents.contains_key(&spec.key()))
    }

    /// Returns the resident `OutlineStore` record for `spec` at `generation`, if tracked.
    pub(in crate::outline) fn resident_record(&self, spec: &DiagramPathSpec, generation: u64) -> Option<u32> {
        let res = self.residents.get(&spec.key())?;
        (res.generation == generation && res.spec.commands() == spec.commands()).then_some(res.record)
    }

    /// Looks up a live current-generation resident handle (survives CPU LRU eviction) and touches
    /// the compiled LRU entry if it is still cached.
    pub(in crate::outline) fn lookup_resident(
        &mut self,
        spec: &DiagramPathSpec,
        generation: u64,
    ) -> Option<(u32, [f32; 4], DiagramBuildStats)> {
        let key = spec.key();
        let res = self.residents.get(&key)?;
        if res.generation != generation || res.spec.commands() != spec.commands() {
            return None;
        }
        let out = (res.record, res.bbox, res.stats);
        self.clock = self.clock.wrapping_add(1);
        self.hits = self.hits.saturating_add(1);
        if let Some(&idx) = self.index.get(&key)
            && let Some(entry) = self.entries.get_mut(idx)
            && entry.spec.commands() == spec.commands()
        {
            entry.last_used = self.clock;
        }
        Some(out)
    }

    /// Records a newly uploaded current-generation handle inside `residents`.
    pub(in crate::outline) fn record_resident(
        &mut self,
        spec: DiagramPathSpec,
        generation: u64,
        record: u32,
        bbox: [f32; 4],
        stats: DiagramBuildStats,
    ) {
        if self.can_track_resident(&spec) {
            let key = spec.key();
            self.residents.insert(key, ResidentRecord { generation, record, bbox, stats, spec });
            self.sync_gauge();
        }
    }

    /// Clears current-generation residency handles when [`super::OutlineStore`] resets its texels.
    pub(in crate::outline) fn clear_residents(&mut self) {
        if !self.residents.is_empty() {
            self.residents.clear();
            self.sync_gauge();
        }
    }

    /// Looks up a previously cached rejection matching `spec` and `budget`.
    pub(in crate::outline) fn lookup_rejected(
        &mut self,
        spec: &DiagramPathSpec,
        budget: &PathBudget,
    ) -> Option<PathFallbackReason> {
        if self.rejected.is_empty() {
            return None;
        }
        let key = reject_key(spec);
        let &idx = self.rejected_index.get(&key)?;
        let sig = (
            budget.max_total_curves,
            budget.max_curves_per_band,
            budget.effective_max_record_texels(),
        );
        let entry = self.rejected.get_mut(idx)?;
        if entry.budget_sig.is_none() || entry.budget_sig == Some(sig) {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            self.negative_hits = self.negative_hits.saturating_add(1);
            return Some(entry.reason);
        }
        None
    }

    /// Records a compile-time rejection by 128-bit fingerprint (capped at [`MAX_REJECTED_ENTRIES`]).
    pub(in crate::outline) fn insert_rejected(
        &mut self,
        spec: &DiagramPathSpec,
        reason: PathFallbackReason,
        budget: &PathBudget,
    ) {
        let Some(budget_sig) = cacheable_reject_sig(reason, budget) else {
            return;
        };
        let key = reject_key(spec);
        self.clock = self.clock.wrapping_add(1);
        if let Some(&idx) = self.rejected_index.get(&key) {
            self.rejected[idx] = RejectedEntry { key, reason, budget_sig, last_used: self.clock };
            return;
        }
        if self.rejected.len() >= MAX_REJECTED_ENTRIES
            && let Some(oldest) = self
                .rejected
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
        {
            let removed = self.rejected.swap_remove(oldest);
            self.rejected_index.remove(&removed.key);
            if let Some(moved) = self.rejected.get(oldest) {
                self.rejected_index.insert(moved.key, oldest);
            }
        }
        let idx = self.rejected.len();
        self.rejected.push(RejectedEntry { key, reason, budget_sig, last_used: self.clock });
        self.rejected_index.insert(key, idx);
        self.sync_gauge();
    }

    fn clear_rejected_for(&mut self, spec: &DiagramPathSpec) {
        if self.rejected.is_empty() {
            return;
        }
        let key = reject_key(spec);
        if let Some(idx) = self.rejected_index.remove(&key) {
            self.rejected.swap_remove(idx);
            if let Some(moved) = self.rejected.get(idx) {
                self.rejected_index.insert(moved.key, idx);
            }
        }
    }

    /// Touches and returns the compiled CPU texels for `spec` (used to re-upload after a store reset).
    pub(in crate::outline) fn lookup_compiled(
        &mut self,
        spec: &DiagramPathSpec,
    ) -> Option<(&[[u32; 4]], [f32; 4], DiagramBuildStats)> {
        let key = spec.key();
        let &idx = self.index.get(&key)?;
        if self.entries.get(idx).is_none_or(|e| e.spec.commands() != spec.commands()) {
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        self.hits = self.hits.saturating_add(1);
        let entry = &mut self.entries[idx];
        entry.last_used = self.clock;
        Some((entry.texels.as_ref(), entry.bbox, entry.stats))
    }

    #[inline]
    pub(in crate::outline) fn note_miss(&mut self) {
        self.misses = self.misses.saturating_add(1);
    }

    fn remove_index(&mut self, idx: usize, count_eviction: bool) {
        let removed = self.entries.swap_remove(idx);
        self.index.remove(&removed.key);
        self.bytes = self.bytes.saturating_sub(removed.bytes);
        self.payload_bytes = self.payload_bytes.saturating_sub(removed.payload_bytes);
        if let Some(moved) = self.entries.get(idx) {
            self.index.insert(moved.key, idx);
        }
        if count_eviction {
            self.evictions = self.evictions.saturating_add(1);
        }
    }

    pub(super) fn evict_lru(&mut self) -> bool {
        let oldest = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.last_used)
            .map(|(i, _)| i);
        let Some(idx) = oldest else { return false };
        self.remove_index(idx, true);
        true
    }

    /// Inserts a compiled diagram path under `spec.key()`, evicting LRU entries as required.
    /// Returns `false` (leaving caps intact) if this single entry exceeds `max_bytes` or
    /// `max_entries == 0`.
    pub fn insert_compiled(&mut self, spec: DiagramPathSpec, mut compiled: CompiledDiagramPath) -> bool {
        compiled.texels.shrink_to_fit();
        let (entry_bytes, payload_bytes) = Self::entry_byte_sizes(&spec, &compiled);
        if self.max_entries == 0 || entry_bytes > self.max_bytes {
            return false;
        }
        self.clear_rejected_for(&spec);
        let key = spec.key();
        if let Some(&existing) = self.index.get(&key) {
            self.remove_index(existing, false);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.bytes.saturating_add(entry_bytes) > self.max_bytes)
        {
            if !self.evict_lru() {
                break;
            }
        }
        self.clock = self.clock.wrapping_add(1);
        let idx = self.entries.len();
        self.entries.push(CachedEntry {
            key,
            spec,
            texels: compiled.texels.into_boxed_slice(),
            bbox: compiled.bbox,
            stats: compiled.stats,
            last_used: self.clock,
            bytes: entry_bytes,
            payload_bytes,
        });
        self.index.insert(key, idx);
        self.bytes = self.bytes.saturating_add(entry_bytes);
        self.payload_bytes = self.payload_bytes.saturating_add(payload_bytes);
        self.sync_gauge();
        true
    }

    /// Inserts a compiled record into both the CPU LRU and the current-generation residency table.
    pub(in crate::outline) fn insert_compiled_and_resident(
        &mut self,
        spec: DiagramPathSpec,
        compiled: CompiledDiagramPath,
        generation: u64,
        record: u32,
    ) {
        let (bbox, stats) = (compiled.bbox, compiled.stats);
        let inserted = self.insert_compiled(spec.clone(), compiled);
        debug_assert!(inserted, "caller verified can_cache before uploading");
        self.record_resident(spec, generation, record, bbox, stats);
    }
}
