//! GStreamer `video/x-raw` caps/format negotiation, colorimetry parsing, plane layout resolution,
//! and CPU frame unpacking into [`ByteFrame`].
//!
//! Pure Rust (zero `unsafe`) so format negotiation and frame packing tests run on every platform.

use crate::frame::plane_pool::{FramePoolKey, PlaneBufferPool, PooledByteFrame};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, PlaneRecycler, Transfer, matrix_kr_kb};
use std::sync::Arc;

/// Caps string requested on the video `appsink` when dmabuf import is unavailable or disabled.
///
/// Prefers `NV12` (zero CPU colour conversion for H.264/HEVC/VP9/AV1; Rune samples NV12 directly
/// on the GPU) and accepts `BGRA` / `RGBA` for RGB or alpha-bearing streams.
pub(super) const VIDEO_APPSINK_CAPS: &str = "video/x-raw,format=(string){NV12,BGRA,RGBA}";

/// DRM fourcc `NV12` (8-bit 4:2:0 biplanar Y + interleaved CbCr).
pub(crate) const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
/// DRM fourcc `P010` (10-bit 4:2:0 biplanar left-aligned in `u16`).
pub(crate) const DRM_FORMAT_P010: u32 = u32::from_le_bytes(*b"P010");
/// DRM fourcc `AR24` (`DRM_FORMAT_ARGB8888`, `[B, G, R, A]` bytes in memory / GStreamer `BGRA`).
pub(crate) const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
/// DRM fourcc `XR24` (`DRM_FORMAT_XRGB8888`, `[B, G, R, x]` bytes in memory / GStreamer `BGRx`).
pub(crate) const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
/// DRM fourcc `AB24` (`DRM_FORMAT_ABGR8888`, `[R, G, B, A]` bytes in memory / GStreamer `RGBA`).
pub(crate) const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
/// DRM fourcc `XB24` (`DRM_FORMAT_XBGR8888`, `[R, G, B, x]` bytes in memory / GStreamer `RGBx`).
pub(crate) const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");
/// Explicit linear DRM format modifier (`0`).
pub(crate) const DRM_FORMAT_MOD_LINEAR: u64 = 0;
/// Implicit/invalid DRM format modifier sentinel (`0x00ff_ffff_ffff_ffff`), forbidden under
/// `VK_EXT_image_drm_format_modifier`.
pub(crate) const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

#[cfg(target_os = "linux")]
const _: () = {
    use crate::native_surface::linux as ns;
    assert!(DRM_FORMAT_NV12 == ns::DRM_FORMAT_NV12);
    assert!(DRM_FORMAT_P010 == ns::DRM_FORMAT_P010);
    assert!(DRM_FORMAT_ARGB8888 == ns::DRM_FORMAT_ARGB8888);
    assert!(DRM_FORMAT_XRGB8888 == ns::DRM_FORMAT_XRGB8888);
    assert!(DRM_FORMAT_ABGR8888 == ns::DRM_FORMAT_ABGR8888);
    assert!(DRM_FORMAT_XBGR8888 == ns::DRM_FORMAT_XBGR8888);
    assert!(DRM_FORMAT_MOD_LINEAR == ns::DRM_FORMAT_MOD_LINEAR);
    assert!(DRM_FORMAT_MOD_INVALID == ns::DRM_FORMAT_MOD_INVALID);
};

/// Ordered video dmabuf fourcc priority table: `(drm_fourcc, drm_format_tag, gst_legacy_format)`.
///
/// Advertises biplanar YUV (`NV12`, `P010`) ahead of packed RGB so hardware video decoders keep
/// their native zero-conversion output format.
const VIDEO_DRM_FORMATS: &[(u32, &str, &str)] = &[
    (DRM_FORMAT_NV12, "NV12", "NV12"),
    (DRM_FORMAT_P010, "P010", "P010_10LE"),
    (DRM_FORMAT_ARGB8888, "AR24", "BGRA"),
    (DRM_FORMAT_XRGB8888, "XR24", "BGRx"),
    (DRM_FORMAT_ABGR8888, "AB24", "RGBA"),
    (DRM_FORMAT_XBGR8888, "XB24", "RGBx"),
];

/// Parsed explicit DRM `(fourcc, modifier)` descriptor negotiated on a `memory:DMABuf` `appsink`
/// pad. Never carries [`DRM_FORMAT_MOD_INVALID`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DrmFormatCaps {
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
}

