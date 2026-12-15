//! DX12 queue submission, fence completion, device-removal safety, and software-WARP drain
//! tracking:
//! - `Dx12Fence::reached()` checks `GetDeviceRemovedReason()` on `u64::MAX` so removed devices
//!   never fire pending map / work-done callbacks as falsely completed
//! - 100 ms sliced fence waits so `u64::MAX` races during device removal never deadlock
//! - `RemovalFence` `O(1)` lock-free device-loss check
//! - Software-WARP `DrainTracker` using a persistently mapped 16,384-slot `WriteBufferImmediate`
//!   readback ring so allocator teardown waits for in-flight WARP CPU workers after `RemoveDevice`
//! - Immediate `temp_lists` clearing right after `ExecuteCommandLists` with 64-slot `4x/2x`
//!   hysteresis shrink so cloned `ID3D12CommandList` COM refs never pin recreated allocators

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventA, WaitForSingleObject};
use windows::core::Interface;

use super::Dx12Error;
use super::command::Dx12CommandBuffer;
use super::upload::{Dx12Buffer, Dx12Texture, UploadRing, UploadSlice};
use crate::types;

/// Number of `AtomicU32` slots in the software-WARP `WriteBufferImmediate` drain ring.
pub const DRAIN_MARKER_SLOTS: usize = 16_384;
const DRAIN_STALL_TIMEOUT: Duration = Duration::from_millis(250);
const DRAIN_TOTAL_TIMEOUT: Duration = Duration::from_millis(1_000);
/// Maximum wait slice in milliseconds when waiting on a D3D12 fence event.
const FENCE_WAIT_SLICE_MS: u32 = 100;
/// Retained capacity floor for `temp_lists` hysteresis in `Dx12Queue::submit`.
const TEMP_LISTS_RETAIN_CAPACITY: usize = 64;

/// Owned Win32 auto-reset event handle closed unconditionally on drop.
struct WinEvent(HANDLE);

// SAFETY: Win32 event `HANDLE`s are kernel objects safe to pass across threads.
unsafe impl Send for WinEvent {}
// SAFETY: Win32 `WaitForSingleObject` / `SetEventOnCompletion` are thread-safe kernel calls.
unsafe impl Sync for WinEvent {}

impl WinEvent {
    fn new() -> Result<Self, Dx12Error> {
        // SAFETY: creates an unnamed auto-reset unsignaled event.
        let handle = unsafe { CreateEventA(None, false, false, None) }
            .map_err(|e| Dx12Error::from_win("CreateEventA", &e))?;
        Ok(Self(handle))
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned Win32 event handle created by `CreateEventA`.
        unsafe { CloseHandle(self.0).ok(); }
    }
}

/// `O(1)` device-removal detector backed by an `ID3D12Fence` and an atomic latch.
pub struct RemovalFence {
    fence: ID3D12Fence,
    removed: Arc<AtomicBool>,
}

impl RemovalFence {
    pub fn new(device: &ID3D12Device, removed: Arc<AtomicBool>) -> Result<Self, Dx12Error> {
        // SAFETY: creating a plain non-shared fence initialized to `0`.
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| Dx12Error::from_win("CreateFence(RemovalFence)", &e))?;
        Ok(Self { fence, removed })
    }

    /// Returns `true` if the device has been removed. On healthy devices this is a single
    /// lock-free `ID3D12Fence::GetCompletedValue()` read (`!= u64::MAX`).
    #[inline]
    pub fn is_removed(&self, device: &ID3D12Device) -> bool {
        if self.removed.load(Ordering::Acquire) {
            return true;
        }
        // SAFETY: `self.fence` is a live `ID3D12Fence`.
        if unsafe { self.fence.GetCompletedValue() } == u64::MAX {
            // SAFETY: querying device removal reason on a live `ID3D12Device`.
            if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                self.removed.store(true, Ordering::Release);
                return true;
            }
        }
        false
    }
}

/// Primary queue completion fence with removed-device `u64::MAX` protection and 100 ms sliced
/// waits.
pub struct Dx12Fence {
    pub raw: ID3D12Fence,
    event: WinEvent,
    last_submitted: AtomicU64,
    last_completed: AtomicU64,
    removed: Arc<AtomicBool>,
}

