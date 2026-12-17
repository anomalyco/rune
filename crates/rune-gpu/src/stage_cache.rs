//! Per-device bounded LRU cache for runtime-compiled Metal shader stages.
//!
//! Avoids re-translating WGSL to MSL and recompiling `MTLFunction`s when multiple render or
//! compute pipelines share the same shader stage, entry point, override constants, runtime
//! checks, binding slots, and point-topology flag (for example, pipelines differing only in
//! blend, depth, cull, format, or multisample state).
//!
//! Bounded in both entry count ([`DEFAULT_MAX_STAGE_ENTRIES`]) and bytes
//! ([`DEFAULT_MAX_STAGE_BYTES`], using emitted MSL source length plus metadata bytes as a proxy
//! for retained `MTLLibrary`/`MTLFunction` memory). Kept platform-independent so keying,
//! entry/byte LRU eviction, generation-guarded clearing, and drop-outside-lock invariants are
//! unit-tested on every host target.

#![forbid(unsafe_code)]
#![cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]

use std::collections::HashMap;

use crate::types::ShaderRuntimeChecks;

/// Default maximum number of compiled shader stages retained per logical Metal device.
pub(crate) const DEFAULT_MAX_STAGE_ENTRIES: usize = 256;

/// Default maximum byte budget (emitted MSL source + metadata proxy) retained per logical Metal
/// device before LRU eviction kicks in.
pub(crate) const DEFAULT_MAX_STAGE_BYTES: usize = 16 * 1024 * 1024;

/// Canonical 256-bit BLAKE3 key identifying all inputs that affect a compiled Metal stage
/// (`MTLFunction` plus runtime buffer-size / workgroup metadata).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StageCacheKey([u8; 32]);

/// Zero-allocation incremental builder for [`StageCacheKey`].
pub(crate) struct StageCacheKeyBuilder {
    hasher: rune_core::blake3::Hasher,
}

#[inline]
fn pack_runtime_checks(checks: ShaderRuntimeChecks) -> u8 {
    u8::from(checks.bounds_checks)
        | (u8::from(checks.force_loop_bounding) << 1)
        | (u8::from(checks.ray_query_initialization_tracking) << 2)
        | (u8::from(checks.task_shader_dispatch_tracking) << 3)
        | (u8::from(checks.mesh_shader_primitive_indices_clamp) << 4)
        | (u8::from(checks.int_div_checks) << 5)
}

#[inline]
fn encode_opt_u8(val: Option<u8>) -> [u8; 2] {
    match val {
        Some(v) => [1, v],
        None => [0, 0],
    }
}

impl StageCacheKeyBuilder {
    pub(crate) fn new(
        source_hash: &[u8; 32],
        stage: u8,
        entry: Option<&str>,
        checks: ShaderRuntimeChecks,
        points: bool,
    ) -> Self {
        let mut hasher = rune_core::blake3::Hasher::new();
        hasher.update(source_hash);
        hasher.update(&[stage, u8::from(points), pack_runtime_checks(checks)]);
        match entry {
            Some(name) => {
                hasher.update(&[1]);
                hasher.update(&(name.len() as u64).to_le_bytes());
                hasher.update(name.as_bytes());
            }
            None => {
                hasher.update(&[0]);
            }
        }
        Self { hasher }
    }

    pub(crate) fn constants(&mut self, constants: &[(&str, f64)]) -> &mut Self {
        self.hasher.update(&(constants.len() as u64).to_le_bytes());
        for &(name, value) in constants {
            self.hasher.update(&(name.len() as u64).to_le_bytes());
            self.hasher.update(name.as_bytes());
            self.hasher.update(&value.to_bits().to_le_bytes());
        }
        self
    }

