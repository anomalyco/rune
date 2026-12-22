//! D3D11 device creation and frame delivery (`D3d11FrameBridge` shared texture with staging BGRA
//! fallback) for Windows Graphics Capture.

#![allow(unsafe_code)]

use super::super::ScreenCaptureError;
use super::acquire_pooled_bgra;
use super::wgc::map_wgc_error;
use crate::frame::plane_pool::{PlaneBufferPool, PooledByteFrame};
use crate::native_surface::NativeSurface;
use crate::native_surface::windows::{D3d11FrameBridge, adapter_luid, device_generation};
use crate::win_com::{DxWrapper, HResult, hr_message};
use core::ptr;
use rune_gpu::win_com::{
    D3D_DRIVER_TYPE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC, ID3D11Device,
    ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, IDXGIAdapter,
};
use rune_win32::Win32::Foundation::LUID;

const D3D_DRIVER_TYPE_HARDWARE: D3D_DRIVER_TYPE = D3D_DRIVER_TYPE(1);
const D3D_DRIVER_TYPE_WARP: D3D_DRIVER_TYPE = D3D_DRIVER_TYPE(5);

struct MapGuard<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
}

impl Drop for MapGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Balances the successful `ID3D11DeviceContext::Map` call for subresource 0.
        unsafe { self.context.Unmap(self.texture, 0) };
    }
}

pub(super) struct StagingReader {
    texture: Option<ID3D11Texture2D>,
    size: [u32; 2],
    plane_pool: PlaneBufferPool,
}

impl StagingReader {
    pub(super) fn new() -> Self {
        Self {
            texture: None,
            size: [0, 0],
            plane_pool: PlaneBufferPool::new(),
        }
    }

