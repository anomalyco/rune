//! Windows camera permission, device enumeration, and live capture via Media Foundation.
//!
//! Loads `mfplat.dll`, `mf.dll`, and `mfreadwrite.dll` dynamically from System32 so no Media
//! Foundation DLL enters the executable import table (Windows N editions without the Media Feature
//! Pack degrade cleanly to an empty device list and [`CameraError::Unsupported`]).

#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod device;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod stream;

use super::CameraError;
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Orient, Transfer};
use std::cmp::Reverse;

/// `MFNominalRange_0_255` (`mfobjects.h`).
pub(in crate::camera) const MF_NOMINAL_RANGE_FULL: u32 = 1;
/// `MFVideoTransferMatrix_BT709` (`mfobjects.h`).
pub(in crate::camera) const MF_MATRIX_BT709: i32 = 1;
/// `MFVideoTransferMatrix_BT601` (`mfobjects.h`).
pub(in crate::camera) const MF_MATRIX_BT601: i32 = 2;

/// Sort rank assigned to native media types that require a Media Foundation decoder or color
/// converter (for example `MJPG` or `I420`).
pub(in crate::camera) const OTHER_FORMAT_RANK: u8 = 4;

/// Maximum FPS (in millihertz) used as a tie-breaker when no explicit frame rate was requested.
const DEFAULT_FPS_TIEBREAK_CAP_MHZ: u64 = 60_000;

/// Supported uncompressed Media Foundation video output pixel formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::camera) enum MfPixelFormat {
    Nv12,
    Yuy2,
    Rgb32,
    Argb32,
}

impl MfPixelFormat {
    /// Preference rank used when breaking ties between native media types of equal size and rate.
    pub(in crate::camera) const fn rank(self) -> u8 {
        match self {
            Self::Nv12 => 0,
            Self::Argb32 => 1,
            Self::Rgb32 => 2,
            Self::Yuy2 => 3,
        }
    }

    /// Tightly packed row width in bytes for a single row of `width` pixels.
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    pub(super) fn default_row_bytes_i32(self, width: u32) -> i32 {
        let bpp: u32 = match self {
            Self::Nv12 => 1,
            Self::Yuy2 => 2,
            Self::Rgb32 | Self::Argb32 => 4,
        };
        i32::try_from(width.saturating_mul(bpp)).unwrap_or(0)
    }
}

/// Summary of one native Media Foundation video stream media type for closest-match selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::camera) struct MediaTypeCandidate {
    /// Index passed back to `IMFSourceReader::GetNativeMediaType`.
    pub(in crate::camera) index: u32,
    pub(in crate::camera) width: u32,
    pub(in crate::camera) height: u32,
    pub(in crate::camera) fps_num: u32,
    pub(in crate::camera) fps_den: u32,
    /// Lower values are preferred when resolution and frame rate tie.
    pub(in crate::camera) format_rank: u8,
}

/// Returns `true` only when both the presenting adapter LUID and the capture D3D11 device's actual
/// adapter LUID are known and equal, making cross-API shared-texture delivery safe.
pub(in crate::camera) const fn allows_shared_texture(
    expected_luid: Option<(i32, u32)>,
    actual_luid: Option<(i32, u32)>,
) -> bool {
    match (expected_luid, actual_luid) {
        (Some((eh, el)), Some((ah, al))) => eh == ah && el == al,
        _ => false,
    }
}

