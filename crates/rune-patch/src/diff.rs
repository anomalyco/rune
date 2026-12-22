//! Binary diff generation and `bidiff` 1.0.0 control-record encoding.

use alloc::vec::Vec;
use core::marker::PhantomData;

use crate::error::PatchError;
use crate::patch::{HEADER_LEN, MAGIC, VERSION};
use crate::suffix::SuffixArray;
use crate::varint::{MAX_VARINT_LEN, encode_i64, encode_u64};

/// A matched differential `add` run followed by a literal `copy` run in the target buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    /// Starting byte offset in `old` for the differential `add` run.
    pub add_old_start: usize,
    /// Starting byte offset in `new` for the differential `add` run.
    pub add_new_start: usize,
    /// Byte length of the differential `add` run.
    pub add_length: usize,
    /// Exclusive ending byte offset in `new` of the literal `copy` run.
    pub copy_end: usize,
}

impl Match {
    /// Starting byte offset in `new` of the literal `copy` run (`add_new_start + add_length`).
    #[inline]
    pub const fn copy_start(&self) -> usize {
        self.add_new_start + self.add_length
    }
}

/// One wire-level `bidiff` / `bipatch` control record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control<'a> {
    /// Differential bytes (`new[i].wrapping_sub(old[i])`).
    pub add: &'a [u8],
    /// Literal bytes copied verbatim after `add`.
    pub copy: &'a [u8],
    /// Relative adjustment to the base cursor applied after `add`.
    pub seek: i64,
}

/// Parameters controlling [`diff_matches`] and [`diff_with_params`].
///
/// Mirrors `bidiff::DiffParams` for drop-in compatibility. Suffix sorting always runs
/// deterministically on the calling thread without external parallelism; `sort_partitions` is
/// validated (`>= 1`) and `scan_chunk_size` partitions scanning of `new` sequentially when set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffParams {
    sort_partitions: usize,
    scan_chunk_size: Option<usize>,
}

impl DiffParams {
    /// Validates and constructs new diff parameters.
    ///
    /// Returns [`PatchError::InvalidParams`] if `sort_partitions == 0` or
    /// `scan_chunk_size == Some(0)`.
    pub fn new(sort_partitions: usize, scan_chunk_size: Option<usize>) -> Result<Self, PatchError> {
        if sort_partitions == 0 || scan_chunk_size == Some(0) {
            return Err(PatchError::InvalidParams);
        }
        Ok(Self {
            sort_partitions,
            scan_chunk_size,
        })
    }

    /// Returns the validated `sort_partitions` setting.
    #[inline]
    pub const fn sort_partitions(&self) -> usize {
        self.sort_partitions
    }

    /// Returns the optional scan chunk size applied to `new`.
    #[inline]
    pub const fn scan_chunk_size(&self) -> Option<usize> {
        self.scan_chunk_size
    }
}

impl Default for DiffParams {
    #[inline]
    fn default() -> Self {
        Self {
            sort_partitions: 1,
            scan_chunk_size: None,
        }
    }
}

/// Writes the 8-byte `bidiff` 1.0.0 header and [`Control`] records into a `Vec<u8>`.
pub struct Writer<'a> {
    out: &'a mut Vec<u8>,
}

