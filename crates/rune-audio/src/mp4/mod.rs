//! Pure-Rust, zero-dependency, `no_std` + `alloc`, `#![forbid(unsafe_code)]` ISO BMFF / M4A
//! audio demuxer (ISO/IEC 14496-12).
//!
//! Selects the first audio (`hdlr == b"soun"`) track in `moov`, extracts codec configuration
//! slices directly from `stsd` (`mp4a`/`esds`, `Opus`/`dOps`, `fLaC`/`dfLa`, `alac`, or `Other`),
//! parses gapless trim metadata from `udta/meta/ilst` `----` `com.apple.iTunes` `iTunSMPB` and
//! the track's `edts/elst` edit list, and streams zero-copy [`Mp4Sample`] packets via
//! [`Mp4AudioReader`].

#![forbid(unsafe_code)]

mod boxes;
mod tables;

use core::error::Error;
use core::fmt;

use self::boxes::{
    BoxIter, ParsedItunSmpb, ParsedStsd, check_container_depth, enter_depth, find_itunsmpb_in_meta,
    find_itunsmpb_in_udta, is_plain_container, parse_elst, parse_stsd, parse_timescale_duration,
    require_full_box_v0,
};
use crate::error::AudioError;

use self::tables::{
    RawChunkOffsets, RawSampleSizes, SampleTables, TableError, parse_sample_tables_with_limit,
    read_sample_count, read_stsc_desc_index,
};

pub use self::boxes::MAX_BOX_DEPTH;
pub use self::tables::{MAX_SAMPLES, MAX_TABLE_ENTRIES};

/// Error returned while probing or demuxing an ISO BMFF / MP4 audio stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mp4Error {
    /// Input ended before a box header, descriptor, table entry, or sample payload finished.
    UnexpectedEof,
    /// Input did not start with an `ftyp` box.
    InvalidSignature,
    /// A box header, size, descriptor, or sample table was malformed or overflowed.
    InvalidBox,
    /// A required box (such as `moov`, `mvhd`, `mdhd`, `stbl`, `stsd`, or codec config) was absent.
    MissingBox,
    /// Container had no audio (`soun`) track (for example, a video-only MP4).
    NoAudioTrack,
    /// A box or codec configuration used an unsupported version or format.
    Unsupported,
    /// Container box nesting exceeded [`MAX_BOX_DEPTH`].
    NestingTooDeep,
    /// A table entry count or sample count exceeded [`MAX_TABLE_ENTRIES`] or [`MAX_SAMPLES`].
    LimitExceeded,
    /// Fallible heap reservation failed while preparing parsed sample tables.
    OutOfMemory,
}

impl fmt::Display for Mp4Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::UnexpectedEof => "unexpected end of MP4 data",
            Self::InvalidSignature => "invalid MP4 signature (missing ftyp box)",
            Self::InvalidBox => "malformed MP4 box or sample table",
            Self::MissingBox => "required MP4 box or codec configuration is missing",
            Self::NoAudioTrack => "MP4 container has no audio track",
            Self::Unsupported => "unsupported MP4 box version or codec configuration",
            Self::NestingTooDeep => "MP4 box nesting exceeds maximum depth",
            Self::LimitExceeded => "MP4 sample or table count exceeds limit",
            Self::OutOfMemory => "out of memory while parsing MP4 sample tables",
        })
    }
}

impl Error for Mp4Error {}

