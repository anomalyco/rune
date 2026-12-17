//! Minimal read-only EBML / Matroska / WebM audio demuxer.
//!
//! Parses the EBML header, `Segment`, `Info` (`TimestampScale`, `Duration`), `Tracks`
//! (`TrackEntry` where `TrackType == 2` with `TrackNumber`, `CodecID`, `CodecPrivate`,
//! `CodecDelay`, `SeekPreRoll`, `DefaultDuration`, and `Audio` `SamplingFrequency`/`Channels`/
//! `BitDepth`), and `Cluster` (`SimpleBlock` plus `BlockGroup`/`Block` with `BlockDuration` and
//! `DiscardPadding`). Supports none, Xiph, fixed-size, and EBML lacing with zero-copy frame
//! slices, unknown-size `Segment`/`Cluster` VINTs, and nesting capped at [`MAX_EBML_DEPTH`].

#[cfg(test)]
mod tests;
mod wire;

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{AudioError, DecodeLimits, try_reserve_exact};

pub use crate::container::decode_pcm_packet;

use self::wire::{
    ID_BLOCK_GROUP, ID_CLUSTER, ID_CLUSTER_TIMESTAMP, ID_CRC32, ID_INFO, ID_SEGMENT,
    ID_SIMPLE_BLOCK, ID_TRACKS, ID_VOID, checked_slice_end, enter_depth, is_level0_id,
    is_segment_child_id, parse_block_group, parse_ebml_header, parse_info, parse_tracks,
    read_ebml_sizes, read_element_header, read_element_id, read_uint, read_vint_size,
    read_vint_u64, read_xiph_sizes,
};

/// Four-byte EBML header magic (`0x1A 0x45 0xDF 0xA3`).
pub const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
/// Maximum allowed EBML master-element nesting depth.
pub const MAX_EBML_DEPTH: usize = 16;
/// Maximum number of audio tracks recorded from a `Tracks` element.
pub const MAX_EBML_TRACKS: usize = 64;
/// Maximum number of frames permitted in a single laced block (`u8::MAX + 1`).
pub const MAX_EBML_LACED_FRAMES: usize = 256;
/// Default Matroska `TimestampScale` in nanoseconds (1 ms).
pub const DEFAULT_TIMESTAMP_SCALE: u64 = 1_000_000;

/// Audio codec recognized from a Matroska/WebM `TrackEntry.CodecID`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EbmlCodec {
    /// Opus (`A_OPUS`).
    Opus,
    /// Vorbis (`A_VORBIS`).
    Vorbis,
    /// Native FLAC (`A_FLAC`).
    Flac,
    /// Signed little-endian integer PCM (`A_PCM/INT/LIT`).
    PcmIntLit,
    /// IEEE 754 floating-point PCM (`A_PCM/FLOAT/IEEE`).
    PcmFloatIeee,
    /// Any other codec identifier.
    Unknown,
}

impl EbmlCodec {
    /// Maps a Matroska `CodecID` string to an [`EbmlCodec`].
    #[inline]
    pub fn from_id(id: &str) -> Self {
        match id {
            "A_OPUS" => Self::Opus,
            "A_VORBIS" => Self::Vorbis,
            "A_FLAC" => Self::Flac,
            "A_PCM/INT/LIT" => Self::PcmIntLit,
            "A_PCM/FLOAT/IEEE" => Self::PcmFloatIeee,
            _ => Self::Unknown,
        }
    }
}