/// Builds the GStreamer `appsink` caps string for Linux video playback.
///
/// - When `!allow_dmabuf` or `import_formats` contains no explicit supported video `(fourcc,
///   modifier)` pairs (for example headless `StillDecoder`, software renderer, or a Vulkan device
///   without `VK_EXT_external_memory_dma_buf`), returns [`VIDEO_APPSINK_CAPS`] (system memory).
/// - Otherwise emits:
///   1. GStreamer 1.24+ explicit-modifier `video/x-raw(memory:DMABuf),format=(string)DMA_DRM,drm-format=(string){...}`
///      (formatting `DRM_FORMAT_MOD_LINEAR` as `<FOURCC>` and non-linear explicit modifiers as
///      `<FOURCC>:0x<16-hex-modifier>`, strictly excluding `DRM_FORMAT_MOD_INVALID`);
///   2. Legacy linear `video/x-raw(memory:DMABuf),format=(string){...}` when at least one video
///      fourcc supports `DRM_FORMAT_MOD_LINEAR`;
///   3. System-memory fallback `; video/x-raw,format=(string){NV12,BGRA,RGBA}`.
pub(crate) fn build_appsink_caps(import_formats: &[(u32, u64)], allow_dmabuf: bool) -> String {
    if !allow_dmabuf || import_formats.is_empty() {
        return VIDEO_APPSINK_CAPS.to_owned();
    }

    let mut drm_entries: Vec<String> = Vec::new();
    let mut legacy_linear: Vec<&'static str> = Vec::new();

    for &(fourcc, drm_tag, gst_legacy) in VIDEO_DRM_FORMATS {
        for &(cand_fourcc, modifier) in import_formats {
            if cand_fourcc != fourcc || modifier == DRM_FORMAT_MOD_INVALID {
                continue;
            }
            let entry = if modifier == DRM_FORMAT_MOD_LINEAR {
                if !legacy_linear.contains(&gst_legacy) {
                    legacy_linear.push(gst_legacy);
                }
                drm_tag.to_owned()
            } else {
                format!("{drm_tag}:0x{modifier:016x}")
            };
            if !drm_entries.contains(&entry) {
                drm_entries.push(entry);
            }
        }
    }

    if drm_entries.is_empty() {
        return VIDEO_APPSINK_CAPS.to_owned();
    }

    let mut out = format!(
        "video/x-raw(memory:DMABuf),format=(string)DMA_DRM,drm-format=(string){{{}}}",
        drm_entries.join(","),
    );
    if !legacy_linear.is_empty() {
        out.push_str("; video/x-raw(memory:DMABuf),format=(string){");
        out.push_str(&legacy_linear.join(","));
        out.push('}');
    }
    out.push_str("; ");
    out.push_str(VIDEO_APPSINK_CAPS);
    out
}

fn parse_drm_fourcc_name(name: &str) -> Option<u32> {
    match name {
        "NV12" => Some(DRM_FORMAT_NV12),
        "P010" | "P010_10LE" => Some(DRM_FORMAT_P010),
        "AR24" | "BGRA" | "ARGB8888" => Some(DRM_FORMAT_ARGB8888),
        "XR24" | "BGRx" | "XRGB8888" => Some(DRM_FORMAT_XRGB8888),
        "AB24" | "RGBA" | "ABGR8888" => Some(DRM_FORMAT_ABGR8888),
        "XB24" | "RGBx" | "XBGR8888" => Some(DRM_FORMAT_XBGR8888),
        _ => None,
    }
}

fn parse_drm_format_token(raw: &str) -> Option<DrmFormatCaps> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (fourcc_str, modifier) = match trimmed.split_once(':') {
        None => (trimmed, DRM_FORMAT_MOD_LINEAR),
        Some((tag, mod_raw)) => {
            if mod_raw.contains(':') {
                return None;
            }
            let hex = mod_raw.strip_prefix("0x").or_else(|| mod_raw.strip_prefix("0X"))?;
            if hex.is_empty() || hex.len() > 16 {
                return None;
            }
            let modifier = u64::from_str_radix(hex, 16).ok()?;
            if modifier == DRM_FORMAT_MOD_INVALID {
                return None;
            }
            (tag, modifier)
        }
    };
    let fourcc = parse_drm_fourcc_name(fourcc_str)?;
    Some(DrmFormatCaps { fourcc, modifier })
}

