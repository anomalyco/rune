use alloc::{string::String, sync::Arc, vec::Vec};
use core::{fmt, mem, ops::Range};

use parking_lot::Mutex;
use windows::{
    core::Interface as _,
    Win32::{
        Foundation,
        Graphics::{Direct3D12, Dxgi},
    },
};

use super::conv;
use crate::{
    auxil::{
        self,
        dxgi::{name::ObjectExt as _, result::HResult as _},
    },
    dx12::borrow_interface_temporarily,
    AccelerationStructureEntries, CommandEncoder as _,
};

/// Minimum recorded command-list high-water mark before a drop in list count
/// can trigger `ID3D12CommandAllocator` recreation. A plain single-pass Rune
/// frame emits ~4 lists in `wgpu-core`, so `12` avoids churning routine
/// multi-pass frames while still catching real burst spikes.
const LIST_SPIKE_MIN: u32 = 12;
/// A submission must record at most `peak.lists / LIST_SHRINK_FACTOR` lists to
/// count as cooled down after a list-count spike.
const LIST_SHRINK_FACTOR: u32 = 2;
/// Minimum recorded command high-water mark before a drop in command volume can
/// trigger `ID3D12CommandAllocator` recreation.
const COMMAND_SPIKE_MIN: u32 = 512;
/// A submission must record at most `peak.commands / COMMAND_SHRINK_FACTOR`
/// commands to count as cooled down after a command-volume spike.
const COMMAND_SHRINK_FACTOR: u32 = 4;
/// Consecutive cooled-down resets required before releasing and recreating a
/// bloated `ID3D12CommandAllocator`. Prevents recreation churn on alternating
/// busy/quiet frames while reclaiming peak driver slabs after transient bursts.
const COOLDOWN_RESETS: u32 = 16;
/// Retained scratch-buffer capacity floors for steady-frame DX12 command recording.
/// Oversized burst allocations shrink with 4x/2x hysteresis (`cap > max(used * 4, floor)`
/// -> `shrink_to(max(used * 2, floor))`) so steady workloads avoid per-frame reallocations
/// while one-off bursts reclaim host memory cleanly.
const TEMP_BARRIER_RETAIN_CAPACITY: usize = 64;
const TEMP_MARKER_RETAIN_CAPACITY: usize = 64;
const TEMP_LABEL_RETAIN_CAPACITY: usize = 64;
const INTERMEDIATE_BUF_RETAIN_CAPACITY: usize = 4;
const PASS_DYNAMIC_OFFSETS_RETAIN_CAPACITY: usize = 16;
const TEMP_RTV_RETAIN_CAPACITY: usize = 8;
/// Maximum number of cleared `BarrierBatch` structs cached per `CommandEncoder`.
const FREE_BARRIER_BATCH_RETAIN: usize = 8;

/// Clears a scratch `Vec` (dropping all elements / GPU references) and shrinks oversized
/// capacity with 4x/2x hysteresis around `retain_floor`.
#[inline]
fn clear_vec_with_hysteresis<T>(buf: &mut Vec<T>, used: usize, retain_floor: usize) {
    buf.clear();
    let shrink_trigger = used.saturating_mul(4).max(retain_floor);
    if buf.capacity() > shrink_trigger {
        buf.shrink_to(used.saturating_mul(2).max(retain_floor));
    }
}

/// Clears a scratch `String` and shrinks oversized capacity with 4x/2x hysteresis.
#[inline]
fn clear_string_with_hysteresis(buf: &mut String, used: usize, retain_floor: usize) {
    buf.clear();
    let shrink_trigger = used.saturating_mul(4).max(retain_floor);
    if buf.capacity() > shrink_trigger {
        buf.shrink_to(used.saturating_mul(2).max(retain_floor));
    }
}
/// PCI vendor ID for NVIDIA GPUs (`0x10DE`).
const NVIDIA_VENDOR_ID: u32 = 0x10de;
/// PCI vendor ID for Intel GPUs (`0x8086`).
const INTEL_VENDOR_ID: u32 = 0x8086;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct AllocatorPeak {
    lists: u32,
    commands: u32,
}

impl AllocatorPeak {
    fn observe(self, submission: SubmissionStats) -> Self {
        Self {
            lists: self.lists.max(submission.lists),
            commands: self.commands.max(submission.commands),
        }
    }

    fn is_cooled_by(self, submission: SubmissionStats) -> bool {
        let list_spiked = self.lists >= LIST_SPIKE_MIN;
        let command_spiked = self.commands >= COMMAND_SPIKE_MIN;
        (list_spiked || command_spiked)
            && (!list_spiked || submission.lists <= self.lists / LIST_SHRINK_FACTOR)
            && (!command_spiked || submission.commands <= self.commands / COMMAND_SHRINK_FACTOR)
    }
}

/// Per-submission high-water marks of transient `CommandEncoder` scratch buffers.
/// Reset on every `reset_all` so 4x/2x hysteresis tracks the submission peak rather than
/// whatever the final pass left in each cleared vector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ScratchPeaks {
    barriers: usize,
    marker: usize,
    label: usize,
    dynamic_offsets: usize,
}

/// Recorded workload counters accumulated between `reset_all` calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SubmissionStats {
    pub(super) lists: u32,
    pub(super) commands: u32,
    scratch: ScratchPeaks,
}

impl SubmissionStats {
    #[inline]
    fn record_list(&mut self) {
        self.lists = self.lists.saturating_add(1);
        self.commands = self.commands.saturating_add(1);
    }

    #[inline]
    fn record_commands(&mut self, count: u32) {
        self.commands = self.commands.saturating_add(count);
    }

    #[inline]
    fn record_barriers(&mut self, count: usize) {
        self.scratch.barriers = self.scratch.barriers.max(count);
    }

    #[inline]
    fn record_marker(&mut self, len: usize) {
        self.scratch.marker = self.scratch.marker.max(len);
    }

    #[inline]
    fn record_label(&mut self, len: usize) {
        self.scratch.label = self.scratch.label.max(len);
    }

    #[inline]
    fn record_dynamic_offsets(&mut self, len: usize) {
        self.scratch.dynamic_offsets = self.scratch.dynamic_offsets.max(len);
    }
}

/// Rune: explicit state machine deciding when to release and recreate a DX12
/// `ID3D12CommandAllocator`.
///
/// `ID3D12CommandAllocator::Reset` intentionally retains its high-water-mark
/// allocation forever. On AMD/WARP, releasing all encoder-owned
/// command-list references and the allocator lets the driver return that memory
/// (`Queue::submit` clears its `temp_lists` scratch slot right after
/// `ExecuteCommandLists` returns).
///
/// On NVIDIA D3D12 (`vendor_id == 0x10DE`), the `WC32` pushbuffer pool is a
/// monotonic device-lifetime high-water-mark ring: dropping an allocator frees
/// 0 bytes, and creating the replacement before dropping the old allocator
/// raises peak `WC32` commit (+5.6 MiB measured on RTX 5070 Ti), so
/// `AllocatorTrimState::for_vendor(0x10DE)` starts in [`Self::Disabled`].
///
/// On Intel D3D12 (`vendor_id == 0x8086`), destroying and recreating
/// `ID3D12CommandAllocator` and clearing `free_lists` mid-session triggers
/// `9-31 ms` synchronous WDDM `D3DKMTCreateAllocation`/`D3DKMTDestroyAllocation`
/// stalls on Intel Gen9.5+ UMA every 16 cooled frames after any 1 Hz spike, so
/// `AllocatorTrimState::for_vendor(0x8086)` also starts in [`Self::Disabled`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AllocatorTrimState {
    /// Adapter's command-allocator backing pool should not be recreated mid-session
    /// (NVIDIA `WC32` monotonic ring, Intel UMA synchronous WDDM alloc/destroy stalls).
    Disabled,
    /// Normal steady-state or growing usage: reuse the current allocator.
    Steady { peak: AllocatorPeak },
    /// A previous spike raised `peak`, and `cool_resets` consecutive resets
    /// (`1..COOLDOWN_RESETS`) recorded substantially less work than `peak`.
    Cooling { peak: AllocatorPeak, cool_resets: u32 },
    /// Cooldown elapsed and `reset_all` is replacing the allocator.
    Recreating { peak: AllocatorPeak },
}

impl Default for AllocatorTrimState {
    fn default() -> Self {
        Self::Steady {
            peak: AllocatorPeak::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllocatorTrimEvent {
    Reset(SubmissionStats),
    Recreated,
    RecreateFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllocatorTrimEffect {
    ResetInPlace,
    RecreateAllocator,
    None,
}

impl AllocatorTrimState {
    pub(super) fn for_vendor(vendor_id: u32) -> Self {
        if matches!(vendor_id, NVIDIA_VENDOR_ID | INTEL_VENDOR_ID) {
            Self::Disabled
        } else {
            Self::default()
        }
    }

    fn step(&mut self, event: AllocatorTrimEvent) -> AllocatorTrimEffect {
        match (*self, event) {
            (Self::Disabled, AllocatorTrimEvent::Reset(_)) => AllocatorTrimEffect::ResetInPlace,
            (Self::Disabled, _) => AllocatorTrimEffect::None,
            (Self::Steady { peak }, AllocatorTrimEvent::Reset(sub)) => {
                let peak = peak.observe(sub);
                if peak.is_cooled_by(sub) {
                    *self = Self::Cooling {
                        peak,
                        cool_resets: 1,
                    };
                } else {
                    *self = Self::Steady { peak };
                }
                AllocatorTrimEffect::ResetInPlace
            }
            (Self::Cooling { peak, cool_resets }, AllocatorTrimEvent::Reset(sub)) => {
                let peak = peak.observe(sub);
                if peak.is_cooled_by(sub) {
                    let next = cool_resets.saturating_add(1);
                    if next >= COOLDOWN_RESETS {
                        *self = Self::Recreating { peak };
                        return AllocatorTrimEffect::RecreateAllocator;
                    }
                    *self = Self::Cooling {
                        peak,
                        cool_resets: next,
                    };
                } else {
                    *self = Self::Steady { peak };
                }
                AllocatorTrimEffect::ResetInPlace
            }
            (Self::Recreating { .. }, AllocatorTrimEvent::Recreated) => {
                *self = Self::default();
                AllocatorTrimEffect::None
            }
            (Self::Recreating { peak }, AllocatorTrimEvent::RecreateFailed) => {
                // Keep `peak` so recreation is retried after another full cooldown
                // window instead of calling `CreateCommandAllocator` on every reset.
                *self = Self::Steady { peak };
                AllocatorTrimEffect::None
            }
            (Self::Recreating { peak }, AllocatorTrimEvent::Reset(sub)) => {
                *self = Self::Steady {
                    peak: peak.observe(sub),
                };
                AllocatorTrimEffect::ResetInPlace
            }
            (_, AllocatorTrimEvent::Recreated | AllocatorTrimEvent::RecreateFailed) => {
                AllocatorTrimEffect::None
            }
        }
    }
}

/// Deferred `D3D12_RESOURCE_BARRIER` storage recorded while a `CommandEncoder` has not yet
/// materialized an `ID3D12GraphicsCommandList`.
///
/// Stores non-owning bitwise copies of `D3D12_RESOURCE_BARRIER` (`ManuallyDrop` COM pointers).
/// `wgpu-hal` command buffers are single-use (`wgpu-core` consumes each via `take_finished`) and
/// keep every referenced resource alive until GPU completion or `reset_all` / `Drop`; unsubmitted
/// batches are cleared/dropped without reading the pointers.
#[derive(Default)]
pub(super) struct BarrierBatch {
    barriers: Vec<Direct3D12::D3D12_RESOURCE_BARRIER>,
    /// Exclusive end offsets for each original `transition_*` call so flushing preserves
    /// exact `ResourceBarrier` call boundaries (preventing duplicate-subresource D3D12
    /// validation errors if back-to-back calls transition the same subresource).
    ends: Vec<u32>,
    /// High-water marks recorded during the current submission cycle (reset in `reset_all`)
    /// so batches returned mid-recording (e.g. from `materialize_list` or `discard_encoding`)
    /// preserve steady-state capacity instead of shrinking back to the floor every frame.
    peak_barriers: usize,
    peak_ends: usize,
}

impl fmt::Debug for BarrierBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BarrierBatch")
            .field("barriers", &self.barriers.len())
            .field("calls", &self.ends.len())
            .finish()
    }
}

impl BarrierBatch {
    fn push_slice(&mut self, slice: &[Direct3D12::D3D12_RESOURCE_BARRIER]) {
        if slice.is_empty() {
            return;
        }
        self.barriers.extend_from_slice(slice);
        self.ends.push(
            u32::try_from(self.barriers.len()).expect("D3D12 resource barrier count overflow"),
        );
        self.peak_barriers = self.peak_barriers.max(self.barriers.len());
        self.peak_ends = self.peak_ends.max(self.ends.len());
    }

    pub(super) fn emit(&self, list: &Direct3D12::ID3D12GraphicsCommandList) {
        let mut start = 0usize;
        for &end in &self.ends {
            let end = end as usize;
            // SAFETY: every barrier references a resource kept alive through submission completion.
            unsafe { list.ResourceBarrier(&self.barriers[start..end]) };
            start = end;
        }
    }

    fn len(&self) -> usize {
        self.barriers.len()
    }

    fn clear_elements(&mut self) {
        self.barriers.clear();
        self.ends.clear();
    }

    fn trim_after_submission(&mut self) {
        let peak_barriers = mem::take(&mut self.peak_barriers);
        let peak_ends = mem::take(&mut self.peak_ends);
        clear_vec_with_hysteresis(
            &mut self.barriers,
            peak_barriers,
            TEMP_BARRIER_RETAIN_CAPACITY,
        );
        clear_vec_with_hysteresis(&mut self.ends, peak_ends, TEMP_BARRIER_RETAIN_CAPACITY);
    }
}

/// Explicit encoding state machine for `dx12::CommandEncoder`.
///
/// Delays `ID3D12GraphicsCommandList::Reset` / `CreateCommandList` until the first non-barrier
/// GPU command so empty passes (such as empty `(wgpu internal) Pre Pass` / `Transit` buffers)
/// and barrier-only passes do not pay per-`Reset` driver pushbuffer commit (192 KiB per empty
/// `Reset` on NVIDIA D3D12 `WC32`).
pub(super) enum EncodingState {
    /// Outside `begin_encoding`..`end_encoding`/`discard_encoding`.
    Idle,
    /// `begin_encoding` called; no commands or non-noop barriers recorded yet.
    Lazy { has_label: bool },
    /// Only resource barriers have been recorded so far; no command list allocated/reset yet.
    BarriersOnly { has_label: bool, batch: BarrierBatch },
    /// Command list is open (recording) against `CommandEncoder::allocator`.
    Active {
        raw: Direct3D12::ID3D12GraphicsCommandList,
        list2: Option<Direct3D12::ID3D12GraphicsCommandList2>,
        /// Length of `CommandEncoder::intermediate_copy_bufs` when this encoding materialized,
        /// so `discard_encoding` frees only buffers created by the abandoned list.
        intermediate_buf_start: usize,
    },
    /// Deferred error from lazy `CreateCommandList` / `set_name`, returned by `end_encoding`.
    Failed(crate::DeviceError),
}

impl EncodingState {
    #[inline]
    pub(super) fn active_list(&self) -> Option<&Direct3D12::ID3D12GraphicsCommandList> {
        match self {
            Self::Active { raw, .. } => Some(raw),
            Self::Failed(_) => None,
            Self::Idle | Self::Lazy { .. } | Self::BarriersOnly { .. } => {
                unreachable!("CommandEncoder command list not materialized")
            }
        }
    }
}

/// Explicit close state for a materialized `ID3D12GraphicsCommandList` owned by a `CommandBuffer`.
///
/// Leaving the encoder's latest materialized list `Open` across `end_encoding` lets
/// `Queue::submit` append immediately-following `BarriersOnly` buffers (`Transit` onto
/// `PendingWrites`, `Present` onto the final pass) without an extra `Reset()`.
pub(super) enum ListState {
    Open {
        raw: Direct3D12::ID3D12GraphicsCommandList,
        list2: Option<Direct3D12::ID3D12GraphicsCommandList2>,
    },
    Closed {
        raw: Direct3D12::ID3D12GraphicsCommandList,
        list2: Option<Direct3D12::ID3D12GraphicsCommandList2>,
        marker: Option<(u32, u32)>,
    },
    CloseFailed(crate::DeviceError),
    Taken,
}

impl fmt::Debug for ListState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open { .. } => f.write_str("ListState::Open"),
            Self::Closed { marker, .. } => {
                f.debug_struct("ListState::Closed").field("marker", marker).finish()
            }
            Self::CloseFailed(err) => f.debug_tuple("ListState::CloseFailed").field(err).finish(),
            Self::Taken => f.write_str("ListState::Taken"),
        }
    }
}

