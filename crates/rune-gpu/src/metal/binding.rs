//! Shared pass binding helpers (`SmallU32`, `BoundGroup`, bind-group activation, immediates, and
//! keep-list recycling) used by render passes, compute passes, and render bundle replay.

#![forbid(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use rune_alloc::SmallBuf;
use rune_core::sync::Mutex;

use crate::lazy_init::Subresource;
use super::encode::Rec;
use super::layout::GroupRaw;
use super::resource::BufferRaw;
use super::store::Store;
use super::submit::Keep;


pub(super) const GROUPS: usize = crate::bind_check::MAX_BIND_GROUPS;

/// Cached per-pass device identity and buffer offset alignment limits so `set_bind_group` and
/// pass `flush` validate without locking `Rec` on the hot path.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PassDeviceInfo {
    pub(super) device_id: usize,
    pub(super) min_uniform_align: u32,
    pub(super) min_storage_align: u32,
}

impl PassDeviceInfo {
    #[inline]
    pub(super) fn from_shared(shared: &super::Shared) -> Self {
        Self {
            device_id: shared.device_id(),
            min_uniform_align: shared.min_uniform_buffer_offset_alignment,
            min_storage_align: shared.min_storage_buffer_offset_alignment,
        }
    }
}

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
    buffers: SmallBuf<Arc<BufferRaw>, 8>,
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
    pub(super) fn resolved_buffers(&self) -> &SmallBuf<Arc<BufferRaw>, 8> {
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


/// Returns a bitmask covering bind-group slots `0..group_count.min(GROUPS)`.
#[inline]
pub(super) fn active_group_mask(group_count: usize) -> u8 {
    const { assert!(GROUPS <= u8::BITS as usize) };
    ((1u16 << group_count.min(GROUPS)) - 1) as u8
}

/// Evaluates the pass clean-state gate (`graphics_clean` / `compute_clean`).
///
/// Returns `true` immediately when `*clean && swaps_unchanged`. Otherwise clears `*clean` before
/// invoking `validate` and sets `*clean = true` only when validation succeeds so a subsequent draw
/// or dispatch retries after a failure.
#[inline]
pub(super) fn run_clean_check(
    clean: &mut bool,
    swaps_unchanged: bool,
    validate: impl FnOnce() -> bool,
) -> bool {
    if *clean && swaps_unchanged {
        return true;
    }
    *clean = false;
    let ok = validate();
    *clean = ok;
    ok
}

/// Clears bind-group slot `index`, returning `true` if a bound group, dirty bit, or invalid bit
/// changed.
#[inline]
pub(super) fn clear_bind_group_slot(
    groups: &mut [BoundGroup; GROUPS],
    dirty: &mut u32,
    invalid_mask: &mut u8,
    index: usize,
) -> bool {
    let bit = 1u8 << index;
    let dirty_bit = 1u32 << index;
    let changed = groups[index].group.is_some()
        || (*dirty & dirty_bit) != 0
        || (*invalid_mask & bit) != 0;
    groups[index].clear();
    *dirty &= !dirty_bit;
    *invalid_mask &= !bit;
    changed
}

/// Commits `group` and `offsets` into slot `index` after equality and lazy-init checks complete.
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_bind_group_slot(
    groups: &mut [BoundGroup; GROUPS],
    keep: &mut Keep,
    dirty: &mut u32,
    invalid_mask: &mut u8,
    index: usize,
    same_group: bool,
    group: &Arc<GroupRaw>,
    offsets: &[crate::types::DynamicOffset],
) {
    if same_group {
        groups[index].offsets.set_slice(offsets);
        *dirty |= 1u32 << index;
        return;
    }
    keep.retain(group);
    for uses in &group.texture_uses {
        keep.use_texture(uses);
    }
    groups[index].group = Some(Arc::clone(group));
    groups[index].invalidate_buffers();
    groups[index].offsets.set_slice(offsets);
    let bit = 1u8 << index;
    if group.invalid {
        *invalid_mask |= bit;
    } else {
        *invalid_mask &= !bit;
    }
    *dirty |= 1u32 << index;
}

/// Clears bind-group slot `index` and marks it invalid so subsequent draws/dispatches fail
/// validation instead of reusing a stale group.
#[inline]
fn poison_bind_group_slot(
    groups: &mut [BoundGroup; GROUPS],
    dirty: &mut u32,
    invalid_mask: &mut u8,
    index: usize,
) {
    groups[index].clear();
    *dirty &= !(1u32 << index);
    *invalid_mask |= 1u8 << index;
}

/// Stages a bind group and dynamic offsets in slot `index`, returning `true` when the slot's
/// binding, dynamic offsets, or dirty/invalid state changed.
#[allow(clippy::too_many_arguments)]
pub(super) fn bind_group_raw(
    rec: &Mutex<Rec>,
    device: PassDeviceInfo,
    groups: &mut [BoundGroup; GROUPS],
    keep: &mut Keep,
    dirty: &mut u32,
    invalid_mask: &mut u8,
    index: u32,
    group: Option<&Arc<GroupRaw>>,
    offsets: &[crate::types::DynamicOffset],
) -> bool {
    let index = index as usize;
    if index >= GROUPS {
        super::unsupported_call!(rec.lock().shared_arc(), "bind group {index}");
        return false;
    }
    let Some(group) = group else {
        if !offsets.is_empty() {
            rec.lock().shared_arc().report(
                crate::types::ErrorFilter::Validation,
                format!(
                    "set_bind_group: dynamic offsets must be empty when unbinding bind group {index} (got {})",
                    offsets.len(),
                ),
            );
            poison_bind_group_slot(groups, dirty, invalid_mask, index);
            return true;
        }
        return clear_bind_group_slot(groups, dirty, invalid_mask, index);
    };
    let bit = 1u8 << index;
    let same_group = groups[index]
        .group
        .as_ref()
        .is_some_and(|bound| Arc::ptr_eq(bound, group));
    if same_group
        && groups[index].offsets.as_slice() == offsets
        && ((*invalid_mask & bit) != 0) == group.invalid
    {
        return false;
    }
    // Check cross-device ownership even for already-invalid groups so foreign handles still
    // report a validation error on this pass's device; skip redundant offset checks on
    // same-device invalid groups.
    if group.device_id != device.device_id {
        rec.lock().shared_arc().report(
            crate::types::ErrorFilter::Validation,
            format!("set_bind_group: bind group at index {index} belongs to a different device"),
        );
        poison_bind_group_slot(groups, dirty, invalid_mask, index);
        return true;
    }
    if !group.invalid
        && (offsets.len() != group.dynamic_count || !group.dynamic_bindings.is_empty())
        && let Err(msg) = crate::bind_check::validate_dynamic_offsets(
            "set_bind_group",
            group.dynamic_count,
            group.dynamic_bindings.as_slice(),
            offsets,
            device.min_uniform_align,
            device.min_storage_align,
        )
    {
        rec.lock().shared_arc().report(crate::types::ErrorFilter::Validation, msg);
        poison_bind_group_slot(groups, dirty, invalid_mask, index);
        return true;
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
    commit_bind_group_slot(groups, keep, dirty, invalid_mask, index, same_group, group, offsets);
    true
}

/// Writes `data` into `immediates[offset..]`, returning `true` only when the buffer grew or at
/// least one byte changed.
pub(super) fn set_immediates(
    immediates: &mut Vec<u8>,
    dirty: &mut bool,
    offset: u32,
    data: &[u8],
) -> bool {
    let at = offset as usize;
    let Some(end) = at
        .checked_add(data.len())
        .filter(|&end| end <= super::MAX_IMMEDIATE_SIZE as usize)
    else {
        return false;
    };
    if immediates.len() < end {
        immediates.resize(end, 0);
    } else if immediates[at..end] == *data {
        return false;
    }
    immediates[at..end].copy_from_slice(data);
    *dirty = true;
    true
}
