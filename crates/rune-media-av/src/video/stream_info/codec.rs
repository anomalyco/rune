//! Shared pure-Rust codec, profile, color, HDR, channel-layout, and frame-rate parsers used by the
//! container header readers and platform media backends.

#![forbid(unsafe_code)]

use super::{
    ColorPrimaries, ColorRange, ColorTransfer, ContentLightLevel, DolbyVisionInfo,
    MasteringDisplayInfo, MatrixCoefficients, VideoColorInfo,
};
use crate::clock::FrameRate;

/// Maps a big-endian ISO BMFF / CoreMedia video FourCC to `(codec, optional_profile)`.
pub(in crate::video) fn video_fourcc_codec(code: u32) -> (Option<String>, Option<String>) {
    let bytes = code.to_be_bytes();
    let known: Option<(&str, Option<&str>)> = match &bytes {
        b"avc1" | b"avc3" | b"dva1" | b"dvav" | b"H264" | b"h264" => Some(("h264", None)),
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" | b"HEVC" | b"hevc" => Some(("hevc", None)),
        b"av01" | b"dav1" | b"AV01" => Some(("av1", None)),
        b"vp09" | b"VP90" => Some(("vp9", None)),
        b"vp08" | b"VP80" => Some(("vp8", None)),
        b"vvc1" | b"vvi1" => Some(("vvc", None)),
        b"mp4v" | b"MP4V" => Some(("mpeg4", None)),
        b"mp2v" | b"hdv1" | b"hdv2" | b"xdv1" | b"xdv2" => Some(("mpeg2", None)),
        b"jpeg" | b"mjpa" | b"mjpb" | b"MJPG" => Some(("mjpeg", None)),
        b"s263" | b"H263" => Some(("h263", None)),
        b"apch" => Some(("prores", Some("422-hq"))),
        b"apcn" => Some(("prores", Some("422"))),
        b"apcs" => Some(("prores", Some("422-lt"))),
        b"apco" => Some(("prores", Some("422-proxy"))),
        b"ap4h" => Some(("prores", Some("4444"))),
        b"ap4x" => Some(("prores", Some("4444-xq"))),
        b"aprh" => Some(("prores-raw", Some("hq"))),
        b"aprn" => Some(("prores-raw", None)),
        b"WMV3" => Some(("wmv3", None)),
        _ => None,
    };
    if let Some((codec, profile)) = known {
        return (Some(codec.to_owned()), profile.map(str::to_owned));
    }
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
        && let Ok(s) = std::str::from_utf8(&bytes)
    {
        let trimmed = s.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            return (Some(trimmed), None);
        }
    }
    (None, None)
}

/// Maps a big-endian CoreMedia / ISO BMFF audio FourCC to an explicit codec profile when the
/// FourCC itself encodes one (for example `'aach'` -> `"he-aac"`).
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        test,
    )),
    allow(dead_code)
)]
pub(in crate::video) fn audio_fourcc_profile(code: u32) -> Option<String> {
    let profile = match &code.to_be_bytes() {
        b"aac " => "lc",
        b"aach" => "he-aac",
        b"aacp" => "he-aac-v2",
        b"aacl" => "ld",
        b"aace" | b"aacf" | b"aacg" => "eld",
        b"dtsh" => "hd",
        b"dtsl" => "hd-ma",
        b"dtse" => "express",
        _ => return None,
    };
    Some(profile.to_owned())
}

/// Maps an MPEG-4 Audio Object Type (ISO/IEC 14496-3) to a short lowercase AAC profile name.
pub(in crate::video) fn aac_aot_profile(aot: u8) -> Option<&'static str> {
    match aot {
        1 => Some("main"),
        2 => Some("lc"),
        3 => Some("ssr"),
        4 => Some("ltp"),
        5 => Some("he-aac"),
        23 => Some("ld"),
        29 => Some("he-aac-v2"),
        39 => Some("eld"),
        _ => None,
    }
}

