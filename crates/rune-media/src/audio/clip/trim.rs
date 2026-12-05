//! Container-level encoder priming/padding metadata parsers (`iTunSMPB` and ISO BMFF `elst`).

/// Container-level priming/padding trim metadata resolved to decoded PCM frame counts.
#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContainerTrim {
    /// Apple/iTunes/FFmpeg `iTunSMPB` gapless tag (`delay`, `padding`, `num_samples`).
    ItunSmpb { delay: u64, padding: u64, num_samples: u64 },
    /// ISO BMFF audio track `elst` edit list (`delay` and optional active `keep` frame count).
    EditList { delay: u64, keep: Option<u64> },
}

/// Parses an `iTunSMPB` value string (`" 00000000 <delay_hex> <padding_hex> <count_hex> ..."`).
#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
pub(crate) fn parse_itunsmpb(value: &str) -> Option<ContainerTrim> {
    let mut parts = value.split_whitespace();
    let _reserved = u64::from_str_radix(parts.next()?, 16).ok()?;
    let delay = u64::from_str_radix(parts.next()?, 16).ok()?;
    let padding = u64::from_str_radix(parts.next()?, 16).ok()?;
    let num_samples = u64::from_str_radix(parts.next()?, 16).ok()?;
    if delay == 0 && padding == 0 && num_samples == 0 {
        return None;
    }
    Some(ContainerTrim::ItunSmpb { delay, padding, num_samples })
}

/// Unscaled MP4/M4A gapless trim extracted directly from ISO BMFF atoms before decoding.
#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mp4RawTrim {
    ItunSmpb {
        delay: u64,
        padding: u64,
        num_samples: u64,
    },
    EditList {
        media_time: u64,
        media_timescale: u32,
        segment_duration: u64,
        movie_timescale: u32,
    },
}

#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
impl Mp4RawTrim {
    pub(crate) fn resolve(self, sample_rate: u32) -> Option<ContainerTrim> {
        match self {
            Self::ItunSmpb { delay, padding, num_samples } => {
                Some(ContainerTrim::ItunSmpb { delay, padding, num_samples })
            }
            Self::EditList { media_time, media_timescale, segment_duration, movie_timescale } => {
                if media_timescale == 0 || sample_rate == 0 {
                    return None;
                }
                let delay = scale_ticks(media_time, sample_rate, media_timescale);
                let keep = (segment_duration > 0 && movie_timescale > 0)
                    .then(|| scale_ticks(segment_duration, sample_rate, movie_timescale));
                (delay > 0 || keep.is_some()).then_some(ContainerTrim::EditList { delay, keep })
            }
        }
    }
}

#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
fn scale_ticks(ticks: u64, sample_rate: u32, timescale: u32) -> u64 {
    let ts = u128::from(timescale);
    let num = u128::from(ticks).saturating_mul(u128::from(sample_rate)).saturating_add(ts / 2);
    (num / ts).min(u128::from(u64::MAX)) as u64
}

/// Extracts `iTunSMPB` (preferred) or a single-entry normal-rate `soun` track `elst` edit list
/// from an ISO BMFF (`m4a`/`mp4`) buffer.
#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
pub(crate) fn parse_mp4_raw_trim(bytes: &[u8]) -> Option<Mp4RawTrim> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let moov = find_atom(bytes, b"moov")?;
    let mut movie_timescale = 0u32;
    let mut edit_list: Option<(u64, u32, u64)> = None;

    for (kind, payload) in iter_atoms(moov) {
        if kind == *b"mvhd" {
            movie_timescale = parse_mvhd_or_mdhd_timescale(payload).unwrap_or(0);
        } else if kind == *b"udta"
            && let Some(trim) = find_itunsmpb_in_udta(payload)
        {
            return Some(trim);
        } else if kind == *b"trak"
            && edit_list.is_none()
            && let Some(entry) = parse_sound_trak_elst(payload)
        {
            edit_list = Some(entry);
        }
    }

    let (media_time, media_timescale, segment_duration) = edit_list?;
    Some(Mp4RawTrim::EditList { media_time, media_timescale, segment_duration, movie_timescale })
}

#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
fn iter_atoms(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        if pos.saturating_add(8) > data.len() {
            return None;
        }
        let raw_size = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let kind = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];
        let (size, hdr) = match raw_size {
            0 => (data.len() - pos, 8usize),
            1 => {
                if pos.saturating_add(16) > data.len() {
                    return None;
                }
                let ext = u64::from_be_bytes([
                    data[pos + 8],
                    data[pos + 9],
                    data[pos + 10],
                    data[pos + 11],
                    data[pos + 12],
                    data[pos + 13],
                    data[pos + 14],
                    data[pos + 15],
                ]);
                (usize::try_from(ext).ok()?, 16usize)
            }
            n => (n as usize, 8usize),
        };
        if size < hdr || pos.checked_add(size).is_none_or(|end| end > data.len()) {
            return None;
        }
        let payload = &data[pos + hdr..pos + size];
        pos += size;
        Some((kind, payload))
    })
}