/// Audio codec and borrowed codec-specific configuration from `stsd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mp4Codec<'a> {
    /// AAC (`mp4a`) with `AudioSpecificConfig` extracted from `esds` descriptor tag `0x05`.
    Aac { asc: &'a [u8] },
    /// Opus (`Opus`) with the raw `dOps` `OpusSpecificBox` payload (starts at `version == 0`).
    Opus { dops: &'a [u8] },
    /// FLAC (`fLaC`) with raw FLAC metadata blocks from `dfLa` after its 4-byte FullBox header.
    Flac { dfla: &'a [u8] },
    /// ALAC (`alac`) with the magic cookie from the inner `alac` FullBox after its 4-byte header.
    Alac { magic: &'a [u8] },
    /// Any other sample entry four-character code.
    Other([u8; 4]),
}

/// Unscaled gapless priming and padding metadata from `iTunSMPB` and the track's `elst` box.
///
/// `encoder_delay`, `encoder_padding`, and `total_samples` hold values from the `iTunSMPB`
/// freeform tag (in decoded PCM samples), while `elst_media_time` (in `media_timescale` ticks)
/// and `elst_segment_duration` (in `movie_timescale` ticks) hold the track's single normal-rate
/// non-empty edit entry. Keeping them separate preserves the `iTunSMPB`-over-`elst` precedence
/// and allows callers to rescale `elst` ticks to the decoded sample rate (for example, HE-AAC SBR).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Mp4Trim {
    /// Leading encoder priming delay in samples from `iTunSMPB` (`0` when absent).
    pub encoder_delay: u64,
    /// Trailing encoder padding in samples from `iTunSMPB` (`0` when absent).
    pub encoder_padding: u64,
    /// Total decoded sample count from `iTunSMPB`, when present and non-zero.
    pub total_samples: Option<u64>,
    /// `media_time` from the single normal-rate non-empty `elst` entry (`media_timescale` ticks).
    pub elst_media_time: Option<i64>,
    /// `segment_duration` from that `elst` entry (`movie_timescale` ticks).
    pub elst_segment_duration: Option<u64>,
}

impl Mp4Trim {
    /// Returns `true` when non-zero `iTunSMPB` gapless trim metadata was found.
    #[inline]
    pub const fn has_itunsmpb(&self) -> bool {
        self.encoder_delay != 0 || self.encoder_padding != 0 || self.total_samples.is_some()
    }

    /// Returns `true` when neither `iTunSMPB` nor `elst` trim metadata was found.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        !self.has_itunsmpb()
            && self.elst_media_time.is_none()
            && self.elst_segment_duration.is_none()
    }
}

/// Container and track metadata for the first audio (`soun`) track in an ISO BMFF stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mp4AudioInfo<'a> {
    /// Four-character major brand from the leading `ftyp` box (for example, `*b"M4A "`).
    pub major_brand: [u8; 4],
    /// Movie-level timescale in ticks per second from `mvhd`.
    pub movie_timescale: u32,
    /// Movie-level duration in `movie_timescale` ticks from `mvhd`.
    pub movie_duration: u64,
    /// Track media timescale in ticks per second from `mdhd`.
    pub media_timescale: u32,
    /// Track media duration in `media_timescale` ticks from `mdhd`.
    pub media_duration: u64,
    /// Audio codec and borrowed codec-specific configuration from `stsd`.
    pub codec: Mp4Codec<'a>,
    /// Nominal sample rate in hertz from `stsd` or ISO v1 `srat` (falls back to `media_timescale` when `0` in non-v1 entries).
    pub sample_rate: u32,
    /// Channel count from `stsd` (falling back to `dOps` channel count when `0`).
    pub channels: u16,
    /// Bits per sample (`sample_size`) reported by `stsd` (commonly `16` for compressed audio).
    pub sample_size: u16,
    /// Total number of samples (packets) declared by `stsz` or `stz2`.
    pub sample_count: u32,
    /// Gapless trim metadata from `iTunSMPB` and `edts/elst`.
    pub trim: Mp4Trim,
}

/// A single audio sample (packet) yielded by [`Mp4AudioReader`], borrowing directly from input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mp4Sample<'a> {
    /// Borrowed raw sample payload bytes.
    pub data: &'a [u8],
    /// Sample duration in `media_timescale` ticks from `stts`.
    pub duration: u32,
    /// Cumulative presentation timestamp in `media_timescale` ticks (starting at `0`).
    pub pts: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorState {
    Active {
        sample_index: u32,
        stts_idx: usize,
        stts_remaining: u32,
        pts: u64,
        stsc_idx: usize,
        chunk_index: usize,
        sample_in_chunk: u32,
        offset_in_chunk: u64,
    },
    Done,
}