/// Maps an ISO/IEC 14496-3 `audioProfileLevelIndication` (used by `MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION`)
/// to a short lowercase AAC profile name.
#[cfg_attr(
    not(any(all(target_os = "windows", feature = "windows-media"), test)),
    allow(dead_code)
)]
pub(in crate::video) fn aac_profile_level_indication(pli: u32) -> Option<String> {
    let name = match pli {
        0x28..=0x2B => "lc",
        0x2C..=0x2F => "he-aac",
        0x30..=0x33 => "he-aac-v2",
        _ => return None,
    };
    Some(name.to_owned())
}

/// Maps an H.264 / AVC `profile_idc` and `constraint_set` byte to a short lowercase profile name.
pub(in crate::video) fn h264_profile_name(profile_idc: u8, constraints: u8) -> Option<String> {
    let name = match profile_idc {
        66 if (constraints & 0x40) != 0 => "constrained-baseline",
        66 => "baseline",
        77 => "main",
        88 => "extended",
        100 if (constraints & 0x0C) == 0x0C => "constrained-high",
        100 => "high",
        110 => "high10",
        122 => "high422",
        244 => "high444",
        44 => "cavlc444",
        _ => return None,
    };
    Some(name.to_owned())
}

/// Maps an H.265 / HEVC `general_profile_idc` to a short lowercase profile name.
pub(in crate::video) fn hevc_profile_name(profile_idc: u8) -> Option<String> {
    let name = match profile_idc {
        1 => "main",
        2 => "main10",
        3 => "main-still-picture",
        4 => "rext",
        5 => "high-throughput",
        6 => "multiview-main",
        7 => "scalable-main",
        8 => "3d-main",
        9 => "screen-content",
        _ => return None,
    };
    Some(name.to_owned())
}

/// Maps an AV1 `seq_profile` to a short lowercase profile name.
pub(in crate::video) fn av1_profile_name(seq_profile: u8) -> Option<String> {
    let name = match seq_profile {
        0 => "main",
        1 => "high",
        2 => "professional",
        _ => return None,
    };
    Some(name.to_owned())
}

/// Maps a VP9 profile number (`0..=3`) to a short profile string.
pub(in crate::video) fn vp9_profile_name(profile: u8) -> Option<String> {
    (profile <= 3).then(|| profile.to_string())
}

/// Parses an `AVCDecoderConfigurationRecord` (`avcC`) into `(profile, bit_depth)`.
pub(in crate::video) fn parse_avcc(data: &[u8]) -> (Option<String>, Option<u8>) {
    if data.len() < 6 || data[0] != 1 {
        return (None, None);
    }
    let profile_idc = data[1];
    let constraints = data[2];
    let profile = h264_profile_name(profile_idc, constraints);
    let mut bit_depth = match profile_idc {
        66 | 77 | 88 | 100 => Some(8),
        _ => None,
    };
    if matches!(profile_idc, 100 | 110 | 122 | 144 | 244)
        && let Some(bd) = avcc_high_bit_depth(data)
    {
        bit_depth = Some(bd);
    }
    (profile, bit_depth)
}

fn avcc_high_bit_depth(data: &[u8]) -> Option<u8> {
    let num_sps = usize::from(*data.get(5)? & 0x1F);
    let mut pos = 6usize;
    for _ in 0..num_sps {
        let len = usize::from(be_u16(data, pos)?);
        pos = pos.checked_add(2)?.checked_add(len)?;
    }
    let num_pps = usize::from(*data.get(pos)?);
    pos = pos.checked_add(1)?;
    for _ in 0..num_pps {
        let len = usize::from(be_u16(data, pos)?);
        pos = pos.checked_add(2)?.checked_add(len)?;
    }
    // `chroma_format` at `pos`, `bit_depth_luma_minus8` (low 3 bits) at `pos + 1`.
    let luma_minus8 = *data.get(pos.checked_add(1)?)? & 0x07;
    (luma_minus8 <= 6).then_some(8 + luma_minus8)
}