impl<'a> Writer<'a> {
    /// Appends the `MAGIC` + `VERSION` header to `out` and returns a writer positioned after it.
    pub fn new(out: &'a mut Vec<u8>) -> Result<Self, PatchError> {
        out.try_reserve(HEADER_LEN)
            .map_err(|_| PatchError::OutOfMemory)?;
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&VERSION.to_le_bytes());
        Ok(Self { out })
    }

    /// Encodes and appends one [`Control`] record using fallible reservation.
    pub fn write(&mut self, control: &Control<'_>) -> Result<(), PatchError> {
        self.write_payload(AddPayload::Slice(control.add), control.copy, control.seek)
    }

    fn write_payload(&mut self, add: AddPayload<'_>, copy: &[u8], seek: i64) -> Result<(), PatchError> {
        let add_len = add.len();
        let (mut add_hdr, mut copy_hdr, mut seek_hdr) =
            ([0u8; MAX_VARINT_LEN], [0u8; MAX_VARINT_LEN], [0u8; MAX_VARINT_LEN]);
        let add_hdr_len = encode_u64(add_len as u64, &mut add_hdr);
        let copy_hdr_len = encode_u64(copy.len() as u64, &mut copy_hdr);
        let seek_hdr_len = encode_i64(seek, &mut seek_hdr);
        let total = add_hdr_len
            .checked_add(add_len)
            .and_then(|n| n.checked_add(copy_hdr_len))
            .and_then(|n| n.checked_add(copy.len()))
            .and_then(|n| n.checked_add(seek_hdr_len))
            .ok_or(PatchError::OutOfMemory)?;
        self.out.try_reserve(total).map_err(|_| PatchError::OutOfMemory)?;

        self.out.extend_from_slice(&add_hdr[..add_hdr_len]);
        match add {
            AddPayload::Slice(bytes) => self.out.extend_from_slice(bytes),
            AddPayload::Diff { old, new } if add_len > 0 => {
                let start = self.out.len();
                self.out.resize(start + add_len, 0);
                sub_bytes_into(&mut self.out[start..start + add_len], new, old);
            }
            AddPayload::Diff { .. } => {}
            AddPayload::Zeros(n) => {
                let end = self.out.len() + n;
                self.out.resize(end, 0);
            }
        }
        self.out.extend_from_slice(&copy_hdr[..copy_hdr_len]);
        self.out.extend_from_slice(copy);
        self.out.extend_from_slice(&seek_hdr[..seek_hdr_len]);
        Ok(())
    }

    /// Returns the underlying output buffer.
    #[inline]
    pub fn into_inner(self) -> &'a mut Vec<u8> {
        self.out
    }
}

enum AddPayload<'a> {
    Slice(&'a [u8]),
    Diff { old: &'a [u8], new: &'a [u8] },
    Zeros(usize),
}