impl Dx12Fence {
    pub fn new(device: &ID3D12Device, removed: Arc<AtomicBool>) -> Result<Self, Dx12Error> {
        // SAFETY: creating a plain queue completion fence initialized to `0`.
        let raw: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| Dx12Error::from_win("CreateFence(Dx12Fence)", &e))?;
        let event = WinEvent::new()?;
        Ok(Self { raw, event, last_submitted: AtomicU64::new(0), last_completed: AtomicU64::new(0), removed })
    }

    /// Returns the highest serial the GPU has actually reached, or `None` once the device is
    /// removed.
    ///
    /// When a D3D12 device is removed (TDR, driver reset, unplug), `GetCompletedValue()` returns
    /// `u64::MAX`. Treating `u64::MAX` as completion would fire every pending buffer-map and
    /// work-done callback as if GPU work ran; checking `GetDeviceRemovedReason()` prevents that.
    pub fn reached(&self, device: &ID3D12Device) -> Option<u64> {
        if self.removed.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: `self.raw` is a live `ID3D12Fence`.
        let v = unsafe { self.raw.GetCompletedValue() };
        if v == u64::MAX {
            // SAFETY: check whether `u64::MAX` signals device removal.
            if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                self.removed.store(true, Ordering::Release);
                return None;
            }
            // Fence read `u64::MAX` a moment before D3D12 updated removal reason: never store
            // `u64::MAX`; report the last real completed serial.
            return Some(self.last_completed.load(Ordering::Acquire));
        }
        self.last_completed.fetch_max(v, Ordering::AcqRel);
        Some(v)
    }

    /// Waits in slices of at most 100 ms until `reached() >= target`, `timeout` expires, or the
    /// device is removed.
    pub fn wait(
        &self,
        device: &ID3D12Device,
        target: u64,
        timeout: Option<Duration>,
    ) -> Result<bool, Dx12Error> {
        let Some(cur) = self.reached(device) else {
            return Err(Dx12Error::DeviceLost("device removed during fence wait".into()));
        };
        if cur >= target {
            return Ok(true);
        }
        let deadline = timeout.map(|d| rune_core::time::now() + d);
        // SAFETY: associates `self.event` with fence reaching `target`.
        if let Err(err) = unsafe { self.raw.SetEventOnCompletion(target, self.event.0) } {
            let e = Dx12Error::from_win("ID3D12Fence::SetEventOnCompletion", &err);
            if e.is_device_lost() {
                self.removed.store(true, Ordering::Release);
            }
            return Err(e);
        }
        loop {
            let slice_ms = match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(rune_core::time::now());
                    if rem.is_zero() {
                        return Ok(self.reached(device).is_some_and(|v| v >= target));
                    }
                    (rem.as_millis().min(u128::from(FENCE_WAIT_SLICE_MS)) as u32).max(1)
                }
                None => FENCE_WAIT_SLICE_MS,
            };
            // SAFETY: `self.event.0` is a live kernel event handle.
            let wait_res = unsafe { WaitForSingleObject(self.event.0, slice_ms) };
            let Some(cur) = self.reached(device) else {
                return Err(Dx12Error::DeviceLost("device removed while waiting on fence".into()));
            };
            if cur >= target {
                return Ok(true);
            }
            if wait_res != WAIT_OBJECT_0 && wait_res != WAIT_TIMEOUT {
                return Err(Dx12Error::HResult {
                    context: "WaitForSingleObject(Dx12Fence)",
                    message: format!("unexpected wait status {:#x}", wait_res.0),
                });
            }
        }
    }

    #[inline]
    pub fn last_submitted(&self) -> u64 {
        self.last_submitted.load(Ordering::Acquire)
    }

    #[inline]
    pub fn next_serial(&self) -> u64 {
        self.last_submitted.fetch_add(1, Ordering::AcqRel) + 1
    }
}

/// Persistently mapped 16,384-slot `WriteBufferImmediate` readback ring for software WARP.
struct DrainMarker {
    resource: ID3D12Resource,
    mapped: NonNull<AtomicU32>,
    gpu_va: u64,
    next_tag: AtomicU32,
}

// SAFETY: `mapped` points to `DRAIN_MARKER_SLOTS` aligned `AtomicU32`s inside `resource`'s
// persistently mapped readback buffer and is unmapped only in `Drop`.
unsafe impl Send for DrainMarker {}
// SAFETY: all concurrent CPU accesses use atomic loads while GPU writes via `WriteBufferImmediate`.
unsafe impl Sync for DrainMarker {}

