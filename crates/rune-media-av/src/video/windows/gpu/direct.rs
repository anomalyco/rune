//! Windows 11+ native D3D12 Media Foundation zero-copy sample wrapping.
//!
//! When `IMFDXGIDeviceManager::ResetDevice` receives Rune's `ID3D12Device` and the decoder MFT
//! advertises `MF_SA_D3D12_AWARE`, `IMFSourceReader::ReadSample` can hand back an `IMFDXGIBuffer`
//! wrapping an `ID3D12Resource` directly on Rune's device alongside an
//! `IMFD3D12SynchronizationObjectCommands` (`MF_D3D12_SYNCHRONIZATION_OBJECT`). Eligible
//! single-slice 2D `NV12`/`P010` resources are sampled in place with no `Ring::copy`, forwarding
//! the clean-aperture crop via `CropRect`. Any ineligible resource (multi-slice array, non-zero
//! subresource, `DENY_SHADER_RESOURCE`, missing sync object, etc.) fails closed to the D3D11
//! shared-ring copy path.
//!
//! `Auto` mode requires `MF_SA_D3D12_AWARE != 0` on the selected decoder MFT (override with
//! `RUNE_VIDEO_DECODE=d3d12` for testing): on Windows 11, the inbox H.264 decoder does not set
//! `MF_SA_D3D12_AWARE`, and forcing it onto `ID3D12Device` can hang or trigger D3D12 debug-layer
//! `COMMAND_ALLOCATOR_SYNC` / `OBJECT_DELETED_WHILE_STILL_IN_USE` errors inside Media Foundation's
//! own internal queue during `IMFSourceReader` teardown on 1080p clips.

#![allow(unsafe_code)]

use super::super::mf::{self, Picture};
use super::Device;
use crate::frame::CropRect;
use crate::native_surface::Format;
use crate::native_surface::windows::{
    D3d12SampleSync, DecodedPlanes, VideoFences, is_direct_sample_eligible,
};
use crate::win_com::mf::{
    IMFD3D12SynchronizationObjectCommands, IMFDXGIBuffer, IMFSample,
    MF_D3D12_SYNCHRONIZATION_OBJECT,
};
use rune_gpu::win_com::{
    ComInterface, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, DXGI_FORMAT, DxWrapper,
    ID3D12CommandQueue, ID3D12Resource, hr_message,
};
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum queued pictures ahead of the screen while holding decoder-owned D3D12 `IMFSample`s.
pub(in super::super) const DIRECT_AHEAD: usize = 2;

/// Hard cap on concurrently retained decoder-owned D3D12 `IMFSample`s (on screen + in flight +
/// queued) so paused or queued frames cannot starve Media Foundation's bounded decoder pool.
pub(in super::super) const MAX_DIRECT_RETAINED: usize = 3;

/// Whether this host is Windows 11+ (build `>= 22000`) and `mfplat.dll` exposes the D3D12 Media
/// Foundation synchronization API. Windows 10 builds are excluded because earlier Windows 10 MF
/// D3D12 releases leaked internal `ID3D12Fence` objects on reader teardown.
pub(in super::super) fn mf_supports_d3d12() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        if !is_windows_11_or_newer() {
            return false;
        }
        let Some(plat) = mf::system_library("mfplat.dll") else {
            return false;
        };
        // SAFETY: plain symbol presence check on a loaded System32 module.
        unsafe { GetProcAddress(plat, c"MFCreateD3D12SynchronizationObject".as_ptr().cast()) }
            .is_some()
    })
}

fn is_windows_11_or_newer() -> bool {
    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    type RtlGetVersion = unsafe extern "system" fn(*mut OsVersionInfoW) -> i32;
    let Some(ntdll) = mf::system_library("ntdll.dll") else {
        return false;
    };
    // SAFETY: `RtlGetVersion` is resolved from System32 `ntdll.dll` with its documented ABI and
    // given a properly sized, initialized `RTL_OSVERSIONINFOW`.
    unsafe {
        let Some(rtl_get_version) = mf::symbol::<RtlGetVersion>(ntdll, c"RtlGetVersion") else {
            return false;
        };
        let mut info = OsVersionInfoW {
            size: size_of::<OsVersionInfoW>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd: [0; 128],
        };
        rtl_get_version(&mut info) == 0 && (info.major > 10 || (info.major == 10 && info.build >= 22_000))
    }
}