/// Zero-copy streaming ISO BMFF / M4A audio packet reader.
#[derive(Clone, Debug)]
pub struct Mp4AudioReader<'a> {
    data: &'a [u8],
    info: Mp4AudioInfo<'a>,
    tables: SampleTables,
    state: CursorState,
}

impl<'a> Mp4AudioReader<'a> {
    /// Parses `ftyp`, `moov`, metadata, and the first audio track's sample tables from `data`.
    pub fn new(data: &'a [u8]) -> Result<Self, Mp4Error> {
        let (info, tables) = parse_container(data, Some(usize::MAX)).map_err(into_mp4_err)?;
        let (tables, _) = tables.ok_or(Mp4Error::MissingBox)?;
        let state = initial_cursor(&tables);
        Ok(Self {
            data,
            info,
            tables,
            state,
        })
    }

    /// Parses `ftyp`, `moov`, metadata, and the first audio track's sample tables from `data`
    /// while capping cumulative table heap bytes to `max_bytes`, returning the reader and
    /// reserved table byte count.
    pub(crate) fn new_with_max_bytes(
        data: &'a [u8],
        max_bytes: usize,
    ) -> Result<(Self, usize), AudioError> {
        let (info, tables) = parse_container(data, Some(max_bytes)).map_err(|err| match err {
            TableError::Mp4(e) => AudioError::from(e),
            TableError::MemoryLimitExceeded { needed } => AudioError::MemoryLimitExceeded {
                needed,
                max: max_bytes,
            },
        })?;
        let (tables, table_bytes) = tables.ok_or(AudioError::MissingData)?;
        let state = initial_cursor(&tables);
        Ok((
            Self {
                data,
                info,
                tables,
                state,
            },
            table_bytes,
        ))
    }