impl ListState {
    pub(super) fn close_if_open(&mut self, drain: &super::DrainTracker) {
        if !matches!(self, Self::Open { .. }) {
            return;
        }
        let Self::Open { raw, list2 } = mem::replace(self, Self::Taken) else {
            unreachable!()
        };
        if drain.is_removed() {
            *self = Self::Closed {
                raw,
                list2,
                marker: None,
            };
            return;
        }
        let marker = drain.record(list2.as_ref());
        // SAFETY: `raw` is open against its parent allocator and guarded by `self`'s mutex.
        match unsafe { raw.Close() }.into_device_result("GraphicsCommandList::close") {
            Ok(()) => {
                *self = Self::Closed { raw, list2, marker };
            }
            Err(err) => {
                *self = Self::CloseFailed(err);
            }
        }
    }

    pub(super) fn append_barriers_and_close(
        &mut self,
        batches: &[&BarrierBatch],
        drain: &super::DrainTracker,
    ) -> Result<(Direct3D12::ID3D12GraphicsCommandList, Option<(u32, u32)>), crate::DeviceError> {
        match self {
            Self::Open { .. } => {
                let Self::Open { raw, list2 } = mem::replace(self, Self::Taken) else {
                    unreachable!()
                };
                for batch in batches {
                    batch.emit(&raw);
                }
                let marker = drain.record(list2.as_ref());
                // SAFETY: `raw` is open against its parent allocator and guarded by `self`'s mutex.
                match unsafe { raw.Close() }.into_device_result("GraphicsCommandList::close") {
                    Ok(()) => {
                        let cloned = raw.clone();
                        *self = Self::Closed { raw, list2, marker };
                        Ok((cloned, marker))
                    }
                    Err(err) => {
                        *self = Self::CloseFailed(err.clone());
                        Err(err)
                    }
                }
            }
            Self::Closed { raw, marker, .. } => {
                debug_assert!(batches.is_empty());
                Ok((raw.clone(), *marker))
            }
            Self::CloseFailed(err) => Err(err.clone()),
            Self::Taken => unreachable!("ListState already taken"),
        }
    }
}

fn make_box(origin: &wgt::Origin3d, size: &crate::CopyExtent) -> Direct3D12::D3D12_BOX {
    Direct3D12::D3D12_BOX {
        left: origin.x,
        top: origin.y,
        right: origin.x + size.width,
        bottom: origin.y + size.height,
        front: origin.z,
        back: origin.z + size.depth,
    }
}

impl crate::BufferTextureCopy {
    fn to_subresource_footprint(
        &self,
        format: wgt::TextureFormat,
    ) -> Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        let (block_width, _) = format.block_dimensions();
        Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: self.buffer_layout.offset,
            Footprint: Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                Format: auxil::dxgi::conv::map_texture_format_for_copy(
                    format,
                    self.texture_base.aspect,
                )
                .unwrap(),
                Width: self.size.width,
                Height: self.size.height,
                Depth: self.size.depth,
                RowPitch: {
                    let actual = self.buffer_layout.bytes_per_row.unwrap_or_else(|| {
                        // this may happen for single-line updates
                        let block_size = format
                            .block_copy_size(Some(self.texture_base.aspect.map()))
                            .unwrap();
                        (self.size.width / block_width) * block_size
                    });
                    wgt::math::align_to(actual, Direct3D12::D3D12_TEXTURE_DATA_PITCH_ALIGNMENT)
                },
            },
        }
    }
}

impl super::Temp {
    fn prepare_marker(&mut self, marker: &str) -> (&[u16], u32) {
        self.marker.clear();
        self.marker.extend(marker.encode_utf16());
        self.marker.push(0);
        (&self.marker, self.marker.len() as u32 * 2)
    }
}

impl super::PassState {
    /// Resets per-pass state and releases all GPU COM references (`resolves`, `layout.signature`)
    /// while preserving `dynamic_storage_buffer_offsets` capacity across passes and frames.
    fn reset_reusing_capacity(&mut self) {
        self.has_label = false;
        self.resolves.clear();
        self.layout.signature = None;
        self.layout.total_root_elements = 0;
        self.layout.special_constants = None;
        self.layout.immediates_info = None;
        self.layout.sampler_heap_root_index = None;
        self.root_elements.fill(super::RootElement::Empty);
        self.immediates.fill(0);
        self.dynamic_storage_buffer_offsets.clear();
        self.dirty_root_elements = 0;
        self.vertex_buffers.fill(Default::default());
        self.dirty_vertex_buffers = 0;
        self.kind = super::PassKind::Transfer;
    }
}

impl Drop for super::CommandEncoder {
    fn drop(&mut self) {
        use crate::CommandEncoder;
        unsafe { self.discard_encoding() }
        self.close_deferred_open();
        self.free_intermediate_copy_bufs_from(0);
        self.free_temp_rtv_handles();

        self.counters.command_encoders.sub(1);
    }
}

impl super::CommandEncoder {
    /// Releases intermediate copy buffers created at or after `start` via
    /// `DeviceAllocationContext::free_resource`, returning placed allocations to
    /// `gpu-allocator` and decrementing `counters.buffer_memory` while preserving
    /// `self.intermediate_copy_bufs` capacity.
    fn free_intermediate_copy_bufs_from(&mut self, start: usize) {
        while self.intermediate_copy_bufs.len() > start {
            if let Some(buf) = self.intermediate_copy_bufs.pop() {
                super::suballocation::DeviceAllocationContext::from(&*self)
                    .free_resource(buf.resource, buf.allocation);
            }
        }
    }

    /// Releases transient 3D-texture RTV handles back to the device CPU pool.
    /// Fast-paths without locking `rtv_pool` when no transient RTVs were allocated.
    fn free_temp_rtv_handles(&mut self) {
        if self.temp_rtv_handles.is_empty() {
            return;
        }
        let mut retired = super::descriptor::RetiredHeaps::default();
        let mut rtv_pool = self.rtv_pool.lock();
        for handle in self.temp_rtv_handles.drain(..) {
            rtv_pool.free_handle_into(handle, &mut retired);
        }
        drop(rtv_pool);
        drop(retired);
    }

    /// Closes the previous materialized `CommandBuffer`'s list if it was left open on
    /// `self.allocator`. D3D12 allows at most one recording list per command allocator.
    fn close_deferred_open(&mut self) {
        if let Some(shared) = self.deferred_open.take() {
            shared.lock().close_if_open(&self.shared.drain);
        }
    }

    fn recycle_barrier_batch(&mut self, mut batch: BarrierBatch) {
        batch.clear_elements();
        if self.free_barrier_batches.len() < FREE_BARRIER_BATCH_RETAIN {
            self.free_barrier_batches.push(batch);
        }
    }

    fn recycle_command_buffer(&mut self, cmd_buf: super::CommandBuffer, removed: bool) {
        match cmd_buf.inner {
            super::CommandBufferInner::Empty => {}
            super::CommandBufferInner::BarriersOnly(batch) => {
                if !removed {
                    self.recycle_barrier_batch(batch);
                }
            }
            super::CommandBufferInner::List(shared) => {
                let mut guard = shared.lock();
                match mem::replace(&mut *guard, ListState::Taken) {
                    ListState::Open { raw, list2 } => {
                        if !removed {
                            // Unsubmitted open list: close before `allocator.Reset()`.
                            if unsafe { raw.Close() }.is_ok() {
                                self.free_lists.push((raw, list2));
                            }
                        } else {
                            self.free_lists.push((raw, list2));
                        }
                    }
                    ListState::Closed { raw, list2, .. } => {
                        self.free_lists.push((raw, list2));
                    }
                    ListState::CloseFailed(_) | ListState::Taken => {}
                }
            }
        }
    }

    fn materialize_list(
        &mut self,
        has_label: bool,
        pending: Option<BarrierBatch>,
    ) -> Result<(), crate::DeviceError> {
        if self.shared.drain.is_removed() {
            if let Some(batch) = pending {
                self.recycle_barrier_batch(batch);
            }
            self.temp.label.clear();
            return Err(crate::DeviceError::Lost);
        }
        self.close_deferred_open();

        let reused = loop {
            if let Some((list, list2)) = self.free_lists.pop() {
                let reset_result = unsafe { list.Reset(&self.allocator, None) };
                if reset_result.is_ok() {
                    break Some((list, list2));
                }
            } else {
                break None;
            }
        };

        let (raw, list2) = if let Some(pair) = reused {
            pair
        } else {
            let list: Direct3D12::ID3D12GraphicsCommandList = unsafe {
                self.device.CreateCommandList(
                    0,
                    Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &self.allocator,
                    None,
                )
            }
            .into_device_result("Create command list")?;
            let list2 = if self.shared.drain.has_marker() {
                list.cast::<Direct3D12::ID3D12GraphicsCommandList2>().ok()
            } else {
                None
            };
            (list, list2)
        };

        if has_label {
            self.current_submission.record_label(self.temp.label.len());
            let res = raw.set_name(&self.temp.label);
            self.temp.label.clear();
            if let Err(err) = res {
                if unsafe { raw.Close() }.is_ok() {
                    self.free_lists.push((raw, list2));
                }
                if let Some(batch) = pending {
                    self.recycle_barrier_batch(batch);
                }
                return Err(err);
            }
        }

        self.current_submission.record_list();
        if let Some(batch) = pending {
            batch.emit(&raw);
            self.current_submission
                .record_commands(u32::try_from(batch.len()).unwrap_or(u32::MAX));
            self.recycle_barrier_batch(batch);
        }

        let intermediate_buf_start = self.intermediate_copy_bufs.len();
        self.encoding = EncodingState::Active {
            raw,
            list2,
            intermediate_buf_start,
        };
        Ok(())
    }

    /// Ensures `self.encoding` holds a materialized `ID3D12GraphicsCommandList`.
    /// Returns `false` if lazy materialization failed (error stays latched in
    /// `EncodingState::Failed` until `end_encoding` / `discard_encoding`).
    #[inline]
    fn ensure_list(&mut self) -> bool {
        match self.encoding {
            EncodingState::Active { .. } => true,
            EncodingState::Failed(_) => false,
            EncodingState::Lazy { .. } | EncodingState::BarriersOnly { .. } => {
                self.ensure_list_slow()
            }
            EncodingState::Idle => unreachable!("CommandEncoder is not encoding"),
        }
    }

    #[cold]
    fn ensure_list_slow(&mut self) -> bool {
        let prev = mem::replace(&mut self.encoding, EncodingState::Idle);
        let (has_label, pending) = match prev {
            EncodingState::Lazy { has_label } => (has_label, None),
            EncodingState::BarriersOnly { has_label, batch } => (has_label, Some(batch)),
            _ => unreachable!(),
        };
        match self.materialize_list(has_label, pending) {
            Ok(()) => true,
            Err(err) => {
                self.encoding = EncodingState::Failed(err);
                false
            }
        }
    }

    fn record_temp_barriers(&mut self) {
        if self.temp.barriers.is_empty() {
            return;
        }
        self.current_submission
            .record_barriers(self.temp.barriers.len());
        match &mut self.encoding {
            EncodingState::Active { raw, .. } => {
                unsafe { raw.ResourceBarrier(&self.temp.barriers) };
                self.current_submission
                    .record_commands(u32::try_from(self.temp.barriers.len()).unwrap_or(u32::MAX));
            }
            EncodingState::BarriersOnly { batch, .. } => {
                batch.push_slice(&self.temp.barriers);
            }
            EncodingState::Lazy { has_label } => {
                let has_label = *has_label;
                let mut batch = self.free_barrier_batches.pop().unwrap_or_default();
                batch.push_slice(&self.temp.barriers);
                self.encoding = EncodingState::BarriersOnly { has_label, batch };
            }
            EncodingState::Failed(_) => {}
            EncodingState::Idle => unreachable!("CommandEncoder is not encoding"),
        }
        self.temp.barriers.clear();
    }

    unsafe fn begin_pass(&mut self, kind: super::PassKind, label: crate::Label) {
        if !self.ensure_list() {
            return;
        }
        let list = self.encoding.active_list().unwrap();
        self.pass.kind = kind;
        if let Some(label) = label {
            let (wide_label, size) = self.temp.prepare_marker(label);
            let marker_len = wide_label.len();
            unsafe { list.BeginEvent(0, Some(wide_label.as_ptr().cast()), size) };
            self.current_submission.record_marker(marker_len);
            self.pass.has_label = true;
        }
        self.pass.dirty_root_elements = 0;
        self.pass.dirty_vertex_buffers = 0;
        unsafe {
            list.SetDescriptorHeaps(&[
                Some(self.shared.heap_views.raw.clone()),
                Some(self.shared.sampler_heap.heap().clone()),
            ])
        };
        self.current_submission.record_commands(1);
    }

    unsafe fn end_pass(&mut self) {
        let Some(list) = self.encoding.active_list() else {
            self.pass.reset_reusing_capacity();
            return;
        };
        unsafe { list.SetDescriptorHeaps(&[]) };
        if self.pass.has_label {
            unsafe { list.EndEvent() };
        }
        self.pass.reset_reusing_capacity();
    }

    unsafe fn prepare_vertex_buffers(&mut self) {
        let Some(list) = self.encoding.active_list() else {
            self.pass.dirty_vertex_buffers = 0;
            return;
        };
        while self.pass.dirty_vertex_buffers != 0 {
            let index = self.pass.dirty_vertex_buffers.trailing_zeros();
            self.pass.dirty_vertex_buffers ^= 1 << index;
            unsafe {
                list.IASetVertexBuffers(
                    index,
                    Some(&self.pass.vertex_buffers[index as usize..][..1]),
                );
            }
        }
    }

    unsafe fn prepare_draw(&mut self, first_vertex: i32, first_instance: u32) {
        unsafe {
            self.prepare_vertex_buffers();
        }
        if let Some(root_index) = self
            .pass
            .layout
            .special_constants
            .as_ref()
            .map(|sc| sc.root_index)
        {
            let special_constants = super::SpecialConstants::from_indirect_draw_call_params(
                first_vertex,
                first_instance,
            );
            let needs_update = match self.pass.root_elements[root_index as usize] {
                super::RootElement::SpecialConstants(old_special_constants) => {
                    old_special_constants != special_constants
                }
                _ => true,
            };
            if needs_update {
                self.pass.dirty_root_elements |= 1 << root_index;
                self.pass.root_elements[root_index as usize] =
                    super::RootElement::SpecialConstants(special_constants);
            }
        }
        self.update_root_elements();
    }

    fn prepare_dispatch(&mut self, workgroup_count: [u32; 3]) {
        if let Some(root_index) = self
            .pass
            .layout
            .special_constants
            .as_ref()
            .map(|sc| sc.root_index)
        {
            let special_constants =
                super::SpecialConstants::from_compute_dispatch_params(workgroup_count);
            let needs_update = match self.pass.root_elements[root_index as usize] {
                super::RootElement::SpecialConstants(old_special_constants) => {
                    old_special_constants != special_constants
                }
                _ => true,
            };
            if needs_update {
                self.pass.dirty_root_elements |= 1 << root_index;
                self.pass.root_elements[root_index as usize] =
                    super::RootElement::SpecialConstants(special_constants);
            }
        }
        self.update_root_elements();
    }

    // Note: we have to call this lazily before draw calls. Otherwise, D3D complains
    // about the root parameters being incompatible with root signature.
    fn update_root_elements(&mut self) {
        use super::PassKind as Pk;

        let Some(list) = self.encoding.active_list() else {
            self.pass.dirty_root_elements = 0;
            return;
        };

        self.current_submission
            .record_commands(1 + self.pass.dirty_root_elements.count_ones());
        while self.pass.dirty_root_elements != 0 {
            let index = self.pass.dirty_root_elements.trailing_zeros();
            self.pass.dirty_root_elements ^= 1 << index;

            match self.pass.root_elements[index as usize] {
                super::RootElement::Empty => unreachable!(
                    "Empty root element at index {index} should not have been marked as dirty"
                ),
                super::RootElement::Immediates => {
                    let info = self.pass.layout.immediates_info.as_ref().unwrap();

                    for offset in 0..info.size {
                        let val = self.pass.immediates[offset as usize];
                        match self.pass.kind {
                            Pk::Render => unsafe {
                                list.SetGraphicsRoot32BitConstant(index, val, offset)
                            },
                            Pk::Compute => unsafe {
                                list.SetComputeRoot32BitConstant(index, val, offset)
                            },
                            Pk::Transfer => (),
                        }
                    }
                }
                super::RootElement::SpecialConstants(super::SpecialConstants {
                    first_vertex_or_x,
                    first_instance_or_y,
                    unused_or_z,
                }) => match self.pass.kind {
                    Pk::Render => {
                        unsafe {
                            list.SetGraphicsRoot32BitConstant(index, first_vertex_or_x as u32, 0)
                        };
                        unsafe { list.SetGraphicsRoot32BitConstant(index, first_instance_or_y, 1) };
                    }
                    Pk::Compute => {
                        unsafe {
                            list.SetComputeRoot32BitConstant(index, first_vertex_or_x as u32, 0)
                        };
                        unsafe { list.SetComputeRoot32BitConstant(index, first_instance_or_y, 1) };
                        unsafe { list.SetComputeRoot32BitConstant(index, unused_or_z, 2) };
                    }
                    Pk::Transfer => (),
                },
                super::RootElement::DescriptorTable(descriptor) => match self.pass.kind {
                    Pk::Render => unsafe { list.SetGraphicsRootDescriptorTable(index, descriptor) },
                    Pk::Compute => unsafe { list.SetComputeRootDescriptorTable(index, descriptor) },
                    Pk::Transfer => (),
                },
                super::RootElement::DynamicUniformBuffer { address } => {
                    let address = address.ptr;
                    match self.pass.kind {
                        Pk::Render => unsafe {
                            list.SetGraphicsRootConstantBufferView(index, address)
                        },
                        Pk::Compute => unsafe {
                            list.SetComputeRootConstantBufferView(index, address)
                        },
                        Pk::Transfer => (),
                    }
                }
                super::RootElement::DynamicStorageBufferOffsets { start, end } => {
                    let values = &self.pass.dynamic_storage_buffer_offsets[start..end];

                    for (offset, &value) in values.iter().enumerate() {
                        match self.pass.kind {
                            Pk::Render => unsafe {
                                list.SetGraphicsRoot32BitConstant(index, value, offset as u32)
                            },
                            Pk::Compute => unsafe {
                                list.SetComputeRoot32BitConstant(index, value, offset as u32)
                            },
                            Pk::Transfer => (),
                        }
                    }
                }
                super::RootElement::SamplerHeapDescriptorTable => match self.pass.kind {
                    Pk::Render => unsafe {
                        list.SetGraphicsRootDescriptorTable(
                            index,
                            self.shared.sampler_heap.gpu_descriptor_table(),
                        )
                    },
                    Pk::Compute => unsafe {
                        list.SetComputeRootDescriptorTable(
                            index,
                            self.shared.sampler_heap.gpu_descriptor_table(),
                        )
                    },
                    Pk::Transfer => (),
                },
            }
        }
    }