/// Packs a `(high, low)` pair into a Media Foundation `UINT64` attribute (such as
/// `MF_MT_FRAME_SIZE` or `MF_MT_FRAME_RATE`).
pub(in crate::camera) const fn pack_mf_ratio(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

/// Unpacks a Media Foundation `UINT64` attribute into `(high, low)`.
pub(in crate::camera) const fn unpack_mf_ratio(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

fn fps_millihz(num: u32, den: u32) -> Option<u64> {
    if num == 0 || den == 0 {
        return None;
    }
    let den_u128 = u128::from(den);
    let rounded = (u128::from(num) * 1_000 + den_u128 / 2) / den_u128;
    u64::try_from(rounded).ok()
}

/// Returns indices into `candidates` ordered from best match to worst match for the requested
/// optional `width`, `height`, and `fps`.
///
/// Exact matches rank first; otherwise candidates are ordered by smallest Manhattan resolution
/// distance (preferring modes that cover the requested dimensions on ties), then closest frame
/// rate in millihertz (preferring rates at or above the requested rate on ties), then pixel-format
/// rank, then higher frame rate (capped at 60 fps) when no rate was requested, and finally native
/// media-type index for determinism.
pub(in crate::camera) fn rank_media_type_candidates(
    candidates: &[MediaTypeCandidate],
    req_width: Option<u32>,
    req_height: Option<u32>,
    req_fps: Option<u32>,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    let target_mhz = req_fps.map(|f| u64::from(f) * 1_000);
    order.sort_by_key(|&pos| {
        let c = candidates[pos];
        let (dim_dist, fits) = match (req_width, req_height) {
            (Some(rw), Some(rh)) => (
                u64::from(c.width.abs_diff(rw)) + u64::from(c.height.abs_diff(rh)),
                c.width >= rw && c.height >= rh,
            ),
            (Some(rw), None) => (u64::from(c.width.abs_diff(rw)), c.width >= rw),
            (None, Some(rh)) => (u64::from(c.height.abs_diff(rh)), c.height >= rh),
            (None, None) => (0, true),
        };
        let actual_mhz = fps_millihz(c.fps_num, c.fps_den);
        let (fps_diff, fps_at_least, tiebreak_fps) = match (target_mhz, actual_mhz) {
            (Some(target), Some(actual)) => (actual.abs_diff(target), actual >= target, 0),
            (Some(_), None) => (u64::MAX, false, 0),
            (None, Some(actual)) => (0, true, actual.min(DEFAULT_FPS_TIEBREAK_CAP_MHZ)),
            (None, None) => (0, true, 0),
        };
        (
            dim_dist,
            !fits,
            fps_diff,
            !fps_at_least,
            c.format_rank,
            Reverse(tiebreak_fps),
            c.index,
        )
    });
    order
}

/// Maps Media Foundation nominal-range and YUV-matrix attributes to `(full_range, ColorInfo)`.
pub(in crate::camera) fn mf_picture_color(
    nominal_range: Option<u32>,
    yuv_matrix: Option<i32>,
    height: u32,
) -> (bool, ColorInfo) {
    let full_range = nominal_range == Some(MF_NOMINAL_RANGE_FULL);
    let matrix = match yuv_matrix {
        Some(MF_MATRIX_BT601) => Matrix::Bt601,
        Some(MF_MATRIX_BT709) => Matrix::Bt709,
        _ if height < 720 => Matrix::Bt601,
        _ => Matrix::Bt709,
    };
    (
        full_range,
        ColorInfo {
            matrix,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::Srgb,
        },
    )
}

/// Maps `MF_MT_VIDEO_ROTATION` (counter-clockwise degrees to stand upright) to [`Orient`].
pub(in crate::camera) const fn mf_rotation_to_orient(degrees: u32) -> Orient {
    match degrees {
        90 => Orient::ROTATE_90_CW,
        180 => Orient::ROTATE_180,
        270 => Orient::ROTATE_270_CW,
        _ => Orient::UP,
    }
}

/// Maps a raw Media Foundation / Win32 `HRESULT` code to a structured [`CameraError`].
pub(in crate::camera) fn classify_mf_hresult(code: u32, what: &str, detail: &str) -> CameraError {
    let detail = detail.trim();
    let msg = if detail.is_empty() {
        format!("{what} ({code:#010x})")
    } else {
        format!("{what}: {detail}")
    };
    match code {
        // `E_ACCESSDENIED`.
        0x8007_0005 => CameraError::PermissionDenied(msg),
        // `MF_E_VIDEO_DEVICE_LOCKED`, `MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED`,
        // `ERROR_SHARING_VIOLATION`.
        0xC00D_4E24 | 0xC00D_3EA3 | 0x8007_0020 => CameraError::Busy(msg),
        // `MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED`, `MF_E_NOT_AVAILABLE`,
        // `ERROR_FILE_NOT_FOUND`, `ERROR_NOT_FOUND`.
        0xC00D_3EA2 | 0xC00D_36D6 | 0x8007_0002 | 0x8007_0490 => CameraError::DeviceNotFound(msg),
        // `MF_E_INVALIDMEDIATYPE`, `MF_E_UNSUPPORTED_BYTESTREAM_TYPE`,
        // `MF_E_UNSUPPORTED_FORMAT`, `MF_E_TOPO_CODEC_NOT_FOUND`.
        0xC00D_36B4 | 0xC00D_36C4 | 0xC00D_3E98 | 0xC00D_5212 => CameraError::Unsupported(msg),
        _ => CameraError::Backend(msg),
    }
}

/// Computes the byte offset of scanline 0 inside a 1D-locked `IMFMediaBuffer` of length `buf_len`.
///
/// Positive strides start at byte `0`; negative (bottom-up DIB) strides start at the last row
/// `(height - 1) * |pitch|`.
pub(in crate::camera) fn resolve_1d_scanline0_offset(
    buf_len: usize,
    pitch: i32,
    height: u32,
) -> Option<usize> {
    if height == 0 || pitch == 0 {
        return None;
    }
    if pitch > 0 {
        return (buf_len > 0).then_some(0);
    }
    let abs_pitch = pitch.unsigned_abs() as usize;
    let span = (height as usize - 1).checked_mul(abs_pitch)?;
    (span < buf_len).then_some(span)
}

fn validate_strided_span(
    buf_len: usize,
    scanline0_offset: usize,
    pitch: i32,
    row_bytes: usize,
    height: usize,
) -> Result<usize, String> {
    let abs_pitch = pitch.unsigned_abs() as usize;
    if height == 0 || row_bytes == 0 || abs_pitch < row_bytes {
        return Err("invalid camera frame stride".into());
    }
    let span = (height - 1)
        .checked_mul(abs_pitch)
        .ok_or_else(|| "camera frame stride overflow".to_owned())?;
    if pitch > 0 {
        let last_start = scanline0_offset
            .checked_add(span)
            .ok_or_else(|| "camera frame offset overflow".to_owned())?;
        if last_start
            .checked_add(row_bytes)
            .is_none_or(|end| end > buf_len)
        {
            return Err("camera frame buffer is smaller than expected".into());
        }
    } else {
        if scanline0_offset.checked_sub(span).is_none() {
            return Err("camera frame buffer underflow for negative stride".into());
        }
        if scanline0_offset
            .checked_add(row_bytes)
            .is_none_or(|end| end > buf_len)
        {
            return Err("camera frame buffer is smaller than expected".into());
        }
    }
    Ok(abs_pitch)
}

fn nv12_luma_rows(stride: usize, avail: usize, coded_h: usize, uv_rows: usize) -> Option<usize> {
    if stride == 0 {
        return None;
    }
    let inferred = (u128::from(avail as u64) * 2) / (3 * u128::from(stride as u64));
    let rows = usize::try_from(inferred).ok()?.max(coded_h);
    (rows.checked_add(uv_rows)?.checked_mul(stride)? <= avail).then_some(rows)
}

fn copy_strided_packed_rows(
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    format: Format,
) -> Result<ByteFrame, String> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w
        .checked_mul(4)
        .ok_or_else(|| "camera frame width overflow".to_owned())?;
    let abs_pitch = validate_strided_span(buf.len(), scanline0_offset, pitch, row_bytes, h)?;
    let total = row_bytes
        .checked_mul(h)
        .ok_or_else(|| "camera frame size overflow".to_owned())?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| "camera frame allocation failed".to_owned())?;
    for row in 0..h {
        let start = if pitch > 0 {
            scanline0_offset + row * abs_pitch
        } else {
            scanline0_offset - row * abs_pitch
        };
        out.extend_from_slice(&buf[start..start + row_bytes]);
    }
    Ok(ByteFrame::new(
        width,
        height,
        format,
        ColorInfo::default(),
        [out, Vec::new()],
    ))
}