/// Parses negotiated `video/x-raw(memory:DMABuf)` `format` and optional `drm-format` strings into
/// an explicit [`DrmFormatCaps`].
///
/// Accepts GStreamer 1.24+ `DMA_DRM` (`<FOURCC>` or `<FOURCC>:0x<MOD>`) as well as legacy linear
/// `memory:DMABuf` formats (`NV12`, `P010` / `P010_10LE`, `BGRA`/`ARGB8888`, `BGRx`/`XRGB8888`,
/// `RGBA`/`ABGR8888`, `RGBx`/`XBGR8888`). Rejects [`DRM_FORMAT_MOD_INVALID`] and unknown fourccs
/// so the caller falls back cleanly to CPU mapping.
pub(super) fn parse_drm_format_caps(
    format: &str,
    drm_format: Option<&str>,
) -> Option<DrmFormatCaps> {
    let format = format.trim();
    if format == "DMA_DRM" {
        return parse_drm_format_token(drm_format?);
    }
    if let Some(drm_raw) = drm_format.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_drm_format_token(drm_raw);
    }
    let fourcc = parse_drm_fourcc_name(format)?;
    Some(DrmFormatCaps { fourcc, modifier: DRM_FORMAT_MOD_LINEAR })
}

/// Policy when a pulled video sample cannot be wrapped as a zero-copy `Dmabuf`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DmabufFallbackAction {
    /// Sample is system memory or explicit `DRM_FORMAT_MOD_LINEAR`: safe to map and unpack on CPU
    /// via `gst_buffer_map`.
    CpuMapCurrentSample,
    /// Sample is invalid/unsupported `DMA_DRM` or carries a non-linear (tiled/compressed) DRM
    /// modifier: NEVER CPU-map tiled memory linearly; instead downgrade `appsink` to
    /// [`VIDEO_APPSINK_CAPS`], push upstream `GST_EVENT_RECONFIGURE`, and skip this sample.
    DowngradeAndSkip,
}

/// Decides whether a sample whose dmabuf extraction was skipped or failed may fall back to
/// same-buffer linear `gst_buffer_map` unpacking, or must downgrade `appsink` to system-memory
/// caps and skip the frame.
pub(super) fn classify_dmabuf_fallback(
    has_dmabuf_feature: bool,
    format_name: &str,
    drm: Option<DrmFormatCaps>,
) -> DmabufFallbackAction {
    if !has_dmabuf_feature {
        return DmabufFallbackAction::CpuMapCurrentSample;
    }
    if format_name.trim() == "DMA_DRM" {
        return match drm {
            Some(d) if d.modifier == DRM_FORMAT_MOD_LINEAR => {
                DmabufFallbackAction::CpuMapCurrentSample
            }
            _ => DmabufFallbackAction::DowngradeAndSkip,
        };
    }
    match drm {
        Some(d) if d.modifier != DRM_FORMAT_MOD_LINEAR => DmabufFallbackAction::DowngradeAndSkip,
        _ => DmabufFallbackAction::CpuMapCurrentSample,
    }
}

/// Maximum accepted frame side when unpacking untrusted decoder caps, guarding against huge
/// allocations from malformed streams.
pub(super) const MAX_VIDEO_DIM: u32 = 16_384;

/// Negotiated `video/x-raw` pixel format accepted by our `appsink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GstPixelFormat {
    Nv12,
    P010,
    Bgra,
    Bgrx,
    Rgba,
    Rgbx,
}

impl GstPixelFormat {
    /// Parses a GStreamer `video/x-raw` `format` string.
    pub(super) fn parse(name: &str) -> Option<Self> {
        match name {
            "NV12" => Some(Self::Nv12),
            "P010_10LE" => Some(Self::P010),
            "BGRA" => Some(Self::Bgra),
            "BGRx" => Some(Self::Bgrx),
            "RGBA" => Some(Self::Rgba),
            "RGBx" => Some(Self::Rgbx),
            _ => None,
        }
    }

    /// Maps a supported DRM fourcc to its matching [`GstPixelFormat`].
    pub(super) fn from_drm_fourcc(fourcc: u32) -> Option<Self> {
        match fourcc {
            DRM_FORMAT_NV12 => Some(Self::Nv12),
            DRM_FORMAT_P010 => Some(Self::P010),
            DRM_FORMAT_ARGB8888 => Some(Self::Bgra),
            DRM_FORMAT_XRGB8888 => Some(Self::Bgrx),
            DRM_FORMAT_ABGR8888 => Some(Self::Rgba),
            DRM_FORMAT_XBGR8888 => Some(Self::Rgbx),
            _ => None,
        }
    }
}

