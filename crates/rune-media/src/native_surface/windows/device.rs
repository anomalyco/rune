//! Process-wide D3D12 adapter/device registry (`adapter_luid`, `presenting_device`) and internal
//! Media Foundation decoded-frame handles (`DecodedPlanes`, `VideoFences`, `release_decoded`).

#![allow(unsafe_code)]

use ::windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Fence, ID3D12Resource};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use rune_gpu::hal::api::Dx12;

/// One NV12 picture Rune's video decoder (`video::windows`) wrote into a shared texture it opened
/// on Rune's D3D12 device. Rune samples its two planes in place (`with_plane_slice`): no copy.
#[cfg_attr(not(feature = "windows-media"), allow(dead_code))]
pub(crate) struct DecodedPlanes {
    pub(crate) resource: ID3D12Resource,
    pub(crate) size: [u32; 2],
    pub(crate) fences: Arc<VideoFences>,
    /// The raw `ID3D12Device` the resource and fences were opened on.
    pub(crate) device: usize,
}

/// A decoder's two fences on Rune's D3D12 device: it signals `ready` once a picture is written;
/// Rune waits on it before drawing the picture and signals `release` with the same value after
/// the submission that drew it, when the decoder may write that texture again.
#[cfg_attr(not(feature = "windows-media"), allow(dead_code))]
pub(crate) struct VideoFences {
    pub(crate) ready: ID3D12Fence,
    pub(crate) release: ID3D12Fence,
}

/// The D3D12 device of the last window Rune made with D3D12, which video decoders open their
/// textures on.
static DEVICE: Mutex<Option<ID3D12Device>> = Mutex::new(None);

#[cfg(feature = "windows-media")]
pub(crate) fn presenting_device() -> Option<ID3D12Device> {
    crate::lock::lock(&DEVICE).clone()
}

/// Forgets the last window's device once it is removed. Decoders opening a clip then wait for
/// the next one (`presenting_device` is None until a window notes it).
pub(crate) fn release_removed_device() {
    let mut device = crate::lock::lock(&DEVICE);
    // SAFETY: a plain query on a device this slot holds.
    if device.as_ref().is_some_and(|d| unsafe { d.GetDeviceRemovedReason() }.is_err()) {
        *device = None;
    }
}

/// Counts the windows' D3D12 devices Rune made: it moves when one replaces a lost one, so what
/// was opened on the old device (a decoder's textures and fences) is opened again.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "windows-media")]
pub(crate) fn device_generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

static ADAPTER_LUID: AtomicU64 = AtomicU64::new(0);

/// The LUID (`HighPart`, `LowPart`) of the adapter Rune last made a window's device on, once it
/// has made one with D3D12: a producer of shared textures renders on it so Rune can open them.
/// Chromium takes it as `--use-adapter-luid=HIGH,LOW`.
pub fn adapter_luid() -> Option<(i32, u32)> {
    let luid = ADAPTER_LUID.load(Ordering::Relaxed);
    (luid != 0).then_some(((luid >> 32) as i32, luid as u32))
}

/// Remembers `device`'s adapter for [`adapter_luid`]; nothing off D3D12.
pub(crate) fn note_adapter(device: &rune_gpu::Device) {
    // SAFETY: the raw device is only asked for its LUID.
    let Some(hal) = (unsafe { device.as_hal::<Dx12>() }) else { return };
    // SAFETY: a plain query on the live device.
    let luid = unsafe { hal.raw_device().GetAdapterLuid() };
    ADAPTER_LUID.store(
        (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart),
        Ordering::Relaxed,
    );
    *crate::lock::lock(&DEVICE) = Some(hal.raw_device().clone());
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// After the submission that drew a decoded picture: the decoder may write its texture again.
pub(crate) fn release_decoded(queue: &rune_gpu::Queue, planes: &DecodedPlanes, value: u64) {
    // SAFETY: the raw queue only gets a signal, ordered after work wgpu already submitted.
    if let Some(raw) = unsafe { queue.as_hal::<Dx12>() } {
        // SAFETY: as above; the fence is live and belongs to this device.
        unsafe { raw.as_raw().Signal(&planes.fences.release, value) }.ok();
    }
}