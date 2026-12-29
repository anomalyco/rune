//! Where decoded pictures live on the GPU. Media Foundation decodes on a D3D11 device (its DXVA
//! decoders take a DXGI device manager), made once per process on the adapter Rune draws with.
//! Each player keeps a small ring of shared NV12 textures: the decoder's output is copied into a
//! free one on the GPU, the copy signals a fence, and Rune's D3D12 device samples the texture in
//! place (`native_surface::windows::DecodedPlanes`). Pictures never pass through the CPU.

#![allow(unsafe_code)]

mod direct;

pub(super) use direct::{DIRECT_AHEAD, DirectPool, mf_supports_d3d12};

use super::mf::{self, Picture};
use crate::lock::lock;
use crate::native_surface::Format;
use crate::native_surface::windows::{DecodedPlanes, VideoFences, device_generation, presenting_device};
use std::sync::{Arc, Mutex, OnceLock};
use rune_gpu::win_com::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D12_FENCE_FLAG_NONE, DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
    DxWrapper, HResult, ID3D11Device, ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11Texture2D, ID3D12Device, ID3D12Fence, ID3D12Resource, IDXGIResource1, SendCom,
    hr_message,
};
use crate::win_com::mf::IMFDXGIDeviceManager;
use rune_win32::Win32::Foundation::{CloseHandle, GENERIC_ALL, LUID};

/// Pictures a player's ring holds: the few the decoder runs ahead, the one on screen, one the GPU
/// may still be reading and a spare.
pub(super) const RING: usize = 6;

/// The D3D11 device decoders share, on the adapter of Rune's D3D12 device.
pub(super) struct Device {
    pub device: ID3D11Device,
    pub context: Arc<Mutex<SendCom<ID3D11DeviceContext4>>>,
    device5: ID3D11Device5,
    /// Rune's device, which opens the ring's textures and owns the fences.
    pub d3d12: ID3D12Device,
    luid: LUID,
    /// `device_generation` when `d3d12` was Rune's device: a ring made on an older one is
    /// checked against the current device (`Ring::stale`).
    generation: u64,
    /// Cached probe of whether shared NT-handle `DXGI_FORMAT_P010` textures open on `d3d12`.
    p010: OnceLock<bool>,
}

static DEVICE: Mutex<Option<Arc<Device>>> = Mutex::new(None);

/// The decoders' D3D11 device, made on first use and kept; None when Rune draws without D3D12
/// or the adapter can't make one (decoding then runs on the CPU).
pub(super) fn device() -> Result<Arc<Device>, String> {
    crate::native_surface::register_removed_device_hook(release_removed_device);
    // The generation first: a device made after this read makes the result stale at once.
    let generation = device_generation();
    let d3d12 = presenting_device().ok_or("no D3D12 device draws a window")?;
    // SAFETY: a plain query on a live device.
    let luid = unsafe { d3d12.GetAdapterLuid() };
    let mut slot = lock(&DEVICE);
    if let Some(device) = slot.as_ref().filter(|d| d.luid.LowPart == luid.LowPart && d.luid.HighPart == luid.HighPart) {
        if device.d3d12.as_raw() == d3d12.as_raw() && device.generation == generation {
            return Ok(device.clone());
        }
        if device.d3d12.as_raw() == d3d12.as_raw() {
            // Only the count moved (another window noted the same device).
            let current = Arc::new(Device { device: device.device.clone(), context: device.context.clone(), device5: device.device5.clone(), d3d12, luid, generation, p010: device.p010.clone() });
            let prev = slot.replace(current.clone());
            drop(slot);
            drop(prev);
            return Ok(current);
        }
        // Rune replaced a lost device. Whatever lost it (a removed device, a driver update, a
        // TDR) leaves the decoders' D3D11 device unusable too, so everything is made again.
    }
    let device = Arc::new(make(d3d12, luid, generation)?);
    let prev = slot.replace(device.clone());
    drop(slot);
    drop(prev);
    Ok(device)
}

/// Drops the kept decoder device once Rune's device under it is removed: it holds that device.
/// Decoders still holding their own reference let go as they see the loss (`lost_since`).
fn release_removed_device() {
    let removed = {
        let mut slot = lock(&DEVICE);
        // SAFETY: a plain query on a device this slot holds.
        if slot.as_ref().is_some_and(|d| unsafe { d.d3d12.GetDeviceRemovedReason() }.is_err()) {
            slot.take()
        } else {
            None
        }
    };
    drop(removed);
}

/// Rune's device was replaced since `generation`, or the one it presents with is removed.
pub(super) fn lost_since(generation: u64) -> bool {
    // SAFETY: a plain query on a live device.
    device_generation() != generation || presenting_device().is_some_and(|d| unsafe { d.GetDeviceRemovedReason() }.is_err())
}

