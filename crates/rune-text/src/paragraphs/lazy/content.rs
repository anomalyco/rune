//! Bounded piece-backed text storage for [`super::Lazy`], keeping incremental edits on
//! partially-filled documents O(1) without copying the full document string on every keystroke.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use super::super::keying::{common_end, common_start};
#[cfg(test)]
use super::super::keying::count_newlines;

/// Maximum inserted slice size eligible for piece-backed splicing before compacting to a single
/// contiguous `Rc<str>`.
pub(in crate::paragraphs) const MAX_SPLICE_INSERT: usize = 64 * 1024;
/// Maximum pieces retained before compacting back to one contiguous `Rc<str>`.
const MAX_PIECES: usize = 32;
/// Maximum combined byte length for coalescing adjacent small pieces on sequential typing.
const COALESCE_MAX: usize = 4096;
/// Prefix/suffix boundary window verified in O(1) around every splice site.
const BOUNDARY_CHECK_BYTES: usize = 64;

#[derive(Clone)]
struct LazyPiece {
    src: Rc<str>,
    start: u32,
    end: u32,
    doc_end: u32,
}

impl LazyPiece {
    #[inline]
    fn len(&self) -> usize {
        (self.end - self.start) as usize
    }

    #[inline]
    fn as_str(&self) -> &str {
        &self.src[self.start as usize..self.end as usize]
    }
}

/// Logical document text backing a [`super::Lazy`] layout: either one contiguous `Rc<str>` or at
/// most [`MAX_PIECES`] slices over shared `Rc<str>` buffers, compacted automatically when inserts
/// exceed 64 KiB, piece count exceeds 32, or live bytes fall below 50% of backing capacity.
#[derive(Clone)]
pub(in crate::paragraphs) struct LazyContent {
    pieces: Box<[LazyPiece]>,
    len: usize,
}