impl Drop for DrainMarker {
    fn drop(&mut self) {
        let written = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: subresource 0 was mapped once in `DrainMarker::new`, and CPU never writes it.
        unsafe { self.resource.Unmap(0, Some(&written)) };
    }
}

impl DrainMarker {
    fn new(device: &ID3D12Device) -> Option<Self> {
        let mut options3 = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        // SAFETY: `options3` matches `D3D12_FEATURE_D3D12_OPTIONS3` in type and size.
        let supported = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS3,
                std::ptr::from_mut(&mut options3).cast(),
                size_of_val(&options3) as u32,
            )
        }
        .is_ok()
            && (options3.WriteBufferImmediateSupportFlags.0
                & D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT.0)
                != 0;
        if !supported {
            return None;
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: (DRAIN_MARKER_SLOTS * size_of::<u32>()) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut resource = None::<ID3D12Resource>;
        // SAFETY: committed zero-initialized readback buffer permanently in `COPY_DEST`.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut resource,
            )
        }
        .ok()?;
        let resource = resource?;
        let mut raw_ptr = std::ptr::null_mut();
        // SAFETY: readback buffer supports persistent CPU mapping on subresource 0.
        unsafe { resource.Map(0, None, Some(&mut raw_ptr)) }.ok()?;
        let mapped = NonNull::new(raw_ptr.cast::<AtomicU32>())?;
        // SAFETY: committed buffer has a stable GPU virtual address for its lifetime.
        let gpu_va = unsafe { resource.GetGPUVirtualAddress() };
        Some(Self { resource, mapped, gpu_va, next_tag: AtomicU32::new(1) })
    }

    fn read(&self, slot: u32) -> u32 {
        debug_assert!((slot as usize) < DRAIN_MARKER_SLOTS);
        // SAFETY: `slot` is masked to `< DRAIN_MARKER_SLOTS` inside the mapped buffer.
        unsafe { (&*self.mapped.as_ptr().add(slot as usize)).load(Ordering::Acquire) }
    }
}

struct DrainInFlight {
    pending: VecDeque<(u32, u32)>,
    latest_tag: Vec<u32>,
}

impl DrainInFlight {
    fn is_done(&self, marker: &DrainMarker, slot: u32, tag: u32) -> bool {
        self.latest_tag[slot as usize] != tag || marker.read(slot) == tag
    }
}

/// GPU-written drain tracker active strictly on software adapters (WARP) so tearing down a
/// removed device waits for any queued command lists its CPU worker threads are still executing.
/// Hardware adapters run with `marker: None` (zero steady-state overhead).
pub struct DrainTracker {
    marker: Option<DrainMarker>,
    in_flight: Mutex<DrainInFlight>,
    removed: Arc<AtomicBool>,
}

impl DrainTracker {
    pub fn new(device: &ID3D12Device, is_software: bool, removed: Arc<AtomicBool>) -> Self {
        let marker = if is_software {
            DrainMarker::new(device)
        } else {
            None
        };
        let latest_tag = if marker.is_some() {
            vec![0u32; DRAIN_MARKER_SLOTS]
        } else {
            Vec::new()
        };
        Self {
            marker,
            in_flight: Mutex::new(DrainInFlight {
                pending: VecDeque::new(),
                latest_tag,
            }),
            removed,
        }
    }

    pub fn has_marker(&self) -> bool {
        self.marker.is_some()
    }

    pub fn is_removed(&self) -> bool {
        self.removed.load(Ordering::Acquire)
    }

    pub fn mark_removed(&self) {
        self.removed.store(true, Ordering::Release);
    }

