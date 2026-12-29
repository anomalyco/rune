//! Safe typed Windows D3D11/D3D12 constructors on [`SharedTexture`] and the GPU-only
//! [`D3d11FrameBridge`] for non-shared D3D11 decoder texture arrays (`NV12` / `P010` / `BGRA8` /
//! `RGBA16F`).

#![allow(unsafe_code)]

use super::{SharedTexture, format};
use crate::native_surface::fence::WinFence;
use rune_gpu::win_com::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, DXGI_FORMAT, DXGI_SAMPLE_DESC, DxWrapper, HResult,
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11Texture2D, ID3D12Device, ID3D12Resource, IDXGIResource1,
};
use rune_win32::Win32::Foundation::GENERIC_ALL;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::{Arc, Weak};

/// Bounded ring of shared staging textures maintained by [`D3d11FrameBridge`]: enough for
/// decoder lookahead, on-screen display, in-flight D3D12 copy, and one spare without unbounded
/// VRAM growth.
const BRIDGE_SLOTS: usize = 4;

impl SharedTexture {
    /// Safe zero-copy constructor from a shared D3D11 texture (`ID3D11Texture2D`) created with
    /// `D3D11_RESOURCE_MISC_SHARED_NTHANDLE` (for example from a D3D11 video pipeline or DXGI
    /// producer on the adapter from [`super::adapter_luid`]).
    ///
    /// Inspects `texture`'s descriptor automatically, accepting `BGRA8`, `RGBA16F`, `AYUV`,
    /// `Y410`, `NV12`, and `P010` (single texture or slice `array_slice` of a texture array), and exports an unnamed
    /// NT handle via `IDXGIResource1::CreateSharedHandle` without copying pixels.
    ///
    /// For non-shared decoder textures (such as `D3D11_BIND_DECODER` texture arrays without
    /// `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`), use [`D3d11FrameBridge`] to copy the slice on the
    /// GPU without a CPU round-trip.
    ///
    /// **Producer contract:** GPU writes to `texture` must complete before pushing unless a
    /// [`ProducerFence`](crate::native_surface::ProducerFence) is attached, and `array_slice` must
    /// not be overwritten until [`Self::on_release`] fires (or [`Self::release_fence`] signals).
    pub fn from_d3d11_texture(
        texture: &ID3D11Texture2D,
        array_slice: u32,
    ) -> Result<Self, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `texture` is a live `ID3D11Texture2D` COM object and `desc` is a valid out-pointer.
        unsafe { texture.GetDesc(&mut desc) };
        let fmt = format::format_from_dxgi(desc.Format.0)?;
        format::validate_source_desc(
            desc.Width,
            desc.Height,
            desc.MipLevels,
            desc.ArraySize,
            desc.SampleDesc.Count,
            array_slice,
            true,
        )?;
        format::validate_dimensions([desc.Width, desc.Height], fmt)?;
        let nt_flag = D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 as u32;
        if (desc.MiscFlags & nt_flag) == 0 {
            return Err(
                "D3D11 texture must be created with D3D11_RESOURCE_MISC_SHARED_NTHANDLE \
                 (use D3d11FrameBridge for non-shared decoder texture arrays)"
                    .into(),
            );
        }
        let dxgi: IDXGIResource1 = texture
            .cast()
            .map_err(|e| win_err_cold("query IDXGIResource1 on D3D11 texture", &e))?;
        // SAFETY: `dxgi` is a live `IDXGIResource1` created with `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`;
        // `CreateSharedHandle` returns a uniquely owned NT kernel handle on success.
        let raw_handle = unsafe { dxgi.CreateSharedHandle(None, GENERIC_ALL, None) }
            .map_err(|e| win_err_cold("create shared NT handle from D3D11 texture", &e))?;
        if !format::is_valid_win_handle_raw(raw_handle) {
            return Err("create shared NT handle from D3D11 texture: invalid handle".into());
        }
        // SAFETY: `raw_handle` is a uniquely owned valid Win32 kernel handle from `CreateSharedHandle`.
        let owned = unsafe { OwnedHandle::from_raw_handle(raw_handle) };
        let mut shared = Self::from_shared_nt_handle(
            Arc::new(owned),
            [desc.Width, desc.Height],
            fmt,
            array_slice,
            None,
        );
        let has_srv = (desc.BindFlags & (D3D11_BIND_SHADER_RESOURCE.0 as u32)) != 0;
        let has_keyed_mutex =
            (desc.MiscFlags & (D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32)) != 0;
        shared.set_direct_eligible_hint(has_srv && !has_keyed_mutex);
        Ok(shared)
    }

    /// Safe zero-copy constructor from a shared D3D12 texture (`ID3D12Resource`) created in a
    /// `D3D12_HEAP_FLAG_SHARED` heap (for example from a D3D12 video decoder on the adapter from
    /// [`super::adapter_luid`]).
    ///
    /// Inspects `resource`'s descriptor automatically, accepting 2D `BGRA8`, `RGBA16F`, `AYUV`,
    /// `Y410`, `NV12`, and `P010` resources (single texture or slice `array_slice` of a texture array), and
    /// exports an unnamed NT handle via `ID3D12Device::CreateSharedHandle` without copying pixels.
    ///
    /// **Producer contract:** GPU writes to `resource` must complete before pushing unless a
    /// [`ProducerFence`](crate::native_surface::ProducerFence) is attached, `resource` must be in
    /// `D3D12_RESOURCE_STATE_COMMON` when Rune reads it, and `array_slice` must not be overwritten
    /// until [`Self::on_release`] fires (or [`Self::release_fence`] signals).
    pub fn from_d3d12_resource(
        resource: &ID3D12Resource,
        array_slice: u32,
    ) -> Result<Self, String> {
        // SAFETY: plain descriptor query on a live `ID3D12Resource` COM object.
        let desc = unsafe { resource.GetDesc() };
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
            return Err("D3D12 shared resource must be a 2D texture".into());
        }
        let width = u32::try_from(desc.Width)
            .map_err(|_| "video size must be 1..16384".to_string())?;
        let fmt = format::format_from_dxgi(desc.Format.0)?;
        format::validate_source_desc(
            width,
            desc.Height,
            u32::from(desc.MipLevels),
            u32::from(desc.DepthOrArraySize),
            desc.SampleDesc.Count,
            array_slice,
            true,
        )?;
        format::validate_dimensions([width, desc.Height], fmt)?;
        let mut dev: Option<ID3D12Device> = None;
        // SAFETY: `resource` is a live `ID3D12Resource` and `dev` is a valid out-pointer.
        unsafe { resource.GetDevice(&mut dev) }
            .map_err(|e| win_err_cold("query ID3D12Device from resource", &e))?;
        let dev = dev.ok_or_else(|| "query ID3D12Device from resource: null device".to_string())?;
        // SAFETY: `dev` owns `resource`; `CreateSharedHandle` succeeds for resources in a
        // `D3D12_HEAP_FLAG_SHARED` heap and returns a uniquely owned NT kernel handle.
        let raw_handle = unsafe { dev.CreateSharedHandle(resource, None, GENERIC_ALL, None) }
            .map_err(|e| win_err_cold("create shared NT handle from D3D12 resource", &e))?;
        if !format::is_valid_win_handle_raw(raw_handle) {
            return Err("create shared NT handle from D3D12 resource: invalid handle".into());
        }
        // SAFETY: `raw_handle` is a uniquely owned valid Win32 kernel handle from `CreateSharedHandle`.
        let owned = unsafe { OwnedHandle::from_raw_handle(raw_handle) };
        Ok(Self::from_shared_nt_handle(
            Arc::new(owned),
            [width, desc.Height],
            fmt,
            array_slice,
            None,
        ))
    }
}