    fn reset_signature(&mut self, layout: &super::PipelineLayoutShared) {
        if let Some(root_index) = layout.special_constants.as_ref().map(|sc| sc.root_index) {
            self.pass.root_elements[root_index as usize] =
                super::RootElement::SpecialConstants(super::SpecialConstants::default());
        }
        if let Some(root_index) = layout.sampler_heap_root_index {
            self.pass.root_elements[root_index as usize] =
                super::RootElement::SamplerHeapDescriptorTable;
        }
        self.pass.layout = layout.clone();
        self.pass.dirty_root_elements = (1 << layout.total_root_elements) - 1;
    }

    fn write_pass_end_timestamp_if_requested(&mut self) {
        if let Some((query_set_raw, index)) = self.end_of_pass_timer_query.take() {
            use crate::CommandEncoder as _;
            unsafe {
                self.write_timestamp(
                    &crate::dx12::QuerySet {
                        raw: query_set_raw,
                        raw_ty: Direct3D12::D3D12_QUERY_TYPE_TIMESTAMP,
                    },
                    index,
                );
            }
        }
    }

    unsafe fn buf_tex_intermediate<T>(
        &mut self,
        region: crate::BufferTextureCopy,
        tex_fmt: wgt::TextureFormat,
        copy_op: impl FnOnce(&mut Self, &super::Buffer, wgt::BufferSize, crate::BufferTextureCopy) -> T,
    ) -> (T, super::Buffer) {
        let size = {
            let copy_info = region.buffer_layout.get_buffer_texture_copy_info(
                tex_fmt,
                region.texture_base.aspect.map(),
                &region.size.into(),
            );
            copy_info.unwrap().bytes_in_copy
        };

        let size = wgt::BufferSize::new(size).unwrap();

        let buffer = {
            let (resource, allocation) =
                super::suballocation::DeviceAllocationContext::from(&*self)
                    .create_buffer(&crate::BufferDescriptor {
                        label: None,
                        size: size.get(),
                        usage: wgt::BufferUses::COPY_SRC | wgt::BufferUses::COPY_DST,
                        memory_flags: crate::MemoryFlags::empty(),
                    })
                    .expect(concat!(
                        "internal error: ",
                        "failed to allocate intermediate buffer ",
                        "for offset alignment"
                    ));
            super::Buffer {
                resource,
                size: size.get(),
                allocation,
            }
        };

        let mut region = region;
        region.buffer_layout.offset = 0;

        unsafe {
            self.transition_buffers(
                [crate::BufferBarrier {
                    buffer: &buffer,
                    usage: crate::StateTransition {
                        from: wgt::BufferUses::empty(),
                        to: wgt::BufferUses::COPY_DST,
                    },
                }]
                .into_iter(),
            )
        };

        let t = copy_op(self, &buffer, size, region);

        unsafe {
            self.transition_buffers(
                [crate::BufferBarrier {
                    buffer: &buffer,
                    usage: crate::StateTransition {
                        from: wgt::BufferUses::COPY_DST,
                        to: wgt::BufferUses::COPY_SRC,
                    },
                }]
                .into_iter(),
            )
        };

        (t, buffer)
    }

    /// Resets or recreates the encoder's `ID3D12CommandAllocator`.
    ///
    /// Separated from `crate::CommandEncoder::reset_all` so unit tests can inject
    /// `CreateCommandAllocator` failures and verify the fallback path.
    ///
    /// # Safety
    ///
    /// Caller must satisfy `crate::CommandEncoder::reset_all`'s contract: this
    /// encoder must be in the closed state, the GPU must have finished executing
    /// every command list recorded against `self.allocator`, and `command_buffers`
    /// must yield all extant `CommandBuffer`s produced by this encoder.
    /// Clears all transient per-frame scratch buffers (dropping any GPU handles held in
    /// `pass`) and applies 4x/2x hysteresis around their steady-frame capacity floors.
    fn trim_steady_scratch(&mut self, peaks: ScratchPeaks) {
        self.pass.reset_reusing_capacity();
        clear_vec_with_hysteresis(
            &mut self.temp.barriers,
            peaks.barriers,
            TEMP_BARRIER_RETAIN_CAPACITY,
        );
        clear_vec_with_hysteresis(
            &mut self.temp.marker,
            peaks.marker,
            TEMP_MARKER_RETAIN_CAPACITY,
        );
        clear_string_with_hysteresis(
            &mut self.temp.label,
            peaks.label,
            TEMP_LABEL_RETAIN_CAPACITY,
        );
        clear_vec_with_hysteresis(
            &mut self.pass.dynamic_storage_buffer_offsets,
            peaks.dynamic_offsets,
            PASS_DYNAMIC_OFFSETS_RETAIN_CAPACITY,
        );
    }

    /// Cold-path trim invoked after allocator cooldown recreation or `CreateCommandAllocator`
    /// OOM fallback to release scratch allocations back to the OS.
    fn shrink_oversized_scratch(&mut self) {
        self.temp.clear();
        self.temp.barriers.shrink_to_fit();
        self.temp.marker.shrink_to_fit();
        self.temp.label.shrink_to_fit();
        self.pass.clear();
        if self.intermediate_copy_bufs.capacity() > INTERMEDIATE_BUF_RETAIN_CAPACITY {
            self.intermediate_copy_bufs.shrink_to_fit();
        }
        if self.temp_rtv_handles.capacity() > TEMP_RTV_RETAIN_CAPACITY {
            self.temp_rtv_handles.shrink_to_fit();
        }
        self.free_barrier_batches.clear();
        self.free_barrier_batches.shrink_to_fit();
    }

    unsafe fn reset_all_with<I, F>(&mut self, command_buffers: I, create_allocator: F)
    where
        I: Iterator<Item = super::CommandBuffer>,
        F: FnOnce(
            &Direct3D12::ID3D12Device,
        ) -> windows::core::Result<Direct3D12::ID3D12CommandAllocator>,
    {
        debug_assert!(matches!(self.encoding, EncodingState::Idle));
        let submission = mem::take(&mut self.current_submission);
        self.end_of_pass_timer_query = None;
        // Drop our extra `Arc` reference to any deferred-open list (closing if unsubmitted)
        // before resetting or replacing `self.allocator`.
        self.close_deferred_open();

        // Rune: never reset, drop, or recreate a command allocator (or release its
        // intermediate copy buffers) on a removed device; no new commands will ever be
        // recorded on it, and a timed-out drain on a removed device could still have the
        // driver unwinding a list recorded in this allocator.
        if self.shared.drain.is_removed() {
            for cmd_buf in command_buffers {
                self.recycle_command_buffer(cmd_buf, true);
            }
            return;
        }

        match self.allocator_trim.step(AllocatorTrimEvent::Reset(submission)) {
            AllocatorTrimEffect::ResetInPlace | AllocatorTrimEffect::None => {
                let intermediate_used = self.intermediate_copy_bufs.len();
                self.free_intermediate_copy_bufs_from(0);
                clear_vec_with_hysteresis(
                    &mut self.intermediate_copy_bufs,
                    intermediate_used,
                    INTERMEDIATE_BUF_RETAIN_CAPACITY,
                );
                let rtv_used = self.temp_rtv_handles.len();
                self.free_temp_rtv_handles();
                clear_vec_with_hysteresis(
                    &mut self.temp_rtv_handles,
                    rtv_used,
                    TEMP_RTV_RETAIN_CAPACITY,
                );
                for cmd_buf in command_buffers {
                    self.recycle_command_buffer(cmd_buf, false);
                }
                // Trim all pooled barrier batches once per submission using each batch's
                // recorded per-submission peak (so batches returned mid-recording from
                // `materialize_list` keep warm steady-state capacity).
                for batch in &mut self.free_barrier_batches {
                    batch.trim_after_submission();
                }
                self.trim_steady_scratch(submission.scratch);
                // SAFETY: caller guarantees this encoder is closed and all command lists
                // recorded against `self.allocator` have completed GPU execution.
                if let Err(e) = unsafe { self.allocator.Reset() } {
                    log::error!("ID3D12CommandAllocator::Reset() failed with {e}");
                }
            }
            AllocatorTrimEffect::RecreateAllocator => match create_allocator(&self.device) {
                Ok(new_allocator) => {
                    if let Some(ref label) = self.allocator_label {
                        let _ = new_allocator.set_name(label);
                    }
                    self.free_intermediate_copy_bufs_from(0);
                    self.free_temp_rtv_handles();
                    // Drop all encoder-owned command-list references bound to the old
                    // allocator BEFORE replacing `self.allocator` (`Queue::submit` clears
                    // its temporary cloned refs in `temp_lists` right after
                    // `ExecuteCommandLists` returns).
                    for cmd_buf in command_buffers {
                        drop(cmd_buf);
                    }
                    self.free_lists.clear();
                    self.free_lists.shrink_to_fit();
                    self.shrink_oversized_scratch();
                    self.allocator = new_allocator;
                    self.allocator_trim.step(AllocatorTrimEvent::Recreated);
                }
                Err(e) => {
                    let is_device_removed = matches!(
                        e.code(),
                        Dxgi::DXGI_ERROR_DEVICE_REMOVED | Dxgi::DXGI_ERROR_DEVICE_RESET
                    ) || {
                        // SAFETY: `self.device` is a live `ID3D12Device` interface pointer.
                        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
                    };
                    if is_device_removed {
                        self.shared.drain.mark_removed();
                        for cmd_buf in command_buffers {
                            self.recycle_command_buffer(cmd_buf, true);
                        }
                        self.allocator_trim.step(AllocatorTrimEvent::RecreateFailed);
                        return;
                    }
                    log::warn!(
                        "ID3D12Device::CreateCommandAllocator() failed during trim, falling back to Reset(): {e}"
                    );
                    self.free_intermediate_copy_bufs_from(0);
                    self.free_temp_rtv_handles();
                    // Drop unused encoder-owned pooled lists from the prior spike, reclaim
                    // oversized scratch capacity under OOM pressure, and keep only the
                    // command lists returned from this submission.
                    self.free_lists.clear();
                    for cmd_buf in command_buffers {
                        self.recycle_command_buffer(cmd_buf, false);
                    }
                    self.shrink_oversized_scratch();
                    self.allocator_trim.step(AllocatorTrimEvent::RecreateFailed);
                    // SAFETY: caller guarantees this encoder is closed and all command lists
                    // recorded against `self.allocator` have completed GPU execution.
                    if let Err(reset_err) = unsafe { self.allocator.Reset() } {
                        log::error!("ID3D12CommandAllocator::Reset() failed with {reset_err}");
                    }
                }
            },
        }
    }
}

impl crate::CommandEncoder for super::CommandEncoder {
    type A = super::Api;

    unsafe fn begin_encoding(&mut self, label: crate::Label) -> Result<(), crate::DeviceError> {
        debug_assert!(matches!(self.encoding, EncodingState::Idle));
        // Ensure clean state even if the last encoding did not complete normally.
        self.temp.clear();
        self.pass.reset_reusing_capacity();
        self.end_of_pass_timer_query = None;

        // Rune: delay `ID3D12GraphicsCommandList::Reset` / `CreateCommandList` until the first
        // non-barrier GPU command so empty passes never pay NVIDIA's 192 KiB per-`Reset` commit.
        let has_label = if let Some(label) = label {
            self.temp.label.push_str(label);
            true
        } else {
            false
        };
        self.encoding = EncodingState::Lazy { has_label };
        Ok(())
    }
    unsafe fn discard_encoding(&mut self) {
        self.temp.clear();
        self.pass.reset_reusing_capacity();
        self.end_of_pass_timer_query = None;
        match mem::replace(&mut self.encoding, EncodingState::Idle) {
            EncodingState::Idle | EncodingState::Lazy { .. } | EncodingState::Failed(_) => {}
            EncodingState::BarriersOnly { batch, .. } => {
                self.recycle_barrier_batch(batch);
            }
            EncodingState::Active {
                raw,
                list2,
                intermediate_buf_start,
            } => {
                if unsafe { raw.Close() }.is_ok() {
                    self.free_lists.push((raw, list2));
                }
                self.free_intermediate_copy_bufs_from(intermediate_buf_start);
            }
        }
    }
    unsafe fn end_encoding(&mut self) -> Result<super::CommandBuffer, crate::DeviceError> {
        self.temp.clear();
        self.end_of_pass_timer_query = None;
        match mem::replace(&mut self.encoding, EncodingState::Idle) {
            EncodingState::Idle => unreachable!("CommandEncoder is not encoding"),
            EncodingState::Lazy { .. } => Ok(super::CommandBuffer {
                inner: super::CommandBufferInner::Empty,
            }),
            EncodingState::BarriersOnly { batch, .. } => Ok(super::CommandBuffer {
                inner: super::CommandBufferInner::BarriersOnly(batch),
            }),
            EncodingState::Active { raw, list2, .. } => {
                debug_assert!(self.deferred_open.is_none());
                let shared = Arc::new(Mutex::new(ListState::Open { raw, list2 }));
                self.deferred_open = Some(Arc::clone(&shared));
                Ok(super::CommandBuffer {
                    inner: super::CommandBufferInner::List(shared),
                })
            }
            EncodingState::Failed(err) => Err(err),
        }
    }
    unsafe fn reset_all<I: Iterator<Item = super::CommandBuffer>>(&mut self, command_buffers: I) {
        let create = |device: &Direct3D12::ID3D12Device| {
            // SAFETY: `device` is a live `ID3D12Device` and `DIRECT` matches the
            // allocator type created in `Device::create_command_encoder`.
            unsafe { device.CreateCommandAllocator(Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT) }
        };
        // SAFETY: caller satisfies `CommandEncoder::reset_all`'s safety contract.
        unsafe { self.reset_all_with(command_buffers, create) };
    }

    unsafe fn transition_buffers<'a, T>(&mut self, barriers: T)
    where
        T: Iterator<Item = crate::BufferBarrier<'a, super::Buffer>>,
    {
        self.temp.barriers.clear();

        for barrier in barriers {
            let s0 = conv::map_buffer_usage_to_state(barrier.usage.from);
            let s1 = conv::map_buffer_usage_to_state(barrier.usage.to);
            if s0 != s1 {
                let raw = Direct3D12::D3D12_RESOURCE_BARRIER {
                    Type: Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: Direct3D12::D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: Direct3D12::D3D12_RESOURCE_BARRIER_0 {
                        Transition: mem::ManuallyDrop::new(
                            Direct3D12::D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: unsafe {
                                    borrow_interface_temporarily(&barrier.buffer.resource)
                                },
                                Subresource: Direct3D12::D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                StateBefore: s0,
                                StateAfter: s1,
                            },
                        ),
                    },
                };
                self.temp.barriers.push(raw);
            } else if barrier.usage.from == wgt::BufferUses::STORAGE_READ_WRITE
                || barrier.usage.from == wgt::BufferUses::ACCELERATION_STRUCTURE_QUERY
            {
                let raw = Direct3D12::D3D12_RESOURCE_BARRIER {
                    Type: Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: Direct3D12::D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: Direct3D12::D3D12_RESOURCE_BARRIER_0 {
                        UAV: mem::ManuallyDrop::new(Direct3D12::D3D12_RESOURCE_UAV_BARRIER {
                            pResource: unsafe {
                                borrow_interface_temporarily(&barrier.buffer.resource)
                            },
                        }),
                    },
                };
                self.temp.barriers.push(raw);
            }
        }

