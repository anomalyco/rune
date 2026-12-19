//! Windows Media Foundation camera device activation, optional `IMFDXGIDeviceManager` /
//! `D3d11FrameBridge` setup, and closest-match native media-type negotiation.

#![allow(unsafe_code)]

use super::imp::{CameraMfApi, enum_video_activates};
use super::{
    MF_MATRIX_BT601, MF_MATRIX_BT709, MF_NOMINAL_RANGE_FULL, MediaTypeCandidate, MfPixelFormat,
    OTHER_FORMAT_RANK, allows_shared_texture, classify_mf_hresult, mf_picture_color,
    mf_rotation_to_orient, pack_mf_ratio, rank_media_type_candidates, unpack_mf_ratio,
};
use crate::camera::{CameraConfig, CameraError};
use crate::native_surface::windows::{D3d11FrameBridge, adapter_luid, device_generation};
use crate::native_surface::{ColorInfo, Orient};
use crate::win_com::mf::{
    IMFDXGIDeviceManager, IMFMediaSource, IMFSourceReader, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_ROTATION, MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MFMediaType_Video, MFNominalRange_0_255,
    MFVideoFormat_ARGB32, MFVideoFormat_NV12, MFVideoFormat_RGB32, MFVideoFormat_YUY2,
    MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
};
use crate::win_com::{DxWrapper, Guid, HResult, hr_message};
use rune_gpu::win_com::{ID3D11Device, ID3D11DeviceContext};
use rune_win32::Win32::Foundation::LUID;

const MAX_NATIVE_MEDIA_TYPES: u32 = 512;
const MAX_CANDIDATE_ATTEMPTS: usize = 8;

const _: () = {
    assert!(MF_NOMINAL_RANGE_FULL == MFNominalRange_0_255.0 as u32);
    assert!(MF_MATRIX_BT709 == MFVideoTransferMatrix_BT709.0);
    assert!(MF_MATRIX_BT601 == MFVideoTransferMatrix_BT601.0);
};

/// RAII wrapper ensuring `IMFMediaSource::Shutdown` runs before the COM pointer is released.
pub(super) struct MediaSourceGuard(pub(super) IMFMediaSource);

impl Drop for MediaSourceGuard {
    fn drop(&mut self) {
        // SAFETY: `MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN` keeps `self.0` active
        // until its reader is released first; now no reader holds it, so shut it down cleanly.
        unsafe { self.0.Shutdown() }.ok();
    }
}

/// D3D11 / DXGI device manager and shared-texture bridge held by an active GPU-assisted capture.
///
/// Fields drop strictly in declaration order: shared bridge -> DXGI device manager -> D3D11
/// context -> D3D11 device.
pub(super) struct GpuCapture {
    pub(super) bridge: Option<D3d11FrameBridge>,
    manager: IMFDXGIDeviceManager,
    pub(super) context: ID3D11DeviceContext,
    pub(super) device: ID3D11Device,
    pub(super) pinned_luid: (i32, u32),
    pub(super) initial_gen: u64,
}

#[derive(Clone, Copy)]
pub(super) struct MediaFormat {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixel: MfPixelFormat,
    pub(super) default_stride: Option<i32>,
    pub(super) full_range: bool,
    pub(super) color: ColorInfo,
    pub(super) orient: Orient,
}

/// Active Media Foundation capture pipeline owned exclusively by the dedicated MTA worker thread.
///
/// Fields drop strictly in declaration order: `reader` releases before `_source` runs `Shutdown()`,
/// which releases before `gpu` (and all three release before the caller's `MfGuard` and
/// `ComGuard`).
pub(super) struct ActiveCapture {
    pub(super) reader: IMFSourceReader,
    _source: MediaSourceGuard,
    pub(super) gpu: Option<GpuCapture>,
    pub(super) format: MediaFormat,
    pub(super) frame_id: u64,
}

#[cold]
#[inline(never)]
pub(super) fn map_mf_error(what: &str, hr: HResult) -> CameraError {
    classify_mf_hresult(hr.code() as u32, what, &hr_message(hr))
}

