//! RFC 3533 Ogg page framing, CRC-32 validation, multi-page packet reassembly, and stream
//! identification for Opus, Vorbis, and FLAC-in-Ogg.

mod ident;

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
const MAX_RETAINED_PACKET_CAP: usize = 256 * 1024;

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

/// A demuxed Ogg packet borrowing from `page.body` (single-page) or the stream's reusable buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BorrowedOggPacket<'a> {
    pub(crate) serial: u32,
    pub(crate) data: &'a [u8],
    pub(crate) granule_position: Option<u64>,
    pub(crate) is_bos: bool,
    pub(crate) is_eos: bool,
}

struct StreamState {
    serial: u32,
    next_sequence: u32,
    buf: Vec<u8>,
    in_progress: bool,
    is_bos: bool,
}

#[derive(Clone, Copy)]
struct ActivePage<'a> {
    page: OggPage<'a>,
    stream_idx: usize,
    seg_idx: usize,
    body_off: usize,
    last_end: usize,
    first_bos: bool,
}

#[derive(Clone, Copy)]
enum Payload<'a> {
    Slice(&'a [u8]),
    Buf(usize),
}

#[derive(Clone, Copy)]
struct PacketRef<'a> {
    serial: u32,
    payload: Payload<'a>,
    granule_position: Option<u64>,
    is_bos: bool,
    is_eos: bool,
}