impl AddPayload<'_> {
    #[inline]
    fn len(&self) -> usize {
        match *self {
            Self::Slice(b) => b.len(),
            Self::Diff { old, new } => {
                debug_assert_eq!(old.len(), new.len());
                new.len()
            }
            Self::Zeros(n) => n,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TranslatorState {
    /// No control emitted yet; base cursor is at byte 0.
    Initial,
    /// One match is buffered awaiting either the next match (for its seek delta) or `close`.
    Pending(Match),
    /// A prior control emission started and failed; no match is buffered.
    Empty,
}

/// Converts a sequence of contiguous [`Match`] spans into [`Control`] records with relative
/// `seek` offsets. If the very first match starts at `add_old_start > 0`, an initial seek-only
/// control (`add = []`, `copy = []`, `seek = add_old_start`) is emitted first so `bipatch`'s base
/// cursor advances before applying the differential. Call [`Translator::close`] to flush the final
/// buffered match.
pub struct Translator<'a, F, E> {
    old: &'a [u8],
    new: &'a [u8],
    buf: Vec<u8>,
    state: TranslatorState,
    on_control: F,
    _error: PhantomData<fn() -> E>,
}

impl<'a, F, E> Translator<'a, F, E>
where
    F: FnMut(&Control<'_>) -> Result<(), E>,
    E: From<PatchError>,
{
    /// Creates a new translator emitting controls for `old` -> `new` into `on_control`.
    pub fn new(old: &'a [u8], new: &'a [u8], on_control: F) -> Self {
        Self {
            old,
            new,
            buf: Vec::new(),
            state: TranslatorState::Initial,
            on_control,
            _error: PhantomData,
        }
    }

    /// Validates `m`, flushes the previously buffered match (or emits an initial seek-only control
    /// when the first match begins at `add_old_start > 0`), and buffers `m`'s differential bytes.
    pub fn translate(&mut self, m: Match) -> Result<(), E> {
        validate_match(&m, self.old.len(), self.new.len())?;
        match self.state {
            TranslatorState::Initial => {
                ensure_buf_capacity(&mut self.buf, m.add_length)?;
                if m.add_old_start > 0 {
                    let seek = checked_seek(0, m.add_old_start)?;
                    self.state = TranslatorState::Empty;
                    (self.on_control)(&Control { add: &[], copy: &[], seek })?;
                }
            }
            TranslatorState::Pending(pm) => {
                self.state = TranslatorState::Empty;
                self.emit_control(pm, Some(&m))?;
            }
            TranslatorState::Empty => {}
        }
        if m.add_length > 0 {
            // Retain high-water length so previously initialized bytes are not re-zeroed;
            // `sub_bytes_into` overwrites `0..m.add_length` unconditionally.
            if m.add_length > self.buf.len() {
                ensure_buf_capacity(&mut self.buf, m.add_length)?;
                self.buf.resize(m.add_length, 0);
            }
            let old_slice = &self.old[m.add_old_start..m.add_old_start + m.add_length];
            let new_slice = &self.new[m.add_new_start..m.add_new_start + m.add_length];
            sub_bytes_into(&mut self.buf[..m.add_length], new_slice, old_slice);
        }
        self.state = TranslatorState::Pending(m);
        Ok(())
    }

    /// Flushes the final buffered match (if any) with `seek = 0`.
    pub fn close(mut self) -> Result<(), E> {
        match self.state {
            TranslatorState::Initial | TranslatorState::Empty => Ok(()),
            TranslatorState::Pending(pm) => {
                self.state = TranslatorState::Empty;
                self.emit_control(pm, None)
            }
        }
    }

    fn emit_control(&mut self, pm: Match, next: Option<&Match>) -> Result<(), E> {
        let seek = match_seek(pm, next)?;
        (self.on_control)(&Control {
            add: &self.buf[..pm.add_length],
            copy: &self.new[pm.copy_start()..pm.copy_end],
            seek,
        })
    }
}

#[inline]
fn ensure_buf_capacity(buf: &mut Vec<u8>, needed: usize) -> Result<(), PatchError> {
    if let Some(extra) = needed.checked_sub(buf.len()) {
        if extra > 0 {
            buf.try_reserve(extra).map_err(|_| PatchError::OutOfMemory)?;
        }
    }
    Ok(())
}

#[inline]
fn match_seek(pm: Match, next: Option<&Match>) -> Result<i64, PatchError> {
    match next {
        Some(nm) => checked_seek(pm.add_old_start + pm.add_length, nm.add_old_start),
        None => Ok(0),
    }
}

/// Streams [`Match`] spans straight into a [`Writer`], computing diff bytes in place in `out`
/// without allocating `Translator.buf`.
struct DirectTranslator<'a, 'b> {
    old: &'a [u8],
    new: &'a [u8],
    state: TranslatorState,
    writer: Writer<'b>,
}

impl<'a, 'b> DirectTranslator<'a, 'b> {
    fn new(old: &'a [u8], new: &'a [u8], writer: Writer<'b>) -> Self {
        Self { old, new, state: TranslatorState::Initial, writer }
    }

    fn translate(&mut self, m: Match) -> Result<(), PatchError> {
        validate_match(&m, self.old.len(), self.new.len())?;
        match self.state {
            TranslatorState::Initial if m.add_old_start > 0 => {
                let seek = checked_seek(0, m.add_old_start)?;
                self.state = TranslatorState::Empty;
                self.writer.write_payload(AddPayload::Slice(&[]), &[], seek)?;
            }
            TranslatorState::Pending(pm) => {
                self.state = TranslatorState::Empty;
                self.emit_control(pm, Some(&m))?;
            }
            TranslatorState::Initial | TranslatorState::Empty => {}
        }
        self.state = TranslatorState::Pending(m);
        Ok(())
    }

    fn close(mut self) -> Result<(), PatchError> {
        if let TranslatorState::Pending(pm) = self.state {
            return self.emit_control(pm, None);
        }
        Ok(())
    }

    fn emit_control(&mut self, pm: Match, next: Option<&Match>) -> Result<(), PatchError> {
        let seek = match_seek(pm, next)?;
        let old = &self.old[pm.add_old_start..pm.add_old_start + pm.add_length];
        let new = &self.new[pm.add_new_start..pm.add_new_start + pm.add_length];
        self.writer.write_payload(
            AddPayload::Diff { old, new },
            &self.new[pm.copy_start()..pm.copy_end],
            seek,
        )
    }
}

fn validate_match(m: &Match, old_len: usize, new_len: usize) -> Result<(), PatchError> {
    if m.add_old_start > old_len || m.add_length > old_len - m.add_old_start {
        return Err(PatchError::InvalidMatch);
    }
    if m.add_new_start > new_len || m.add_length > new_len - m.add_new_start {
        return Err(PatchError::InvalidMatch);
    }
    let copy_start = m.add_new_start + m.add_length;
    if copy_start > m.copy_end || m.copy_end > new_len {
        return Err(PatchError::InvalidMatch);
    }
    Ok(())
}

#[inline]
fn checked_seek(from: usize, to: usize) -> Result<i64, PatchError> {
    if to >= from {
        i64::try_from(to - from).map_err(|_| PatchError::SeekOutOfBounds)
    } else {
        let pos = i64::try_from(from - to).map_err(|_| PatchError::SeekOutOfBounds)?;
        pos.checked_neg().ok_or(PatchError::SeekOutOfBounds)
    }
}

/// Computes a `bidiff` 1.0.0 binary diff transforming `old` into `new` with default parameters.
pub fn diff(old: &[u8], new: &[u8]) -> Result<Vec<u8>, PatchError> {
    diff_with_params(old, new, &DiffParams::default())
}

/// Computes a `bidiff` 1.0.0 binary diff transforming `old` into `new` with explicit `params`.
pub fn diff_with_params(
    old: &[u8],
    new: &[u8],
    params: &DiffParams,
) -> Result<Vec<u8>, PatchError> {
    let mut out = Vec::new();
    diff_into_with_params(old, new, params, &mut out)?;
    Ok(out)
}

/// Appends a `bidiff` 1.0.0 binary diff transforming `old` into `new` into `out`.
pub fn diff_into(old: &[u8], new: &[u8], out: &mut Vec<u8>) -> Result<(), PatchError> {
    diff_into_with_params(old, new, &DiffParams::default(), out)
}

/// Appends a `bidiff` 1.0.0 binary diff transforming `old` into `new` into `out` using `params`.
/// On error, `out` is truncated back to its original length.
pub fn diff_into_with_params(
    old: &[u8],
    new: &[u8],
    params: &DiffParams,
    out: &mut Vec<u8>,
) -> Result<(), PatchError> {
    let out_base = out.len();
    let res = diff_into_inner(old, new, params, out);
    if res.is_err() {
        out.truncate(out_base);
    }
    res
}

fn diff_into_inner(
    old: &[u8],
    new: &[u8],
    params: &DiffParams,
    out: &mut Vec<u8>,
) -> Result<(), PatchError> {
    let mut writer = Writer::new(out)?;
    if new.is_empty() {
        return Ok(());
    }
    if old.is_empty() {
        return writer.write_payload(AddPayload::Slice(&[]), new, 0);
    }
    if old == new {
        return writer.write_payload(AddPayload::Zeros(new.len()), &[], 0);
    }
    let mut translator = DirectTranslator::new(old, new, writer);
    diff_matches_inner(old, new, params, |m| translator.translate(m))?;
    translator.close()
}

/// Streams `bsdiff`-style [`Match`] spans covering `0..new.len()` against `old`.
pub fn diff_matches<F, E>(
    old: &[u8],
    new: &[u8],
    params: &DiffParams,
    mut on_match: F,
) -> Result<(), E>
where
    F: FnMut(Match) -> Result<(), E>,
    E: From<PatchError>,
{
    if new.is_empty() {
        return Ok(());
    }
    if old.is_empty() {
        return on_match(Match {
            add_old_start: 0,
            add_new_start: 0,
            add_length: 0,
            copy_end: new.len(),
        });
    }
    if old == new {
        return on_match(Match {
            add_old_start: 0,
            add_new_start: 0,
            add_length: new.len(),
            copy_end: new.len(),
        });
    }
    diff_matches_inner(old, new, params, on_match)
}

fn diff_matches_inner<F, E>(old: &[u8], new: &[u8], params: &DiffParams, mut on_match: F) -> Result<(), E>
where
    F: FnMut(Match) -> Result<(), E>,
    E: From<PatchError>,
{
    let sa = SuffixArray::new(old)?;
    if let Some(chunk_size) = params.scan_chunk_size {
        let mut offset = 0usize;
        for chunk in new.chunks(chunk_size) {
            for mut m in BsdiffIterator::new(old, chunk, &sa) {
                m.add_new_start += offset;
                m.copy_end += offset;
                on_match(m)?;
            }
            offset += chunk.len();
        }
    } else {
        for m in BsdiffIterator::new(old, new, &sa) {
            on_match(m)?;
        }
    }
    Ok(())
}

struct BsdiffIterator<'a> {
    scan: usize,
    pos: usize,
    length: usize,
    lastscan: usize,
    lastpos: usize,
    lastoffset: isize,
    old: &'a [u8],
    new: &'a [u8],
    sa: &'a SuffixArray<'a>,
}

impl<'a> BsdiffIterator<'a> {
    fn new(old: &'a [u8], new: &'a [u8], sa: &'a SuffixArray<'a>) -> Self {
        Self {
            scan: 0,
            pos: 0,
            length: 0,
            lastscan: 0,
            lastpos: 0,
            lastoffset: 0,
            old,
            new,
            sa,
        }
    }

    #[inline]
    fn matches_at_offset(&self, new_idx: usize) -> bool {
        new_idx
            .checked_add_signed(self.lastoffset)
            .and_then(|oi| self.old.get(oi))
            .is_some_and(|&ob| ob == self.new[new_idx])
    }
}

impl Iterator for BsdiffIterator<'_> {
    type Item = Match;

    fn next(&mut self) -> Option<Self::Item> {
        let old_len = self.old.len();
        let new_len = self.new.len();

        while self.scan < new_len {
            let mut oldscore = 0usize;
            self.scan += self.length;
            let mut scsc = self.scan;
            let mut next_probe = self.scan;

            while self.scan < new_len {
                if self.scan >= next_probe {
                    let (pos, len) = self.sa.longest_match(&self.new[self.scan..]);
                    self.pos = pos;
                    self.length = len;
                    // Reuse the matched suffix until halfway through `len` (or end-of-input if it
                    // already spans to `new_len`) so near-tied repetitive regions avoid `O(n^2)`
                    // suffix-array re-probing.
                    next_probe = if self.scan + len == new_len {
                        new_len
                    } else {
                        self.scan + (len / 2).max(1)
                    };
                }

                let match_end = self.scan + self.length;
                if scsc < match_end {
                    oldscore += count_matches_at_offset(self.old, self.new, scsc, match_end, self.lastoffset);
                    scsc = match_end;
                }

                let same_length = self.length == oldscore && self.length != 0;
                let significantly_better = self.length > oldscore.saturating_add(8);
                if same_length || significantly_better {
                    break;
                }

                if self.matches_at_offset(self.scan) {
                    oldscore -= 1;
                }
                self.scan += 1;
                if self.scan < next_probe {
                    self.pos += 1;
                    self.length -= 1;
                }
            }

            let done_scanning = self.scan == new_len;
            if self.length != oldscore || done_scanning {
                let max_fwd = (self.scan - self.lastscan).min(old_len - self.lastpos);
                let mut lenf = best_extension(
                    &self.old[self.lastpos..self.lastpos + max_fwd],
                    &self.new[self.lastscan..self.lastscan + max_fwd],
                    false,
                );
                let mut lenb = if done_scanning {
                    0
                } else {
                    let max_bwd = (self.scan - self.lastscan).min(self.pos);
                    best_extension(
                        &self.old[self.pos - max_bwd..self.pos],
                        &self.new[self.scan - max_bwd..self.scan],
                        true,
                    )
                };
                if self.lastscan + lenf > self.scan - lenb {
                    let overlap = (self.lastscan + lenf) - (self.scan - lenb);
                    let (bwd_new, fwd_old, bwd_old) =
                        (self.scan - lenb, self.lastpos + (lenf - overlap), self.pos - lenb);
                    let lens = best_overlap_split(
                        &self.new[bwd_new..bwd_new + overlap],
                        &self.old[fwd_old..fwd_old + overlap],
                        &self.old[bwd_old..bwd_old + overlap],
                    );
                    lenf = lenf - overlap + lens;
                    lenb -= lens;
                }

                let m = Match {
                    add_old_start: self.lastpos,
                    add_new_start: self.lastscan,
                    add_length: lenf,
                    copy_end: self.scan - lenb,
                };
                self.lastscan = self.scan - lenb;
                self.lastpos = self.pos - lenb;
                self.lastoffset = self.pos as isize - self.scan as isize;
                return Some(m);
            }
        }

        None
    }
}