    /// Returns the parsed container and audio track metadata.
    #[inline]
    pub const fn info(&self) -> &Mp4AudioInfo<'a> {
        &self.info
    }

    /// Returns the total number of samples declared for the selected audio track.
    #[inline]
    pub const fn sample_count(&self) -> u32 {
        self.info.sample_count
    }

    /// Returns the zero-based index of the next sample to be yielded (`sample_count()` at EOF).
    #[inline]
    pub const fn sample_index(&self) -> u32 {
        match self.state {
            CursorState::Active { sample_index, .. } => sample_index,
            CursorState::Done => self.info.sample_count,
        }
    }

    /// Resets the streaming cursor back to sample `0`.
    #[inline]
    pub fn reset(&mut self) {
        self.state = initial_cursor(&self.tables);
    }

    /// Yields the next zero-copy audio sample, or `Ok(None)` once all samples have been read.
    ///
    /// On an out-of-bounds sample offset or malformed table state, the reader latches to EOF so
    /// subsequent calls return `Ok(None)`.
    pub fn next_sample(&mut self) -> Result<Option<Mp4Sample<'a>>, Mp4Error> {
        let CursorState::Active {
            sample_index,
            mut stts_idx,
            mut stts_remaining,
            pts,
            mut stsc_idx,
            mut chunk_index,
            mut sample_in_chunk,
            mut offset_in_chunk,
        } = self.state
        else {
            return Ok(None);
        };

        let Some(&chunk_base) = self.tables.chunk_offsets.get(chunk_index) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::InvalidBox);
        };
        let Some(size) = self.tables.sample_sizes.get(sample_index) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::InvalidBox);
        };
        let Some(start_u64) = chunk_base.checked_add(offset_in_chunk) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::InvalidBox);
        };
        let Some(end_u64) = start_u64.checked_add(u64::from(size)) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::InvalidBox);
        };
        let (Ok(start), Ok(end)) = (usize::try_from(start_u64), usize::try_from(end_u64)) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::UnexpectedEof);
        };
        let Some(slice) = self.data.get(start..end) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::UnexpectedEof);
        };
        let Some(&stts_entry) = self.tables.stts.get(stts_idx) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::InvalidBox);
        };
        let Some(&stsc_entry) = self.tables.stsc.get(stsc_idx) else {
            self.state = CursorState::Done;
            return Err(Mp4Error::InvalidBox);
        };
        let duration = stts_entry.sample_delta;

        let next_index = sample_index + 1;
        if next_index >= self.info.sample_count {
            self.state = CursorState::Done;
        } else {
            let Some(next_pts) = pts.checked_add(u64::from(duration)) else {
                self.state = CursorState::Done;
                return Err(Mp4Error::InvalidBox);
            };
            stts_remaining = stts_remaining.saturating_sub(1);
            if stts_remaining == 0 {
                stts_idx += 1;
                let Some(&next_stts) = self.tables.stts.get(stts_idx) else {
                    self.state = CursorState::Done;
                    return Err(Mp4Error::InvalidBox);
                };
                stts_remaining = next_stts.sample_count;
            }
            sample_in_chunk += 1;
            if sample_in_chunk == stsc_entry.samples_per_chunk {
                chunk_index += 1;
                sample_in_chunk = 0;
                offset_in_chunk = 0;
                let next_chunk_1based = (chunk_index as u64).saturating_add(1);
                if let Some(next_stsc) = self.tables.stsc.get(stsc_idx + 1)
                    && u64::from(next_stsc.first_chunk) == next_chunk_1based
                {
                    stsc_idx += 1;
                }
            } else {
                offset_in_chunk = offset_in_chunk.saturating_add(u64::from(size));
            }
            self.state = CursorState::Active {
                sample_index: next_index,
                stts_idx,
                stts_remaining,
                pts: next_pts,
                stsc_idx,
                chunk_index,
                sample_in_chunk,
                offset_in_chunk,
            };
        }

        Ok(Some(Mp4Sample {
            data: slice,
            duration,
            pts,
        }))
    }
}

impl<'a> Iterator for Mp4AudioReader<'a> {
    type Item = Result<Mp4Sample<'a>, Mp4Error>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.next_sample().transpose()
    }
}

/// Probes ISO BMFF container and first-audio-track metadata without allocating sample tables.
pub fn probe_mp4(data: &[u8]) -> Result<Mp4AudioInfo<'_>, Mp4Error> {
    let (info, _) = parse_container(data, None).map_err(into_mp4_err)?;
    Ok(info)
}

#[inline]
const fn into_mp4_err(err: TableError) -> Mp4Error {
    match err {
        TableError::Mp4(e) => e,
        TableError::MemoryLimitExceeded { .. } => Mp4Error::LimitExceeded,
    }
}

fn initial_cursor(tables: &SampleTables) -> CursorState {
    if tables.sample_count == 0 {
        return CursorState::Done;
    }
    let Some(first_stts) = tables.stts.first() else {
        return CursorState::Done;
    };
    CursorState::Active {
        sample_index: 0,
        stts_idx: 0,
        stts_remaining: first_stts.sample_count,
        pts: 0,
        stsc_idx: 0,
        chunk_index: 0,
        sample_in_chunk: 0,
        offset_in_chunk: 0,
    }
}

