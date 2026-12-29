//! Bounded, zero-dependency Matroska / WebM (EBML) stream, color, and HDR header reader.

#![forbid(unsafe_code)]

use super::codec::{
    frame_rate_from_ns, parse_av1c, parse_avcc, parse_dovi_config, parse_hvcc,
    parse_vp9_mkv_private,
};
use super::{
    AudioStreamInfo, Budgeted, ColorPrimaries, ColorRange, ColorTransfer, ContainerStreams,
    ContentLightLevel, MAX_BOX_BYTES, MAX_STREAMS, MasteringDisplayInfo, MatrixCoefficients,
    ReadAt, VideoStreamInfo,
};
use crate::video::audio_track::clean_opt;

const MAX_SEGMENT_ELEMENTS: usize = 64;

const EBML_HEADER: u32 = 0x1A45_DFA3;
const MKV_SEGMENT: u32 = 0x1853_8067;
const MKV_SEEK_HEAD: u32 = 0x114D_9B74;
const MKV_SEEK: u32 = 0x4DBB;
const MKV_SEEK_ID: u32 = 0x53AB;
const MKV_SEEK_POSITION: u32 = 0x53AC;
const MKV_INFO: u32 = 0x1549_A966;
const MKV_TIMESTAMP_SCALE: u32 = 0x2AD7_B1;
const MKV_DURATION: u32 = 0x4489;
const MKV_TRACKS: u32 = 0x1654_AE6B;
const MKV_CLUSTER: u32 = 0x1F43_B675;

const MKV_TRACK_ENTRY: u32 = 0xAE;
const MKV_TRACK_NUMBER: u32 = 0xD7;
const MKV_TRACK_TYPE: u32 = 0x83;
const MKV_FLAG_DEFAULT: u32 = 0x88;
const MKV_DEFAULT_DURATION: u32 = 0x23E3_83;
const MKV_NAME: u32 = 0x536E;
const MKV_LANGUAGE: u32 = 0x22B5_9C;
const MKV_LANGUAGE_BCP47: u32 = 0x22B5_9D;
const MKV_CODEC_ID: u32 = 0x86;
const MKV_CODEC_PRIVATE: u32 = 0x63A2;
const MKV_BLOCK_ADDITION_MAPPING: u32 = 0x41E4;
const MKV_BLOCK_ADD_ID_NAME: u32 = 0x41A4;
const MKV_BLOCK_ADD_ID_TYPE: u32 = 0x41E7;
const MKV_BLOCK_ADD_ID_EXTRA_DATA: u32 = 0x41ED;

const MKV_VIDEO: u32 = 0xE0;
const MKV_PIXEL_WIDTH: u32 = 0xB0;
const MKV_PIXEL_HEIGHT: u32 = 0xBA;
const MKV_DISPLAY_WIDTH: u32 = 0x54B0;
const MKV_DISPLAY_HEIGHT: u32 = 0x54BA;
const MKV_DISPLAY_UNIT: u32 = 0x54B2;
const MKV_COLOUR: u32 = 0x55B0;
const MKV_MATRIX_COEFFICIENTS: u32 = 0x55B1;
const MKV_BITS_PER_CHANNEL: u32 = 0x55B2;
const MKV_RANGE: u32 = 0x55B9;
const MKV_TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
const MKV_PRIMARIES: u32 = 0x55BB;
const MKV_MAX_CLL: u32 = 0x55BC;
const MKV_MAX_FALL: u32 = 0x55BD;
const MKV_MASTERING_METADATA: u32 = 0x55D0;
const MKV_PRIMARY_R_X: u32 = 0x55D1;
const MKV_PRIMARY_R_Y: u32 = 0x55D2;
const MKV_PRIMARY_G_X: u32 = 0x55D3;
const MKV_PRIMARY_G_Y: u32 = 0x55D4;
const MKV_PRIMARY_B_X: u32 = 0x55D5;
const MKV_PRIMARY_B_Y: u32 = 0x55D6;
const MKV_WHITE_POINT_X: u32 = 0x55D7;
const MKV_WHITE_POINT_Y: u32 = 0x55D8;
const MKV_LUMINANCE_MAX: u32 = 0x55D9;
const MKV_LUMINANCE_MIN: u32 = 0x55DA;