fn unpack_nv12(
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
) -> Result<ByteFrame, String> {
    let w = (width & !1) as usize;
    let h = (height & !1) as usize;
    if w < 2 || h < 2 {
        return Err("NV12 camera frame is smaller than 2x2".into());
    }
    let (coded_w, coded_h) = (width as usize, height as usize);
    let uv_w = coded_w
        .div_ceil(2)
        .checked_mul(2)
        .ok_or_else(|| "camera frame width overflow".to_owned())?;
    let stride = pitch.unsigned_abs() as usize;
    if stride < uv_w {
        return Err("invalid camera frame stride".into());
    }
    let min_uv = coded_h.div_ceil(2);
    let small = || "camera NV12 buffer is smaller than expected".to_owned();
    let (uv_base, uv_rows) = if pitch > 0 {
        let avail = buf
            .len()
            .checked_sub(scanline0_offset)
            .ok_or_else(|| "camera NV12 scanline offset out of range".to_owned())?;
        let rows = nv12_luma_rows(stride, avail, coded_h, min_uv).ok_or_else(small)?;
        let uv_off = rows.checked_mul(stride).ok_or_else(small)?;
        let uv_base = scanline0_offset.checked_add(uv_off).ok_or_else(small)?;
        (uv_base, min_uv)
    } else {
        // Bottom-up MF buffer: `scanline0_offset` is visual row 0 (highest-addressed Y row),
        // and the UV plane begins immediately above it at `scanline0_offset + stride`.
        validate_strided_span(buf.len(), scanline0_offset, pitch, uv_w, coded_h)?;
        let uv_base = scanline0_offset.checked_add(stride).ok_or_else(small)?;
        let uv_rows = nv12_luma_rows(stride, buf.len(), coded_h, min_uv)
            .filter(|&r| (r - 1).checked_mul(stride) == Some(scanline0_offset))
            .map_or(min_uv, |r| r.div_ceil(2));
        let uv_bytes = uv_rows.checked_mul(stride).ok_or_else(small)?;
        if uv_base
            .checked_add(uv_bytes)
            .is_none_or(|end| end > buf.len())
        {
            return Err(small());
        }
        (uv_base, uv_rows)
    };
    let luma_len = w
        .checked_mul(h)
        .ok_or_else(|| "camera frame size overflow".to_owned())?;
    let chroma_len = luma_len / 2;
    let mut luma = Vec::new();
    luma.try_reserve_exact(luma_len)
        .map_err(|_| "camera frame allocation failed".to_owned())?;
    let mut chroma = Vec::new();
    chroma
        .try_reserve_exact(chroma_len)
        .map_err(|_| "camera frame allocation failed".to_owned())?;
    for row in 0..h {
        let start = if pitch > 0 {
            scanline0_offset + row * stride
        } else {
            scanline0_offset - row * stride
        };
        luma.extend_from_slice(&buf[start..start + w]);
    }
    for row in 0..(h / 2) {
        let row_idx = if pitch > 0 { row } else { uv_rows - 1 - row };
        let start = uv_base + row_idx * stride;
        chroma.extend_from_slice(&buf[start..start + w]);
    }
    let fmt = if full_range {
        Format::Nv12Full
    } else {
        Format::Nv12Video
    };
    Ok(ByteFrame::new(
        w as u32,
        h as u32,
        fmt,
        color,
        [luma, chroma],
    ))
}