/// Fail-closed check for whether a D3D12 decoder output resource can be sampled in place as two
/// `texture_2d<f32>` plane views without copying into the shared ring.
pub(in super::super) fn is_d3d12_sample_eligible(
    desc: &D3D12_RESOURCE_DESC,
    subresource: u32,
    format: Format,
    expected_dxgi: DXGI_FORMAT,
    crop: (u32, u32, u32, u32),
) -> bool {
    if desc.Format != expected_dxgi {
        return false;
    }
    let Ok(w) = u32::try_from(desc.Width) else {
        return false;
    };
    let h = desc.Height;
    let max = super::super::machine::MAX_MF_VIDEO_DIM;
    if !(2..=max).contains(&w)
        || !(2..=max).contains(&h)
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
    {
        return false;
    }
    if crop.0.checked_add(crop.2).is_none_or(|r| r > w)
        || crop.1.checked_add(crop.3).is_none_or(|b| b > h)
    {
        return false;
    }
    is_direct_sample_eligible(
        format,
        desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        u32::from(desc.DepthOrArraySize),
        subresource,
        u32::from(desc.MipLevels),
        desc.SampleDesc.Count,
        desc.Flags.0,
        desc.Layout.0,
    )
}

/// Tracks the bounded count of live decoder-owned D3D12 `IMFSample`s for one player.
#[derive(Default)]
pub(in super::super) struct DirectPool {
    retained: Arc<AtomicUsize>,
}

impl DirectPool {
    pub(in super::super) fn new() -> Self {
        Self::default()
    }

    /// Whether another decoder sample may be retained without exceeding [`MAX_DIRECT_RETAINED`].
    pub(in super::super) fn can_retain(&self) -> bool {
        self.retained.load(Ordering::Acquire) < MAX_DIRECT_RETAINED
    }

    #[cfg(test)]
    pub(in super::super) fn retained(&self) -> usize {
        self.retained.load(Ordering::Acquire)
    }

    /// Wraps `sample`'s D3D12 resource for direct sampling, or returns a short reason to fail
    /// closed back to the D3D11 shared-ring copy path.
    pub(in super::super) fn try_wrap(
        &self,
        sample: &IMFSample,
        device: &Device,
        fences: &Arc<VideoFences>,
        picture: &Picture,
        expected_dxgi: DXGI_FORMAT,
    ) -> Result<Arc<DecodedPlanes>, &'static str> {
        // SAFETY: COM reads on a live `IMFSample` owned by the calling decoder thread.
        let (resource, subresource, commands) = unsafe {
            let buffer = sample.GetBufferByIndex(0).map_err(|_| "missing sample buffer")?;
            let dxgi = buffer.cast::<IMFDXGIBuffer>().map_err(|_| "sample buffer is not DXGI")?;
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D12Resource::IID, &mut raw)
                .map_err(|_| "sample buffer has no ID3D12Resource")?;
            let resource =
                ID3D12Resource::from_raw_opt(raw).ok_or("null ID3D12Resource in sample")?;
            let subresource = dxgi.GetSubresourceIndex().map_err(|_| "missing subresource index")?;
            let mut sync_raw = std::ptr::null_mut();
            dxgi.GetUnknown(
                &MF_D3D12_SYNCHRONIZATION_OBJECT,
                &IMFD3D12SynchronizationObjectCommands::IID,
                &mut sync_raw,
            )
            .map_err(|_| "missing MF_D3D12_SYNCHRONIZATION_OBJECT")?;
            let commands = IMFD3D12SynchronizationObjectCommands::from_raw_opt(sync_raw)
                .ok_or("null MF_D3D12_SYNCHRONIZATION_OBJECT")?;
            (resource, subresource, commands)
        };
        // SAFETY: plain descriptor query on a live `ID3D12Resource`.
        let desc = unsafe { resource.GetDesc() };
        if !is_d3d12_sample_eligible(&desc, subresource, picture.format, expected_dxgi, picture.crop)
        {
            return Err("D3D12 decoder resource is not eligible for direct sampling");
        }
        let (w, h) = (desc.Width as u32, desc.Height);
        let (cx, cy, cw, ch) = picture.crop;
        let crop = ((cx, cy, cw, ch) != (0, 0, w, h)).then(|| CropRect::new(cx, cy, cw, ch));
        self.retained.fetch_add(1, Ordering::AcqRel);
        let guard: Arc<dyn D3d12SampleSync> = Arc::new(DirectSampleGuard {
            commands: Some(commands),
            sample: Some(sample.clone()),
            state: Mutex::new(SyncState { waited: false, queue: None }),
            retained: Arc::clone(&self.retained),
        });
        Ok(Arc::new(DecodedPlanes {
            resource,
            size: [w, h],
            format: picture.format,
            crop,
            fences: Some(Arc::clone(fences)),
            d3d12_sync: Some(guard),
            device: device.d3d12.as_raw() as usize,
        }))
    }
}

