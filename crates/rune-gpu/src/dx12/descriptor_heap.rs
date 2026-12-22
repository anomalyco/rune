//! D3D12 descriptor heap management:
//! - Shader-visible `GeneralHeap` (up to `65,536` CBV/SRV/UAV descriptors) with coalescing range free-list
//! - Clamped shader-visible `SamplerHeap` (`2,048` deduplicated, refcounted descriptors)
//! - `Weak` cache of shared immutable `SamplerIndexBuffer`s for per-bind-group sampler indirection
//! - Chunked CPU-only `CpuPool`s (RTV, DSV, CBV/SRV/UAV staging) with trailing empty-heap pop
//!   whose COM `ID3D12DescriptorHeap` handles drop strictly outside the pool mutex (`RetiredHeaps`)
//! - `StageVec` with `4x/2x` hysteresis on `clear()` (`retain_floor = 64`)

#![allow(unsafe_code)]

use std::collections::hash_map::Entry;
use std::ops::Range;
use std::sync::{Arc, Mutex, Weak};

use rune_alloc::SmallBuf;
use rune_core::FxHashMap;

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use super::Dx12Error;
use super::pipeline::RootSignatureCache;
use crate::types;

/// D3D12 Tier 1-3 baseline ceiling for shader-visible sampler heaps (`2048` unique samplers).
pub const SAMPLER_HEAP_CAPACITY: u32 = D3D12_MAX_SHADER_VISIBLE_SAMPLER_HEAP_SIZE;
/// Maximum shader-visible CBV/SRV/UAV heap capacity (`65_536` descriptors, 2 MiB at 32 B/slot).
/// `Dx12Adapter::request_device` sizes each heap from `required_limits.max_non_sampler_bindings`
/// clamped to `1..=GENERAL_HEAP_CAPACITY` (so callers requesting `32_768` allocate a 1 MiB heap).
/// Note: each bind group with one or more samplers also consumes `+1` hidden SRV slot for its
/// `SamplerIndexBuffer` indirection table.
pub const GENERAL_HEAP_CAPACITY: u32 = 65_536;

/// Returns DX12 limits with `max_non_sampler_bindings` clamped to `1..=GENERAL_HEAP_CAPACITY`
/// (each bind group containing samplers also consumes `+1` hidden `SamplerIndexBuffer` SRV slot).
pub(crate) fn device_limits(requested_non_sampler_bindings: u32) -> types::Limits {
    types::Limits {
        max_non_sampler_bindings: requested_non_sampler_bindings.clamp(1, GENERAL_HEAP_CAPACITY),
        ..types::Limits::default()
    }
}
const CPU_HEAP_STAGE_RETAIN_CAPACITY: usize = 64;

/// A single CPU descriptor handle allocated from a [`CpuPool`], carrying its owning chunk index.
#[derive(Clone, Copy, Debug)]
pub struct CpuHandle {
    pub raw: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub(crate) heap_index: usize,
    pub(crate) slot_index: u32,
}

/// Contiguous slice inside a shader-visible descriptor heap.
#[derive(Clone, Copy, Debug)]
pub struct DualHandle {
    pub cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub gpu: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub offset: u32,
    pub count: u32,
}

/// Trailing empty descriptor heaps popped under `CpuPool`'s mutex so callers drop the underlying
/// COM `ID3D12DescriptorHeap` handles strictly outside the lock (zero heap allocation for 0 or 1).
#[derive(Default)]
pub struct RetiredHeaps {
    first: Option<FixedSizeHeap>,
    rest: Vec<FixedSizeHeap>,
}

impl RetiredHeaps {
    pub(crate) fn push(&mut self, heap: FixedSizeHeap) {
        if self.first.is_none() {
            self.first = Some(heap);
        } else {
            self.rest.push(heap);
        }
    }

    pub fn count(&self) -> usize {
        usize::from(self.first.is_some()) + self.rest.len()
    }
}

/// Thin `Vec` wrapper for staging CPU descriptor handles applying `4x/2x` hysteresis on `clear()`.
pub struct StageVec(Vec<D3D12_CPU_DESCRIPTOR_HANDLE>);