        self.record_temp_barriers();
    }

    unsafe fn transition_textures<'a, T>(&mut self, barriers: T)
    where
        T: Iterator<Item = crate::TextureBarrier<'a, super::Texture>>,
    {
        self.temp.barriers.clear();

        for barrier in barriers {
            let s0 = conv::map_texture_usage_to_state(barrier.usage.from);
            let s1 = conv::map_texture_usage_to_state(barrier.usage.to);
            if s0 != s1 {
                let mut raw = Direct3D12::D3D12_RESOURCE_BARRIER {
                    Type: Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: Direct3D12::D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: Direct3D12::D3D12_RESOURCE_BARRIER_0 {
                        Transition: mem::ManuallyDrop::new(
                            Direct3D12::D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: unsafe {
                                    borrow_interface_temporarily(&barrier.texture.resource)
                                },
                                Subresource: Direct3D12::D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                StateBefore: s0,
                                StateAfter: s1,
                            },
                        ),
                    },
                };

                let tex_mip_level_count = barrier.texture.mip_level_count;
                let tex_array_layer_count = barrier.texture.array_layer_count();

                if barrier.range.is_full_resource(
                    barrier.texture.format,
                    tex_mip_level_count,
                    tex_array_layer_count,
                ) {
                    // Only one barrier if it affects the whole image.
                    self.temp.barriers.push(raw);
                } else {
                    // Selected texture aspect is relevant if the texture format has both depth _and_ stencil aspects.
                    let planes = if barrier.texture.format.is_combined_depth_stencil_format() {
                        match barrier.range.aspect {
                            wgt::TextureAspect::All => 0..2,
                            wgt::TextureAspect::DepthOnly => 0..1,
                            wgt::TextureAspect::StencilOnly => 1..2,
                            _ => unreachable!(),
                        }
                    } else if let Some(planes) = barrier.texture.format.planes() {
                        match barrier.range.aspect {
                            wgt::TextureAspect::All => 0..planes,
                            wgt::TextureAspect::Plane0 => 0..1,
                            wgt::TextureAspect::Plane1 => 1..2,
                            wgt::TextureAspect::Plane2 => 2..3,
                            _ => unreachable!(),
                        }
                    } else {
                        match barrier.texture.format {
                            wgt::TextureFormat::Stencil8 => 1..2,
                            wgt::TextureFormat::Depth24Plus => 0..2, // TODO: investigate why tests fail if we set this to 0..1
                            _ => 0..1,
                        }
                    };

                    for mip_level in barrier.range.mip_range(tex_mip_level_count) {
                        for array_layer in barrier.range.layer_range(tex_array_layer_count) {
                            for plane in planes.clone() {
                                unsafe { &mut *raw.Anonymous.Transition }.Subresource = barrier
                                    .texture
                                    .calc_subresource(mip_level, array_layer, plane);
                                self.temp.barriers.push(raw.clone());
                            }
                        }
                    }
                }
            } else if barrier.usage.from == wgt::TextureUses::STORAGE_READ_WRITE {
                let raw = Direct3D12::D3D12_RESOURCE_BARRIER {
                    Type: Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: Direct3D12::D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: Direct3D12::D3D12_RESOURCE_BARRIER_0 {
                        UAV: mem::ManuallyDrop::new(Direct3D12::D3D12_RESOURCE_UAV_BARRIER {
                            pResource: unsafe {
                                borrow_interface_temporarily(&barrier.texture.resource)
                            },
                        }),
                    },
                };
                self.temp.barriers.push(raw);
            }
        }

        self.record_temp_barriers();
    }

    unsafe fn clear_buffer(&mut self, buffer: &super::Buffer, range: crate::MemoryRange) {
        if range.start >= range.end {
            return;
        }
        if !self.ensure_list() {
            return;
        }
        let list = self.encoding.active_list().unwrap();
        let mut offset = range.start;
        let mut copies = 0u32;
        while offset < range.end {
            let size = super::ZERO_BUFFER_SIZE.min(range.end - offset);
            unsafe {
                list.CopyBufferRegion(&buffer.resource, offset, &self.shared.zero_buffer, 0, size)
            };
            offset += size;
            copies = copies.saturating_add(1);
        }
        self.current_submission.record_commands(copies);
    }

    unsafe fn copy_buffer_to_buffer<T>(
        &mut self,
        src: &super::Buffer,
        dst: &super::Buffer,
        regions: T,
    ) where
        T: Iterator<Item = crate::BufferCopy>,
    {
        let mut copies = 0u32;
        for r in regions {
            if !self.ensure_list() {
                return;
            }
            let list = self.encoding.active_list().unwrap();
            unsafe {
                list.CopyBufferRegion(
                    &dst.resource,
                    r.dst_offset,
                    &src.resource,
                    r.src_offset,
                    r.size.get(),
                )
            };
            copies = copies.saturating_add(1);
        }
        if copies > 0 {
            self.current_submission.record_commands(copies);
        }
    }

    unsafe fn copy_texture_to_texture<T>(
        &mut self,
        src: &super::Texture,
        _src_usage: wgt::TextureUses,
        dst: &super::Texture,
        regions: T,
    ) where
        T: Iterator<Item = crate::TextureCopy>,
    {
        let mut staged_subrects = dst.take_copy_subrects();
        let mut copies = 0u32;

        for r in regions {
            if !self.ensure_list() {
                return;
            }
            let list = self.encoding.active_list().unwrap();
            let src_location = Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { borrow_interface_temporarily(&src.resource) },
                Type: Direct3D12::D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: src.calc_subresource_for_copy(&r.src_base),
                },
            };
            let dst_location = Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                Type: Direct3D12::D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: dst.calc_subresource_for_copy(&r.dst_base),
                },
            };

            let use_subrects = !staged_subrects.is_empty()
                && r.src_base.mip_level == 0
                && r.dst_base.mip_level == 0
                && r.src_base.array_layer == 0
                && r.dst_base.array_layer == 0
                && r.src_base.origin == wgt::Origin3d::ZERO
                && r.dst_base.origin == wgt::Origin3d::ZERO
                && r.src_base.aspect == r.dst_base.aspect
                && r.size.depth == 1
                && r.size.width == dst.size.width
                && r.size.height == dst.size.height
                && r.size.width == src.size.width
                && r.size.height == src.size.height
                && src.format.block_dimensions() == (1, 1)
                && dst.format.block_dimensions() == (1, 1)
                && staged_subrects.iter().all(|&[x, y, w, h]| {
                    w > 0
                        && h > 0
                        && x.checked_add(w).is_some_and(|x1| x1 <= r.size.width)
                        && y.checked_add(h).is_some_and(|y1| y1 <= r.size.height)
                });

            if use_subrects {
                for &[x, y, w, h] in &staged_subrects {
                    let origin = wgt::Origin3d { x, y, z: 0 };
                    let extent = crate::CopyExtent {
                        width: w,
                        height: h,
                        depth: 1,
                    };
                    let src_box = make_box(&origin, &extent);

                    unsafe {
                        list.CopyTextureRegion(
                            &dst_location,
                            x,
                            y,
                            0,
                            &src_location,
                            Some(&src_box),
                        )
                    };
                    copies = copies.saturating_add(1);
                }
                staged_subrects.clear();
            } else {
                staged_subrects.clear();
                let src_box = make_box(&r.src_base.origin, &r.size);

                unsafe {
                    list.CopyTextureRegion(
                        &dst_location,
                        r.dst_base.origin.x,
                        r.dst_base.origin.y,
                        r.dst_base.origin.z,
                        &src_location,
                        Some(&src_box),
                    )
                };
                copies = copies.saturating_add(1);
            }
        }
        if copies > 0 {
            self.current_submission.record_commands(copies);
        }
    }

    unsafe fn copy_buffer_to_texture<T>(
        &mut self,
        src: &super::Buffer,
        dst: &super::Texture,
        regions: T,
    ) where
        T: Iterator<Item = crate::BufferTextureCopy>,
    {
        let offset_alignment = self.shared.private_caps.texture_data_placement_alignment();
        let mut copies = 0u32;

        for naive_copy_region in regions {
            if !self.ensure_list() {
                return;
            }
            let is_offset_aligned = naive_copy_region.buffer_layout.offset % offset_alignment == 0;
            let (final_copy_region, src) = if is_offset_aligned {
                (naive_copy_region, src)
            } else {
                let (intermediate_to_dst_region, intermediate_buf) = unsafe {
                    let src_offset = naive_copy_region.buffer_layout.offset;
                    self.buf_tex_intermediate(
                        naive_copy_region,
                        dst.format,
                        |this, buf, size, intermediate_to_dst_region| {
                            let layout = crate::BufferCopy {
                                src_offset,
                                dst_offset: 0,
                                size,
                            };
                            this.copy_buffer_to_buffer(src, buf, [layout].into_iter());
                            intermediate_to_dst_region
                        },
                    )
                };
                self.intermediate_copy_bufs.push(intermediate_buf);
                let intermediate_buf = self.intermediate_copy_bufs.last().unwrap();
                (intermediate_to_dst_region, intermediate_buf)
            };

            let list = self.encoding.active_list().unwrap();

            let src_location = Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { borrow_interface_temporarily(&src.resource) },
                Type: Direct3D12::D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: final_copy_region.to_subresource_footprint(dst.format),
                },
            };
            let dst_location = Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                Type: Direct3D12::D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: dst
                        .calc_subresource_for_copy(&final_copy_region.texture_base),
                },
            };

            let src_box = make_box(&wgt::Origin3d::ZERO, &final_copy_region.size);
            unsafe {
                list.CopyTextureRegion(
                    &dst_location,
                    final_copy_region.texture_base.origin.x,
                    final_copy_region.texture_base.origin.y,
                    final_copy_region.texture_base.origin.z,
                    &src_location,
                    Some(&src_box),
                )
            };
            copies = copies.saturating_add(1);
        }
        self.current_submission.record_commands(copies);
    }

    unsafe fn copy_texture_to_buffer<T>(
        &mut self,
        src: &super::Texture,
        _src_usage: wgt::TextureUses,
        dst: &super::Buffer,
        regions: T,
    ) where
        T: Iterator<Item = crate::BufferTextureCopy>,
    {
        let copy_aligned = |this: &mut Self,
                            src: &super::Texture,
                            dst: &super::Buffer,
                            r: crate::BufferTextureCopy| {
            let list = this.encoding.active_list().unwrap();

            let src_location = Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { borrow_interface_temporarily(&src.resource) },
                Type: Direct3D12::D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: src.calc_subresource_for_copy(&r.texture_base),
                },
            };
            let dst_location = Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                Type: Direct3D12::D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: r.to_subresource_footprint(src.format),
                },
            };

            let src_box = make_box(&r.texture_base.origin, &r.size);
            unsafe {
                list.CopyTextureRegion(&dst_location, 0, 0, 0, &src_location, Some(&src_box))
            };
            this.current_submission.record_commands(1);
        };

        let offset_alignment = self.shared.private_caps.texture_data_placement_alignment();

        for r in regions {
            if !self.ensure_list() {
                return;
            }
            let is_offset_aligned = r.buffer_layout.offset % offset_alignment == 0;
            if is_offset_aligned {
                copy_aligned(self, src, dst, r)
            } else {
                let orig_offset = r.buffer_layout.offset;
                let (intermediate_to_dst_region, src) = unsafe {
                    self.buf_tex_intermediate(
                        r,
                        src.format,
                        |this, buf, size, intermediate_region| {
                            copy_aligned(this, src, buf, intermediate_region);
                            crate::BufferCopy {
                                src_offset: 0,
                                dst_offset: orig_offset,
                                size,
                            }
                        },
                    )
                };

                unsafe {
                    self.copy_buffer_to_buffer(&src, dst, [intermediate_to_dst_region].into_iter());
                }

                self.intermediate_copy_bufs.push(src);
            };
        }
    }

    unsafe fn begin_query(&mut self, set: &super::QuerySet, index: u32) {
        if !self.ensure_list() {
            return;
        }
        unsafe {
            self.encoding
                .active_list()
                .unwrap()
                .BeginQuery(&set.raw, set.raw_ty, index)
        };
    }
    unsafe fn end_query(&mut self, set: &super::QuerySet, index: u32) {
        if !self.ensure_list() {
            return;
        }
        unsafe {
            self.encoding
                .active_list()
                .unwrap()
                .EndQuery(&set.raw, set.raw_ty, index)
        };
    }
    unsafe fn write_timestamp(&mut self, set: &super::QuerySet, index: u32) {
        if !self.ensure_list() {
            return;
        }
        unsafe {
            self.encoding.active_list().unwrap().EndQuery(
                &set.raw,
                Direct3D12::D3D12_QUERY_TYPE_TIMESTAMP,
                index,
            )
        };
    }
    unsafe fn read_acceleration_structure_compact_size(
        &mut self,
        acceleration_structure: &super::AccelerationStructure,
        buf: &super::Buffer,
    ) {
        if !self.ensure_list() {
            return;
        }
        let list = self
            .encoding
            .active_list()
            .unwrap()
            .cast::<Direct3D12::ID3D12GraphicsCommandList4>()
            .unwrap();
        unsafe {
            list.EmitRaytracingAccelerationStructurePostbuildInfo(
                &Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: buf.resource.GetGPUVirtualAddress(),
                    InfoType: Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                },
                &[
                    acceleration_structure.resource.GetGPUVirtualAddress()
                ],
            )
        }
    }
    unsafe fn reset_queries(&mut self, _set: &super::QuerySet, _range: Range<u32>) {
        // nothing to do here
    }
    unsafe fn copy_query_results(
        &mut self,
        set: &super::QuerySet,
        range: Range<u32>,
        buffer: &super::Buffer,
        offset: wgt::BufferAddress,
        _stride: wgt::BufferSize,
    ) {
        if !self.ensure_list() {
            return;
        }
        unsafe {
            self.encoding.active_list().unwrap().ResolveQueryData(
                &set.raw,
                set.raw_ty,
                range.start,
                range.end - range.start,
                &buffer.resource,
                offset,
            )
        };
    }

    // render

    unsafe fn begin_render_pass(
        &mut self,
        desc: &crate::RenderPassDescriptor<super::QuerySet, super::TextureView>,
    ) -> Result<(), crate::DeviceError> {
        unsafe { self.begin_pass(super::PassKind::Render, desc.label) };
        if let EncodingState::Failed(ref err) = self.encoding {
            return Err(err.clone());
        }

        // Start timestamp if any (before all other commands but after debug marker)
        if let Some(timestamp_writes) = desc.timestamp_writes.as_ref() {
            if let Some(index) = timestamp_writes.beginning_of_pass_write_index {
                unsafe {
                    self.write_timestamp(timestamp_writes.query_set, index);
                }
            }
        }

        let mut color_views =
            [Direct3D12::D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 }; crate::MAX_COLOR_ATTACHMENTS];
        let mut rtv_pool = self.rtv_pool.lock();
        for (rtv, cat) in color_views.iter_mut().zip(desc.color_attachments.iter()) {
            if let Some(cat) = cat.as_ref() {
                if cat.target.view.dimension == wgt::TextureViewDimension::D3 {
                    let desc = Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC {
                        Format: cat.target.view.raw_format,
                        ViewDimension: Direct3D12::D3D12_RTV_DIMENSION_TEXTURE3D,
                        Anonymous: Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC_0 {
                            Texture3D: Direct3D12::D3D12_TEX3D_RTV {
                                MipSlice: cat.target.view.mip_slice,
                                FirstWSlice: cat.depth_slice.unwrap(),
                                WSize: 1,
                            },
                        },
                    };
                    let handle = rtv_pool.alloc_handle()?;
                    unsafe {
                        self.device.CreateRenderTargetView(
                            &cat.target.view.texture,
                            Some(&desc),
                            handle.raw,
                        )
                    };
                    *rtv = handle.raw;
                    self.temp_rtv_handles.push(handle);
                } else {
                    *rtv = cat.target.view.handle_rtv.unwrap().raw;
                }
            } else {
                *rtv = self.null_rtv_handle.raw;
            }
        }
        drop(rtv_pool);

        if let Some(timestamp_writes) = desc.timestamp_writes.as_ref() {
            self.end_of_pass_timer_query = timestamp_writes
                .end_of_pass_write_index
                .map(|index| (timestamp_writes.query_set.raw.clone(), index));
        }

        let ds_view = desc.depth_stencil_attachment.as_ref().map(|ds| {
            if ds.target.usage == wgt::TextureUses::DEPTH_STENCIL_WRITE {
                ds.target.view.handle_dsv_rw.as_ref().unwrap().raw
            } else {
                ds.target.view.handle_dsv_ro.as_ref().unwrap().raw
            }
        });

        let list = self.encoding.active_list().unwrap();
        unsafe {
            list.OMSetRenderTargets(
                desc.color_attachments.len() as u32,
                Some(color_views.as_ptr()),
                false,
                ds_view.as_ref().map(core::ptr::from_ref),
            )
        };

        self.pass.resolves.clear();
        for (rtv, cat) in color_views.iter().zip(desc.color_attachments.iter()) {
            if let Some(cat) = cat.as_ref() {
                if cat.ops.contains(crate::AttachmentOps::LOAD_CLEAR) {
                    let value = [
                        cat.clear_value.r as f32,
                        cat.clear_value.g as f32,
                        cat.clear_value.b as f32,
                        cat.clear_value.a as f32,
                    ];
                    unsafe { list.ClearRenderTargetView(*rtv, &value, None) };
                }
                if let Some(ref target) = cat.resolve_target {
                    self.pass.resolves.push(super::PassResolve {
                        src: (
                            cat.target.view.texture.clone(),
                            cat.target.view.subresource_index,
                        ),
                        dst: (target.view.texture.clone(), target.view.subresource_index),
                        format: target.view.raw_format,
                    });
                }
            }
        }

        if let Some(ref ds) = desc.depth_stencil_attachment {
            let mut flags = Direct3D12::D3D12_CLEAR_FLAGS::default();
            let aspects = ds.target.view.aspects;
            if ds.depth_ops.contains(crate::AttachmentOps::LOAD_CLEAR)
                && aspects.contains(crate::FormatAspects::DEPTH)
            {
                flags |= Direct3D12::D3D12_CLEAR_FLAG_DEPTH;
            }
            if ds.stencil_ops.contains(crate::AttachmentOps::LOAD_CLEAR)
                && aspects.contains(crate::FormatAspects::STENCIL)
            {
                flags |= Direct3D12::D3D12_CLEAR_FLAG_STENCIL;
            }

            if let Some(ds_view) = ds_view {
                if flags != Direct3D12::D3D12_CLEAR_FLAGS::default() {
                    unsafe {
                        list.ClearDepthStencilView(
                            ds_view,
                            flags,
                            ds.clear_value.0,
                            ds.clear_value.1 as u8,
                            None,
                        )
                    }
                }
            }
        }

        if let Some(multiview_mask) = desc.multiview_mask {
            unsafe {
                list.cast::<Direct3D12::ID3D12GraphicsCommandList2>()
                    .unwrap()
                    .SetViewInstanceMask(multiview_mask.get());
            }
        }

        let raw_vp = Direct3D12::D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: desc.extent.width as f32,
            Height: desc.extent.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let raw_rect = Foundation::RECT {
            left: 0,
            top: 0,
            right: desc.extent.width as i32,
            bottom: desc.extent.height as i32,
        };
        unsafe { list.RSSetViewports(core::slice::from_ref(&raw_vp)) };
        unsafe { list.RSSetScissorRects(core::slice::from_ref(&raw_rect)) };

        Ok(())
    }

    unsafe fn end_render_pass(&mut self) {
        if !self.pass.resolves.is_empty() {
            let Some(list) = self.encoding.active_list() else {
                self.pass.reset_reusing_capacity();
                return;
            };
            self.temp.barriers.clear();

            // All the targets are expected to be in `COLOR_TARGET` state,
            // but D3D12 has special source/destination states for the resolves.
            for resolve in self.pass.resolves.iter() {
                let barrier = Direct3D12::D3D12_RESOURCE_BARRIER {
                    Type: Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: Direct3D12::D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: Direct3D12::D3D12_RESOURCE_BARRIER_0 {
                        // Note: this assumes `D3D12_RESOURCE_STATE_RENDER_TARGET`.
                        // If it's not the case, we can include the `TextureUses` in `PassResolve`.
                        Transition: mem::ManuallyDrop::new(
                            Direct3D12::D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: unsafe { borrow_interface_temporarily(&resolve.src.0) },
                                Subresource: resolve.src.1,
                                StateBefore: Direct3D12::D3D12_RESOURCE_STATE_RENDER_TARGET,
                                StateAfter: Direct3D12::D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
                            },
                        ),
                    },
                };
                self.temp.barriers.push(barrier);
                let barrier = Direct3D12::D3D12_RESOURCE_BARRIER {
                    Type: Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: Direct3D12::D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: Direct3D12::D3D12_RESOURCE_BARRIER_0 {
                        // Note: this assumes `D3D12_RESOURCE_STATE_RENDER_TARGET`.
                        // If it's not the case, we can include the `TextureUses` in `PassResolve`.
                        Transition: mem::ManuallyDrop::new(
                            Direct3D12::D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: unsafe { borrow_interface_temporarily(&resolve.dst.0) },
                                Subresource: resolve.dst.1,
                                StateBefore: Direct3D12::D3D12_RESOURCE_STATE_RENDER_TARGET,
                                StateAfter: Direct3D12::D3D12_RESOURCE_STATE_RESOLVE_DEST,
                            },
                        ),
                    },
                };
                self.temp.barriers.push(barrier);
            }

            if !self.temp.barriers.is_empty() {
                profiling::scope!("ID3D12GraphicsCommandList::ResourceBarrier");
                unsafe { list.ResourceBarrier(&self.temp.barriers) };
            }

            for resolve in self.pass.resolves.iter() {
                profiling::scope!("ID3D12GraphicsCommandList::ResolveSubresource");
                unsafe {
                    list.ResolveSubresource(
                        &resolve.dst.0,
                        resolve.dst.1,
                        &resolve.src.0,
                        resolve.src.1,
                        resolve.format,
                    )
                };
            }

            // Flip all the barriers to reverse, back into `COLOR_TARGET`.
            for barrier in self.temp.barriers.iter_mut() {
                let transition = unsafe { &mut *barrier.Anonymous.Transition };
                mem::swap(&mut transition.StateBefore, &mut transition.StateAfter);
            }
            if !self.temp.barriers.is_empty() {
                self.current_submission
                    .record_barriers(self.temp.barriers.len());
                profiling::scope!("ID3D12GraphicsCommandList::ResourceBarrier");
                unsafe { list.ResourceBarrier(&self.temp.barriers) };
                self.temp.barriers.clear();
            }
        }

        self.write_pass_end_timestamp_if_requested();

        unsafe { self.end_pass() };
    }

    unsafe fn set_bind_group(
        &mut self,
        layout: &super::PipelineLayout,
        index: u32,
        group: &super::BindGroup,
        dynamic_offsets: &[wgt::DynamicOffset],
    ) {
        let info = layout.bind_group_infos[index as usize].as_ref().unwrap();
        let mut root_index = info.base_root_index as usize;

        // Bind CBV/SRC/UAV descriptor tables
        if info.tables.contains(super::TableTypes::SRV_CBV_UAV) {
            self.pass.root_elements[root_index] =
                super::RootElement::DescriptorTable(group.handle_views.unwrap().gpu);
            root_index += 1;
        }

        let mut offsets_index = 0;
        if let Some(dynamic_storage_buffer_offsets) = info.dynamic_storage_buffer_offsets.as_ref() {
            let root_index = dynamic_storage_buffer_offsets.root_index;
            let range = &dynamic_storage_buffer_offsets.range;

            if range.end > self.pass.dynamic_storage_buffer_offsets.len() {
                self.pass
                    .dynamic_storage_buffer_offsets
                    .resize(range.end, 0);
            }
            self.current_submission
                .record_dynamic_offsets(self.pass.dynamic_storage_buffer_offsets.len());

            offsets_index += range.start;

            self.pass.root_elements[root_index as usize] =
                super::RootElement::DynamicStorageBufferOffsets {
                    start: range.start,
                    end: range.end,
                };

            if self.pass.layout.signature == layout.shared.signature {
                self.pass.dirty_root_elements |= 1 << root_index;
            } else {
                // D3D12 requires full reset on signature change
                // but we don't reset it here since it will be reset below
            };
        }

        // Bind root descriptors for dynamic uniform buffers
        // or set root constants for offsets of dynamic storage buffers
        for (&dynamic_buffer, &offset) in group.dynamic_buffers.iter().zip(dynamic_offsets) {
            match dynamic_buffer {
                super::DynamicBuffer::Uniform(gpu_base) => {
                    self.pass.root_elements[root_index] =
                        super::RootElement::DynamicUniformBuffer {
                            address: Direct3D12::D3D12_GPU_DESCRIPTOR_HANDLE {
                                ptr: gpu_base.ptr + offset as u64,
                            },
                        };
                    root_index += 1;
                }
                super::DynamicBuffer::Storage => {
                    self.pass.dynamic_storage_buffer_offsets[offsets_index] = offset;
                    offsets_index += 1;
                }
            }
        }

        if self.pass.layout.signature == layout.shared.signature {
            self.pass.dirty_root_elements |= (1 << root_index) - (1 << info.base_root_index);
        } else {
            // D3D12 requires full reset on signature change
            self.reset_signature(&layout.shared);
        };
    }
    unsafe fn set_immediates(
        &mut self,
        layout: &super::PipelineLayout,
        offset_bytes: u32,
        data: &[u32],
    ) {
        let offset_words = offset_bytes as usize / 4;

        let info = layout.shared.immediates_info.as_ref().unwrap();

        self.pass.root_elements[info.root_index as usize] = super::RootElement::Immediates;

        self.pass.immediates[offset_words..(offset_words + data.len())].copy_from_slice(data);

        if self.pass.layout.signature == layout.shared.signature {
            self.pass.dirty_root_elements |= 1 << info.root_index;
        } else {
            // D3D12 requires full reset on signature change
            self.reset_signature(&layout.shared);
        };
    }

    unsafe fn insert_debug_marker(&mut self, label: &str) {
        if !self.ensure_list() {
            return;
        }
        let (wide_label, size) = self.temp.prepare_marker(label);
        let marker_len = wide_label.len();
        unsafe {
            self.encoding
                .active_list()
                .unwrap()
                .SetMarker(0, Some(wide_label.as_ptr().cast()), size)
        };
        self.current_submission.record_marker(marker_len);
    }
    unsafe fn begin_debug_marker(&mut self, group_label: &str) {
        if !self.ensure_list() {
            return;
        }
        let (wide_label, size) = self.temp.prepare_marker(group_label);
        let marker_len = wide_label.len();
        unsafe {
            self.encoding
                .active_list()
                .unwrap()
                .BeginEvent(0, Some(wide_label.as_ptr().cast()), size)
        };
        self.current_submission.record_marker(marker_len);
    }
    unsafe fn end_debug_marker(&mut self) {
        if !self.ensure_list() {
            return;
        }
        unsafe { self.encoding.active_list().unwrap().EndEvent() }
    }

    unsafe fn set_render_pipeline(&mut self, pipeline: &super::RenderPipeline) {
        let Some(list) = self.encoding.active_list().cloned() else {
            return;
        };

        if self.pass.layout.signature != pipeline.layout.signature {
            // D3D12 requires full reset on signature change
            unsafe { list.SetGraphicsRootSignature(pipeline.layout.signature.as_ref()) };
            self.reset_signature(&pipeline.layout);
        };

        unsafe { list.SetPipelineState(&pipeline.raw) };
        unsafe { list.IASetPrimitiveTopology(pipeline.topology) };

        for (index, (vb, &stride)) in self
            .pass
            .vertex_buffers
            .iter_mut()
            .zip(pipeline.vertex_strides.iter())
            .enumerate()
        {
            if let Some(stride) = stride {
                if vb.StrideInBytes != stride {
                    vb.StrideInBytes = stride;
                    self.pass.dirty_vertex_buffers |= 1 << index;
                }
            }
        }
    }

    unsafe fn set_index_buffer<'a>(
        &mut self,
        binding: crate::BufferBinding<'a, super::Buffer>,
        format: wgt::IndexFormat,
    ) {
        let ibv = Direct3D12::D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: binding.resolve_address(),
            SizeInBytes: binding.resolve_size().try_into().unwrap(),
            Format: auxil::dxgi::conv::map_index_format(format),
        };

        if let Some(list) = self.encoding.active_list() {
            unsafe { list.IASetIndexBuffer(Some(&ibv)) }
        }
    }
    unsafe fn set_vertex_buffer<'a>(
        &mut self,
        index: u32,
        binding: crate::BufferBinding<'a, super::Buffer>,
    ) {
        let vb = &mut self.pass.vertex_buffers[index as usize];
        vb.BufferLocation = binding.resolve_address();
        vb.SizeInBytes = binding.resolve_size().try_into().unwrap();
        self.pass.dirty_vertex_buffers |= 1 << index;
    }

    unsafe fn set_viewport(&mut self, rect: &crate::Rect<f32>, depth_range: Range<f32>) {
        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let raw_vp = Direct3D12::D3D12_VIEWPORT {
            TopLeftX: rect.x,
            TopLeftY: rect.y,
            Width: rect.w,
            Height: rect.h,
            MinDepth: depth_range.start,
            MaxDepth: depth_range.end,
        };
        unsafe { list.RSSetViewports(core::slice::from_ref(&raw_vp)) }
    }
    unsafe fn set_scissor_rect(&mut self, rect: &crate::Rect<u32>) {
        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let raw_rect = Foundation::RECT {
            left: rect.x as i32,
            top: rect.y as i32,
            right: (rect.x + rect.w) as i32,
            bottom: (rect.y + rect.h) as i32,
        };
        unsafe { list.RSSetScissorRects(core::slice::from_ref(&raw_rect)) }
    }
    unsafe fn set_stencil_reference(&mut self, value: u32) {
        if let Some(list) = self.encoding.active_list() {
            unsafe { list.OMSetStencilRef(value) }
        }
    }
    unsafe fn set_blend_constants(&mut self, color: &[f32; 4]) {
        if let Some(list) = self.encoding.active_list() {
            unsafe { list.OMSetBlendFactor(Some(color)) }
        }
    }

    unsafe fn draw(
        &mut self,
        first_vertex: u32,
        vertex_count: u32,
        first_instance: u32,
        instance_count: u32,
    ) {
        unsafe { self.prepare_draw(first_vertex as i32, first_instance) };
        if let Some(list) = self.encoding.active_list() {
            unsafe {
                list.DrawInstanced(
                    vertex_count,
                    instance_count,
                    first_vertex,
                    first_instance,
                )
            }
        }
    }
    unsafe fn draw_indexed(
        &mut self,
        first_index: u32,
        index_count: u32,
        base_vertex: i32,
        first_instance: u32,
        instance_count: u32,
    ) {
        unsafe { self.prepare_draw(base_vertex, first_instance) };
        if let Some(list) = self.encoding.active_list() {
            unsafe {
                list.DrawIndexedInstanced(
                    index_count,
                    instance_count,
                    first_index,
                    base_vertex,
                    first_instance,
                )
            }
        }
    }
    unsafe fn draw_mesh_tasks(
        &mut self,
        group_count_x: u32,
        group_count_y: u32,
        group_count_z: u32,
    ) {
        self.prepare_dispatch([group_count_x, group_count_y, group_count_z]);
        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let cmd_list6: Direct3D12::ID3D12GraphicsCommandList6 = list.cast().unwrap();
        unsafe {
            cmd_list6.DispatchMesh(group_count_x, group_count_y, group_count_z);
        }
    }
    unsafe fn draw_indirect(
        &mut self,
        buffer: &super::Buffer,
        offset: wgt::BufferAddress,
        draw_count: u32,
    ) {
        if self
            .pass
            .layout
            .special_constants
            .as_ref()
            .and_then(|sc| sc.indirect_cmd_signatures.as_ref())
            .is_some()
        {
            unsafe { self.prepare_vertex_buffers() };
            self.update_root_elements();
        } else {
            unsafe { self.prepare_draw(0, 0) };
        }

        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let cmd_signature = &self
            .pass
            .layout
            .special_constants
            .as_ref()
            .and_then(|sc| sc.indirect_cmd_signatures.as_ref())
            .unwrap_or_else(|| self.shared.cmd_signatures.get(&self.device))
            .draw;
        unsafe {
            list.ExecuteIndirect(
                cmd_signature,
                draw_count,
                &buffer.resource,
                offset,
                None,
                0,
            )
        }
    }
    unsafe fn draw_indexed_indirect(
        &mut self,
        buffer: &super::Buffer,
        offset: wgt::BufferAddress,
        draw_count: u32,
    ) {
        if self
            .pass
            .layout
            .special_constants
            .as_ref()
            .and_then(|sc| sc.indirect_cmd_signatures.as_ref())
            .is_some()
        {
            unsafe { self.prepare_vertex_buffers() };
            self.update_root_elements();
        } else {
            unsafe { self.prepare_draw(0, 0) };
        }

        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let cmd_signature = &self
            .pass
            .layout
            .special_constants
            .as_ref()
            .and_then(|sc| sc.indirect_cmd_signatures.as_ref())
            .unwrap_or_else(|| self.shared.cmd_signatures.get(&self.device))
            .draw_indexed;
        unsafe {
            list.ExecuteIndirect(
                cmd_signature,
                draw_count,
                &buffer.resource,
                offset,
                None,
                0,
            )
        }
    }
    unsafe fn draw_mesh_tasks_indirect(
        &mut self,
        buffer: &<Self::A as crate::Api>::Buffer,
        offset: wgt::BufferAddress,
        draw_count: u32,
    ) {
        self.prepare_dispatch([0; 3]);
        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let cmd_list6: Direct3D12::ID3D12GraphicsCommandList6 = list.cast().unwrap();
        let Some(cmd_signature) = &self.shared.cmd_signatures.get(&self.device).draw_mesh else {
            panic!("Feature `MESH_SHADING` not enabled");
        };
        unsafe {
            cmd_list6.ExecuteIndirect(cmd_signature, draw_count, &buffer.resource, offset, None, 0);
        }
    }
    unsafe fn draw_indirect_count(
        &mut self,
        buffer: &super::Buffer,
        offset: wgt::BufferAddress,
        count_buffer: &super::Buffer,
        count_offset: wgt::BufferAddress,
        max_count: u32,
    ) {
        unsafe { self.prepare_draw(0, 0) };
        if let Some(list) = self.encoding.active_list() {
            unsafe {
                list.ExecuteIndirect(
                    &self.shared.cmd_signatures.get(&self.device).draw,
                    max_count,
                    &buffer.resource,
                    offset,
                    &count_buffer.resource,
                    count_offset,
                )
            }
        }
    }
    unsafe fn draw_indexed_indirect_count(
        &mut self,
        buffer: &super::Buffer,
        offset: wgt::BufferAddress,
        count_buffer: &super::Buffer,
        count_offset: wgt::BufferAddress,
        max_count: u32,
    ) {
        unsafe { self.prepare_draw(0, 0) };
        if let Some(list) = self.encoding.active_list() {
            unsafe {
                list.ExecuteIndirect(
                    &self.shared.cmd_signatures.get(&self.device).draw_indexed,
                    max_count,
                    &buffer.resource,
                    offset,
                    &count_buffer.resource,
                    count_offset,
                )
            }
        }
    }
    unsafe fn draw_mesh_tasks_indirect_count(
        &mut self,
        buffer: &<Self::A as crate::Api>::Buffer,
        offset: wgt::BufferAddress,
        count_buffer: &<Self::A as crate::Api>::Buffer,
        count_offset: wgt::BufferAddress,
        max_count: u32,
    ) {
        self.prepare_dispatch([0; 3]);
        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let cmd_list6: Direct3D12::ID3D12GraphicsCommandList6 = list.cast().unwrap();
        let Some(ref command_signature) = self.shared.cmd_signatures.get(&self.device).draw_mesh else {
            panic!("Feature `MESH_SHADING` not enabled");
        };
        unsafe {
            cmd_list6.ExecuteIndirect(
                command_signature,
                max_count,
                &buffer.resource,
                offset,
                &count_buffer.resource,
                count_offset,
            );
        }
    }

    // compute

    unsafe fn begin_compute_pass<'a>(
        &mut self,
        desc: &crate::ComputePassDescriptor<'a, super::QuerySet>,
    ) {
        unsafe { self.begin_pass(super::PassKind::Compute, desc.label) };

        if let Some(timestamp_writes) = desc.timestamp_writes.as_ref() {
            if let Some(index) = timestamp_writes.beginning_of_pass_write_index {
                unsafe {
                    self.write_timestamp(timestamp_writes.query_set, index);
                }
            }
            self.end_of_pass_timer_query = timestamp_writes
                .end_of_pass_write_index
                .map(|index| (timestamp_writes.query_set.raw.clone(), index));
        }
    }
    unsafe fn end_compute_pass(&mut self) {
        self.write_pass_end_timestamp_if_requested();
        unsafe { self.end_pass() };
    }

    unsafe fn set_compute_pipeline(&mut self, pipeline: &super::ComputePipeline) {
        let Some(list) = self.encoding.active_list().cloned() else {
            return;
        };

        if self.pass.layout.signature != pipeline.layout.signature {
            // D3D12 requires full reset on signature change
            unsafe { list.SetComputeRootSignature(pipeline.layout.signature.as_ref()) };
            self.reset_signature(&pipeline.layout);
        };

        unsafe { list.SetPipelineState(&pipeline.raw) }
    }

    unsafe fn dispatch_workgroups(&mut self, count @ [x, y, z]: [u32; 3]) {
        self.prepare_dispatch(count);
        if let Some(list) = self.encoding.active_list() {
            unsafe { list.Dispatch(x, y, z) }
        }
    }

    unsafe fn dispatch_workgroups_indirect(
        &mut self,
        buffer: &super::Buffer,
        offset: wgt::BufferAddress,
    ) {
        if self
            .pass
            .layout
            .special_constants
            .as_ref()
            .and_then(|sc| sc.indirect_cmd_signatures.as_ref())
            .is_some()
        {
            self.update_root_elements();
        } else {
            self.prepare_dispatch([0; 3]);
        }

        let Some(list) = self.encoding.active_list() else {
            return;
        };
        let cmd_signature = &self
            .pass
            .layout
            .special_constants
            .as_ref()
            .and_then(|sc| sc.indirect_cmd_signatures.as_ref())
            .unwrap_or_else(|| self.shared.cmd_signatures.get(&self.device))
            .dispatch;
        unsafe {
            list.ExecuteIndirect(
                cmd_signature,
                1,
                &buffer.resource,
                offset,
                None,
                0,
            )
        }
    }

    unsafe fn build_acceleration_structures<'a, T>(
        &mut self,
        _descriptor_count: u32,
        descriptors: T,
    ) where
        super::Api: 'a,
        T: IntoIterator<
            Item = crate::BuildAccelerationStructureDescriptor<
                'a,
                super::Buffer,
                super::AccelerationStructure,
            >,
        >,
    {
        if !self.ensure_list() {
            return;
        }
        // Implement using `BuildRaytracingAccelerationStructure`:
        // https://microsoft.github.io/DirectX-Specs/d3d/Raytracing.html#buildraytracingaccelerationstructure
        let list = self
            .encoding
            .active_list()
            .unwrap()
            .cast::<Direct3D12::ID3D12GraphicsCommandList4>()
            .unwrap();
        for descriptor in descriptors {
            // TODO: This is the same as getting build sizes apart from requiring buffers, should this be de-duped?
            let mut geometry_desc;
            let ty;
            let inputs0;
            let num_desc;
            match descriptor.entries {
                AccelerationStructureEntries::Instances(instances) => {
                    let desc_address = unsafe {
                        instances
                            .buffer
                            .expect("needs buffer to build")
                            .resource
                            .GetGPUVirtualAddress()
                    } + instances.offset as u64;
                    ty = Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL;
                    inputs0 = Direct3D12::D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        InstanceDescs: desc_address,
                    };
                    num_desc = instances.count;
                }
                AccelerationStructureEntries::Triangles(triangles) => {
                    geometry_desc = Vec::with_capacity(triangles.len());
                    for triangle in triangles {
                        let transform_address =
                            triangle.transform.as_ref().map_or(0, |transform| unsafe {
                                transform.buffer.resource.GetGPUVirtualAddress()
                                    + transform.offset as u64
                            });
                        let index_format = triangle
                            .indices
                            .as_ref()
                            .map_or(Dxgi::Common::DXGI_FORMAT_UNKNOWN, |indices| {
                                auxil::dxgi::conv::map_index_format(indices.format)
                            });
                        let vertex_format =
                            auxil::dxgi::conv::map_vertex_format(triangle.vertex_format);
                        let index_count =
                            triangle.indices.as_ref().map_or(0, |indices| indices.count);
                        let index_address = triangle.indices.as_ref().map_or(0, |indices| unsafe {
                            indices
                                .buffer
                                .expect("needs buffer to build")
                                .resource
                                .GetGPUVirtualAddress()
                                + indices.offset as u64
                        });
                        let vertex_address = unsafe {
                            triangle
                                .vertex_buffer
                                .expect("needs buffer to build")
                                .resource
                                .GetGPUVirtualAddress()
                                + (triangle.first_vertex as u64 * triangle.vertex_stride)
                        };

                        let triangle_desc = Direct3D12::D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                            Transform3x4: transform_address,
                            IndexFormat: index_format,
                            VertexFormat: vertex_format,
                            IndexCount: index_count,
                            VertexCount: triangle.vertex_count,
                            IndexBuffer: index_address,
                            VertexBuffer: Direct3D12::D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                StartAddress: vertex_address,
                                StrideInBytes: triangle.vertex_stride,
                            },
                        };

                        geometry_desc.push(Direct3D12::D3D12_RAYTRACING_GEOMETRY_DESC {
                            Type: Direct3D12::D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                            Flags: conv::map_acceleration_structure_geometry_flags(triangle.flags),
                            Anonymous: Direct3D12::D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                                Triangles: triangle_desc,
                            },
                        })
                    }
                    ty = Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL;
                    inputs0 = Direct3D12::D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        pGeometryDescs: geometry_desc.as_ptr(),
                    };
                    num_desc = geometry_desc.len() as u32;
                }
                AccelerationStructureEntries::AABBs(aabbs) => {
                    geometry_desc = Vec::with_capacity(aabbs.len());
                    for aabb in aabbs {
                        let aabb_address = unsafe {
                            aabb.buffer
                                .expect("needs buffer to build")
                                .resource
                                .GetGPUVirtualAddress()
                                + (aabb.offset as u64 * aabb.stride)
                        };

                        let aabb_desc = Direct3D12::D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                            AABBCount: aabb.count as u64,
                            AABBs: Direct3D12::D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                StartAddress: aabb_address,
                                StrideInBytes: aabb.stride,
                            },
                        };

                        geometry_desc.push(Direct3D12::D3D12_RAYTRACING_GEOMETRY_DESC {
                            Type: Direct3D12::D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                            Flags: conv::map_acceleration_structure_geometry_flags(aabb.flags),
                            Anonymous: Direct3D12::D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                                AABBs: aabb_desc,
                            },
                        })
                    }
                    ty = Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL;
                    inputs0 = Direct3D12::D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        pGeometryDescs: geometry_desc.as_ptr(),
                    };
                    num_desc = geometry_desc.len() as u32;
                }
            };
            let acceleration_structure_inputs =
                Direct3D12::D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                    Type: ty,
                    Flags: conv::map_acceleration_structure_build_flags(
                        descriptor.flags,
                        Some(descriptor.mode),
                    ),
                    NumDescs: num_desc,
                    DescsLayout: Direct3D12::D3D12_ELEMENTS_LAYOUT_ARRAY,
                    Anonymous: inputs0,
                };

            let dst_acceleration_structure_address = unsafe {
                descriptor
                    .destination_acceleration_structure
                    .resource
                    .GetGPUVirtualAddress()
            };
            let src_acceleration_structure_address = descriptor
                .source_acceleration_structure
                .as_ref()
                .map_or(0, |source| unsafe {
                    source.resource.GetGPUVirtualAddress()
                });
            let scratch_address = unsafe {
                descriptor.scratch_buffer.resource.GetGPUVirtualAddress()
                    + descriptor.scratch_buffer_offset
            };

            let desc = Direct3D12::D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: dst_acceleration_structure_address,
                Inputs: acceleration_structure_inputs,
                SourceAccelerationStructureData: src_acceleration_structure_address,
                ScratchAccelerationStructureData: scratch_address,
            };
            unsafe { list.BuildRaytracingAccelerationStructure(&desc, None) };
        }
    }

    unsafe fn place_acceleration_structure_barrier(
        &mut self,
        _barriers: crate::AccelerationStructureBarrier,
    ) {
        if !self.ensure_list() {
            return;
        }
        // TODO: This is not very optimal, we should be using [enhanced barriers](https://microsoft.github.io/DirectX-Specs/d3d/D3D12EnhancedBarriers.html) if possible
        let list = self
            .encoding
            .active_list()
            .unwrap()
            .cast::<Direct3D12::ID3D12GraphicsCommandList4>()
            .unwrap();
        unsafe {
            list.ResourceBarrier(&[Direct3D12::D3D12_RESOURCE_BARRIER {
                Type: Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: Direct3D12::D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: Direct3D12::D3D12_RESOURCE_BARRIER_0 {
                    UAV: mem::ManuallyDrop::new(Direct3D12::D3D12_RESOURCE_UAV_BARRIER {
                        pResource: Default::default(),
                    }),
                },
            }])
        }
    }

    unsafe fn copy_acceleration_structure_to_acceleration_structure(
        &mut self,
        src: &super::AccelerationStructure,
        dst: &super::AccelerationStructure,
        copy: wgt::AccelerationStructureCopy,
    ) {
        if !self.ensure_list() {
            return;
        }
        let list = self
            .encoding
            .active_list()
            .unwrap()
            .cast::<Direct3D12::ID3D12GraphicsCommandList4>()
            .unwrap();
        unsafe {
            list.CopyRaytracingAccelerationStructure(
                dst.resource.GetGPUVirtualAddress(),
                src.resource.GetGPUVirtualAddress(),
                conv::map_acceleration_structure_copy_mode(copy),
            )
        }
    }

    unsafe fn set_acceleration_structure_dependencies(
        _command_buffers: &[&super::CommandBuffer],
        _dependencies: &[&super::AccelerationStructure],
    ) {
    }

    unsafe fn begin_ray_tracing_pass(&mut self, _desc: &crate::RayTracingPassDescriptor) {
        unreachable!("Ray tracing pipelines not supported")
    }

    unsafe fn end_ray_tracing_pass(&mut self) {
        unreachable!("Ray tracing pipelines not supported")
    }

    unsafe fn set_ray_tracing_pipeline(
        &mut self,
        _pipeline: &<Self::A as crate::Api>::RayTracingPipeline,
    ) {
        unreachable!("Ray tracing pipelines not supported")
    }

    unsafe fn trace_rays(
        &mut self,
        _count: [u32; 3],
        _ray_generation_group_data: crate::PipelineGroupData<super::Buffer>,
        _miss_group_data: crate::PipelineGroupData<super::Buffer>,
        _intersection_group_data: crate::PipelineGroupData<super::Buffer>,
    ) {
        unreachable!("Ray tracing pipelines not supported")
    }
}

