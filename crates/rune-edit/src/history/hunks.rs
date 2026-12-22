//! Disjoint hunk iteration, application, and composition for [`Change`].

use std::sync::Arc;

use super::{Change, Hunk, Meta, Wiped, diff, empty_wiped, shared};
use crate::display_map::{TransformShift, join_transform_shifts, push_transform_shift};

/// Borrowed view of one hunk in ascending before-document byte coordinates.
#[derive(Clone, Copy)]
pub(crate) struct HunkSlice<'a> {
    pub(crate) at: usize,
    pub(crate) removed: &'a str,
    pub(crate) inserted: &'a str,
}

#[inline]
pub(crate) fn shift_offset(base: usize, delta: isize) -> Option<usize> {
    base.checked_add_signed(delta)
}

#[inline]
fn unshift_offset(base: usize, delta: isize) -> Option<usize> {
    delta.checked_neg().and_then(|d| base.checked_add_signed(d))
}

#[inline]
pub(crate) fn update_delta(delta: isize, ins: usize, rem: usize) -> Option<isize> {
    let ins = isize::try_from(ins).ok()?;
    let rem = isize::try_from(rem).ok()?;
    delta.checked_add(ins - rem)
}

impl Change {
    /// Builds a [`Change`] from already sorted, strictly disjoint, UTF-8-trimmed hunks.
    pub(crate) fn from_hunks(
        hunks: Vec<Hunk>,
        lens: [usize; 2],
        before: Meta,
        after: Meta,
        shifts: Vec<TransformShift>,
    ) -> Self {
        let mut iter = hunks.into_iter();
        let (at, removed, inserted, extra) = if let Some(first) = iter.next() {
            (first.at, first.removed, first.inserted, iter.collect())
        } else {
            (0, empty_wiped(), empty_wiped(), Vec::new())
        };
        Self { at, removed, inserted, extra, lens, before, after, shifts }
    }