fn make(d3d12: ID3D12Device, luid: LUID, generation: u64) -> Result<Device, String> {
    let d3d11 = rune_gpu::d3d11_interop::create_d3d11_device_for_luid(luid, true, true)?;
    // SAFETY: `d3d11.context` is created with `multithread = true` and every direct access is
    // serialized through the surrounding `Mutex` shared via `Arc`.
    let context = Arc::new(Mutex::new(unsafe { SendCom::from_wrapper(d3d11.context) }));
    Ok(Device { device: d3d11.device, context, device5: d3d11.device5, d3d12, luid, generation, p010: OnceLock::new() })
}

impl Device {
    /// A DXGI device manager over the D3D11 device, for one reader.
    pub(super) fn manager(&self, lib: &mf::Library) -> Result<IMFDXGIDeviceManager, String> {
        let (manager, token) = lib.device_manager()?;
        // SAFETY: hands the manager a reference to the live D3D11 device.
        unsafe { manager.ResetDevice(&self.device, token) }.map_err(hr_message)?;
        Ok(manager)
    }

    /// A DXGI device manager over Rune's D3D12 device (Windows 11+ native MF D3D12 decode).
    pub(super) fn d3d12_manager(&self, lib: &mf::Library) -> Result<IMFDXGIDeviceManager, String> {
        if !mf_supports_d3d12() {
            return Err("Media Foundation D3D12 requires Windows 11 or newer".into());
        }
        let (manager, token) = lib.device_manager()?;
        // SAFETY: hands the manager a reference to Rune's live `ID3D12Device`.
        unsafe { manager.ResetDevice(&self.d3d12, token) }.map_err(hr_message)?;
        Ok(manager)
    }

    /// Whether this adapter can create a shared NT-handle `DXGI_FORMAT_P010` shader-resource
    /// texture on D3D11 and open it on Rune's D3D12 device. Probed lazily and cached per device.
    pub(super) fn supports_p010(&self) -> bool {
        *self.p010.get_or_init(|| create_shared_texture(self, 16, 16, DXGI_FORMAT_P010).is_ok())
    }
}

/// Maps a decoded biplanar [`Format`] to its D3D11/D3D12 `DXGI_FORMAT`.
pub(super) const fn dxgi_format_for(format: Format) -> DXGI_FORMAT {
    match format {
        Format::P010Video | Format::P010Full => DXGI_FORMAT_P010,
        _ => DXGI_FORMAT_NV12,
    }
}

/// `{what}: {message}` for a failed Direct3D/DXGI call, outlined off the per-picture paths
/// (`Layer::blit`/`Layer::present`) and slot setup.
#[cold]
#[inline(never)]
pub(super) fn hr_err_cold(what: &str, err: &HResult) -> String {
    format!("{what}: {}", hr_message(*err))
}

/// A slot's `value` once its picture is known never to reach Rune (`Ring::unread`), or before
/// it has held one.
pub(super) const UNREAD: u64 = 0;

/// Whether a slot can take a new picture: only the ring holds its last one (`holders`), and
/// Rune's draw of that one or of a later one is done (`released`), or none will ever come.
pub(super) fn writable(holders: usize, value: u64, released: u64) -> bool {
    holders == 1 && (value == UNREAD || released >= value)
}

/// Advances the ready-fence sequence and records `next` on `slot_value` only when D3D11 accepted
/// `Signal`; on failure both stay unchanged so callers never queue a D3D12 wait on an unsignaled
/// fence value.
fn publish_slot(
    seq: &mut u64,
    slot_value: &mut u64,
    next: u64,
    signaled: Result<(), HResult>,
) -> Result<u64, String> {
    signaled.map_err(|e| hr_err_cold("signal video fence", &e))?;
    *seq = next;
    *slot_value = next;
    Ok(next)
}

/// One texture of the ring.
struct Slot {
    texture: ID3D11Texture2D,
    planes: Arc<DecodedPlanes>,
    /// The fence value of the picture last written into it.
    value: u64,
}

/// Minimum `upload_scratch` capacity kept before hysteresis shrinking kicks in.
const UPLOAD_SCRATCH_MIN_CAP: usize = 256 * 1024;

/// Packs separate NV12 luma (`y`) and interleaved chroma (`uv`) planes into `scratch` as one
/// contiguous `[Y | UV]` block, reusing capacity and shrinking only when capacity exceeds
/// `max(need * 2, 256 KiB)`.
fn pack_nv12_into(scratch: &mut Vec<u8>, y: &[u8], uv: &[u8]) {
    let need = y.len().saturating_add(uv.len());
    scratch.clear();
    if scratch.capacity() > need.saturating_mul(2).max(UPLOAD_SCRATCH_MIN_CAP) {
        scratch.shrink_to(need);
    }
    scratch.reserve(need);
    scratch.extend_from_slice(y);
    scratch.extend_from_slice(uv);
}