impl StageVec {
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn clear(&mut self) {
        let used = self.0.len();
        self.0.clear();
        let cap = self.0.capacity();
        let high = used.saturating_mul(4).max(CPU_HEAP_STAGE_RETAIN_CAPACITY);
        if cap > high {
            self.0
                .shrink_to(used.saturating_mul(2).max(CPU_HEAP_STAGE_RETAIN_CAPACITY));
        }
    }

    #[inline]
    pub fn push(&mut self, handle: D3D12_CPU_DESCRIPTOR_HANDLE) {
        self.0.push(handle);
    }

    #[inline]
    pub fn as_slice(&self) -> &[D3D12_CPU_DESCRIPTOR_HANDLE] {
        &self.0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl Default for StageVec {
    fn default() -> Self {
        Self::new()
    }
}

struct RangeFreeList {
    free: Vec<Range<u32>>,
    allocated: u32,
}

impl RangeFreeList {
    fn new(capacity: u32) -> Self {
        Self {
            free: if capacity > 0 { vec![0..capacity] } else { Vec::new() },
            allocated: 0,
        }
    }

    fn allocate(&mut self, count: u32) -> Option<Range<u32>> {
        if count == 0 {
            return Some(0..0);
        }
        for i in 0..self.free.len() {
            let r = self.free[i].clone();
            if r.end - r.start >= count {
                let out = r.start..(r.start + count);
                if r.end - r.start == count {
                    self.free.remove(i);
                } else {
                    self.free[i].start += count;
                }
                self.allocated += count;
                return Some(out);
            }
        }
        None
    }

    fn free(&mut self, range: Range<u32>) {
        let len = range.end.saturating_sub(range.start);
        if len == 0 {
            return;
        }
        self.allocated = self.allocated.saturating_sub(len);
        let pos = self.free.partition_point(|r| r.start < range.start);
        self.free.insert(pos, range);
        if pos + 1 < self.free.len() && self.free[pos].end == self.free[pos + 1].start {
            self.free[pos].end = self.free[pos + 1].end;
            self.free.remove(pos + 1);
        }
        if pos > 0 && self.free[pos - 1].end == self.free[pos].start {
            self.free[pos - 1].end = self.free[pos].end;
            self.free.remove(pos);
        }
    }
}

/// Shader-visible `CBV_SRV_UAV` heap (up to [`GENERAL_HEAP_CAPACITY`] descriptors).
pub struct GeneralHeap {
    pub raw: ID3D12DescriptorHeap,
    pub ty: D3D12_DESCRIPTOR_HEAP_TYPE,
    pub handle_size: u64,
    pub capacity: u32,
    cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE,
    gpu_start: D3D12_GPU_DESCRIPTOR_HANDLE,
    ranges: Mutex<RangeFreeList>,
}

impl GeneralHeap {
    pub(crate) fn new(device: &ID3D12Device, capacity: u32) -> Result<Self, Dx12Error> {
        let ty = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: ty, NumDescriptors: capacity, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 };
        // SAFETY: `device` is a live `ID3D12Device` and `desc` is valid.
        let raw: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }
            .map_err(|e| Dx12Error::from_win("CreateDescriptorHeap(CBV_SRV_UAV)", &e))?;
        // SAFETY: `raw` is a live shader-visible descriptor heap.
        let (cpu_start, gpu_start, handle_size) = unsafe {
            (
                raw.GetCPUDescriptorHandleForHeapStart(),
                raw.GetGPUDescriptorHandleForHeapStart(),
                u64::from(device.GetDescriptorHandleIncrementSize(ty)),
            )
        };
        Ok(Self {
            raw,
            ty,
            handle_size,
            capacity,
            cpu_start,
            gpu_start,
            ranges: Mutex::new(RangeFreeList::new(capacity)),
        })
    }

    pub(crate) fn allocate(&self, count: u32) -> Result<DualHandle, Dx12Error> {
        let range = self
            .ranges
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .allocate(count)
            .ok_or_else(|| Dx12Error::OutOfMemory("shader-visible CBV/SRV/UAV heap exhausted".into()))?;
        Ok(self.at(range.start, count))
    }