/// Parsed metadata for an audio `TrackEntry` (`TrackType == 2`), borrowing strings and
/// `CodecPrivate` directly from the container slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EbmlTrack<'a> {
    /// Non-zero `TrackNumber` referenced by `SimpleBlock` and `Block` headers.
    pub track_number: u64,
    /// Optional `TrackUID`.
    pub track_uid: Option<u64>,
    /// Raw `TrackType` (always `2` for audio).
    pub track_type: u64,
    /// Raw `CodecID` string with trailing NUL padding stripped.
    pub codec_id: &'a str,
    /// Recognized codec derived from [`Self::codec_id`].
    pub codec: EbmlCodec,
    /// Raw `CodecPrivate` payload (empty when absent).
    pub codec_private: &'a [u8],
    /// Whether `FlagDefault` is set (defaults to `true` per Matroska).
    pub is_default: bool,
    /// Nominal sample rate in hertz (`Audio.SamplingFrequency`, defaults to `8000`).
    pub sample_rate: u32,
    /// Channel count (`Audio.Channels`, defaults to `1`).
    pub channels: u16,
    /// Bits per sample (`Audio.BitDepth`), when present.
    pub bit_depth: Option<u16>,
    /// Inherent codec delay in nanoseconds (`CodecDelay`, defaults to `0`).
    pub codec_delay: u64,
    /// Required seek pre-roll in nanoseconds (`SeekPreRoll`, defaults to `0`).
    pub seek_pre_roll: u64,
    /// Default frame duration in nanoseconds (`DefaultDuration`), when present.
    pub default_duration: Option<u64>,
}

/// Segment-level metadata and audio track table parsed from an EBML container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EbmlInfo<'a> {
    /// EBML `DocType` (`"webm"` or `"matroska"`).
    pub doc_type: &'a str,
    /// Timestamp tick scale in nanoseconds (`Info.TimestampScale`).
    pub timestamp_scale: u64,
    /// Segment duration in nanoseconds (`Info.Duration * timestamp_scale`), when present.
    pub duration_ns: Option<u64>,
    /// Parsed audio tracks (`TrackType == 2`).
    pub tracks: Vec<EbmlTrack<'a>>,
}

impl<'a> EbmlInfo<'a> {
    /// Returns the first default audio track, falling back to the first audio track if none is set.
    #[inline]
    pub fn default_track(&self) -> Option<&EbmlTrack<'a>> {
        self.tracks
            .iter()
            .find(|t| t.is_default)
            .or_else(|| self.tracks.first())
    }
}

/// A single unlaced frame yielded from a `SimpleBlock` or `BlockGroup`/`Block`, borrowing its
/// payload directly from the input slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EbmlPacket<'a> {
    /// Non-zero `TrackNumber` that produced this frame.
    pub track_number: u64,
    /// Absolute timestamp in `TimestampScale` ticks (`Some` for frame 0, advanced by the
    /// per-frame step for laced frames `1..` when known from `BlockDuration` or
    /// `DefaultDuration`, otherwise `None`).
    pub timestamp: Option<i64>,
    /// Absolute timestamp in nanoseconds, when [`Self::timestamp`] is known and fits in `i64`.
    pub timestamp_ns: Option<i64>,
    /// Unlaced frame payload bytes.
    pub data: &'a [u8],
    /// Whether the frame is a keyframe (or lacks `ReferenceBlock` inside a `BlockGroup`).
    pub keyframe: bool,
    /// Whether the block carries the Matroska invisible flag.
    pub invisible: bool,
    /// Whether a `SimpleBlock` carries the discardable flag.
    pub discardable: bool,
    /// Explicit `BlockDuration` in `TimestampScale` ticks (first frame of a block).
    pub duration: Option<u64>,
    /// Signed `DiscardPadding` in nanoseconds (first frame if `< 0`, else last frame).
    pub discard_padding: Option<i64>,
}

#[derive(Clone, Copy)]
struct BlockMeta {
    track_number: u64,
    timestamp: i64,
    timestamp_scale: u64,
    keyframe: bool,
    invisible: bool,
    discardable: bool,
    duration: Option<u64>,
    discard_padding: Option<i64>,
}

#[derive(Clone, Copy)]
enum DemuxState {
    InSegment {
        pos: usize,
    },
    InCluster {
        pos: usize,
        end: usize,
        unknown_size: bool,
        timestamp: u64,
        depth: usize,
    },
    Finished,
}

