//! Which removed line sits beside which added line, matching `@pierre/diffs`: by position,
//! unless a run with more lines on one side matches better shifted
//! (`realignChangeContentBySimilarity`, which `parsePatchFiles` runs on every file).

use super::model::{Hunk, Line, LineKind};
use super::scratch::with_diff_scratch;
use super::words::{WordDiffScratch, js_space, word_diff_with_scratch};

/// Pierre's `MAX_ALIGNMENT_COMPARISONS`: a run needing more line comparisons than this pairs
/// by position.
const MAX_COMPARISONS: usize = 4096;
/// Pierre's `MIN_IMPROVEMENT_PER_PAIR`: how much more alike, per pair, a shifted pairing must
/// be than pairing by position.
const MIN_GAIN: f64 = 0.5;

/// A row of a hunk in split view, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SplitRow {
    /// Line `i` of the hunk alone: an unchanged line on both halves, a removed line on the old
    /// half, an added line on the new half.
    Line(usize),
    /// Removed line `del` on the old half beside added line `add` on the new half.
    Pair { del: usize, add: usize },
}

impl Hunk {
    /// The hunk's rows in split view: each line once, a paired removed line beside its added
    /// line ([`Line::pair`]), and every other line on a row of its own.
    pub fn split_rows(&self) -> impl Iterator<Item = SplitRow> + '_ {
        let len = self.lines.len();
        self.lines
            .iter()
            .enumerate()
            .filter_map(move |(i, l)| match (l.kind, l.pair) {
                (LineKind::Added, Some(del)) if del < len => None,
                (LineKind::Removed, Some(add)) if add < len => Some(SplitRow::Pair { del: i, add }),
                _ => Some(SplitRow::Line(i)),
            })
    }
}

/// Lays out and pairs every run of changed lines in `hunks` as `@pierre/diffs` does: a run's
/// removed lines first, then its added ones, the first of each paired in order, and their word
/// changes marked via [`word_diff`](super::word_diff). A run with more lines on one side pairs where its lines
/// match best instead, splitting it into the unpaired lines before the pairs, the pairs, and
/// the unpaired lines after them, each laid out removed first. Lines never cross an unchanged
/// line.
pub fn pair_lines(hunks: &mut [Hunk]) {
    if hunks.is_empty() {
        return;
    }
    with_diff_scratch(|scratch| {
        for h in hunks {
            let mut lines = Vec::with_capacity(h.lines.len());
            for mut l in std::mem::take(&mut h.lines) {
                l.pair = None;
                l.changes.clear();
                match l.kind {
                    LineKind::Removed => scratch.run_old.push(l),
                    LineKind::Added => scratch.run_new.push(l),
                    LineKind::Context => {
                        push_run(&mut lines, &mut scratch.run_old, &mut scratch.run_new, &mut scratch.word);
                        lines.push(l);
                    }
                }
            }
            push_run(&mut lines, &mut scratch.run_old, &mut scratch.run_new, &mut scratch.word);
            h.lines = lines;
        }
    });
}

/// Appends a run of removed and added lines to `lines`, block by block, pairing each block's
/// lines (`iterateOverDiff` pairs a change block's lines by index; `renderDiffWithHighlighter`
/// marks the word changes of each pair).
fn push_run(
    lines: &mut Vec<Line>,
    run_old: &mut Vec<Line>,
    run_new: &mut Vec<Line>,
    scratch: &mut WordDiffScratch,
) {
    if run_old.is_empty() && run_new.is_empty() {
        return;
    }
    let blocks = blocks(run_old, run_new, scratch);
    let mut removed = run_old.drain(..);
    let mut added = run_new.drain(..);
    for (d, a) in blocks {
        if d + a == 0 {
            continue;
        }
        let start = lines.len();
        lines.extend(removed.by_ref().take(d));
        lines.extend(added.by_ref().take(a));
        for k in 0..d.min(a) {
            let (i, j) = (start + k, start + d + k);
            let (old, new) = word_diff_with_scratch(&lines[i].text, &lines[j].text, scratch);
            lines[i].pair = Some(j);
            if let Some(range) = old {
                lines[i].changes.reserve_exact(1);
                lines[i].changes.push(range);
            }
            lines[j].pair = Some(i);
            if let Some(range) = new {
                lines[j].changes.reserve_exact(1);
                lines[j].changes.push(range);
            }
        }
    }
}