#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
fn find_atom<'a>(data: &'a [u8], target: &[u8; 4]) -> Option<&'a [u8]> {
    iter_atoms(data).find(|(k, _)| k == target).map(|(_, p)| p)
}

#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
fn parse_mvhd_or_mdhd_timescale(payload: &[u8]) -> Option<u32> {
    let version = *payload.first()?;
    let off = match version {
        0 => 12,
        1 => 20,
        _ => return None,
    };
    let slice = payload.get(off..off + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
fn find_itunsmpb_in_udta(udta: &[u8]) -> Option<Mp4RawTrim> {
    let meta = find_atom(udta, b"meta")?;
    // `meta` is an ISO FullBox (4-byte version + flags header before child boxes).
    let meta_children = meta.get(4..)?;
    let ilst = find_atom(meta_children, b"ilst")?;
    for (kind, item) in iter_atoms(ilst) {
        if kind != *b"----" {
            continue;
        }
        let Some(name_box) = find_atom(item, b"name") else {
            continue;
        };
        let Some(name_bytes) = name_box.get(4..) else {
            continue;
        };
        if !name_bytes.eq_ignore_ascii_case(b"iTunSMPB") {
            continue;
        }
        let Some(data_box) = find_atom(item, b"data") else {
            continue;
        };
        let Some(text_bytes) = data_box.get(8..) else {
            continue;
        };
        if let Ok(text) = std::str::from_utf8(text_bytes)
            && let Some(ContainerTrim::ItunSmpb { delay, padding, num_samples }) =
                parse_itunsmpb(text)
        {
            return Some(Mp4RawTrim::ItunSmpb { delay, padding, num_samples });
        }
    }
    None
}

#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
fn parse_sound_trak_elst(trak: &[u8]) -> Option<(u64, u32, u64)> {
    let mdia = find_atom(trak, b"mdia")?;
    let hdlr = find_atom(mdia, b"hdlr")?;
    if hdlr.get(8..12) != Some(b"soun".as_slice()) {
        return None;
    }
    let mdhd = find_atom(mdia, b"mdhd")?;
    let media_timescale = parse_mvhd_or_mdhd_timescale(mdhd)?;
    let edts = find_atom(trak, b"edts")?;
    let elst = find_atom(edts, b"elst")?;
    if elst.len() < 8 {
        return None;
    }
    let version = elst[0];
    let count = u32::from_be_bytes([elst[4], elst[5], elst[6], elst[7]]) as usize;
    let entry_size = match version {
        0 => 12usize,
        1 => 20usize,
        _ => return None,
    };
    let entries = elst.get(8..)?;
    if count == 0 || entries.len() / entry_size < count {
        return None;
    }
    let mut found: Option<(u64, u64)> = None;
    for chunk in entries.chunks_exact(entry_size).take(count) {
        let (seg_dur, media_time, rate_int) = if version == 0 {
            (
                u64::from(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
                i64::from(i32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]])),
                i16::from_be_bytes([chunk[8], chunk[9]]),
            )
        } else {
            (
                u64::from_be_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]),
                i64::from_be_bytes([
                    chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14],
                    chunk[15],
                ]),
                i16::from_be_bytes([chunk[16], chunk[17]]),
            )
        };
        // Skip empty edits (`media_time < 0`); only trim a single normal-rate edit entry.
        if media_time < 0 {
            continue;
        }
        if rate_int != 1 || found.is_some() {
            return None;
        }
        found = Some((media_time as u64, seg_dur));
    }
    let (media_time, seg_dur) = found?;
    Some((media_time, media_timescale, seg_dur))
}

/// Applies `trim` in place to interleaved `samples`, returning `(leading_trimmed, trailing_trimmed)`
/// in frames. Ignores bogus metadata that would discard the entire clip.
#[cfg_attr(not(any(feature = "audio-decode", feature = "ogg-audio", test)), allow(dead_code))]
pub(crate) fn apply_container_trim(
    samples: &mut Vec<f32>,
    channels: usize,
    trim: ContainerTrim,
) -> (u64, u64) {
    if channels == 0 || samples.is_empty() {
        return (0, 0);
    }
    let total_frames = (samples.len() / channels) as u64;
    let (start, end) = match trim {
        ContainerTrim::ItunSmpb { delay, padding, num_samples } => {
            if num_samples > 0 && delay.saturating_add(num_samples) <= total_frames {
                (delay, delay + num_samples)
            } else if delay.saturating_add(padding) < total_frames {
                (delay, total_frames - padding)
            } else {
                return (0, 0);
            }
        }
        ContainerTrim::EditList { delay, keep } => {
            if delay >= total_frames {
                return (0, 0);
            }
            let end = match keep {
                Some(k) if k > 0 => delay.saturating_add(k).min(total_frames),
                _ => total_frames,
            };
            (delay, end)
        }
    };
    if start >= end || end > total_frames {
        return (0, 0);
    }
    let leading = start;
    let trailing = total_frames - end;
    let end_sample = (end as usize) * channels;
    samples.truncate(end_sample);
    if start > 0 {
        let start_sample = (start as usize) * channels;
        drop(samples.drain(..start_sample));
    }
    (leading, trailing)
}
