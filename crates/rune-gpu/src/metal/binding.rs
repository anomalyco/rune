//! Shared pass binding helpers (`SmallU32`, `BoundGroup`, bind-group activation, immediates, and
//! keep-list recycling) used by render passes, compute passes, and render bundle replay.

#![forbid(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use rune_core::sync::Mutex;
use wgpu::custom::DispatchBindGroup;

use crate::lazy_init::Subresource;
use super::encode::Rec;
use super::layout::GroupRaw;
use super::resource::BufferRaw;
use super::store::Store;
use super::submit::Keep;

#[cfg(all(test, wgpu_backend))]
#[path = "binding_tests.rs"]
mod binding_tests;

pub(super) const GROUPS: usize = 8;

/// Inline capacity for dynamic bind-group offsets and runtime-sized storage buffer lengths
/// (WebGPU defaults cap dynamic buffers at 12 per pipeline layout).
pub(super) const INLINE_U32: usize = 16;

/// Small-buffer-optimized `u32` list shared by render and compute passes so `set_bind_group`
/// and `flush` perform zero heap allocations on steady-state passes.
#[derive(Debug)]
pub(super) enum SmallU32 {
    Inline { buf: [u32; INLINE_U32], len: u8 },
    Heap(Vec<u32>),
}

impl Default for SmallU32 {
    fn default() -> Self {
        Self::Inline { buf: [0; INLINE_U32], len: 0 }
    }
}

impl SmallU32 {
    #[inline]
    pub(super) fn as_slice(&self) -> &[u32] {
        match self {
            Self::Inline { buf, len } => &buf[..*len as usize],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        match self {
            Self::Inline { len, .. } => *len = 0,
            Self::Heap(v) => v.clear(),
        }
    }

    #[inline]
    pub(super) fn set_slice(&mut self, src: &[u32]) {
        match self {
            Self::Inline { buf, len } if src.len() <= INLINE_U32 => {
                buf[..src.len()].copy_from_slice(src);
                *len = src.len() as u8;
            }
            Self::Inline { .. } => *self = Self::Heap(src.to_vec()),
            Self::Heap(v) => {
                v.clear();
                v.extend_from_slice(src);
            }
        }
    }

    #[inline]
    pub(super) fn push(&mut self, val: u32) {
        match self {
            Self::Inline { buf, len } => {
                let n = *len as usize;
                if n < INLINE_U32 {
                    buf[n] = val;
                    *len = (n + 1) as u8;
                } else {
                    let mut v = Vec::with_capacity(INLINE_U32 * 2);
                    v.extend_from_slice(buf);
                    v.push(val);
                    *self = Self::Heap(v);
                }
            }
            Self::Heap(v) => v.push(val),
        }
    }
}

/// Inline hardware slot cache capacities per shader stage (`0` marks an unbound/unknown slot).
pub(super) const CACHED_BUFFERS: usize = 16;
pub(super) const CACHED_TEXTURES: usize = 8;
pub(super) const CACHED_SAMPLERS: usize = 4;

/// Per-stage inline hardware binding cache for a render or compute command encoder.
///
/// Entries store the raw Objective-C object address (and byte offset for buffers), with `0`
/// marking an unbound or invalidated slot. Because every bound `MTLBuffer`, `MTLTexture`, and
/// `MTLSamplerState` stays retained in the pass's [`Keep`] list until GPU completion, no cached
/// address can be freed and reused by a different object during the pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StageSlots {
    buffers: [(usize, usize); CACHED_BUFFERS],
    textures: [usize; CACHED_TEXTURES],
    samplers: [usize; CACHED_SAMPLERS],
}

impl Default for StageSlots {
    fn default() -> Self {
        Self {
            buffers: [(0, 0); CACHED_BUFFERS],
            textures: [0; CACHED_TEXTURES],
            samplers: [0; CACHED_SAMPLERS],
        }
    }
}

impl StageSlots {
    #[inline]
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns `true` when `slot` does not already hold `(addr, offset)`, updating the cache
    /// when `slot < CACHED_BUFFERS`.
    #[inline]
    pub(super) fn bind_buffer(&mut self, slot: usize, addr: usize, offset: usize) -> bool {
        if let Some(entry) = self.buffers.get_mut(slot) {
            if *entry == (addr, offset) {
                return false;
            }
            *entry = (addr, offset);
        }
        true
    }