struct SyncState {
    waited: bool,
    /// Raw free-threaded `ID3D12CommandQueue` COM handle (not `rune_gpu::Queue`, so no
    /// `Queue -> callback -> Frame -> Queue` reference cycle).
    queue: Option<ID3D12CommandQueue>,
}

/// Keeps a direct-sampled `IMFSample` alive until every GPU submission reading it completes, then
/// enqueues `EnqueueResourceRelease` before returning the sample to Media Foundation's pool.
struct DirectSampleGuard {
    commands: Option<IMFD3D12SynchronizationObjectCommands>,
    sample: Option<IMFSample>,
    state: Mutex<SyncState>,
    retained: Arc<AtomicUsize>,
}

// SAFETY: Media Foundation D3D12 samples and `IMFD3D12SynchronizationObjectCommands` are created
// in the MTA and backed by free-threaded D3D12 resources/fences; every method call on `commands`
// is serialized by `state`'s `Mutex`, and `sample` is only released once in `Drop`.
unsafe impl Send for DirectSampleGuard {}
// SAFETY: all interior mutation and COM calls on `commands` are serialized by `state`.
unsafe impl Sync for DirectSampleGuard {}

impl D3d12SampleSync for DirectSampleGuard {
    fn enqueue_ready_wait(&self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let mut state = crate::lock::lock(&self.state);
        if !state.waited
            && let Some(commands) = &self.commands
        {
            // SAFETY: `commands` and `queue` are live COM objects on Rune's D3D12 device;
            // serialized by `self.state`.
            unsafe { commands.EnqueueResourceReadyWait(queue) }
                .map_err(|e| format!("wait for D3D12 decoder sample: {}", hr_message(e)))?;
            state.waited = true;
        }
        state.queue = Some(queue.clone());
        Ok(())
    }

    fn note_submitted(&self, queue: &ID3D12CommandQueue) {
        let mut state = crate::lock::lock(&self.state);
        state.queue = Some(queue.clone());
    }
}

impl Drop for DirectSampleGuard {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        if state.waited
            && let (Some(commands), Some(queue)) = (&self.commands, state.queue.take())
        {
            // SAFETY: every GPU submission sampling `self.sample` has completed before the last
            // `Arc<DecodedPlanes>` drops; enqueue release strictly before releasing `self.sample`.
            if let Err(e) = unsafe { commands.EnqueueResourceRelease(&queue) }
                && super::super::decoder::logging()
            {
                super::super::decoder::log!("EnqueueResourceRelease failed: {}", hr_message(e));
            }
        }
        // Release the sync object and `IMFSample` back to MF before decrementing `retained` so
        // the decoder never pulls a new sample ahead of the pool return.
        drop(self.commands.take());
        drop(self.sample.take());
        self.retained.fetch_sub(1, Ordering::AcqRel);
    }
}