#[cfg(test)]
mod allocator_trim_tests {
    use super::*;

    fn stats(lists: u32, commands: u32) -> SubmissionStats {
        SubmissionStats {
            lists,
            commands,
            ..Default::default()
        }
    }

    #[test]
    fn steady_and_growing_workloads_never_recreate() {
        let mut state = AllocatorTrimState::default();
        // Below spike thresholds: normal 4-pass and 11-list frames dropping to 1 never recreate.
        for baseline in [4, LIST_SPIKE_MIN - 1] {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(baseline, 120))),
                AllocatorTrimEffect::ResetInPlace
            );
            for _ in 0..(COOLDOWN_RESETS * 4) {
                assert_eq!(
                    state.step(AllocatorTrimEvent::Reset(stats(1, 5))),
                    AllocatorTrimEffect::ResetInPlace
                );
            }
        }

        // Steady heavy workload stays in place without churning.
        let mut heavy = AllocatorTrimState::default();
        for i in 0..(COOLDOWN_RESETS * 4) {
            assert_eq!(
                heavy.step(AllocatorTrimEvent::Reset(stats(16, 2000 + i))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
    }

    #[test]
    fn list_spike_recreates_after_cooldown_and_settles() {
        let mut state = AllocatorTrimState::default();
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(16, 16))),
            AllocatorTrimEffect::ResetInPlace
        );
        for _ in 1..COOLDOWN_RESETS {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
            AllocatorTrimEffect::RecreateAllocator
        );
        assert_eq!(
            state.step(AllocatorTrimEvent::Recreated),
            AllocatorTrimEffect::None
        );
        // Once recreated, steady 1-list frames never recreate again.
        for _ in 0..(COOLDOWN_RESETS * 4) {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
    }

    #[test]
    fn single_list_command_spike_recreates_after_cooldown() {
        let mut state = AllocatorTrimState::default();
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(1, 2048))),
            AllocatorTrimEffect::ResetInPlace
        );
        for _ in 1..COOLDOWN_RESETS {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, 16))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(1, 16))),
            AllocatorTrimEffect::RecreateAllocator
        );
        assert_eq!(
            state.step(AllocatorTrimEvent::Recreated),
            AllocatorTrimEffect::None
        );
        assert_eq!(state, AllocatorTrimState::default());
    }

    #[test]
    fn alternating_burst_resets_cooldown() {
        let mut state = AllocatorTrimState::default();
        state.step(AllocatorTrimEvent::Reset(stats(12, 12)));
        for _ in 1..COOLDOWN_RESETS {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
        // A warm burst right before the threshold cancels cooldown.
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(8, 8))),
            AllocatorTrimEffect::ResetInPlace
        );
        for _ in 1..COOLDOWN_RESETS {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
            AllocatorTrimEffect::RecreateAllocator
        );
    }

    #[test]
    fn recreate_failure_backs_off_full_cooldown() {
        let mut state = AllocatorTrimState::default();
        state.step(AllocatorTrimEvent::Reset(stats(1, 1024)));
        for _ in 1..COOLDOWN_RESETS {
            state.step(AllocatorTrimEvent::Reset(stats(1, 8)));
        }
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(1, 8))),
            AllocatorTrimEffect::RecreateAllocator
        );
        state.step(AllocatorTrimEvent::RecreateFailed);

        // Must wait another full cooldown before retrying `CreateCommandAllocator`.
        for _ in 1..COOLDOWN_RESETS {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, 8))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(1, 8))),
            AllocatorTrimEffect::RecreateAllocator
        );
    }

    #[test]
    fn saturating_arithmetic_handles_u32_max() {
        let mut state = AllocatorTrimState::default();
        let max_peak = AllocatorPeak {
            lists: u32::MAX,
            commands: u32::MAX,
        };
        for _ in 0..(COOLDOWN_RESETS * 2) {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(u32::MAX, u32::MAX))),
                AllocatorTrimEffect::ResetInPlace
            );
            assert_eq!(state, AllocatorTrimState::Steady { peak: max_peak });
        }
        // Only genuinely small submissions begin cooling after a u32::MAX peak.
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
            AllocatorTrimEffect::ResetInPlace
        );
        assert_eq!(
            state,
            AllocatorTrimState::Cooling {
                peak: max_peak,
                cool_resets: 1,
            }
        );
    }

    #[test]
    fn alternating_list_and_command_shapes_never_recreate() {
        let mut state = AllocatorTrimState::default();
        for i in 0..(COOLDOWN_RESETS * 4) {
            let sub = if i % 2 == 0 {
                stats(16, 100)
            } else {
                stats(1, 4000)
            };
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(sub)),
                AllocatorTrimEffect::ResetInPlace
            );
        }
    }

    #[test]
    fn post_list_spike_growing_commands_never_recreate() {
        let mut state = AllocatorTrimState::default();
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(16, 16))),
            AllocatorTrimEffect::ResetInPlace
        );
        for i in 0..(COOLDOWN_RESETS * 3) {
            // Fewer lists than peak, but command volume is spiked and still growing.
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, COMMAND_SPIKE_MIN + i * 16))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
    }

    #[test]
    fn empty_reset_stays_steady_when_fresh_and_cools_when_bloated() {
        let mut state = AllocatorTrimState::default();
        for _ in 0..(COOLDOWN_RESETS * 2) {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(0, 0))),
                AllocatorTrimEffect::ResetInPlace
            );
            assert_eq!(state, AllocatorTrimState::default());
        }

        // Empty resets after a spike still count toward cooldown and eventually recreate.
        state.step(AllocatorTrimEvent::Reset(stats(16, 16)));
        for _ in 1..COOLDOWN_RESETS {
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(0, 0))),
                AllocatorTrimEffect::ResetInPlace
            );
        }
        assert_eq!(
            state.step(AllocatorTrimEvent::Reset(stats(0, 0))),
            AllocatorTrimEffect::RecreateAllocator
        );
    }

    fn open_test_encoder() -> Option<(
        super::super::Instance,
        crate::OpenDevice<super::super::Api>,
        super::super::CommandEncoder,
    )> {
        use crate::{Adapter as _, Device as _, Instance as _};
        // SAFETY: test creates a standalone DX12 instance with default options.
        let instance = unsafe {
            super::super::Instance::init(&crate::InstanceDescriptor {
                name: "dx12-allocator-trim-test",
                flags: wgt::InstanceFlags::empty(),
                memory_budget_thresholds: Default::default(),
                backend_options: Default::default(),
                telemetry: None,
                display: None,
            })
        }
        .ok()?;
        // SAFETY: enumerating adapters with no surface requires no external handles.
        let mut adapters = unsafe { instance.enumerate_adapters(None) };
        if adapters.is_empty() {
            return None;
        }
        let idx = adapters
            .iter()
            .position(|a| a.info.device_type == wgt::DeviceType::Cpu)
            .unwrap_or(0);
        let exposed = adapters.swap_remove(idx);
        // SAFETY: adapter is live and requested features/limits are downlevel defaults.
        let open = unsafe {
            exposed.adapter.open(
                wgt::Features::empty(),
                &wgt::Limits::downlevel_defaults(),
                &wgt::MemoryHints::default(),
            )
        }
        .ok()?;
        // SAFETY: queue belongs to `open.device`.
        let encoder = unsafe {
            open.device
                .create_command_encoder(&crate::CommandEncoderDescriptor {
                    label: Some("dx12-allocator-trim-test"),
                    queue: &open.queue,
                })
        }
        .ok()?;
        Some((instance, open, encoder))
    }

    fn run_submission(encoder: &mut super::super::CommandEncoder, lists: usize) {
        use crate::CommandEncoder as _;
        let mut buffers = Vec::with_capacity(lists);
        for _ in 0..lists {
            // SAFETY: encoder is closed before `begin_encoding` and open before `end_encoding`.
            unsafe {
                encoder.begin_encoding(None).unwrap();
                // Record a real command so lazy command-list allocation materializes a list.
                encoder.insert_debug_marker("tick");
                buffers.push(encoder.end_encoding().unwrap());
            }
        }
        // SAFETY: encoder is closed and none of the recorded buffers were submitted to a GPU queue.
        unsafe { encoder.reset_all(buffers.into_iter()) };
    }

    #[test]
    fn dx12_encoder_recreates_allocator_after_spike_and_falls_back_on_error() {
        use crate::CommandEncoder as _;
        let Some((_instance, _open, mut encoder)) = open_test_encoder() else {
            return;
        };
        // Allocator recreation is intentionally disabled on NVIDIA (`0x10DE`) and Intel (`0x8086`).
        if matches!(encoder.shared.vendor_id, NVIDIA_VENDOR_ID | INTEL_VENDOR_ID) {
            return;
        }

        let spike_lists = LIST_SPIKE_MIN as usize + 4;
        let initial_ptr = encoder.allocator.as_raw();
        run_submission(&mut encoder, spike_lists);
        assert_eq!(encoder.free_lists.len(), spike_lists);
        assert_eq!(encoder.allocator.as_raw(), initial_ptr);

        // Cooldown holds the warm allocator for `COOLDOWN_RESETS - 1` small resets.
        for _ in 1..COOLDOWN_RESETS {
            run_submission(&mut encoder, 1);
            assert_eq!(encoder.allocator.as_raw(), initial_ptr);
        }

        // The `COOLDOWN_RESETS`-th small reset recreates the allocator and clears `free_lists`.
        run_submission(&mut encoder, 1);
        let recreated_ptr = encoder.allocator.as_raw();
        assert_ne!(recreated_ptr, initial_ptr);
        assert!(encoder.free_lists.is_empty());

        // Subsequent steady 1-list submissions reuse the recreated allocator and single list.
        for _ in 0..(COOLDOWN_RESETS * 2) {
            run_submission(&mut encoder, 1);
            assert_eq!(encoder.allocator.as_raw(), recreated_ptr);
            assert_eq!(encoder.free_lists.len(), 1);
        }

        // `discard_encoding` retains recorded list count in the allocator peak once materialized.
        for _ in 0..spike_lists {
            // SAFETY: encoder is closed before `begin_encoding` and open before `discard_encoding`.
            unsafe {
                encoder.begin_encoding(None).unwrap();
                encoder.insert_debug_marker("tick");
                encoder.discard_encoding();
            }
        }
        // SAFETY: encoder is closed and all discarded lists remain owned by `encoder`.
        unsafe { encoder.reset_all(core::iter::empty()) };
        assert_eq!(
            encoder.allocator_trim,
            AllocatorTrimState::Steady {
                peak: AllocatorPeak {
                    lists: spike_lists as u32,
                    commands: spike_lists as u32,
                },
            }
        );

        // Inject transient `E_OUTOFMEMORY` after cooldown to verify fallback and scratch shrink.
        run_submission(&mut encoder, spike_lists);
        assert_eq!(encoder.free_lists.len(), spike_lists);
        encoder.temp.barriers.reserve(TEMP_BARRIER_RETAIN_CAPACITY + 32);
        for _ in 1..COOLDOWN_RESETS {
            run_submission(&mut encoder, 1);
        }
        // SAFETY: encoder is closed before `begin_encoding` and open before `end_encoding`.
        let buf = unsafe {
            encoder.begin_encoding(None).unwrap();
            encoder.insert_debug_marker("tick");
            encoder.end_encoding().unwrap()
        };
        // SAFETY: encoder is closed and `buf` was never submitted to a GPU queue.
        unsafe {
            encoder.reset_all_with(core::iter::once(buf), |_| {
                Err(windows::core::Error::from(Foundation::E_OUTOFMEMORY))
            });
        }
        assert_eq!(encoder.allocator.as_raw(), recreated_ptr);
        assert_eq!(encoder.free_lists.len(), 1);
        assert_eq!(encoder.temp.barriers.capacity(), 0);
        assert!(!encoder.shared.drain.is_removed());

        // Encoding continues cleanly on the retained allocator.
        run_submission(&mut encoder, 2);
        assert_eq!(encoder.free_lists.len(), 2);
        assert_eq!(encoder.allocator.as_raw(), recreated_ptr);

        // Inject `DXGI_ERROR_DEVICE_REMOVED` to verify it marks removed and retains lists.
        run_submission(&mut encoder, spike_lists);
        for _ in 1..COOLDOWN_RESETS {
            run_submission(&mut encoder, 1);
        }
        // SAFETY: encoder is closed before `begin_encoding` and open before `end_encoding`.
        let buf = unsafe {
            encoder.begin_encoding(None).unwrap();
            encoder.insert_debug_marker("tick");
            encoder.end_encoding().unwrap()
        };
        // SAFETY: encoder is closed and `buf` was never submitted to a GPU queue.
        unsafe {
            encoder.reset_all_with(core::iter::once(buf), |_| {
                Err(windows::core::Error::from(Dxgi::DXGI_ERROR_DEVICE_REMOVED))
            });
        }
        assert!(encoder.shared.drain.is_removed());
        assert_eq!(encoder.allocator.as_raw(), recreated_ptr);
        assert_eq!(encoder.free_lists.len(), spike_lists);
    }

    #[test]
    fn temp_lists_clear_hysteresis_avoids_churn_and_shrinks_after_spike() {
        let floor = super::super::TEMP_LISTS_RETAIN_CAPACITY;
        let mut lists: Vec<Option<Direct3D12::ID3D12CommandList>> = Vec::new();

        // Steady small submit stays below floor and is never shrunk.
        lists.resize_with(8, || None);
        let small_cap = lists.capacity();
        super::super::clear_temp_lists(&mut lists);
        assert!(lists.is_empty());
        assert_eq!(lists.capacity(), small_cap);

        // Steady submit right above floor (70 in cap 128) does not thrash.
        lists.reserve_exact(128);
        lists.resize_with(70, || None);
        let mid_cap = lists.capacity();
        super::super::clear_temp_lists(&mut lists);
        assert!(lists.is_empty());
        assert_eq!(lists.capacity(), mid_cap);

        // Hysteresis holds capacity while usage is at or above cap / 4 (32 * 4 == 128).
        lists.resize_with(32, || None);
        super::super::clear_temp_lists(&mut lists);
        assert!(lists.is_empty());
        assert_eq!(lists.capacity(), mid_cap);

        // Dropping below cap / 4 shrinks back to the retained floor.
        lists.resize_with(4, || None);
        super::super::clear_temp_lists(&mut lists);
        assert!(lists.is_empty());
        assert!(lists.capacity() <= floor);

        // Massive spike steps down smoothly to 2x usage, then back to floor on empty submit.
        lists.reserve_exact(1024);
        lists.resize_with(1000, || None);
        super::super::clear_temp_lists(&mut lists);
        assert!(lists.is_empty());
        assert!(lists.capacity() >= 1000);

        lists.resize_with(100, || None);
        super::super::clear_temp_lists(&mut lists);
        assert!(lists.is_empty());
        assert!(lists.capacity() <= 200);

        super::super::clear_temp_lists(&mut lists);
        assert!(lists.is_empty());
        assert!(lists.capacity() <= floor);
    }

    #[test]
    fn dx12_queue_submit_clears_temp_lists_and_shrinks_after_spike() {
        use crate::{CommandEncoder as _, Device as _, Queue as _};
        let Some((_instance, open, mut encoder)) = open_test_encoder() else {
            return;
        };
        // Allocator recreation is intentionally disabled on NVIDIA (`0x10DE`) and Intel (`0x8086`).
        if matches!(encoder.shared.vendor_id, NVIDIA_VENDOR_ID | INTEL_VENDOR_ID) {
            return;
        }

        // SAFETY: creating a fence on a live DX12 device with no external handles.
        let fence = unsafe { open.device.create_fence() }.unwrap();
        let mut fence_value = 0u64;

        let submit_and_reset = |encoder: &mut super::super::CommandEncoder,
                                lists: usize,
                                fence_value: &mut u64| {
            let mut buffers = Vec::with_capacity(lists);
            for _ in 0..lists {
                // SAFETY: encoder is closed before `begin_encoding` and open before `end_encoding`.
                unsafe {
                    encoder.begin_encoding(None).unwrap();
                    encoder.insert_debug_marker("tick");
                    buffers.push(encoder.end_encoding().unwrap());
                }
            }
            let refs: Vec<&super::super::CommandBuffer> = buffers.iter().collect();
            *fence_value += 1;
            // SAFETY: all command buffers belong to `open.device` and are closed.
            let submit_res = unsafe { open.queue.submit(&refs, &[], (&fence, *fence_value)) };
            // Capture `temp_lists` state immediately after `submit` returns (before waiting for
            // the GPU or submitting another frame), then wait for GPU idle before asserting so a
            // failing assertion never unwinds and drops live buffers, fence, or encoder while GPU
            // work is still in flight.
            let (was_empty, cap_after) = {
                let guard = open.queue.temp_lists.lock();
                (guard.is_empty(), guard.capacity())
            };
            // SAFETY: queue is live and idle wait retires all submitted command buffers (or drains
            // WARP markers and marks `drain` removed on `DeviceError::Lost`).
            let wait_res = unsafe { open.queue.wait_for_idle() };
            if wait_res.is_ok() || open.queue.drain.is_removed() {
                // SAFETY: GPU execution has completed (or `drain.is_removed()` keeps lists parked
                // without resetting the allocator) and all recorded buffers are returned.
                unsafe { encoder.reset_all(buffers.into_iter()) };
            }
            assert!(submit_res.is_ok(), "Queue::submit failed: {submit_res:?}");
            assert!(wait_res.is_ok(), "Queue::wait_for_idle failed: {wait_res:?}");
            assert!(
                was_empty,
                "Queue::temp_lists must be empty right after ExecuteCommandLists returns"
            );
            cap_after
        };

        let floor = super::super::TEMP_LISTS_RETAIN_CAPACITY;
        let spike_lists = floor + 16;
        let initial_ptr = encoder.allocator.as_raw();
        let spike_cap = submit_and_reset(&mut encoder, spike_lists, &mut fence_value);
        assert!(spike_cap >= spike_lists);

        // Next small submit clears and shrinks `temp_lists` capacity back to `floor`.
        let shrunk_cap = submit_and_reset(&mut encoder, 1, &mut fence_value);
        assert!(shrunk_cap <= floor);

        // Complete cooldown across submitted frames so the final frame recreates the allocator
        // with zero `ID3D12CommandList` refs left in `Queue::temp_lists`.
        for _ in 2..=COOLDOWN_RESETS {
            submit_and_reset(&mut encoder, 1, &mut fence_value);
        }
        assert_ne!(encoder.allocator.as_raw(), initial_ptr);
        assert!(encoder.free_lists.is_empty());
        assert!(open.queue.temp_lists.lock().is_empty());

        // On a removed device, `submit` returns `DeviceError::Lost` and leaves `temp_lists` empty.
        // SAFETY: encoder is closed before `begin_encoding` and open before `end_encoding`.
        let buf = unsafe {
            encoder.begin_encoding(None).unwrap();
            encoder.end_encoding().unwrap()
        };
        open.queue.drain.mark_removed();
        fence_value += 1;
        // SAFETY: `buf` is closed and owned by this test; `drain` is marked removed.
        let err = unsafe { open.queue.submit(&[&buf], &[], (&fence, fence_value)) };
        let empty_after_lost = open.queue.temp_lists.lock().is_empty();
        // SAFETY: `buf` was never submitted after removal.
        unsafe { encoder.reset_all(core::iter::once(buf)) };
        // SAFETY: fence is no longer referenced by any submission.
        unsafe { open.device.destroy_fence(fence) };
        assert!(matches!(err, Err(crate::DeviceError::Lost)));
        assert!(empty_after_lost);
    }

    #[test]
    fn allocator_trim_disabled_on_nvidia_and_intel_enabled_elsewhere() {
        for vendor in [NVIDIA_VENDOR_ID, INTEL_VENDOR_ID] {
            let mut state = AllocatorTrimState::for_vendor(vendor);
            assert_eq!(
                state,
                AllocatorTrimState::Disabled,
                "vendor 0x{vendor:04x} should start with allocator trimming disabled"
            );
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(64, 4096))),
                AllocatorTrimEffect::ResetInPlace
            );
            for _ in 0..(COOLDOWN_RESETS * 2) {
                assert_eq!(
                    state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
                    AllocatorTrimEffect::ResetInPlace
                );
            }
            assert_eq!(state, AllocatorTrimState::Disabled);
        }

        for vendor in [0x1002_u32, 0x1414, 0x0000] {
            let mut state = AllocatorTrimState::for_vendor(vendor);
            assert_eq!(
                state,
                AllocatorTrimState::default(),
                "vendor 0x{vendor:04x} should keep allocator trimming enabled"
            );
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(64, 4096))),
                AllocatorTrimEffect::ResetInPlace
            );
            assert!(matches!(state, AllocatorTrimState::Steady { .. }));
            for cool in 1..COOLDOWN_RESETS {
                assert_eq!(
                    state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
                    AllocatorTrimEffect::ResetInPlace
                );
                assert!(matches!(
                    state,
                    AllocatorTrimState::Cooling { cool_resets, .. } if cool_resets == cool
                ));
            }
            assert_eq!(
                state.step(AllocatorTrimEvent::Reset(stats(1, 1))),
                AllocatorTrimEffect::RecreateAllocator
            );
            assert!(matches!(state, AllocatorTrimState::Recreating { .. }));
        }
    }

    #[test]
    fn dx12_lazy_empty_and_noop_barriers_skip_command_list_allocation() {
        use crate::{CommandEncoder as _, Device as _, Queue as _};
        let Some((_instance, open, mut encoder)) = open_test_encoder() else {
            return;
        };
        let fence = unsafe { open.device.create_fence() }.unwrap();
        let buf = unsafe {
            open.device.create_buffer(&crate::BufferDescriptor {
                label: Some("noop-barrier-buf"),
                size: 256,
                usage: wgt::BufferUses::COPY_DST | wgt::BufferUses::VERTEX,
                memory_flags: crate::MemoryFlags::empty(),
            })
        }
        .unwrap();

        let mut cbs = Vec::new();
        for _ in 0..16 {
            unsafe {
                encoder.begin_encoding(Some("(wgpu internal) Pre Pass")).unwrap();
                // Same-state transition produces zero D3D12 barriers and must remain Empty.
                encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                    buffer: &buf,
                    usage: crate::StateTransition {
                        from: wgt::BufferUses::COPY_DST,
                        to: wgt::BufferUses::COPY_DST,
                    },
                }));
                let cb = encoder.end_encoding().unwrap();
                assert!(matches!(cb.inner, super::super::CommandBufferInner::Empty));
                cbs.push(cb);
            }
        }
        // Discarding a lazy encoding allocates nothing and leaves submission stats at zero.
        unsafe {
            encoder.begin_encoding(Some("discarded")).unwrap();
            encoder.discard_encoding();
        }
        assert_eq!(encoder.current_submission, SubmissionStats::default());
        assert!(encoder.free_lists.is_empty());

        let refs: Vec<&super::super::CommandBuffer> = cbs.iter().collect();
        unsafe { open.queue.submit(&refs, &[], (&fence, 1)) }.unwrap();
        unsafe { open.queue.wait_for_idle() }.unwrap();
        unsafe { encoder.reset_all(cbs.into_iter()) };

        assert!(encoder.free_lists.is_empty(), "empty lists must never materialize");
        let pool = open.queue.barrier_pool.lock();
        assert!(pool.free.is_empty() && pool.in_flight.is_empty());
        drop(pool);

        unsafe {
            open.device.destroy_buffer(buf);
            open.device.destroy_fence(fence);
        }
    }

    #[test]
    fn dx12_barriers_only_absorbs_into_open_list_and_coalesces_standalone_runs() {
        use crate::{CommandEncoder as _, Device as _, Queue as _};
        let Some((_instance, open, mut encoder)) = open_test_encoder() else {
            return;
        };
        let fence = unsafe { open.device.create_fence() }.unwrap();
        let buf = unsafe {
            open.device.create_buffer(&crate::BufferDescriptor {
                label: Some("barrier-buf"),
                size: 256,
                usage: wgt::BufferUses::COPY_DST | wgt::BufferUses::VERTEX | wgt::BufferUses::COPY_SRC,
                memory_flags: crate::MemoryFlags::empty(),
            })
        }
        .unwrap();

        // 1. Open active list followed by Empty + two BarriersOnly lists: both barriers must be
        //    absorbed directly into the open list with ZERO `BarrierPool` allocator creation!
        let (cb_clear, cb_empty, cb_b1, cb_b2) = unsafe {
            encoder.begin_encoding(Some("clear")).unwrap();
            encoder.clear_buffer(&buf, 0..256);
            let cb_clear = encoder.end_encoding().unwrap();

            encoder.begin_encoding(Some("empty")).unwrap();
            let cb_empty = encoder.end_encoding().unwrap();

            encoder.begin_encoding(Some("transit-1")).unwrap();
            encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                buffer: &buf,
                usage: crate::StateTransition {
                    from: wgt::BufferUses::COPY_DST,
                    to: wgt::BufferUses::VERTEX,
                },
            }));
            let cb_b1 = encoder.end_encoding().unwrap();

            encoder.begin_encoding(Some("transit-2")).unwrap();
            encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                buffer: &buf,
                usage: crate::StateTransition {
                    from: wgt::BufferUses::VERTEX,
                    to: wgt::BufferUses::COPY_SRC,
                },
            }));
            let cb_b2 = encoder.end_encoding().unwrap();

            (cb_clear, cb_empty, cb_b1, cb_b2)
        };
        assert!(matches!(cb_clear.inner, super::super::CommandBufferInner::List(_)));
        assert!(matches!(cb_empty.inner, super::super::CommandBufferInner::Empty));
        assert!(matches!(cb_b1.inner, super::super::CommandBufferInner::BarriersOnly(_)));
        assert!(matches!(cb_b2.inner, super::super::CommandBufferInner::BarriersOnly(_)));

        unsafe {
            open.queue
                .submit(&[&cb_clear, &cb_empty, &cb_b1, &cb_b2], &[], (&fence, 1))
                .unwrap();
            open.queue.wait_for_idle().unwrap();
            encoder.reset_all([cb_clear, cb_empty, cb_b1, cb_b2].into_iter());
        }
        assert_eq!(encoder.free_lists.len(), 1, "only the single clear list should materialize");
        assert_eq!(encoder.free_barrier_batches.len(), 2, "barrier batches should recycle");
        {
            let pool = open.queue.barrier_pool.lock();
            assert!(
                pool.free.is_empty() && pool.in_flight.is_empty(),
                "trailing BarriersOnly after an open list must not touch BarrierPool"
            );
        }

        // 2. Standalone consecutive BarriersOnly run (no preceding open list) coalesces into ONE
        //    list inside `BarrierPool` while preserving per-call `ResourceBarrier` boundaries.
        let (cb_s1, cb_s2) = unsafe {
            encoder.begin_encoding(Some("standalone-1")).unwrap();
            encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                buffer: &buf,
                usage: crate::StateTransition {
                    from: wgt::BufferUses::COPY_SRC,
                    to: wgt::BufferUses::VERTEX,
                },
            }));
            let cb_s1 = encoder.end_encoding().unwrap();

            encoder.begin_encoding(Some("standalone-2")).unwrap();
            encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                buffer: &buf,
                usage: crate::StateTransition {
                    from: wgt::BufferUses::VERTEX,
                    to: wgt::BufferUses::COPY_DST,
                },
            }));
            let cb_s2 = encoder.end_encoding().unwrap();
            (cb_s1, cb_s2)
        };
        unsafe {
            open.queue.submit(&[&cb_s1, &cb_s2], &[], (&fence, 2)).unwrap();
            open.queue.wait_for_idle().unwrap();
            encoder.reset_all([cb_s1, cb_s2].into_iter());
        }
        {
            let pool = open.queue.barrier_pool.lock();
            assert_eq!(pool.free.len(), 1, "wait_for_idle must retire the barrier allocator");
            assert_eq!(
                pool.free[0].free_lists.len(),
                1,
                "consecutive BarriersOnly buffers must coalesce into one command list"
            );
            assert!(pool.in_flight.is_empty());
        }

        // 3. Multi-pass recording on one encoder closes the first list before opening the second,
        //    and a barrier buffered before a real command flushes cleanly on materialization.
        let (cb_p1, cb_p2) = unsafe {
            encoder.begin_encoding(Some("pass-1")).unwrap();
            encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                buffer: &buf,
                usage: crate::StateTransition {
                    from: wgt::BufferUses::COPY_DST,
                    to: wgt::BufferUses::VERTEX,
                },
            }));
            encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                buffer: &buf,
                usage: crate::StateTransition {
                    from: wgt::BufferUses::VERTEX,
                    to: wgt::BufferUses::COPY_DST,
                },
            }));
            encoder.clear_buffer(&buf, 0..128);
            let cb_p1 = encoder.end_encoding().unwrap();

            encoder.begin_encoding(Some("pass-2")).unwrap();
            encoder.clear_buffer(&buf, 128..256);
            let cb_p2 = encoder.end_encoding().unwrap();
            (cb_p1, cb_p2)
        };
        if let super::super::CommandBufferInner::List(ref s1) = cb_p1.inner {
            assert!(matches!(*s1.lock(), ListState::Closed { .. }));
        } else {
            panic!("expected List for pass-1");
        }
        if let super::super::CommandBufferInner::List(ref s2) = cb_p2.inner {
            assert!(matches!(*s2.lock(), ListState::Open { .. }));
        } else {
            panic!("expected List for pass-2");
        }
        unsafe {
            open.queue.submit(&[&cb_p1, &cb_p2], &[], (&fence, 3)).unwrap();
            open.queue.wait_for_idle().unwrap();
            encoder.reset_all([cb_p1, cb_p2].into_iter());
        }
        assert_eq!(encoder.free_lists.len(), 2);

        unsafe {
            open.device.destroy_buffer(buf);
            open.device.destroy_fence(fence);
        }
    }

    #[test]
    fn dx12_barrier_pool_uses_private_fence_caps_idle_and_removed_fails_early() {
        use crate::{CommandEncoder as _, Device as _, Queue as _};
        let Some((_instance, open, mut encoder)) = open_test_encoder() else {
            return;
        };
        let caller_fence = unsafe { open.device.create_fence() }.unwrap();
        let buf = unsafe {
            open.device.create_buffer(&crate::BufferDescriptor {
                label: Some("bp-fence-buf"),
                size: 256,
                usage: wgt::BufferUses::COPY_DST | wgt::BufferUses::VERTEX,
                memory_flags: crate::MemoryFlags::empty(),
            })
        }
        .unwrap();

        // Direct HAL caller passing `(&caller_fence, 0)` must still advance BarrierPool's
        // private monotonic fence (values 1, 2, ...), never retiring prematurely against 0.
        for i in 0..3u64 {
            let (from, to) = if i % 2 == 0 {
                (wgt::BufferUses::COPY_DST, wgt::BufferUses::VERTEX)
            } else {
                (wgt::BufferUses::VERTEX, wgt::BufferUses::COPY_DST)
            };
            let cb = unsafe {
                encoder.begin_encoding(Some("zero-fence-barrier")).unwrap();
                encoder.transition_buffers(core::iter::once(crate::BufferBarrier {
                    buffer: &buf,
                    usage: crate::StateTransition { from, to },
                }));
                encoder.end_encoding().unwrap()
            };
            unsafe {
                open.queue.submit(&[&cb], &[], (&caller_fence, 0)).unwrap();
                open.queue.wait_for_idle().unwrap();
                encoder.reset_all(core::iter::once(cb));
            }
            let pool = open.queue.barrier_pool.lock();
            assert!(pool.fence.is_some());
            assert_eq!(pool.next_fence_value, i + 1);
            assert!(pool.in_flight.is_empty());
        }

        // Idle free list is capped at `MAX_IDLE_BARRIER_ALLOCATORS` after a multi-batch burst.
        {
            let mut pool = open.queue.barrier_pool.lock();
            let burst = super::super::MAX_IDLE_BARRIER_ALLOCATORS + 3;
            let mut batches = Vec::with_capacity(burst);
            for _ in 0..burst {
                let (b, _) = pool.acquire(&open.queue.drain).unwrap();
                batches.push(b);
            }
            for b in batches {
                pool.recycle_unsubmitted(b, &open.queue.drain);
            }
            assert_eq!(pool.free.len(), super::super::MAX_IDLE_BARRIER_ALLOCATORS);
        }

        // Materializing on a removed device latches `DeviceError::Lost` immediately.
        open.queue.drain.mark_removed();
        let err = unsafe {
            encoder.begin_encoding(Some("after-loss")).unwrap();
            encoder.clear_buffer(&buf, 0..256);
            encoder.end_encoding()
        };
        assert!(matches!(err, Err(crate::DeviceError::Lost)));

        unsafe {
            open.device.destroy_buffer(buf);
            open.device.destroy_fence(caller_fence);
        }
    }

    #[test]
    fn scratch_vec_and_string_hysteresis_reuse_steady_and_shrink_after_burst() {
        // Steady small usage stays below floor without shrinking.
        let mut buf: Vec<u32> = Vec::with_capacity(TEMP_BARRIER_RETAIN_CAPACITY);
        buf.extend(0..16);
        let floor_cap = buf.capacity();
        clear_vec_with_hysteresis(&mut buf, 16, TEMP_BARRIER_RETAIN_CAPACITY);
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), floor_cap);

        // Steady workload above floor (100 in cap 128) retains capacity without thrashing.
        buf.reserve_exact(128);
        let steady_cap = buf.capacity();
        buf.resize(100, 1);
        clear_vec_with_hysteresis(&mut buf, 100, TEMP_BARRIER_RETAIN_CAPACITY);
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), steady_cap);

        // Holding at cap / 4 keeps capacity; dropping below cap / 4 shrinks smoothly to 2x/floor.
        let quarter = steady_cap.div_ceil(4);
        buf.resize(quarter, 2);
        clear_vec_with_hysteresis(&mut buf, quarter, TEMP_BARRIER_RETAIN_CAPACITY);
        assert_eq!(buf.capacity(), steady_cap);

        buf.resize(8, 3);
        clear_vec_with_hysteresis(&mut buf, 8, TEMP_BARRIER_RETAIN_CAPACITY);
        assert!(buf.is_empty());
        assert!(buf.capacity() <= TEMP_BARRIER_RETAIN_CAPACITY);

        // Large burst steps down to 2x on moderate follow-up, then floor on idle.
        buf.reserve_exact(1024);
        buf.resize(1000, 4);
        clear_vec_with_hysteresis(&mut buf, 1000, TEMP_BARRIER_RETAIN_CAPACITY);
        assert!(buf.capacity() >= 1000);

        buf.resize(100, 5);
        clear_vec_with_hysteresis(&mut buf, 100, TEMP_BARRIER_RETAIN_CAPACITY);
        assert!(buf.is_empty());
        assert!(buf.capacity() <= 200);

        clear_vec_with_hysteresis(&mut buf, 0, TEMP_BARRIER_RETAIN_CAPACITY);
        assert!(buf.capacity() <= TEMP_BARRIER_RETAIN_CAPACITY);

        // String scratch hysteresis follows the same 4x/2x policy.
        let mut label = String::with_capacity(512);
        label.push_str("short");
        clear_string_with_hysteresis(&mut label, 5, TEMP_LABEL_RETAIN_CAPACITY);
        assert!(label.is_empty());
        assert!(label.capacity() <= TEMP_LABEL_RETAIN_CAPACITY);

        // PassState::reset_reusing_capacity clears offsets while preserving heap allocation.
        let mut pass = super::super::PassState::new();
        pass.dynamic_storage_buffer_offsets.resize(24, 7);
        let ptr_before = pass.dynamic_storage_buffer_offsets.as_ptr();
        let cap_before = pass.dynamic_storage_buffer_offsets.capacity();
        pass.reset_reusing_capacity();
        assert!(pass.dynamic_storage_buffer_offsets.is_empty());
        assert_eq!(pass.dynamic_storage_buffer_offsets.as_ptr(), ptr_before);
        assert_eq!(pass.dynamic_storage_buffer_offsets.capacity(), cap_before);

        // BarrierBatch returned mid-recording preserves steady-state capacity at reset_all,
        // then shrinks back to the steady floor on an idle submission.
        let mut batch = BarrierBatch::default();
        let steady_barriers = alloc::vec![
            Direct3D12::D3D12_RESOURCE_BARRIER::default();
            TEMP_BARRIER_RETAIN_CAPACITY + 32
        ];
        batch.push_slice(&steady_barriers);
        let warm_cap = batch.barriers.capacity();
        assert!(warm_cap >= steady_barriers.len());
        // Simulate mid-recording return from `materialize_list` before `reset_all`.
        batch.clear_elements();
        assert!(batch.barriers.is_empty());
        batch.trim_after_submission();
        assert_eq!(batch.barriers.capacity(), warm_cap);
        // Next submission does not touch this pooled batch -> shrinks back to floor.
        batch.trim_after_submission();
        assert!(batch.barriers.capacity() <= TEMP_BARRIER_RETAIN_CAPACITY);
    }
}
