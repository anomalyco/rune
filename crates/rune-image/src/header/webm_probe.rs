//! Bounded, zero-allocation EBML/WebM container sniffing and header probing (`V_VP9`).
//!
//! Compiles on native targets under `feature = "runtime"` independently of the opt-in `webm`
//! decoder feature so `probe_raster` and `probe_raster_with_format` validate WebM headers without
//! loading `libvpx` or decoding pixels, while browser `wasm32` omits this module completely.
#![forbid(unsafe_code)]

use std::ops::Range;

use crate::{ImageLimits, WebmError};

/// Maximum EBML header element payload scanned by [`is_webm`] and [`parse_header`].
pub(crate) const MAX_EBML_HEADER_BYTES: usize = 4 * 1024;
/// Maximum prefix scanned while locating `Info` and `Tracks` before the first `Cluster`.
pub(crate) const MAX_PROBE_SCAN_BYTES: usize = 256 * 1024;
/// Maximum EBML elements walked during header probing.
const MAX_HEADER_ELEMENTS: usize = 4_096;
/// Maximum `TrackEntry` elements inspected inside `Tracks`.
const MAX_TRACK_ENTRIES: usize = 64;
/// Maximum visible/encoded video packets accepted in a decoded WebM sequence.
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const MAX_WEBM_FRAMES: usize = 3_600;
/// Maximum single-play duration (in seconds) accepted in a decoded WebM sequence.
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const MAX_WEBM_DURATION_SECS: f64 = 300.0;
/// Default Matroska/WebM `TimestampScale` (1 ms per tick, in nanoseconds).
const DEFAULT_TIMESTAMP_SCALE_NS: u64 = 1_000_000;

// EBML / Matroska / WebM element IDs (with VINT marker bit retained).
pub(crate) const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOC_TYPE: u32 = 0x4282;
pub(crate) const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
pub(crate) const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const ID_DURATION: u32 = 0x4489;
pub(crate) const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_FLAG_ENABLED: u32 = 0xB9;
const ID_CODEC_ID: u32 = 0x86;
const ID_DEFAULT_DURATION: u32 = 0x23_E383;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_ALPHA_MODE: u32 = 0x53C0;
const ID_COLOUR: u32 = 0x55B0;
const ID_MATRIX_COEFFICIENTS: u32 = 0x55B1;
const ID_RANGE: u32 = 0x55B9;
const ID_PRIMARIES: u32 = 0x55BB;
pub(crate) const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_TAGS: u32 = 0x1254_C367;
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_ATTACHMENTS: u32 = 0x1941_A469;

#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_TIMESTAMP: u32 = 0xE7;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_SIMPLE_BLOCK: u32 = 0xA3;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_BLOCK_GROUP: u32 = 0xA0;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_BLOCK: u32 = 0xA1;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_BLOCK_DURATION: u32 = 0x9B;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_BLOCK_ADDITIONS: u32 = 0x75A1;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_BLOCK_MORE: u32 = 0xA6;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_BLOCK_ADD_ID: u32 = 0xEE;
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) const ID_BLOCK_ADDITIONAL: u32 = 0xA5;

/// Validated `V_VP9` video track metadata from a WebM `Tracks` element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) struct WebmTrackInfo {
    pub(crate) track_number: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) alpha_mode: bool,
    pub(crate) default_duration_ns: Option<u64>,
    pub(crate) matrix_coefficients: Option<u8>,
    pub(crate) full_range: Option<bool>,
    pub(crate) primaries: Option<u8>,
}

/// Parsed WebM `Segment` header metadata and byte range of the `Segment` payload.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) struct WebmHeader {
    pub(crate) segment_body: Range<usize>,
    pub(crate) timestamp_scale_ns: u64,
    pub(crate) duration_ticks: Option<f64>,
    pub(crate) track: WebmTrackInfo,
}

/// One parsed EBML element header: `(id, body_start, size)` where `size == None` denotes an
/// unknown/indefinite EBML size (all data bits set to 1).
pub(crate) type ElemHeader = (u32, usize, Option<usize>);

/// Returns `true` when `id` is a Matroska/WebM level-1 `Segment` child element, used to terminate
/// unknown-size `Cluster` elements cleanly.
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
#[inline]
pub(crate) fn is_level1_id(id: u32) -> bool {
    matches!(
        id,
        ID_SEEK_HEAD
            | ID_INFO
            | ID_TRACKS
            | ID_CLUSTER
            | ID_CUES
            | ID_TAGS
            | ID_CHAPTERS
            | ID_ATTACHMENTS
    )
}