const MKV_AUDIO: u32 = 0xE1;
const MKV_SAMPLING_FREQUENCY: u32 = 0xB5;
const MKV_OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
const MKV_CHANNELS: u32 = 0x9F;

const DOVI_DVCC: u64 = 0x6476_6343;
const DOVI_DVVC: u64 = 0x6476_7643;
const DOVI_DVWC: u64 = 0x6476_7743;
/// ITU-T T.35 country code (US `0xB5`), provider (`0x003C` Samsung), oriented code (`0x0001`),
/// application identifier (`0x04` SMPTE ST 2094-40 / HDR10+).
const HDR10_PLUS_T35_PREFIX: &[u8] = &[0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04];

fn decode_ebml_id(bytes: &[u8]) -> Option<(u32, usize)> {
    let b0 = *bytes.first()?;
    let width = b0.leading_zeros() as usize + 1;
    if !(1..=4).contains(&width) || bytes.len() < width {
        return None;
    }
    let mut id = 0u32;
    for &b in &bytes[..width] {
        id = (id << 8) | u32::from(b);
    }
    Some((id, width))
}

fn decode_ebml_size(bytes: &[u8]) -> Option<(Option<u64>, usize)> {
    let b0 = *bytes.first()?;
    let width = b0.leading_zeros() as usize + 1;
    if !(1..=8).contains(&width) || bytes.len() < width {
        return None;
    }
    let mask = (1u8 << (8 - width)) - 1;
    let mut val = u64::from(b0 & mask);
    for &b in &bytes[1..width] {
        val = (val << 8) | u64::from(b);
    }
    let unknown = (1u64 << (7 * width)) - 1;
    Some(((val != unknown).then_some(val), width))
}

fn read_ebml_header<R: ReadAt>(
    r: &mut Budgeted<R>,
    offset: u64,
    limit: u64,
) -> Option<(u32, u64, Option<u64>)> {
    let take = limit.checked_sub(offset)?.min(12) as usize;
    if take < 2 {
        return None;
    }
    let mut buf = [0u8; 12];
    if !r.read_exact(offset, &mut buf[..take]) {
        return None;
    }
    let (id, id_len) = decode_ebml_id(&buf[..take])?;
    let (size, sz_len) = decode_ebml_size(&buf[id_len..take])?;
    let data_start = offset.checked_add((id_len + sz_len) as u64)?;
    (data_start <= limit).then_some((id, data_start, size))
}

fn next_ebml_slice<'a>(buf: &'a [u8], pos: &mut usize) -> Option<(u32, &'a [u8])> {
    let rest = buf.get(*pos..)?;
    let (id, id_len) = decode_ebml_id(rest)?;
    let (size, sz_len) = decode_ebml_size(rest.get(id_len..)?)?;
    let start = (*pos).checked_add(id_len + sz_len)?;
    let end = match size {
        Some(s) => start.checked_add(usize::try_from(s).ok()?)?,
        None => buf.len(),
    };
    let payload = buf.get(start..end)?;
    *pos = end;
    Some((id, payload))
}

fn ebml_uint(bytes: &[u8]) -> Option<u64> {
    (bytes.len() <= 8).then(|| bytes.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b)))
}

