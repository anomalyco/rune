//! Media Foundation video-stream, color, and static HDR metadata enumeration.

#![allow(unsafe_code)]

use super::{Reader, picture};
use crate::clock::FrameRate;
use crate::video::stream_info::codec::{
    av1_profile_name, h264_profile_name, hevc_profile_name, vp9_profile_name,
};
use crate::video::stream_info::{
    ColorPrimaries, ColorRange, ColorTransfer, ContentLightLevel, MAX_STREAMS,
    MasteringDisplayInfo, MatrixCoefficients, VideoStreamInfo,
};
use crate::win_com::Guid;
use crate::win_com::mf::{
    IMFMediaType, IMFSourceReader, MF_MT_AVG_BITRATE, MF_MT_CUSTOM_VIDEO_PRIMARIES,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAX_FRAME_AVERAGE_LUMINANCE_LEVEL,
    MF_MT_MAX_LUMINANCE_LEVEL, MF_MT_MAX_MASTERING_LUMINANCE, MF_MT_MIN_MASTERING_LUMINANCE,
    MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MF_MT_VIDEO_PROFILE, MF_MT_YUV_MATRIX, MFMediaType_Video, MFVideoFormat_AV1,
    MFVideoFormat_H263, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_HEVC_ES,
    MFVideoFormat_MJPG, MFVideoFormat_MP4V, MFVideoFormat_VP80, MFVideoFormat_VP90,
    MFVideoFormat_WMV3,
};

/// Enumerates all video streams exposed by an opened [`Reader`].
pub(in crate::video::windows) fn list_video_streams(reader: &Reader) -> Vec<VideoStreamInfo> {
    reader.reader.as_ref().map_or_else(Vec::new, list_video_streams_raw)
}

/// Enumerates all video streams exposed by a raw `IMFSourceReader` from native media types.
pub(in crate::video::windows) fn list_video_streams_raw(
    raw: &IMFSourceReader,
) -> Vec<VideoStreamInfo> {
    let mut out = Vec::new();
    for index in 0..64u32 {
        if out.len() >= MAX_STREAMS {
            break;
        }
        // SAFETY: `raw` is a live `IMFSourceReader` uniquely owned by the calling thread; an
        // index past the last stream returns an error and stops the scan.
        let Ok(mt) = (unsafe { raw.GetNativeMediaType(index, 0) }) else {
            break;
        };
        // SAFETY: `mt` is a live `IMFMediaType`.
        if !unsafe { mt.GetMajorType() }.is_ok_and(|m| m == MFMediaType_Video) {
            continue;
        }
        out.push(inspect_video_type(&mt, out.len(), index));
    }
    out
}