    /// Returns a previously allocated slice back to the heap's free-list.
    ///
    /// # Safety
    /// `handle` must have been allocated from `self`, must not be freed more than once, and must
    /// no longer be referenced by any in-flight GPU command list.
    pub(crate) unsafe fn free(&self, handle: DualHandle) {
        if handle.count == 0 {
            return;
        }
        self.ranges
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .free(handle.offset..(handle.offset + handle.count));
    }

    #[inline]
    pub(crate) fn at(&self, offset: u32, count: u32) -> DualHandle {
        let byte_off = u64::from(offset) * self.handle_size;
        DualHandle {
            cpu: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu_start.ptr + byte_off as usize },
            gpu: D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu_start.ptr + byte_off },
            offset,
            count,
        }
    }

    pub fn allocated_count(&self) -> u32 {
        self.ranges.lock().unwrap_or_else(|e| e.into_inner()).allocated
    }
}

/// Canonical deduplication key for D3D12 sampler descriptors (bit-exact float comparison).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SamplerDescKey {
    pub filter: i32,
    pub address_u: i32,
    pub address_v: i32,
    pub address_w: i32,
    pub mip_lod_bias: u32,
    pub max_anisotropy: u32,
    pub comparison_func: i32,
    pub border_color: [u32; 4],
    pub min_lod: u32,
    pub max_lod: u32,
}

impl SamplerDescKey {
    pub fn from_d3d12(d: &D3D12_SAMPLER_DESC) -> Self {
        Self {
            filter: d.Filter.0,
            address_u: d.AddressU.0,
            address_v: d.AddressV.0,
            address_w: d.AddressW.0,
            mip_lod_bias: d.MipLODBias.to_bits(),
            max_anisotropy: d.MaxAnisotropy,
            comparison_func: d.ComparisonFunc.0,
            border_color: d.BorderColor.map(f32::to_bits),
            min_lod: d.MinLOD.to_bits(),
            max_lod: d.MaxLOD.to_bits(),
        }
    }
}

struct SamplerHeapState {
    by_key: FxHashMap<SamplerDescKey, (u32, u32)>,
    free_slots: Vec<u32>,
    next_fresh: u32,
}

/// Clamped shader-visible sampler heap (`2,048` unique deduplicated descriptors).
pub struct SamplerHeap {
    pub raw: ID3D12DescriptorHeap,
    pub handle_size: u64,
    pub capacity: u32,
    cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE,
    gpu_start: D3D12_GPU_DESCRIPTOR_HANDLE,
    state: Mutex<SamplerHeapState>,
}

impl SamplerHeap {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Self, Dx12Error> {
        let ty = D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: ty, NumDescriptors: SAMPLER_HEAP_CAPACITY, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 };
        // SAFETY: `device` is a live `ID3D12Device` and `desc` is clamped to `2048`.
        let raw: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }
            .map_err(|e| Dx12Error::from_win("CreateDescriptorHeap(SAMPLER)", &e))?;
        // SAFETY: `raw` is a live shader-visible sampler heap.
        let (cpu_start, gpu_start, handle_size) = unsafe {
            (
                raw.GetCPUDescriptorHandleForHeapStart(),
                raw.GetGPUDescriptorHandleForHeapStart(),
                u64::from(device.GetDescriptorHandleIncrementSize(ty)),
            )
        };
        Ok(Self {
            raw,
            handle_size,
            capacity: SAMPLER_HEAP_CAPACITY,
            cpu_start,
            gpu_start,
            state: Mutex::new(SamplerHeapState {
                by_key: FxHashMap::default(),
                free_slots: Vec::new(),
                next_fresh: 0,
            }),
        })
    }

    #[inline]
    pub fn gpu_base(&self) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        self.gpu_start
    }

    pub(crate) fn create_sampler(
        &self,
        device: &ID3D12Device,
        desc: &D3D12_SAMPLER_DESC,
    ) -> Result<(u32, SamplerDescKey), Dx12Error> {
        let key = SamplerDescKey::from_d3d12(desc);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((index, refcount)) = st.by_key.get_mut(&key) {
            *refcount += 1;
            return Ok((*index, key));
        }
        let slot = if let Some(reused) = st.free_slots.pop() {
            reused
        } else if st.next_fresh < self.capacity {
            let s = st.next_fresh;
            st.next_fresh += 1;
            s
        } else {
            return Err(Dx12Error::OutOfMemory(
                "DX12 shader-visible sampler heap (2048 unique descriptors) exhausted".into(),
            ));
        };
        let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu_start.ptr + (u64::from(slot) * self.handle_size) as usize,
        };
        // SAFETY: `cpu` is a valid slot inside this sampler heap and `desc` is valid.
        unsafe { device.CreateSampler(desc, cpu) };
        st.by_key.insert(key, (slot, 1));
        Ok((slot, key))
    }

    pub(crate) fn release_sampler(&self, key: SamplerDescKey) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Entry::Occupied(mut occ) = st.by_key.entry(key) {
            let (slot, refcount) = occ.get_mut();
            *refcount = refcount.saturating_sub(1);
            if *refcount == 0 {
                let freed = *slot;
                occ.remove();
                st.free_slots.push(freed);
            }
        }
    }

    pub fn unique_count(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).by_key.len()
    }
}