fn subtype_to_pixel_format(subtype: Guid) -> Option<MfPixelFormat> {
    if subtype == MFVideoFormat_NV12 {
        Some(MfPixelFormat::Nv12)
    } else if subtype == MFVideoFormat_ARGB32 {
        Some(MfPixelFormat::Argb32)
    } else if subtype == MFVideoFormat_RGB32 {
        Some(MfPixelFormat::Rgb32)
    } else if subtype == MFVideoFormat_YUY2 {
        Some(MfPixelFormat::Yuy2)
    } else {
        None
    }
}

fn activate_source(
    api: &CameraMfApi,
    device_id: Option<&str>,
) -> Result<MediaSourceGuard, CameraError> {
    let activates = enum_video_activates(api);
    let selected = match device_id {
        Some(target_id) => activates
            .into_iter()
            .find(|(id, _, _)| id == target_id)
            .map(|(_, _, act)| act)
            .ok_or_else(|| {
                CameraError::DeviceNotFound(format!("camera device '{target_id}' was not found"))
            })?,
        None => activates
            .into_iter()
            .next()
            .map(|(_, _, act)| act)
            .ok_or_else(|| CameraError::DeviceNotFound("no camera device is available".into()))?,
    };
    // SAFETY: `selected` is a live `IMFActivate` representing a video capture source.
    let source = unsafe { selected.ActivateObject::<IMFMediaSource>() }
        .map_err(|hr| map_mf_error("activate camera device", hr))?;
    Ok(MediaSourceGuard(source))
}

fn try_create_gpu(api: &CameraMfApi) -> Option<GpuCapture> {
    let initial_gen = device_generation();
    let expected_luid = adapter_luid()?;
    let (high, low) = expected_luid;
    let luid = LUID {
        LowPart: low,
        HighPart: high,
    };
    let d3d11 = rune_gpu::d3d11_interop::create_d3d11_device_for_luid(luid, true, true).ok()?;
    let actual_luid = Some((d3d11.luid.HighPart, d3d11.luid.LowPart));
    if !allows_shared_texture(Some(expected_luid), actual_luid) {
        return None;
    }
    let context = d3d11.context.cast::<ID3D11DeviceContext>().ok()?;
    let (manager, token) = api.device_manager()?.ok()?;
    // SAFETY: `manager` and `d3d11.device` are live COM objects created on this adapter; `token`
    // matches `MFCreateDXGIDeviceManager` and `d3d11.device` has multithread protection enabled.
    unsafe { manager.ResetDevice(&d3d11.device, token) }.ok()?;
    let bridge = D3d11FrameBridge::new(&d3d11.device).ok()?;
    Some(GpuCapture {
        bridge: Some(bridge),
        manager,
        context,
        device: d3d11.device,
        pinned_luid: (d3d11.luid.HighPart, d3d11.luid.LowPart),
        initial_gen,
    })
}

fn create_reader_with_attrs(
    api: &CameraMfApi,
    source: &IMFMediaSource,
    manager: Option<&IMFDXGIDeviceManager>,
    video_processing: Option<&Guid>,
) -> Result<IMFSourceReader, CameraError> {
    let count = 1 + u32::from(manager.is_some()) * 2 + u32::from(video_processing.is_some());
    let attrs = api
        .attributes(count)
        .map_err(|hr| map_mf_error("create Media Foundation reader attributes", hr))?;
    // SAFETY: Plain attribute writes on a freshly created `IMFAttributes` owned by this thread.
    unsafe {
        attrs
            .SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)
            .map_err(|hr| map_mf_error("configure Media Foundation reader disconnect", hr))?;
        if let Some(mgr) = manager {
            attrs
                .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, mgr)
                .map_err(|hr| map_mf_error("attach DXGI device manager to camera reader", hr))?;
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .map_err(|hr| map_mf_error("enable hardware transforms on camera reader", hr))?;
        }
        if let Some(vp_guid) = video_processing {
            attrs
                .SetUINT32(vp_guid, 1)
                .map_err(|hr| map_mf_error("enable video processing on camera reader", hr))?;
        }
    }
    api.create_reader_from_source(source, &attrs)
        .ok_or_else(|| {
            CameraError::Unsupported("Media Foundation source reader is unavailable".into())
        })?
        .map_err(|hr| map_mf_error("create camera source reader", hr))
}

