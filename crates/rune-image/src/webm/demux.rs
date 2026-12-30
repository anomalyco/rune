//! Pure-Rust, zero-copy WebM `V_VP9` + `BlockAdditions` (`BlockAddID == 1`) packet demuxer.
//!
//! Stores byte ranges into the caller's shared buffer, enforces strict element/frame/duration/size
//! caps, supports unknown-size `Segment` and `Cluster` elements, and ignores non-video tracks.
#![forbid(unsafe_code)]

use std::ops::Range;

use super::{WebmError, checked_rgba_bytes_with};
use crate::header::webm_probe::{
    ID_BLOCK, ID_BLOCK_ADD_ID, ID_BLOCK_ADDITIONAL, ID_BLOCK_ADDITIONS, ID_BLOCK_DURATION,
    ID_BLOCK_GROUP, ID_BLOCK_MORE, ID_CLUSTER, ID_SIMPLE_BLOCK, ID_TIMESTAMP,
    MAX_WEBM_DURATION_SECS, MAX_WEBM_FRAMES, WebmHeader, is_level1_id, parse_header,
    read_elem_header, read_uint, read_vint_size,
};
use crate::{ImageLimits, MAX_ALLOC};

/// Maximum encoded WebM payload accepted by the demuxer (64 MiB, matching animated AVIF).
const MAX_ENCODED_BYTES: u64 = MAX_ALLOC / 4;
/// Maximum EBML elements visited across all `Cluster`s (guards against `Void`-flooded inputs).
const MAX_ELEMENT_STEPS: usize = 65_536;
/// Maximum total VP9 packets (including invisible alt-ref packets) accepted.
const MAX_TOTAL_PACKETS: usize = MAX_WEBM_FRAMES * 2;
/// Fallback frame delay in milliseconds when a clip carries no timing metadata (30 fps).
const DEFAULT_DELAY_MS: f64 = 1000.0 / 30.0;

/// One compressed `V_VP9` packet (and optional paired `BlockAddID == 1` alpha packet) referencing
/// byte ranges inside the source WebM slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebmPacket {
    pub(crate) color: Range<usize>,
    pub(crate) alpha: Option<Range<usize>>,
    pub(crate) pts_ticks: i128,
    pub(crate) duration_ticks: Option<u64>,
    pub(crate) visible: bool,
}

/// Demuxed WebM `V_VP9` stream metadata, packet ranges, and per-visible-frame delays (in ms).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DemuxedWebm {
    pub(crate) header: WebmHeader,
    pub(crate) packets: Vec<WebmPacket>,
    pub(crate) visible_delays_ms: Vec<f64>,
}

fn invalid(msg: impl Into<String>) -> WebmError {
    WebmError::InvalidInput(msg.into())
}