impl LazyContent {
    /// Wraps a contiguous document string in a single-piece [`LazyContent`].
    pub(in crate::paragraphs) fn whole(src: Rc<str>) -> Self {
        let len = src.len();
        if len == 0 {
            return Self { pieces: Box::default(), len: 0 };
        }
        let end = u32::try_from(len).expect("paragraph layout document exceeds u32::MAX bytes");
        Self {
            pieces: Box::from([LazyPiece { src, start: 0, end, doc_end: end }]),
            len,
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn len(&self) -> usize {
        self.len
    }

    /// Returns the underlying whole-document `Rc<str>` when backed by a single unsliced piece
    /// covering the entire buffer (`start == 0` and `end == src.len()`), never exposing sliced
    /// or multi-piece backing buffers.
    #[inline]
    pub(in crate::paragraphs) fn as_whole_rc(&self) -> Option<&Rc<str>> {
        match self.pieces.as_ref() {
            [p] if p.start == 0 && p.end as usize == p.src.len() => Some(&p.src),
            _ => None,
        }
    }

    /// Slices document byte range `range`: returns `Cow::Borrowed` in O(log P) when contained in a
    /// single piece, or concatenates across piece boundaries into `Cow::Owned`.
    pub(in crate::paragraphs) fn slice(&self, range: Range<usize>) -> Cow<'_, str> {
        debug_assert!(range.start <= range.end && range.end <= self.len);
        if range.start == range.end {
            return Cow::Borrowed("");
        }
        let idx = self.pieces.partition_point(|p| (p.doc_end as usize) <= range.start);
        let p = &self.pieces[idx];
        let p_doc_start = p.doc_end as usize - p.len();
        let local_start = p.start as usize + (range.start - p_doc_start);
        if range.end <= p.doc_end as usize {
            let local_end = p.start as usize + (range.end - p_doc_start);
            return Cow::Borrowed(&p.src[local_start..local_end]);
        }
        let mut out = String::with_capacity(range.end - range.start);
        out.push_str(&p.src[local_start..p.end as usize]);
        let mut cursor = p.doc_end as usize;
        for q in &self.pieces[idx + 1..] {
            let take = (range.end - cursor).min(q.len());
            let qs = q.start as usize;
            out.push_str(&q.src[qs..qs + take]);
            cursor += take;
            if cursor >= range.end {
                break;
            }
        }
        Cow::Owned(out)
    }

    /// Counts `b'\n'` bytes within document byte range `range` without allocating.
    #[cfg(test)]
    pub(in crate::paragraphs) fn count_newlines_in(&self, range: Range<usize>) -> usize {
        if range.start >= range.end || self.pieces.is_empty() {
            return 0;
        }
        let end = range.end.min(self.len);
        if range.start >= end {
            return 0;
        }
        let mut idx = self.pieces.partition_point(|p| (p.doc_end as usize) <= range.start);
        let mut cursor = range.start;
        let mut total = 0usize;
        while cursor < end && idx < self.pieces.len() {
            let p = &self.pieces[idx];
            let p_doc_start = p.doc_end as usize - p.len();
            let local_start = p.start as usize + (cursor - p_doc_start);
            let take = (end - cursor).min(p.doc_end as usize - cursor);
            total += count_newlines(&p.src.as_bytes()[local_start..local_start + take]);
            cursor += take;
            idx += 1;
        }
        total
    }

    /// Exact `(common_prefix, common_suffix)` byte lengths between `self` and `new_bytes`,
    /// walking `self.pieces` forward with [`common_start`] and backward with [`common_end`]
    /// without allocating.
    pub(in crate::paragraphs) fn common_prefix_suffix(&self, new_bytes: &[u8]) -> (usize, usize) {
        let new_len = new_bytes.len();
        let mut prefix = 0usize;
        for p in self.pieces.iter() {
            if prefix >= new_len {
                break;
            }
            let slice = p.as_str().as_bytes();
            let step = common_start(slice, &new_bytes[prefix..]);
            prefix += step;
            if step < slice.len() {
                break;
            }
        }
        if prefix == self.len && self.len == new_len {
            return (self.len, self.len);
        }
        let max_suffix = self.len.min(new_len) - prefix;
        let mut suffix = 0usize;
        for p in self.pieces.iter().rev() {
            if suffix >= max_suffix {
                break;
            }
            let slice = p.as_str().as_bytes();
            let avail = slice.len().min(max_suffix - suffix);
            let old_tail = &slice[slice.len() - avail..];
            let new_tail = &new_bytes[new_len - suffix - avail..new_len - suffix];
            let step = common_end(old_tail, new_tail);
            suffix += step;
            if step < avail {
                break;
            }
        }
        (prefix, suffix)
    }

    /// Exact byte equality against `s`, used by unfinished direct-editor rebreak verification.
    pub(in crate::paragraphs) fn eq_str(&self, s: &str) -> bool {
        if self.len != s.len() {
            return false;
        }
        let bytes = s.as_bytes();
        let mut at = 0usize;
        for p in self.pieces.iter() {
            let slice = p.as_str().as_bytes();
            if &bytes[at..at + slice.len()] != slice {
                return false;
            }
            at += slice.len();
        }
        at == bytes.len()
    }

    fn is_char_boundary(&self, at: usize) -> bool {
        if at == 0 || at == self.len {
            return true;
        }
        if at > self.len {
            return false;
        }
        let idx = self.pieces.partition_point(|p| (p.doc_end as usize) <= at);
        let p = &self.pieces[idx];
        let p_doc_start = p.doc_end as usize - p.len();
        p.src.is_char_boundary(p.start as usize + (at - p_doc_start))
    }

    pub(in crate::paragraphs) fn bytes_eq(&self, range: Range<usize>, expected: &[u8]) -> bool {
        if range.end.saturating_sub(range.start) != expected.len() || range.end > self.len {
            return false;
        }
        if expected.is_empty() {
            return true;
        }
        let mut idx = self.pieces.partition_point(|p| (p.doc_end as usize) <= range.start);
        let mut cursor = range.start;
        let mut off = 0usize;
        while cursor < range.end && idx < self.pieces.len() {
            let p = &self.pieces[idx];
            let p_doc_start = p.doc_end as usize - p.len();
            let local_start = p.start as usize + (cursor - p_doc_start);
            let take = (range.end - cursor).min(p.doc_end as usize - cursor);
            if p.src.as_bytes()[local_start..local_start + take] != expected[off..off + take] {
                return false;
            }
            cursor += take;
            off += take;
            idx += 1;
        }
        off == expected.len()
    }

    /// O(1) verification of the four 64-byte prefix/suffix boundary windows (`0..`, `..prefix`,
    /// `suf_start..`, and `..old_len`) against `new_bytes`.
    pub(in crate::paragraphs) fn boundary_windows_match(
        &self,
        old_len: usize,
        prefix: usize,
        suf_start: usize,
        new_bytes: &[u8],
    ) -> bool {
        let new_len = new_bytes.len();
        if self.len != old_len || prefix > suf_start || suf_start > old_len {
            return false;
        }
        let suf_len = old_len - suf_start;
        let Some(new_suf_start) = new_len.checked_sub(suf_len) else {
            return false;
        };
        if prefix > new_suf_start {
            return false;
        }
        let pre_head = prefix.min(BOUNDARY_CHECK_BYTES);
        let pre_tail_start = prefix.saturating_sub(BOUNDARY_CHECK_BYTES);
        let suf_head = suf_len.min(BOUNDARY_CHECK_BYTES);
        let suf_tail = suf_len.min(BOUNDARY_CHECK_BYTES);
        self.bytes_eq(0..pre_head, &new_bytes[..pre_head])
            && self.bytes_eq(pre_tail_start..prefix, &new_bytes[pre_tail_start..prefix])
            && self.bytes_eq(suf_start..suf_start + suf_head, &new_bytes[new_suf_start..new_suf_start + suf_head])
            && self.bytes_eq(old_len - suf_tail..old_len, &new_bytes[new_len - suf_tail..new_len])
    }

    /// Produces the updated [`LazyContent`] after replacing `at..t_old` with `mid` inside
    /// `full_new`, returning `None` on ANY structural, boundary, or retained-region mismatch.
    /// When `certified` is `true` (a same-commit `certified_shape_key` match or a direct
    /// `LazyContent` byte comparison in `reuse_bounds`), verifies the four O(1) 64-byte
    /// prefix/suffix boundary windows; when `!certified`, verifies every retained byte (`0..at`
    /// and `t_old..old_len`). On valid input, coalesces adjacent small pieces
    /// (`<= 4096` bytes) and compacts to `Some(Self::whole(Rc::from(full_new)))` when inserts
    /// exceed 64 KiB, pieces exceed 32, or retained bytes fall below 50% of backing capacity.
    pub(in crate::paragraphs) fn splice_checked(
        &self,
        old_len: usize,
        at: usize,
        t_old: usize,
        mid: &str,
        full_new: &str,
        certified: bool,
    ) -> Option<Self> {
        let new_bytes = full_new.as_bytes();
        let new_len = new_bytes.len();
        let t_new = at.checked_add(mid.len())?;
        if self.len != old_len
            || at > t_old
            || t_old > old_len
            || t_new > new_len
            || old_len - t_old != new_len - t_new
            || u32::try_from(new_len).is_err()
            || !full_new.is_char_boundary(at)
            || !full_new.is_char_boundary(t_new)
            || !self.is_char_boundary(at)
            || !self.is_char_boundary(t_old)
            || &new_bytes[at..t_new] != mid.as_bytes()
        {
            return None;
        }
        if !self.boundary_windows_match(old_len, at, t_old, new_bytes) {
            return None;
        }
        if !certified
            && (!self.bytes_eq(0..at, &new_bytes[..at])
                || !self.bytes_eq(t_old..old_len, &new_bytes[t_new..new_len]))
        {
            return None;
        }
        if mid.len() > MAX_SPLICE_INSERT {
            return Some(Self::whole(Rc::from(full_new)));
        }

        let mut out: Vec<LazyPiece> = Vec::with_capacity((self.pieces.len() + 2).min(MAX_PIECES + 2));
        // 1. Prefix `0..at`.
        if at > 0 {
            for p in self.pieces.iter() {
                let p_doc_start = p.doc_end as usize - p.len();
                if p_doc_start >= at {
                    break;
                }
                let take = (at - p_doc_start).min(p.len()) as u32;
                out.push(LazyPiece {
                    src: p.src.clone(),
                    start: p.start,
                    end: p.start + take,
                    doc_end: 0,
                });
                if (p.doc_end as usize) >= at {
                    break;
                }
            }
        }
        // 2. Inserted `mid`, coalescing into the preceding small piece when combined <= COALESCE_MAX.
        if !mid.is_empty() {
            if let Some(last) = out.last_mut()
                && last.len() + mid.len() <= COALESCE_MAX
            {
                let mut merged = String::with_capacity(last.len() + mid.len());
                merged.push_str(last.as_str());
                merged.push_str(mid);
                let end = merged.len() as u32;
                *last = LazyPiece {
                    src: Rc::from(merged),
                    start: 0,
                    end,
                    doc_end: 0,
                };
            } else {
                let end = mid.len() as u32;
                out.push(LazyPiece {
                    src: Rc::from(mid),
                    start: 0,
                    end,
                    doc_end: 0,
                });
            }
        }
        // 3. Suffix `t_old..old_len`, merging contiguous same-buffer slices or small adjacent pieces.
        if t_old < old_len {
            let start_idx = self.pieces.partition_point(|p| (p.doc_end as usize) <= t_old);
            for (step, p) in self.pieces[start_idx..].iter().enumerate() {
                let p_doc_start = p.doc_end as usize - p.len();
                let skip = if step == 0 { (t_old - p_doc_start) as u32 } else { 0 };
                let s = p.start + skip;
                let e = p.end;
                if s >= e {
                    continue;
                }
                if step == 0
                    && let Some(last) = out.last_mut()
                {
                    if Rc::ptr_eq(&last.src, &p.src) && last.end == s {
                        last.end = e;
                        continue;
                    }
                    let next_len = (e - s) as usize;
                    if last.len() + next_len <= COALESCE_MAX {
                        let mut merged = String::with_capacity(last.len() + next_len);
                        merged.push_str(last.as_str());
                        merged.push_str(&p.src[s as usize..e as usize]);
                        let end = merged.len() as u32;
                        *last = LazyPiece {
                            src: Rc::from(merged),
                            start: 0,
                            end,
                            doc_end: 0,
                        };
                        continue;
                    }
                }
                out.push(LazyPiece {
                    src: p.src.clone(),
                    start: s,
                    end: e,
                    doc_end: 0,
                });
            }
        }

        if out.len() > MAX_PIECES {
            return Some(Self::whole(Rc::from(full_new)));
        }
        let backing_bytes = unique_backing_bytes(&out);
        if backing_bytes > 0 && new_len.saturating_mul(2) < backing_bytes {
            return Some(Self::whole(Rc::from(full_new)));
        }
        let mut doc_end = 0u32;
        for p in &mut out {
            doc_end += p.end - p.start;
            p.doc_end = doc_end;
        }
        debug_assert_eq!(doc_end as usize, new_len);
        Some(Self { pieces: out.into_boxed_slice(), len: new_len })
    }

    fn window_pair_matches(&self, old_lo: usize, old_hi: usize, new_lo: usize, new_bytes: &[u8]) -> bool {
        let len = old_hi - old_lo;
        let w = len.min(BOUNDARY_CHECK_BYTES);
        self.bytes_eq(old_lo..old_lo + w, &new_bytes[new_lo..new_lo + w])
            && self.bytes_eq(old_hi - w..old_hi, &new_bytes[new_lo + len - w..new_lo + len])
    }

    fn push_piece_range(&self, out: &mut Vec<LazyPiece>, lo: usize, hi: usize) {
        if lo >= hi {
            return;
        }
        let start_idx = self.pieces.partition_point(|p| (p.doc_end as usize) <= lo);
        for p in &self.pieces[start_idx..] {
            let p_doc_start = p.doc_end as usize - p.len();
            if p_doc_start >= hi {
                break;
            }
            let skip = lo.saturating_sub(p_doc_start) as u32;
            let s = p.start + skip;
            let take = (hi - p_doc_start).min(p.len()) as u32;
            let e = p.start + take;
            if s >= e {
                continue;
            }
            if let Some(last) = out.last_mut() {
                if Rc::ptr_eq(&last.src, &p.src) && last.end == s {
                    last.end = e;
                    continue;
                }
                let next_len = (e - s) as usize;
                if last.len() + next_len <= COALESCE_MAX {
                    let mut merged = String::with_capacity(last.len() + next_len);
                    merged.push_str(last.as_str());
                    merged.push_str(&p.src[s as usize..e as usize]);
                    let end = merged.len() as u32;
                    *last = LazyPiece { src: Rc::from(merged), start: 0, end, doc_end: 0 };
                    continue;
                }
            }
            out.push(LazyPiece { src: p.src.clone(), start: s, end: e, doc_end: 0 });
        }
    }

    fn push_piece_str(out: &mut Vec<LazyPiece>, mid: &str) {
        if mid.is_empty() {
            return;
        }
        if let Some(last) = out.last_mut()
            && last.len() + mid.len() <= COALESCE_MAX
        {
            let mut merged = String::with_capacity(last.len() + mid.len());
            merged.push_str(last.as_str());
            merged.push_str(mid);
            let end = merged.len() as u32;
            *last = LazyPiece { src: Rc::from(merged), start: 0, end, doc_end: 0 };
            return;
        }
        out.push(LazyPiece { src: Rc::from(mid), start: 0, end: mid.len() as u32, doc_end: 0 });
    }

    /// Produces the updated [`LazyContent`] after applying two strictly ordered disjoint splices
    /// `first = (at1, t_old1, mid1)` and `second = (at2, t_old2, mid2)` inside `full_new`.
    /// Mirrors [`Self::splice_checked`]: when `certified` is `true` (same-commit
    /// `certified_shape_key` match with hash-verified edit chain), checks the six O(1) 64-byte
    /// boundary windows; when `!certified`, verifies every retained byte across all three regions.
    pub(in crate::paragraphs) fn splice_checked_two(
        &self,
        old_len: usize,
        (at1, t_old1, mid1): (usize, usize, &str),
        (at2, t_old2, mid2): (usize, usize, &str),
        full_new: &str,
        certified: bool,
    ) -> Option<Self> {
        let new_bytes = full_new.as_bytes();
        let new_len = new_bytes.len();
        if self.len != old_len || at1 > t_old1 || t_old1 > at2 || at2 > t_old2 || t_old2 > old_len {
            return None;
        }
        let t_new1 = at1.checked_add(mid1.len())?;
        let at2_new = t_new1.checked_add(at2 - t_old1)?;
        let t_new2 = at2_new.checked_add(mid2.len())?;
        if t_new2.checked_add(old_len - t_old2)? != new_len
            || u32::try_from(new_len).is_err()
            || !full_new.is_char_boundary(at1)
            || !full_new.is_char_boundary(t_new1)
            || !full_new.is_char_boundary(at2_new)
            || !full_new.is_char_boundary(t_new2)
            || !self.is_char_boundary(at1)
            || !self.is_char_boundary(t_old1)
            || !self.is_char_boundary(at2)
            || !self.is_char_boundary(t_old2)
            || &new_bytes[at1..t_new1] != mid1.as_bytes()
            || &new_bytes[at2_new..t_new2] != mid2.as_bytes()
        {
            return None;
        }
        if !self.window_pair_matches(0, at1, 0, new_bytes)
            || !self.window_pair_matches(t_old1, at2, t_new1, new_bytes)
            || !self.window_pair_matches(t_old2, old_len, t_new2, new_bytes)
        {
            return None;
        }
        if !certified
            && (!self.bytes_eq(0..at1, &new_bytes[..at1])
                || !self.bytes_eq(t_old1..at2, &new_bytes[t_new1..at2_new])
                || !self.bytes_eq(t_old2..old_len, &new_bytes[t_new2..new_len]))
        {
            return None;
        }
        if mid1.len().saturating_add(mid2.len()) > MAX_SPLICE_INSERT {
            return Some(Self::whole(Rc::from(full_new)));
        }
        let mut out = Vec::with_capacity((self.pieces.len() + 4).min(MAX_PIECES + 4));
        self.push_piece_range(&mut out, 0, at1);
        Self::push_piece_str(&mut out, mid1);
        self.push_piece_range(&mut out, t_old1, at2);
        Self::push_piece_str(&mut out, mid2);
        self.push_piece_range(&mut out, t_old2, old_len);
        if out.len() > MAX_PIECES {
            return Some(Self::whole(Rc::from(full_new)));
        }
        let backing_bytes = unique_backing_bytes(&out);
        if backing_bytes > 0 && new_len.saturating_mul(2) < backing_bytes {
            return Some(Self::whole(Rc::from(full_new)));
        }
        let mut doc_end = 0u32;
        for p in &mut out {
            doc_end += p.end - p.start;
            p.doc_end = doc_end;
        }
        debug_assert_eq!(doc_end as usize, new_len);
        Some(Self { pieces: out.into_boxed_slice(), len: new_len })
    }

    #[cfg(test)]
    pub(in crate::paragraphs) fn as_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len);
        for p in self.pieces.iter() {
            out.extend_from_slice(p.as_str().as_bytes());
        }
        out
    }

    #[cfg(test)]
    pub(in crate::paragraphs) fn piece_count(&self) -> usize {
        self.pieces.len()
    }

    #[cfg(test)]
    pub(in crate::paragraphs) fn backing_bytes(&self) -> usize {
        unique_backing_bytes(&self.pieces)
    }
}

fn unique_backing_bytes(pieces: &[LazyPiece]) -> usize {
    let mut seen = [0usize; MAX_PIECES + 2];
    let mut n = 0usize;
    let mut total = 0usize;
    for p in pieces {
        let addr = p.src.as_ptr().addr();
        if !seen[..n].contains(&addr) {
            if n < seen.len() {
                seen[n] = addr;
                n += 1;
            }
            total = total.saturating_add(p.src.len());
        }
    }
    total
}