    /// Marks `slot` unknown after an uncached buffer write (`set*Bytes`, argument buffers,
    /// acceleration structures, or direct vertex buffer binds).
    #[inline]
    pub(super) fn invalidate_buffer(&mut self, slot: usize) {
        if let Some(entry) = self.buffers.get_mut(slot) {
            *entry = (0, 0);
        }
    }

    /// Returns `true` when `slot` does not already hold `addr`, updating the cache when
    /// `slot < CACHED_TEXTURES`.
    #[inline]
    pub(super) fn bind_texture(&mut self, slot: usize, addr: usize) -> bool {
        if let Some(entry) = self.textures.get_mut(slot) {
            if *entry == addr {
                return false;
            }
            *entry = addr;
        }
        true
    }

    /// Returns `true` when `slot` does not already hold `addr`, updating the cache when
    /// `slot < CACHED_SAMPLERS`.
    #[inline]
    pub(super) fn bind_sampler(&mut self, slot: usize, addr: usize) -> bool {
        if let Some(entry) = self.samplers.get_mut(slot) {
            if *entry == addr {
                return false;
            }
            *entry = addr;
        }
        true
    }
}

/// Width of the per-pass `Store -> Arc<BufferRaw>` resolution ring (must be a power of two).
const STORE_CACHE_SLOTS: usize = 8;

/// Per-pass `Store -> Arc<BufferRaw>` lookup cache invalidated whenever `SWAPS` advances or the
/// pass resets. Avoids re-locking `Store::slots` when alternating between bind groups that share
/// common buffers (such as globals or outlines) within a single pass.
///
/// Pointer-keyed entries (`Arc::as_ptr(store).addr()`) are ABA-safe for the pass's lifetime
/// because every bound group is retained in the pass's [`Keep`] list (`Keep` -> `Arc<GroupRaw>`
/// -> `Arc<Store>`), preventing any cached `Store` allocation from being freed and reused at the
/// same address before the pass ends.
#[derive(Debug, Default)]
pub(super) struct StoreCache {
    entries: [(usize, Option<Arc<BufferRaw>>); STORE_CACHE_SLOTS],
    next: u8,
}

impl StoreCache {
    #[inline]
    pub(super) fn clear(&mut self) {
        for entry in &mut self.entries {
            *entry = (0, None);
        }
        self.next = 0;
    }

    /// Resolves `store`'s current storage, returning a cached `Arc<BufferRaw>` when present and
    /// otherwise locking `store` once and recording the result in the ring.
    #[inline]
    pub(super) fn resolve(&mut self, store: &Arc<Store>) -> Option<Arc<BufferRaw>> {
        const { assert!(STORE_CACHE_SLOTS.is_power_of_two()) };
        let addr = Arc::as_ptr(store).addr();
        for (cached_addr, cached_buf) in &self.entries {
            if *cached_addr == addr {
                return cached_buf.as_ref().map(Arc::clone);
            }
        }
        let raw = store.current()?;
        let idx = usize::from(self.next);
        self.entries[idx] = (addr, Some(Arc::clone(&raw)));
        self.next = ((idx + 1) & (STORE_CACHE_SLOTS - 1)) as u8;
        Some(raw)
    }
}

/// Bind group slot retaining its dynamic offsets and resolved buffer storage across rebinds
/// until the bound group changes or `SWAPS` advances.
#[derive(Debug, Default)]
pub(super) struct BoundGroup {
    pub(super) group: Option<Arc<GroupRaw>>,
    pub(super) offsets: SmallU32,
    /// Resolved `Arc<BufferRaw>` entries for `group`'s buffers in stage order, valid while
    /// `buffers_cached` is `true` and `SWAPS` has not advanced.
    buffers: Vec<Arc<BufferRaw>>,
    buffers_cached: bool,
}

