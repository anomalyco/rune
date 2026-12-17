//! Process-wide D3D12 adapter/device registry (`adapter_luid`, `presenting_device`) and internal
//! Media Foundation decoded-frame handles (`DecodedPlanes`, `VideoFences`, `release_decoded`).

#![allow(unsafe_code)]

use rune_gpu::win_com::{ID3D12Device, ID3D12Fence, ID3D12Resource};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// One NV12 picture Rune's video decoder (`video::windows`) wrote into a shared texture it opened
/// on Rune's D3D12 device. Rune samples its two planes in place (`with_plane_slice`): no copy.
#[doc(hidden)]
pub struct DecodedPlanes {
    pub resource: ID3D12Resource,
    pub size: [u32; 2],
    pub fences: Arc<VideoFences>,
    /// The raw `ID3D12Device` the resource and fences were opened on.
    pub device: usize,
}

/// A decoder's two fences on Rune's D3D12 device: it signals `ready` once a picture is written;
/// Rune waits on it before drawing the picture and signals `release` with the same value after
/// the submission that drew it, when the decoder may write that texture again.
#[doc(hidden)]
pub struct VideoFences {
    pub ready: ID3D12Fence,
    pub release: ID3D12Fence,
}

/// The D3D12 device of the last window Rune made with D3D12, which video decoders open their
/// textures on.
static DEVICE: Mutex<Option<ID3D12Device>> = Mutex::new(None);

#[doc(hidden)]
pub fn presenting_device() -> Option<ID3D12Device> {
    crate::native_surface::lock::lock(&DEVICE).clone()
}

/// Forgets the last window's device once it is removed. Decoders opening a clip then wait for
/// the next one (`presenting_device` is None until a window notes it).
pub(crate) fn release_removed_device() {
    let mut device = crate::native_surface::lock::lock(&DEVICE);
    // SAFETY: a plain query on a device this slot holds.
    if device.as_ref().is_some_and(|d| unsafe { d.GetDeviceRemovedReason() }.is_err()) {
        *device = None;
    }
}

/// Counts the windows' D3D12 devices Rune made: it moves when one replaces a lost one, so what
/// was opened on the old device (a decoder's textures and fences) is opened again.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[doc(hidden)]
pub fn device_generation() -> u64 {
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
    let (Some(raw_dev), Some(luid)) = (device.try_raw_d3d12_device(), device.try_adapter_luid()) else {
        return;
    };
    ADAPTER_LUID.store(
        (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart),
        Ordering::Relaxed,
    );
    *crate::native_surface::lock::lock(&DEVICE) = Some(raw_dev.clone());
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// After the submission that drew a decoded picture: the decoder may write its texture again.
pub(crate) fn release_decoded(queue: &rune_gpu::Queue, planes: &DecodedPlanes, value: u64) {
    queue.signal_d3d12_fence(&planes.fences.release, value).ok();
}