const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SWAR_HI1: u64 = 0x8080_8080_8080_8080;

/// Subtracts eight packed `u8` lanes modulo 256 (`a - b`) without cross-lane borrow.
#[inline]
const fn swar_wrapping_sub_bytes(a: u64, b: u64) -> u64 {
    let lo = (a & SWAR_LO7).wrapping_add(SWAR_HI1).wrapping_sub(b & SWAR_LO7);
    lo ^ ((a ^ !b) & SWAR_HI1)
}

/// Sets bit 7 (`0x80`) in each byte lane where `a` and `b` match and clears all other bits.
#[inline]
const fn swar_equal_mask(a: u64, b: u64) -> u64 {
    let diff = a ^ b;
    !((diff & SWAR_LO7).wrapping_add(SWAR_LO7) | diff | SWAR_LO7)
}

/// Counts equal byte lanes across two packed 8-byte words (`0..=8`).
#[inline]
const fn swar_count_equal_bytes(a: u64, b: u64) -> u32 {
    swar_equal_mask(a, b).count_ones()
}

/// Writes `new[i].wrapping_sub(old[i])` into `dst[i]` across 8-byte SWAR lanes plus scalar tail,
/// unconditionally overwriting every byte of `dst`.
fn sub_bytes_into(dst: &mut [u8], new: &[u8], old: &[u8]) {
    debug_assert!(dst.len() == new.len() && new.len() == old.len());
    let (dst_chunks, dst_tail) = dst.as_chunks_mut::<8>();
    let (new_chunks, new_tail) = new.as_chunks::<8>();
    let (old_chunks, old_tail) = old.as_chunks::<8>();
    for ((dc, nc), oc) in dst_chunks.iter_mut().zip(new_chunks.iter()).zip(old_chunks.iter()) {
        *dc = swar_wrapping_sub_bytes(u64::from_ne_bytes(*nc), u64::from_ne_bytes(*oc)).to_ne_bytes();
    }
    for ((db, &nb), &ob) in dst_tail.iter_mut().zip(new_tail.iter()).zip(old_tail.iter()) {
        *db = nb.wrapping_sub(ob);
    }
}