/// Streaming read-only EBML / Matroska / WebM demuxer.
pub struct EbmlReader<'a> {
    data: &'a [u8],
    segment_end: usize,
    segment_unknown: bool,
    segment_depth: usize,
    limits: DecodeLimits,
    info: EbmlInfo<'a>,
    state: DemuxState,
    pending: Vec<EbmlPacket<'a>>,
    pending_idx: usize,
    emitted_frames: u64,
    block_id: u64,
}

impl<'a> EbmlReader<'a> {
    /// Parses the EBML header, `Segment`, `Info`, and `Tracks` using [`DecodeLimits::default`].
    #[inline]
    pub fn new(data: &'a [u8]) -> Result<Self, AudioError> {
        Self::with_limits(data, DecodeLimits::default())
    }

    /// Parses the EBML header, `Segment`, `Info`, and `Tracks`, enforcing `limits`.
    pub fn with_limits(data: &'a [u8], limits: DecodeLimits) -> Result<Self, AudioError> {
        if data.len() < 4 {
            return Err(AudioError::UnexpectedEof);
        }
        if !data.starts_with(&EBML_MAGIC) {
            return Err(AudioError::InvalidSignature);
        }
        let (_, ebml_size, hdr_len) = read_element_header(data)?;
        let ebml_end = checked_slice_end(hdr_len, ebml_size, data.len())?;
        let doc_type = parse_ebml_header(&data[hdr_len..ebml_end], 0)?;

        let mut pos = ebml_end;
        let (seg_start, segment_end, segment_unknown) = loop {
            if pos >= data.len() {
                return Err(AudioError::MissingData);
            }
            let (id, size, len) = read_element_header(&data[pos..])?;
            let start = pos + len;
            match id {
                ID_SEGMENT => {
                    break match size {
                        Some(sz) => (
                            start,
                            checked_slice_end(start, Some(sz), data.len())?,
                            false,
                        ),
                        None => (start, data.len(), true),
                    };
                }
                ID_VOID | ID_CRC32 => pos = checked_slice_end(start, size, data.len())?,
                _ => return Err(AudioError::InvalidChunk),
            }
        };

        let segment_depth = enter_depth(0)?;
        let (mut timestamp_scale, mut duration_ns) = (DEFAULT_TIMESTAMP_SCALE, None);
        let (mut tracks, mut has_tracks, mut first_cluster) = (Vec::new(), false, None);
        let mut scan = seg_start;
        while scan < segment_end {
            let (id, id_len) = read_element_id(&data[scan..segment_end])?;
            if segment_unknown && is_level0_id(id) {
                break;
            }
            let (size, sz_len) = read_vint_size(&data[scan + id_len..segment_end])?;
            let start = scan + id_len + sz_len;
            match id {
                ID_INFO => {
                    let end = checked_slice_end(start, size, segment_end)?;
                    (timestamp_scale, duration_ns) = parse_info(&data[start..end], segment_depth)?;
                    scan = end;
                }
                ID_TRACKS => {
                    let end = checked_slice_end(start, size, segment_end)?;
                    parse_tracks(&data[start..end], segment_depth, &limits, &mut tracks)?;
                    has_tracks = true;
                    scan = end;
                }
                ID_CLUSTER => {
                    if first_cluster.is_none() {
                        first_cluster = Some(scan);
                    }
                    if has_tracks {
                        break;
                    }
                    match size {
                        Some(sz) => scan = checked_slice_end(start, Some(sz), segment_end)?,
                        None => break,
                    }
                }
                _ => scan = checked_slice_end(start, size, segment_end)?,
            }
        }

        let state = match first_cluster {
            Some(pos) => DemuxState::InSegment { pos },
            None => DemuxState::Finished,
        };
        Ok(Self {
            data,
            segment_end,
            segment_unknown,
            segment_depth,
            limits,
            info: EbmlInfo {
                doc_type,
                timestamp_scale,
                duration_ns,
                tracks,
            },
            state,
            pending: Vec::new(),
            pending_idx: 0,
            emitted_frames: 0,
            block_id: 0,
        })
    }