/// Parsed video stream caps negotiated on the `appsink` pad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NegotiatedCaps {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: GstPixelFormat,
    pub(super) full_range: bool,
    pub(super) color: ColorInfo,
    pub(super) frame_duration: Option<f64>,
}

/// Parses a GStreamer `framerate` fraction (`num/den`) into nominal frame duration in seconds.
pub(super) fn parse_framerate(num: i32, den: i32) -> Option<f64> {
    if num <= 0 || den <= 0 {
        return None;
    }
    let dur = f64::from(den) / f64::from(num);
    (dur.is_finite() && dur > 0.0).then_some(dur)
}

/// Parses a GStreamer `colorimetry` caps string (either a named preset like `"bt709"` / `"bt601"`
/// / `"sRGB"` or a numeric `"<range>:<matrix>:<transfer>:<primaries>"` tuple) into `(full_range,
/// ColorInfo)`.
pub(super) fn parse_colorimetry(
    colorimetry: Option<&str>,
    format: GstPixelFormat,
) -> (bool, ColorInfo) {
    let default_yuv = (
        false,
        ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
    );
    let default_rgb = (true, ColorInfo::default());
    let fallback = match format {
        GstPixelFormat::Nv12 | GstPixelFormat::P010 => default_yuv,
        GstPixelFormat::Bgra
        | GstPixelFormat::Bgrx
        | GstPixelFormat::Rgba
        | GstPixelFormat::Rgbx => default_rgb,
    };
    let Some(raw) = colorimetry.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    match raw {
        "bt601" => (
            false,
            ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        ),
        "bt709" | "smpte240m" => (
            false,
            ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        ),
        "bt2020" | "bt2020-10" => (
            false,
            ColorInfo {
                matrix: Matrix::Bt2020,
                transfer: Transfer::Bt709,
                gamut: ColorGamut::Bt2020,
            },
        ),
        "sRGB" | "srgb" => (
            true,
            ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb },
        ),
        _ => {
            let mut parts = raw.split(':');
            let (Some(r), Some(m), Some(t), Some(p), None) =
                (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return fallback;
            };
            let full_range = match r.parse::<u32>() {
                Ok(1) => true,  // GST_VIDEO_COLOR_RANGE_0_255
                Ok(2) => false, // GST_VIDEO_COLOR_RANGE_16_235
                _ => fallback.0,
            };
            let matrix = match m.parse::<u32>() {
                Ok(2 | 4) => Matrix::Bt601, // FCC / BT601
                Ok(1 | 3) => Matrix::Bt709, // RGB / BT709
                Ok(6) => Matrix::Bt2020,    // BT2020
                _ => fallback.1.matrix,
            };
            let transfer = match t.parse::<u32>() {
                Ok(1) => Transfer::Linear,               // GAMMA10
                Ok(5 | 11 | 13 | 15) => Transfer::Bt709, // BT709 / BT2020_12 / BT2020_10 / BT601
                Ok(6) => Transfer::Srgb,                 // SRGB
                Ok(14) => Transfer::Pq,                  // SMPTE2084
                Ok(16) => Transfer::Hlg,                 // ARIB_STD_B67
                _ => fallback.1.transfer,
            };
            let gamut = match p.parse::<u32>() {
                Ok(1) => ColorGamut::Srgb,            // BT709
                Ok(7) => ColorGamut::Bt2020,          // BT2020
                Ok(10..=12) => ColorGamut::DisplayP3, // SMPTE ST 428 / RP 431 / EG 432
                _ => fallback.1.gamut,
            };
            (full_range, ColorInfo { matrix, transfer, gamut })
        }
    }
}

/// Plane byte offset and row stride inside a mapped `GstBuffer`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PlaneLayout {
    pub(super) offset: usize,
    pub(super) stride: usize,
}