fn ebml_float(bytes: &[u8]) -> Option<f64> {
    let v = match bytes.len() {
        4 => f64::from(f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        8 => f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
        _ => return None,
    };
    v.is_finite().then_some(v)
}

pub(super) fn parse_matroska<R: ReadAt>(r: &mut Budgeted<R>) -> ContainerStreams {
    let mut out = ContainerStreams::default();
    let limit = r.len;
    let Some((EBML_HEADER, hdr_data, Some(hdr_size))) = read_ebml_header(r, 0, limit) else {
        return out;
    };
    let Some(seg_off) = hdr_data.checked_add(hdr_size) else { return out };
    let Some((MKV_SEGMENT, seg_start, seg_size)) = read_ebml_header(r, seg_off, limit) else {
        return out;
    };
    let seg_end = seg_size.map_or(limit, |s| seg_start.saturating_add(s).min(limit));

    let mut cur = seg_start;
    let (mut got_info, mut got_tracks) = (false, false);
    let (mut seek_info, mut seek_tracks) = (None, None);
    for _ in 0..MAX_SEGMENT_ELEMENTS {
        let Some((id, data, size)) = read_ebml_header(r, cur, seg_end) else { break };
        if id == MKV_CLUSTER {
            break;
        }
        let Some(sz) = size else { break };
        let Some(end) = data.checked_add(sz).filter(|&e| e <= seg_end) else { break };
        match id {
            MKV_INFO if !got_info => {
                if let Some(buf) = r.read_vec(data, sz, MAX_BOX_BYTES) {
                    out.duration = parse_info(&buf);
                    got_info = true;
                }
            }
            MKV_TRACKS if !got_tracks => {
                if let Some(buf) = r.read_vec(data, sz, MAX_BOX_BYTES) {
                    parse_tracks(&buf, &mut out);
                    got_tracks = true;
                }
            }
            MKV_SEEK_HEAD => {
                if let Some(buf) = r.read_vec(data, sz, MAX_BOX_BYTES) {
                    let (si, st) = parse_seek_head(&buf);
                    seek_info = seek_info.or_else(|| si.and_then(|rel| seg_start.checked_add(rel)));
                    seek_tracks =
                        seek_tracks.or_else(|| st.and_then(|rel| seg_start.checked_add(rel)));
                }
            }
            _ => {}
        }
        if got_info && got_tracks {
            return out;
        }
        cur = end;
    }

    if !got_info
        && let Some(off) = seek_info.filter(|&o| o < seg_end)
        && let Some((MKV_INFO, data, Some(sz))) = read_ebml_header(r, off, seg_end)
        && data.checked_add(sz).is_some_and(|e| e <= seg_end)
        && let Some(buf) = r.read_vec(data, sz, MAX_BOX_BYTES)
    {
        out.duration = parse_info(&buf);
    }
    if !got_tracks
        && let Some(off) = seek_tracks.filter(|&o| o < seg_end)
        && let Some((MKV_TRACKS, data, Some(sz))) = read_ebml_header(r, off, seg_end)
        && data.checked_add(sz).is_some_and(|e| e <= seg_end)
        && let Some(buf) = r.read_vec(data, sz, MAX_BOX_BYTES)
    {
        parse_tracks(&buf, &mut out);
    }
    out
}

fn parse_seek_head(buf: &[u8]) -> (Option<u64>, Option<u64>) {
    let (mut pos, mut info_off, mut tracks_off) = (0, None, None);
    while let Some((id, payload)) = next_ebml_slice(buf, &mut pos) {
        if id != MKV_SEEK {
            continue;
        }
        let (mut spos, mut seek_id, mut seek_pos) = (0, None, None);
        while let Some((sid, sp)) = next_ebml_slice(payload, &mut spos) {
            match sid {
                MKV_SEEK_ID => seek_id = Some(sp),
                MKV_SEEK_POSITION => seek_pos = ebml_uint(sp),
                _ => {}
            }
        }
        match (seek_id, seek_pos) {
            (Some(&[0x15, 0x49, 0xA9, 0x66]), Some(rel)) => info_off = info_off.or(Some(rel)),
            (Some(&[0x16, 0x54, 0xAE, 0x6B]), Some(rel)) => tracks_off = tracks_off.or(Some(rel)),
            _ => {}
        }
    }
    (info_off, tracks_off)
}

fn parse_info(buf: &[u8]) -> Option<f64> {
    let (mut pos, mut scale_ns, mut dur) = (0, 1_000_000u64, None);
    while let Some((id, payload)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_TIMESTAMP_SCALE => {
                if let Some(s) = ebml_uint(payload).filter(|&s| s > 0) {
                    scale_ns = s;
                }
            }
            MKV_DURATION => dur = ebml_float(payload),
            _ => {}
        }
    }
    let secs = dur? * (scale_ns as f64) / 1_000_000_000.0;
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn parse_tracks(buf: &[u8], out: &mut ContainerStreams) {
    let mut pos = 0;
    while let Some((id, payload)) = next_ebml_slice(buf, &mut pos) {
        if id == MKV_TRACK_ENTRY {
            parse_track_entry(payload, out);
        }
    }
}

fn parse_track_entry(buf: &[u8], out: &mut ContainerStreams) {
    let mut pos = 0;
    let (mut num, mut kind, mut is_default) = (0u64, 0u64, true);
    let (mut default_dur, mut name, mut lang, mut lang_bcp47) = (None, None, None, None);
    let (mut codec_id, mut codec_priv) = (None, None);
    let (mut video_buf, mut audio_buf) = (None, None);
    let (mut dovi, mut hdr10_plus) = (None, None);

    while let Some((id, p)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_TRACK_NUMBER => num = ebml_uint(p).unwrap_or(0),
            MKV_TRACK_TYPE => kind = ebml_uint(p).unwrap_or(0),
            MKV_FLAG_DEFAULT => is_default = ebml_uint(p).is_none_or(|v| v != 0),
            MKV_DEFAULT_DURATION => default_dur = ebml_uint(p),
            MKV_NAME => name = clean_opt(String::from_utf8_lossy(p).into_owned()),
            MKV_LANGUAGE => {
                lang = clean_opt(String::from_utf8_lossy(p).into_owned()).filter(|s| s != "und");
            }
            MKV_LANGUAGE_BCP47 => {
                lang_bcp47 =
                    clean_opt(String::from_utf8_lossy(p).into_owned()).filter(|s| s != "und");
            }
            MKV_CODEC_ID => codec_id = std::str::from_utf8(p).ok().map(str::trim),
            MKV_CODEC_PRIVATE => codec_priv = Some(p),
            MKV_VIDEO => video_buf = Some(p),
            MKV_AUDIO => audio_buf = Some(p),
            MKV_BLOCK_ADDITION_MAPPING => {
                let (dv, h10p) = parse_block_addition_mapping(p);
                dovi = dovi.or(dv);
                hdr10_plus = hdr10_plus.or(h10p);
            }
            _ => {}
        }
    }

    if kind == 1 && out.video.len() < MAX_STREAMS {
        let mut info = VideoStreamInfo {
            index: out.video.len(),
            id: num,
            codec: codec_id.and_then(mkv_video_codec),
            frame_rate: default_dur.and_then(frame_rate_from_ns),
            ..VideoStreamInfo::default()
        };
        if let Some(vb) = video_buf {
            parse_video_elem(vb, &mut info);
        }
        if let (Some(cid), Some(cp)) = (codec_id, codec_priv) {
            let (prof, bd) = match cid {
                "V_MPEG4/ISO/AVC" => parse_avcc(cp),
                "V_MPEGH/ISO/HEVC" => parse_hvcc(cp),
                "V_AV1" => parse_av1c(cp),
                "V_VP9" => parse_vp9_mkv_private(cp),
                _ => (None, None),
            };
            info.profile = info.profile.or(prof);
            info.bit_depth = info.bit_depth.or(bd);
        }
        info.hdr.dolby_vision = dovi;
        info.hdr.hdr10_plus = hdr10_plus;
        out.video.push(info);
    } else if kind == 2 && out.audio.len() < MAX_STREAMS {
        let (codec, profile) = codec_id.map_or((None, None), mkv_audio_codec);
        let mut info = AudioStreamInfo {
            id: num,
            label: name,
            language: lang_bcp47.or(lang),
            codec,
            profile,
            is_default,
            ..AudioStreamInfo::default()
        };
        if let Some(ab) = audio_buf {
            parse_audio_elem(ab, &mut info);
        }
        out.audio.push(info);
    }
}