    /// Returns the parsed container metadata and audio track table.
    #[inline]
    pub fn info(&self) -> &EbmlInfo<'a> {
        &self.info
    }

    /// Returns the parsed audio tracks (`TrackType == 2`).
    #[inline]
    pub fn tracks(&self) -> &[EbmlTrack<'a>] {
        &self.info.tracks
    }

    /// Returns an identifier for the block that produced the most recently yielded packet.
    #[inline]
    pub(crate) const fn current_block_id(&self) -> u64 {
        self.block_id
    }

    /// Returns the next unlaced audio frame from `Cluster` blocks (skipping non-audio tracks), or
    /// `Ok(None)` at end of segment.
    pub fn next_packet(&mut self) -> Result<Option<EbmlPacket<'a>>, AudioError> {
        if let Some(&pkt) = self.pending.get(self.pending_idx) {
            self.pending_idx += 1;
            if self.pending_idx == self.pending.len() {
                self.pending.clear();
                self.pending_idx = 0;
            }
            return self.count_frame().map(|()| Some(pkt));
        }
        match self.step_next() {
            Ok(pkt) => Ok(pkt),
            Err(err) => {
                self.abort();
                Err(err)
            }
        }
    }

    fn abort(&mut self) {
        self.state = DemuxState::Finished;
        self.pending.clear();
        self.pending_idx = 0;
    }

    fn count_frame(&mut self) -> Result<(), AudioError> {
        let next = self
            .emitted_frames
            .checked_add(1)
            .ok_or(AudioError::FramesExceeded {
                frames: u64::MAX,
                max: self.limits.max_frames,
            })?;
        if next > self.limits.max_frames {
            self.abort();
            return Err(AudioError::FramesExceeded {
                frames: next,
                max: self.limits.max_frames,
            });
        }
        self.emitted_frames = next;
        Ok(())
    }

    fn step_next(&mut self) -> Result<Option<EbmlPacket<'a>>, AudioError> {
        let data = self.data;
        loop {
            match self.state {
                DemuxState::Finished => return Ok(None),
                DemuxState::InSegment { pos } => {
                    if pos >= self.segment_end {
                        self.state = DemuxState::Finished;
                        return Ok(None);
                    }
                    let (id, id_len) = read_element_id(&data[pos..self.segment_end])?;
                    if self.segment_unknown && is_level0_id(id) {
                        self.state = DemuxState::Finished;
                        return Ok(None);
                    }
                    let (size, sz_len) = read_vint_size(&data[pos + id_len..self.segment_end])?;
                    let start = pos + id_len + sz_len;
                    if id == ID_CLUSTER {
                        let depth = enter_depth(self.segment_depth)?;
                        let (end, unknown_size) = match size {
                            Some(sz) => {
                                (checked_slice_end(start, Some(sz), self.segment_end)?, false)
                            }
                            None => (self.segment_end, true),
                        };
                        self.state = DemuxState::InCluster {
                            pos: start,
                            end,
                            unknown_size,
                            timestamp: 0,
                            depth,
                        };
                    } else {
                        let pos = checked_slice_end(start, size, self.segment_end)?;
                        self.state = DemuxState::InSegment { pos };
                    }
                }
                DemuxState::InCluster {
                    pos,
                    end,
                    unknown_size,
                    timestamp,
                    depth,
                } => {
                    if pos >= end {
                        self.state = DemuxState::InSegment { pos: end };
                        continue;
                    }
                    let (id, id_len) = read_element_id(&data[pos..end])?;
                    if unknown_size && (is_level0_id(id) || is_segment_child_id(id)) {
                        self.state = DemuxState::InSegment { pos };
                        continue;
                    }
                    let (size, sz_len) = read_vint_size(&data[pos + id_len..end])?;
                    let start = pos + id_len + sz_len;
                    let payload_end = checked_slice_end(start, size, end)?;
                    let payload = &data[start..payload_end];
                    let mut next_ts = timestamp;
                    let out = match id {
                        ID_CLUSTER_TIMESTAMP => {
                            next_ts = read_uint(payload)?;
                            None
                        }
                        ID_SIMPLE_BLOCK => {
                            self.decode_block(payload, timestamp, true, false, None, None)?
                        }
                        ID_BLOCK_GROUP => {
                            let (blk, has_ref, dur, disc) = parse_block_group(payload, depth)?;
                            self.decode_block(blk, timestamp, false, has_ref, dur, disc)?
                        }
                        _ => None,
                    };
                    self.state = DemuxState::InCluster {
                        pos: payload_end,
                        end,
                        unknown_size,
                        timestamp: next_ts,
                        depth,
                    };
                    if let Some(pkt) = out {
                        return Ok(Some(pkt));
                    }
                }
            }
        }
    }

    fn decode_block(
        &mut self,
        block: &'a [u8],
        cluster_ts: u64,
        is_simple: bool,
        has_reference: bool,
        duration: Option<u64>,
        discard_padding: Option<i64>,
    ) -> Result<Option<EbmlPacket<'a>>, AudioError> {
        let (track_number, tn_len) = read_vint_u64(block)?;
        if track_number == 0 {
            return Err(AudioError::InvalidChunk);
        }
        if block.len() - tn_len < 3 {
            return Err(AudioError::UnexpectedEof);
        }
        let Some(default_duration) = self
            .info
            .tracks
            .iter()
            .find(|t| t.track_number == track_number)
            .map(|t| t.default_duration)
        else {
            return Ok(None);
        };
        let rel_ts = i16::from_be_bytes([block[tn_len], block[tn_len + 1]]);
        let flags = block[tn_len + 2];
        let body = &block[tn_len + 3..];
        let base = i64::try_from(cluster_ts).map_err(|_| AudioError::InvalidChunk)?;
        let timestamp = base
            .checked_add(i64::from(rel_ts))
            .ok_or(AudioError::InvalidChunk)?;
        let meta = BlockMeta {
            track_number,
            timestamp,
            timestamp_scale: self.info.timestamp_scale,
            keyframe: if is_simple {
                (flags & 0x80) != 0
            } else {
                !has_reference
            },
            invisible: (flags & 0x08) != 0,
            discardable: is_simple && (flags & 0x01) != 0,
            duration,
            discard_padding,
        };
        let mut sizes = [0usize; MAX_EBML_LACED_FRAMES - 1];
        let pkt = match (flags >> 1) & 0x03 {
            0 => {
                self.count_frame()?;
                make_packet(meta, body, 0, 1, None)
            }
            1 => {
                let (count, off) = read_xiph_sizes(body, &mut sizes)?;
                self.emit_sized_frames(meta, default_duration, &body[off..], &sizes[..count - 1])?
            }
            2 => {
                let &n_minus_1 = body.first().ok_or(AudioError::UnexpectedEof)?;
                let count = usize::from(n_minus_1) + 1;
                let rest = &body[1..];
                if rest.len() % count != 0 {
                    return Err(AudioError::InvalidChunk);
                }
                sizes[..count - 1].fill(rest.len() / count);
                self.emit_sized_frames(meta, default_duration, rest, &sizes[..count - 1])?
            }
            _ => {
                let (count, off) = read_ebml_sizes(body, &mut sizes)?;
                self.emit_sized_frames(meta, default_duration, &body[off..], &sizes[..count - 1])?
            }
        };
        self.block_id = self.block_id.wrapping_add(1);
        Ok(Some(pkt))
    }

    fn emit_sized_frames(
        &mut self,
        meta: BlockMeta,
        default_duration: Option<u64>,
        payload: &'a [u8],
        leading: &[usize],
    ) -> Result<EbmlPacket<'a>, AudioError> {
        let count = leading.len() + 1;
        let step_ticks =
            frame_step_ticks(meta.duration, default_duration, meta.timestamp_scale, count);
        if !leading.is_empty() {
            let bytes = leading.len().saturating_mul(size_of::<EbmlPacket<'_>>());
            self.limits.check_bytes(bytes)?;
            self.pending.clear();
            self.pending_idx = 0;
            try_reserve_exact(&mut self.pending, leading.len())?;
        }
        let mut pos = 0usize;
        let mut first = None;
        for (idx, &len) in leading.iter().enumerate() {
            let pkt = make_packet(meta, &payload[pos..pos + len], idx, count, step_ticks);
            pos += len;
            if idx == 0 {
                first = Some(pkt);
            } else {
                self.pending.push(pkt);
            }
        }
        let last = make_packet(meta, &payload[pos..], count - 1, count, step_ticks);
        let out = match first {
            Some(pkt) => {
                self.pending.push(last);
                pkt
            }
            None => last,
        };
        self.count_frame()?;
        Ok(out)
    }
}