/// Reads a 1..=4-byte EBML element ID (retaining the leading VINT marker bit).
pub(crate) fn read_vint_id(bytes: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *bytes.get(pos)?;
    let zeros = first.leading_zeros() as usize;
    if zeros >= 4 {
        return None;
    }
    let len = zeros + 1;
    let end = pos.checked_add(len)?;
    let slice = bytes.get(pos..end)?;
    let mut val = 0u32;
    for &b in slice {
        val = (val << 8) | u32::from(b);
    }
    // Reject reserved all-ones IDs.
    let mask = (1u32 << (7 * len)) - 1;
    if (val & mask) == mask {
        return None;
    }
    Some((val, end))
}

/// Reads a 1..=8-byte EBML VINT data value with the marker bit stripped. Returns `None` for the
/// inner value when all data bits are 1 (unknown/indefinite size).
pub(crate) fn read_vint_size(bytes: &[u8], pos: usize) -> Option<(Option<u64>, usize)> {
    let first = *bytes.get(pos)?;
    if first == 0 {
        return None;
    }
    let zeros = first.leading_zeros() as usize;
    let len = zeros + 1;
    let end = pos.checked_add(len)?;
    let slice = bytes.get(pos..end)?;
    let marker_mask = 0xFFu8.checked_shr(len as u32).unwrap_or(0);
    let mut val = u64::from(first & marker_mask);
    for &b in &slice[1..] {
        val = (val << 8) | u64::from(b);
    }
    let unknown = (1u64 << (7 * len)) - 1;
    let size = if val == unknown { None } else { Some(val) };
    Some((size, end))
}

/// Reads an EBML element header starting at `pos` within `limit`.
pub(crate) fn read_elem_header(bytes: &[u8], pos: usize, limit: usize) -> Option<ElemHeader> {
    if pos >= limit || limit > bytes.len() {
        return None;
    }
    let sub = &bytes[..limit];
    let (id, after_id) = read_vint_id(sub, pos)?;
    let (raw_size, body_start) = read_vint_size(sub, after_id)?;
    let size = match raw_size {
        Some(n) => Some(usize::try_from(n).ok()?),
        None => None,
    };
    Some((id, body_start, size))
}

/// Reads an unsigned big-endian EBML integer (0..=8 bytes; empty encodes 0).
pub(crate) fn read_uint(payload: &[u8]) -> Option<u64> {
    if payload.len() > 8 {
        return None;
    }
    let mut val = 0u64;
    for &b in payload {
        val = (val << 8) | u64::from(b);
    }
    Some(val)
}