fn parse_container(
    data: &[u8],
    max_table_bytes: Option<usize>,
) -> Result<(Mp4AudioInfo<'_>, Option<(SampleTables, usize)>), TableError> {
    let mut iter = BoxIter::new(data);
    let first = iter.next_box()?.ok_or(Mp4Error::UnexpectedEof)?;
    if first.kind != *b"ftyp" {
        return Err(Mp4Error::InvalidSignature.into());
    }
    if first.payload.len() < 8 {
        return Err(Mp4Error::InvalidBox.into());
    }
    let major_brand = [
        first.payload[0],
        first.payload[1],
        first.payload[2],
        first.payload[3],
    ];

    let mut moov: Option<&[u8]> = None;
    let mut top_itunsmpb: Option<ParsedItunSmpb> = None;
    while let Some(item) = iter.next_box()? {
        if item.kind == *b"moov" && moov.is_none() {
            moov = Some(item.payload);
        } else if item.kind == *b"meta" {
            let child_depth = enter_depth(0)?;
            let body = require_full_box_v0(item.payload)?;
            let parsed = find_itunsmpb_in_meta(body, child_depth)?;
            if top_itunsmpb.is_none() {
                top_itunsmpb = parsed;
            }
        } else if is_plain_container(item.kind) {
            let child_depth = enter_depth(0)?;
            check_container_depth(item.payload, child_depth)?;
        }
    }

    let moov_payload = moov.ok_or(Mp4Error::MissingBox)?;
    let moov_depth = enter_depth(0)?;
    parse_moov(
        major_brand,
        moov_payload,
        top_itunsmpb,
        moov_depth,
        max_table_bytes,
    )
}

fn parse_moov(
    major_brand: [u8; 4],
    payload: &[u8],
    top_itunsmpb: Option<ParsedItunSmpb>,
    depth: usize,
    max_table_bytes: Option<usize>,
) -> Result<(Mp4AudioInfo<'_>, Option<(SampleTables, usize)>), TableError> {
    let mut mvhd: Option<&[u8]> = None;
    let mut audio_track: Option<ParsedTrack<'_>> = None;
    let mut itunsmpb: Option<ParsedItunSmpb> = None;

    let mut iter = BoxIter::new(payload);
    while let Some(item) = iter.next_box()? {
        match &item.kind {
            b"mvhd" => {
                if mvhd.is_none() {
                    mvhd = Some(item.payload);
                }
            }
            b"trak" => {
                let child_depth = enter_depth(depth)?;
                if audio_track.is_none() {
                    audio_track = parse_trak(item.payload, child_depth, max_table_bytes)?;
                } else {
                    check_container_depth(item.payload, child_depth)?;
                }
            }
            b"udta" => {
                let child_depth = enter_depth(depth)?;
                let parsed = find_itunsmpb_in_udta(item.payload, child_depth)?;
                if itunsmpb.is_none() {
                    itunsmpb = parsed;
                }
            }
            b"meta" => {
                let child_depth = enter_depth(depth)?;
                let body = require_full_box_v0(item.payload)?;
                let parsed = find_itunsmpb_in_meta(body, child_depth)?;
                if itunsmpb.is_none() {
                    itunsmpb = parsed;
                }
            }
            _ if is_plain_container(item.kind) => {
                let child_depth = enter_depth(depth)?;
                check_container_depth(item.payload, child_depth)?;
            }
            _ => {}
        }
    }

    let mvhd_payload = mvhd.ok_or(Mp4Error::MissingBox)?;
    let (movie_timescale, movie_duration) = parse_timescale_duration(mvhd_payload)?;
    let track = audio_track.ok_or(Mp4Error::NoAudioTrack)?;

    let mut trim = Mp4Trim::default();
    if let Some((delay, padding, total_samples)) = itunsmpb.or(top_itunsmpb) {
        trim.encoder_delay = delay;
        trim.encoder_padding = padding;
        trim.total_samples = total_samples;
    }
    if let Some((media_time, segment_duration)) = track.elst {
        trim.elst_media_time = Some(media_time);
        trim.elst_segment_duration = Some(segment_duration);
    }

    let info = Mp4AudioInfo {
        major_brand,
        movie_timescale,
        movie_duration,
        media_timescale: track.media_timescale,
        media_duration: track.media_duration,
        codec: track.codec,
        sample_rate: track.sample_rate,
        channels: track.channels,
        sample_size: track.sample_size,
        sample_count: track.sample_count,
        trim,
    };
    Ok((info, track.tables))
}

