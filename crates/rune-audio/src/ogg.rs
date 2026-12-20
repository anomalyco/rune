//! RFC 3533 Ogg page framing, CRC-32 validation, multi-page packet reassembly, and stream
//! identification for Opus, Vorbis, and FLAC-in-Ogg.

mod ident;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::mem;

use crate::error::{AudioError, DecodeLimits, try_reserve_bounded, try_reserve_exact};

pub(crate) use self::ident::parse_ogg_flac_head;
pub use self::ident::{
    OggCodec, OggStreamInfo, OpusHead, VorbisHead, identify_packet, parse_opus_head,
    parse_vorbis_head, probe_ogg, probe_ogg_with_limits,
};

const OGG_PAGE_HEADER_LEN: usize = 27;
const FLAG_CONTINUED: u8 = 0x01;
const FLAG_BOS: u8 = 0x02;
const FLAG_EOS: u8 = 0x04;
const FLAG_VALID_MASK: u8 = FLAG_CONTINUED | FLAG_BOS | FLAG_EOS;
const MAX_OGG_STREAMS: usize = 64;

static CRC32_TABLE: [u32; 256] = make_crc32_table();

const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (r & 0x8000_0000) != 0 {
                r = (r << 1) ^ 0x04C1_1DB7;
            } else {
                r <<= 1;
            }
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
}

/// Computes the RFC 3533 Ogg CRC-32 (polynomial `0x04C1_1DB7`, init `0`, unreflected, no final XOR).
#[inline]
pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

#[inline]
fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        let idx = usize::from(((crc >> 24) as u8) ^ b);
        crc = (crc << 8) ^ CRC32_TABLE[idx];
    }
    crc
}

#[inline]
fn page_crc32(page: &[u8]) -> u32 {
    let c = crc32_update(0, &page[..22]);
    let c = crc32_update(c, &[0, 0, 0, 0]);
    crc32_update(c, &page[26..])
}

/// A single CRC-verified RFC 3533 Ogg page borrowing directly from the input slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OggPage<'a> {
    /// Stream structure version (always `0` in RFC 3533).
    pub version: u8,
    /// Bitfield of `continued` (`0x01`), `bos` (`0x02`), and `eos` (`0x04`).
    pub header_type: u8,
    /// Raw absolute granule position (`u64::MAX` indicates no packet finishes on this page).
    pub granule_position: u64,
    /// Bitstream serial number identifying the logical stream.
    pub serial: u32,
    /// Zero-based page sequence number within the logical stream.
    pub sequence_number: u32,
    /// Stored (and verified) little-endian Ogg CRC-32 checksum.
    pub crc: u32,
    /// Segment lacing table (`page_segments` bytes).
    pub segment_table: &'a [u8],
    /// Concatenated segment payload bytes.
    pub body: &'a [u8],
}

impl OggPage<'_> {
    /// Returns `true` if the first packet on this page continues a packet from the previous page.
    #[inline]
    pub const fn is_continued(&self) -> bool {
        (self.header_type & FLAG_CONTINUED) != 0
    }

    /// Returns `true` if this is the first page of a logical bitstream.
    #[inline]
    pub const fn is_bos(&self) -> bool {
        (self.header_type & FLAG_BOS) != 0
    }

    /// Returns `true` if this is the last page of a logical bitstream.
    #[inline]
    pub const fn is_eos(&self) -> bool {
        (self.header_type & FLAG_EOS) != 0
    }

    /// Returns the granule position, or `None` when set to the RFC 3533 `-1` (`u64::MAX`) sentinel.
    #[inline]
    pub const fn granule(&self) -> Option<u64> {
        if self.granule_position == u64::MAX {
            None
        } else {
            Some(self.granule_position)
        }
    }
}