    /// Appends a `WriteBufferImmediate` marker at the tail of an open command list on WARP.
    pub fn record(&self, list: &ID3D12GraphicsCommandList) -> Option<(u32, u32)> {
        let state = self.marker.as_ref()?;
        let list2 = list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let mut tag = state.next_tag.fetch_add(1, Ordering::Relaxed);
        if tag == 0 {
            tag = state.next_tag.fetch_add(1, Ordering::Relaxed);
        }
        let slot = tag % (DRAIN_MARKER_SLOTS as u32);
        let param = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: state.gpu_va + u64::from(slot) * (size_of::<u32>() as u64),
            Value: tag,
        };
        let mode = D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT;
        // SAFETY: `Dest` is 4-byte aligned in `state.resource` (`COPY_DEST`); `list2` is open.
        unsafe { list2.WriteBufferImmediate(1, &param, Some(&mode)) };
        Some((slot, tag))
    }

    /// Registers submitted `(slot, tag)` markers and retires any already completed ones.
    pub fn track_submitted(&self, markers: &[(u32, u32)]) -> bool {
        let Some(state) = self.marker.as_ref() else {
            return !self.is_removed();
        };
        let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(&(slot, tag)) = guard.pending.front() {
            if guard.is_done(state, slot, tag) {
                guard.pending.pop_front();
            } else {
                break;
            }
        }
        for &(slot, tag) in markers {
            guard.latest_tag[slot as usize] = tag;
            guard.pending.push_back((slot, tag));
        }
        !self.is_removed()
    }

    /// Bounded wait for in-flight WARP worker command lists to drain before tearing down resources.
    pub fn drain_on_removed(&self) {
        let Some(state) = self.marker.as_ref() else {
            return;
        };
        let start = rune_core::time::now();
        let mut last_progress = start;
        loop {
            let remaining = {
                let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
                let before = guard.pending.len();
                while let Some(&(slot, tag)) = guard.pending.front() {
                    if guard.is_done(state, slot, tag) {
                        guard.pending.pop_front();
                    } else {
                        break;
                    }
                }
                if guard.pending.len() < before {
                    last_progress = rune_core::time::now();
                }
                guard.pending.len()
            };
            if remaining == 0 {
                return;
            }
            let now = rune_core::time::now();
            if now.duration_since(start) >= DRAIN_TOTAL_TIMEOUT
                || now.duration_since(last_progress) >= DRAIN_STALL_TIMEOUT
            {
                return;
            }
            std::thread::yield_now();
        }
    }

    pub fn pending_count(&self) -> usize {
        self.in_flight
            .lock().unwrap_or_else(|e| e.into_inner())
            .pending
            .len()
    }
}

/// Callback invoked when the queue reaches `submission`.
pub(crate) struct PendingWorkCallback {
    pub submission: u64,
    pub callback: Box<dyn FnOnce() + Send>,
}

/// Callback invoked when a mapped buffer's `submission` completes (or fails on device loss).
pub(crate) struct PendingMapCallback {
    pub submission: u64,
    pub callback: Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>,
}

/// Submitted command buffers retained until the GPU passes their completion serial.
struct InFlightSubmission {
    serial: u64,
    buffers: Vec<Dx12CommandBuffer>,
}

/// Shared synchronization state owned jointly by [`super::Dx12Device`] and [`Dx12Queue`].
pub struct Dx12SyncState {
    pub device: ID3D12Device,
    pub queue: ID3D12CommandQueue,
    pub fence: Dx12Fence,
    pub removal_fence: RemovalFence,
    pub drain: DrainTracker,
    pub upload_ring: Arc<UploadRing>,
    pub removed: Arc<AtomicBool>,
    temp_lists: Mutex<Vec<Option<ID3D12CommandList>>>,
    in_flight: Mutex<VecDeque<InFlightSubmission>>,
    pub(crate) work_callbacks: Mutex<Vec<PendingWorkCallback>>,
    pub(crate) map_callbacks: Mutex<Vec<PendingMapCallback>>,
}

impl Dx12SyncState {
    pub fn new(
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        is_software: bool,
        upload_ring: Arc<UploadRing>,
        removed: Arc<AtomicBool>,
    ) -> Result<Self, Dx12Error> {
        let fence = Dx12Fence::new(&device, Arc::clone(&removed))?;
        let removal_fence = RemovalFence::new(&device, Arc::clone(&removed))?;
        let drain = DrainTracker::new(&device, is_software, Arc::clone(&removed));
        Ok(Self {
            device,
            queue,
            fence,
            removal_fence,
            drain,
            upload_ring,
            removed,
            temp_lists: Mutex::new(Vec::new()),
            in_flight: Mutex::new(VecDeque::new()),
            work_callbacks: Mutex::new(Vec::new()),
            map_callbacks: Mutex::new(Vec::new()),
        })
    }