struct ParsedTrack<'a> {
    media_timescale: u32,
    media_duration: u64,
    codec: Mp4Codec<'a>,
    sample_rate: u32,
    channels: u16,
    sample_size: u16,
    sample_count: u32,
    elst: Option<(i64, u64)>,
    tables: Option<(SampleTables, usize)>,
}

fn parse_trak(
    payload: &[u8],
    depth: usize,
    max_table_bytes: Option<usize>,
) -> Result<Option<ParsedTrack<'_>>, TableError> {
    let mut edts: Option<&[u8]> = None;
    let mut mdia: Option<&[u8]> = None;

    let mut iter = BoxIter::new(payload);
    while let Some(item) = iter.next_box()? {
        if item.kind == *b"edts" && edts.is_none() {
            edts = Some(item.payload);
        } else if item.kind == *b"mdia" && mdia.is_none() {
            mdia = Some(item.payload);
        } else if is_plain_container(item.kind) {
            let child_depth = enter_depth(depth)?;
            check_container_depth(item.payload, child_depth)?;
        }
    }

    let Some(mdia_payload) = mdia else {
        if let Some(edts_payload) = edts {
            check_container_depth(edts_payload, enter_depth(depth)?)?;
        }
        return Ok(None);
    };
    let mdia_depth = enter_depth(depth)?;
    let Some(mut track) = parse_mdia(mdia_payload, mdia_depth, max_table_bytes)? else {
        if let Some(edts_payload) = edts {
            check_container_depth(edts_payload, enter_depth(depth)?)?;
        }
        return Ok(None);
    };

    if let Some(edts_payload) = edts {
        let edts_depth = enter_depth(depth)?;
        let mut edts_iter = BoxIter::new(edts_payload);
        while let Some(item) = edts_iter.next_box()? {
            if item.kind == *b"elst" && track.elst.is_none() {
                track.elst = parse_elst(item.payload)?;
            } else if is_plain_container(item.kind) {
                check_container_depth(item.payload, enter_depth(edts_depth)?)?;
            }
        }
    }

    Ok(Some(track))
}

fn parse_mdia(
    payload: &[u8],
    depth: usize,
    max_table_bytes: Option<usize>,
) -> Result<Option<ParsedTrack<'_>>, TableError> {
    let mut mdhd: Option<&[u8]> = None;
    let mut hdlr: Option<&[u8]> = None;
    let mut minf: Option<&[u8]> = None;

    let mut iter = BoxIter::new(payload);
    while let Some(item) = iter.next_box()? {
        if item.kind == *b"mdhd" && mdhd.is_none() {
            mdhd = Some(item.payload);
        } else if item.kind == *b"hdlr" && hdlr.is_none() {
            hdlr = Some(item.payload);
        } else if item.kind == *b"minf" && minf.is_none() {
            minf = Some(item.payload);
        } else if is_plain_container(item.kind) {
            check_container_depth(item.payload, enter_depth(depth)?)?;
        }
    }

    let Some(hdlr_payload) = hdlr else {
        if let Some(minf_payload) = minf {
            check_container_depth(minf_payload, enter_depth(depth)?)?;
        }
        return Ok(None);
    };
    let handler = hdlr_payload.get(8..12).ok_or(Mp4Error::UnexpectedEof)?;
    if handler != b"soun".as_slice() {
        if let Some(minf_payload) = minf {
            check_container_depth(minf_payload, enter_depth(depth)?)?;
        }
        return Ok(None);
    }

    let mdhd_payload = mdhd.ok_or(Mp4Error::MissingBox)?;
    let (media_timescale, media_duration) = parse_timescale_duration(mdhd_payload)?;
    if media_timescale == 0 {
        return Err(Mp4Error::InvalidBox.into());
    }

    let minf_payload = minf.ok_or(Mp4Error::MissingBox)?;
    let minf_depth = enter_depth(depth)?;
    let mut stbl: Option<&[u8]> = None;
    let mut minf_iter = BoxIter::new(minf_payload);
    while let Some(item) = minf_iter.next_box()? {
        if item.kind == *b"stbl" && stbl.is_none() {
            stbl = Some(item.payload);
        } else if is_plain_container(item.kind) {
            check_container_depth(item.payload, enter_depth(minf_depth)?)?;
        }
    }

    let stbl_payload = stbl.ok_or(Mp4Error::MissingBox)?;
    let stbl_depth = enter_depth(minf_depth)?;
    let (stsd, sample_count, tables) =
        parse_stbl(stbl_payload, media_timescale, stbl_depth, max_table_bytes)?;

    Ok(Some(ParsedTrack {
        media_timescale,
        media_duration,
        codec: stsd.codec,
        sample_rate: stsd.sample_rate,
        channels: stsd.channels,
        sample_size: stsd.sample_size,
        sample_count,
        elst: None,
        tables,
    }))
}

