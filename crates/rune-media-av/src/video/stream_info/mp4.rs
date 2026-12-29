//! Bounded, zero-dependency ISO BMFF (MP4 / MOV / M4A / M4B) stream and HDR header reader.

#![forbid(unsafe_code)]

use super::codec::{
    aac_aot_profile, be_u16, be_u32, be_u64, channel_layout_from_core_audio_tag, parse_av1c,
    parse_avcc, parse_clli_be, parse_colr, parse_dovi_config, parse_hvcc, parse_mdcv_be,
    parse_vpcc, video_fourcc_codec,
};
use super::{
    AudioStreamInfo, Budgeted, ContainerStreams, MAX_BOX_BYTES, MAX_STREAMS, ReadAt,
    VideoStreamInfo,
};
use crate::clock::FrameRate;
use crate::video::audio_track::{clean_opt, fourcc_codec};

const MAX_SIBLING_BOXES: usize = 256;
const MAX_STTS_ENTRIES: usize = 4096;

#[derive(Clone, Copy)]
struct Mp4Box {
    kind: [u8; 4],
    data: u64,
    end: u64,
}

fn read_box<R: ReadAt>(r: &mut Budgeted<R>, offset: u64, limit: u64) -> Option<Mp4Box> {
    if limit.checked_sub(offset)? < 8 {
        return None;
    }
    let mut hdr = [0u8; 8];
    if !r.read_exact(offset, &mut hdr) {
        return None;
    }
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (data, end) = match size32 {
        0 => (offset + 8, limit),
        1 => {
            if limit.checked_sub(offset)? < 16 {
                return None;
            }
            let mut ext = [0u8; 8];
            if !r.read_exact(offset + 8, &mut ext) {
                return None;
            }
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return None;
            }
            (offset + 16, offset.checked_add(size64)?)
        }
        s if s >= 8 => (offset + 8, offset.checked_add(u64::from(s))?),
        _ => return None,
    };
    (end <= limit && data <= end).then_some(Mp4Box { kind, data, end })
}

fn for_each_box<R: ReadAt>(
    r: &mut Budgeted<R>,
    start: u64,
    end: u64,
    mut f: impl FnMut(&mut Budgeted<R>, Mp4Box),
) {
    let mut cur = start;
    for _ in 0..MAX_SIBLING_BOXES {
        let Some(b) = read_box(r, cur, end) else { break };
        if b.end <= cur {
            break;
        }
        cur = b.end;
        f(r, b);
    }
}

fn next_slice_box<'a>(buf: &'a [u8], pos: &mut usize) -> Option<([u8; 4], &'a [u8])> {
    let rest = buf.get(*pos..)?;
    if rest.len() < 8 {
        return None;
    }
    let size32 = be_u32(rest, 0)?;
    let kind = [rest[4], rest[5], rest[6], rest[7]];
    let (hdr_len, total) = match size32 {
        0 => (8usize, rest.len()),
        1 => {
            let s = usize::try_from(be_u64(rest, 8)?).ok()?;
            if s < 16 {
                return None;
            }
            (16, s)
        }
        s if s >= 8 => (8, s as usize),
        _ => return None,
    };
    let payload = rest.get(hdr_len..total)?;
    *pos += total;
    Some((kind, payload))
}

pub(super) fn parse_mp4<R: ReadAt>(r: &mut Budgeted<R>) -> ContainerStreams {
    let mut out = ContainerStreams::default();
    let limit = r.len;
    let mut moov = None;
    for_each_box(r, 0, limit, |_, b| {
        if &b.kind == b"moov" && moov.is_none() {
            moov = Some(b);
        }
    });
    let Some(moov) = moov else { return out };

    for_each_box(r, moov.data, moov.end, |r, b| match &b.kind {
        b"mvhd" => {
            if let Some(buf) = r.read_vec(b.data, b.end - b.data, 256) {
                out.duration = parse_mvhd_duration(&buf);
            }
        }
        b"trak" => {
            if out.video.len() >= MAX_STREAMS && out.audio.len() >= MAX_STREAMS {
                return;
            }
            parse_trak(r, b, &mut out);
        }
        _ => {}
    });
    out
}