fn convert_yuy2_to_nv12(
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
) -> Result<ByteFrame, String> {
    let w = (width & !1) as usize;
    let h = (height & !1) as usize;
    if w < 2 || h < 2 {
        return Err("YUY2 camera frame is smaller than 2x2".into());
    }
    let row_bytes = w
        .checked_mul(2)
        .ok_or_else(|| "camera frame width overflow".to_owned())?;
    let abs_pitch = validate_strided_span(buf.len(), scanline0_offset, pitch, row_bytes, h)?;
    let luma_len = w
        .checked_mul(h)
        .ok_or_else(|| "camera frame size overflow".to_owned())?;
    let chroma_len = luma_len / 2;
    let mut luma = Vec::new();
    luma.try_reserve_exact(luma_len)
        .map_err(|_| "camera frame allocation failed".to_owned())?;
    let mut chroma = Vec::new();
    chroma
        .try_reserve_exact(chroma_len)
        .map_err(|_| "camera frame allocation failed".to_owned())?;
    let row_start = |row: usize| -> usize {
        if pitch > 0 {
            scanline0_offset + row * abs_pitch
        } else {
            scanline0_offset - row * abs_pitch
        }
    };
    for pair in 0..(h / 2) {
        let r0_off = row_start(pair * 2);
        let r1_off = row_start(pair * 2 + 1);
        let r0 = &buf[r0_off..r0_off + row_bytes];
        let r1 = &buf[r1_off..r1_off + row_bytes];
        for px in r0.chunks_exact(4) {
            luma.push(px[0]);
            luma.push(px[2]);
        }
        for px in r1.chunks_exact(4) {
            luma.push(px[0]);
            luma.push(px[2]);
        }
        for (p0, p1) in r0.chunks_exact(4).zip(r1.chunks_exact(4)) {
            chroma.push(((u16::from(p0[1]) + u16::from(p1[1]) + 1) >> 1) as u8);
            chroma.push(((u16::from(p0[3]) + u16::from(p1[3]) + 1) >> 1) as u8);
        }
    }
    let fmt = if full_range {
        Format::Nv12Full
    } else {
        Format::Nv12Video
    };
    Ok(ByteFrame::new(
        w as u32,
        h as u32,
        fmt,
        color,
        [luma, chroma],
    ))
}