/// Shared immutable GPU buffer containing the `u32` sampler heap indices for a bind group.
pub struct SamplerIndexBuffer {
    pub resource: ID3D12Resource,
    pub indices: Box<[u32]>,
    cache: Weak<SamplerIndexCache>,
}

impl Drop for SamplerIndexBuffer {
    fn drop(&mut self) {
        if let Some(cache) = self.cache.upgrade() {
            let mut map = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
            if map.get(self.indices.as_ref()).is_some_and(|w| w.strong_count() == 0) {
                map.remove(self.indices.as_ref());
            }
        }
    }
}

/// `Weak` deduplication cache of shared [`SamplerIndexBuffer`]s.
#[derive(Default)]
pub struct SamplerIndexCache {
    entries: Mutex<FxHashMap<Box<[u32]>, Weak<SamplerIndexBuffer>>>,
}

impl SamplerIndexCache {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn get_or_create(
        self: &Arc<Self>,
        device: &ID3D12Device,
        indices: &[u32],
    ) -> Result<Arc<SamplerIndexBuffer>, Dx12Error> {
        {
            let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(indices).and_then(Weak::upgrade) {
                return Ok(existing);
            }
        }
        let byte_size = std::mem::size_of_val(indices).max(4) as u64;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: byte_size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut raw: Option<ID3D12Resource> = None;
        // SAFETY: valid committed `UPLOAD` buffer descriptor in `GENERIC_READ` state.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut raw,
            )
        }
        .map_err(|e| Dx12Error::from_win("CreateCommittedResource(SamplerIndexBuffer)", &e))?;
        let resource = raw.ok_or_else(|| Dx12Error::OutOfMemory("null SamplerIndexBuffer".into()))?;
        let mut mapped = std::ptr::null_mut();
        let read_none = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: `UPLOAD` buffer supports CPU write mapping; copy `indices` once then unmap.
        unsafe {
            resource
                .Map(0, Some(&read_none), Some(&mut mapped))
                .map_err(|e| Dx12Error::from_win("Map(SamplerIndexBuffer)", &e))?;
            std::ptr::copy_nonoverlapping(
                indices.as_ptr().cast::<u8>(),
                mapped.cast::<u8>(),
                std::mem::size_of_val(indices),
            );
            resource.Unmap(0, None);
        }

        let key: Box<[u32]> = indices.into();
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(key.as_ref()).and_then(Weak::upgrade) {
            return Ok(existing);
        }
        let buf = Arc::new(SamplerIndexBuffer {
            resource,
            indices: key.clone(),
            cache: Arc::downgrade(self),
        });
        map.insert(key, Arc::downgrade(&buf));
        Ok(buf)
    }

    pub fn live_count(&self) -> usize {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, w| w.strong_count() > 0);
        map.len()
    }
}