    pub(crate) fn resources_header(
        &mut self,
        immediates_buffer: Option<u8>,
        sizes_buffer: Option<u8>,
        resource_count: usize,
    ) -> &mut Self {
        self.hasher.update(&encode_opt_u8(immediates_buffer));
        self.hasher.update(&encode_opt_u8(sizes_buffer));
        self.hasher.update(&(resource_count as u64).to_le_bytes());
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resource(
        &mut self,
        group: u32,
        binding: u32,
        buffer: Option<u8>,
        texture: Option<u8>,
        sampler: Option<u8>,
        external_texture: Option<([u8; 3], u8)>,
        mutable: bool,
    ) -> &mut Self {
        self.hasher.update(&group.to_le_bytes());
        self.hasher.update(&binding.to_le_bytes());
        self.hasher.update(&encode_opt_u8(buffer));
        self.hasher.update(&encode_opt_u8(texture));
        self.hasher.update(&encode_opt_u8(sampler));
        match external_texture {
            Some((planes, params)) => {
                self.hasher.update(&[1, planes[0], planes[1], planes[2], params]);
            }
            None => {
                self.hasher.update(&[0, 0, 0, 0, 0]);
            }
        }
        self.hasher.update(&[u8::from(mutable)]);
        self
    }

    pub(crate) fn finish(self) -> StageCacheKey {
        StageCacheKey(*self.hasher.finalize().as_bytes())
    }
}

#[derive(Debug)]
struct CacheSlot<V> {
    value: V,
    bytes: usize,
    last_used: u64,
}

/// Bounded LRU cache of compiled shader stages (capped in both entries and bytes) with
/// generation-guarded rest clearing so callers always compile and drop Metal objects outside
/// the cache mutex.
#[derive(Debug)]
pub(crate) struct ShaderStageCache<V> {
    entries: HashMap<StageCacheKey, CacheSlot<V>>,
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    tick: u64,
    generation: u64,
}

impl<V> Default for ShaderStageCache<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> ShaderStageCache<V> {
    pub(crate) fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_STAGE_ENTRIES, DEFAULT_MAX_STAGE_BYTES)
    }

    pub(crate) fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries,
            max_bytes,
            total_bytes: 0,
            tick: 0,
            generation: 0,
        }
    }

    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[inline]
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    /// Looks up `key`, refreshing its LRU timestamp on hit and returning a cloned handle.
    pub(crate) fn get(&mut self, key: &StageCacheKey) -> Option<V>
    where
        V: Clone,
    {
        let tick = self.next_tick();
        let slot = self.entries.get_mut(key)?;
        slot.last_used = tick;
        Some(slot.value.clone())
    }

    /// Inserts a compiled stage of estimated `bytes` when `insert_gen` still matches the cache's
    /// current generation, `bytes` fits within `max_bytes`, and `key` was not concurrently
    /// populated by another thread.
    ///
    /// Returns any LRU-evicted entries so the caller can drop them outside the cache mutex.
    pub(crate) fn insert_if_gen(
        &mut self,
        key: StageCacheKey,
        insert_gen: u64,
        bytes: usize,
        make_value: impl FnOnce() -> V,
    ) -> Vec<V> {
        if self.max_entries == 0
            || self.max_bytes == 0
            || bytes > self.max_bytes
            || insert_gen != self.generation
        {
            return Vec::new();
        }
        let tick = self.next_tick();
        if let Some(existing) = self.entries.get_mut(&key) {
            existing.last_used = tick;
            return Vec::new();
        }
        let mut evicted = Vec::new();
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(&k, _)| k)
            else {
                break;
            };
            if let Some(slot) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(slot.bytes);
                evicted.push(slot.value);
            }
        }
        self.entries
            .insert(key, CacheSlot { value: make_value(), bytes, last_used: tick });
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        evicted
    }

    /// Clears all cached entries and bumps the generation so any off-lock compile started before
    /// this clear cannot reinstall a stale entry. Returns drained entries to drop outside locks.
    pub(crate) fn clear(&mut self) -> Vec<V> {
        self.generation = self.generation.wrapping_add(1);
        self.total_bytes = 0;
        self.entries.drain().map(|(_, slot)| slot.value).collect()
    }
}

#[cfg(test)]
#[path = "stage_cache_tests.rs"]
mod tests;