    fn copy_bgra(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        crop: [u32; 4],
    ) -> Result<PooledByteFrame, String> {
        let [cx, cy, cw, ch] = crop;
        let row_bytes = usize::try_from(cw)
            .ok()
            .and_then(|w| w.checked_mul(4))
            .ok_or_else(|| "captured frame width overflow".to_owned())?;
        let height =
            usize::try_from(ch).map_err(|_| "captured frame height overflow".to_owned())?;
        let total_bytes = row_bytes
            .checked_mul(height)
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or_else(|| "captured frame byte size overflow".to_owned())?;
        if self.texture.is_none() || self.size != [cw, ch] {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: cw,
                Height: ch,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut created = None;
            // SAFETY: `device` is live and `desc`/`created` are valid pointers.
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut created)) }
                .map_err(|hr| format!("create D3D11 staging texture: {}", hr_message(hr)))?;
            self.texture = created;
            self.size = [cw, ch];
        }
        let staging = self
            .texture
            .as_ref()
            .ok_or_else(|| "create D3D11 staging texture returned null".to_owned())?;
        let src_box = D3D11_BOX {
            left: cx,
            top: cy,
            front: 0,
            right: cx + cw,
            bottom: cy + ch,
            back: 1,
        };
        // SAFETY: Both textures are `BGRA8` on `device`; `src_box` lies inside `src` and matches
        // `staging`.
        unsafe {
            context.CopySubresourceRegion(staging, 0, 0, 0, 0, src, 0, Some(&src_box));
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` was created with `D3D11_USAGE_STAGING | D3D11_CPU_ACCESS_READ`.
        unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(|hr| format!("map D3D11 staging texture: {}", hr_message(hr)))?;
        let _unmap = MapGuard {
            context,
            texture: staging,
        };
        let pitch = usize::try_from(mapped.RowPitch)
            .map_err(|_| "mapped D3D11 row pitch overflow".to_owned())?;
        let max_extent = height
            .checked_sub(1)
            .and_then(|rows| rows.checked_mul(pitch))
            .and_then(|off| off.checked_add(row_bytes))
            .unwrap_or(usize::MAX);
        if mapped.pData.is_null() || pitch < row_bytes || max_extent > isize::MAX as usize {
            return Err("invalid mapped D3D11 staging texture pitch".to_owned());
        }
        Ok(acquire_pooled_bgra(
            &self.plane_pool,
            cw,
            ch,
            total_bytes,
            |out| {
                let base = mapped.pData.cast::<u8>().cast_const();
                let (chunk_rows, chunk_bytes) = if pitch == row_bytes {
                    (1, total_bytes)
                } else {
                    (height, row_bytes)
                };
                for row in 0..chunk_rows {
                    // SAFETY: `staging` stays mapped until `_unmap` drops; `base` is non-null,
                    // `max_extent <= isize::MAX`, and each `chunk_bytes` slice covers only pixels
                    // written by `CopySubresourceRegion` (skipping any inter-row padding when
                    // `pitch > row_bytes`).
                    let src_row =
                        unsafe { core::slice::from_raw_parts(base.add(row * pitch), chunk_bytes) };
                    out.extend_from_slice(src_row);
                }
            },
        ))
    }
}

pub(super) enum FrameSink {
    Shared(D3d11FrameBridge),
    Staging(StagingReader),
}

impl FrameSink {
    pub(super) fn new(device: &ID3D11Device, allow_shared: bool) -> Self {
        if !allow_shared {
            return Self::Staging(StagingReader::new());
        }
        match D3d11FrameBridge::new(device) {
            Ok(bridge) => Self::Shared(bridge),
            Err(_) => Self::Staging(StagingReader::new()),
        }
    }

    pub(super) fn switch_to_staging(&mut self) {
        if matches!(self, Self::Shared(_)) {
            *self = Self::Staging(StagingReader::new());
        }
    }

    pub(super) fn push_texture(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        crop: [u32; 4],
        surface: &NativeSurface,
        frame_id: u64,
    ) -> Result<(), ScreenCaptureError> {
        let shared_failed = match self {
            Self::Shared(bridge) => match bridge.import_slice_rect(context, texture, 0, crop) {
                Ok(shared) => {
                    surface
                        .push_shared(shared, frame_id)
                        .map_err(ScreenCaptureError::Backend)?;
                    return Ok(());
                }
                Err(_) => true,
            },
            Self::Staging(_) => false,
        };
        if shared_failed {
            if device_is_removed(device) {
                return Err(ScreenCaptureError::Backend(
                    "graphics device was lost during screen capture".into(),
                ));
            }
            *self = Self::Staging(StagingReader::new());
        }
        if let Self::Staging(reader) = self {
            let frame = reader
                .copy_bgra(device, context, texture, crop)
                .map_err(|msg| {
                    if device_is_removed(device) {
                        ScreenCaptureError::Backend(
                            "graphics device was lost during screen capture".into(),
                        )
                    } else {
                        ScreenCaptureError::Backend(msg)
                    }
                })?;
            frame
                .push_to(surface, frame_id)
                .map_err(ScreenCaptureError::Backend)?;
        }
        Ok(())
    }
}

pub(super) fn device_is_removed(device: &ID3D11Device) -> bool {
    // SAFETY: Plain device-removed status query on a live `ID3D11Device`.
    unsafe { device.GetDeviceRemovedReason() }.is_err()
}

fn create_default_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), ScreenCaptureError>
{
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut last_err = HResult::E_FAIL;
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let mut context = None;
        // SAFETY: `D3D11CreateDevice` is loaded lazily from System32 `d3d11.dll`.
        let res = unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                driver,
                ptr::null_mut(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match res {
            Ok(()) => {
                if let (Some(dev), Some(ctx)) = (device, context) {
                    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
                        // SAFETY: Enables internal D3D11 critical-section protection for WinRT.
                        let _prev = unsafe { mt.SetMultithreadProtected(true) };
                    }
                    return Ok((dev, ctx));
                }
            }
            Err(hr) => last_err = hr,
        }
    }
    Err(map_wgc_error("create D3D11 capture device", last_err))
}

/// Newly created D3D11 capture device along with its expected/actual presenting adapter LUIDs.
pub(super) struct CaptureDevice {
    pub(super) device: ID3D11Device,
    pub(super) context: ID3D11DeviceContext,
    pub(super) expected_luid: Option<(i32, u32)>,
    pub(super) actual_luid: Option<(i32, u32)>,
    pub(super) generation: u64,
}

/// Creates a D3D11 capture device pinned to Rune's presenting adapter LUID when known, or falls
/// back to the default hardware/WARP adapter with `actual_luid: None` (forcing CPU staging) when
/// the LUID is unknown, stale, or fails device creation.
pub(super) fn create_capture_d3d11() -> Result<CaptureDevice, ScreenCaptureError> {
    let generation = device_generation();
    let expected_luid = adapter_luid();
    if let Some((high, low)) = expected_luid {
        let luid = LUID {
            LowPart: low,
            HighPart: high,
        };
        if let Ok(d3d11) = rune_gpu::d3d11_interop::create_d3d11_device_for_luid(luid, false, true)
            && let Ok(context) = d3d11.context.cast::<ID3D11DeviceContext>()
        {
            return Ok(CaptureDevice {
                device: d3d11.device,
                context,
                expected_luid,
                actual_luid: Some((d3d11.luid.HighPart, d3d11.luid.LowPart)),
                generation,
            });
        }
    }
    let (device, context) = create_default_d3d11_device()?;
    Ok(CaptureDevice {
        device,
        context,
        expected_luid,
        actual_luid: None,
        generation,
    })
}