struct BridgeSlot {
    texture: ID3D11Texture2D,
    handle: Arc<OwnedHandle>,
    in_use: Weak<()>,
}

/// Safe GPU-only bridge that copies slices of non-shared D3D11 hardware-decoder texture arrays
/// (such as DXVA / Media Foundation / GStreamer `d3d11dec` `D3D11_BIND_DECODER` `NV12`/`P010`
/// textures) into a small cached ring of NT-shared textures with an automatic `ID3D11Fence`
/// [`ProducerFence`](crate::native_surface::ProducerFence).
///
/// Pixels never touch system RAM, and steady-state playback reuses the ring's textures and kernel
/// handles with zero per-frame allocations or `OpenSharedHandle` calls. Create `device` on the
/// adapter returned by [`super::adapter_luid`] so Rune's D3D12 device can open the shared ring.
///
/// Ring slots are tracked independently of [`SharedTexture::on_release`], so callers may freely
/// attach their own `.on_release(...)` callback on the returned [`SharedTexture`] or
/// [`GpuFrame`](crate::native_surface::GpuFrame).
pub struct D3d11FrameBridge {
    device: ID3D11Device,
    fence: ID3D11Fence,
    fence_handle: Arc<OwnedHandle>,
    fence_value: u64,
    slot_spec: Option<([u32; 2], DXGI_FORMAT)>,
    slots: Vec<BridgeSlot>,
}