pub(crate) struct FixedSizeHeap {
    _raw: ID3D12DescriptorHeap,
    cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE,
    handle_size: u64,
    capacity: u32,
    free_slots: Vec<u32>,
    next_fresh: u32,
    live: u32,
}

impl FixedSizeHeap {
    pub(crate) fn new(
        device: &ID3D12Device,
        ty: D3D12_DESCRIPTOR_HEAP_TYPE,
        capacity: u32,
    ) -> Result<Self, Dx12Error> {
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: ty, NumDescriptors: capacity, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE, NodeMask: 0 };
        // SAFETY: valid CPU-only descriptor heap descriptor on live `ID3D12Device`.
        let raw: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }
            .map_err(|e| Dx12Error::from_win("CreateDescriptorHeap(CPU)", &e))?;
        // SAFETY: `raw` is a live CPU descriptor heap.
        let (cpu_start, handle_size) = unsafe {
            (
                raw.GetCPUDescriptorHandleForHeapStart(),
                u64::from(device.GetDescriptorHandleIncrementSize(ty)),
            )
        };
        Ok(Self {
            _raw: raw,
            cpu_start,
            handle_size,
            capacity,
            free_slots: Vec::new(),
            next_fresh: 0,
            live: 0,
        })
    }

    fn alloc(&mut self) -> Option<(u32, D3D12_CPU_DESCRIPTOR_HANDLE)> {
        let slot = if let Some(s) = self.free_slots.pop() {
            s
        } else if self.next_fresh < self.capacity {
            let s = self.next_fresh;
            self.next_fresh += 1;
            s
        } else {
            return None;
        };
        self.live += 1;
        let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu_start.ptr + (u64::from(slot) * self.handle_size) as usize,
        };
        Some((slot, handle))
    }

    fn free(&mut self, slot: u32) {
        self.live = self.live.saturating_sub(1);
        self.free_slots.push(slot);
    }

    fn is_empty(&self) -> bool {
        self.live == 0
    }
}

/// Chunked CPU-only descriptor pool with trailing empty-heap pop (keeping a 1-heap warm floor).
pub struct CpuPool {
    ty: D3D12_DESCRIPTOR_HEAP_TYPE,
    chunk_size: u32,
    heaps: Mutex<Vec<FixedSizeHeap>>,
}

fn retire_trailing_empty(heaps: &mut Vec<FixedSizeHeap>, floor: usize, retired: &mut RetiredHeaps) {
    while heaps.len() > floor && heaps.last().is_some_and(FixedSizeHeap::is_empty) {
        if let Some(popped) = heaps.pop() { retired.push(popped); }
    }
    let used = heaps.len();
    if heaps.capacity() > used.saturating_mul(4).max(4) {
        heaps.shrink_to(used.saturating_mul(2).max(4));
    }
}

impl CpuPool {
    pub(crate) fn new(ty: D3D12_DESCRIPTOR_HEAP_TYPE, chunk_size: u32) -> Self {
        Self { ty, chunk_size, heaps: Mutex::new(Vec::new()) }
    }

    pub(crate) fn alloc(&self, device: &ID3D12Device) -> Result<CpuHandle, Dx12Error> {
        let mut out: SmallBuf<CpuHandle, 1> = SmallBuf::new();
        self.alloc_batch(device, 1, &mut out)?;
        Ok(out.pop().expect("alloc_batch(1) pushed one handle"))
    }

    /// Allocates `count` descriptors into `out` under one mutex lock, rolling back partial slots
    /// (and dropping retired heaps outside the mutex) if growing fails. Skips locking if `0`.
    pub(crate) fn alloc_batch<const N: usize>(
        &self, device: &ID3D12Device, count: usize, out: &mut SmallBuf<CpuHandle, N>,
    ) -> Result<(), Dx12Error> {
        self.alloc_batch_with(count, out, || FixedSizeHeap::new(device, self.ty, self.chunk_size))
    }

