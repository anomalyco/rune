//! What the reader's streams decode to: the video picture's geometry, color, HDR luminance, and
//! orientation, P010/NV12 negotiation, and the audio sample format.

use super::super::machine::{self, MfColorAttrs};
use super::{Library, mf_message, no_decoder};
use crate::native_surface::{ColorInfo, Format, Orient};
use crate::win_com::mf::*;
use crate::win_com::{DxWrapper, Guid};

/// The first video stream's picture, as it comes out of the reader.
#[derive(Clone, Copy, Debug)]
pub(in super::super) struct Picture {
    /// The decoder's surface, which may be taller than the picture (1920 x 1088 for 1080p).
    pub coded: (u32, u32),
    /// The picture inside it: x, y, width, height, all even.
    pub crop: (u32, u32, u32, u32),
    /// Display size in pixels (pixel aspect and rotation applied).
    pub natural: (u32, u32),
    pub format: Format,
    pub color: ColorInfo,
    /// Optional HDR content peak luminance in `cd/m²` (`MaxCLL`, else mastering display peak).
    pub hdr_peak_nits: Option<f32>,
    pub orient: Orient,
    /// Nominal seconds per frame from `MF_MT_FRAME_RATE`, when the stream reports a positive rate.
    pub frame_duration: Option<f64>,
}

impl Picture {
    /// Nominal seconds per frame, falling back to 30 fps for internal scheduling when unknown.
    pub(in super::super) fn frame(&self) -> f64 {
        self.frame_duration.unwrap_or(crate::video::DEFAULT_FRAME)
    }
}

/// Bytes per luma/chroma component for supported 4:2:0 biplanar decoded formats.
pub(in super::super) const fn sample_bytes(format: Format) -> Option<usize> {
    match format {
        Format::Nv12Video | Format::Nv12Full => Some(1),
        Format::P010Video | Format::P010Full => Some(2),
        _ => None,
    }
}

/// The first audio stream's samples: 32-bit float, interleaved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct Sound {
    pub channels: u16,
    pub rate: u32,
}

/// `MF_MT_VIDEO_ROTATION`: the picture must turn this many degrees counter-clockwise to stand
/// upright. As `Orient`, which maps upright coordinates (y down) to buffer coordinates.
pub(super) fn rotation(degrees: u32) -> Orient {
    match degrees {
        90 => Orient([0, 1, -1, 0]),
        180 => Orient([-1, 0, 0, -1]),
        270 => Orient([0, -1, 1, 0]),
        _ => Orient::UP,
    }
}

/// Whether a native Media Foundation video subtype and `MF_MT_VIDEO_PROFILE` identify a
/// 10-bit (or higher) stream (`eAVEncH265VProfile`, `eAVEncVP9VProfile`, `eAVEncAV1VProfile`).
pub(in super::super) fn is_ten_bit_native_profile(subtype: Guid, profile: Option<u32>) -> bool {
    if subtype == MFVideoFormat_P010 {
        return true;
    }
    let Some(profile) = profile else { return false };
    if subtype == MFVideoFormat_HEVC || subtype == MFVideoFormat_HEVC_ES {
        matches!(profile, 2 | 3 | 4 | 5 | 7 | 8 | 12 | 13)
    } else if subtype == MFVideoFormat_VP90 {
        matches!(profile, 2 | 3)
    } else if subtype == MFVideoFormat_AV1 {
        matches!(profile, 2 | 4 | 6 | 7 | 8 | 9 | 11 | 12)
    } else {
        false
    }
}

/// Reads color and HDR10 luminance attributes from `current`, falling back to `native` for any
/// attribute that `current` omits or leaves as `0` (unknown).
unsafe fn read_color_attrs(current: &IMFMediaType, native: Option<&IMFMediaType>) -> MfColorAttrs {
    let get = |key: &Guid| {
        // SAFETY: plain attribute reads on live `IMFMediaType` handles owned by this thread.
        unsafe {
            current
                .GetUINT32(key)
                .ok()
                .filter(|&v| v != 0)
                .or_else(|| native.and_then(|n| n.GetUINT32(key).ok()).filter(|&v| v != 0))
        }
    };
    MfColorAttrs {
        nominal_range: get(&MF_MT_VIDEO_NOMINAL_RANGE),
        yuv_matrix: get(&MF_MT_YUV_MATRIX).map(|m| m as i32),
        transfer: get(&MF_MT_TRANSFER_FUNCTION),
        primaries: get(&MF_MT_VIDEO_PRIMARIES),
        max_cll_nits: get(&MF_MT_MAX_LUMINANCE_LEVEL),
        max_mastering_nits: get(&MF_MT_MAX_MASTERING_LUMINANCE),
    }
}

/// Whether `native` indicates a 10-bit or HDR/BT.2020 stream worth negotiating as P010.
unsafe fn wants_p010(native: &IMFMediaType) -> bool {
    // SAFETY: plain attribute reads on a live `IMFMediaType`.
    let (attrs, ten_bit) = unsafe {
        let attrs = read_color_attrs(native, None);
        let subtype = native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
        let profile = native.GetUINT32(&MF_MT_VIDEO_PROFILE).ok();
        (attrs, is_ten_bit_native_profile(subtype, profile))
    };
    machine::mf_wants_p010(attrs, ten_bit)
}