fn parse_block_addition_mapping(buf: &[u8]) -> (Option<super::DolbyVisionInfo>, Option<bool>) {
    let (mut pos, mut add_type, mut add_name, mut extra) = (0, None, None, None);
    while let Some((id, p)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_BLOCK_ADD_ID_TYPE => add_type = ebml_uint(p),
            MKV_BLOCK_ADD_ID_NAME => add_name = std::str::from_utf8(p).ok(),
            MKV_BLOCK_ADD_ID_EXTRA_DATA => extra = Some(p),
            _ => {}
        }
    }
    let dovi = match (add_type, extra) {
        (Some(DOVI_DVCC | DOVI_DVVC | DOVI_DVWC), Some(data)) => parse_dovi_config(data),
        _ => None,
    };
    let hdr10_plus = if add_type == Some(4)
        && (extra.is_some_and(|d| d.starts_with(HDR10_PLUS_T35_PREFIX))
            || add_name.is_some_and(|n| n.to_ascii_lowercase().contains("hdr10+")))
    {
        Some(true)
    } else {
        None
    };
    (dovi, hdr10_plus)
}

fn parse_video_elem(buf: &[u8], info: &mut VideoStreamInfo) {
    let (mut pos, mut pw, mut ph, mut dw, mut dh, mut unit) = (0, None, None, None, None, 0u64);
    while let Some((id, p)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_PIXEL_WIDTH => pw = ebml_uint(p).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0),
            MKV_PIXEL_HEIGHT => ph = ebml_uint(p).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0),
            MKV_DISPLAY_WIDTH => dw = ebml_uint(p).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0),
            MKV_DISPLAY_HEIGHT => dh = ebml_uint(p).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0),
            MKV_DISPLAY_UNIT => unit = ebml_uint(p).unwrap_or(0),
            MKV_COLOUR => parse_colour(p, info),
            _ => {}
        }
    }
    if let (Some(w), Some(h)) = (pw, ph) {
        info.coded_size = Some((w, h));
    }
    if unit == 0 {
        if let (Some(w), Some(h)) = (dw.or(pw), dh.or(ph)) {
            info.display_size = Some((w, h));
        }
    } else {
        info.display_size = info.coded_size;
    }
}