/// Parses and CRC-verifies a single Ogg page starting at `data[0]`, returning `(page, bytes_read)`.
pub fn parse_page(data: &[u8]) -> Result<(OggPage<'_>, usize), AudioError> {
    if data.len() < OGG_PAGE_HEADER_LEN {
        if data.len() >= 4 && &data[..4] != b"OggS" {
            return Err(AudioError::InvalidSignature);
        }
        return Err(AudioError::UnexpectedEof);
    }
    if &data[..4] != b"OggS" {
        return Err(AudioError::InvalidSignature);
    }
    let version = data[4];
    if version != 0 {
        return Err(AudioError::UnsupportedFormat);
    }
    let header_type = data[5];
    if (header_type & !FLAG_VALID_MASK) != 0 {
        return Err(AudioError::InvalidHeader);
    }
    let granule_position = u64::from_le_bytes([
        data[6], data[7], data[8], data[9], data[10], data[11], data[12], data[13],
    ]);
    let serial = u32::from_le_bytes([data[14], data[15], data[16], data[17]]);
    let sequence_number = u32::from_le_bytes([data[18], data[19], data[20], data[21]]);
    let crc = u32::from_le_bytes([data[22], data[23], data[24], data[25]]);
    let page_segments = usize::from(data[26]);

    let body_start = OGG_PAGE_HEADER_LEN + page_segments;
    if data.len() < body_start {
        return Err(AudioError::UnexpectedEof);
    }
    let segment_table = &data[OGG_PAGE_HEADER_LEN..body_start];
    let mut body_len = 0usize;
    for &seg in segment_table {
        body_len += usize::from(seg);
    }
    let total_len = body_start + body_len;
    if data.len() < total_len {
        return Err(AudioError::UnexpectedEof);
    }
    if page_crc32(&data[..total_len]) != crc {
        return Err(AudioError::ChecksumMismatch);
    }

    let page = OggPage {
        version,
        header_type,
        granule_position,
        serial,
        sequence_number,
        crc,
        segment_table,
        body: &data[body_start..total_len],
    };
    Ok((page, total_len))
}

/// Iterator yielding CRC-verified [`OggPage`] values from a byte slice.
#[derive(Clone, Debug)]
pub struct OggPageIter<'a> {
    data: &'a [u8],
}

impl<'a> OggPageIter<'a> {
    /// Creates an iterator starting at `data[0]`.
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data }
    }
}

impl<'a> Iterator for OggPageIter<'a> {
    type Item = Result<OggPage<'a>, AudioError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.data.is_empty() {
            return None;
        }
        match parse_page(self.data) {
            Ok((page, consumed)) => {
                self.data = &self.data[consumed..];
                Some(Ok(page))
            }
            Err(err) => {
                self.data = &[];
                Some(Err(err))
            }
        }
    }
}

/// A reassembled Ogg logical packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OggPacket {
    /// Logical bitstream serial number that produced this packet.
    pub serial: u32,
    /// Reassembled packet payload bytes.
    pub data: Vec<u8>,
    /// Granule position of the finishing page when this is the last packet completed on that page.
    pub granule_position: Option<u64>,
    /// `true` if this packet started on a beginning-of-stream page as its first packet.
    pub is_bos: bool,
    /// `true` if this packet was the last packet completed on an end-of-stream page.
    pub is_eos: bool,
}

enum PacketAssembly {
    Idle,
    Building { data: Vec<u8>, is_bos: bool },
}

struct StreamState {
    serial: u32,
    next_sequence: u32,
    assembly: PacketAssembly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderState {
    Reading,
    Finished,
}

/// Streaming Ogg demuxer that reassembles packets across lacing segments and multiple pages for
/// single-stream, chained, and multiplexed Ogg bitstreams.
pub struct OggPacketReader<'a> {
    pages: OggPageIter<'a>,
    limits: DecodeLimits,
    streams: Vec<StreamState>,
    pending: VecDeque<OggPacket>,
    buffered_bytes: usize,
    state: ReaderState,
}

impl<'a> OggPacketReader<'a> {
    /// Creates a packet reader using [`DecodeLimits::default`].
    #[inline]
    pub fn new(data: &'a [u8]) -> Self {
        Self::with_limits(data, DecodeLimits::default())
    }

    /// Creates a packet reader enforcing `limits.max_bytes` across buffered and in-flight packets.
    #[inline]
    pub fn with_limits(data: &'a [u8], limits: DecodeLimits) -> Self {
        Self {
            pages: OggPageIter::new(data),
            limits,
            streams: Vec::new(),
            pending: VecDeque::new(),
            buffered_bytes: 0,
            state: ReaderState::Reading,
        }
    }

    /// Returns the next completed [`OggPacket`], or `Ok(None)` at a clean end of stream.
    pub fn next_packet(&mut self) -> Result<Option<OggPacket>, AudioError> {
        loop {
            if let Some(pkt) = self.pending.pop_front() {
                self.buffered_bytes -= pkt.data.len();
                return Ok(Some(pkt));
            }
            if self.state == ReaderState::Finished {
                return Ok(None);
            }
            match self.pages.next() {
                Some(Ok(page)) => {
                    if let Err(err) = self.ingest_page(page) {
                        self.abort();
                        return Err(err);
                    }
                }
                Some(Err(err)) => {
                    self.abort();
                    return Err(err);
                }
                None => {
                    let has_incomplete = self
                        .streams
                        .iter()
                        .any(|s| !matches!(s.assembly, PacketAssembly::Idle));
                    self.abort();
                    if has_incomplete {
                        return Err(AudioError::UnexpectedEof);
                    }
                    return Ok(None);
                }
            }
        }
    }