/// Probes an EBML / Matroska / WebM container using [`DecodeLimits::default`].
pub fn probe_ebml(data: &[u8]) -> Result<EbmlInfo<'_>, AudioError> {
    probe_ebml_with_limits(data, &DecodeLimits::default())
}

/// Probes an EBML / Matroska / WebM container while enforcing `limits`.
pub fn probe_ebml_with_limits<'a>(
    data: &'a [u8],
    limits: &DecodeLimits,
) -> Result<EbmlInfo<'a>, AudioError> {
    Ok(EbmlReader::with_limits(data, *limits)?.info)
}

/// Splits Xiph-laced payloads (`A_VORBIS` `CodecPrivate` or Xiph-laced block frames) into slices
/// borrowing directly from `data`.
pub fn parse_xiph_laced_headers(data: &[u8]) -> Result<Vec<&[u8]>, AudioError> {
    let mut sizes = [0usize; MAX_EBML_LACED_FRAMES - 1];
    let (count, mut pos) = read_xiph_sizes(data, &mut sizes)?;
    let mut out = Vec::new();
    try_reserve_exact(&mut out, count)?;
    for &len in &sizes[..count - 1] {
        out.push(&data[pos..pos + len]);
        pos += len;
    }
    out.push(&data[pos..]);
    Ok(out)
}

