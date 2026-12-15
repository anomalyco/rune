//! D3D12 producer acquire-fence opening, queue-wait submission, and off-UI-thread readiness wait.

#![allow(unsafe_code)]

use crate::native_surface::fence::{PollStatus, WaitStep};
use ::windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use ::windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Fence};
use ::windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use rune_gpu::hal::api::Dx12;

/// Separates cached acquire and release fences for the same surface so they never evict each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FenceRole {
    Acquire,
    Release,
}

/// Deferred `ID3D12CommandQueue::Wait` issued strictly before `pending_copy` submits.
pub(super) struct PendingWait {
    pub(super) surface: usize,
    pub(super) name: Option<String>,
    pub(super) fence: ID3D12Fence,
    pub(super) value: u64,
}

/// Checks non-blocking completion of `fence` against `value`, rejecting D3D12 device removal
/// (`GetCompletedValue() == u64::MAX`).
pub(super) fn is_fence_completed(fence: &ID3D12Fence, value: u64) -> Result<bool, String> {
    // SAFETY: `fence` is a live `ID3D12Fence` COM object opened on Rune's device.
    let completed = unsafe { fence.GetCompletedValue() };
    if completed == u64::MAX {
        return Err("D3D12 device removed while polling producer fence".into());
    }
    Ok(completed >= value)
}

/// Opens a shared `ID3D12Fence` from an owned NT `HANDLE` without consuming the caller's handle.
pub(super) fn open_handle_fence(
    device: &rune_gpu::Device,
    handle: &OwnedHandle,
) -> Result<ID3D12Fence, String> {
    // SAFETY: borrows the raw D3D12 device only for `OpenSharedHandle`.
    let hal = unsafe { device.as_hal::<Dx12>() }
        .ok_or_else(|| "shared textures need wgpu's D3D12 backend".to_string())?;
    let raw_dev: &ID3D12Device = hal.raw_device();
    let mut fence: Option<ID3D12Fence> = None;
    // SAFETY: `handle` is a live kernel handle owned by `OwnedHandle`; `OpenSharedHandle` takes
    // its own internal reference on success and does not close `handle`.
    unsafe { raw_dev.OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut fence) }
        .map_err(|e| format!("open shared acquire fence handle: {e}"))?;
    fence.ok_or_else(|| "open shared acquire fence handle: no object".into())
}

/// Issues `ID3D12CommandQueue::Wait` for every queued acquire fence before `queue.submit`.
/// Returns `(waited_named_keys, errors)` so callers can mark waited cached named fences for safe
/// GPU-ordered retirement.
pub(super) fn issue_queue_waits(
    queue: Option<&rune_gpu::Queue>,
    waits: Vec<PendingWait>,
) -> (Vec<(usize, String, ID3D12Fence)>, Vec<(usize, String)>) {
    if waits.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // SAFETY: borrows the raw D3D12 queue only to enqueue `Wait` ordered before the copy submit.
    let raw_queue = queue.and_then(|q| unsafe { q.as_hal::<Dx12>() });
    let mut waited_named = Vec::new();
    let mut errors = Vec::new();
    for wait in waits {
        let Some(hal) = raw_queue.as_ref() else {
            errors.push((wait.surface, "shared textures need wgpu's D3D12 backend".into()));
            continue;
        };
        // SAFETY: `wait.fence` is a live shared `ID3D12Fence` opened on this device and kept alive
        // by either the fence cache or `pending_retire` until the subsequent submit completes.
        if let Err(e) = unsafe { hal.as_raw().Wait(&wait.fence, wait.value) } {
            errors.push((wait.surface, format!("wait for producer fence: {e}")));
            continue;
        }
        if let Some(name) = wait.name {
            waited_named.push((wait.surface, name, wait.fence));
        }
    }
    (waited_named, errors)
}

/// RAII Win32 manual-reset event closed on `Drop`.
struct OwnedWinEvent(HANDLE);

// SAFETY: Win32 event `HANDLE`s are kernel objects safe to move across threads and wait on.
unsafe impl Send for OwnedWinEvent {}

impl Drop for OwnedWinEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateEventW` and is closed exactly once here.
        unsafe { CloseHandle(self.0) }.ok();
    }
}

struct SendFence(ID3D12Fence);

// SAFETY: `ID3D12Fence` COM objects are free-threaded per the D3D12 specification.
unsafe impl Send for SendFence {}

/// Builds an off-UI-thread polling step backed by `ID3D12Fence::SetEventOnCompletion`.
pub(super) fn make_wait_step(fence: ID3D12Fence, value: u64) -> WaitStep {
    let fence = SendFence(fence);
    let mut event: Option<OwnedWinEvent> = None;
    let mut armed = false;
    Box::new(move |timeout_ms| {
        match is_fence_completed(&fence.0, value) {
            Ok(true) => return PollStatus::Ready,
            Ok(false) => {}
            Err(msg) => return PollStatus::Failed(msg),
        }
        if timeout_ms == 0 {
            return PollStatus::Pending;
        }
        if event.is_none() {
            // SAFETY: creates an unnamed manual-reset Win32 event initially unsignaled.
            match unsafe { CreateEventW(None, true, false, None) } {
                Ok(h) => event = Some(OwnedWinEvent(h)),
                Err(e) => return PollStatus::Failed(format!("create producer fence event: {e}")),
            }
        }
        let Some(ev) = event.as_ref() else {
            return PollStatus::Pending;
        };
        if !armed {
            // SAFETY: `fence.0` and `ev.0` are live; `ev` stays alive until this closure drops
            // after completion or cancellation, and D3D12 references the handle safely inside the
            // runtime when signaling.
            if let Err(e) = unsafe { fence.0.SetEventOnCompletion(value, ev.0) } {
                return PollStatus::Failed(format!("D3D12 fence SetEventOnCompletion: {e}"));
            }
            armed = true;
        }
        // SAFETY: `ev.0` is a live owned Win32 event handle.
        if unsafe { WaitForSingleObject(ev.0, timeout_ms) } == WAIT_OBJECT_0 {
            match is_fence_completed(&fence.0, value) {
                Ok(true) => PollStatus::Ready,
                Ok(false) => PollStatus::Pending,
                Err(msg) => PollStatus::Failed(msg),
            }
        } else {
            PollStatus::Pending
        }
    })
}