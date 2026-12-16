//! D3D12 queue completion fence (`Dx12Fence`), `O(1)` `RemovalFence`, and software-WARP
//! 16,384-slot `WriteBufferImmediate` `DrainTracker`.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use rune_win32::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use rune_win32::Win32::System::Threading::{CreateEventA, WaitForSingleObject};

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC, DxWrapper, HResult};

use crate::dx12::Dx12Error;

pub const DRAIN_MARKER_SLOTS: usize = 16_384;
const DRAIN_STALL_TIMEOUT: Duration = Duration::from_millis(250);
const DRAIN_TOTAL_TIMEOUT: Duration = Duration::from_millis(1_000);
const FENCE_WAIT_SLICE_MS: u32 = 100;

struct WinEvent(HANDLE);
// SAFETY: Win32 event `HANDLE`s are kernel objects safe to move across threads.
unsafe impl Send for WinEvent {}
// SAFETY: Win32 wait/signal calls on kernel event handles are thread-safe.
unsafe impl Sync for WinEvent {}

impl WinEvent {
    fn new() -> Result<Self, Dx12Error> {
        // SAFETY: creates an unnamed auto-reset unsignaled event.
        let handle = unsafe { CreateEventA(ptr::null(), 0, 0, ptr::null()) };
        if handle.is_null() {
            // SAFETY: reads the calling thread's Win32 error code immediately after `CreateEventA`.
            let err = HResult::from_win32(unsafe { GetLastError() });
            return Err(Dx12Error::from_win("CreateEventA", &err));
        }
        Ok(Self(handle))
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned Win32 event handle created by `CreateEventA`.
        unsafe { CloseHandle(self.0); }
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

/// Primary queue completion fence with removed-device `u64::MAX` protection and 100 ms sliced waits.
pub struct Dx12Fence {
    pub raw: ID3D12Fence,
    last_submitted: AtomicU64,
    last_completed: AtomicU64,
    removed: Arc<AtomicBool>,
}

impl Dx12Fence {
    pub fn new(device: &ID3D12Device, removed: Arc<AtomicBool>) -> Result<Self, Dx12Error> {
        // SAFETY: creating a plain queue completion fence initialized to `0`.
        let raw: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| Dx12Error::from_win("CreateFence(Dx12Fence)", &e))?;
        Ok(Self {
            raw,
            last_submitted: AtomicU64::new(0),
            last_completed: AtomicU64::new(0),
            removed,
        })
    }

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
            return Some(self.last_completed.load(Ordering::Acquire));
        }
        self.last_completed.fetch_max(v, Ordering::AcqRel);
        Some(v)
    }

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
        let event = WinEvent::new()?;
        // SAFETY: associates a call-local `event` with fence reaching `target` so concurrent
        // waiters never race on a shared auto-reset handle.
        if let Err(err) = unsafe { self.raw.SetEventOnCompletion(target, event.0) } {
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
            // SAFETY: `event.0` is a live kernel event handle owned for this wait.
            let wait_res = unsafe { WaitForSingleObject(event.0, slice_ms) };
            let Some(cur) = self.reached(device) else {
                return Err(Dx12Error::DeviceLost("device removed while waiting on fence".into()));
            };
            if cur >= target {
                return Ok(true);
            }
            if wait_res != WAIT_OBJECT_0 && wait_res != WAIT_TIMEOUT {
                return Err(Dx12Error::HResult {
                    context: "WaitForSingleObject(Dx12Fence)",
                    message: format!("unexpected wait status {:#x}", wait_res),
                });
            }
        }
    }

    #[inline]
    pub fn last_submitted(&self) -> u64 {
        self.last_submitted.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn completed(&self) -> u64 {
        self.last_completed.load(Ordering::Acquire)
    }

    #[inline]
    pub fn next_serial(&self) -> u64 {
        self.last_submitted.fetch_add(1, Ordering::AcqRel) + 1
    }
}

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

/// GPU-written drain tracker active strictly on software adapters (WARP).
pub struct DrainTracker {
    marker: Option<DrainMarker>,
    in_flight: Mutex<DrainInFlight>,
    removed: Arc<AtomicBool>,
}

impl DrainTracker {
    pub fn new(device: &ID3D12Device, is_software: bool, removed: Arc<AtomicBool>) -> Self {
        let marker = if is_software { DrainMarker::new(device) } else { None };
        let latest_tag = if marker.is_some() { vec![0u32; DRAIN_MARKER_SLOTS] } else { Vec::new() };
        Self {
            marker,
            in_flight: Mutex::new(DrainInFlight { pending: VecDeque::new(), latest_tag }),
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

    /// Leaks the GPU-written marker buffer without unmapping or releasing it when teardown cannot
    /// prove all submitted `WriteBufferImmediate` commands have finished on the GPU.
    pub(crate) fn leak_marker(&mut self) {
        if let Some(marker) = self.marker.take() {
            std::mem::forget(marker);
        }
    }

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

    pub fn drain_on_removed(&self) {
        let Some(state) = self.marker.as_ref() else { return };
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
}

#[derive(Default)]
struct RetireState {
    next_id: u64,
    active: Vec<(u64, u64, ThreadId)>,
}

/// Tracks callback batches popped from `Dx12SyncState` and executing outside `reap_lock` so
/// concurrent `PollType::Wait` callers wait for in-flight map/work-done callbacks before returning.
#[derive(Default)]
pub(super) struct CallbackRetireTracker {
    state: Mutex<RetireState>,
    cv: Condvar,
}

pub(super) struct CallbackRetireGuard<'a> {
    tracker: &'a CallbackRetireTracker,
    id: u64,
}

impl Drop for CallbackRetireGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.tracker.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.active.iter().position(|&(id, _, _)| id == self.id) {
            guard.active.swap_remove(pos);
            self.tracker.cv.notify_all();
        }
    }
}

impl CallbackRetireTracker {
    pub(super) fn begin(&self, min_serial: u64) -> CallbackRetireGuard<'_> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = guard.next_id;
        guard.next_id = guard.next_id.wrapping_add(1);
        guard.active.push((id, min_serial, std::thread::current().id()));
        CallbackRetireGuard { tracker: self, id }
    }

    pub(super) fn wait(&self, target_serial: u64, deadline: Option<rune_core::time::Instant>) -> bool {
        let me = std::thread::current().id();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while guard.active.iter().any(|&(_, min_serial, tid)| min_serial <= target_serial && tid != me) {
            match deadline {
                None => guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner()),
                Some(end) => {
                    let Some(rem) = end.checked_duration_since(rune_core::time::now()) else {
                        return false;
                    };
                    if rem.is_zero() {
                        return false;
                    }
                    let (next, res) = self.cv.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
                    guard = next;
                    if res.timed_out() {
                        return !guard.active.iter().any(|&(_, min_serial, tid)| min_serial <= target_serial && tid != me);
                    }
                }
            }
        }
        true
    }
}