fn inspect_video_type(mt: &IMFMediaType, ordinal: usize, stream_index: u32) -> VideoStreamInfo {
    // SAFETY: all attribute queries read from a live `IMFMediaType` owned on this thread.
    let (subtype, raw_profile, frame_size, frame_rate_raw, bitrate_raw) = unsafe {
        (
            mt.GetGUID(&MF_MT_SUBTYPE).ok(),
            mt.GetUINT32(&MF_MT_VIDEO_PROFILE).ok(),
            mt.GetUINT64(&MF_MT_FRAME_SIZE).ok(),
            mt.GetUINT64(&MF_MT_FRAME_RATE).ok(),
            mt.GetUINT32(&MF_MT_AVG_BITRATE).ok(),
        )
    };
    let codec = subtype.and_then(mf_video_codec);
    let profile = match (codec.as_deref(), raw_profile.and_then(|p| u8::try_from(p).ok())) {
        (Some("h264"), Some(p)) => h264_profile_name(p, 0),
        (Some("hevc"), Some(p)) => hevc_profile_name(p),
        (Some("av1"), Some(p)) => av1_profile_name(p),
        (Some("vp9"), Some(p)) => vp9_profile_name(p),
        _ => None,
    };
    let coded_size = frame_size
        .map(|s| ((s >> 32) as u32, s as u32))
        .filter(|&(w, h)| w > 0 && h > 0);
    // SAFETY: `mt` is a live `IMFMediaType`.
    let display_size = unsafe { picture(mt) }
        .ok()
        .map(|p| p.natural)
        .filter(|&(w, h)| w > 0 && h > 0);
    let frame_rate = frame_rate_raw.and_then(|r| FrameRate::new((r >> 32) as u32, r as u32));
    let bitrate = bitrate_raw.filter(|&b| b > 0).map(u64::from);

    let mut info = VideoStreamInfo {
        index: ordinal,
        id: u64::from(stream_index),
        codec,
        profile,
        coded_size,
        display_size,
        frame_rate,
        bitrate,
        ..VideoStreamInfo::default()
    };

    // SAFETY: `mt` is a live `IMFMediaType`.
    let (prim, trans, mat, range) = unsafe {
        (
            mt.GetUINT32(&MF_MT_VIDEO_PRIMARIES).ok(),
            mt.GetUINT32(&MF_MT_TRANSFER_FUNCTION).ok(),
            mt.GetUINT32(&MF_MT_YUV_MATRIX).ok(),
            mt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok(),
        )
    };
    if let Some(p) = prim.and_then(mf_primaries) {
        info.color.set_primaries(p);
    }
    if let Some(t) = trans.and_then(mf_transfer) {
        info.color.set_transfer(t);
    }
    if let Some(m) = mat.and_then(mf_matrix) {
        info.color.set_matrix(m);
    }
    info.color.range = match range {
        Some(1) => Some(ColorRange::Full),    // MFNominalRange_0_255
        Some(2) => Some(ColorRange::Limited), // MFNominalRange_16_235
        _ => None,
    };

    // SAFETY: `mt` is a live `IMFMediaType`.
    let (max_cll, max_fall, max_master, min_master) = unsafe {
        (
            mt.GetUINT32(&MF_MT_MAX_LUMINANCE_LEVEL).ok(),
            mt.GetUINT32(&MF_MT_MAX_FRAME_AVERAGE_LUMINANCE_LEVEL).ok(),
            mt.GetUINT32(&MF_MT_MAX_MASTERING_LUMINANCE).ok(),
            mt.GetUINT32(&MF_MT_MIN_MASTERING_LUMINANCE).ok(),
        )
    };
    let max_cll_nits = max_cll.and_then(|v| u16::try_from(v).ok()).filter(|&v| v > 0);
    let max_fall_nits = max_fall.and_then(|v| u16::try_from(v).ok()).filter(|&v| v > 0);
    if max_cll_nits.is_some() || max_fall_nits.is_some() {
        info.hdr.content_light_level = Some(ContentLightLevel { max_cll_nits, max_fall_nits });
    }

    let (primaries_xy, white_point_xy) = read_custom_primaries(mt);
    let md = MasteringDisplayInfo {
        // `MF_MT_MAX_MASTERING_LUMINANCE` is in nits; `MF_MT_MIN_MASTERING_LUMINANCE` is 0.0001 nits.
        max_luminance_nits: max_master.filter(|&v| v > 0).map(f64::from),
        min_luminance_nits: min_master
            .filter(|&v| v > 0 || max_master.is_some_and(|m| m > 0))
            .map(|v| f64::from(v) / 10_000.0),
        primaries_xy,
        white_point_xy,
    };
    if !md.is_empty() {
        info.hdr.mastering_display = Some(md);
    }
    info
}

fn read_custom_primaries(mt: &IMFMediaType) -> (Option<[[f64; 2]; 3]>, Option<[f64; 2]>) {
    // `MT_CUSTOM_VIDEO_PRIMARIES`: 8 little-endian `f32`s (Rx, Ry, Gx, Gy, Bx, By, Wx, Wy).
    let mut buf = [0u8; 32];
    let mut written = 0u32;
    // SAFETY: `mt` is a live `IMFMediaType`; `buf` is a 32-byte writable slice.
    if unsafe { mt.GetBlob(&MF_MT_CUSTOM_VIDEO_PRIMARIES, &mut buf, Some(&mut written)) }.is_err()
        || written != 32
    {
        return (None, None);
    }
    let f = |i: usize| f64::from(f32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]));
    let vals = [f(0), f(4), f(8), f(12), f(16), f(20), f(24), f(28)];
    let ok = |v: f64| v.is_finite() && (0.0..=1.0).contains(&v);
    let primaries = (vals[..6].iter().all(|&v| ok(v)) && vals[..6].iter().any(|&v| v > 0.0))
        .then_some([[vals[0], vals[1]], [vals[2], vals[3]], [vals[4], vals[5]]]);
    let white = (ok(vals[6]) && ok(vals[7]) && (vals[6] > 0.0 || vals[7] > 0.0))
        .then_some([vals[6], vals[7]]);
    (primaries, white)
}