/// Negotiates `MFVideoFormat_P010` for 10-bit/HDR streams when `allow_p010()` permits and the
/// decoder accepts it, falling back cleanly to `MFVideoFormat_NV12` for SDR streams or
/// unsupported decoders/adapters. Returns `true` when `P010` was selected.
pub(super) unsafe fn configure_video_type(
    lib: &Library,
    reader: &IMFSourceReader,
    index: u32,
    allow_p010: impl FnOnce() -> bool,
) -> Result<bool, String> {
    // SAFETY: media-type queries and negotiation on a live reader owned by this thread.
    unsafe {
        let native = reader.GetNativeMediaType(index, 0).ok();
        if native.as_ref().is_some_and(|t| wants_p010(t)) && allow_p010() {
            let wanted = lib.media_type()?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(mf_message)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_P010).map_err(mf_message)?;
            if reader.SetCurrentMediaType(index, None, &wanted).is_ok() {
                let is_p010 = reader
                    .GetCurrentMediaType(index)
                    .ok()
                    .and_then(|t| t.GetGUID(&MF_MT_SUBTYPE).ok())
                    == Some(MFVideoFormat_P010);
                if is_p010 {
                    return Ok(true);
                }
            }
        }
        let wanted = lib.media_type()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(mf_message)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(mf_message)?;
        reader.SetCurrentMediaType(index, None, &wanted).map_err(|e| no_decoder(e, "video"))?;
        Ok(false)
    }
}

/// Facts about the decoded picture from `current`, inheriting missing color/HDR metadata from
/// `native` when a decoder or video processor MFT omits container-level attributes.
pub(super) unsafe fn picture_with_native(
    current: &IMFMediaType,
    native: Option<&IMFMediaType>,
) -> Result<Picture, String> {
    const _: () = {
        assert!(MFNominalRange_0_255.0 == 1);
        assert!(MFVideoTransferMatrix_BT709.0 == 1);
        assert!(MFVideoTransferMatrix_BT601.0 == 2);
        assert!(MFVideoTransferMatrix_BT2020_10.0 == 4);
        assert!(MFVideoTransferMatrix_BT2020_12.0 == 5);
        assert!(MFVideoTransFunc_2084.0 == 15);
        assert!(MFVideoTransFunc_HLG.0 == 16);
        assert!(MFVideoPrimaries_BT709.0 == 2);
        assert!(MFVideoPrimaries_BT2020.0 == 9);
        assert!(MFVideoPrimaries_DCI_P3.0 == 11);
        assert!(MFVideoPrimaries_Display_P3.0 == 13);
    };
    // SAFETY: attribute reads on live media types owned by this thread.
    unsafe {
        let size = current
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|_| "video track has no size".to_string())?;
        let coded = ((size >> 32) as u32, size as u32);
        machine::validate_mf_coded_size(coded)?;
        let mut area = MFVideoArea::default();
        let bytes =
            std::slice::from_raw_parts_mut((&raw mut area).cast::<u8>(), size_of::<MFVideoArea>());
        let crop = match current.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None) {
            Ok(()) => machine::clamp_aperture(
                coded,
                area.OffsetX.value,
                area.OffsetY.value,
                area.Area.cx,
                area.Area.cy,
            ),
            Err(_) => (0, 0, coded.0 & !1, coded.1 & !1),
        };
        let p010 = current.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_P010);
        let attrs = read_color_attrs(current, native);
        let (format, color, hdr_peak_nits) =
            machine::mf_picture_color_attrs(attrs, p010, crop.3);
        let width =
            machine::par_display_width(crop.2, current.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok());
        let orient = rotation(current.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0));
        let natural = orient.upright([width, crop.3]);
        let rate = current
            .GetUINT64(&MF_MT_FRAME_RATE)
            .ok()
            .map(|r| ((r >> 32) as f64, (r as u32) as f64))
            .filter(|(n, d)| *n > 0.0 && *d > 0.0);
        Ok(Picture {
            coded,
            crop,
            natural: (natural[0], natural[1]),
            format,
            color,
            hdr_peak_nits,
            orient,
            frame_duration: rate.map(|(n, d)| d / n),
        })
    }
}

/// Whether the video decoder MFT attached to `stream` advertises `MF_SA_D3D12_AWARE != 0`.
pub(super) unsafe fn raw_is_d3d12_aware(reader: &IMFSourceReader, stream: u32) -> bool {
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else { return false };
    for index in 0..4 {
        let mut category = Guid::default();
        let mut transform = None;
        // SAFETY: querying transforms on a live reader owned by this thread.
        if unsafe { ex.GetTransformForStream(stream, index, Some(&mut category), &mut transform) }
            .is_err()
        {
            break;
        }
        if category == MFT_CATEGORY_VIDEO_DECODER
            && let Some(transform) = transform
            // SAFETY: reading the live transform's attribute store.
            && let Ok(attrs) = unsafe { transform.GetAttributes() }
        {
            // SAFETY: plain read of `MF_SA_D3D12_AWARE` on the decoder MFT's attribute store.
            return unsafe { attrs.GetUINT32(&MF_SA_D3D12_AWARE) }.is_ok_and(|v| v != 0);
        }
    }
    false
}