/// The blocks a run of `removed` and `added` lines splits into, as `(removed, added)` counts:
/// the whole run, unless it has more lines on one side and pairing its lines shifted past some
/// of the longer side's matches better than pairing them in order (`realignChangeBlock`).
fn blocks(removed: &[Line], added: &[Line], scratch: &mut WordDiffScratch) -> [(usize, usize); 3] {
    let (d, a) = (removed.len(), added.len());
    let (pairs, surplus) = (d.min(a), d.abs_diff(a));
    if pairs == 0
        || surplus == 0
        || pairs.saturating_mul(surplus.saturating_add(1)) > MAX_COMPARISONS
    {
        return [(d, a), (0, 0), (0, 0)];
    }
    scratch.stripped_buf.clear();
    let total_bytes: usize = removed.iter().chain(added).map(|l| l.text.len()).sum();
    scratch.stripped_buf.reserve(total_bytes);
    scratch.stripped_spans.clear();
    scratch.stripped_spans.reserve(d + a);
    for l in removed.iter().chain(added) {
        let start = scratch.stripped_buf.len();
        push_stripped(l, &mut scratch.stripped_buf);
        scratch
            .stripped_spans
            .push(start..scratch.stripped_buf.len());
    }
    let (removed_spans, added_spans) = scratch.stripped_spans.split_at(d);
    let buf = scratch.stripped_buf.as_slice();
    let longer_added = a > d;
    let max_score = pairs as f64;
    let base_score: f64 = (0..pairs)
        .map(|k| similarity(&buf[removed_spans[k].clone()], &buf[added_spans[k].clone()]))
        .sum();
    let mut best = (0, base_score + max_score * MIN_GAIN);
    // `similarity` always lies in `0.0..=1.0` and `pairs <= MAX_COMPARISONS / 2` is exact in
    // `f64`, so monotonic IEEE-754 rounding keeps every shifted left-fold sum `<= max_score`.
    // Under strict `>`, no shifted offset can beat `best.1 >= max_score`.
    if best.1 >= max_score {
        return [(d, a), (0, 0), (0, 0)];
    }
    'offsets: for offset in 1..=surplus {
        let (shift_removed, shift_added) = if longer_added {
            (0, offset)
        } else {
            (offset, 0)
        };
        let mut score = 0.0;
        for k in 0..pairs {
            score += similarity(
                &buf[removed_spans[k + shift_removed].clone()],
                &buf[added_spans[k + shift_added].clone()],
            );
            let remaining = pairs - 1 - k;
            // Sequential `f64` additions of `<= 1.0` can exceed a single `score + remaining` by a
            // few ULPs; `1e-12` per remaining term exceeds worst-case rounding at `pairs <= 2048`.
            if remaining > 0 && score + remaining as f64 * (1.0 + 1e-12) <= best.1 {
                continue 'offsets;
            }
        }
        if score > best.1 {
            best = (offset, score);
            if best.1 >= max_score {
                break;
            }
        }
    }
    let offset = best.0;
    if offset == 0 {
        return [(d, a), (0, 0), (0, 0)];
    }
    if longer_added {
        [(0, offset), (pairs, pairs), (0, a - pairs - offset)]
    } else {
        [(offset, 0), (pairs, pairs), (d - pairs - offset, 0)]
    }
}

/// Appends a line's text without whitespace, in UTF-16 code units, as Pierre compares lines
/// (`line.replace(/\s+/g, "")`).
pub(super) fn push_stripped(l: &Line, out: &mut Vec<u16>) {
    if l.text.is_ascii() {
        for &b in l.text.as_bytes() {
            // Match `words::js_space` on ASCII (unlike `u8::is_ascii_whitespace`, `0x0b` is space).
            if !matches!(b, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ') {
                out.push(u16::from(b));
            }
        }
        return;
    }
    let mut buf = [0; 2];
    for c in l.text.chars().filter(|&c| !js_space(c)) {
        out.extend_from_slice(c.encode_utf16(&mut buf));
    }
}

/// Longest common prefix of `a` and `b`, comparing 4 `u16` code units (64 bits) per step before
/// draining the at-most-3-element mismatched chunk or tail.
#[inline]
fn common_u16_prefix(a: &[u16], b: &[u16]) -> usize {
    let limit = a.len().min(b.len());
    let chunk_elems = limit & !3;
    let a_chunks = a[..chunk_elems].as_chunks::<4>().0;
    let b_chunks = b[..chunk_elems].as_chunks::<4>().0;
    let shared = a_chunks.len().min(b_chunks.len());
    let mut i = 0usize;
    while i < shared && a_chunks[i] == b_chunks[i] {
        i += 1;
    }
    let mut matched = i * 4;
    while matched < limit && a[matched] == b[matched] {
        matched += 1;
    }
    matched
}