/// Parses an `HEVCDecoderConfigurationRecord` (`hvcC`) into `(profile, bit_depth)`.
pub(in crate::video) fn parse_hvcc(data: &[u8]) -> (Option<String>, Option<u8>) {
    if data.len() < 22 {
        return (None, None);
    }
    let profile_idc = data[1] & 0x1F;
    let profile = hevc_profile_name(profile_idc);
    let luma_minus8 = data[17] & 0x07;
    let bit_depth = (luma_minus8 <= 8).then_some(8 + luma_minus8);
    (profile, bit_depth)
}

/// Parses an `AV1CodecConfigurationRecord` (`av1C`) into `(profile, bit_depth)`.
pub(in crate::video) fn parse_av1c(data: &[u8]) -> (Option<String>, Option<u8>) {
    if data.len() < 4 || (data[0] & 0x80) == 0 || (data[0] & 0x7F) != 1 {
        return (None, None);
    }
    let seq_profile = data[1] >> 5;
    let high_bitdepth = (data[2] & 0x40) != 0;
    let twelve_bit = (data[2] & 0x20) != 0;
    let bit_depth = if !high_bitdepth {
        8
    } else if seq_profile == 2 && twelve_bit {
        12
    } else {
        10
    };
    (av1_profile_name(seq_profile), Some(bit_depth))
}

/// Parses an ISO BMFF `vpcC` FullBox payload (version 1) into `(profile, bit_depth, color)`.
pub(in crate::video) fn parse_vpcc(data: &[u8]) -> (Option<String>, Option<u8>, VideoColorInfo) {
    if data.len() < 10 || data[0] != 1 {
        return (None, None, VideoColorInfo::default());
    }
    let profile = vp9_profile_name(data[4]);
    let bd = data[6] >> 4;
    let bit_depth = matches!(bd, 8 | 10 | 12).then_some(bd);
    let range = if (data[6] & 1) != 0 { ColorRange::Full } else { ColorRange::Limited };
    let color = VideoColorInfo::from_cicp(
        u16::from(data[7]),
        u16::from(data[8]),
        u16::from(data[9]),
        Some(range),
    );
    (profile, bit_depth, color)
}

/// Parses WebM/Matroska `V_VP9` `CodecPrivate` TLV features into `(profile, bit_depth)`.
pub(super) fn parse_vp9_mkv_private(data: &[u8]) -> (Option<String>, Option<u8>) {
    let (mut pos, mut profile, mut bit_depth) = (0usize, None, None);
    while pos + 2 <= data.len() {
        let id = data[pos];
        let len = usize::from(data[pos + 1]);
        let Some(val) = data.get(pos + 2..pos + 2 + len) else { break };
        pos += 2 + len;
        if len == 1 {
            match id {
                1 => profile = vp9_profile_name(val[0]),
                3 if matches!(val[0], 8 | 10 | 12) => bit_depth = Some(val[0]),
                _ => {}
            }
        }
    }
    (profile, bit_depth)
}

/// Parses a `DOVIDecoderConfigurationRecord` (`dvcC` / `dvvC` / `dvwC`).
pub(in crate::video) fn parse_dovi_config(data: &[u8]) -> Option<DolbyVisionInfo> {
    if data.len() < 5 {
        return None;
    }
    let b2 = data[2];
    let b3 = data[3];
    let b4 = data[4];
    Some(DolbyVisionInfo {
        profile: b2 >> 1,
        level: ((b2 & 0x01) << 5) | (b3 >> 3),
        rpu_present: (b3 & 0x04) != 0,
        el_present: (b3 & 0x02) != 0,
        bl_present: (b3 & 0x01) != 0,
        bl_signal_compatibility_id: b4 >> 4,
    })
}

