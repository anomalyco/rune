//! Off-screen D3D12-to-D3D11 shared-texture ring and shared-fence plumbing for synchronized drag
//! resize, plus the narrow [`DragSeam`] trait isolating HWND-bound presentation and DComp calls.
//!
//! Non-compositor and idle-compositor apps render into the top-left `(width, height)` sub-rectangle of a capacited,
//! double-buffered shared texture ring (`RING_SLOTS = 2`, grown in 256 px steps) so ordinary
//! resize steps allocate zero D3D12/D3D11 textures or NT handles and D3D12 does not stall on the
//! immediately preceding frame's D3D11 copy.

#![allow(unsafe_code)]

use rune_gpu::d3d11_interop::{
    D3d11Device, SharedFence, create_d3d11_device_for_luid, create_shared_fence, d3d12_device_luid,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice3;
use windows::core::Interface;

mod ring;
#[cfg(test)]
mod test_support;

pub(crate) use ring::{DragSlot, DragTargetRing, SharedDragTarget};

/// Allocation granularity (in pixels) for capacited drag shared textures so drag steps inside the
/// allocated bounds create zero textures or shared handles.
pub(crate) const CAPACITY_STEP: u32 = 256;

/// Number of shared render-target slots in [`DragTargetRing`]. Two slots let D3D12 render frame
/// `N + 1` without waiting for D3D11 to finish copying frame `N`.
pub(crate) const RING_SLOTS: usize = 2;

/// Computes the shared texture capacity for `needed` under `max_dim`.
///
/// When `exact` is true (active compositors drawing their own content that may assume
/// `target.texture().size() == size`),
/// returns `needed` unchanged. Otherwise reuses `current` whenever it already covers `needed`,
/// and grows only the overflowing axis in [`CAPACITY_STEP`] increments with headroom, clamped to
/// `max_dim`.
pub(crate) fn grow_capacity(
    current: Option<(u32, u32)>,
    needed: (u32, u32),
    max_dim: u32,
    exact: bool,
) -> (u32, u32) {
    let max_dim = max_dim.max(1);
    let need_w = needed.0.clamp(1, max_dim);
    let need_h = needed.1.clamp(1, max_dim);
    if exact {
        return (need_w, need_h);
    }
    if let Some((cw, ch)) = current
        && cw >= need_w
        && ch >= need_h
    {
        return (cw, ch);
    }
    let grow_axis = |cur: u32, need: u32| -> u32 {
        if cur >= need {
            cur.min(max_dim)
        } else {
            need.saturating_add(CAPACITY_STEP)
                .next_multiple_of(CAPACITY_STEP)
                .min(max_dim)
                .max(need)
        }
    };
    let (cw, ch) = current.unwrap_or((0, 0));
    (grow_axis(cw, need_w), grow_axis(ch, need_h))
}

/// Pure reusability check for a cached `DragDevice`: rejects mismatched or removed D3D12/D3D11
/// devices and stale DXGI factories (`IDXGIFactory1::IsCurrent() == FALSE`).
pub(super) const fn drag_device_usable(
    same_d3d12: bool,
    d3d12_ok: bool,
    d3d11_ok: bool,
    factory_current: bool,
) -> bool {
    same_d3d12 && d3d12_ok && d3d11_ok && factory_current
}

/// Lazily created D3D11 device and cross-API fence pair bound to one Rune D3D12 device.
///
/// Created on the first resize step of a drag and dropped as soon as steady-state DirectComposition
/// presentation resumes so idle windows retain zero D3D11 memory. Fields drop in declaration
/// order: shared fences drop before `d3d11` so child COM references release before the device.
pub(crate) struct DragDevice {
    pub(super) ready: SharedFence,
    pub(super) release: SharedFence,
    pub(super) d3d11: D3d11Device,
    d3d12_raw: usize,
    /// Auto-reset Win32 event waited on once per drag (`BeginDrag`) to confirm the first D3D11
    /// `Present(0, 0)` blt finished on the GPU before detaching DirectComposition.
    fence_event: *mut std::ffi::c_void,
    next_ready: u64,
    last_release: u64,
}

impl Drop for DragDevice {
    fn drop(&mut self) {
        // SAFETY: `self.d3d11` stays live until the struct fields drop below. Any child swap chain
        // and shared textures (`DxgiDragSwapChain`, `DragTargetRing`) were dropped before
        // `DragDevice`; `ClearState` + `Flush` processes deferred D3D11 destructions and
        // `IDXGIDevice3::Trim` prompts DXGI/WDDM to reclaim internal driver memory immediately.
        unsafe {
            self.d3d11.context.ClearState();
            self.d3d11.context.Flush();
            if self.d3d11.device.GetDeviceRemovedReason().is_ok()
                && let Ok(dxgi_device) = self.d3d11.device.cast::<IDXGIDevice3>()
            {
                dxgi_device.Trim();
            }
        }
        if !self.fence_event.is_null() {
            // SAFETY: `fence_event` is an owned Win32 event handle created by `CreateEventW`.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.fence_event);
            }
            self.fence_event = std::ptr::null_mut();
        }
    }
}