/// Reads an IEEE-754 big-endian EBML float (0, 4, or 8 bytes).
fn read_float(payload: &[u8]) -> Option<f64> {
    match payload.len() {
        0 => Some(0.0),
        4 => Some(f64::from(f32::from_be_bytes(payload.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(payload.try_into().ok()?)),
        _ => None,
    }
}

/// Trims trailing NUL padding from an EBML ASCII string payload.
fn trim_ascii(mut payload: &[u8]) -> &[u8] {
    while let Some((&0, rest)) = payload.split_last() {
        payload = rest;
    }
    payload
}

/// Parses the leading EBML header and returns the byte offset immediately after it when
/// `DocType` is `"webm"`.
fn match_webm_ebml_header(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return None;
    }
    let (id, body_start, Some(size)) = read_elem_header(bytes, 0, bytes.len())? else {
        return None;
    };
    if id != ID_EBML || size > MAX_EBML_HEADER_BYTES {
        return None;
    }
    let end = body_start.checked_add(size)?;
    if end > bytes.len() {
        return None;
    }
    let mut pos = body_start;
    let mut steps = 0usize;
    while pos < end {
        steps += 1;
        if steps > 64 {
            return None;
        }
        let (cid, cstart, Some(csize)) = read_elem_header(bytes, pos, end)? else {
            return None;
        };
        let cend = cstart.checked_add(csize)?;
        if cend > end {
            return None;
        }
        if cid == ID_DOC_TYPE {
            return (trim_ascii(&bytes[cstart..cend]) == b"webm").then_some(end);
        }
        pos = cend;
    }
    None
}

/// Returns `true` when `bytes` begins with a valid, bounded EBML header whose `DocType` is
/// `"webm"`. Plain Matroska (`"matroska"`) containers return `false`.
#[inline]
pub(crate) fn is_webm(bytes: &[u8]) -> bool {
    match_webm_ebml_header(bytes).is_some()
}

fn invalid(msg: impl Into<String>) -> WebmError {
    WebmError::InvalidInput(msg.into())
}

/// Parses the WebM EBML header, `Segment`, `Info`, and `Tracks` (stopping at the first `Cluster`)
/// without reading compressed video frames.
pub(crate) fn parse_header(bytes: &[u8]) -> Result<WebmHeader, WebmError> {
    let mut pos = match_webm_ebml_header(bytes).ok_or_else(|| invalid("not a WebM container"))?;
    let scan_limit = bytes.len().min(MAX_PROBE_SCAN_BYTES);
    let mut steps = 0usize;

    // Skip any top-level Void/CRC elements between the EBML header and Segment.
    let segment_body = loop {
        steps += 1;
        if steps > MAX_HEADER_ELEMENTS {
            return Err(invalid("too many EBML header elements"));
        }
        let (id, body_start, size) = read_elem_header(bytes, pos, scan_limit)
            .ok_or_else(|| invalid("missing or truncated WebM Segment"))?;
        if id == ID_SEGMENT {
            let end = match size {
                Some(n) => body_start.checked_add(n).map_or(bytes.len(), |e| e.min(bytes.len())),
                None => bytes.len(),
            };
            break body_start..end;
        }
        let Some(n) = size else {
            return Err(invalid("unexpected unknown-size element before Segment"));
        };
        pos = body_start
            .checked_add(n)
            .filter(|&e| e <= scan_limit)
            .ok_or_else(|| invalid("truncated element before Segment"))?;
    };

    let header_limit = segment_body.end.min(MAX_PROBE_SCAN_BYTES);
    let mut cur = segment_body.start;
    let mut timestamp_scale_ns = DEFAULT_TIMESTAMP_SCALE_NS;
    let mut duration_ticks = None;
    let mut track: Option<WebmTrackInfo> = None;
    let mut seen_info = false;
    let mut seen_tracks = false;
    let mut other_video_codec: Option<String> = None;

    while cur < header_limit {
        steps += 1;
        if steps > MAX_HEADER_ELEMENTS {
            return Err(invalid("too many EBML elements before first Cluster"));
        }
        let Some((id, body_start, size)) = read_elem_header(bytes, cur, header_limit) else {
            if seen_tracks {
                break;
            }
            return Err(invalid("truncated WebM Segment header"));
        };
        if id == ID_CLUSTER {
            break;
        }
        let Some(n) = size else {
            return Err(invalid("unexpected unknown-size header element in Segment"));
        };
        let Some(end) = body_start.checked_add(n) else {
            return Err(invalid("EBML element size overflow"));
        };
        if end > segment_body.end {
            return Err(invalid("truncated WebM header element"));
        }
        if end > header_limit {
            if seen_tracks {
                break;
            }
            return Err(invalid("WebM header exceeds probe scan limit"));
        }
        match id {
            ID_INFO if !seen_info => {
                seen_info = true;
                parse_info(
                    &bytes[body_start..end],
                    &mut timestamp_scale_ns,
                    &mut duration_ticks,
                    &mut steps,
                )?;
            }
            ID_TRACKS if !seen_tracks => {
                seen_tracks = true;
                track = parse_tracks(&bytes[body_start..end], &mut other_video_codec, &mut steps)?;
            }
            _ => {}
        }
        cur = end;
        if seen_info && seen_tracks {
            break;
        }
    }

    let Some(track) = track else {
        return Err(match other_video_codec {
            Some(codec) => invalid(format!(
                "WebM video codec `{codec}` is unsupported (only V_VP9 is supported)"
            )),
            None => invalid("WebM contains no enabled V_VP9 video track"),
        });
    };

    Ok(WebmHeader {
        segment_body,
        timestamp_scale_ns,
        duration_ticks,
        track,
    })
}

/// Validates a WebM container's declared `V_VP9` video dimensions against `limits`.
pub(crate) fn dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), WebmError> {
    let header = parse_header(bytes)?;
    let (w, h) = (header.track.width, header.track.height);
    if w == 0 || h == 0 {
        return Err(invalid("WebM video track has zero dimension"));
    }
    if w > limits.max_side() || h > limits.max_side() || !limits.fits(w, h, 4) {
        return Err(WebmError::OverBudget { width: w, height: h });
    }
    Ok((w, h))
}