impl std::fmt::Debug for D3d11FrameBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D3d11FrameBridge")
            .field("fence_value", &self.fence_value)
            .field("slot_count", &self.slots.len())
            .finish()
    }
}

impl D3d11FrameBridge {
    /// Creates a GPU-only staging bridge on `device` (must support Windows 10 1703+
    /// `ID3D11Device5` shared fences, on the same DXGI adapter as [`super::adapter_luid`]).
    pub fn new(device: &ID3D11Device) -> Result<Self, String> {
        let device5: ID3D11Device5 = device
            .cast()
            .map_err(|_| "D3D11 shared fences require Windows 10 1703+ (ID3D11Device5)".to_string())?;
        let mut fence: Option<ID3D11Fence> = None;
        // SAFETY: `device5` is a live `ID3D11Device5` COM object and `fence` is a valid out-pointer.
        unsafe { device5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence) }
            .map_err(|e| win_err_cold("create D3D11 shared fence", &e))?;
        let fence = fence.ok_or_else(|| "create D3D11 shared fence: null object".to_string())?;
        // SAFETY: `fence` was created with `D3D11_FENCE_FLAG_SHARED`; `CreateSharedHandle` returns
        // a uniquely owned NT kernel handle on success.
        let raw_handle = unsafe { fence.CreateSharedHandle(None, GENERIC_ALL, None) }
            .map_err(|e| win_err_cold("share D3D11 fence", &e))?;
        if !format::is_valid_win_handle_raw(raw_handle) {
            return Err("share D3D11 fence: invalid NT handle".into());
        }
        // SAFETY: `raw_handle` is a uniquely owned valid Win32 kernel handle from `CreateSharedHandle`.
        let fence_handle = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw_handle) });
        Ok(Self {
            device: device.clone(),
            fence,
            fence_handle,
            fence_value: 0,
            slot_spec: None,
            slots: Vec::with_capacity(BRIDGE_SLOTS),
        })
    }

    /// Copies mip 0 of `array_slice` from `source` into a shared ring texture on `context`,
    /// signals the bridge's shared `ID3D11Fence`, flushes `context`, and returns a
    /// [`SharedTexture`] ready for [`NativeSurface::push_shared`](crate::NativeSurface::push_shared)
    /// or [`GpuFrame::from`](crate::native_surface::GpuFrame).
    ///
    /// Supports `BGRA8`, `RGBA16F`, `AYUV`, `Y410`, `NV12`, and `P010`. Chain `.with_color(...)`,
    /// `.with_full_range(...)`, and `.with_hdr_peak_nits(...)` on the returned [`SharedTexture`]
    /// before pushing.
    pub fn import_slice(
        &mut self,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        array_slice: u32,
    ) -> Result<SharedTexture, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `source` is a live `ID3D11Texture2D` and `desc` is a valid out-pointer.
        unsafe { source.GetDesc(&mut desc) };
        self.import_slice_inner(context, source, &desc, array_slice, [0, 0, desc.Width, desc.Height])
    }

    /// Like [`Self::import_slice`], cropping to `[x, y, width, height]` inside `source` (for
    /// example removing 16-pixel macroblock padding such as `1920×1088` → `1920×1080` on the GPU).
    ///
    /// For 4:2:0 biplanar `NV12`/`P010` textures, `x`, `y`, `width`, and `height` must all be even.
    pub fn import_slice_rect(
        &mut self,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        array_slice: u32,
        crop: [u32; 4],
    ) -> Result<SharedTexture, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `source` is a live `ID3D11Texture2D` and `desc` is a valid out-pointer.
        unsafe { source.GetDesc(&mut desc) };
        self.import_slice_inner(context, source, &desc, array_slice, crop)
    }

    /// Number of pooled shared textures currently allocated in this bridge's ring (`0..=4`).
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Releases pooled shared textures (in-flight frames already pushed stay alive via their own
    /// `OwnedHandle` references).
    pub fn clear(&mut self) {
        self.slots.clear();
        self.slot_spec = None;
    }

    fn import_slice_inner(
        &mut self,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        array_slice: u32,
        crop: [u32; 4],
    ) -> Result<SharedTexture, String> {
        // SAFETY: `source` is a live `ID3D11Texture2D` COM object.
        let src_dev = unsafe { source.GetDevice() }
            .map_err(|e| win_err_cold("query D3D11 source texture device", &e))?;
        if src_dev.as_raw() != self.device.as_raw() {
            return Err(
                "D3D11 texture belongs to a different ID3D11Device than this D3d11FrameBridge"
                    .into(),
            );
        }
        // SAFETY: `context` is a live `ID3D11DeviceContext` COM object.
        let ctx_dev = unsafe { context.GetDevice() }
            .map_err(|e| win_err_cold("query D3D11 context device", &e))?;
        if ctx_dev.as_raw() != self.device.as_raw() {
            return Err(
                "D3D11 context belongs to a different ID3D11Device than this D3d11FrameBridge"
                    .into(),
            );
        }
        let ctx4: ID3D11DeviceContext4 = context.cast().map_err(|_| {
            "D3D11 shared fences require Windows 10 1703+ (ID3D11DeviceContext4)".to_string()
        })?;
        let fmt = format::format_from_dxgi(desc.Format.0)?;
        format::validate_source_desc(
            desc.Width,
            desc.Height,
            desc.MipLevels,
            desc.ArraySize,
            desc.SampleDesc.Count,
            array_slice,
            false,
        )?;
        let [cx, cy, cw, ch] = format::validate_crop_rect([desc.Width, desc.Height], crop, fmt)?;
        let src_subresource = format::d3d11_mip0_subresource(array_slice, desc.MipLevels)?;

        let (dst_tex, handle, slot_lease) = self.acquire_slot([cw, ch], desc.Format)?;
        let src_box = D3D11_BOX {
            left: cx,
            top: cy,
            front: 0,
            right: cx + cw,
            bottom: cy + ch,
            back: 1,
        };
        // SAFETY: `dst_tex` and `source` are live `ID3D11Texture2D`s on `self.device` with the same
        // `DXGI_FORMAT`; `src_box` and `src_subresource` were validated in bounds above.
        unsafe {
            ctx4.CopySubresourceRegion(&dst_tex, 0, 0, 0, 0, source, src_subresource, Some(&src_box));
        }
        self.fence_value = self
            .fence_value
            .checked_add(1)
            .ok_or_else(|| "D3D11 shared fence timeline overflow".to_string())?;
        let signal_value = self.fence_value;
        // SAFETY: `self.fence` is a live shared `ID3D11Fence` on `self.device`; `Flush` submits
        // both the copy and signal so Rune's D3D12 queue can wait on `signal_value`.
        unsafe {
            ctx4.Signal(&self.fence, signal_value)
                .map_err(|e| win_err_cold("signal D3D11 shared fence", &e))?;
            ctx4.Flush();
        }
        let mut shared =
            SharedTexture::from_shared_nt_handle(handle, [cw, ch], fmt, 0, slot_lease);
        shared.set_acquire(WinFence::from_arc_handle(self.fence_handle.clone(), signal_value));
        Ok(shared)
    }

    fn acquire_slot(
        &mut self,
        size: [u32; 2],
        dxgi_format: DXGI_FORMAT,
    ) -> Result<(ID3D11Texture2D, Arc<OwnedHandle>, Option<Arc<()>>), String> {
        let spec = (size, dxgi_format);
        if self.slot_spec != Some(spec) {
            self.slots.clear();
            self.slot_spec = Some(spec);
        }
        if let Some(i) = self.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            self.slots[i..].rotate_left(1);
            let slot = self.slots.last_mut().expect("position guarantees non-empty");
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            return Ok((slot.texture.clone(), slot.handle.clone(), Some(lease)));
        }
        let (texture, handle) = create_shared_slot_texture(&self.device, size, dxgi_format)?;
        if self.slots.len() < BRIDGE_SLOTS {
            let lease = Arc::new(());
            self.slots.push(BridgeSlot {
                texture: texture.clone(),
                handle: handle.clone(),
                in_use: Arc::downgrade(&lease),
            });
            Ok((texture, handle, Some(lease)))
        } else {
            // Every pooled slot is held by live/in-flight frames: allocate a one-shot shared
            // texture so we never stall or overwrite a texture Rune has not finished copying.
            Ok((texture, handle, None))
        }
    }
}