impl DragDevice {
    /// Creates a D3D11 device on `device`'s exact DXGI adapter and a pair of shared fences
    /// (`ready`: D3D12 signals -> D3D11 waits; `release`: D3D11 signals -> D3D12 waits).
    pub(crate) fn for_wgpu(device: &rune_gpu::Device) -> Result<Self, String> {
        let (d3d12, luid) =
            d3d12_device_luid(device).ok_or_else(|| "drag resize sync requires D3D12".to_owned())?;
        let d3d11 = create_d3d11_device_for_luid(luid, false, false)?;
        let ready = create_shared_fence(&d3d12, &d3d11.device5)?;
        let release = create_shared_fence(&d3d12, &d3d11.device5)?;
        // SAFETY: creates an unnamed, unsignaled auto-reset Win32 event owned by `Self`.
        let fence_event = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
            )
        };
        if fence_event.is_null() {
            return Err("CreateEventW for drag resize sync fence failed".into());
        }
        let d3d12_raw = d3d12.as_raw() as usize;
        Ok(Self { d3d11, d3d12_raw, ready, release, fence_event, next_ready: 0, last_release: 0 })
    }

    /// Whether this D3D11 device matches `device`'s live D3D12 device and still holds a
    /// live D3D11 device and current DXGI factory.
    pub(crate) fn matches(&self, device: &rune_gpu::Device) -> bool {
        let Some((d3d12, _)) = d3d12_device_luid(device) else { return false };
        let same_d3d12 = d3d12.as_raw() as usize == self.d3d12_raw;
        // SAFETY: plain status query on the live D3D12 COM device.
        let d3d12_ok = same_d3d12 && unsafe { d3d12.GetDeviceRemovedReason() }.is_ok();
        // SAFETY: plain status query on the live D3D11 COM device.
        let d3d11_ok = d3d12_ok && unsafe { self.d3d11.device.GetDeviceRemovedReason() }.is_ok();
        // SAFETY: plain status query on the live DXGI factory.
        let factory_current = d3d11_ok && unsafe { self.d3d11.factory.IsCurrent() }.as_bool();
        drag_device_usable(same_d3d12, d3d12_ok, d3d11_ok, factory_current)
    }

    /// Orders subsequent D3D12 work on `queue` after D3D11 finished reading the target slot
    /// (`release_value == 0` when the slot has never been read yet).
    pub(crate) fn wait_before_d3d12(&self, queue: &rune_gpu::Queue, release_value: u64) -> Result<(), String> {
        if release_value == 0 {
            return Ok(());
        }
        // SAFETY: accesses only the raw D3D12 command queue to enqueue a GPU wait on our live
        // shared fence.
        let hal = unsafe { queue.as_hal::<rune_gpu::hal::api::Dx12>() }
            .ok_or_else(|| "drag resize sync requires D3D12 queue".to_owned())?;
        // SAFETY: `self.release.d3d12` was created on this queue's device.
        unsafe { hal.as_raw().Wait(&self.release.d3d12, release_value) }
            .map_err(|e| d3d_err("D3D12 queue wait on release fence", &e))
    }

    /// Signals the shared `ready` fence on `queue` after D3D12 submitted a drag frame, returning
    /// the monotonic fence value D3D11 must wait on before reading the shared texture.
    pub(crate) fn signal_after_d3d12(&mut self, queue: &rune_gpu::Queue) -> Result<u64, String> {
        self.next_ready += 1;
        let value = self.next_ready;
        // SAFETY: accesses only the raw D3D12 command queue to enqueue a GPU signal on our live
        // shared fence.
        let hal = unsafe { queue.as_hal::<rune_gpu::hal::api::Dx12>() }
            .ok_or_else(|| "drag resize sync requires D3D12 queue".to_owned())?;
        // SAFETY: `self.ready.d3d12` was created on this queue's device.
        unsafe { hal.as_raw().Signal(&self.ready.d3d12, value) }
            .map_err(|e| d3d_err("D3D12 queue signal on ready fence", &e))?;
        Ok(value)
    }

    /// Advances and returns the next release-fence value for D3D11 to signal after copying the
    /// shared texture.
    pub(super) fn next_release_value(&mut self) -> u64 {
        self.last_release += 1;
        self.last_release
    }

    /// Enqueues a post-present fence signal on the D3D11 immediate context and flushes it so the
    /// caller can wait for a copy-model `Present(0, 0)` blt into the HWND redirection surface to
    /// complete on the GPU before detaching DirectComposition (`BeginDrag` only).
    pub(super) fn signal_post_present(&mut self) -> Result<u64, String> {
        let value = self.next_release_value();
        // SAFETY: `self.release.d3d11` was opened on this live D3D11 device.
        unsafe {
            self.d3d11
                .context
                .Signal(&self.release.d3d11, value)
                .map_err(|e| d3d_err("D3D11 post-present signal", &e))?;
            self.d3d11.context.Flush();
        }
        Ok(value)
    }

    /// Blocks on the CPU (up to a bounded safety timeout) until the D3D11 release fence reaches
    /// `value`. Used once per drag (`BeginDrag`) right before `detach_dcomp` so DWM never reveals
    /// a stale redirection surface from a previous drag or startup frame before the first drag
    /// frame's `Present(0, 0)` blt has completed on the GPU.
    pub(super) fn wait_for_release(&self, value: u64) -> Result<(), String> {
        use crate::window::resize_sync::{FenceWaitOutcome, wait_for_fence_value};
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{ResetEvent, WaitForSingleObject};

        const WAIT_TIMEOUT_MS: u32 = 1_000;
        let start = crate::time::now();
        // SAFETY: `self.release.d3d11` and `self.fence_event` are owned by `self` and live for
        // the duration of this synchronous wait. `ResetEvent` runs strictly before
        // `SetEventOnCompletion` and every wakeup re-checks `GetCompletedValue() >= value` so a
        // late completion from an earlier timed-out wait never wakes a subsequent resize early.
        wait_for_fence_value(
            value,
            WAIT_TIMEOUT_MS,
            || unsafe { self.release.d3d11.GetCompletedValue() },
            || unsafe {
                let _ = ResetEvent(self.fence_event);
            },
            |target| {
                // SAFETY: `self.release.d3d11` and `self.fence_event` stay alive for the synchronous wait.
                unsafe {
                    self.release
                        .d3d11
                        .SetEventOnCompletion(target, windows::Win32::Foundation::HANDLE(self.fence_event))
                }
                .map_err(|e| d3d_err("D3D11 release fence SetEventOnCompletion", &e))
            },
            |remaining_ms| match unsafe { WaitForSingleObject(self.fence_event, remaining_ms) } {
                WAIT_OBJECT_0 => FenceWaitOutcome::Signaled,
                WAIT_TIMEOUT => FenceWaitOutcome::TimedOut,
                other => FenceWaitOutcome::Failed(other),
            },
            || start.elapsed().as_millis().min(u32::MAX as u128) as u32,
        )
    }

}