/// Streaming Ogg demuxer that reassembles packets across lacing segments and multiple pages for
/// single-stream, chained, and multiplexed Ogg bitstreams.
pub struct OggPacketReader<'a> {
    pages: OggPageIter<'a>,
    limits: DecodeLimits,
    streams: Vec<StreamState>,
    active: Option<ActivePage<'a>>,
    pending_cleanup: Option<(usize, bool)>,
    buffered_bytes: usize,
    finished: bool,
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
            pages: OggPageIter::new(data), limits, streams: Vec::new(), active: None,
            pending_cleanup: None, buffered_bytes: 0, finished: false,
        }
    }

    /// Returns the next completed [`OggPacket`], or `Ok(None)` at a clean end of stream.
    pub fn next_packet(&mut self) -> Result<Option<OggPacket>, AudioError> {
        self.next_packet_matching(|_| true)
    }

    /// Returns the next completed packet as a borrowed view, or `Ok(None)` at a clean end of
    /// stream. Single-page packets slice the input directly; multi-page packets borrow the
    /// stream's reusable assembly buffer until the next read.
    pub(crate) fn next_packet_borrowed(
        &mut self,
    ) -> Result<Option<BorrowedOggPacket<'_>>, AudioError> {
        let Some(pkt) = self.advance_packet()? else { return Ok(None) };
        Ok(Some(self.borrow_packet(pkt)))
    }

    /// Skips non-matching packets without allocating and returns the first match as an owned
    /// [`OggPacket`], moving a multi-page assembly buffer without copying it twice.
    pub(crate) fn next_packet_matching(
        &mut self,
        mut predicate: impl FnMut(&BorrowedOggPacket<'_>) -> bool,
    ) -> Result<Option<OggPacket>, AudioError> {
        while let Some(pkt) = self.advance_packet()? {
            if !predicate(&self.borrow_packet(pkt)) {
                continue;
            }
            let data = match pkt.payload {
                Payload::Slice(slice) => {
                    let mut buf = Vec::new();
                    if let Err(err) = try_reserve_exact(&mut buf, slice.len()) {
                        self.abort();
                        return Err(err);
                    }
                    buf.extend_from_slice(slice);
                    buf
                }
                Payload::Buf(idx) => {
                    let mut buf = mem::take(&mut self.streams[idx].buf);
                    buf.shrink_to_fit();
                    self.cleanup_pending();
                    buf
                }
            };
            return Ok(Some(OggPacket {
                serial: pkt.serial, data, granule_position: pkt.granule_position,
                is_bos: pkt.is_bos, is_eos: pkt.is_eos,
            }));
        }
        Ok(None)
    }

    /// Releases idle and completed assembly-buffer capacity while keeping in-progress multi-page
    /// packets intact.
    pub(crate) fn release_idle_buffers(&mut self) {
        self.cleanup_pending();
        for stream in &mut self.streams {
            if !stream.in_progress {
                stream.buf.shrink_to_fit();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn retained_capacity(&self) -> usize {
        self.streams.iter().map(|s| s.buf.capacity()).sum()
    }

    #[inline]
    fn borrow_packet(&self, pkt: PacketRef<'a>) -> BorrowedOggPacket<'_> {
        let data = match pkt.payload {
            Payload::Slice(slice) => slice,
            Payload::Buf(idx) => self.streams[idx].buf.as_slice(),
        };
        BorrowedOggPacket {
            serial: pkt.serial, data, granule_position: pkt.granule_position,
            is_bos: pkt.is_bos, is_eos: pkt.is_eos,
        }
    }

    fn advance_packet(&mut self) -> Result<Option<PacketRef<'a>>, AudioError> {
        let res = self.advance_packet_inner();
        if res.is_err() {
            self.abort();
        }
        res
    }

    fn advance_packet_inner(&mut self) -> Result<Option<PacketRef<'a>>, AudioError> {
        self.cleanup_pending();
        loop {
            if let Some(active) = self.active.take() {
                if let Some(pkt) = self.step_active_page(active)? {
                    return Ok(Some(pkt));
                }
                continue;
            }
            if self.finished {
                return Ok(None);
            }
            match self.pages.next() {
                Some(page) => self.activate_page(page?)?,
                None => {
                    let incomplete = self.streams.iter().any(|s| s.in_progress);
                    self.abort();
                    return if incomplete { Err(AudioError::UnexpectedEof) } else { Ok(None) };
                }
            }
        }
    }

    fn cleanup_pending(&mut self) {
        let Some((idx, remove)) = self.pending_cleanup.take() else { return };
        if remove {
            self.streams.swap_remove(idx);
            return;
        }
        let mult = self.streams.len() > 1;
        let buf = &mut self.streams[idx].buf;
        buf.clear();
        if mult || buf.capacity() > MAX_RETAINED_PACKET_CAP {
            buf.shrink_to_fit();
        }
    }

    fn abort(&mut self) {
        self.finished = true;
        self.active = None;
        self.pending_cleanup = None;
        self.streams.clear();
        self.buffered_bytes = 0;
    }

    fn activate_page(&mut self, page: OggPage<'a>) -> Result<(), AudioError> {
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
                // Drop slack and retained idle buffers before multiplexing so capacity <= max_bytes.
                for stream in &mut self.streams {
                    stream.buf.shrink_to_fit();
                }
                try_reserve_bounded(&mut self.streams, 1, MAX_OGG_STREAMS)?;
                self.streams.push(StreamState {
                    serial: page.serial, next_sequence: 1,
                    buf: Vec::new(), in_progress: false, is_bos: false,
                });
                self.streams.len() - 1
            }
        };

        let is_building = self.streams[idx].in_progress;
        if page.is_continued() != is_building {
            return Err(AudioError::InvalidChunk);
        }
        // Validate per-chunk byte limits and EOS termination before yielding any packet on this
        // page so error ordering and `needed` counts match page-at-a-time ingestion.
        let mut probe_buffered = self.buffered_bytes;
        let (mut seg_idx, mut last_end, mut ends_unterminated) = (0usize, 0usize, is_building);
        while seg_idx < page.segment_table.len() {
            let (len, terminated) = next_lacing_chunk(page.segment_table, &mut seg_idx);
            probe_buffered = probe_buffered.checked_add(len).ok_or(
                AudioError::MemoryLimitExceeded { needed: None, max: self.limits.max_bytes },
            )?;
            self.limits.check_bytes(probe_buffered)?;
            ends_unterminated = !terminated;
            if terminated {
                last_end = seg_idx;
            }
        }
        if page.is_eos() && ends_unterminated {
            return Err(AudioError::InvalidChunk);
        }
        if !page.segment_table.is_empty() {
            self.active = Some(ActivePage {
                page, stream_idx: idx, seg_idx: 0, body_off: 0,
                last_end, first_bos: page.is_bos(),
            });
        } else if page.is_eos() {
            self.streams.swap_remove(idx);
        }
        Ok(())
    }

    fn step_active_page(&mut self, mut active: ActivePage<'a>) -> Result<Option<PacketRef<'a>>, AudioError> {
        let chunk_start = active.body_off;
        let (len, terminated) = next_lacing_chunk(active.page.segment_table, &mut active.seg_idx);
        active.body_off += len;
        let body = active.page.body;
        let chunk = &body[chunk_start..active.body_off];
        let at_page_end = active.seg_idx == active.page.segment_table.len();
        let (idx, is_eos_page) = (active.stream_idx, active.page.is_eos());

        if !terminated {
            let mult = self.streams.len() > 1;
            let stream = &mut self.streams[idx];
            if !stream.in_progress || mult {
                try_reserve_exact(&mut stream.buf, len)?;
            } else {
                let max_packet = self.limits.max_bytes - (self.buffered_bytes - stream.buf.len());
                try_reserve_bounded(&mut stream.buf, len, max_packet)?;
            }
            if !stream.in_progress {
                stream.in_progress = true;
                stream.is_bos = active.first_bos;
            }
            stream.buf.extend_from_slice(chunk);
            self.buffered_bytes += len;
            return Ok(None);
        }

        let (payload, is_bos) = if !self.streams[idx].in_progress {
            let is_bos = mem::take(&mut active.first_bos);
            if !at_page_end {
                self.active = Some(active);
            } else if is_eos_page {
                self.streams.swap_remove(idx);
            }
            (Payload::Slice(chunk), is_bos)
        } else {
            let stream = &mut self.streams[idx];
            try_reserve_exact(&mut stream.buf, len)?;
            self.buffered_bytes -= stream.buf.len();
            stream.buf.extend_from_slice(chunk);
            stream.in_progress = false;
            self.pending_cleanup = Some((idx, at_page_end && is_eos_page));
            if !at_page_end {
                self.active = Some(active);
            }
            (Payload::Buf(idx), mem::take(&mut stream.is_bos))
        };
        let is_last = active.seg_idx == active.last_end;
        Ok(Some(PacketRef {
            serial: active.page.serial, payload,
            granule_position: if is_last { active.page.granule() } else { None },
            is_bos, is_eos: is_last && is_eos_page,
        }))
    }
}

#[inline]
fn next_lacing_chunk(segs: &[u8], seg_idx: &mut usize) -> (usize, bool) {
    let mut len = 0usize;
    while let Some(&lacing) = segs.get(*seg_idx) {
        *seg_idx += 1;
        len += usize::from(lacing);
        if lacing < 255 {
            return (len, true);
        }
    }
    (len, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn page(flags: u8, granule: u64, serial: u32, seq: u32, segs: &[u8], body: &[u8]) -> Vec<u8> {
        assert_eq!(segs.iter().map(|&s| usize::from(s)).sum::<usize>(), body.len());
        let mut out = Vec::with_capacity(OGG_PAGE_HEADER_LEN + segs.len() + body.len());
        out.extend_from_slice(&[b'O', b'g', b'g', b'S', 0, flags]);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0, segs.len() as u8]);
        out.extend_from_slice(segs);
        out.extend_from_slice(body);
        let crc = crc32(&out);
        out[22..26].copy_from_slice(&crc.to_le_bytes());
        out
    }

    fn ptr_in_slice(haystack: &[u8], needle: &[u8]) -> bool {
        let r = haystack.as_ptr_range();
        needle.as_ptr() >= r.start && needle.as_ptr().wrapping_add(needle.len()) <= r.end
    }

    fn assert_parity(stream: &[u8], limits: DecodeLimits) {
        let mut owned = OggPacketReader::with_limits(stream, limits);
        let mut borrowed = OggPacketReader::with_limits(stream, limits);
        loop {
            let a = owned.next_packet().map(|o| o.map(|p| (p.serial, p.data, p.granule_position, p.is_bos, p.is_eos)));
            let b = borrowed.next_packet_borrowed().map(|o| o.map(|p| (p.serial, p.data.to_vec(), p.granule_position, p.is_bos, p.is_eos)));
            assert_eq!(b, a);
            if !matches!(a, Ok(Some(_))) { break; }
        }
    }

    #[test]
    fn single_page_borrows_and_multipage_reuses_buffer() {
        let s = page(FLAG_BOS | FLAG_EOS, 42, 1, 0, &[3, 0, 2], b"abcde");
        let mut r = OggPacketReader::new(&s);
        let mut seen = Vec::new();
        while let Some(p) = r.next_packet_borrowed().unwrap() {
            assert!(ptr_in_slice(&s, p.data));
            seen.push((p.data.to_vec(), p.granule_position, p.is_bos, p.is_eos));
        }
        assert_eq!(seen, vec![
            (b"abc".to_vec(), None, true, false),
            (Vec::new(), None, false, false),
            (b"de".to_vec(), Some(42), false, true),
        ]);
        assert_parity(&s, DecodeLimits::default());

        let multi = [
            page(FLAG_BOS, u64::MAX, 7, 0, &[255], &[1; 255]),
            page(FLAG_CONTINUED, u64::MAX, 7, 1, &[255], &[2; 255]),
            page(FLAG_CONTINUED, 100, 7, 2, &[20], &[3; 20]),
            page(0, u64::MAX, 7, 3, &[255], &[4; 255]),
            page(FLAG_CONTINUED | FLAG_EOS, 200, 7, 4, &[10], &[5; 10]),
            page(FLAG_BOS | FLAG_EOS, 300, 7, 0, &[3], b"end"),
        ].concat();
        let mut r = OggPacketReader::new(&multi);
        let p1_ptr = {
            let p = r.next_packet_borrowed().unwrap().unwrap();
            assert_eq!((p.data.len(), p.is_bos, p.is_eos, p.granule_position), (530, true, false, Some(100)));
            p.data.as_ptr()
        };
        let cap1 = r.streams[0].buf.capacity();
        let p2_ptr = {
            let p = r.next_packet_borrowed().unwrap().unwrap();
            assert_eq!((p.data.len(), p.is_bos, p.is_eos, p.granule_position), (265, false, true, Some(200)));
            p.data.as_ptr()
        };
        assert_eq!((p2_ptr, r.streams[0].buf.capacity()), (p1_ptr, cap1));
        assert!(ptr_in_slice(&multi, r.next_packet_borrowed().unwrap().unwrap().data));
        assert_eq!(r.next_packet_borrowed(), Ok(None));
        assert_parity(&multi, DecodeLimits::default());
    }

    #[test]
    fn mux_limits_eof_eos_and_spike_shrink() {
        let lim = |max_bytes| DecodeLimits { max_bytes, ..DecodeLimits::default() };
        let tail = [[8u8, 8].as_slice(), [6u8; 255].as_slice()].concat();
        let mux = [
            page(FLAG_BOS, u64::MAX, 10, 0, &[255], &[9; 255]),
            page(FLAG_BOS | FLAG_EOS, 50, 20, 0, &[0], &[]),
            page(FLAG_CONTINUED | FLAG_EOS, 99, 10, 1, &[2, 255, 0], &tail),
        ].concat();
        assert_parity(&mux, DecodeLimits::default());
        assert_parity(&mux, lim(256));
        let mut mr = OggPacketReader::new(&mux);
        assert_eq!(mr.next_packet_matching(|p| p.serial == 10).unwrap().unwrap().data.len(), 257);
        let last = mr.next_packet_borrowed().unwrap().unwrap();
        assert_eq!((last.data.len(), last.is_eos, last.granule_position), (255, true, Some(99)));
        assert!(ptr_in_slice(&mux, last.data));
        assert_eq!(mr.next_packet_borrowed(), Ok(None));

        let two = page(FLAG_BOS | FLAG_EOS, 1, 3, 0, &[60, 60], &[7; 120]);
        assert_eq!(OggPacketReader::with_limits(&two, lim(100)).next_packet_borrowed(), Err(AudioError::MemoryLimitExceeded { needed: Some(120), max: 100 }));
        let bad_eos = page(FLAG_BOS | FLAG_EOS, 1, 4, 0, &[4, 255], &[1; 259]);
        assert_eq!(OggPacketReader::new(&bad_eos).next_packet_borrowed(), Err(AudioError::InvalidChunk));
        let mut eof = OggPacketReader::new(&mux[..27 + 1 + 255]);
        assert_eq!(eof.next_packet_borrowed(), Err(AudioError::UnexpectedEof));
        assert_eq!(eof.next_packet_borrowed(), Ok(None));

        let full = vec![0u8; 255 * 255];
        let mut spike = page(FLAG_BOS, u64::MAX, 9, 0, &[255; 255], &full);
        for seq in 1..=3 { spike.extend_from_slice(&page(FLAG_CONTINUED, u64::MAX, 9, seq, &[255; 255], &full)); }
        let mut end_segs = [255u8; 11];
        end_segs[10] = 1;
        spike.extend_from_slice(&page(FLAG_CONTINUED, 1, 9, 4, &end_segs, &full[..2551]));
        spike.extend_from_slice(&page(0, 2, 9, 5, &[1], &[7]));
        let mut r = OggPacketReader::new(&spike);
        assert_eq!(r.next_packet_borrowed().unwrap().unwrap().data.len(), 262_651);
        assert!(r.streams[0].buf.capacity() > MAX_RETAINED_PACKET_CAP);
        assert_eq!(r.next_packet_borrowed().unwrap().unwrap().data, [7u8].as_slice());
        assert_eq!(r.streams[0].buf.capacity(), 0);
    }

    #[test]
    fn next_packet_matching_skips_multipage_eos_and_releases_mid_page() {
        let lim = DecodeLimits { max_bytes: 265, ..DecodeLimits::default() };
        let chained = [
            page(FLAG_BOS, u64::MAX, 7, 0, &[255], &[1; 255]),
            page(FLAG_CONTINUED | FLAG_EOS, 100, 7, 1, &[10], &[2; 10]),
            page(FLAG_BOS, u64::MAX, 7, 0, &[255], &[3; 255]),
            page(FLAG_CONTINUED | FLAG_EOS, 200, 7, 1, &[10], &[4; 10]),
        ]
        .concat();
        let mut r = OggPacketReader::with_limits(&chained, lim);
        let second = r.next_packet_matching(|p| p.granule_position == Some(200)).unwrap().unwrap();
        assert_eq!((second.serial, second.data.len(), second.is_bos, second.is_eos), (7, 265, true, true));
        assert_eq!((&second.data[..255], &second.data[255..]), ([3u8; 255].as_slice(), [4u8; 10].as_slice()));
        assert_eq!((r.buffered_bytes, r.retained_capacity(), r.streams.len()), (0, 0, 0));
        assert_eq!(r.next_packet_borrowed(), Ok(None));

        let mid = [
            page(FLAG_BOS, u64::MAX, 5, 0, &[255], &[9; 255]),
            page(FLAG_CONTINUED | FLAG_EOS, 10, 5, 1, &[5, 2], &[8, 8, 8, 8, 8, 7, 6]),
        ]
        .concat();
        let mut mr = OggPacketReader::new(&mid);
        assert_eq!(mr.next_packet_borrowed().unwrap().unwrap().data.len(), 260);
        assert!(mr.retained_capacity() >= 260);
        mr.release_idle_buffers();
        assert_eq!(mr.retained_capacity(), 0);
        assert_eq!(mr.next_packet_borrowed().unwrap().unwrap().data, [7u8, 6].as_slice());
        assert_eq!(mr.next_packet_borrowed(), Ok(None));
    }
}