impl BoundGroup {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.group = None;
        self.offsets.clear();
        self.invalidate_buffers();
    }

    #[inline]
    pub(super) fn invalidate_buffers(&mut self) {
        self.buffers.clear();
        self.buffers_cached = false;
    }

    /// Populates `self.buffers` for `stages` (e.g. `0..2` for render passes, `2..3` for compute
    /// passes) if not already cached. Returns `false` if no group is bound or any buffer
    /// allocation failed.
    pub(super) fn ensure_buffers(
        &mut self,
        stages: Range<usize>,
        store_cache: &mut StoreCache,
    ) -> bool {
        if self.buffers_cached {
            return true;
        }
        let Some(group) = self.group.as_ref() else {
            return false;
        };
        self.buffers.clear();
        for binds in &group.stages[stages] {
            for b in &binds.buffers {
                let Some(raw) = store_cache.resolve(&b.store) else {
                    self.buffers.clear();
                    return false;
                };
                self.buffers.push(raw);
            }
        }
        self.buffers_cached = true;
        true
    }

    #[inline]
    pub(super) fn resolved_buffers(&self) -> &[Arc<BufferRaw>] {
        &self.buffers
    }
}

pub(super) fn recycle_pass_keep(rec: &Mutex<Rec>, keep: &mut Keep) {
    let mut rec = rec.lock();
    if !rec.is_poisoned() {
        rec.keep.append(keep);
    }
    rec.shared().recycle(std::mem::take(keep));
}

pub(super) fn bind_group(
    rec: &Mutex<Rec>,
    groups: &mut [BoundGroup; GROUPS],
    keep: &mut Keep,
    dirty: &mut u32,
    index: u32,
    group: Option<&DispatchBindGroup>,
    offsets: &[wgpu::DynamicOffset],
) {
    let raw = group
        .and_then(|g| g.as_custom::<super::layout::BindGroup>())
        .map(|g| &g.raw);
    if group.is_some() && raw.is_none() {
        rec.lock().shared_arc().report(
            wgpu::ErrorFilter::Validation,
            "set_bind_group: bind group does not belong to Rune's Metal backend".into(),
        );
        return;
    }
    bind_group_raw(rec, groups, keep, dirty, index, raw, offsets);
}

pub(super) fn bind_group_raw(
    rec: &Mutex<Rec>,
    groups: &mut [BoundGroup; GROUPS],
    keep: &mut Keep,
    dirty: &mut u32,
    index: u32,
    group: Option<&Arc<GroupRaw>>,
    offsets: &[wgpu::DynamicOffset],
) {
    let index = index as usize;
    if index >= GROUPS {
        super::unsupported_call!(rec.lock().shared_arc(), "bind group {index}");
        return;
    }
    let Some(group) = group else {
        groups[index].clear();
        return;
    };
    let same_group = groups[index]
        .group
        .as_ref()
        .is_some_and(|bound| Arc::ptr_eq(bound, group));
    if same_group && groups[index].offsets.as_slice() == offsets {
        return;
    }
    for (tex, range) in &group.lazy_views {
        let Some(lazy) = &tex.lazy_init else { continue };
        if tex.is_shared() {
            if tex.needs_lazy_view() {
                // Any subresource discarded by an earlier pass in this encoder was cleared
                // in-stream before this pass opened (and moved into `pending_inits`), so
                // `record_pending_cpu_zero` only defers untouched subresources to `Queue::submit`.
                rec.lock().record_pending_cpu_zero(tex, *range);
            }
            continue;
        }
        if lazy.has_uninit() {
            let (shared, needed) = {
                let rec_guard = rec.lock();
                let needed: Vec<Subresource> = lazy
                    .uninit_in(*range)
                    .into_iter()
                    .filter(|&sub| !rec_guard.has_pending_init(tex, sub))
                    .collect();
                if needed.is_empty() {
                    continue;
                }
                (rec_guard.shared_arc(), needed)
            };
            shared.lazy_clear_subresources(tex, &needed);
        }
    }
    if same_group {
        groups[index].offsets.set_slice(offsets);
        *dirty |= 1 << index;
        return;
    }
    keep.retain(group);
    for uses in &group.texture_uses {
        keep.use_texture(uses);
    }
    groups[index].group = Some(Arc::clone(group));
    groups[index].invalidate_buffers();
    groups[index].offsets.set_slice(offsets);
    *dirty |= 1 << index;
}

pub(super) fn set_immediates(immediates: &mut Vec<u8>, dirty: &mut bool, offset: u32, data: &[u8]) {
    let at = offset as usize;
    let Some(end) = at
        .checked_add(data.len())
        .filter(|&end| end <= super::MAX_IMMEDIATE_SIZE as usize)
    else {
        return;
    };
    if immediates.len() < end {
        immediates.resize(end, 0);
    }
    immediates[at..end].copy_from_slice(data);
    *dirty = true;
}