/// Parses an ISO BMFF / QuickTime `colr` box payload (`nclx` or `nclc`).
pub(super) fn parse_colr(data: &[u8]) -> VideoColorInfo {
    let Some(kind) = data.get(..4) else { return VideoColorInfo::default() };
    if kind != b"nclx" && kind != b"nclc" {
        return VideoColorInfo::default();
    }
    let (Some(p), Some(t), Some(m)) = (be_u16(data, 4), be_u16(data, 6), be_u16(data, 8)) else {
        return VideoColorInfo::default();
    };
    let range = if kind == b"nclx" {
        data.get(10).map(|&b| if (b & 0x80) != 0 { ColorRange::Full } else { ColorRange::Limited })
    } else {
        None
    };
    VideoColorInfo::from_cicp(p, t, m, range)
}

/// Parses a 24-byte big-endian SMPTE ST 2086 `mdcv` payload (primaries stored in G, B, R order in
/// `1/50000` units, white point in `1/50000`, max/min luminance in `1/10000` cd/m²).
pub(in crate::video) fn parse_mdcv_be(data: &[u8]) -> Option<MasteringDisplayInfo> {
    if data.len() < 24 {
        return None;
    }
    let gx = be_u16(data, 0)?;
    let gy = be_u16(data, 2)?;
    let bx = be_u16(data, 4)?;
    let by = be_u16(data, 6)?;
    let rx = be_u16(data, 8)?;
    let ry = be_u16(data, 10)?;
    let wx = be_u16(data, 12)?;
    let wy = be_u16(data, 14)?;
    let max_l = be_u32(data, 16)?;
    let min_l = be_u32(data, 20)?;
    let primaries_xy = if [rx, ry, gx, gy, bx, by].iter().any(|&v| v > 0)
        && [rx, ry, gx, gy, bx, by].iter().all(|&v| v <= 50_000)
    {
        Some([
            [f64::from(rx) / 50_000.0, f64::from(ry) / 50_000.0],
            [f64::from(gx) / 50_000.0, f64::from(gy) / 50_000.0],
            [f64::from(bx) / 50_000.0, f64::from(by) / 50_000.0],
        ])
    } else {
        None
    };
    let white_point_xy = ((wx > 0 || wy > 0) && wx <= 50_000 && wy <= 50_000)
        .then_some([f64::from(wx) / 50_000.0, f64::from(wy) / 50_000.0]);
    let max_luminance_nits = (max_l > 0).then_some(f64::from(max_l) / 10_000.0);
    let min_luminance_nits =
        (max_l > 0 || min_l > 0).then_some(f64::from(min_l) / 10_000.0);
    let info = MasteringDisplayInfo {
        max_luminance_nits,
        min_luminance_nits,
        primaries_xy,
        white_point_xy,
    };
    (!info.is_empty()).then_some(info)
}

/// Parses a 4-byte big-endian CTA-861.3 `clli` payload (`max_cll`, `max_fall` in cd/m²).
pub(in crate::video) fn parse_clli_be(data: &[u8]) -> Option<ContentLightLevel> {
    if data.len() < 4 {
        return None;
    }
    let max_cll = be_u16(data, 0)?;
    let max_fall = be_u16(data, 2)?;
    if max_cll == 0 && max_fall == 0 {
        return None;
    }
    Some(ContentLightLevel {
        max_cll_nits: (max_cll > 0).then_some(max_cll),
        max_fall_nits: (max_fall > 0).then_some(max_fall),
    })
}

/// Maps a `WAVEFORMATEXTENSIBLE` / `MF_MT_AUDIO_CHANNEL_MASK` / CoreAudio channel bitmap to a
/// short layout label. Returns `None` for unrecognized masks.
pub(in crate::video) fn channel_layout_from_wave_mask(mask: u32) -> Option<String> {
    let name = match mask {
        0x0004 => "mono",
        0x0003 => "stereo",
        0x000B => "2.1",
        0x0007 | 0x0103 => "3.0",
        0x000F | 0x010B => "3.1",
        0x0033 | 0x0603 => "quad",
        0x0107 => "4.0",
        0x0037 | 0x0607 => "5.0",
        0x003F | 0x060F => "5.1",
        0x0137 | 0x0707 => "6.0",
        0x013F | 0x070F => "6.1",
        0x0637 => "7.0",
        0x063F | 0x00FF => "7.1",
        _ => return None,
    };
    Some(name.to_owned())
}