/// Counts matching bytes for `new_idx in start..end` where `old[new_idx + offset]` is in bounds.
fn count_matches_at_offset(old: &[u8], new: &[u8], start: usize, end: usize, offset: isize) -> usize {
    let (new_start, old_start) = if offset >= 0 {
        let Some(oi) = start.checked_add(offset as usize) else {
            return 0;
        };
        (start, oi)
    } else {
        let neg = offset.unsigned_abs();
        let ns = start.max(neg);
        (ns, ns - neg)
    };
    if new_start >= end || old_start >= old.len() {
        return 0;
    }
    let overlap = (end - new_start).min(old.len() - old_start);
    let (old_chunks, old_tail) = old[old_start..old_start + overlap].as_chunks::<8>();
    let (new_chunks, new_tail) = new[new_start..new_start + overlap].as_chunks::<8>();
    let mut count = 0usize;
    for (oc, nc) in old_chunks.iter().zip(new_chunks.iter()) {
        let (ow, nw) = (u64::from_ne_bytes(*oc), u64::from_ne_bytes(*nc));
        count += if ow == nw { 8 } else { swar_count_equal_bytes(ow, nw) as usize };
    }
    for (&ob, &nb) in old_tail.iter().zip(new_tail.iter()) {
        count += usize::from(ob == nb);
    }
    count
}