    pub(crate) fn alloc_batch_with<const N: usize>(
        &self, count: usize, out: &mut SmallBuf<CpuHandle, N>,
        mut new_heap: impl FnMut() -> Result<FixedSizeHeap, Dx12Error>,
    ) -> Result<(), Dx12Error> {
        if count == 0 { return Ok(()); }
        out.reserve(count);
        let start_len = out.len();
        let mut retired = RetiredHeaps::default();
        let result = {
            let mut heaps = self.heaps.lock().unwrap_or_else(|e| e.into_inner());
            let initial_heaps = heaps.len();
            let (mut remaining, mut idx, mut err) = (count, 0usize, None);
            while remaining > 0 {
                if idx == heaps.len() {
                    match new_heap() {
                        Ok(fresh) if fresh.capacity == 0 => {
                            retired.push(fresh);
                            err = Some(Dx12Error::OutOfMemory("fresh CPU descriptor heap empty".into()));
                            break;
                        }
                        Ok(fresh) => heaps.push(fresh),
                        Err(e) => { err = Some(e); break; }
                    }
                }
                while remaining > 0 {
                    let Some((slot, raw)) = heaps[idx].alloc() else { break };
                    out.push(CpuHandle { raw, heap_index: idx, slot_index: slot });
                    remaining -= 1;
                }
                idx += 1;
            }
            if let Some(e) = err {
                while out.len() > start_len {
                    if let Some(h) = out.pop() && let Some(heap) = heaps.get_mut(h.heap_index) {
                        heap.free(h.slot_index);
                    }
                }
                retire_trailing_empty(&mut heaps, initial_heaps.min(1), &mut retired);
                Err(e)
            } else { Ok(()) }
        };
        drop(retired);
        result
    }

    /// Frees `handle`, dropping any retired trailing empty heaps strictly OUTSIDE the mutex.
    ///
    /// # Safety
    /// `handle` must belong to `self`, be freed once, and be unused by any active GPU command list.
    pub(crate) unsafe fn free(&self, handle: CpuHandle) { drop(self.free_slice(&[handle])); }

    /// Frees `handle` and returns retired trailing heaps so callers drop them outside locks.
    ///
    /// # Safety
    /// Same preconditions as [`Self::free`].
    pub(crate) unsafe fn free_returning_retired(&self, handle: CpuHandle) -> RetiredHeaps {
        self.free_slice(&[handle])
    }

    /// Frees `handles` under one mutex lock (in reverse to preserve LIFO slot order), dropping
    /// retired trailing heaps strictly OUTSIDE the mutex. Returns without locking when empty.
    ///
    /// # Safety
    /// Every handle in `handles` must belong to `self`, be unique, freed once, and GPU-idle.
    pub(crate) unsafe fn free_batch(&self, handles: &[CpuHandle]) { drop(self.free_slice(handles)); }

    fn free_slice(&self, handles: &[CpuHandle]) -> RetiredHeaps {
        let mut retired = RetiredHeaps::default();
        if handles.is_empty() { return retired; }
        let mut heaps = self.heaps.lock().unwrap_or_else(|e| e.into_inner());
        for h in handles.iter().rev() {
            if let Some(heap) = heaps.get_mut(h.heap_index) { heap.free(h.slot_index); }
        }
        retire_trailing_empty(&mut heaps, 1, &mut retired);
        retired
    }