#[inline]
fn frame_step_ticks(
    duration: Option<u64>,
    default_duration_ns: Option<u64>,
    scale: u64,
    count: usize,
) -> Option<i64> {
    if count <= 1 {
        return None;
    }
    let n = count as u64;
    let ticks = match duration {
        Some(d) => (d > 0 && d % n == 0).then_some(d / n)?,
        None => default_duration_ns
            .filter(|&d| d > 0 && d % scale == 0)
            .map(|d| d / scale)?,
    };
    i64::try_from(ticks).ok()
}

#[inline]
fn make_packet(
    meta: BlockMeta,
    data: &[u8],
    idx: usize,
    count: usize,
    step_ticks: Option<i64>,
) -> EbmlPacket<'_> {
    let timestamp = if idx == 0 {
        Some(meta.timestamp)
    } else {
        step_ticks.and_then(|step| {
            i64::try_from(idx)
                .ok()?
                .checked_mul(step)?
                .checked_add(meta.timestamp)
        })
    };
    let timestamp_ns =
        timestamp.and_then(|ts| i64::try_from(meta.timestamp_scale).ok()?.checked_mul(ts));
    let duration = if idx == 0 { meta.duration } else { None };
    let discard_padding = match meta.discard_padding {
        Some(dp) if dp < 0 && idx == 0 => Some(dp),
        Some(dp) if dp >= 0 && idx + 1 == count => Some(dp),
        _ => None,
    };
    EbmlPacket {
        track_number: meta.track_number,
        timestamp,
        timestamp_ns,
        data,
        keyframe: meta.keyframe,
        invisible: meta.invisible,
        discardable: meta.discardable,
        duration,
        discard_padding,
    }
}