fn parse_info(
    buf: &[u8],
    timestamp_scale_ns: &mut u64,
    duration_ticks: &mut Option<f64>,
    steps: &mut usize,
) -> Result<(), WebmError> {
    let mut pos = 0usize;
    while pos < buf.len() {
        *steps += 1;
        if *steps > MAX_HEADER_ELEMENTS {
            return Err(invalid("too many EBML elements in Info"));
        }
        let (id, start, Some(size)) =
            read_elem_header(buf, pos, buf.len()).ok_or_else(|| invalid("malformed Info"))?
        else {
            return Err(invalid("unknown-size element in Info"));
        };
        let end = start
            .checked_add(size)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| invalid("truncated Info element"))?;
        let payload = &buf[start..end];
        match id {
            ID_TIMESTAMP_SCALE => {
                let scale = read_uint(payload).ok_or_else(|| invalid("invalid TimestampScale"))?;
                if scale == 0 {
                    return Err(invalid("TimestampScale must be non-zero"));
                }
                *timestamp_scale_ns = scale;
            }
            ID_DURATION => {
                if let Some(d) = read_float(payload).filter(|d| d.is_finite() && *d >= 0.0) {
                    *duration_ticks = Some(d);
                }
            }
            _ => {}
        }
        pos = end;
    }
    Ok(())
}

fn parse_tracks(
    buf: &[u8],
    other_video_codec: &mut Option<String>,
    steps: &mut usize,
) -> Result<Option<WebmTrackInfo>, WebmError> {
    let mut pos = 0usize;
    let mut entries = 0usize;
    while pos < buf.len() {
        *steps += 1;
        if *steps > MAX_HEADER_ELEMENTS {
            return Err(invalid("too many EBML elements in Tracks"));
        }
        let (id, start, Some(size)) =
            read_elem_header(buf, pos, buf.len()).ok_or_else(|| invalid("malformed Tracks"))?
        else {
            return Err(invalid("unknown-size element in Tracks"));
        };
        let end = start
            .checked_add(size)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| invalid("truncated Tracks element"))?;
        if id == ID_TRACK_ENTRY {
            entries += 1;
            if entries > MAX_TRACK_ENTRIES {
                return Err(invalid("too many TrackEntry elements"));
            }
            if let Some(info) = parse_track_entry(&buf[start..end], other_video_codec, steps)? {
                return Ok(Some(info));
            }
        }
        pos = end;
    }
    Ok(None)
}

fn parse_track_entry(
    buf: &[u8],
    other_video_codec: &mut Option<String>,
    steps: &mut usize,
) -> Result<Option<WebmTrackInfo>, WebmError> {
    let mut pos = 0usize;
    let mut track_number = 0u64;
    let mut track_type = 0u64;
    let mut enabled = true;
    let mut codec_id: &[u8] = b"";
    let mut default_duration_ns = None;
    let mut video: Option<(u32, u32, bool, Option<u8>, Option<bool>, Option<u8>)> = None;

    while pos < buf.len() {
        *steps += 1;
        if *steps > MAX_HEADER_ELEMENTS {
            return Err(invalid("too many EBML elements in TrackEntry"));
        }
        let (id, start, Some(size)) =
            read_elem_header(buf, pos, buf.len()).ok_or_else(|| invalid("malformed TrackEntry"))?
        else {
            return Err(invalid("unknown-size element in TrackEntry"));
        };
        let end = start
            .checked_add(size)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| invalid("truncated TrackEntry element"))?;
        let payload = &buf[start..end];
        match id {
            ID_TRACK_NUMBER => {
                track_number = read_uint(payload).ok_or_else(|| invalid("invalid TrackNumber"))?;
            }
            ID_TRACK_TYPE => {
                track_type = read_uint(payload).ok_or_else(|| invalid("invalid TrackType"))?;
            }
            ID_FLAG_ENABLED => {
                enabled = read_uint(payload).ok_or_else(|| invalid("invalid FlagEnabled"))? != 0;
            }
            ID_CODEC_ID => codec_id = trim_ascii(payload),
            ID_DEFAULT_DURATION => {
                default_duration_ns = read_uint(payload).filter(|&d| d > 0);
            }
            ID_VIDEO => {
                video = Some(parse_video(payload, steps)?);
            }
            _ => {}
        }
        pos = end;
    }

    // TrackType 1 is video; audio and subtitle tracks are ignored.
    if !enabled || track_type != 1 {
        return Ok(None);
    }
    if codec_id != b"V_VP9" {
        if other_video_codec.is_none() && !codec_id.is_empty() {
            let trimmed = &codec_id[..codec_id.len().min(32)];
            *other_video_codec = Some(String::from_utf8_lossy(trimmed).into_owned());
        }
        return Ok(None);
    }
    if track_number == 0 {
        return Err(invalid("WebM video track has TrackNumber 0"));
    }
    let Some((width, height, alpha_mode, matrix_coefficients, full_range, primaries)) = video
    else {
        return Err(invalid("WebM V_VP9 track is missing Video element"));
    };
    Ok(Some(WebmTrackInfo {
        track_number,
        width,
        height,
        alpha_mode,
        default_duration_ns,
        matrix_coefficients,
        full_range,
        primaries,
    }))
}