fn parse_mvhd_duration(buf: &[u8]) -> Option<f64> {
    let ver = *buf.first()?;
    let (scale, dur) = if ver == 1 {
        (u64::from(be_u32(buf, 20)?), be_u64(buf, 24)?)
    } else if ver == 0 {
        (u64::from(be_u32(buf, 12)?), u64::from(be_u32(buf, 16)?))
    } else {
        return None;
    };
    if scale == 0 || dur == 0 {
        return None;
    }
    let secs = dur as f64 / scale as f64;
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

#[derive(Default)]
struct Tkhd {
    track_id: u32,
    enabled: bool,
    display_size: Option<(u32, u32)>,
}

fn parse_tkhd(buf: &[u8]) -> Option<Tkhd> {
    let ver = *buf.first()?;
    let flags = u32::from_be_bytes([0, *buf.get(1)?, *buf.get(2)?, *buf.get(3)?]);
    let (id_off, mat_off) = if ver == 1 { (20, 52) } else if ver == 0 { (12, 40) } else { return None };
    let track_id = be_u32(buf, id_off)?;
    let a = be_u32(buf, mat_off)? as i32 as f64 / 65536.0;
    let b = be_u32(buf, mat_off + 4)? as i32 as f64 / 65536.0;
    let c = be_u32(buf, mat_off + 12)? as i32 as f64 / 65536.0;
    let d = be_u32(buf, mat_off + 16)? as i32 as f64 / 65536.0;
    let w = be_u32(buf, mat_off + 36)? as f64 / 65536.0;
    let h = be_u32(buf, mat_off + 40)? as f64 / 65536.0;
    let dw = (w * a + h * c).abs().round();
    let dh = (w * b + h * d).abs().round();
    let display_size = (dw >= 1.0 && dh >= 1.0 && dw <= f64::from(u32::MAX) && dh <= f64::from(u32::MAX))
        .then_some((dw as u32, dh as u32));
    Some(Tkhd { track_id, enabled: (flags & 1) != 0, display_size })
}

fn parse_mdhd(buf: &[u8]) -> (Option<u32>, Option<String>) {
    let Some(&ver) = buf.first() else { return (None, None) };
    let (scale_off, lang_off) = if ver == 1 { (20, 32) } else if ver == 0 { (12, 20) } else { return (None, None) };
    let timescale = be_u32(buf, scale_off).filter(|&s| s > 0);
    let lang = be_u16(buf, lang_off).and_then(decode_iso639_2);
    (timescale, lang)
}

fn decode_iso639_2(packed: u16) -> Option<String> {
    let c0 = ((packed >> 10) & 0x1F) as u8;
    let c1 = ((packed >> 5) & 0x1F) as u8;
    let c2 = (packed & 0x1F) as u8;
    if !(1..=26).contains(&c0) || !(1..=26).contains(&c1) || !(1..=26).contains(&c2) {
        return None;
    }
    let bytes = [c0 + 0x60, c1 + 0x60, c2 + 0x60];
    if &bytes == b"und" {
        return None;
    }
    std::str::from_utf8(&bytes).ok().map(str::to_owned)
}

fn parse_trak<R: ReadAt>(r: &mut Budgeted<R>, trak: Mp4Box, out: &mut ContainerStreams) {
    let mut tkhd = Tkhd::default();
    let mut mdia = None;
    let mut title = None;
    for_each_box(r, trak.data, trak.end, |r, b| match &b.kind {
        b"tkhd" => {
            if let Some(buf) = r.read_vec(b.data, b.end - b.data, 256)
                && let Some(parsed) = parse_tkhd(&buf)
            {
                tkhd = parsed;
            }
        }
        b"mdia" => mdia = Some(b),
        b"udta" => {
            for_each_box(r, b.data, b.end, |r, ub| {
                if &ub.kind == b"name"
                    && title.is_none()
                    && let Some(buf) = r.read_vec(ub.data, ub.end - ub.data, 1024)
                {
                    title = clean_opt(String::from_utf8_lossy(&buf).trim_end_matches('\0').to_owned());
                }
            });
        }
        _ => {}
    });
    let Some(mdia) = mdia else { return };

    let (mut timescale, mut language, mut handler, mut minf) = (None, None, None, None);
    for_each_box(r, mdia.data, mdia.end, |r, b| match &b.kind {
        b"mdhd" => {
            if let Some(buf) = r.read_vec(b.data, b.end - b.data, 128) {
                let (ts, lang) = parse_mdhd(&buf);
                timescale = ts;
                language = lang;
            }
        }
        b"hdlr" => {
            let mut h = [0u8; 12];
            if b.end - b.data >= 12 && r.read_exact(b.data, &mut h) {
                handler = Some([h[8], h[9], h[10], h[11]]);
            }
        }
        b"minf" => minf = Some(b),
        _ => {}
    });
    let (Some(handler), Some(minf)) = (handler, minf) else { return };
    if &handler != b"vide" && &handler != b"soun" {
        return;
    }

    let mut stbl = None;
    for_each_box(r, minf.data, minf.end, |_, b| {
        if &b.kind == b"stbl" {
            stbl = Some(b);
        }
    });
    let Some(stbl) = stbl else { return };

    let (mut stsd_buf, mut stts_fps) = (None, None);
    for_each_box(r, stbl.data, stbl.end, |r, b| match &b.kind {
        b"stsd" => stsd_buf = r.read_vec(b.data, b.end - b.data, MAX_BOX_BYTES),
        b"stts" if &handler == b"vide" => {
            if let Some(ts) = timescale {
                stts_fps = parse_stts_fps(r, b, ts);
            }
        }
        _ => {}
    });

    if &handler == b"vide" && out.video.len() < MAX_STREAMS {
        let mut info = VideoStreamInfo {
            index: out.video.len(),
            id: u64::from(tkhd.track_id),
            display_size: tkhd.display_size,
            frame_rate: stts_fps,
            ..VideoStreamInfo::default()
        };
        if let Some(buf) = stsd_buf.as_deref() {
            parse_video_stsd(buf, &mut info);
        }
        if info.display_size.is_none() {
            info.display_size = info.coded_size;
        }
        out.video.push(info);
    } else if &handler == b"soun" && out.audio.len() < MAX_STREAMS {
        let mut info = AudioStreamInfo {
            id: u64::from(tkhd.track_id),
            label: title,
            language,
            is_default: tkhd.enabled && out.audio.iter().all(|a| !a.is_default),
            ..AudioStreamInfo::default()
        };
        if let Some(buf) = stsd_buf.as_deref() {
            parse_audio_stsd(buf, &mut info);
        }
        out.audio.push(info);
    }
}

fn parse_stts_fps<R: ReadAt>(r: &mut Budgeted<R>, stts: Mp4Box, timescale: u32) -> Option<FrameRate> {
    let mut hdr = [0u8; 8];
    if stts.end - stts.data < 8 || !r.read_exact(stts.data, &mut hdr) {
        return None;
    }
    let count = usize::try_from(be_u32(&hdr, 4)?).ok()?;
    if count == 0 {
        return None;
    }
    let avail_entries = ((stts.end - (stts.data + 8)) / 8) as usize;
    let take = count.min(avail_entries).min(MAX_STTS_ENTRIES);
    if take == 0 {
        return None;
    }
    let bytes = r.read_vec(stts.data + 8, (take * 8) as u64, MAX_STTS_ENTRIES * 8)?;
    if count == 1 {
        let delta = be_u32(&bytes, 4)?;
        return FrameRate::new(timescale, delta);
    }
    // Use the dominant (highest sample count) delta when a single trailing frame differs, or
    // compute exact average when all entries fit within `MAX_STTS_ENTRIES`.
    let (mut total_samples, mut total_ticks) = (0u128, 0u128);
    let (mut best_count, mut best_delta) = (0u32, 0u32);
    for i in 0..take {
        let sc = be_u32(&bytes, i * 8)?;
        let sd = be_u32(&bytes, i * 8 + 4)?;
        if sc > best_count && sd > 0 {
            best_count = sc;
            best_delta = sd;
        }
        total_samples += u128::from(sc);
        total_ticks += u128::from(sc) * u128::from(sd);
    }
    if count == 2 && best_delta > 0 && u128::from(best_count) + 1 >= total_samples {
        return FrameRate::new(timescale, best_delta);
    }
    if count == take && total_samples > 0 && total_ticks > 0 {
        let num = total_samples.checked_mul(u128::from(timescale))?;
        let den = total_ticks;
        let g = gcd_u128(num, den);
        if let (Ok(n), Ok(d)) = (u32::try_from(num / g), u32::try_from(den / g)) {
            return FrameRate::new(n, d);
        }
    }
    None
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

fn parse_video_stsd(buf: &[u8], info: &mut VideoStreamInfo) {
    if buf.len() < 8 || be_u32(buf, 4).unwrap_or(0) == 0 {
        return;
    }
    let mut pos = 8usize;
    let Some((fourcc, entry)) = next_slice_box(buf, &mut pos) else { return };
    let (codec, profile) = video_fourcc_codec(u32::from_be_bytes(fourcc));
    info.codec = codec;
    info.profile = profile;
    // VisualSampleEntry fixed payload after 8-byte box header is 78 bytes.
    if entry.len() < 78 {
        return;
    }
    if let (Some(w), Some(h)) = (be_u16(entry, 24), be_u16(entry, 26))
        && w > 0
        && h > 0
    {
        info.coded_size = Some((u32::from(w), u32::from(h)));
    }
    let mut cpos = 78usize;
    let mut pasp = None;
    for _ in 0..MAX_SIBLING_BOXES {
        let Some((kind, payload)) = next_slice_box(entry, &mut cpos) else { break };
        match &kind {
            b"avcC" => {
                let (p, bd) = parse_avcc(payload);
                info.profile = info.profile.take().or(p);
                info.bit_depth = info.bit_depth.or(bd);
            }
            b"hvcC" => {
                let (p, bd) = parse_hvcc(payload);
                info.profile = info.profile.take().or(p);
                info.bit_depth = info.bit_depth.or(bd);
            }
            b"av1C" => {
                let (p, bd) = parse_av1c(payload);
                info.profile = info.profile.take().or(p);
                info.bit_depth = info.bit_depth.or(bd);
            }
            b"vpcC" => {
                let (p, bd, color) = parse_vpcc(payload);
                info.profile = info.profile.take().or(p);
                info.bit_depth = info.bit_depth.or(bd);
                info.color.merge_from(&color);
            }
            b"colr" => {
                let mut color = parse_colr(payload);
                color.merge_from(&info.color);
                info.color = color;
            }
            b"mdcv" => {
                if let Some(md) = parse_mdcv_be(payload) {
                    info.hdr.mastering_display = Some(md);
                }
            }
            b"clli" => {
                if let Some(cll) = parse_clli_be(payload) {
                    info.hdr.content_light_level = Some(cll);
                }
            }
            b"dvcC" | b"dvvC" | b"dvwC" => {
                if let Some(dv) = parse_dovi_config(payload) {
                    info.hdr.dolby_vision = Some(dv);
                }
            }
            b"btrt" => {
                if let Some(avg) = be_u32(payload, 8).filter(|&v| v > 0) {
                    info.bitrate = Some(u64::from(avg));
                }
            }
            b"pasp" => {
                if let (Some(h), Some(v)) = (be_u32(payload, 0), be_u32(payload, 4))
                    && h > 0
                    && v > 0
                {
                    pasp = Some((h, v));
                }
            }
            _ => {}
        }
    }
    if info.display_size.is_none()
        && let (Some((cw, ch)), Some((ph, pv))) = (info.coded_size, pasp)
    {
        let dw = (u64::from(cw) * u64::from(ph) + u64::from(pv) / 2) / u64::from(pv);
        if let Some(dw) = u32::try_from(dw).ok().filter(|&w| w > 0) {
            info.display_size = Some((dw, ch));
        }
    }
}

fn parse_audio_stsd(buf: &[u8], info: &mut AudioStreamInfo) {
    if buf.len() < 8 || be_u32(buf, 4).unwrap_or(0) == 0 {
        return;
    }
    let mut pos = 8usize;
    let Some((fourcc, entry)) = next_slice_box(buf, &mut pos) else { return };
    info.codec = fourcc_codec(u32::from_be_bytes(fourcc));
    if entry.len() < 28 {
        return;
    }
    let version = be_u16(entry, 8).unwrap_or(0);
    let child_off = match version {
        0 => {
            info.channels = be_u16(entry, 16).filter(|&c| c > 0).map(u32::from);
            info.sample_rate = be_u32(entry, 24).map(|r| r >> 16).filter(|&r| r > 0);
            28usize
        }
        1 if entry.len() >= 44 => {
            info.channels = be_u16(entry, 16).filter(|&c| c > 0).map(u32::from);
            info.sample_rate = be_u32(entry, 24).map(|r| r >> 16).filter(|&r| r > 0);
            44usize
        }
        2 if entry.len() >= 64 => {
            if let Some(bits) = be_u64(entry, 24) {
                let sr = f64::from_bits(bits);
                if sr.is_finite() && sr >= 1.0 && sr <= f64::from(u32::MAX) {
                    info.sample_rate = Some(sr.round() as u32);
                }
            }
            info.channels = be_u32(entry, 32).filter(|&c| c > 0);
            64usize
        }
        _ => return,
    };
    let mut cpos = child_off;
    for _ in 0..MAX_SIBLING_BOXES {
        let Some((kind, payload)) = next_slice_box(entry, &mut cpos) else { break };
        match &kind {
            b"esds" => parse_esds(payload, info),
            b"btrt" => {
                if let Some(avg) = be_u32(payload, 8).filter(|&v| v > 0) {
                    info.bitrate = info.bitrate.or(Some(u64::from(avg)));
                }
            }
            b"chan" if payload.len() >= 12 => {
                if let (Some(tag), Some(bitmap)) = (be_u32(payload, 4), be_u32(payload, 8)) {
                    info.channel_layout = channel_layout_from_core_audio_tag(tag, bitmap);
                }
            }
            b"dOps" if payload.len() >= 11 => {
                if payload[1] > 0 {
                    info.channels = Some(u32::from(payload[1]));
                }
                if let Some(sr) = be_u32(payload, 4).filter(|&r| r > 0) {
                    info.sample_rate = Some(sr);
                }
            }
            _ => {}
        }
    }
}

fn read_descr_len(data: &[u8], pos: &mut usize) -> Option<usize> {
    let mut len = 0usize;
    for _ in 0..4 {
        let &b = data.get(*pos)?;
        *pos += 1;
        len = (len << 7) | usize::from(b & 0x7F);
        if (b & 0x80) == 0 {
            return Some(len);
        }
    }
    Some(len)
}

fn parse_esds(payload: &[u8], info: &mut AudioStreamInfo) {
    // FullBox header (4 bytes), then ES_Descriptor (tag 0x03).
    let mut pos = 4usize;
    if payload.get(pos).copied() != Some(0x03) {
        return;
    }
    pos += 1;
    let Some(es_len) = read_descr_len(payload, &mut pos) else { return };
    let Some(es) = payload.get(pos..pos.saturating_add(es_len).min(payload.len())) else { return };
    if es.len() < 3 {
        return;
    }
    let flags = es[2];
    let mut epos = 3usize;
    if (flags & 0x80) != 0 {
        epos += 2;
    }
    if (flags & 0x40) != 0 {
        let Some(&url_len) = es.get(epos) else { return };
        epos += 1 + usize::from(url_len);
    }
    if (flags & 0x20) != 0 {
        epos += 2;
    }
    // DecoderConfigDescriptor (tag 0x04).
    if es.get(epos).copied() != Some(0x04) {
        return;
    }
    epos += 1;
    let Some(dc_len) = read_descr_len(es, &mut epos) else { return };
    let Some(dc) = es.get(epos..epos.saturating_add(dc_len).min(es.len())) else { return };
    if dc.len() < 13 {
        return;
    }
    let oti = dc[0];
    match oti {
        0x40 | 0x66 | 0x67 | 0x68 => info.codec = Some("aac".into()),
        0x69 | 0x6B => info.codec = Some("mp3".into()),
        0xA5 => info.codec = Some("ac3".into()),
        0xA6 => info.codec = Some("eac3".into()),
        0xDD => info.codec = Some("vorbis".into()),
        0xAD => info.codec = Some("opus".into()),
        _ => {}
    }
    if let Some(avg) = be_u32(dc, 9).filter(|&v| v > 0) {
        info.bitrate = Some(u64::from(avg));
    }
    // DecoderSpecificInfo (tag 0x05) -> AudioSpecificConfig for AAC.
    let mut dpos = 13usize;
    if oti == 0x40 && dc.get(dpos).copied() == Some(0x05) {
        dpos += 1;
        if let Some(dsi_len) = read_descr_len(dc, &mut dpos)
            && let Some(asc) = dc.get(dpos..dpos.saturating_add(dsi_len).min(dc.len()))
            && let Some(&b0) = asc.first()
        {
            let mut aot = b0 >> 3;
            if aot == 31
                && let Some(&b1) = asc.get(1)
            {
                aot = 32 + (((b0 & 0x07) << 3) | (b1 >> 5));
            }
            if let Some(profile) = aac_aot_profile(aot) {
                info.profile = Some(profile.to_owned());
            }
        }
    }
}