fn parse_colour(buf: &[u8], info: &mut VideoStreamInfo) {
    let (mut pos, mut max_cll, mut max_fall) = (0, None, None);
    while let Some((id, p)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_MATRIX_COEFFICIENTS => {
                if let Some(m) = ebml_uint(p).and_then(|v| u16::try_from(v).ok()).and_then(MatrixCoefficients::from_cicp) {
                    info.color.set_matrix(m);
                }
            }
            MKV_BITS_PER_CHANNEL => {
                if let Some(bd) = ebml_uint(p).and_then(|v| u8::try_from(v).ok()).filter(|&v| v > 0) {
                    info.bit_depth = Some(bd);
                }
            }
            MKV_RANGE => {
                info.color.range = match ebml_uint(p) {
                    Some(1) => Some(ColorRange::Limited),
                    Some(2) => Some(ColorRange::Full),
                    _ => None,
                };
            }
            MKV_TRANSFER_CHARACTERISTICS => {
                if let Some(t) = ebml_uint(p).and_then(|v| u16::try_from(v).ok()).and_then(ColorTransfer::from_cicp) {
                    info.color.set_transfer(t);
                }
            }
            MKV_PRIMARIES => {
                if let Some(pr) = ebml_uint(p).and_then(|v| u16::try_from(v).ok()).and_then(ColorPrimaries::from_cicp) {
                    info.color.set_primaries(pr);
                }
            }
            MKV_MAX_CLL => max_cll = ebml_uint(p).and_then(|v| u16::try_from(v).ok()).filter(|&v| v > 0),
            MKV_MAX_FALL => max_fall = ebml_uint(p).and_then(|v| u16::try_from(v).ok()).filter(|&v| v > 0),
            MKV_MASTERING_METADATA => info.hdr.mastering_display = parse_mastering(p),
            _ => {}
        }
    }
    if max_cll.is_some() || max_fall.is_some() {
        info.hdr.content_light_level = Some(ContentLightLevel {
            max_cll_nits: max_cll,
            max_fall_nits: max_fall,
        });
    }
}