/// Maps a CoreAudio `AudioChannelLayoutTag` (also stored in QuickTime/MP4 `chan` boxes) and
/// optional bitmap to a short layout label.
pub(in crate::video) fn channel_layout_from_core_audio_tag(tag: u32, bitmap: u32) -> Option<String> {
    const USE_CHANNEL_BITMAP: u32 = 1 << 16;
    if tag == USE_CHANNEL_BITMAP {
        return channel_layout_from_wave_mask(bitmap);
    }
    let name = match tag >> 16 {
        100 => "mono",
        101..=107 => "stereo",
        108 => "quad",
        113 | 114 | 133 => "3.0",
        115 | 116 | 134 | 135 => "4.0",
        117..=120 | 136 => "5.0",
        121..=124 | 137 => "5.1",
        125 | 142 => "6.1",
        126..=128 | 143 => "7.1",
        131 => "2.1",
        132 => "3.1",
        141 => "6.0",
        144 => "7.0",
        _ => return None,
    };
    Some(name.to_owned())
}

/// Converts a floating-point fps estimate (such as `AVAssetTrack.nominalFrameRate`) into a
/// [`FrameRate`], snapping standard NTSC `*/1001` and integer rates within `1e-3`.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        test,
    )),
    allow(dead_code)
)]
pub(in crate::video) fn frame_rate_from_f64(fps: f64) -> Option<FrameRate> {
    if !fps.is_finite() || fps <= 0.0 || fps > 10_000.0 {
        return None;
    }
    for num in [24_000u32, 30_000, 48_000, 60_000, 120_000] {
        let ntsc = f64::from(num) / 1001.0;
        if (fps - ntsc).abs() < 1e-3 {
            return FrameRate::new(num, 1001);
        }
    }
    let rounded = fps.round();
    if rounded >= 1.0 && (fps - rounded).abs() < 1e-3 {
        return FrameRate::from_integer(rounded as u32);
    }
    let scaled = (fps * 1000.0).round();
    (scaled >= 1.0 && scaled <= f64::from(u32::MAX))
        .then(|| FrameRate::new(scaled as u32, 1000))
        .flatten()
}

/// Converts a Matroska `DefaultDuration` (nanoseconds per frame) into an exact [`FrameRate`],
/// recognizing exact integer-nanosecond-rounded NTSC `*/1001` and integer rates.
pub(super) fn frame_rate_from_ns(ns: u64) -> Option<FrameRate> {
    if ns == 0 {
        return None;
    }
    for (num, den) in [
        (24_000u64, 1001u64),
        (30_000, 1001),
        (48_000, 1001),
        (60_000, 1001),
        (120_000, 1001),
        (24, 1),
        (25, 1),
        (30, 1),
        (48, 1),
        (50, 1),
        (60, 1),
        (120, 1),
        (144, 1),
        (240, 1),
    ] {
        let expected = (1_000_000_000u128 * u128::from(den)) / u128::from(num);
        if u128::from(ns).abs_diff(expected) <= 1 {
            return FrameRate::new(num as u32, den as u32);
        }
    }
    let den = u32::try_from(ns).ok()?;
    FrameRate::new(1_000_000_000, den)
}