/// Computes GStreamer's default contiguous plane layouts when a `GstBuffer` carries no
/// `GstVideoMeta`.
pub(super) fn default_plane_layouts(
    caps: &NegotiatedCaps,
    buf_len: usize,
) -> Result<([PlaneLayout; 2], usize), String> {
    let w = caps.width as usize;
    let h = caps.height as usize;
    match caps.format {
        GstPixelFormat::Bgra
        | GstPixelFormat::Bgrx
        | GstPixelFormat::Rgba
        | GstPixelFormat::Rgbx => {
            let stride = w.checked_mul(4).ok_or_else(|| "video stride overflow".to_owned())?;
            Ok(([PlaneLayout { offset: 0, stride }, PlaneLayout::default()], 1))
        }
        GstPixelFormat::P010 => {
            let row_bytes = w.checked_mul(2).ok_or_else(|| "P010 stride overflow".to_owned())?;
            let uv_h = h.div_ceil(2);
            let aligned_stride = (row_bytes + 3) & !3;
            let aligned_y_h = (h + 1) & !1;
            let aligned_uv_off = aligned_stride
                .checked_mul(aligned_y_h)
                .ok_or_else(|| "P010 plane offset overflow".to_owned())?;
            let aligned_total = aligned_uv_off
                .checked_add(
                    aligned_stride
                        .checked_mul(uv_h)
                        .ok_or_else(|| "P010 chroma size overflow".to_owned())?,
                )
                .ok_or_else(|| "P010 buffer size overflow".to_owned())?;
            if buf_len >= aligned_total {
                Ok((
                    [
                        PlaneLayout { offset: 0, stride: aligned_stride },
                        PlaneLayout { offset: aligned_uv_off, stride: aligned_stride },
                    ],
                    2,
                ))
            } else {
                let tight_uv_off = row_bytes
                    .checked_mul(h)
                    .ok_or_else(|| "P010 tight offset overflow".to_owned())?;
                Ok((
                    [
                        PlaneLayout { offset: 0, stride: row_bytes },
                        PlaneLayout { offset: tight_uv_off, stride: row_bytes },
                    ],
                    2,
                ))
            }
        }
        GstPixelFormat::Nv12 => {
            let uv_h = h.div_ceil(2);
            // GStreamer aligns default NV12 rows to 4 bytes and rounds Y height up to even.
            let aligned_stride = (w + 3) & !3;
            let aligned_y_h = (h + 1) & !1;
            let aligned_uv_off = aligned_stride
                .checked_mul(aligned_y_h)
                .ok_or_else(|| "NV12 plane offset overflow".to_owned())?;
            let aligned_total = aligned_uv_off
                .checked_add(
                    aligned_stride
                        .checked_mul(uv_h)
                        .ok_or_else(|| "NV12 chroma size overflow".to_owned())?,
                )
                .ok_or_else(|| "NV12 buffer size overflow".to_owned())?;
            if buf_len >= aligned_total {
                Ok((
                    [
                        PlaneLayout { offset: 0, stride: aligned_stride },
                        PlaneLayout { offset: aligned_uv_off, stride: aligned_stride },
                    ],
                    2,
                ))
            } else {
                // Fall back to tightly packed rows (no 4-byte padding).
                let tight_uv_off =
                    w.checked_mul(h).ok_or_else(|| "NV12 tight offset overflow".to_owned())?;
                Ok((
                    [
                        PlaneLayout { offset: 0, stride: w },
                        PlaneLayout { offset: tight_uv_off, stride: w },
                    ],
                    2,
                ))
            }
        }
    }
}

/// Unpacks a mapped GStreamer video buffer into a tightly packed [`ByteFrame`] ready for
/// [`NativeSurface::push_bytes`](crate::native_surface::NativeSurface::push_bytes).
///
/// Validates all dimensions, strides, and plane bounds strictly against `data.len()`.
pub(super) fn unpack_video_frame(
    caps: &NegotiatedCaps,
    data: &[u8],
    planes: &[PlaneLayout],
) -> Result<ByteFrame, String> {
    let (frame, _recycler) = unpack_video_frame_inner(caps, data, planes, None)?;
    Ok(frame)
}

/// Unpacks a mapped GStreamer video buffer into a tightly packed [`PooledByteFrame`] backed by
/// `pool` so its plane allocations return to `pool` once the last consumer drops.
///
/// Validates all dimensions, strides, and plane bounds before acquiring or clearing any pooled
/// buffers, so malformed frames never perturb the pool.
pub(super) fn unpack_video_frame_pooled(
    caps: &NegotiatedCaps,
    data: &[u8],
    planes: &[PlaneLayout],
    pool: &PlaneBufferPool,
) -> Result<PooledByteFrame, String> {
    let (frame, recycler) = unpack_video_frame_inner(caps, data, planes, Some(pool))?;
    Ok(PooledByteFrame::new(frame, recycler.expect("pool always supplies a recycler")))
}

fn try_reserve_plane(size: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(size).map_err(|_| "decoded video plane allocation failed".to_owned())?;
    Ok(buf)
}