    fn abort(&mut self) {
        self.state = ReaderState::Finished;
        self.pending.clear();
        self.streams.clear();
        self.buffered_bytes = 0;
    }

    fn ingest_page(&mut self, page: OggPage<'_>) -> Result<(), AudioError> {
        if page.is_continued() && page.is_bos() {
            return Err(AudioError::InvalidHeader);
        }
        let idx = match self.streams.iter().position(|s| s.serial == page.serial) {
            Some(i) => {
                if page.is_bos() || self.streams[i].next_sequence != page.sequence_number {
                    return Err(AudioError::InvalidChunk);
                }
                self.streams[i].next_sequence = self.streams[i].next_sequence.wrapping_add(1);
                i
            }
            None => {
                if !page.is_bos() || page.sequence_number != 0 {
                    return Err(AudioError::InvalidChunk);
                }
                if self.streams.len() >= MAX_OGG_STREAMS {
                    return Err(AudioError::UnsupportedFormat);
                }
                // Drop doubling slack before multiplexing so combined capacity stays <= max_bytes.
                for stream in &mut self.streams {
                    if let PacketAssembly::Building { data, .. } = &mut stream.assembly {
                        if data.capacity() > data.len() {
                            data.shrink_to_fit();
                        }
                    }
                }
                try_reserve_bounded(&mut self.streams, 1, MAX_OGG_STREAMS)?;
                self.streams.push(StreamState {
                    serial: page.serial,
                    next_sequence: 1,
                    assembly: PacketAssembly::Idle,
                });
                self.streams.len() - 1
            }
        };

        let is_building = matches!(self.streams[idx].assembly, PacketAssembly::Building { .. });
        if page.is_continued() != is_building {
            return Err(AudioError::InvalidChunk);
        }

        let completed_count = page.segment_table.iter().filter(|&&l| l < 255).count();
        self.pending
            .try_reserve_exact(completed_count)
            .map_err(|_| AudioError::OutOfMemory)?;

        let first_pending = self.pending.len();
        let mut is_first_on_bos = page.is_bos();
        let mut seg_idx = 0usize;
        let mut body_off = 0usize;

        while seg_idx < page.segment_table.len() {
            let chunk_start = body_off;
            let mut terminated = false;
            while let Some(&lacing) = page.segment_table.get(seg_idx) {
                seg_idx += 1;
                body_off += usize::from(lacing);
                if lacing < 255 {
                    terminated = true;
                    break;
                }
            }
            let chunk = &page.body[chunk_start..body_off];
            let next_buffered =
                self.buffered_bytes
                    .checked_add(chunk.len())
                    .ok_or(AudioError::MemoryLimitExceeded {
                        needed: None,
                        max: self.limits.max_bytes,
                    })?;
            self.limits.check_bytes(next_buffered)?;

            let prev = mem::replace(&mut self.streams[idx].assembly, PacketAssembly::Idle);
            let (mut data, is_bos) = match prev {
                PacketAssembly::Idle => {
                    let bos = is_first_on_bos;
                    is_first_on_bos = false;
                    let mut buf = Vec::new();
                    try_reserve_exact(&mut buf, chunk.len())?;
                    (buf, bos)
                }
                PacketAssembly::Building { mut data, is_bos } => {
                    if terminated || self.streams.len() > 1 {
                        try_reserve_exact(&mut data, chunk.len())?;
                    } else {
                        let max_packet = self.limits.max_bytes - (self.buffered_bytes - data.len());
                        try_reserve_bounded(&mut data, chunk.len(), max_packet)?;
                    }
                    (data, is_bos)
                }
            };
            data.extend_from_slice(chunk);
            self.buffered_bytes = next_buffered;

            if terminated {
                if data.capacity() > data.len() {
                    data.shrink_to_fit();
                }
                self.pending.push_back(OggPacket {
                    serial: page.serial,
                    data,
                    granule_position: None,
                    is_bos,
                    is_eos: false,
                });
            } else {
                self.streams[idx].assembly = PacketAssembly::Building { data, is_bos };
            }
        }

        if self.pending.len() > first_pending {
            if let Some(last) = self.pending.back_mut() {
                last.granule_position = page.granule();
                last.is_eos = page.is_eos();
            }
        }
        if page.is_eos() {
            if !matches!(self.streams[idx].assembly, PacketAssembly::Idle) {
                return Err(AudioError::InvalidChunk);
            }
            self.streams.swap_remove(idx);
        }
        Ok(())
    }
}