fn mf_video_codec(subtype: Guid) -> Option<String> {
    let name = if subtype == MFVideoFormat_H264 {
        "h264"
    } else if subtype == MFVideoFormat_HEVC || subtype == MFVideoFormat_HEVC_ES {
        "hevc"
    } else if subtype == MFVideoFormat_AV1 {
        "av1"
    } else if subtype == MFVideoFormat_VP90 {
        "vp9"
    } else if subtype == MFVideoFormat_VP80 {
        "vp8"
    } else if subtype == MFVideoFormat_MP4V {
        "mpeg4"
    } else if subtype == MFVideoFormat_MJPG {
        "mjpeg"
    } else if subtype == MFVideoFormat_WMV3 {
        "wmv3"
    } else if subtype == MFVideoFormat_H263 {
        "h263"
    } else {
        return None;
    };
    Some(name.to_owned())
}

fn mf_primaries(v: u32) -> Option<ColorPrimaries> {
    // `MFVideoPrimaries` (`mfobjects.h`).
    match v {
        2 => Some(ColorPrimaries::Bt709),
        3 => Some(ColorPrimaries::Bt470M),
        4 => Some(ColorPrimaries::Bt470Bg),
        5 | 8 => Some(ColorPrimaries::Bt601),
        6 => Some(ColorPrimaries::Smpte240M),
        7 => Some(ColorPrimaries::Ebu3213),
        9 => Some(ColorPrimaries::Bt2020),
        10 => Some(ColorPrimaries::Xyz),
        11 => Some(ColorPrimaries::DciP3),
        13 => Some(ColorPrimaries::DisplayP3),
        _ => None,
    }
}

fn mf_transfer(v: u32) -> Option<ColorTransfer> {
    // `MFVideoTransferFunction` (`mfobjects.h`).
    match v {
        1 => Some(ColorTransfer::Linear),
        4 => Some(ColorTransfer::Gamma22),
        5 => Some(ColorTransfer::Bt709),
        6 => Some(ColorTransfer::Smpte240M),
        7 => Some(ColorTransfer::Srgb),
        8 => Some(ColorTransfer::Gamma28),
        9 => Some(ColorTransfer::Log100),
        10 => Some(ColorTransfer::Log316),
        11 => Some(ColorTransfer::Iec61966_2_4),
        12 | 13 => Some(ColorTransfer::Bt2020_10),
        15 => Some(ColorTransfer::Pq),
        16 => Some(ColorTransfer::Hlg),
        18 => Some(ColorTransfer::Bt1361),
        19 => Some(ColorTransfer::Smpte428),
        _ => None,
    }
}

fn mf_matrix(v: u32) -> Option<MatrixCoefficients> {
    // `MFVideoTransferMatrix` (`mfobjects.h`).
    match v {
        1 => Some(MatrixCoefficients::Bt709),
        2 => Some(MatrixCoefficients::Bt601),
        3 => Some(MatrixCoefficients::Smpte240M),
        4 | 5 => Some(MatrixCoefficients::Bt2020Ncl),
        6 => Some(MatrixCoefficients::Identity),
        7 => Some(MatrixCoefficients::Fcc),
        8 => Some(MatrixCoefficients::YCgCo),
        9 => Some(MatrixCoefficients::Smpte2085),
        10 => Some(MatrixCoefficients::ChromaNcl),
        11 => Some(MatrixCoefficients::ChromaCl),
        12 => Some(MatrixCoefficients::ICtCp),
        _ => None,
    }
}