    pub fn heap_count(&self) -> usize {
        self.heaps.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Snapshot of live descriptor heap utilization for diagnostics and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescriptorHeapStats {
    pub general_allocated: u32,
    pub general_capacity: u32,
    pub sampler_unique: usize,
    pub sampler_capacity: u32,
    pub rtv_heaps: usize,
    pub dsv_heaps: usize,
    pub cbv_cpu_heaps: usize,
    pub sampler_index_buffers: usize,
}

/// Complete set of shader-visible and CPU-only descriptor heaps owned by a `Dx12Device`.
pub struct DescriptorHeaps {
    pub general: GeneralHeap,
    pub samplers: SamplerHeap,
    pub rtv: CpuPool,
    pub dsv: CpuPool,
    pub cbv_cpu: CpuPool,
    pub sampler_index_cache: Arc<SamplerIndexCache>,
    pub(crate) root_signatures: RootSignatureCache,
    pub stage: Mutex<StageVec>,
}

impl DescriptorHeaps {
    pub(crate) fn new(device: &ID3D12Device, general_capacity: u32) -> Result<Self, Dx12Error> {
        let general_capacity = general_capacity.clamp(1, GENERAL_HEAP_CAPACITY);
        Ok(Self {
            general: GeneralHeap::new(device, general_capacity)?,
            samplers: SamplerHeap::new(device)?,
            rtv: CpuPool::new(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 64),
            dsv: CpuPool::new(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 32),
            cbv_cpu: CpuPool::new(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 256),
            sampler_index_cache: SamplerIndexCache::new(),
            root_signatures: RootSignatureCache::default(),
            stage: Mutex::new(StageVec::new()),
        })
    }

    /// Copies a batch of CPU-only CBV/SRV/UAV descriptors into a contiguous shader-visible slice.
    ///
    /// # Safety
    /// Every handle in `src_handles` must be a valid live CPU-only `CBV_SRV_UAV` descriptor
    /// created on `device`.
    pub(crate) unsafe fn upload_view_table(
        &self,
        device: &ID3D12Device,
        src_handles: &[D3D12_CPU_DESCRIPTOR_HANDLE],
    ) -> Result<DualHandle, Dx12Error> {
        let count = src_handles.len() as u32;
        if count == 0 {
            return Ok(self.general.at(0, 0));
        }
        let dst = self.general.allocate(count)?;
        // SAFETY: caller guarantees every handle in `src_handles` is a live CPU-only CBV/SRV/UAV
        // descriptor; `src_handles` is contiguous for `count` single-descriptor ranges (`src_sizes`
        // is `None` / `NULL`, meaning 1 descriptor per source range per D3D12), and `dst` is an
        // exclusively allocated contiguous slice of `count` descriptors in `self.general`.
        unsafe {
            device.CopyDescriptors(
                1,
                &dst.cpu,
                Some(&count),
                count,
                src_handles.as_ptr(),
                None,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            );
        }
        Ok(dst)
    }

    pub fn build_sampler_desc(desc: &types::SamplerDescriptor<types::Label<'_>>) -> D3D12_SAMPLER_DESC {
        let border = match desc.border_color {
            Some(types::SamplerBorderColor::TransparentBlack) | None => [0.0, 0.0, 0.0, 0.0],
            Some(types::SamplerBorderColor::OpaqueBlack) => [0.0, 0.0, 0.0, 1.0],
            Some(types::SamplerBorderColor::OpaqueWhite) => [1.0, 1.0, 1.0, 1.0],
            Some(types::SamplerBorderColor::Zero) => [0.0, 0.0, 0.0, 0.0],
        };
        let max_anisotropy = super::effective_anisotropy(
            desc.min_filter,
            desc.mag_filter,
            desc.mipmap_filter,
            desc.anisotropy_clamp,
        );
        D3D12_SAMPLER_DESC {
            Filter: super::map_filter(
                desc.min_filter,
                desc.mag_filter,
                desc.mipmap_filter,
                desc.compare.is_some(),
                max_anisotropy as u16,
            ),
            AddressU: super::map_address_mode(desc.address_mode_u),
            AddressV: super::map_address_mode(desc.address_mode_v),
            AddressW: super::map_address_mode(desc.address_mode_w),
            MipLODBias: 0.0,
            MaxAnisotropy: max_anisotropy,
            ComparisonFunc: desc
                .compare
                .map_or(D3D12_COMPARISON_FUNC_NEVER, super::map_compare_function),
            BorderColor: border,
            MinLOD: desc.lod_min_clamp,
            MaxLOD: desc.lod_max_clamp,
        }
    }

    pub fn stats(&self) -> DescriptorHeapStats {
        DescriptorHeapStats {
            general_allocated: self.general.allocated_count(),
            general_capacity: self.general.capacity,
            sampler_unique: self.samplers.unique_count(),
            sampler_capacity: self.samplers.capacity,
            rtv_heaps: self.rtv.heap_count(),
            dsv_heaps: self.dsv.heap_count(),
            cbv_cpu_heaps: self.cbv_cpu.heap_count(),
            sampler_index_buffers: self.sampler_index_cache.live_count(),
        }
    }
}