fn parse_mastering(buf: &[u8]) -> Option<MasteringDisplayInfo> {
    let mut pos = 0;
    let (mut rx, mut ry, mut gx, mut gy, mut bx, mut by) = (None, None, None, None, None, None);
    let (mut wx, mut wy, mut lmax, mut lmin) = (None, None, None, None);
    let chroma = |p: &[u8]| ebml_float(p).filter(|&v| (0.0..=1.0).contains(&v));
    while let Some((id, p)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_PRIMARY_R_X => rx = chroma(p),
            MKV_PRIMARY_R_Y => ry = chroma(p),
            MKV_PRIMARY_G_X => gx = chroma(p),
            MKV_PRIMARY_G_Y => gy = chroma(p),
            MKV_PRIMARY_B_X => bx = chroma(p),
            MKV_PRIMARY_B_Y => by = chroma(p),
            MKV_WHITE_POINT_X => wx = chroma(p),
            MKV_WHITE_POINT_Y => wy = chroma(p),
            MKV_LUMINANCE_MAX => lmax = ebml_float(p).filter(|&v| v > 0.0),
            MKV_LUMINANCE_MIN => lmin = ebml_float(p).filter(|&v| v >= 0.0),
            _ => {}
        }
    }
    let primaries_xy = match (rx, ry, gx, gy, bx, by) {
        (Some(rx), Some(ry), Some(gx), Some(gy), Some(bx), Some(by)) => {
            Some([[rx, ry], [gx, gy], [bx, by]])
        }
        _ => None,
    };
    let white_point_xy = match (wx, wy) {
        (Some(x), Some(y)) => Some([x, y]),
        _ => None,
    };
    let info = MasteringDisplayInfo {
        max_luminance_nits: lmax,
        min_luminance_nits: lmin,
        primaries_xy,
        white_point_xy,
    };
    (!info.is_empty()).then_some(info)
}

fn parse_audio_elem(buf: &[u8], info: &mut AudioStreamInfo) {
    let (mut pos, mut sr, mut out_sr) = (0, None, None);
    let to_hz = |p: &[u8]| {
        ebml_float(p)
            .filter(|&v| v >= 1.0 && v <= f64::from(u32::MAX))
            .map(|v| v.round() as u32)
    };
    while let Some((id, p)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_SAMPLING_FREQUENCY => sr = to_hz(p),
            MKV_OUTPUT_SAMPLING_FREQUENCY => out_sr = to_hz(p),
            MKV_CHANNELS => {
                info.channels = ebml_uint(p).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0);
            }
            _ => {}
        }
    }
    info.sample_rate = out_sr.or(sr);
}

fn mkv_video_codec(id: &str) -> Option<String> {
    let name = match id {
        "V_MPEG4/ISO/AVC" => "h264",
        "V_MPEGH/ISO/HEVC" => "hevc",
        "V_AV1" => "av1",
        "V_VP9" => "vp9",
        "V_VP8" => "vp8",
        "V_THEORA" => "theora",
        "V_MPEG2" => "mpeg2",
        "V_MPEG1" => "mpeg1",
        "V_MJPEG" => "mjpeg",
        "V_PRORES" => "prores",
        s if s.starts_with("V_MPEG4/ISO/") => "mpeg4",
        _ => return None,
    };
    Some(name.to_owned())
}

fn mkv_audio_codec(id: &str) -> (Option<String>, Option<String>) {
    let (codec, profile) = match id {
        "A_AAC" => ("aac", None),
        "A_AAC/MPEG4/LC" | "A_AAC/MPEG2/LC" => ("aac", Some("lc")),
        "A_AAC/MPEG4/LC/SBR" | "A_AAC/MPEG2/LC/SBR" => ("aac", Some("he-aac")),
        "A_AAC/MPEG4/MAIN" | "A_AAC/MPEG2/MAIN" => ("aac", Some("main")),
        "A_AAC/MPEG4/SSR" | "A_AAC/MPEG2/SSR" => ("aac", Some("ssr")),
        "A_AAC/MPEG4/LTP" => ("aac", Some("ltp")),
        "A_OPUS" => ("opus", None),
        "A_VORBIS" => ("vorbis", None),
        "A_FLAC" => ("flac", None),
        "A_ALAC" => ("alac", None),
        "A_AC3" => ("ac3", None),
        "A_EAC3" => ("eac3", None),
        "A_TRUEHD" => ("truehd", None),
        "A_DTS" => ("dts", None),
        "A_DTS/LOSSLESS" => ("dts", Some("hd-ma")),
        "A_DTS/EXPRESS" => ("dts", Some("express")),
        "A_MPEG/L3" => ("mp3", None),
        "A_MPEG/L2" => ("mp2", None),
        s if s.starts_with("A_PCM/") => ("pcm", None),
        _ => return (None, None),
    };
    (Some(codec.to_owned()), profile.map(str::to_owned))
}