/// A player's shared NV12 or P010 textures, the size of its pictures.
pub(super) struct Ring {
    device: Arc<Device>,
    slots: Vec<Slot>,
    fences: Arc<VideoFences>,
    ready: ID3D11Fence,
    value: u64,
    crop: (u32, u32, u32, u32),
    format: Format,
    dxgi_format: DXGI_FORMAT,
    /// Reusable `[Y | UV]` staging buffer for synchronous software-decoded `UpdateSubresource` uploads.
    upload_scratch: Vec<u8>,
}

impl Ring {
    /// The decoders' device this ring's textures are on.
    pub(super) fn device(&self) -> Arc<Device> {
        self.device.clone()
    }

    pub(super) fn fences(&self) -> &Arc<VideoFences> {
        &self.fences
    }

    pub(super) fn dxgi_format(&self) -> DXGI_FORMAT {
        self.dxgi_format
    }

    #[cfg(test)]
    pub(super) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Rune made a new device since this ring opened its textures and fences on the old one.
    pub(super) fn stale(&self) -> bool {
        self.device.generation != device_generation()
    }

    /// Takes `device` when it's the device this ring opened its textures on (only the count
    /// moved); false when the ring must be made again.
    pub(super) fn adopt(&mut self, device: &Arc<Device>) -> bool {
        let same = device.d3d12.as_raw() == self.device.d3d12.as_raw();
        if same {
            self.device = device.clone();
        }
        same
    }

    pub(super) fn new(device: Arc<Device>, picture: &Picture) -> Result<Self, String> {
        let shared = rune_gpu::d3d11_interop::create_shared_fence(&device.d3d12, &device.device5)?;
        // SAFETY: plain non-shared D3D12 fence on Rune's live device.
        let release: ID3D12Fence = unsafe { device.d3d12.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| hr_err_cold("fence", &e))?;
        let fences = Arc::new(VideoFences { ready: shared.d3d12, release });
        let format = picture.format;
        Ok(Self {
            device,
            slots: Vec::with_capacity(RING),
            fences,
            ready: shared.d3d11,
            value: 0,
            crop: picture.crop,
            format,
            dxgi_format: dxgi_format_for(format),
            upload_scratch: Vec::new(),
        })
    }

    /// Whether a picture could be written now: a slot is free, or there's room for another.
    pub(super) fn free(&self) -> bool {
        self.slots.len() < RING || self.reusable().is_some()
    }

    /// A slot no picture on screen, in a queue or in flight on the GPU uses.
    fn reusable(&self) -> Option<usize> {
        // SAFETY: a plain read of the fence's value.
        let released = unsafe { self.fences.release.GetCompletedValue() };
        self.slots.iter().position(|s| writable(Arc::strong_count(&s.planes), s.value, released))
    }

    /// A free slot, made when every made one is busy and the ring isn't full: a clip that shows
    /// one picture (a paused clip, a poster) makes one texture, not the whole ring.
    pub(super) fn take(&mut self) -> Result<Option<usize>, String> {
        if let Some(i) = self.reusable() {
            return Ok(Some(i));
        }
        if self.slots.len() == RING {
            return Ok(None);
        }
        let (_, _, w, h) = self.crop;
        self.slots.push(slot(&self.device, &self.fences, w, h, self.format, self.dxgi_format)?);
        Ok(Some(self.slots.len() - 1))
    }

    /// The picture written as `value` never reached Rune (dropped as an earlier seek's or as
    /// late, or its layer showed it instead): its slot is free once the last reference goes, with
    /// no read of Rune's to wait for.
    pub(super) fn unread(&mut self, planes: &Arc<DecodedPlanes>, value: u64) {
        if let Some(slot) = self.slots.iter_mut().find(|s| Arc::ptr_eq(&s.planes, planes) && s.value == value) {
            slot.value = UNREAD;
        }
    }