/// Maps Rune's swap-chain target formats to their DXGI equivalents.
pub(crate) fn dxgi_format_for(format: rune_gpu::TextureFormat) -> Result<DXGI_FORMAT, String> {
    match format {
        rune_gpu::TextureFormat::Bgra8Unorm => Ok(DXGI_FORMAT_B8G8R8A8_UNORM),
        rune_gpu::TextureFormat::Bgra8UnormSrgb => Ok(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB),
        rune_gpu::TextureFormat::Rgba8Unorm => Ok(DXGI_FORMAT_R8G8B8A8_UNORM),
        rune_gpu::TextureFormat::Rgba8UnormSrgb => Ok(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
        other => Err(unsupported_format(other)),
    }
}

/// [`dxgi_format_for`]'s refusal, outlined so the format match stays a small jump table.
#[cold]
#[inline(never)]
fn unsupported_format(format: rune_gpu::TextureFormat) -> String {
    format!("drag resize sync does not support surface format {format:?}")
}

/// `what: e` for a failed D3D call, outlined so the fence and copy paths stay small.
#[cold]
#[inline(never)]
fn d3d_err(what: &str, e: &dyn std::fmt::Display) -> String {
    format!("{what}: {e}")
}

/// Narrow seam isolating the HWND-bound presentation and DirectComposition calls so the state
/// machine, D3D12/D3D11 shared target ring, frame telemetry, and lifecycle cleanup can be tested
/// off screen with a fake.
pub(super) trait DragSeam {
    fn present_shared(
        &mut self,
        drag: &mut DragDevice,
        target: &SharedDragTarget,
        copy_size: (u32, u32),
        ready_value: u64,
        wait_for_present: bool,
    ) -> Result<u64, String>;
    fn dwm_frame_count(&mut self) -> Option<u64>;
    fn detach_dcomp(&mut self) -> Result<(), String>;
    fn attach_dcomp(&mut self) -> Result<(), String>;
    fn set_valid_rects_active(&mut self, active: bool);
    fn release_swap_chain(&mut self);
}