/// Maps a GStreamer video caps structure name (plus optional `mpegversion`) to a short lowercase
/// codec name.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(in crate::video) fn gst_video_caps_codec(
    name: &str,
    mpegversion: Option<i32>,
) -> Option<String> {
    let mapped = match name {
        "video/x-h264" => "h264",
        "video/x-h265" => "hevc",
        "video/x-h266" => "vvc",
        "video/x-av1" => "av1",
        "video/x-vp9" => "vp9",
        "video/x-vp8" => "vp8",
        "video/x-theora" => "theora",
        "video/x-prores" => "prores",
        "video/x-wmv" => "wmv3",
        "video/x-h263" => "h263",
        "image/jpeg" => "mjpeg",
        "video/mpeg" => match mpegversion {
            Some(1) => "mpeg1",
            Some(2) => "mpeg2",
            Some(4) => "mpeg4",
            _ => "mpeg",
        },
        other => {
            let stripped = other.strip_prefix("video/x-").or_else(|| other.strip_prefix("video/"))?;
            return (!stripped.is_empty()).then(|| stripped.to_ascii_lowercase());
        }
    };
    Some(mapped.to_owned())
}

/// Parses a GStreamer `colorimetry` caps string (named preset or `range:matrix:transfer:primaries`
/// numeric `GstVideoColorimetry` tuple).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(in crate::video) fn parse_gst_colorimetry(raw: &str) -> VideoColorInfo {
    let s = raw.trim();
    let preset = match s.to_ascii_lowercase().as_str() {
        "bt709" => Some((1, 1, 1, ColorRange::Limited)),
        "bt601" => Some((6, 6, 6, ColorRange::Limited)),
        "smpte240m" => Some((7, 7, 7, ColorRange::Limited)),
        "srgb" => Some((1, 13, 0, ColorRange::Full)),
        "bt2020" | "bt2020-10" => Some((9, 14, 9, ColorRange::Limited)),
        "bt2100-pq" => Some((9, 16, 9, ColorRange::Limited)),
        "bt2100-pq-full" => Some((9, 16, 9, ColorRange::Full)),
        "bt2100-hlg" => Some((9, 18, 9, ColorRange::Limited)),
        "bt2100-hlg-full" => Some((9, 18, 9, ColorRange::Full)),
        "1:3:5:1" => Some((1, 1, 1, ColorRange::Full)),
        _ => None,
    };
    if let Some((p, t, m, r)) = preset {
        return VideoColorInfo::from_cicp(p, t, m, Some(r));
    }
    let mut parts = s.split(':');
    let (Some(r), Some(m), Some(t), Some(p), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return VideoColorInfo::default();
    };
    let mut out = VideoColorInfo::default();
    // GstVideoColorRange: 1 = 0_255 (full), 2 = 16_235 (limited).
    out.range = match r.parse::<u32>().ok() {
        Some(1) => Some(ColorRange::Full),
        Some(2) => Some(ColorRange::Limited),
        _ => None,
    };
    // GstVideoColorMatrix enum values (<gst/video/video-color.h>).
    if let Some(mat) = match m.parse::<u32>().ok() {
        Some(1) => Some(MatrixCoefficients::Identity),
        Some(2) => Some(MatrixCoefficients::Fcc),
        Some(3) => Some(MatrixCoefficients::Bt709),
        Some(4) => Some(MatrixCoefficients::Bt601),
        Some(5) => Some(MatrixCoefficients::Smpte240M),
        Some(6) => Some(MatrixCoefficients::Bt2020Ncl),
        _ => None,
    } {
        out.set_matrix(mat);
    }
    // GstVideoTransferFunction enum values (<gst/video/video-color.h>).
    if let Some(tr) = match t.parse::<u32>().ok() {
        Some(1) => Some(ColorTransfer::Linear),
        Some(4) => Some(ColorTransfer::Gamma22),
        Some(5) => Some(ColorTransfer::Bt709),
        Some(6) => Some(ColorTransfer::Smpte240M),
        Some(7) => Some(ColorTransfer::Srgb),
        Some(8) => Some(ColorTransfer::Gamma28),
        Some(9) => Some(ColorTransfer::Log100),
        Some(10) => Some(ColorTransfer::Log316),
        Some(11) => Some(ColorTransfer::Bt2020_12),
        Some(13) => Some(ColorTransfer::Bt2020_10),
        Some(14) => Some(ColorTransfer::Pq),
        Some(15) => Some(ColorTransfer::Hlg),
        Some(16) => Some(ColorTransfer::Bt601),
        _ => None,
    } {
        out.set_transfer(tr);
    }
    // GstVideoColorPrimaries enum values (<gst/video/video-color.h>).
    if let Some(pr) = match p.parse::<u32>().ok() {
        Some(1) => Some(ColorPrimaries::Bt709),
        Some(2) => Some(ColorPrimaries::Bt470M),
        Some(3) => Some(ColorPrimaries::Bt470Bg),
        Some(4) => Some(ColorPrimaries::Bt601),
        Some(5) => Some(ColorPrimaries::Smpte240M),
        Some(6) => Some(ColorPrimaries::Film),
        Some(7) => Some(ColorPrimaries::Bt2020),
        Some(9) => Some(ColorPrimaries::Xyz),
        Some(10) => Some(ColorPrimaries::DciP3),
        Some(11) => Some(ColorPrimaries::DisplayP3),
        Some(12) => Some(ColorPrimaries::Ebu3213),
        _ => None,
    } {
        out.set_primaries(pr);
    }
    out
}