#[allow(clippy::type_complexity)]
fn parse_video(
    buf: &[u8],
    steps: &mut usize,
) -> Result<(u32, u32, bool, Option<u8>, Option<bool>, Option<u8>), WebmError> {
    let mut pos = 0usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut alpha_mode = false;
    let mut matrix = None;
    let mut full_range = None;
    let mut primaries = None;

    while pos < buf.len() {
        *steps += 1;
        if *steps > MAX_HEADER_ELEMENTS {
            return Err(invalid("too many EBML elements in Video"));
        }
        let (id, start, Some(size)) =
            read_elem_header(buf, pos, buf.len()).ok_or_else(|| invalid("malformed Video"))?
        else {
            return Err(invalid("unknown-size element in Video"));
        };
        let end = start
            .checked_add(size)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| invalid("truncated Video element"))?;
        let payload = &buf[start..end];
        match id {
            ID_PIXEL_WIDTH => {
                let raw = read_uint(payload).ok_or_else(|| invalid("invalid PixelWidth"))?;
                width = u32::try_from(raw).map_err(|_| invalid("PixelWidth overflow"))?;
            }
            ID_PIXEL_HEIGHT => {
                let raw = read_uint(payload).ok_or_else(|| invalid("invalid PixelHeight"))?;
                height = u32::try_from(raw).map_err(|_| invalid("PixelHeight overflow"))?;
            }
            ID_ALPHA_MODE => {
                alpha_mode = read_uint(payload).ok_or_else(|| invalid("invalid AlphaMode"))? == 1;
            }
            ID_COLOUR => {
                parse_colour(payload, &mut matrix, &mut full_range, &mut primaries, steps)?;
            }
            _ => {}
        }
        pos = end;
    }
    Ok((width, height, alpha_mode, matrix, full_range, primaries))
}

fn parse_colour(
    buf: &[u8],
    matrix: &mut Option<u8>,
    full_range: &mut Option<bool>,
    primaries: &mut Option<u8>,
    steps: &mut usize,
) -> Result<(), WebmError> {
    let mut pos = 0usize;
    while pos < buf.len() {
        *steps += 1;
        if *steps > MAX_HEADER_ELEMENTS {
            return Err(invalid("too many EBML elements in Colour"));
        }
        let (id, start, Some(size)) =
            read_elem_header(buf, pos, buf.len()).ok_or_else(|| invalid("malformed Colour"))?
        else {
            return Err(invalid("unknown-size element in Colour"));
        };
        let end = start
            .checked_add(size)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| invalid("truncated Colour element"))?;
        let payload = &buf[start..end];
        match id {
            ID_MATRIX_COEFFICIENTS => {
                *matrix = read_uint(payload).and_then(|v| u8::try_from(v).ok());
            }
            ID_RANGE => {
                *full_range = match read_uint(payload) {
                    Some(1) => Some(false),
                    Some(2) => Some(true),
                    _ => None,
                };
            }
            ID_PRIMARIES => {
                *primaries = read_uint(payload).and_then(|v| u8::try_from(v).ok());
            }
            _ => {}
        }
        pos = end;
    }
    Ok(())
}