fn parse_stbl(
    payload: &[u8],
    media_timescale: u32,
    depth: usize,
    max_table_bytes: Option<usize>,
) -> Result<(ParsedStsd<'_>, u32, Option<(SampleTables, usize)>), TableError> {
    let mut stsd_raw: Option<&[u8]> = None;
    let mut stts_raw: Option<&[u8]> = None;
    let mut stsc_raw: Option<&[u8]> = None;
    let mut sizes_raw: Option<RawSampleSizes<'_>> = None;
    let mut chunks_raw: Option<RawChunkOffsets<'_>> = None;

    let mut iter = BoxIter::new(payload);
    while let Some(item) = iter.next_box()? {
        match &item.kind {
            b"stsd" if stsd_raw.is_none() => stsd_raw = Some(item.payload),
            b"stts" if stts_raw.is_none() => stts_raw = Some(item.payload),
            b"stsc" if stsc_raw.is_none() => stsc_raw = Some(item.payload),
            b"stsz" if sizes_raw.is_none() => sizes_raw = Some(RawSampleSizes::Stsz(item.payload)),
            b"stz2" if sizes_raw.is_none() => sizes_raw = Some(RawSampleSizes::Stz2(item.payload)),
            b"stco" if chunks_raw.is_none() => {
                chunks_raw = Some(RawChunkOffsets::Stco(item.payload));
            }
            b"co64" if chunks_raw.is_none() => {
                chunks_raw = Some(RawChunkOffsets::Co64(item.payload));
            }
            _ if is_plain_container(item.kind) => {
                check_container_depth(item.payload, enter_depth(depth)?)?;
            }
            _ => {}
        }
    }

    let stsd_payload = stsd_raw.ok_or(Mp4Error::MissingBox)?;
    let mut entry_index = 1u32;
    if let Some(raw) = stsc_raw
        && let Some(idx) = read_stsc_desc_index(raw)?
    {
        entry_index = idx;
    }
    let stsd = parse_stsd(
        stsd_payload,
        entry_index,
        media_timescale,
        enter_depth(depth)?,
    )?;
    let sizes = sizes_raw.ok_or(Mp4Error::MissingBox)?;

    if let Some(max_bytes) = max_table_bytes {
        let stts = stts_raw.ok_or(Mp4Error::MissingBox)?;
        let stsc = stsc_raw.ok_or(Mp4Error::MissingBox)?;
        let chunks = chunks_raw.ok_or(Mp4Error::MissingBox)?;
        let (parsed, table_bytes) =
            parse_sample_tables_with_limit(stts, stsc, sizes, chunks, max_bytes)?;
        let sample_count = parsed.sample_count;
        Ok((stsd, sample_count, Some((parsed, table_bytes))))
    } else {
        let sample_count = read_sample_count(sizes)?;
        Ok((stsd, sample_count, None))
    }
}