    /// Reaps completed submissions, retires upload slabs, and returns callbacks ready to run
    /// strictly OUTSIDE all internal locks.
    pub(crate) fn reap_completed(
        &self,
        completed: u64,
    ) -> (Vec<Box<dyn FnOnce() + Send>>, Vec<Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>>) {
        let mut retired_buffers = Vec::new();
        {
            let mut q = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            while q.front().is_some_and(|s| s.serial <= completed) {
                if let Some(sub) = q.pop_front() {
                    retired_buffers.push(sub.buffers);
                }
            }
        }
        drop(retired_buffers);
        self.upload_ring.retire_up_to(completed);

        let mut ready_work = Vec::new();
        {
            let mut cbs = self.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < cbs.len() {
                if cbs[i].submission <= completed {
                    ready_work.push(cbs.swap_remove(i).callback);
                } else {
                    i += 1;
                }
            }
        }
        let mut ready_maps = Vec::new();
        {
            let mut cbs = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < cbs.len() {
                if cbs[i].submission <= completed {
                    ready_maps.push(cbs.swap_remove(i).callback);
                } else {
                    i += 1;
                }
            }
        }
        (ready_work, ready_maps)
    }

    /// Drains map callbacks with `Err(BufferAsyncError)` if the device is lost; pending work-done
    /// callbacks remain unfired (never falsely reporting completion on a removed device).
    pub(crate) fn fail_pending_maps_on_loss(&self) -> Vec<Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>> {
        let mut cbs = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
        cbs.drain(..).map(|p| p.callback).collect()
    }
}

impl Drop for Dx12SyncState {
    fn drop(&mut self) {
        if self.removed.load(Ordering::Acquire) {
            self.drain.drain_on_removed();
        } else {
            let last = self.fence.last_submitted();
            if last > 0 {
                drop(self.fence.wait(&self.device, last, Some(Duration::from_millis(500))));
            }
        }
    }
}

/// Concrete zero-vtable DX12 command queue.
#[derive(Clone)]
pub struct Dx12Queue {
    pub(crate) sync: Arc<Dx12SyncState>,
}

impl Dx12Queue {
    /// Returns the underlying `ID3D12CommandQueue` for typed interop.
    #[inline]
    pub fn raw_queue(&self) -> &ID3D12CommandQueue {
        &self.sync.queue
    }