/// Demuxes a WebM `V_VP9` container into packet byte ranges and frame delays under `limits`.
///
/// When `first_frame_only` is `true`, stops scanning after the first visible video packet (still
/// keeping any preceding invisible alt-ref packets needed to decode it).
pub(crate) fn demux(
    bytes: &[u8],
    limits: ImageLimits,
    first_frame_only: bool,
) -> Result<DemuxedWebm, WebmError> {
    let max_encoded = limits.max_encoded_bytes().min(MAX_ENCODED_BYTES);
    if (bytes.len() as u64) > max_encoded {
        return Err(WebmError::OverBudget {
            width: 0,
            height: 0,
        });
    }
    let header = parse_header(bytes)?;
    checked_rgba_bytes_with(header.track.width, header.track.height, limits)?;

    if !first_frame_only
        && let Some(dur_ticks) = header.duration_ticks
    {
        let dur_secs = dur_ticks * (header.timestamp_scale_ns as f64) / 1e9;
        if !dur_secs.is_finite() || dur_secs > MAX_WEBM_DURATION_SECS {
            return Err(invalid(format!(
                "WebM duration exceeds {MAX_WEBM_DURATION_SECS:.0}s limit"
            )));
        }
    }

    let seg_end = header.segment_body.end;
    let mut pos = header.segment_body.start;
    let mut steps = 0usize;
    let mut packets = Vec::new();
    let mut visible_count = 0usize;

    while pos < seg_end {
        steps += 1;
        if steps > MAX_ELEMENT_STEPS {
            return Err(invalid("too many EBML elements in Segment"));
        }
        let Some((id, body_start, size)) = read_elem_header(bytes, pos, seg_end) else {
            break;
        };
        if id == ID_CLUSTER {
            let (cluster_limit, unknown_size) = match size {
                Some(n) => (
                    body_start.checked_add(n).map_or(seg_end, |e| e.min(seg_end)),
                    false,
                ),
                None => (seg_end, true),
            };
            let next_pos = parse_cluster(
                bytes,
                body_start,
                cluster_limit,
                unknown_size,
                header.track.track_number,
                header.track.alpha_mode,
                first_frame_only,
                &mut packets,
                &mut visible_count,
                &mut steps,
            )?;
            if first_frame_only && visible_count >= 1 {
                break;
            }
            pos = if unknown_size { next_pos } else { cluster_limit };
            continue;
        }
        let Some(n) = size else {
            return Err(invalid("unexpected unknown-size element in Segment"));
        };
        let Some(end) = body_start.checked_add(n) else {
            break;
        };
        if end > seg_end {
            break;
        }
        pos = end;
    }

    if packets.is_empty() || visible_count == 0 {
        return Err(invalid("WebM clip contains no video frames"));
    }

    let visible_delays_ms = compute_visible_delays_ms(&header, &packets, first_frame_only)?;
    Ok(DemuxedWebm {
        header,
        packets,
        visible_delays_ms,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_cluster(
    bytes: &[u8],
    start: usize,
    limit: usize,
    unknown_size: bool,
    track_number: u64,
    alpha_mode: bool,
    first_frame_only: bool,
    packets: &mut Vec<WebmPacket>,
    visible_count: &mut usize,
    steps: &mut usize,
) -> Result<usize, WebmError> {
    let mut pos = start;
    let mut cluster_ts = 0u64;

    while pos < limit {
        *steps += 1;
        if *steps > MAX_ELEMENT_STEPS {
            return Err(invalid("too many EBML elements in Cluster"));
        }
        let Some((id, body_start, size)) = read_elem_header(bytes, pos, limit) else {
            // Truncated trailing bytes inside a cluster: keep already-parsed frames.
            return Ok(limit);
        };
        if unknown_size && is_level1_id(id) {
            return Ok(pos);
        }
        let Some(n) = size else {
            return Err(invalid("unexpected unknown-size element inside Cluster"));
        };
        let Some(end) = body_start.checked_add(n).filter(|&e| e <= limit) else {
            // Truncated trailing block: stop cleanly and keep earlier complete packets.
            return Ok(limit);
        };
        match id {
            ID_TIMESTAMP => {
                cluster_ts = read_uint(&bytes[body_start..end])
                    .ok_or_else(|| invalid("invalid Cluster Timestamp"))?;
            }
            ID_SIMPLE_BLOCK => {
                if let Some(pkt) =
                    parse_block_payload(bytes, body_start..end, cluster_ts, track_number, None, None)?
                {
                    push_packet(pkt, packets, visible_count)?;
                    if first_frame_only && *visible_count >= 1 {
                        return Ok(end);
                    }
                }
            }
            ID_BLOCK_GROUP => {
                if let Some(pkt) = parse_block_group(
                    bytes,
                    body_start..end,
                    cluster_ts,
                    track_number,
                    alpha_mode,
                    steps,
                )? {
                    push_packet(pkt, packets, visible_count)?;
                    if first_frame_only && *visible_count >= 1 {
                        return Ok(end);
                    }
                }
            }
            _ => {}
        }
        pos = end;
    }
    Ok(pos)
}

fn push_packet(
    pkt: WebmPacket,
    packets: &mut Vec<WebmPacket>,
    visible_count: &mut usize,
) -> Result<(), WebmError> {
    if pkt.visible {
        if *visible_count >= MAX_WEBM_FRAMES {
            return Err(invalid(format!(
                "WebM clip exceeds {MAX_WEBM_FRAMES} frame limit"
            )));
        }
        *visible_count += 1;
    }
    if packets.len() >= MAX_TOTAL_PACKETS {
        return Err(invalid(format!(
            "WebM clip exceeds {MAX_TOTAL_PACKETS} packet limit"
        )));
    }
    packets.push(pkt);
    Ok(())
}

fn parse_block_group(
    bytes: &[u8],
    range: Range<usize>,
    cluster_ts: u64,
    track_number: u64,
    alpha_mode: bool,
    steps: &mut usize,
) -> Result<Option<WebmPacket>, WebmError> {
    let mut pos = range.start;
    let mut block_range: Option<Range<usize>> = None;
    let mut duration_ticks: Option<u64> = None;
    let mut alpha_range: Option<Range<usize>> = None;

    while pos < range.end {
        *steps += 1;
        if *steps > MAX_ELEMENT_STEPS {
            return Err(invalid("too many EBML elements in BlockGroup"));
        }
        let (id, body_start, Some(n)) = read_elem_header(bytes, pos, range.end)
            .ok_or_else(|| invalid("malformed BlockGroup"))?
        else {
            return Err(invalid("unknown-size element in BlockGroup"));
        };
        let end = body_start
            .checked_add(n)
            .filter(|&e| e <= range.end)
            .ok_or_else(|| invalid("truncated BlockGroup element"))?;
        match id {
            ID_BLOCK => block_range = Some(body_start..end),
            ID_BLOCK_DURATION => duration_ticks = read_uint(&bytes[body_start..end]),
            ID_BLOCK_ADDITIONS if alpha_mode && alpha_range.is_none() => {
                alpha_range = parse_block_additions(bytes, body_start..end, steps)?;
            }
            _ => {}
        }
        pos = end;
    }

    let Some(block_range) = block_range else {
        return Ok(None);
    };
    parse_block_payload(
        bytes,
        block_range,
        cluster_ts,
        track_number,
        duration_ticks,
        alpha_range,
    )
}

fn parse_block_additions(
    bytes: &[u8],
    range: Range<usize>,
    steps: &mut usize,
) -> Result<Option<Range<usize>>, WebmError> {
    let mut pos = range.start;
    while pos < range.end {
        *steps += 1;
        if *steps > MAX_ELEMENT_STEPS {
            return Err(invalid("too many EBML elements in BlockAdditions"));
        }
        let (id, body_start, Some(n)) = read_elem_header(bytes, pos, range.end)
            .ok_or_else(|| invalid("malformed BlockAdditions"))?
        else {
            return Err(invalid("unknown-size element in BlockAdditions"));
        };
        let end = body_start
            .checked_add(n)
            .filter(|&e| e <= range.end)
            .ok_or_else(|| invalid("truncated BlockAdditions element"))?;
        if id == ID_BLOCK_MORE
            && let Some(alpha) = parse_block_more(bytes, body_start..end, steps)?
        {
            return Ok(Some(alpha));
        }
        pos = end;
    }
    Ok(None)
}

fn parse_block_more(
    bytes: &[u8],
    range: Range<usize>,
    steps: &mut usize,
) -> Result<Option<Range<usize>>, WebmError> {
    let mut pos = range.start;
    // Matroska/WebM default for BlockAddID is 1 (the VP9 alpha channel side-data ID).
    let mut add_id = 1u64;
    let mut data: Option<Range<usize>> = None;
    while pos < range.end {
        *steps += 1;
        if *steps > MAX_ELEMENT_STEPS {
            return Err(invalid("too many EBML elements in BlockMore"));
        }
        let (id, body_start, Some(n)) = read_elem_header(bytes, pos, range.end)
            .ok_or_else(|| invalid("malformed BlockMore"))?
        else {
            return Err(invalid("unknown-size element in BlockMore"));
        };
        let end = body_start
            .checked_add(n)
            .filter(|&e| e <= range.end)
            .ok_or_else(|| invalid("truncated BlockMore element"))?;
        match id {
            ID_BLOCK_ADD_ID => {
                add_id = read_uint(&bytes[body_start..end])
                    .ok_or_else(|| invalid("invalid BlockAddID"))?;
            }
            ID_BLOCK_ADDITIONAL => data = Some(body_start..end),
            _ => {}
        }
        pos = end;
    }
    if add_id == 1 {
        Ok(data.filter(|r| !r.is_empty()))
    } else {
        Ok(None)
    }
}

fn parse_block_payload(
    bytes: &[u8],
    range: Range<usize>,
    cluster_ts: u64,
    target_track: u64,
    duration_ticks: Option<u64>,
    alpha: Option<Range<usize>>,
) -> Result<Option<WebmPacket>, WebmError> {
    let sub = &bytes[range.start..range.end];
    let (Some(track), after_track) =
        read_vint_size(sub, 0).ok_or_else(|| invalid("truncated Block track number"))?
    else {
        return Err(invalid("invalid Block track number"));
    };
    if track != target_track {
        return Ok(None);
    }
    let hdr_end = after_track
        .checked_add(3)
        .filter(|&e| e <= sub.len())
        .ok_or_else(|| invalid("truncated Block header"))?;
    let rel_ts = i16::from_be_bytes([sub[after_track], sub[after_track + 1]]);
    let flags = sub[after_track + 2];
    if (flags & 0x06) != 0 {
        return Err(invalid("laced WebM video blocks are unsupported"));
    }
    let payload_start = range.start + hdr_end;
    if payload_start >= range.end {
        return Err(invalid("empty WebM video Block"));
    }
    let color = payload_start..range.end;
    let pts_ticks = i128::from(cluster_ts) + i128::from(rel_ts);
    let visible = (flags & 0x08) == 0 && vp9_packet_has_visible_frame(&bytes[color.clone()]);
    Ok(Some(WebmPacket {
        color,
        alpha,
        pts_ticks,
        duration_ticks,
        visible,
    }))
}

/// Returns `true` if a single VP9 packet (either one frame or a VP9 Annex B superframe) contains at
/// least one displayable frame (`show_existing_frame == 1` or `show_frame == 1`). Unrecognized
/// headers return `true` so `libvpx` surfaces the authoritative decode error.
pub(crate) fn vp9_packet_has_visible_frame(data: &[u8]) -> bool {
    let Some(&marker) = data.last() else {
        return false;
    };
    if (marker & 0xE0) == 0xC0 {
        let count = usize::from(marker & 0x07) + 1;
        let mag = usize::from((marker >> 3) & 0x03) + 1;
        let index_sz = 2 + mag * count;
        if data.len() >= index_sz && data[data.len() - index_sz] == marker {
            let body_len = data.len() - index_sz;
            let idx = &data[body_len + 1..data.len() - 1];
            let mut offset = 0usize;
            let mut any_visible = false;
            let mut valid = true;
            for i in 0..count {
                let mut sz = 0usize;
                for b in 0..mag {
                    sz |= usize::from(idx[i * mag + b]) << (8 * b);
                }
                let Some(end) = offset.checked_add(sz).filter(|&e| e <= body_len) else {
                    valid = false;
                    break;
                };
                if vp9_single_frame_visible(&data[offset..end]) {
                    any_visible = true;
                }
                offset = end;
            }
            if valid && offset == body_len {
                return any_visible;
            }
        }
    }
    vp9_single_frame_visible(data)
}

fn vp9_single_frame_visible(data: &[u8]) -> bool {
    let Some(&b0) = data.first() else {
        return false;
    };
    // VP9 frame_marker must be 0b10 (top 2 bits).
    if (b0 >> 6) != 0b10 {
        return true;
    }
    let profile_low = (b0 >> 5) & 1;
    let profile_high = (b0 >> 4) & 1;
    let profile = (profile_high << 1) | profile_low;
    // MSB-first bit offset after frame_marker (2), profile (2), and profile-3 reserved_zero (1).
    let bit = if profile == 3 { 5 } else { 4 };
    let show_existing = (b0 >> (7 - bit)) & 1;
    if show_existing == 1 {
        return true;
    }
    // Skip frame_type (1 bit), read show_frame (1 bit).
    let show_frame = (b0 >> (7 - (bit + 2))) & 1;
    show_frame == 1
}

fn compute_visible_delays_ms(
    header: &WebmHeader,
    packets: &[WebmPacket],
    first_frame_only: bool,
) -> Result<Vec<f64>, WebmError> {
    let ticks_to_ms = (header.timestamp_scale_ns as f64) / 1e6;
    let default_ms = header
        .track
        .default_duration_ns
        .map(|ns| (ns as f64) / 1e6)
        .filter(|&ms| ms.is_finite() && ms > 0.0);

    let visible: Vec<&WebmPacket> = packets.iter().filter(|p| p.visible).collect();
    let mut delays = Vec::with_capacity(visible.len());
    let mut total_ms = 0.0f64;

    for (i, pkt) in visible.iter().enumerate() {
        let next_delta = visible.get(i + 1).and_then(|next| {
            let diff = next.pts_ticks.saturating_sub(pkt.pts_ticks);
            (diff > 0).then_some((diff as f64) * ticks_to_ms)
        });
        let block_dur = pkt
            .duration_ticks
            .filter(|&d| d > 0)
            .map(|d| (d as f64) * ticks_to_ms);
        let seg_tail = (i + 1 == visible.len())
            .then_some(header.duration_ticks)
            .flatten()
            .and_then(|dur| {
                let rem = dur - (pkt.pts_ticks as f64);
                (rem.is_finite() && rem > 0.0).then_some(rem * ticks_to_ms)
            });
        let prev = delays.last().copied();
        let delay = next_delta
            .or(block_dur)
            .or(default_ms)
            .or(seg_tail)
            .or(prev)
            .filter(|&ms| ms.is_finite() && ms > 0.0)
            .unwrap_or(DEFAULT_DELAY_MS);
        total_ms += delay;
        if !first_frame_only
            && (!total_ms.is_finite() || total_ms > MAX_WEBM_DURATION_SECS * 1000.0)
        {
            return Err(invalid(format!(
                "WebM duration exceeds {MAX_WEBM_DURATION_SECS:.0}s limit"
            )));
        }
        delays.push(delay);
    }
    Ok(delays)
}