#[derive(Default)]
struct ExtScore {
    score: isize,
    best: isize,
    best_len: usize,
}

impl ExtScore {
    #[inline]
    fn step(&mut self, delta: isize, len: usize) {
        self.score += delta;
        if self.score > self.best {
            self.best = self.score;
            self.best_len = len;
        }
    }

    #[inline]
    fn chunk(&mut self, base: usize, oc: &[u8; 8], nc: &[u8; 8], rev: bool) {
        let (ow, nw) = (u64::from_ne_bytes(*oc), u64::from_ne_bytes(*nc));
        if ow == nw {
            self.step(8, base + 8);
            return;
        }
        let eq = swar_count_equal_bytes(ow, nw) as isize;
        // Any intermediate peak inside 8 bytes is at most `score + eq` (all matches first).
        if self.score + eq <= self.best {
            self.score += 2 * eq - 8;
            return;
        }
        if rev {
            for (k, (&ob, &nb)) in oc.iter().rev().zip(nc.iter().rev()).enumerate() {
                self.step(if ob == nb { 1 } else { -1 }, base + k + 1);
            }
        } else {
            for (k, (&ob, &nb)) in oc.iter().zip(nc.iter()).enumerate() {
                self.step(if ob == nb { 1 } else { -1 }, base + k + 1);
            }
        }
    }
}

