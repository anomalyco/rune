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
        let mut add_hdr = [0u8; MAX_VARINT_LEN];
        let add_hdr_len = encode_u64(control.add.len() as u64, &mut add_hdr);
        let mut copy_hdr = [0u8; MAX_VARINT_LEN];
        let copy_hdr_len = encode_u64(control.copy.len() as u64, &mut copy_hdr);
        let mut seek_hdr = [0u8; MAX_VARINT_LEN];
        let seek_hdr_len = encode_i64(control.seek, &mut seek_hdr);

        let total = add_hdr_len
            .checked_add(control.add.len())
            .and_then(|n| n.checked_add(copy_hdr_len))
            .and_then(|n| n.checked_add(control.copy.len()))
            .and_then(|n| n.checked_add(seek_hdr_len))
            .ok_or(PatchError::OutOfMemory)?;
        self.out
            .try_reserve(total)
            .map_err(|_| PatchError::OutOfMemory)?;

        self.out.extend_from_slice(&add_hdr[..add_hdr_len]);
        self.out.extend_from_slice(control.add);
        self.out.extend_from_slice(&copy_hdr[..copy_hdr_len]);
        self.out.extend_from_slice(control.copy);
        self.out.extend_from_slice(&seek_hdr[..seek_hdr_len]);
        Ok(())
    }

    /// Returns the underlying output buffer.
    #[inline]
    pub fn into_inner(self) -> &'a mut Vec<u8> {
        self.out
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
                self.buf.clear();
                if self.buf.capacity() < m.add_length {
                    self.buf
                        .try_reserve(m.add_length)
                        .map_err(|_| PatchError::OutOfMemory)?;
                }
                if m.add_old_start > 0 {
                    let seek = checked_seek(0, m.add_old_start)?;
                    self.state = TranslatorState::Empty;
                    (self.on_control)(&Control {
                        add: &[],
                        copy: &[],
                        seek,
                    })?;
                }
            }
            TranslatorState::Pending(pm) => {
                self.state = TranslatorState::Empty;
                self.emit_control(pm, Some(&m))?;
            }
            TranslatorState::Empty => {}
        }

        self.buf.clear();
        if self.buf.capacity() < m.add_length {
            self.buf
                .try_reserve(m.add_length)
                .map_err(|_| PatchError::OutOfMemory)?;
        }
        self.buf.resize(m.add_length, 0);
        let old_slice = &self.old[m.add_old_start..m.add_old_start + m.add_length];
        let new_slice = &self.new[m.add_new_start..m.add_new_start + m.add_length];
        for ((dst, &nb), &ob) in self.buf.iter_mut().zip(new_slice).zip(old_slice) {
            *dst = nb.wrapping_sub(ob);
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
        let seek = match next {
            Some(nm) => checked_seek(pm.add_old_start + pm.add_length, nm.add_old_start)?,
            None => 0,
        };
        let control = Control {
            add: &self.buf[..pm.add_length],
            copy: &self.new[pm.copy_start()..pm.copy_end],
            seek,
        };
        (self.on_control)(&control)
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
    let mut translator = Translator::new(old, new, |control| writer.write(control));
    diff_matches(old, new, params, |m| translator.translate(m))?;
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

                while scsc < self.scan + self.length {
                    if self.matches_at_offset(scsc) {
                        oldscore += 1;
                    }
                    scsc += 1;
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
                let mut lenf = {
                    let (mut score, mut best, mut best_len) = (0isize, 0isize, 0usize);
                    let max_fwd = (self.scan - self.lastscan).min(old_len - self.lastpos);
                    for i in 0..max_fwd {
                        if self.old[self.lastpos + i] == self.new[self.lastscan + i] {
                            score += 1;
                        } else {
                            score -= 1;
                        }
                        if score > best {
                            best = score;
                            best_len = i + 1;
                        }
                    }
                    best_len
                };

                let mut lenb = if done_scanning {
                    0
                } else {
                    let (mut score, mut best, mut best_len) = (0isize, 0isize, 0usize);
                    let max_bwd = (self.scan - self.lastscan).min(self.pos);
                    for i in 1..=max_bwd {
                        if self.old[self.pos - i] == self.new[self.scan - i] {
                            score += 1;
                        } else {
                            score -= 1;
                        }
                        if score > best {
                            best = score;
                            best_len = i;
                        }
                    }
                    best_len
                };

                if self.lastscan + lenf > self.scan - lenb {
                    let overlap = (self.lastscan + lenf) - (self.scan - lenb);
                    let fwd_new = self.lastscan + (lenf - overlap);
                    let fwd_old = self.lastpos + (lenf - overlap);
                    let bwd_new = self.scan - lenb;
                    let bwd_old = self.pos - lenb;
                    let (mut score, mut best, mut lens) = (0isize, 0isize, 0usize);
                    for i in 0..overlap {
                        if self.new[fwd_new + i] == self.old[fwd_old + i] {
                            score += 1;
                        }
                        if self.new[bwd_new + i] == self.old[bwd_old + i] {
                            score -= 1;
                        }
                        if score > best {
                            best = score;
                            lens = i + 1;
                        }
                    }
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