/// Parses a GStreamer `mastering-display-info` caps string
/// (`Rx:Ry:Gx:Gy:Bx:By:Wx:Wy:max_luma:min_luma`, in `1/50000` and `1/10000` units).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(in crate::video) fn parse_gst_mastering_display(raw: &str) -> Option<MasteringDisplayInfo> {
    let mut vals = [0u32; 10];
    let mut it = raw.trim().split(':');
    for slot in &mut vals {
        *slot = it.next()?.parse().ok()?;
    }
    if it.next().is_some() {
        return None;
    }
    let [rx, ry, gx, gy, bx, by, wx, wy, max_l, min_l] = vals;
    let primaries_xy = if [rx, ry, gx, gy, bx, by].iter().any(|&v| v > 0)
        && [rx, ry, gx, gy, bx, by].iter().all(|&v| v <= 50_000)
    {
        Some([
            [f64::from(rx) / 50_000.0, f64::from(ry) / 50_000.0],
            [f64::from(gx) / 50_000.0, f64::from(gy) / 50_000.0],
            [f64::from(bx) / 50_000.0, f64::from(by) / 50_000.0],
        ])
    } else {
        None
    };
    let white_point_xy = ((wx > 0 || wy > 0) && wx <= 50_000 && wy <= 50_000)
        .then_some([f64::from(wx) / 50_000.0, f64::from(wy) / 50_000.0]);
    let info = MasteringDisplayInfo {
        max_luminance_nits: (max_l > 0).then_some(f64::from(max_l) / 10_000.0),
        min_luminance_nits: (max_l > 0 || min_l > 0).then_some(f64::from(min_l) / 10_000.0),
        primaries_xy,
        white_point_xy,
    };
    (!info.is_empty()).then_some(info)
}

/// Parses a GStreamer `content-light-level` caps string (`maxCLL:maxFALL` in cd/m²).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(in crate::video) fn parse_gst_content_light_level(raw: &str) -> Option<ContentLightLevel> {
    let (a, b) = raw.trim().split_once(':')?;
    let max_cll: u16 = a.parse().ok()?;
    let max_fall: u16 = b.parse().ok()?;
    if max_cll == 0 && max_fall == 0 {
        return None;
    }
    Some(ContentLightLevel {
        max_cll_nits: (max_cll > 0).then_some(max_cll),
        max_fall_nits: (max_fall > 0).then_some(max_fall),
    })
}

/// Detects explicit HDR10+ signaling from a GStreamer `hdr-format` caps string.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(in crate::video) fn parse_gst_hdr10_plus(raw: &str) -> Option<bool> {
    let lower = raw.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "hdr10+" | "hdr10-plus" | "hdr10plus" | "st2094-40") {
        Some(true)
    } else {
        None
    }
}

pub(super) fn be_u16(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

pub(super) fn be_u32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

pub(super) fn be_u64(data: &[u8], off: usize) -> Option<u64> {
    let b = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}