    /// Copies a decoder texture (array slice `index`) into slot `i` on the GPU.
    pub(super) fn copy(&mut self, i: usize, source: &ID3D11Texture2D, index: u32) -> Result<(Arc<DecodedPlanes>, u64), String> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a plain descriptor query on a live texture.
        unsafe { source.GetDesc(&mut src_desc) };
        if src_desc.Format != self.dxgi_format {
            return Err(format!(
                "decoder texture format {} does not match ring format {}",
                src_desc.Format.0, self.dxgi_format.0
            ));
        }
        let (x, y, w, h) = self.crop;
        let area = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        let next = self.value + 1;
        let slot = &mut self.slots[i];
        let ctx = lock(&self.device.context);
        // SAFETY: both textures share `self.dxgi_format` on this device; the box lies inside `source`.
        unsafe { ctx.CopySubresourceRegion(&slot.texture, 0, 0, 0, 0, source, index, Some(&area)) };
        // SAFETY: a signal after the copy on the immediate context; only advance and flush once
        // queued so D3D12 never waits on an unsignaled fence value.
        let signaled = unsafe { ctx.Signal(&self.ready, next) };
        let value = publish_slot(&mut self.value, &mut slot.value, next, signaled)?;
        // SAFETY: flushes the copy and matching `Signal` to the GPU.
        unsafe { ctx.Flush() };
        Ok((slot.planes.clone(), value))
    }

    /// Uploads packed NV12 or P010 planes (a software decoder's picture) into slot `i`.
    pub(super) fn upload(&mut self, i: usize, frame: &crate::native_surface::ByteFrame) -> Result<(Arc<DecodedPlanes>, u64), String> {
        let bpc = mf::sample_bytes(frame.format).ok_or("unsupported video upload format")?;
        if dxgi_format_for(frame.format) != self.dxgi_format {
            return Err("decoded frame format does not match video ring".into());
        }
        if frame.width != self.crop.2 || frame.height != self.crop.3 {
            return Err("decoded frame dimensions do not match video ring".into());
        }
        let row_pitch = (frame.width as usize).checked_mul(bpc).ok_or("video row pitch overflow")?;
        let h = frame.height as usize;
        let want_y = row_pitch.checked_mul(h).ok_or("video plane size overflow")?;
        let want_uv = row_pitch.checked_mul(h / 2).ok_or("video plane size overflow")?;
        if frame.planes[0].len() != want_y || frame.planes[1].len() != want_uv {
            return Err("decoded frame plane size does not match video ring".into());
        }
        let row_pitch_u32 = u32::try_from(row_pitch).map_err(|_| "video row pitch overflow")?;
        // D3D11 takes an NV12/P010 subresource as one block: the chroma rows follow the luma rows.
        pack_nv12_into(&mut self.upload_scratch, &frame.planes[0], &frame.planes[1]);
        let next = self.value + 1;
        let slot = &mut self.slots[i];
        let ctx = lock(&self.device.context);
        // SAFETY: `self.upload_scratch` holds `height * 1.5` rows of `row_pitch` bytes (verified
        // above to match the texture's layout), and `UpdateSubresource` reads it synchronously.
        unsafe { ctx.UpdateSubresource(&slot.texture, 0, None, self.upload_scratch.as_ptr().cast(), row_pitch_u32, 0) };
        // SAFETY: a signal after the upload on the immediate context; only advance and flush once
        // queued so D3D12 never waits on an unsignaled fence value.
        let signaled = unsafe { ctx.Signal(&self.ready, next) };
        let value = publish_slot(&mut self.value, &mut slot.value, next, signaled)?;
        // SAFETY: flushes the upload and matching `Signal` to the GPU.
        unsafe { ctx.Flush() };
        Ok((slot.planes.clone(), value))
    }
}

/// Creates a shared NT-handle D3D11 texture of `dxgi_format` and opens it on Rune's D3D12 device.
fn create_shared_texture(
    device: &Device,
    w: u32,
    h: u32,
    dxgi_format: DXGI_FORMAT,
) -> Result<(ID3D11Texture2D, ID3D12Resource), String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: dxgi_format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
    };
    // SAFETY: a texture of `desc` shared through an NT handle that's closed once D3D12 opened it.
    unsafe {
        let mut texture = None;
        device.device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(|e| hr_err_cold("video texture", &e))?;
        let texture = texture.ok_or("video texture")?;
        let handle = texture.cast::<IDXGIResource1>().and_then(|r| r.CreateSharedHandle(None, GENERIC_ALL, None)).map_err(|e| hr_err_cold("share video texture", &e))?;
        let mut resource: Option<ID3D12Resource> = None;
        let opened = device.d3d12.OpenSharedHandle(handle, &mut resource);
        CloseHandle(handle);
        opened.map_err(|e| hr_err_cold("open video texture", &e))?;
        Ok((texture, resource.ok_or("open video texture")?))
    }
}

/// A shared NV12 or P010 texture made on D3D11 and opened on Rune's D3D12 device.
fn slot(
    device: &Device,
    fences: &Arc<VideoFences>,
    w: u32,
    h: u32,
    format: Format,
    dxgi_format: DXGI_FORMAT,
) -> Result<Slot, String> {
    let (texture, resource) = create_shared_texture(device, w, h, dxgi_format)?;
    let planes = Arc::new(DecodedPlanes {
        resource,
        size: [w, h],
        format,
        crop: None,
        fences: Some(fences.clone()),
        d3d12_sync: None,
        device: device.d3d12.as_raw() as usize,
    });
    Ok(Slot { texture, planes, value: UNREAD })
}

#[cfg(test)]
mod tests;