    #[inline]
    fn hunk_at(&self, idx: usize) -> HunkSlice<'_> {
        if idx == 0 {
            HunkSlice {
                at: self.at,
                removed: self.removed.as_str(),
                inserted: self.inserted.as_str(),
            }
        } else {
            let h = &self.extra[idx - 1];
            HunkSlice {
                at: h.at,
                removed: h.removed.as_str(),
                inserted: h.inserted.as_str(),
            }
        }
    }

    /// Whether `raw` already matches the sequential forward shifts of this step's non-empty hunks,
    /// so `Change::shifts` can stay empty and reuse [`Self::hunk_shifts`] on restore.
    pub(crate) fn shifts_match_hunks(&self, raw: &[TransformShift]) -> bool {
        let mut delta = 0isize;
        let mut iter = raw.iter();
        for h in self.hunks() {
            if h.removed == h.inserted {
                continue;
            }
            let Some(&op) = iter.next() else {
                return false;
            };
            if shift_offset(h.at, delta) != Some(op.at)
                || op.del != h.removed.len()
                || op.ins != h.inserted.len()
            {
                return false;
            }
            let Some(next_delta) = update_delta(delta, h.inserted.len(), h.removed.len()) else {
                return false;
            };
            delta = next_delta;
        }
        iter.next().is_none()
    }

    /// Reconstructs `before[s..e]` from `after` using this step's sorted, strictly disjoint hunks.
    /// `cursor` caches `(hunk_index, cumulative_delta)` across ascending cluster queries.
    pub(crate) fn slice_before(
        &self,
        after: &str,
        s: usize,
        e: usize,
        cursor: &mut (usize, isize),
    ) -> String {
        if s >= e {
            return String::new();
        }
        let mut out = String::with_capacity(e - s);
        let total = 1 + self.extra.len();
        let (mut idx, mut delta) = *cursor;
        if idx > 0 {
            let prev = self.hunk_at(idx - 1);
            if s < prev.at + prev.removed.len() {
                idx = 0;
                delta = 0;
            }
        }
        while idx < total {
            let h = self.hunk_at(idx);
            if h.at + h.removed.len() <= s {
                delta = update_delta(delta, h.inserted.len(), h.removed.len())
                    .expect("validated hunk delta");
                idx += 1;
            } else {
                break;
            }
        }
        *cursor = (idx, delta);
        let mut pos = s;
        while pos < e && idx < total {
            let h = self.hunk_at(idx);
            if h.at >= e {
                break;
            }
            if pos < h.at {
                let b_lo = shift_offset(pos, delta).expect("validated hunk offset");
                out.push_str(&after[b_lo..b_lo + (h.at - pos)]);
                pos = h.at;
            }
            let h_end = h.at + h.removed.len();
            let take_hi = e.min(h_end);
            if pos < take_hi {
                out.push_str(&h.removed[pos - h.at..take_hi - h.at]);
                pos = take_hi;
            }
            if h_end <= e {
                delta = update_delta(delta, h.inserted.len(), h.removed.len())
                    .expect("validated hunk delta");
                idx += 1;
            }
        }
        if pos < e {
            let b_lo = shift_offset(pos, delta).expect("validated hunk offset");
            out.push_str(&after[b_lo..b_lo + (e - pos)]);
        }
        out
    }

    /// Iterates every hunk in ascending before-document order without cloning buffers.
    pub(crate) fn hunks(&self) -> impl Iterator<Item = HunkSlice<'_>> {
        let first = HunkSlice {
            at: self.at,
            removed: self.removed.as_str(),
            inserted: self.inserted.as_str(),
        };
        let rest = self.extra.iter().map(|h| HunkSlice {
            at: h.at,
            removed: h.removed.as_str(),
            inserted: h.inserted.as_str(),
        });
        std::iter::once(first).chain(rest)
    }

    /// Forward sequential [`TransformShift`] entries corresponding to this step's hunks.
    pub(crate) fn hunk_shifts(&self) -> Vec<TransformShift> {
        if self.extra.is_empty() && self.removed.as_str() == self.inserted.as_str() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(1 + self.extra.len());
        let mut delta = 0isize;
        for h in self.hunks() {
            if h.removed != h.inserted {
                let at = shift_offset(h.at, delta).expect("hunk shift overflow");
                out.push(TransformShift { at, del: h.removed.len(), ins: h.inserted.len() });
                delta = update_delta(delta, h.inserted.len(), h.removed.len())
                    .expect("hunk shift delta overflow");
            }
        }
        out
    }

    /// Whether applying this step's hunks in reverse to `after` yields the exact same bytes as
    /// `after` (for example, shift-cancelling disjoint edits such as deleting the first `'a'` of
    /// `"aaaa"` and appending `'a'` at the end). Callers must ensure `self.leads_to(after, true)`.
    /// Allocates nothing; exits in O(k) when the net byte delta is non-zero and on the first
    /// differing byte otherwise.
    pub(crate) fn is_identity_against_after(&self, after: &str) -> bool {
        if self.extra.is_empty() {
            return self.removed.as_str() == self.inserted.as_str();
        }
        let bytes = after.as_bytes();
        if self.lens[0] != self.lens[1] || self.lens[1] != bytes.len() {
            return false;
        }
        let (mut total_rem, mut total_ins) = (0usize, 0usize);
        for h in self.hunks() {
            let Some(rem) = total_rem.checked_add(h.removed.len()) else {
                return false;
            };
            let Some(ins) = total_ins.checked_add(h.inserted.len()) else {
                return false;
            };
            total_rem = rem;
            total_ins = ins;
        }
        if total_rem != total_ins {
            return false;
        }
        let mut delta = 0isize;
        let mut gap_start = self.at;
        let mut after_pos = self.at;
        for h in self.hunks() {
            let Some(ins_start) = shift_offset(h.at, delta) else {
                return false;
            };
            let Some(ins_end) = ins_start.checked_add(h.inserted.len()) else {
                return false;
            };
            if bytes.get(ins_start..ins_end) != Some(h.inserted.as_bytes()) {
                return false;
            }
            let Some(gap) = bytes.get(gap_start..ins_start) else {
                return false;
            };
            let Some(after_gap_end) = after_pos.checked_add(gap.len()) else {
                return false;
            };
            if gap_start != after_pos && bytes.get(after_pos..after_gap_end) != Some(gap) {
                return false;
            }
            after_pos = after_gap_end;
            let rem = h.removed.as_bytes();
            let Some(after_rem_end) = after_pos.checked_add(rem.len()) else {
                return false;
            };
            if !rem.is_empty() && bytes.get(after_pos..after_rem_end) != Some(rem) {
                return false;
            }
            after_pos = after_rem_end;
            gap_start = ins_end;
            let Some(next_delta) = update_delta(delta, h.inserted.len(), h.removed.len()) else {
                return false;
            };
            delta = next_delta;
        }
        delta == 0 && after_pos == gap_start
    }

    /// Replaces all stored text hunks with a single empty hunk while leaving shifts and metadata
    /// untouched.
    pub(crate) fn clear_hunks(&mut self) {
        self.store_hunks(Vec::new());
    }

    /// Whether `self` changes text and `next_at..next_at + next_rem_len` (in after-document
    /// coordinates) is separated by at least one untouched byte from every hunk of `self`.
    pub(crate) fn is_disjoint_from(&self, next_at: usize, next_rem_len: usize) -> bool {
        if self.extra.is_empty() && self.removed.as_str() == self.inserted.as_str() {
            return false;
        }
        let Some(next_end) = next_at.checked_add(next_rem_len) else {
            return false;
        };
        let mut delta = 0isize;
        for h in self.hunks() {
            let Some(m_start) = shift_offset(h.at, delta) else {
                return false;
            };
            let Some(m_end) = m_start.checked_add(h.inserted.len()) else {
                return false;
            };
            if m_end >= next_at && next_end >= m_start {
                return false;
            }
            let Some(next_delta) = update_delta(delta, h.inserted.len(), h.removed.len()) else {
                return false;
            };
            delta = next_delta;
        }
        true
    }

    /// Applies all hunks in one ascending pass, returning the resulting document text.
    /// Callers must verify `self.leads_to(text, reverse)` first.
    pub(crate) fn apply_to(&self, text: &str, reverse: bool, reserve_headroom: bool) -> String {
        let target_len = self.lens[usize::from(!reverse)];
        let cap = if reserve_headroom {
            crate::TextEdit::bounded_editing_capacity(target_len)
        } else {
            target_len
        };
        let mut out = String::with_capacity(cap);
        let mut cursor = 0usize;
        let mut delta = 0isize;
        for h in self.hunks() {
            let at = if reverse {
                shift_offset(h.at, delta).expect("validated hunk offset")
            } else {
                h.at
            };
            let (from, to) =
                if reverse { (h.inserted, h.removed) } else { (h.removed, h.inserted) };
            out.push_str(&text[cursor..at]);
            out.push_str(to);
            cursor = at + from.len();
            delta = update_delta(delta, h.inserted.len(), h.removed.len())
                .expect("validated hunk delta");
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Folds one subsequent replacement (in this step's after-document coordinates) into `self`,
    /// reading `mid(s, e)` only across contiguous overlapping or touching hunk clusters.
    #[inline]
    pub(crate) fn join_parts<S: AsRef<str>>(
        &mut self,
        next_at: usize,
        next_rem: &str,
        next_ins: &str,
        next_len: usize,
        next_shifts: &[TransformShift],
        mid: impl FnMut(usize, usize) -> S,
    ) {
        let mut mid = MidAdapter(mid, std::marker::PhantomData::<fn() -> S>);
        self.join_single_dyn(
            HunkSlice { at: next_at, removed: next_rem, inserted: next_ins },
            next_len,
            next_shifts,
            &mut mid,
        );
    }

    /// `next`, from this step's document after, folded into this step: one step from this one's
    /// before to `next`'s after. `mid(s, e)` returns bytes of the intermediate document in `s..e`
    /// only for overlapping or touching clusters, never across untouched gaps.
    #[inline]
    pub(crate) fn join_with<S: AsRef<str>>(
        &mut self,
        next: Change,
        mid: impl FnMut(usize, usize) -> S,
    ) {
        let mut mid = MidAdapter(mid, std::marker::PhantomData::<fn() -> S>);
        self.join_change_hunks(&next, &mut mid);
        drop(mid);
        self.after = next.after;
    }

    /// Like [`Self::join_with`], reconstructing touched slices of the intermediate document on
    /// demand from `after` (the document produced by `next`) without keeping a full pre-edit copy.
    #[inline]
    pub(crate) fn join_with_after(&mut self, next: Change, after: &str) {
        let mut cursor = (0usize, 0isize);
        {
            let mut mid = MidAdapter(
                |s: usize, e: usize| next.slice_before(after, s, e, &mut cursor),
                std::marker::PhantomData::<fn() -> String>,
            );
            self.join_change_hunks(&next, &mut mid);
        }
        self.after = next.after;
    }

    fn join_single_dyn(
        &mut self,
        single: HunkSlice<'_>,
        next_len: usize,
        next_shifts: &[TransformShift],
        mid: &mut dyn MidSpan,
    ) {
        let next_hunks = if single.removed == single.inserted {
            &[][..]
        } else {
            std::slice::from_ref(&single)
        };
        self.join_hunk_slice(next_hunks, next_len, next_shifts, mid);
    }

    fn join_change_hunks(&mut self, next: &Change, mid: &mut dyn MidSpan) {
        if next.extra.is_empty() {
            self.join_single_dyn(
                HunkSlice {
                    at: next.at,
                    removed: next.removed.as_str(),
                    inserted: next.inserted.as_str(),
                },
                next.lens[1],
                &next.shifts,
                mid,
            );
        } else {
            let next_hunks: Vec<HunkSlice<'_>> =
                next.hunks().filter(|h| h.removed != h.inserted).collect();
            self.join_hunk_slice(&next_hunks, next.lens[1], &next.shifts, mid);
        }
    }

    fn join_hunk_slice(
        &mut self,
        next_hunks: &[HunkSlice<'_>],
        next_len: usize,
        next_shifts: &[TransformShift],
        mid: &mut dyn MidSpan,
    ) {
        self.merge_shifts(next_hunks, next_shifts);
        if !next_hunks.is_empty() {
            let old = self.take_hunks();
            let merged = compose_hunks(old, next_hunks, mid);
            self.store_hunks(merged);
        }
        self.lens[1] = next_len;
    }

    fn merge_shifts(&mut self, next_hunks: &[HunkSlice<'_>], next_shifts: &[TransformShift]) {
        if next_hunks.is_empty() {
            if !next_shifts.is_empty() {
                if self.shifts.is_empty() {
                    for shift in self.hunk_shifts() {
                        push_transform_shift(&mut self.shifts, shift);
                    }
                }
                for &op in next_shifts {
                    push_transform_shift(&mut self.shifts, op);
                }
            }
            return;
        }
        if self.extra.is_empty() && next_hunks.len() == 1 {
            let first = if self.removed.as_str() == self.inserted.as_str() {
                TransformShift { at: 0, del: 0, ins: 0 }
            } else {
                TransformShift {
                    at: self.at,
                    del: self.removed.len(),
                    ins: self.inserted.len(),
                }
            };
            let second = TransformShift {
                at: next_hunks[0].at,
                del: next_hunks[0].removed.len(),
                ins: next_hunks[0].inserted.len(),
            };
            if self.shifts.is_empty()
                && next_shifts.is_empty()
                && self.is_disjoint_from(second.at, second.del)
            {
                push_transform_shift(&mut self.shifts, first);
            }
            join_transform_shifts(&mut self.shifts, first, next_shifts, second);
            return;
        }
        if self.shifts.is_empty() {
            for shift in self.hunk_shifts() {
                push_transform_shift(&mut self.shifts, shift);
            }
        }
        if next_shifts.is_empty() {
            let mut delta = 0isize;
            for h in next_hunks {
                let at = shift_offset(h.at, delta).expect("hunk shift overflow");
                push_transform_shift(
                    &mut self.shifts,
                    TransformShift { at, del: h.removed.len(), ins: h.inserted.len() },
                );
                delta = update_delta(delta, h.inserted.len(), h.removed.len())
                    .expect("hunk shift delta overflow");
            }
        } else {
            for &op in next_shifts {
                push_transform_shift(&mut self.shifts, op);
            }
        }
    }

    fn take_hunks(&mut self) -> Vec<Hunk> {
        let mut out = Vec::with_capacity(1 + self.extra.len());
        let removed = std::mem::replace(&mut self.removed, empty_wiped());
        let inserted = std::mem::replace(&mut self.inserted, empty_wiped());
        if let Some(first) = trim_arc_hunk(self.at, removed, inserted) {
            out.push(first);
        }
        out.extend(self.extra.drain(..));
        out
    }

    fn store_hunks(&mut self, hunks: Vec<Hunk>) {
        let mut iter = hunks.into_iter();
        if let Some(first) = iter.next() {
            self.at = first.at;
            self.removed = first.removed;
            self.inserted = first.inserted;
            self.extra = iter.collect();
        } else {
            self.at = 0;
            self.removed = empty_wiped();
            self.inserted = empty_wiped();
            self.extra = Vec::new();
        }
    }
}

trait MidSpan {
    fn read(&mut self, s: usize, e: usize, f: &mut dyn FnMut(&str));
}

struct MidAdapter<F, S>(F, std::marker::PhantomData<fn() -> S>);

impl<F, S> MidSpan for MidAdapter<F, S>
where
    F: FnMut(usize, usize) -> S,
    S: AsRef<str>,
{
    fn read(&mut self, s: usize, e: usize, f: &mut dyn FnMut(&str)) {
        let mid_buf = (self.0)(s, e);
        f(mid_buf.as_ref());
    }
}

fn compose_hunks(
    old: Vec<Hunk>,
    next: &[HunkSlice<'_>],
    mid: &mut dyn MidSpan,
) -> Vec<Hunk> {
    let mut out = Vec::with_capacity(old.len() + next.len());
    let mut old_iter = old.into_iter().peekable();
    let mut k = 0usize;
    let mut m_delta = 0isize;
    let mut cluster: Vec<(Hunk, usize, usize)> = Vec::new();

    loop {
        let old_span = old_iter.peek().map(|h| {
            let s = shift_offset(h.at, m_delta).expect("hunk offset overflow");
            (s, s + h.inserted.len())
        });
        let next_span = next.get(k).map(|h| (h.at, h.at + h.removed.len()));

        match (old_span, next_span) {
            (Some(_), None) => {
                out.extend(old_iter);
                break;
            }
            (Some((_, oe)), Some((ns, _))) if oe < ns => {
                let h = old_iter.next().expect("peeked hunk");
                m_delta = update_delta(m_delta, h.inserted.len(), h.removed.len())
                    .expect("hunk delta overflow");
                out.push(h);
            }
            (None, Some(_)) => {
                push_rebased(&mut out, next[k], m_delta);
                k += 1;
            }
            (Some((os, _)), Some((_, ne))) if ne < os => {
                push_rebased(&mut out, next[k], m_delta);
                k += 1;
            }
            (Some((os, oe)), Some((ns, ne))) => {
                cluster.clear();
                let m_delta_0 = m_delta;
                let k0 = k;
                let win_s = os.min(ns);
                let mut win_e = oe.max(ne);

                let first_old = old_iter.next().expect("peeked hunk");
                m_delta = update_delta(m_delta, first_old.inserted.len(), first_old.removed.len())
                    .expect("hunk delta overflow");
                cluster.push((first_old, os, oe));
                k += 1;

                loop {
                    if let Some(hs) = old_iter
                        .peek()
                        .map(|h| shift_offset(h.at, m_delta).expect("hunk offset overflow"))
                        && hs <= win_e
                    {
                        let h = old_iter.next().expect("peeked hunk");
                        let he = hs + h.inserted.len();
                        win_e = win_e.max(he);
                        m_delta = update_delta(m_delta, h.inserted.len(), h.removed.len())
                            .expect("hunk delta overflow");
                        cluster.push((h, hs, he));
                        continue;
                    }
                    if k < next.len() && next[k].at <= win_e {
                        win_e = win_e.max(next[k].at + next[k].removed.len());
                        k += 1;
                        continue;
                    }
                    break;
                }

                let merged = if win_s < win_e {
                    let mut out_hunk = None;
                    mid.read(win_s, win_e, &mut |mid_str: &str| {
                        out_hunk = merge_cluster(
                            win_s,
                            win_e,
                            m_delta_0,
                            mid_str,
                            &cluster,
                            &next[k0..k],
                        );
                    });
                    out_hunk
                } else {
                    merge_cluster(win_s, win_e, m_delta_0, "", &cluster, &next[k0..k])
                };
                if let Some(merged) = merged {
                    out.push(merged);
                }
            }
            (None, None) => break,
        }
    }
    out
}

fn push_rebased(out: &mut Vec<Hunk>, h: HunkSlice<'_>, m_delta: isize) {
    let a_at = unshift_offset(h.at, m_delta).expect("hunk offset underflow");
    if let Some(trimmed) = make_trimmed_hunk(a_at, h.removed, h.inserted) {
        out.push(trimmed);
    }
}

fn merge_cluster(
    win_s: usize,
    win_e: usize,
    m_delta_0: isize,
    mid: &str,
    old_cluster: &[(Hunk, usize, usize)],
    next_cluster: &[HunkSlice<'_>],
) -> Option<Hunk> {
    let span = win_e - win_s;
    let sum_old_rem: usize = old_cluster.iter().map(|(h, _, _)| h.removed.len()).sum();
    let sum_old_ins: usize = old_cluster.iter().map(|(h, _, _)| h.inserted.len()).sum();
    let mut removed = Wiped(String::with_capacity(span - sum_old_ins + sum_old_rem));
    let mut cursor = win_s;
    for (h, hs, he) in old_cluster {
        let (hs, he) = (*hs, *he);
        removed.push_str(&mid[cursor - win_s..hs - win_s]);
        removed.push_str(h.removed.as_str());
        cursor = he;
    }
    removed.push_str(&mid[cursor - win_s..]);

    let sum_next_rem: usize = next_cluster.iter().map(|h| h.removed.len()).sum();
    let sum_next_ins: usize = next_cluster.iter().map(|h| h.inserted.len()).sum();
    let mut inserted = Wiped(String::with_capacity(span - sum_next_rem + sum_next_ins));
    let mut cursor = win_s;
    for h in next_cluster {
        inserted.push_str(&mid[cursor - win_s..h.at - win_s]);
        inserted.push_str(h.inserted);
        cursor = h.at + h.removed.len();
    }
    inserted.push_str(&mid[cursor - win_s..]);

    let a_at = unshift_offset(win_s, m_delta_0).expect("hunk offset underflow");
    make_wiped_hunk(a_at, removed, inserted)
}

fn make_trimmed_hunk(at: usize, rem: &str, ins: &str) -> Option<Hunk> {
    let (p, rem_len, ins_len) = diff(rem, ins);
    if rem_len == 0 && ins_len == 0 {
        return None;
    }
    Some(Hunk {
        at: at + p,
        removed: shared(&rem[p..p + rem_len]),
        inserted: shared(&ins[p..p + ins_len]),
    })
}

fn make_wiped_hunk(at: usize, removed: Wiped, inserted: Wiped) -> Option<Hunk> {
    let (p, rem_len, ins_len) = diff(removed.as_str(), inserted.as_str());
    if rem_len == 0 && ins_len == 0 {
        return None;
    }
    if p == 0 && rem_len == removed.len() && ins_len == inserted.len() {
        Some(Hunk { at, removed: wrap_wiped(removed), inserted: wrap_wiped(inserted) })
    } else {
        Some(Hunk {
            at: at + p,
            removed: shared(&removed[p..p + rem_len]),
            inserted: shared(&inserted[p..p + ins_len]),
        })
    }
}

fn trim_arc_hunk(at: usize, removed: Arc<Wiped>, inserted: Arc<Wiped>) -> Option<Hunk> {
    let (p, rem_len, ins_len) = diff(removed.as_str(), inserted.as_str());
    if rem_len == 0 && ins_len == 0 {
        return None;
    }
    if p == 0 && rem_len == removed.len() && ins_len == inserted.len() {
        Some(Hunk { at, removed, inserted })
    } else {
        Some(Hunk {
            at: at + p,
            removed: shared(&removed[p..p + rem_len]),
            inserted: shared(&inserted[p..p + ins_len]),
        })
    }
}

/// Appends a sorted, non-overlapping raw replacement `(at, rem, ins)` (in before-document byte
/// coordinates, on UTF-8 char boundaries, with `prev_end <= at` relative to prior calls) into
/// `out`, preserving strict disjointness (`prev.at + prev.removed.len() < next.at`), UTF-8
/// trimming, and `removed != inserted`.
pub(crate) fn push_trimmed_hunk(out: &mut Vec<Hunk>, at: usize, rem: &str, ins: &str) {
    let (p, rem_len, ins_len) = diff(rem, ins);
    if rem_len == 0 && ins_len == 0 {
        return;
    }
    let (h_at, h_rem, h_ins) = (at + p, &rem[p..p + rem_len], &ins[p..p + ins_len]);
    if let Some(last) = out.last() {
        let prev_end = last.at + last.removed.len();
        debug_assert!(
            prev_end <= h_at,
            "push_trimmed_hunk requires non-overlapping ascending hunks ({prev_end} > {h_at})"
        );
        if prev_end == h_at {
            let prev = out.pop().expect("checked last hunk");
            let merged_rem = concat_wiped(prev.removed, h_rem);
            let merged_ins = concat_wiped(prev.inserted, h_ins);
            if let Some(merged) = make_wiped_hunk(prev.at, merged_rem, merged_ins) {
                out.push(merged);
            }
            return;
        }
    }
    out.push(Hunk { at: h_at, removed: shared(h_rem), inserted: shared(h_ins) });
}

fn concat_wiped(base: Arc<Wiped>, suffix: &str) -> Wiped {
    match Arc::try_unwrap(base) {
        Ok(mut w) => {
            w.0.push_str(suffix);
            w
        }
        Err(arc) => {
            let mut s = String::with_capacity(arc.len() + suffix.len());
            s.push_str(arc.as_str());
            s.push_str(suffix);
            Wiped(s)
        }
    }
}

fn wrap_wiped(w: Wiped) -> Arc<Wiped> {
    if w.is_empty() { empty_wiped() } else { Arc::new(w) }
}