fn try_set_output_subtype(
    api: &CameraMfApi,
    reader: &IMFSourceReader,
    stream: u32,
    size: Option<(u32, u32)>,
    fps: Option<(u32, u32)>,
) -> bool {
    const SUBTYPES: [&Guid; 4] = [
        &MFVideoFormat_NV12,
        &MFVideoFormat_ARGB32,
        &MFVideoFormat_RGB32,
        &MFVideoFormat_YUY2,
    ];
    for subtype in SUBTYPES {
        let Some(Ok(mt)) = api.media_type() else {
            return false;
        };
        // SAFETY: Attribute writes on a newly created `IMFMediaType` owned by this thread.
        let prepared = unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).is_ok()
                && mt.SetGUID(&MF_MT_SUBTYPE, subtype).is_ok()
                && size.is_none_or(|(w, h)| {
                    mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_mf_ratio(w, h)).is_ok()
                })
                && fps.is_none_or(|(n, d)| {
                    mt.SetUINT64(&MF_MT_FRAME_RATE, pack_mf_ratio(n, d)).is_ok()
                })
        };
        if !prepared {
            continue;
        }
        // SAFETY: `reader` is a live `IMFSourceReader` configured before streaming.
        if unsafe { reader.SetCurrentMediaType(stream, None, &mt) }.is_ok() {
            return true;
        }
    }
    false
}

pub(super) fn read_current_format(
    reader: &IMFSourceReader,
    stream: u32,
) -> Result<MediaFormat, CameraError> {
    // SAFETY: `reader` is a live `IMFSourceReader` with `stream` selected.
    let current = unsafe { reader.GetCurrentMediaType(stream) }
        .map_err(|hr| map_mf_error("query current camera media type", hr))?;
    // SAFETY: Attribute reads on a live `IMFMediaType`.
    let (subtype, size_raw, default_stride, nominal_range, yuv_matrix, rotation) = unsafe {
        let subtype = current
            .GetGUID(&MF_MT_SUBTYPE)
            .map_err(|hr| map_mf_error("query camera pixel format", hr))?;
        let size_raw = current
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|hr| map_mf_error("query camera frame size", hr))?;
        let default_stride = current
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .ok()
            .map(|v| v as i32)
            .filter(|&v| v != 0);
        let nominal_range = current.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok();
        let yuv_matrix = current.GetUINT32(&MF_MT_YUV_MATRIX).ok().map(|v| v as i32);
        let rotation = current.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0);
        (
            subtype,
            size_raw,
            default_stride,
            nominal_range,
            yuv_matrix,
            rotation,
        )
    };
    let pixel = subtype_to_pixel_format(subtype).ok_or_else(|| {
        CameraError::Unsupported("camera does not expose a supported video pixel format".into())
    })?;
    let (width, height) = unpack_mf_ratio(size_raw);
    if width == 0
        || height == 0
        || width > CameraConfig::MAX_DIMENSION
        || height > CameraConfig::MAX_DIMENSION
    {
        return Err(CameraError::Backend(format!(
            "camera reported invalid frame dimensions {width}x{height}"
        )));
    }
    let (full_range, color) = mf_picture_color(nominal_range, yuv_matrix, height);
    let orient = mf_rotation_to_orient(rotation);
    Ok(MediaFormat {
        width,
        height,
        pixel,
        default_stride,
        full_range,
        color,
        orient,
    })
}