    /// Enqueues a GPU-side wait on an external `ID3D12Fence` (e.g. D3D11/MF shared fence).
    pub fn queue_wait_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        if self.sync.removal_fence.is_removed(&self.sync.device) {
            return Err(Dx12Error::DeviceLost("queue_wait_fence on removed device".into()));
        }
        // SAFETY: `self.sync.queue` and `fence` are live COM objects on compatible devices.
        unsafe { self.sync.queue.Wait(fence, value) }
            .map_err(|e| Dx12Error::from_win("ID3D12CommandQueue::Wait", &e))
    }

    /// Enqueues a GPU-side signal on an external `ID3D12Fence` (e.g. D3D11/MF shared fence).
    pub fn queue_signal_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        if self.sync.removal_fence.is_removed(&self.sync.device) {
            return Err(Dx12Error::DeviceLost("queue_signal_fence on removed device".into()));
        }
        // SAFETY: `self.sync.queue` and `fence` are live COM objects on compatible devices.
        unsafe { self.sync.queue.Signal(fence, value) }
            .map_err(|e| Dx12Error::from_win("ID3D12CommandQueue::Signal", &e))
    }

    /// Suballocates a persistently mapped CPU-writable slice from the queue's upload ring
    /// (zero per-frame `Map`/`Unmap` calls).
    pub fn alloc_upload_slice(
        &self,
        size: u64,
        align: u64,
    ) -> Result<UploadSlice, Dx12Error> {
        self.sync.upload_ring.alloc_upload_slice(&self.sync.device, size, align)
    }

    /// Schedules a CPU-to-GPU buffer write via the persistently mapped upload ring.
    pub fn write_buffer(&self, buffer: &Dx12Buffer, offset: u64, data: &[u8]) -> Result<(), Dx12Error> {
        if data.is_empty() {
            return Ok(());
        }
        self.sync
            .upload_ring
            .stage_buffer_write(&self.sync.device, buffer, offset, data)
    }

    /// Schedules a CPU-to-GPU texture write via the persistently mapped upload ring.
    pub fn write_texture(
        &self,
        dst: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        data: &[u8],
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
            return Ok(());
        }
        self.sync.upload_ring.stage_texture_write(
            &self.sync.device,
            dst,
            mip_level,
            origin,
            data,
            layout,
            size,
        )
    }

    /// Registers a callback invoked once all previously submitted GPU work completes.
    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        let target = self.sync.fence.last_submitted();
        if let Some(done) = self.sync.fence.reached(&self.sync.device) {
            if done >= target {
                callback();
                return;
            }
        }
        self.sync
            .work_callbacks
            .lock().unwrap_or_else(|e| e.into_inner())
            .push(PendingWorkCallback { submission: target, callback: Box::new(callback) });
    }

    /// Submits any pending upload copies followed by `command_buffers`, signaling the queue fence
    /// and returning the new [`types::SubmissionIndex`].
    pub fn submit(
        &self,
        command_buffers: impl IntoIterator<Item = Dx12CommandBuffer>,
    ) -> Result<types::SubmissionIndex, Dx12Error> {
        if self.sync.removal_fence.is_removed(&self.sync.device) {
            return Err(Dx12Error::DeviceLost("submit on removed device".into()));
        }
        let mut submitted_buffers: Vec<Dx12CommandBuffer> = command_buffers.into_iter().collect();
        let upload_cmd = self
            .sync
            .upload_ring
            .flush_staged_copies(&self.sync.device, &self.sync.drain)?;

        let mut all_markers = Vec::new();
        let mut lists_guard = self.sync.temp_lists.lock().unwrap_or_else(|e| e.into_inner());
        lists_guard.clear();
        if let Some(up) = upload_cmd {
            if let Some(m) = up.drain_marker {
                all_markers.push(m);
            }
            if let Some(ref list) = up.list {
                lists_guard.push(Some(list.cast::<ID3D12CommandList>().map_err(|e| {
                    Dx12Error::from_win("cast ID3D12CommandList(upload)", &e)
                })?));
            }
            submitted_buffers.insert(0, up);
        }
        for cb in &submitted_buffers {
            if let Some(m) = cb.drain_marker {
                all_markers.push(m);
            }
            if let Some(ref list) = cb.list {
                lists_guard.push(Some(list.cast::<ID3D12CommandList>().map_err(|e| {
                    Dx12Error::from_win("cast ID3D12CommandList", &e)
                })?));
            }
        }

        let used_lists = lists_guard.len();
        if used_lists > 0 {
            if !self.sync.drain.track_submitted(&all_markers) {
                lists_guard.clear();
                return Err(Dx12Error::DeviceLost("device removed before ExecuteCommandLists".into()));
            }
            // SAFETY: `ExecuteCommandLists` reads the COM pointer slice synchronously; the live
            // command lists remain owned by `submitted_buffers` through GPU completion.
            unsafe { self.sync.queue.ExecuteCommandLists(&lists_guard) };
        }
        // Clear `temp_lists` immediately after `ExecuteCommandLists` with 64-slot 4x/2x
        // hysteresis shrink so cloned `ID3D12CommandList` COM refs never pin recreated allocators.
        lists_guard.clear();
        let cap = lists_guard.capacity();
        let high = used_lists.saturating_mul(4).max(TEMP_LISTS_RETAIN_CAPACITY);
        if cap > high {
            lists_guard.shrink_to(used_lists.saturating_mul(2).max(TEMP_LISTS_RETAIN_CAPACITY));
        }
        drop(lists_guard);

        let serial = self.sync.fence.next_serial();
        self.sync.upload_ring.seal_active_serial(serial);
        // SAFETY: signals `self.sync.fence` after all executed command lists complete on the GPU.
        if let Err(err) = unsafe { self.sync.queue.Signal(&self.sync.fence.raw, serial) } {
            let e = Dx12Error::from_win("ID3D12CommandQueue::Signal", &err);
            if e.is_device_lost() {
                self.sync.removed.store(true, Ordering::Release);
            }
            return Err(e);
        }
        if !submitted_buffers.is_empty() {
            self.sync
                .in_flight
                .lock().unwrap_or_else(|e| e.into_inner())
                .push_back(InFlightSubmission { serial, buffers: submitted_buffers });
        }
        Ok(types::SubmissionIndex::new(serial))
    }
}