/// Longest common suffix of `a` and `b`, comparing 4 `u16` code units (64 bits) per step from
/// the end before draining the at-most-3-element mismatched chunk or tail.
#[inline]
fn common_u16_suffix(a: &[u16], b: &[u16]) -> usize {
    let limit = a.len().min(b.len());
    let chunk_elems = limit & !3;
    let a_chunks = a[a.len() - chunk_elems..].as_chunks::<4>().0;
    let b_chunks = b[b.len() - chunk_elems..].as_chunks::<4>().0;
    let shared = a_chunks.len().min(b_chunks.len());
    let mut i = 0usize;
    while i < shared && a_chunks[shared - 1 - i] == b_chunks[shared - 1 - i] {
        i += 1;
    }
    let mut matched = i * 4;
    while matched < limit && a[a.len() - 1 - matched] == b[b.len() - 1 - matched] {
        matched += 1;
    }
    matched
}

/// How alike two lines are, 0 to 1: the share of the longer one their common start and end
/// cover (`lineSimilarity`).
///
/// Fuses the full-equality check into the single 4-`u16` chunked prefix scan so equal-length
/// lines sharing a long prefix are scanned once instead of twice.
pub(super) fn similarity(a: &[u16], b: &[u16]) -> f64 {
    let (max, min) = (a.len().max(b.len()), a.len().min(b.len()));
    if min == 0 {
        return if max == 0 { 1.0 } else { 0.0 };
    }
    let prefix = common_u16_prefix(a, b);
    if prefix == min {
        return if max == min { 1.0 } else { prefix as f64 / max as f64 };
    }
    let rem = min - prefix;
    let suffix = common_u16_suffix(&a[a.len() - rem..], &b[b.len() - rem..]);
    (prefix + suffix) as f64 / max as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: LineKind, text: &str) -> Line {
        Line::new(kind, None, None, text)
    }

    #[test]
    fn blocks_reuses_stripped_scratch_without_stale_state() {
        let mut scratch = WordDiffScratch::default();
        let rem_a = [line(LineKind::Removed, "let value = alpha + beta + gamma;")];
        let add_a = [
            line(LineKind::Added, "// one \u{1f600}"),
            line(LineKind::Added, "// two"),
            line(LineKind::Added, "  let\tvalue = alpha + beta + delta;"),
            line(LineKind::Added, "// four"),
        ];
        assert_eq!(blocks(&rem_a, &add_a, &mut scratch), [(0, 2), (1, 1), (0, 1)]);
        let buf_cap = scratch.stripped_buf.capacity();
        let spans_cap = scratch.stripped_spans.capacity();
        assert!(buf_cap > 0 && spans_cap > 0);

        let rem_b = [
            line(LineKind::Removed, "// x"),
            line(LineKind::Removed, "let n = 1;"),
            line(LineKind::Removed, "// y"),
        ];
        let add_b = [line(LineKind::Added, "let n = 2;")];
        assert_eq!(blocks(&rem_b, &add_b, &mut scratch), [(1, 0), (1, 1), (1, 0)]);
        assert_eq!(scratch.stripped_buf.capacity(), buf_cap);
        assert_eq!(scratch.stripped_spans.capacity(), spans_cap);

        let rem_c = [line(LineKind::Removed, "alpha")];
        let add_c = [line(LineKind::Added, "beta"), line(LineKind::Added, "gamma")];
        assert_eq!(blocks(&rem_c, &add_c, &mut scratch), [(1, 2), (0, 0), (0, 0)]);

        let rem_eq = [line(LineKind::Removed, "a"), line(LineKind::Removed, "b")];
        let add_eq = [line(LineKind::Added, "c"), line(LineKind::Added, "d")];
        assert_eq!(blocks(&rem_eq, &add_eq, &mut scratch), [(2, 2), (0, 0), (0, 0)]);
    }

    #[test]
    fn pair_lines_reuses_buffers_across_hunks_and_repairs_cleanly() {
        let mut hunks = [
            Hunk {
                old_start: 1,
                old_count: 3,
                new_start: 1,
                new_count: 2,
                section: String::new(),
                lines: vec![
                    line(LineKind::Removed, "// header"),
                    line(LineKind::Removed, "let count = 1;"),
                    line(LineKind::Added, "let total = 1;"),
                    line(LineKind::Context, "keep();"),
                ],
            },
            Hunk {
                old_start: 10,
                old_count: 3,
                new_start: 10,
                new_count: 3,
                section: String::new(),
                lines: vec![
                    line(LineKind::Removed, ";;"),
                    line(LineKind::Added, ":;"),
                    line(LineKind::Context, "mid();"),
                    line(LineKind::Removed, "same"),
                    line(LineKind::Added, "same"),
                ],
            },
        ];
        pair_lines(&mut hunks);
        assert_eq!(hunks[0].lines[0].pair, None);
        assert_eq!(hunks[0].lines[1].pair, Some(2));
        assert_eq!(hunks[0].lines[1].changes, vec![4..9]);
        assert_eq!(hunks[0].lines[2].pair, Some(1));
        assert_eq!(hunks[0].lines[2].changes, vec![4..9]);
        assert_eq!(hunks[1].lines[0].changes, vec![1..2]);
        assert_eq!(hunks[1].lines[1].changes, vec![0..1]);
        assert!(hunks[1].lines[3].changes.is_empty());
        assert!(hunks[1].lines[4].changes.is_empty());

        let old_cap = hunks[0].lines[1].changes.capacity();
        pair_lines(&mut hunks);
        assert_eq!(hunks[0].lines[1].changes, vec![4..9]);
        assert_eq!(hunks[0].lines[1].changes.capacity(), old_cap);
    }

    fn blocks_unpruned(removed: &[Line], added: &[Line]) -> [(usize, usize); 3] {
        let (d, a) = (removed.len(), added.len());
        let (pairs, surplus) = (d.min(a), d.abs_diff(a));
        if pairs == 0
            || surplus == 0
            || pairs.saturating_mul(surplus.saturating_add(1)) > MAX_COMPARISONS
        {
            return [(d, a), (0, 0), (0, 0)];
        }
        let strip = |ls: &[Line]| -> Vec<Vec<u16>> {
            ls.iter()
                .map(|l| {
                    let mut out = Vec::new();
                    push_stripped(l, &mut out);
                    out
                })
                .collect()
        };
        let (rem, add) = (strip(removed), strip(added));
        let longer_added = a > d;
        let mut best = (0, -1.0);
        for offset in 0..=surplus {
            let (sr, sa) = if longer_added { (0, offset) } else { (offset, 0) };
            let score: f64 = (0..pairs)
                .map(|k| similarity(&rem[k + sr], &add[k + sa]))
                .sum();
            if offset == 0 {
                best = (0, score + pairs as f64 * MIN_GAIN);
            } else if score > best.1 {
                best = (offset, score);
            }
        }
        let offset = best.0;
        if offset == 0 {
            return [(d, a), (0, 0), (0, 0)];
        }
        if longer_added {
            [(0, offset), (pairs, pairs), (0, a - pairs - offset)]
        } else {
            [(offset, 0), (pairs, pairs), (d - pairs - offset, 0)]
        }
    }

    #[test]
    fn blocks_pruning_matches_unpruned_scan_and_similarity_bounds() {
        let mut scratch = WordDiffScratch::default();
        let make = |kind, items: &[&str]| -> Vec<Line> {
            items.iter().map(|s| line(kind, s)).collect()
        };
        let boundary: &[(&[&str], &[&str])] = &[
            (&["ab", "cd"], &["ax", "cy", "ab", "cd"]),
            (&["abc", "def"], &["axx", "dxx", "abc", "def"]),
            (&["ab"], &["zz", "ab", "zz", "ab"]),
            (&["zz", "ab", "zz", "ab"], &["ab"]),
            (&["ax", "cy", "ab", "cd"], &["ab", "cd"]),
            (&["", "ab"], &["", "ab", "zz", "", "ab"]),
            (
                &["k0", "k1", "k2", "k3"],
                &["z0", "z1", "z2", "z3", "k0", "k1", "k2", "k3"],
            ),
        ];
        for &(r, a) in boundary {
            let rem = make(LineKind::Removed, r);
            let add = make(LineKind::Added, a);
            assert_eq!(blocks(&rem, &add, &mut scratch), blocks_unpruned(&rem, &add));
        }
        let pool = [
            "",
            "a",
            "b",
            "ab",
            "ax",
            "xb",
            "abc",
            "abd",
            "xbc",
            "ab c",
            "  ",
            "\u{1f600}a",
            "\u{1f600}b",
        ];
        let stripped_pool: Vec<Vec<u16>> = pool
            .iter()
            .map(|s| {
                let mut out = Vec::new();
                push_stripped(&line(LineKind::Added, s), &mut out);
                out
            })
            .collect();
        for x in &stripped_pool {
            for y in &stripped_pool {
                let s = similarity(x, y);
                assert!((0.0..=1.0).contains(&s), "out-of-range similarity {s}");
            }
        }
        let mut state = 0xD301_u64;
        let mut next_usize = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 32) as usize
        };
        for _ in 0..300 {
            let d = next_usize() % 13;
            let a = next_usize() % 13;
            let rem: Vec<Line> = (0..d)
                .map(|_| line(LineKind::Removed, pool[next_usize() % pool.len()]))
                .collect();
            let add: Vec<Line> = (0..a)
                .map(|_| line(LineKind::Added, pool[next_usize() % pool.len()]))
                .collect();
            assert_eq!(blocks(&rem, &add, &mut scratch), blocks_unpruned(&rem, &add));
        }
    }
}