/// Unpacks or converts a locked CPU Media Foundation video frame into a tightly packed
/// [`ByteFrame`].
pub(in crate::camera) fn unpack_cpu_frame(
    pixel: MfPixelFormat,
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
) -> Result<ByteFrame, String> {
    match pixel {
        MfPixelFormat::Nv12 => unpack_nv12(
            buf,
            scanline0_offset,
            pitch,
            width,
            height,
            full_range,
            color,
        ),
        MfPixelFormat::Yuy2 => convert_yuy2_to_nv12(
            buf,
            scanline0_offset,
            pitch,
            width,
            height,
            full_range,
            color,
        ),
        MfPixelFormat::Rgb32 => {
            copy_strided_packed_rows(buf, scanline0_offset, pitch, width, height, Format::Bgrx)
        }
        MfPixelFormat::Argb32 => {
            copy_strided_packed_rows(buf, scanline0_offset, pitch, width, height, Format::Bgra)
        }
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[allow(unsafe_code)]
pub(super) mod imp {
    use crate::audio::wasapi::ComGuard;
    use crate::camera::{CameraDevice, CameraPosition, MediaPermission, clean_device_string};
    use crate::win_com::mf::{
        IMFActivate, IMFAttributes, IMFDXGIDeviceManager, IMFMediaSource, IMFMediaType,
        IMFSourceReader, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    };
    use crate::win_com::{DxWrapper, HResult};
    use rune_win32::Win32::Foundation::HMODULE;
    use rune_win32::Win32::System::Com::CoTaskMemFree;
    use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
    use std::ffi::{CStr, c_void};
    use std::ptr;
    use std::sync::OnceLock;

    pub(in crate::camera) const IS_SUPPORTED: bool = true;

    /// `MF_VERSION`: `MF_SDK_VERSION << 16 | MF_API_VERSION` (`mfapi.h`).
    const MF_VERSION: u32 = 0x0002_0070;
    /// `MFSTARTUP_FULL` (`mfapi.h`).
    const MFSTARTUP_FULL: u32 = 0;

    type MfStartupFn = unsafe extern "system" fn(u32, u32) -> HResult;
    type MfShutdownFn = unsafe extern "system" fn() -> HResult;
    type MfCreateAttributesFn = unsafe extern "system" fn(*mut *mut c_void, u32) -> HResult;
    type MfEnumDeviceSourcesFn =
        unsafe extern "system" fn(*mut c_void, *mut *mut *mut c_void, *mut u32) -> HResult;
    type MfCreateMediaTypeFn = unsafe extern "system" fn(*mut *mut c_void) -> HResult;
    type MfCreateDxgiDeviceManagerFn =
        unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HResult;
    type MfCreateSourceReaderFromMediaSourceFn =
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult;

    pub(super) struct CameraMfApi {
        startup: MfStartupFn,
        shutdown: MfShutdownFn,
        create_attributes: MfCreateAttributesFn,
        enum_device_sources: MfEnumDeviceSourcesFn,
        create_media_type: Option<MfCreateMediaTypeFn>,
        create_device_manager: Option<MfCreateDxgiDeviceManagerFn>,
        create_reader: Option<MfCreateSourceReaderFromMediaSourceFn>,
    }

    static CAMERA_MF_API: OnceLock<Option<CameraMfApi>> = OnceLock::new();

    /// Resolves `name` from a process-cached Win32 module handle as function pointer `F`.
    ///
    /// # Safety
    /// `F` must match the exact ABI signature of the exported symbol `name`.
    unsafe fn lookup_symbol<F: Copy>(module: HMODULE, name: &CStr) -> Option<F> {
        // SAFETY: `module` is a live process-cached `HMODULE` and `name` is NUL-terminated.
        let proc = unsafe { GetProcAddress(module, name.as_ptr().cast()) }?;
        debug_assert_eq!(size_of::<F>(), size_of_val(&proc));
        // SAFETY: Caller guarantees `F` matches the exported symbol's ABI signature.
        Some(unsafe { std::mem::transmute_copy(&proc) })
    }

    impl CameraMfApi {
        pub(super) fn get() -> Option<&'static Self> {
            CAMERA_MF_API.get_or_init(Self::load).as_ref()
        }

        fn load() -> Option<Self> {
            let plat = rune_gpu::d3d11_interop::load_system_dll("mfplat.dll")?;
            let mf = rune_gpu::d3d11_interop::load_system_dll("mf.dll")?;
            let rw = rune_gpu::d3d11_interop::load_system_dll("mfreadwrite.dll");
            // SAFETY: Every symbol name and function pointer type matches `mfapi.h` / `mfidl.h` /
            // `mfreadwrite.h`; System32 DLL handles returned by `load_system_dll` stay loaded for
            // the process lifetime.
            unsafe {
                Some(Self {
                    startup: lookup_symbol(plat, c"MFStartup")?,
                    shutdown: lookup_symbol(plat, c"MFShutdown")?,
                    create_attributes: lookup_symbol(plat, c"MFCreateAttributes")?,
                    enum_device_sources: lookup_symbol(mf, c"MFEnumDeviceSources")?,
                    create_media_type: lookup_symbol(plat, c"MFCreateMediaType"),
                    create_device_manager: lookup_symbol(plat, c"MFCreateDXGIDeviceManager"),
                    create_reader: rw
                        .and_then(|m| lookup_symbol(m, c"MFCreateSourceReaderFromMediaSource")),
                })
            }
        }

        pub(super) fn supports_capture(&self) -> bool {
            self.create_reader.is_some()
        }

        pub(super) fn attributes(&self, count: u32) -> Result<IMFAttributes, HResult> {
            let mut raw = ptr::null_mut();
            // SAFETY: `MFCreateAttributes` writes one owned `IMFAttributes` pointer into `raw`.
            unsafe { (self.create_attributes)(&mut raw, count) }.ok()?;
            // SAFETY: `raw` is null or an owned `IMFAttributes` COM pointer returned above.
            unsafe { IMFAttributes::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
        }

        pub(super) fn create_vidcap_filter(&self) -> Option<IMFAttributes> {
            let attrs = self.attributes(1).ok()?;
            // SAFETY: `attrs` is a live `IMFAttributes` store; both GUIDs are static references.
            unsafe {
                attrs.SetGUID(
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                )
            }
            .ok()?;
            Some(attrs)
        }

        pub(super) fn media_type(&self) -> Option<Result<IMFMediaType, HResult>> {
            let create = self.create_media_type?;
            let mut raw = ptr::null_mut();
            // SAFETY: `MFCreateMediaType` writes one owned `IMFMediaType` pointer into `raw`.
            let hr = unsafe { create(&mut raw) };
            if hr.is_err() {
                return Some(Err(hr));
            }
            // SAFETY: `raw` is null or an owned `IMFMediaType` COM pointer returned above.
            Some(unsafe { IMFMediaType::from_raw_opt(raw) }.ok_or(HResult::E_POINTER))
        }

        pub(super) fn device_manager(
            &self,
        ) -> Option<Result<(IMFDXGIDeviceManager, u32), HResult>> {
            let create = self.create_device_manager?;
            let mut token = 0u32;
            let mut raw = ptr::null_mut();
            // SAFETY: `MFCreateDXGIDeviceManager` writes `token` and one owned COM pointer.
            let hr = unsafe { create(&mut token, &mut raw) };
            if hr.is_err() {
                return Some(Err(hr));
            }
            // SAFETY: `raw` is null or an owned `IMFDXGIDeviceManager` COM pointer returned above.
            Some(
                unsafe { IMFDXGIDeviceManager::from_raw_opt(raw) }
                    .ok_or(HResult::E_POINTER)
                    .map(|mgr| (mgr, token)),
            )
        }

        pub(super) fn create_reader_from_source(
            &self,
            source: &IMFMediaSource,
            attrs: &IMFAttributes,
        ) -> Option<Result<IMFSourceReader, HResult>> {
            let create = self.create_reader?;
            let mut raw = ptr::null_mut();
            // SAFETY: `source` and `attrs` are live COM objects; `raw` receives one owned reader.
            let hr = unsafe { create(source.as_raw(), attrs.as_raw(), &mut raw) };
            if hr.is_err() {
                return Some(Err(hr));
            }
            // SAFETY: `raw` is null or an owned `IMFSourceReader` COM pointer returned above.
            Some(unsafe { IMFSourceReader::from_raw_opt(raw) }.ok_or(HResult::E_POINTER))
        }
    }

    /// RAII guard pairing one successful `MFStartup` call with a matching `MFShutdown` on drop.
    pub(super) struct MfGuard {
        shutdown: MfShutdownFn,
    }

    impl MfGuard {
        pub(super) fn startup(api: &CameraMfApi) -> Option<Self> {
            // SAFETY: `MFStartup` is safe to call after COM is initialized and is refcounted.
            let hr = unsafe { (api.startup)(MF_VERSION, MFSTARTUP_FULL) };
            if hr.is_err() {
                return None;
            }
            Some(Self {
                shutdown: api.shutdown,
            })
        }
    }

    impl Drop for MfGuard {
        fn drop(&mut self) {
            // SAFETY: Matches the single successful `MFStartup` call in `MfGuard::startup`; all
            // Media Foundation COM objects are declared after this guard so they release first.
            let _hr = unsafe { (self.shutdown)() };
        }
    }

    struct CoTaskMemGuard(*mut c_void);

    impl Drop for CoTaskMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an array buffer allocated by `MFEnumDeviceSources` via COM.
                unsafe { CoTaskMemFree(self.0) };
            }
        }
    }

    /// Enumerates video capture `IMFActivate` objects paired with their cleaned symbolic link and
    /// friendly display name, skipping entries with empty symbolic links.
    pub(super) fn enum_video_activates(api: &CameraMfApi) -> Vec<(String, String, IMFActivate)> {
        let Some(filter) = api.create_vidcap_filter() else {
            return Vec::new();
        };
        let mut sources: *mut *mut c_void = ptr::null_mut();
        let mut count: u32 = 0;
        // SAFETY: `filter` is a live `IMFAttributes`; `sources` and `count` are valid out-pointers.
        let hr = unsafe { (api.enum_device_sources)(filter.as_raw(), &mut sources, &mut count) };
        if hr.is_err() || sources.is_null() {
            return Vec::new();
        }
        let _array_guard = CoTaskMemGuard(sources.cast());

        // Wrap every returned `IMFActivate *` before reading attributes so every COM pointer is
        // released even if an early exit or unwind occurs mid-loop.
        let mut activates = Vec::with_capacity(count as usize);
        for idx in 0..count as usize {
            // SAFETY: `MFEnumDeviceSources` wrote `count` `IMFActivate *` slots into `sources`.
            let raw = unsafe { *sources.add(idx) };
            // SAFETY: `raw` is null or an owned `IMFActivate` COM pointer transferred to us.
            if let Some(activate) = unsafe { IMFActivate::from_raw_opt(raw) } {
                activates.push(activate);
            }
        }

        let mut out = Vec::with_capacity(activates.len());
        for activate in activates {
            // SAFETY: `activate` is a live `IMFActivate` COM instance.
            let id_raw = unsafe {
                activate
                    .GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
            };
            let Some(id) = id_raw
                .ok()
                .map(|s| clean_device_string(&s))
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            // SAFETY: `activate` is a live `IMFActivate` COM instance.
            let name =
                unsafe { activate.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME) }
                    .unwrap_or_default();
            out.push((id, name, activate));
        }
        out
    }

    pub(in crate::camera) fn permission() -> MediaPermission {
        MediaPermission::Granted
    }

    pub(in crate::camera) fn request_permission(callback: Box<dyn FnOnce(MediaPermission) + Send>) {
        callback(MediaPermission::Granted);
    }

    pub(in crate::camera) fn list_devices() -> Vec<CameraDevice> {
        let Ok(_com) = ComGuard::init() else {
            return Vec::new();
        };
        let Some(api) = CameraMfApi::get() else {
            return Vec::new();
        };
        let Some(_mf) = MfGuard::startup(api) else {
            return Vec::new();
        };
        let activates = enum_video_activates(api);
        let mut devices = Vec::with_capacity(activates.len());
        for (id, name, _activate) in activates {
            let is_default = devices.is_empty();
            devices.push(CameraDevice::new(
                id,
                name,
                is_default,
                CameraPosition::Unknown,
            ));
        }
        devices
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(in crate::camera) use imp::{IS_SUPPORTED, list_devices, permission, request_permission};
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(in crate::camera) use stream::{WindowsSession, start};