/// Returns the smallest prefix (or suffix when `rev`) length maximizing `(#equal - #diff)`.
fn best_extension(old: &[u8], new: &[u8], rev: bool) -> usize {
    debug_assert_eq!(old.len(), new.len());
    let mut st = ExtScore::default();
    if rev {
        let (old_head, old_chunks) = old.as_rchunks::<8>();
        let (new_head, new_chunks) = new.as_rchunks::<8>();
        for (i, (oc, nc)) in old_chunks.iter().rev().zip(new_chunks.iter().rev()).enumerate() {
            st.chunk(i * 8, oc, nc, true);
        }
        let base = old_chunks.len() * 8;
        for (k, (&ob, &nb)) in old_head.iter().rev().zip(new_head.iter().rev()).enumerate() {
            st.step(if ob == nb { 1 } else { -1 }, base + k + 1);
        }
    } else {
        let (old_chunks, old_tail) = old.as_chunks::<8>();
        let (new_chunks, new_tail) = new.as_chunks::<8>();
        for (i, (oc, nc)) in old_chunks.iter().zip(new_chunks.iter()).enumerate() {
            st.chunk(i * 8, oc, nc, false);
        }
        let base = old_chunks.len() * 8;
        for (k, (&ob, &nb)) in old_tail.iter().zip(new_tail.iter()).enumerate() {
            st.step(if ob == nb { 1 } else { -1 }, base + k + 1);
        }
    }
    st.best_len
}

/// Returns the smallest split index maximizing `#(new == fwd_old) - #(new == bwd_old)`.
fn best_overlap_split(new: &[u8], fwd_old: &[u8], bwd_old: &[u8]) -> usize {
    debug_assert!(new.len() == fwd_old.len() && new.len() == bwd_old.len());
    let (new_chunks, new_tail) = new.as_chunks::<8>();
    let (fwd_chunks, fwd_tail) = fwd_old.as_chunks::<8>();
    let (bwd_chunks, bwd_tail) = bwd_old.as_chunks::<8>();
    let mut st = ExtScore::default();
    for (i, ((nc, fc), bc)) in new_chunks.iter().zip(fwd_chunks.iter()).zip(bwd_chunks.iter()).enumerate() {
        let (fw, bw) = (u64::from_ne_bytes(*fc), u64::from_ne_bytes(*bc));
        if fw == bw {
            continue;
        }
        let nw = u64::from_ne_bytes(*nc);
        let (fwd_eq, bwd_eq) = (swar_equal_mask(nw, fw), swar_equal_mask(nw, bw));
        let plus = (fwd_eq & !bwd_eq).count_ones() as isize;
        let minus = (bwd_eq & !fwd_eq).count_ones() as isize;
        if st.score + plus <= st.best {
            st.score += plus - minus;
            continue;
        }
        let base = i * 8;
        for (k, ((&nb, &fb), &bb)) in nc.iter().zip(fc.iter()).zip(bc.iter()).enumerate() {
            st.step(isize::from(nb == fb) - isize::from(nb == bb), base + k + 1);
        }
    }
    let base = new_chunks.len() * 8;
    for (k, ((&nb, &fb), &bb)) in new_tail.iter().zip(fwd_tail.iter()).zip(bwd_tail.iter()).enumerate() {
        st.step(isize::from(nb == fb) - isize::from(nb == bb), base + k + 1);
    }
    st.best_len
}

#[cfg(test)]
#[path = "diff_fast_tests.rs"]
mod diff_fast_tests;