fn acquire_planes(
    caps: &NegotiatedCaps,
    format: Format,
    pool: Option<&PlaneBufferPool>,
    sizes: [usize; 2],
) -> Result<([Vec<u8>; 2], Option<Arc<dyn PlaneRecycler>>), String> {
    match pool {
        Some(pool) => {
            let key = FramePoolKey { width: caps.width, height: caps.height, format };
            let (planes, recycler) = pool.acquire_frame(key, sizes);
            Ok((planes, Some(recycler)))
        }
        None => Ok(([try_reserve_plane(sizes[0])?, try_reserve_plane(sizes[1])?], None)),
    }
}

fn checked_plane_total(
    buf_len: usize,
    plane: &PlaneLayout,
    row_bytes: usize,
    rows: usize,
) -> Result<usize, String> {
    check_plane_bounds(buf_len, plane, row_bytes, rows)?;
    row_bytes.checked_mul(rows).ok_or_else(|| "video plane size overflow".to_owned())
}

fn unpack_video_frame_inner(
    caps: &NegotiatedCaps,
    data: &[u8],
    planes: &[PlaneLayout],
    pool: Option<&PlaneBufferPool>,
) -> Result<(ByteFrame, Option<Arc<dyn PlaneRecycler>>), String> {
    if caps.width == 0 || caps.height == 0 {
        return Err("decoded video frame has zero dimensions".into());
    }
    if caps.width > MAX_VIDEO_DIM || caps.height > MAX_VIDEO_DIM {
        return Err(frame_too_large(caps.width, caps.height));
    }
    let w = caps.width as usize;
    let h = caps.height as usize;

    let (format, color, out_planes, recycler) = match caps.format {
        GstPixelFormat::Bgra | GstPixelFormat::Bgrx => {
            let opaque = caps.format == GstPixelFormat::Bgrx;
            let p0 = planes.first().ok_or_else(|| "missing BGRA plane layout".to_owned())?;
            let row_bytes = w.checked_mul(4).ok_or_else(|| "BGRA row overflow".to_owned())?;
            let total = checked_plane_total(data.len(), p0, row_bytes, h)?;
            let ([out, empty], recycler) = acquire_planes(caps, Format::Bgra, pool, [total, 0])?;
            let mut out = copy_plane_rows(data, p0, row_bytes, h, total, out);
            if opaque {
                for px in out.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
            (Format::Bgra, caps.color, [out, empty], recycler)
        }
        GstPixelFormat::Rgba | GstPixelFormat::Rgbx => {
            let opaque = caps.format == GstPixelFormat::Rgbx;
            let p0 = planes.first().ok_or_else(|| "missing RGBA plane layout".to_owned())?;
            let row_bytes = w.checked_mul(4).ok_or_else(|| "RGBA row overflow".to_owned())?;
            let total = checked_plane_total(data.len(), p0, row_bytes, h)?;
            let ([mut out, empty], recycler) =
                acquire_planes(caps, Format::Bgra, pool, [total, 0])?;
            debug_assert!(out.capacity() >= total);
            out.clear();
            let (mut batch, mut filled) = ([[0u8; 4]; 64], 0usize);
            for y in 0..h {
                let start = p0.offset + y * p0.stride;
                for s in data[start..start + row_bytes].chunks_exact(4) {
                    push_pixel(&mut out, &mut batch, &mut filled, [s[2], s[1], s[0], if opaque { 255 } else { s[3] }]);
                }
            }
            out.extend_from_slice(batch[..filled].as_flattened());
            debug_assert_eq!(out.len(), total);
            (Format::Bgra, caps.color, [out, empty], recycler)
        }
        GstPixelFormat::P010 => {
            let p0 = planes.first().ok_or_else(|| "missing P010 Y plane layout".to_owned())?;
            let p1 = planes.get(1).ok_or_else(|| "missing P010 UV plane layout".to_owned())?;
            if (caps.width & 1) != 0 || (caps.height & 1) != 0 {
                return Err("odd-dimension P010 video frame is not supported".into());
            }
            let row_bytes = w.checked_mul(2).ok_or_else(|| "P010 row overflow".to_owned())?;
            let y_total = checked_plane_total(data.len(), p0, row_bytes, h)?;
            let uv_total = checked_plane_total(data.len(), p1, row_bytes, h / 2)?;
            let format = if caps.full_range { Format::P010Full } else { Format::P010Video };
            let ([y_buf, uv_buf], recycler) =
                acquire_planes(caps, format, pool, [y_total, uv_total])?;
            let y_plane = copy_plane_rows(data, p0, row_bytes, h, y_total, y_buf);
            let uv_plane = copy_plane_rows(data, p1, row_bytes, h / 2, uv_total, uv_buf);
            (format, caps.color, [y_plane, uv_plane], recycler)
        }
        GstPixelFormat::Nv12 => {
            let p0 = planes.first().ok_or_else(|| "missing NV12 Y plane layout".to_owned())?;
            let p1 = planes.get(1).ok_or_else(|| "missing NV12 UV plane layout".to_owned())?;
            if (caps.width & 1) == 0 && (caps.height & 1) == 0 {
                let y_total = checked_plane_total(data.len(), p0, w, h)?;
                let uv_total = checked_plane_total(data.len(), p1, w, h / 2)?;
                let format = if caps.full_range { Format::Nv12Full } else { Format::Nv12Video };
                let ([y_buf, uv_buf], recycler) =
                    acquire_planes(caps, format, pool, [y_total, uv_total])?;
                let y_plane = copy_plane_rows(data, p0, w, h, y_total, y_buf);
                let uv_plane = copy_plane_rows(data, p1, w, h / 2, uv_total, uv_buf);
                (format, caps.color, [y_plane, uv_plane], recycler)
            } else {
                // `NativeSurface` requires even dimensions for biplanar NV12; convert odd-sized
                // frames to packed BGRA so playback still succeeds with exact dimensions.
                let uv_w = w.div_ceil(2) * 2;
                let uv_h = h.div_ceil(2);
                let total = w
                    .checked_mul(h)
                    .and_then(|px| px.checked_mul(4))
                    .ok_or_else(|| "BGRA frame size overflow".to_owned())?;
                check_plane_bounds(data.len(), p0, w, h)?;
                check_plane_bounds(data.len(), p1, uv_w, uv_h)?;
                let ([out, empty], recycler) =
                    acquire_planes(caps, Format::Bgra, pool, [total, 0])?;
                let bgra = odd_nv12_to_bgra(
                    data,
                    p0,
                    p1,
                    w,
                    h,
                    caps.full_range,
                    caps.color.matrix,
                    out,
                );
                let color = ColorInfo {
                    matrix: Matrix::Bt709,
                    transfer: caps.color.transfer,
                    gamut: caps.color.gamut,
                };
                (Format::Bgra, color, [bgra, empty], recycler)
            }
        }
    };
    Ok((ByteFrame { width: caps.width, height: caps.height, format, color, planes: out_planes }, recycler))
}

pub(super) fn check_plane_bounds(
    buf_len: usize,
    plane: &PlaneLayout,
    row_bytes: usize,
    rows: usize,
) -> Result<(), String> {
    if rows == 0 {
        return Ok(());
    }
    if plane.stride < row_bytes {
        return Err(stride_too_small(plane.stride, row_bytes));
    }
    let last_row = (rows - 1)
        .checked_mul(plane.stride)
        .and_then(|s| s.checked_add(row_bytes))
        .and_then(|s| s.checked_add(plane.offset))
        .ok_or_else(|| "video plane bounds overflow".to_owned())?;
    if last_row > buf_len {
        return Err(buffer_too_small(last_row, buf_len));
    }
    Ok(())
}

// Per-frame error messages, formatted out of line so the unpack and bounds checks stay small.

#[cold]
#[inline(never)]
fn frame_too_large(width: u32, height: u32) -> String {
    format!("decoded video frame {width}x{height} exceeds limit")
}

#[cold]
#[inline(never)]
fn stride_too_small(stride: usize, row_bytes: usize) -> String {
    format!("video plane stride ({stride}) is smaller than row width ({row_bytes})")
}

#[cold]
#[inline(never)]
fn buffer_too_small(need: usize, mapped: usize) -> String {
    format!("video buffer too small: need {need} bytes, mapped {mapped} bytes")
}

/// Copies `rows` tightly packed rows of `row_bytes` bytes into `out` (pre-sized to at least
/// `total = row_bytes * rows` after caller-side [`checked_plane_total`] validation).
///
/// Uses a single contiguous slice copy when `plane.stride == row_bytes`, and `clear()` plus
/// `extend_from_slice` so both fresh and reused buffers avoid redundant zero-filling first.
fn copy_plane_rows(
    data: &[u8],
    plane: &PlaneLayout,
    row_bytes: usize,
    rows: usize,
    total: usize,
    mut out: Vec<u8>,
) -> Vec<u8> {
    debug_assert!(out.capacity() >= total);
    out.clear();
    if total == 0 {
        return out;
    }
    if plane.stride == row_bytes {
        out.extend_from_slice(&data[plane.offset..plane.offset + total]);
        return out;
    }
    for y in 0..rows {
        let src_start = plane.offset + y * plane.stride;
        out.extend_from_slice(&data[src_start..src_start + row_bytes]);
    }
    out
}

#[inline]
fn push_pixel(out: &mut Vec<u8>, batch: &mut [[u8; 4]; 64], filled: &mut usize, px: [u8; 4]) {
    batch[*filled] = px;
    *filled += 1;
    if *filled == batch.len() {
        out.extend_from_slice(batch.as_flattened());
        *filled = 0;
    }
}

/// Converts an odd-dimension NV12 frame into packed BGRA, preserving the stream's transfer curve
/// and color gamut.
#[allow(clippy::too_many_arguments)]
fn odd_nv12_to_bgra(
    data: &[u8],
    y_plane: &PlaneLayout,
    uv_plane: &PlaneLayout,
    w: usize,
    h: usize,
    full_range: bool,
    matrix: Matrix,
    mut out: Vec<u8>,
) -> Vec<u8> {
    let (kr, kb) = matrix_kr_kb(matrix);
    let kg = 1.0 - kr - kb;
    let r_v = 2.0 * (1.0 - kr);
    let b_u = 2.0 * (1.0 - kb);
    let g_u = -2.0 * kb * (1.0 - kb) / kg;
    let g_v = -2.0 * kr * (1.0 - kr) / kg;
    let (mut y_lut, mut r_cr_lut, mut g_cb_lut, mut g_cr_lut, mut b_cb_lut) =
        ([0.0_f32; 256], [0.0_f32; 256], [0.0_f32; 256], [0.0_f32; 256], [0.0_f32; 256]);
    for i in 0..256 {
        let raw = i as f32;
        let (y, c) = if full_range {
            (raw / 255.0, (raw - 128.0) / 255.0)
        } else {
            ((raw - 16.0) / 219.0, (raw - 128.0) / 224.0)
        };
        y_lut[i] = y;
        (r_cr_lut[i], g_cb_lut[i], g_cr_lut[i], b_cb_lut[i]) = (r_v * c, g_u * c, g_v * c, b_u * c);
    }
    let (total, uv_bytes) = (w * h * 4, w.div_ceil(2) * 2);
    debug_assert!(out.capacity() >= total);
    out.clear();
    let (mut batch, mut filled) = ([[0u8; 4]; 64], 0usize);
    for row in 0..h {
        let y_row = &data[y_plane.offset + row * y_plane.stride..][..w];
        let uv_row = &data[uv_plane.offset + (row / 2) * uv_plane.stride..][..uv_bytes];
        for (ys, uv) in y_row.chunks(2).zip(uv_row.chunks_exact(2)) {
            let (cb, cr) = (usize::from(uv[0]), usize::from(uv[1]));
            let (b_off, gu, gv, r_off) = (b_cb_lut[cb], g_cb_lut[cb], g_cr_lut[cr], r_cr_lut[cr]);
            for &y_u8 in ys {
                let y = y_lut[usize::from(y_u8)];
                let b = ((y + b_off).clamp(0.0, 1.0) * 255.0).round() as u8;
                let g = ((y + gu + gv).clamp(0.0, 1.0) * 255.0).round() as u8;
                let r = ((y + r_off).clamp(0.0, 1.0) * 255.0).round() as u8;
                push_pixel(&mut out, &mut batch, &mut filled, [b, g, r, 255]);
            }
        }
    }
    out.extend_from_slice(batch[..filled].as_flattened());
    debug_assert_eq!(out.len(), total);
    out
}

/// Whether a `GstStructure` media type represents an audio stream (`audio/*`) that a
/// `video_only` pipeline should leave un-autoplugged instead of loading parsers/decoders.
#[inline]
pub(super) fn is_audio_caps_media_type(name: &str) -> bool {
    name.starts_with("audio/")
}

/// Whether `autoplug-continue` should proceed (`true`) for a `GstCaps` whose structure media
/// types are `media_types` in a `video_only` pipeline.
///
/// Returns `false` only when `media_types` is non-empty and every entry is `audio/*`; `ANY` /
/// `EMPTY` caps (0 structures), missing/non-UTF-8 names, containers (`video/quicktime`,
/// `application/ogg`), and mixed caps continue autoplugging (`true`).
pub(super) fn should_continue_autoplug_video_only<'a>(
    media_types: impl IntoIterator<Item = Option<&'a str>>,
) -> bool {
    let mut count = 0usize;
    for name in media_types {
        count += 1;
        if !name.is_some_and(is_audio_caps_media_type) {
            return true;
        }
    }
    count == 0
}