/// `{what}: {err}` for a failed D3D11/D3D12/DXGI call, outlined off the per-frame
/// [`D3d11FrameBridge::import_slice`] path.
#[cold]
#[inline(never)]
fn win_err_cold(what: &str, err: &HResult) -> String {
    format!("{what}: {err}")
}

fn create_shared_slot_texture(
    device: &ID3D11Device,
    size: [u32; 2],
    dxgi_format: DXGI_FORMAT,
) -> Result<(ID3D11Texture2D, Arc<OwnedHandle>), String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size[0],
        Height: size[1],
        MipLevels: 1,
        ArraySize: 1,
        Format: dxgi_format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: `device` is a live `ID3D11Device` and `desc`/`texture` are valid pointers.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| win_err_cold("create D3D11 shared staging texture", &e))?;
    let texture =
        texture.ok_or_else(|| "create D3D11 shared staging texture: null object".to_string())?;
    let dxgi: IDXGIResource1 = texture
        .cast()
        .map_err(|e| win_err_cold("query IDXGIResource1 on staging texture", &e))?;
    // SAFETY: `texture` was created with `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`; `CreateSharedHandle`
    // returns a uniquely owned NT kernel handle on success.
    let raw_handle = unsafe { dxgi.CreateSharedHandle(None, GENERIC_ALL, None) }
        .map_err(|e| win_err_cold("share D3D11 staging texture", &e))?;
    if !format::is_valid_win_handle_raw(raw_handle) {
        return Err("share D3D11 staging texture: invalid NT handle".into());
    }
    // SAFETY: `raw_handle` is a uniquely owned valid Win32 kernel handle from `CreateSharedHandle`.
    let handle = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw_handle) });
    Ok((texture, handle))
}