fn configure_media_type(
    api: &CameraMfApi,
    reader: &IMFSourceReader,
    stream: u32,
    config: &CameraConfig,
) -> Result<MediaFormat, CameraError> {
    // SAFETY: Deselect non-video streams and select only the first video stream on `reader`.
    unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .ok();
        reader
            .SetStreamSelection(stream, true)
            .map_err(|hr| map_mf_error("select camera video stream", hr))?;
    }

    let wants_mode = config.width.is_some() || config.height.is_some() || config.fps.is_some();
    if wants_mode {
        let mut candidates = Vec::new();
        for idx in 0..MAX_NATIVE_MEDIA_TYPES {
            // SAFETY: Enumerating native media types on a live `IMFSourceReader`.
            let Ok(mt) = (unsafe { reader.GetNativeMediaType(stream, idx) }) else {
                break;
            };
            // SAFETY: Plain attribute reads on `mt`.
            let parsed = unsafe {
                if mt.GetMajorType().ok() != Some(MFMediaType_Video) {
                    continue;
                }
                let Ok(size_raw) = mt.GetUINT64(&MF_MT_FRAME_SIZE) else {
                    continue;
                };
                let (width, height) = unpack_mf_ratio(size_raw);
                if width == 0
                    || height == 0
                    || width > CameraConfig::MAX_DIMENSION
                    || height > CameraConfig::MAX_DIMENSION
                {
                    continue;
                }
                let (fps_num, fps_den) = mt
                    .GetUINT64(&MF_MT_FRAME_RATE)
                    .map_or((0, 0), unpack_mf_ratio);
                let format_rank = mt
                    .GetGUID(&MF_MT_SUBTYPE)
                    .ok()
                    .and_then(subtype_to_pixel_format)
                    .map_or(OTHER_FORMAT_RANK, MfPixelFormat::rank);
                MediaTypeCandidate {
                    index: idx,
                    width,
                    height,
                    fps_num,
                    fps_den,
                    format_rank,
                }
            };
            candidates.push(parsed);
        }

        let ranked =
            rank_media_type_candidates(&candidates, config.width, config.height, config.fps);
        for &pos in ranked.iter().take(MAX_CANDIDATE_ATTEMPTS) {
            let cand = candidates[pos];
            // SAFETY: Re-fetching native media type `cand.index` enumerated above.
            let Ok(native_mt) = (unsafe { reader.GetNativeMediaType(stream, cand.index) }) else {
                continue;
            };
            // SAFETY: Locks the camera source to the closest matching native media type.
            if unsafe { reader.SetCurrentMediaType(stream, None, &native_mt) }.is_err() {
                continue;
            }
            let fps =
                (cand.fps_num > 0 && cand.fps_den > 0).then_some((cand.fps_num, cand.fps_den));
            if try_set_output_subtype(api, reader, stream, Some((cand.width, cand.height)), fps)
                || try_set_output_subtype(api, reader, stream, None, None)
            {
                if let Ok(fmt) = read_current_format(reader, stream) {
                    return Ok(fmt);
                }
            }
            if let Ok(fmt) = read_current_format(reader, stream) {
                return Ok(fmt);
            }
        }
    }

    let _applied = try_set_output_subtype(api, reader, stream, None, None);
    read_current_format(reader, stream)
}

pub(super) fn open_capture(
    api: &CameraMfApi,
    config: &CameraConfig,
) -> Result<ActiveCapture, CameraError> {
    let source = activate_source(api, config.device_id.as_deref())?;
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    if let Some(gpu) = try_create_gpu(api) {
        if let Ok(reader) = create_reader_with_attrs(
            api,
            &source.0,
            Some(&gpu.manager),
            Some(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING),
        ) {
            if let Ok(format) = configure_media_type(api, &reader, stream, config) {
                return Ok(ActiveCapture {
                    reader,
                    _source: source,
                    gpu: Some(gpu),
                    format,
                    frame_id: 0,
                });
            }
        }
    }

    let reader = create_reader_with_attrs(
        api,
        &source.0,
        None,
        Some(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING),
    )
    .or_else(|_| {
        create_reader_with_attrs(
            api,
            &source.0,
            None,
            Some(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING),
        )
    })
    .or_else(|_| create_reader_with_attrs(api, &source.0, None, None))?;
    let format = configure_media_type(api, &reader, stream, config)?;
    Ok(ActiveCapture {
        reader,
        _source: source,
        gpu: None,
        format,
        frame_id: 0,
    })
}
