//! Word changes on a pair of lines matching `@pierre/diffs` `word-line` mode
//! (`renderDiffWithHighlighter.js:176-190`, `lineDiffType: "word-line"`,
//! `maxLineDiffLength: 1000`). Uses jsdiff's `diffWordsWithSpace` (`diff` 9.0.0,
//! `libesm/diff/word.js:267-281` over `libesm/diff/base.js`), returning one enclosing byte range
//! per side from its first changed word to its last (`pushWordLineDecorations`,
//! `renderDiffWithHighlighter.js:146-175`), so `"MAX_RETRIES = 3"` against `"MAX_ATTEMPTS = 5"`
//! produces one range covering the unchanged `" = "` between them.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::num::NonZeroU32;
use std::ops::Range;

use super::scratch::{clear_and_cap_vec, with_diff_scratch};

/// Lines longer than this (in UTF-16 units, as JavaScript counts) get no word changes.
const MAX_LINE_DIFF_LENGTH: usize = 1000;

/// Reusable scratch buffers shared across [`word_diff_with_scratch`],
/// [`word_diff_ranges_with_scratch`], and similarity-shifted line pairing in `pairs.rs`.
///
/// Invariants: every slot in `span_best` and `path_best` is `None` and every slot in
/// `intern.slots` is [`NO_TOKEN`] on entry to and exit from the diff entry points, so each call
/// clears only the prefix or `2 * edit_len + 1` diagonals it touched rather than the whole buffer.
#[derive(Default)]
pub(super) struct WordDiffScratch {
    ta: Vec<Range<usize>>,
    tb: Vec<Range<usize>>,
    ids_a: Vec<u16>,
    ids_b: Vec<u16>,
    intern: TokenInterner,
    span_best: Vec<Option<SpanPath>>,
    nodes: Vec<Node>,
    path_best: Vec<Option<Path>>,
    pub(super) stripped_buf: Vec<u16>,
    pub(super) stripped_spans: Vec<Range<usize>>,
}

impl WordDiffScratch {
    pub(super) fn clear_and_cap(&mut self, cap: usize) -> usize {
        clear_and_cap_vec(&mut self.ta, cap)
            | clear_and_cap_vec(&mut self.tb, cap)
            | clear_and_cap_vec(&mut self.ids_a, cap)
            | clear_and_cap_vec(&mut self.ids_b, cap)
            | clear_and_cap_vec(&mut self.intern.slots, cap)
            | clear_and_cap_vec(&mut self.intern.refs, cap)
            | clear_and_cap_vec(&mut self.span_best, cap)
            | clear_and_cap_vec(&mut self.nodes, cap)
            | clear_and_cap_vec(&mut self.path_best, cap)
            | clear_and_cap_vec(&mut self.stripped_buf, cap)
            | clear_and_cap_vec(&mut self.stripped_spans, cap)
    }
}

/// Returns whether `s` exceeds [`MAX_LINE_DIFF_LENGTH`] UTF-16 code units.
fn exceeds_line_diff_limit(s: &str) -> bool {
    // Every UTF-8 codepoint uses at least as many bytes as UTF-16 code units, so lines within
    // `MAX_LINE_DIFF_LENGTH` bytes never exceed the UTF-16 limit.
    s.len() > MAX_LINE_DIFF_LENGTH
        && s.encode_utf16().take(MAX_LINE_DIFF_LENGTH + 1).count() > MAX_LINE_DIFF_LENGTH
}

/// The byte range of `old` and of `new` that differs, each from its first changed word to its
/// last; `None` on a side where nothing was removed or added, or when either line exceeds 1,000
/// UTF-16 code units.
pub fn word_diff(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    if old == new || exceeds_line_diff_limit(old) || exceeds_line_diff_limit(new) {
        return (None, None);
    }
    with_diff_scratch(|scratch| word_diff_inner(old, new, &mut scratch.word))
}

/// Like [`word_diff`], reusing `scratch` buffers across calls to avoid per-line allocations.
pub(super) fn word_diff_with_scratch(
    old: &str,
    new: &str,
    scratch: &mut WordDiffScratch,
) -> (Option<Range<usize>>, Option<Range<usize>>) {
    if old == new || exceeds_line_diff_limit(old) || exceeds_line_diff_limit(new) {
        return (None, None);
    }
    word_diff_inner(old, new, scratch)
}

fn word_diff_inner(old: &str, new: &str, scratch: &mut WordDiffScratch) -> (Option<Range<usize>>, Option<Range<usize>>) {
    tokenize_into(old, &mut scratch.ta);
    tokenize_into(new, &mut scratch.tb);
    let (pre, mut suf) = common_affixes(old, &scratch.ta, new, &scratch.tb);
    let ta_end = scratch.ta.len() - suf;
    let tb_end = scratch.tb.len() - suf;
    if pre == ta_end && pre == tb_end {
        return (None, None);
    }
    // Forward Myers greedily matches repeated tokens to the left, so stripping a common suffix
    // preserves exact tie-breaking only when its leading token is absent from both trimmed
    // middles (forcing every shortest edit script to pair that suffix in place).
    if suf > 0 {
        let anchor = &old[scratch.ta[ta_end].clone()];
        let anchor_in_mid = scratch.ta[pre..ta_end]
            .iter()
            .any(|r| &old[r.clone()] == anchor)
            || scratch.tb[pre..tb_end]
                .iter()
                .any(|r| &new[r.clone()] == anchor);
        if anchor_in_mid {
            suf = 0;
        }
    }
    let ta_mid = &scratch.ta[pre..scratch.ta.len() - suf];
    let tb_mid = &scratch.tb[pre..scratch.tb.len() - suf];
    if ta_mid.is_empty()
        || tb_mid.is_empty()
        || (ta_mid.len() == 1 && tb_mid.len() == 1)
        || outer_tokens_absent(old, ta_mid, new, tb_mid)
    {
        return (full_span(ta_mid), full_span(tb_mid));
    }
    scratch.intern.intern_pair(
        Tokens {
            text: old,
            ranges: ta_mid,
        },
        Tokens {
            text: new,
            ranges: tb_mid,
        },
        &mut scratch.ids_a,
        &mut scratch.ids_b,
    );
    let winner = diff_enclosing_spans(&scratch.ids_a, &scratch.ids_b, &mut scratch.span_best);
    (
        enclosing_range(ta_mid, winner.first_rem, winner.last_rem),
        enclosing_range(tb_mid, winner.first_add, winner.last_add),
    )
}

/// Maximum `old_tokens * new_tokens` product passed to multi-token Myers/LCS diffing inside
/// [`word_diff_ranges`]; inputs beyond this budget fall back to a single prefix/suffix-trimmed
/// enclosing byte range per side so huge lines stay `O(N)` with no quadratic allocation.
const MAX_WORD_DIFF_CELLS: usize = 65_536;

fn trimmed_enclosing_ranges(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let mut prefix = 0usize;
    for (a, b) in old.chars().zip(new.chars()) {
        if a != b {
            break;
        }
        prefix += a.len_utf8();
    }
    let old_rem = &old[prefix..];
    let new_rem = &new[prefix..];
    let mut suffix = 0usize;
    for (a, b) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
        if a != b {
            break;
        }
        suffix += a.len_utf8();
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    let ra = if prefix < old_end { vec![prefix..old_end] } else { Vec::new() };
    let rb = if prefix < new_end { vec![prefix..new_end] } else { Vec::new() };
    (ra, rb)
}

/// Distinct, coalesced changed UTF-8 byte ranges for `old` and `new` using multi-token shortest
/// edit script (LCS dual) over the same word tokenizer as [`word_diff`].
///
/// Unlike [`word_diff`] (which returns a single enclosing range per side), unchanged tokens between
/// edits stay unhighlighted. Lines exceeding [`MAX_LINE_DIFF_LENGTH`] UTF-16 code units or
/// [`MAX_WORD_DIFF_CELLS`] token-pair cells fall back to a single char-boundary prefix/suffix
/// trimmed range per side in linear time and memory.
pub fn word_diff_ranges(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old == new {
        return (Vec::new(), Vec::new());
    }
    if exceeds_line_diff_limit(old) || exceeds_line_diff_limit(new) {
        return trimmed_enclosing_ranges(old, new);
    }
    with_diff_scratch(|scratch| word_diff_ranges_with_scratch(old, new, &mut scratch.word))
}

fn word_diff_ranges_with_scratch(old: &str, new: &str, scratch: &mut WordDiffScratch) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    tokenize_into(old, &mut scratch.ta);
    tokenize_into(new, &mut scratch.tb);
    let (pre, suf) = common_affixes(old, &scratch.ta, new, &scratch.tb);
    let ta_mid = &scratch.ta[pre..scratch.ta.len() - suf];
    let tb_mid = &scratch.tb[pre..scratch.tb.len() - suf];
    if ta_mid.is_empty()
        || tb_mid.is_empty()
        || (ta_mid.len() == 1 && tb_mid.len() == 1)
        || ta_mid.len().saturating_mul(tb_mid.len()) > MAX_WORD_DIFF_CELLS
    {
        return (
            full_span(ta_mid).into_iter().collect(),
            full_span(tb_mid).into_iter().collect(),
        );
    }
    let last = diff_tokens(
        Tokens { text: old, ranges: ta_mid },
        Tokens { text: new, ranges: tb_mid },
        &mut scratch.nodes,
        &mut scratch.path_best,
    );
    collect_ranges(&scratch.nodes, ta_mid, tb_mid, last)
}

fn common_affixes(
    old: &str,
    ta: &[Range<usize>],
    new: &str,
    tb: &[Range<usize>],
) -> (usize, usize) {
    let min_len = ta.len().min(tb.len());
    let mut pre = 0usize;
    while pre < min_len && old[ta[pre].clone()] == new[tb[pre].clone()] {
        pre += 1;
    }
    let mut suf = 0usize;
    while pre + suf < min_len
        && old[ta[ta.len() - 1 - suf].clone()] == new[tb[tb.len() - 1 - suf].clone()]
    {
        suf += 1;
    }
    (pre, suf)
}

fn full_span(toks: &[Range<usize>]) -> Option<Range<usize>> {
    let first = toks.first()?;
    let last = toks.last()?;
    Some(first.start..last.end)
}

/// Returns `true` when both outer tokens of `ta` are absent from `tb` and both outer tokens of
/// `tb` are absent from `ta`. Every valid edit script must then edit all four endpoints, so the
/// enclosing changed ranges are the full trimmed slices regardless of tie-breaking.
fn outer_tokens_absent(old: &str, ta: &[Range<usize>], new: &str, tb: &[Range<usize>]) -> bool {
    let (Some(a_first), Some(a_last), Some(b_first), Some(b_last)) =
        (ta.first(), ta.last(), tb.first(), tb.last())
    else {
        return false;
    };
    let (a0, a1) = (&old[a_first.clone()], &old[a_last.clone()]);
    if tb.iter().any(|r| {
        let tok = &new[r.clone()];
        tok == a0 || tok == a1
    }) {
        return false;
    }
    let (b0, b1) = (&new[b_first.clone()], &new[b_last.clone()]);
    !ta.iter().any(|r| {
        let tok = &old[r.clone()];
        tok == b0 || tok == b1
    })
}

fn enclosing_range(toks: &[Range<usize>], first: u16, last: u16) -> Option<Range<usize>> {
    if first == NO_TOKEN {
        return None;
    }
    Some(toks[first as usize].start..toks[last as usize].end)
}

#[cfg(test)]
fn enclosing_spans(
    nodes: &[Node],
    ta: &[Range<usize>],
    tb: &[Range<usize>],
    mut last: Option<NonZeroU32>,
) -> (Option<Range<usize>>, Option<Range<usize>>) {
    let (mut a, mut b) = (ta.len(), tb.len());
    let (mut ra, mut rb): (Option<Range<usize>>, Option<Range<usize>>) = (None, None);
    let extend_back =
        |r: &mut Option<Range<usize>>, toks: &[Range<usize>], from: usize, to: usize| {
            let (start, end) = (toks[from].start, toks[to - 1].end);
            *r = Some(start..r.as_ref().map_or(end, |r| r.end));
        };
    while let Some(i) = last {
        let node = &nodes[i.get() as usize - 1];
        let count = node.c.count as usize;
        match node.c.edit {
            Edit::Removed => {
                extend_back(&mut ra, ta, a - count, a);
                a -= count;
            }
            Edit::Added => {
                extend_back(&mut rb, tb, b - count, b);
                b -= count;
            }
            Edit::Kept => {
                a -= count;
                b -= count;
            }
        }
        last = node.prev;
    }
    (ra, rb)
}

fn collect_ranges(
    nodes: &[Node],
    ta: &[Range<usize>],
    tb: &[Range<usize>],
    mut last: Option<NonZeroU32>,
) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let (mut a, mut b) = (ta.len(), tb.len());
    let (mut ra, mut rb): (Vec<Range<usize>>, Vec<Range<usize>>) = (Vec::new(), Vec::new());
    let push_back = |out: &mut Vec<Range<usize>>, toks: &[Range<usize>], from: usize, to: usize| {
        let (start, end) = (toks[from].start, toks[to - 1].end);
        if let Some(prev) = out.last_mut()
            && prev.start == end
        {
            prev.start = start;
        } else {
            out.push(start..end);
        }
    };
    while let Some(i) = last {
        let node = &nodes[i.get() as usize - 1];
        let count = node.c.count as usize;
        match node.c.edit {
            Edit::Removed => {
                push_back(&mut ra, ta, a - count, a);
                a -= count;
            }
            Edit::Added => {
                push_back(&mut rb, tb, b - count, b);
                b -= count;
            }
            Edit::Kept => {
                a -= count;
                b -= count;
            }
        }
        last = node.prev;
    }
    ra.reverse();
    rb.reverse();
    (ra, rb)
}

/// JavaScript's `\s`: WhiteSpace and LineTerminator (`U+FEFF` included, `U+0085` excluded).
pub(super) const fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

const CLS_OTHER: u8 = 0;
const CLS_CR: u8 = 1;
const CLS_WORD: u8 = 2;
const CLS_SPACE: u8 = 3;

const ASCII_CLASS_INIT: [u8; 128] = {
    let mut lut = [CLS_OTHER; 128];
    let mut b = 0u8;
    while b < 128 {
        let ch = b as char;
        lut[b as usize] = if ch == '\r' { CLS_CR } else if word_char(ch) { CLS_WORD } else if js_space(ch) && ch != '\n' { CLS_SPACE } else { CLS_OTHER };
        b += 1;
    }
    lut
};
static ASCII_CLASS: [u8; 128] = ASCII_CLASS_INIT;

const _: () = {
    let mut b = 0u8;
    while b < 128 {
        let expected = match b { b'\r' => CLS_CR, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' => CLS_WORD, b'\t' | 0x0b | 0x0c | b' ' => CLS_SPACE, _ => CLS_OTHER };
        assert!(ASCII_CLASS_INIT[b as usize] == expected && word_char(b as char) == (expected == CLS_WORD));
        assert!((js_space(b as char) && b != b'\n' && b != b'\r') == (expected == CLS_SPACE));
        b += 1;
    }
};

/// jsdiff's `WordsWithSpaceDiff.tokenize` (`word.js:268-276`): a line break, a run of word
/// characters, a run of other whitespace, or any other single character.
fn tokenize_into(s: &str, out: &mut Vec<Range<usize>>) {
    out.clear();
    if s.is_empty() {
        return;
    }
    out.reserve((s.len() / 4).max(4));
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut prev = CLS_OTHER;
    let mut push = |cls: u8, start: usize, end: usize| {
        if cls != CLS_OTHER && prev == cls && let Some(last) = out.last_mut() {
            last.end = end;
        } else {
            out.push(start..end);
        }
        prev = cls;
    };
    while i < len {
        let b = bytes[i];
        if b < 0x80 {
            let cls = ASCII_CLASS[b as usize];
            if cls >= CLS_WORD {
                let start = i;
                i += 1;
                while i < len && bytes[i] < 0x80 && ASCII_CLASS[bytes[i] as usize] == cls {
                    i += 1;
                }
                push(cls, start, i);
            } else if cls == CLS_CR && i + 1 < len && bytes[i + 1] == b'\n' {
                push(CLS_OTHER, i, i + 2);
                i += 2;
            } else {
                push(CLS_OTHER, i, i + 1);
                i += 1;
            }
        } else {
            let Some(c) = s[i..].chars().next() else { break };
            let end = i + c.len_utf8();
            let cls = if word_char(c) { CLS_WORD } else if js_space(c) { CLS_SPACE } else { CLS_OTHER };
            push(cls, i, end);
            i = end;
        }
    }
}

/// jsdiff's `extendedWordChars` (`word.js:23`).
const fn word_char(c: char) -> bool {
    matches!(
        c,
        'a'..='z'
            | 'A'..='Z'
            | '0'..='9'
            | '_'
            | '\u{AD}'
            | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{2C6}'
            | '\u{2C8}'..='\u{2D7}'
            | '\u{2DE}'..='\u{2FF}'
            | '\u{1E00}'..='\u{1EFF}'
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Kept,
    Added,
    Removed,
}

/// A run of tokens one edit covers.
#[derive(Clone, Copy)]
struct Component {
    count: u32,
    edit: Edit,
}

/// A component in the shared list paths grow from, linked to the one before it (1-based index).
struct Node {
    c: Component,
    prev: Option<NonZeroU32>,
}

/// How far along a diagonal a path has reached, and its last component (1-based index).
#[derive(Clone, Copy)]
struct Path {
    old_pos: i32,
    last: Option<NonZeroU32>,
}

struct Tokens<'a> {
    text: &'a str,
    ranges: &'a [Range<usize>],
}

impl Tokens<'_> {
    fn token(&self, i: usize) -> &str {
        &self.text[self.ranges[i].clone()]
    }
}

/// Sentinel `u16` token index meaning "no edit recorded" or "absent from `old`".
const NO_TOKEN: u16 = u16::MAX;

/// Reusable open-addressing token interner backed by SipHash ([`RandomState`]).
#[derive(Default)]
struct TokenInterner {
    hasher: Option<RandomState>,
    slots: Vec<u16>,
    refs: Vec<u16>,
}

impl TokenInterner {
    /// Interns `old` tokens into dense `0..unique` IDs and maps each token of `new` to its
    /// matching `old` ID, or [`NO_TOKEN`] when absent from `old`.
    fn intern_pair(
        &mut self,
        old: Tokens<'_>,
        new: Tokens<'_>,
        ids_a: &mut Vec<u16>,
        ids_b: &mut Vec<u16>,
    ) {
        debug_assert!(old.ranges.len() < NO_TOKEN as usize);
        ids_a.clear();
        ids_a.reserve(old.ranges.len());
        ids_b.clear();
        ids_b.reserve(new.ranges.len());
        self.refs.clear();
        let cap = old.ranges.len().saturating_mul(2).max(16).next_power_of_two();
        if self.slots.len() < cap {
            self.slots.resize(cap, NO_TOKEN);
        }
        let hasher: &RandomState = self.hasher.get_or_insert_with(RandomState::new);
        let mask = cap - 1;
        for i in 0..old.ranges.len() {
            let tok = old.token(i);
            let mut slot = hasher.hash_one(tok) as usize & mask;
            let id = loop {
                let entry = self.slots[slot];
                if entry == NO_TOKEN {
                    let next = self.refs.len() as u16;
                    self.refs.push(i as u16);
                    self.slots[slot] = next;
                    break next;
                }
                if old.token(self.refs[entry as usize] as usize) == tok {
                    break entry;
                }
                slot = (slot + 1) & mask;
            };
            ids_a.push(id);
        }
        for i in 0..new.ranges.len() {
            let tok = new.token(i);
            let mut slot = hasher.hash_one(tok) as usize & mask;
            let id = loop {
                let entry = self.slots[slot];
                if entry == NO_TOKEN {
                    break NO_TOKEN;
                }
                if old.token(self.refs[entry as usize] as usize) == tok {
                    break entry;
                }
                slot = (slot + 1) & mask;
            };
            ids_b.push(id);
        }
        self.slots[..cap].fill(NO_TOKEN);
    }
}

/// Furthest-reaching old-side index on a diagonal together with the first and last edited token
/// indices on each side ([`NO_TOKEN`] when no token on that side has been edited yet).
#[derive(Clone, Copy)]
struct SpanPath {
    old_pos: i32,
    first_rem: u16,
    last_rem: u16,
    first_add: u16,
    last_add: u16,
}

impl SpanPath {
    const EMPTY: SpanPath = SpanPath {
        old_pos: -1,
        first_rem: NO_TOKEN,
        last_rem: NO_TOKEN,
        first_add: NO_TOKEN,
        last_add: NO_TOKEN,
    };

    fn with_added(mut self, idx: u16) -> SpanPath {
        if self.first_add == NO_TOKEN {
            self.first_add = idx;
        }
        self.last_add = idx;
        self
    }

    fn with_removed(mut self, idx: u16) -> SpanPath {
        self.old_pos += 1;
        if self.first_rem == NO_TOKEN {
            self.first_rem = idx;
        }
        self.last_rem = idx;
        self
    }
}

const _: () = {
    assert!(MAX_LINE_DIFF_LENGTH * 2 < NO_TOKEN as usize);
    assert!(std::mem::size_of::<SpanPath>() <= 12);
    assert!(std::mem::size_of::<Option<SpanPath>>() <= 16);
};

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Component>() <= 8);
    assert!(std::mem::size_of::<Node>() <= 12);
    assert!(std::mem::size_of::<Path>() <= 8);
    assert!(std::mem::size_of::<Option<Path>>() <= 12);
};

/// Enclosing-span variant of [`diff_tokens`] over `u16`-interned tokens.
///
/// Tracks `(first_rem, last_rem, first_add, last_add)` inline on each diagonal without allocating
/// [`Node`] entries, matching [`diff_tokens`]'s diagonal ordering, edge pruning, and tie-breaking
/// identically. Leaves every slot in `best` reset to `None`.
fn diff_enclosing_spans(old: &[u16], new: &[u16], best: &mut Vec<Option<SpanPath>>) -> SpanPath {
    let (old_len, new_len) = (old.len() as i32, new.len() as i32);
    let mut first = SpanPath::EMPTY;
    let new_pos = advance_common_ids(&mut first, old, new, 0);
    if first.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return first;
    }
    let off = old_len + new_len + 1;
    let best_len = (2 * off + 1) as usize;
    if best.len() < best_len {
        best.resize(best_len, None);
    }
    let at = |d: i32| (d + off) as usize;
    best[at(0)] = Some(first);
    let (mut min_d, mut max_d) = (i32::MIN, i32::MAX);
    for edit_len in 1..=old_len + new_len {
        let mut d = min_d.max(-edit_len);
        while d <= max_d.min(edit_len) {
            let remove = best[at(d - 1)].take();
            let add = best[at(d + 1)];
            let can_add = add.is_some_and(|p| (0..new_len).contains(&(p.old_pos - d)));
            let can_remove = remove.is_some_and(|p| p.old_pos + 1 < old_len);
            let mut base = match (add, remove) {
                (Some(a), r)
                    if can_add && (!can_remove || r.is_some_and(|r| r.old_pos < a.old_pos)) =>
                {
                    a.with_added((a.old_pos - d) as u16)
                }
                (_, Some(r)) if can_remove => r.with_removed((r.old_pos + 1) as u16),
                _ => {
                    best[at(d)] = None;
                    d += 2;
                    continue;
                }
            };
            let new_pos = advance_common_ids(&mut base, old, new, d);
            if base.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                best[at(-edit_len)..=at(edit_len)].fill(None);
                return base;
            }
            best[at(d)] = Some(base);
            if base.old_pos + 1 >= old_len {
                max_d = max_d.min(d - 1);
            }
            if new_pos + 1 >= new_len {
                min_d = min_d.max(d + 1);
            }
            d += 2;
        }
    }
    best[..best_len].fill(None);
    SpanPath::EMPTY
}

/// Advances `path` along diagonal `d` while interned token IDs match, returning the new position.
fn advance_common_ids(path: &mut SpanPath, old: &[u16], new: &[u16], d: i32) -> i32 {
    let (old_len, new_len) = (old.len() as i32, new.len() as i32);
    let mut old_pos = path.old_pos;
    let mut new_pos = old_pos - d;
    while new_pos + 1 < new_len
        && old_pos + 1 < old_len
        && old[(old_pos + 1) as usize] == new[(new_pos + 1) as usize]
    {
        new_pos += 1;
        old_pos += 1;
    }
    path.old_pos = old_pos;
    new_pos
}

/// jsdiff's `Diff.diffWithOptionsObj` (`base.js:20-133`) without its time and edit limits:
/// Myers' greedy search that branches from the path furthest along the old side, preferring a
/// removal when both reach as far, and stops considering diagonals past the edit graph's edges.
///
/// Returns the 1-based head index into `nodes` for the winning edit path, leaving every slot in
/// `best` reset to `None`.
fn diff_tokens(
    old: Tokens<'_>,
    new: Tokens<'_>,
    nodes: &mut Vec<Node>,
    best: &mut Vec<Option<Path>>,
) -> Option<NonZeroU32> {
    let (old_len, new_len) = (old.ranges.len() as i32, new.ranges.len() as i32);
    nodes.clear();
    nodes.reserve(old.ranges.len() + new.ranges.len() + 1);
    let mut first = Path {
        old_pos: -1,
        last: None,
    };
    let new_pos = extract_common(&mut first, nodes, &old, &new, 0);
    if first.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return first.last;
    }
    let off = old_len + new_len + 1;
    let best_len = (2 * off + 1) as usize;
    if best.len() < best_len {
        best.resize(best_len, None);
    }
    let at = |d: i32| (d + off) as usize;
    best[at(0)] = Some(first);
    let (mut min_d, mut max_d) = (i32::MIN, i32::MAX);
    for edit_len in 1..=old_len + new_len {
        let mut d = min_d.max(-edit_len);
        while d <= max_d.min(edit_len) {
            let remove = best[at(d - 1)].take();
            let add = best[at(d + 1)];
            let can_add = add.is_some_and(|p| (0..new_len).contains(&(p.old_pos - d)));
            let can_remove = remove.is_some_and(|p| p.old_pos + 1 < old_len);
            let mut base = match (add, remove) {
                (Some(a), r)
                    if can_add && (!can_remove || r.is_some_and(|r| r.old_pos < a.old_pos)) =>
                {
                    add_to_path(nodes, a, Edit::Added, 0)
                }
                (_, Some(r)) if can_remove => add_to_path(nodes, r, Edit::Removed, 1),
                _ => {
                    best[at(d)] = None;
                    d += 2;
                    continue;
                }
            };
            let new_pos = extract_common(&mut base, nodes, &old, &new, d);
            if base.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                best[at(-edit_len)..=at(edit_len)].fill(None);
                return base.last;
            }
            best[at(d)] = Some(base);
            if base.old_pos + 1 >= old_len {
                max_d = max_d.min(d - 1);
            }
            if new_pos + 1 >= new_len {
                min_d = min_d.max(d + 1);
            }
            d += 2;
        }
    }
    best[..best_len].fill(None);
    None
}

/// `base.js:134-147`: one more token added or removed, extending the last component when it is
/// the same edit.
fn add_to_path(nodes: &mut Vec<Node>, path: Path, edit: Edit, old_inc: i32) -> Path {
    let node = match path.last.map(|i| &nodes[i.get() as usize - 1]) {
        Some(last) if last.c.edit == edit => Node {
            c: Component {
                count: last.c.count + 1,
                edit,
            },
            prev: last.prev,
        },
        _ => Node {
            c: Component { count: 1, edit },
            prev: path.last,
        },
    };
    nodes.push(node);
    Path {
        old_pos: path.old_pos + old_inc,
        last: NonZeroU32::new(nodes.len() as u32),
    }
}

/// `base.js:148-166`: follows the diagonal while the tokens match, and returns the new side's
/// position.
fn extract_common(
    path: &mut Path,
    nodes: &mut Vec<Node>,
    old: &Tokens<'_>,
    new: &Tokens<'_>,
    d: i32,
) -> i32 {
    let (old_len, new_len) = (old.ranges.len() as i32, new.ranges.len() as i32);
    let mut old_pos = path.old_pos;
    let mut new_pos = old_pos - d;
    let mut common = 0u32;
    while new_pos + 1 < new_len
        && old_pos + 1 < old_len
        && old.token((old_pos + 1) as usize) == new.token((new_pos + 1) as usize)
    {
        new_pos += 1;
        old_pos += 1;
        common += 1;
    }
    if common > 0 {
        nodes.push(Node {
            c: Component {
                count: common,
                edit: Edit::Kept,
            },
            prev: path.last,
        });
        path.last = NonZeroU32::new(nodes.len() as u32);
    }
    path.old_pos = old_pos;
    new_pos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_reuse_matches_fresh_calls_and_clears_best() {
        let mut scratch = WordDiffScratch::default();
        let warm_old = "let first = alpha(one, two, three) + beta(four, five, six);";
        let warm_new = "let second = gamma(seven, eight, nine) + delta(ten, eleven);";
        assert_eq!(
            word_diff_with_scratch(warm_old, warm_new, &mut scratch),
            word_diff(warm_old, warm_new),
        );
        assert!(scratch.span_best.iter().all(Option::is_none));
        assert!(scratch.intern.slots.iter().all(|&s| s == NO_TOKEN));

        let ta_cap = scratch.ta.capacity();
        let tb_cap = scratch.tb.capacity();
        let ids_a_cap = scratch.ids_a.capacity();
        let ids_b_cap = scratch.ids_b.capacity();
        let slots_cap = scratch.intern.slots.capacity();
        let span_best_cap = scratch.span_best.capacity();
        assert!(
            ta_cap > 0
                && tb_cap > 0
                && ids_a_cap > 0
                && ids_b_cap > 0
                && slots_cap > 0
                && span_best_cap > 0
        );

        let long_a = "a".repeat(MAX_LINE_DIFF_LENGTH + 1);
        let long_b = "b".repeat(MAX_LINE_DIFF_LENGTH + 1);
        let cases = [
            ("", ""),
            ("same line", "same line"),
            ("", "hello world"),
            ("hello world", ""),
            ("let x = 1;", "let mut x = 1;"),
            ("foo(a, b);", "foo(a);"),
            ("let count = 1;", "let total = 1;"),
            ("a;x", "b;a;y"),
            (";;", ":;"),
            ("::;", ":;;"),
            ("b;a;a", "a"),
            ("a", "b;a;a"),
            ("   ", "\t\t"),
            ("a\r\nb", "a\nb"),
            ("caf\u{e9} = 1", "caf\u{e9} = 2"),
            ("let a = 1 + 2;", "let b = 3 + 4;"),
            (long_a.as_str(), long_b.as_str()),
            (long_a.as_str(), long_a.as_str()),
        ];
        for (old, new) in cases {
            assert_eq!(
                word_diff_with_scratch(old, new, &mut scratch),
                word_diff(old, new),
            );
            assert!(scratch.span_best.iter().all(Option::is_none));
            assert!(scratch.intern.slots.iter().all(|&s| s == NO_TOKEN));
        }
        assert_eq!(scratch.ta.capacity(), ta_cap);
        assert_eq!(scratch.tb.capacity(), tb_cap);
        assert_eq!(scratch.ids_a.capacity(), ids_a_cap);
        assert_eq!(scratch.ids_b.capacity(), ids_b_cap);
        assert_eq!(scratch.intern.slots.capacity(), slots_cap);
        assert_eq!(scratch.span_best.capacity(), span_best_cap);
    }

    #[test]
    fn single_token_and_pure_edge_fast_paths_skip_myers() {
        let mut scratch = WordDiffScratch::default();
        let cases = [
            ("same", "same", (None, None)),
            ("", "", (None, None)),
            ("", "hello", (None, Some(0..5))),
            ("hello", "", (Some(0..5), None)),
            ("let count = 1;", "let total = 1;", (Some(4..9), Some(4..9))),
            ("let x = 1;", "let mut x = 1;", (None, Some(4..8))),
            ("foo(a, b);", "foo(a);", (Some(5..8), None)),
            ("fn f()", "fn f(a: i32)", (None, Some(5..11))),
            ("fn f(a: i32)", "fn f()", (Some(5..11), None)),
            ("caf\u{e9} = 1", "caf\u{e9} = 2", (Some(8..9), Some(8..9))),
            ("a\r\nb", "a\nb", (Some(1..3), Some(1..2))),
            ("   ", "\t\t", (Some(0..3), Some(0..2))),
        ];
        for (old, new, expected) in cases {
            assert_eq!(word_diff_with_scratch(old, new, &mut scratch), expected);
        }
        assert_eq!(scratch.ids_a.capacity(), 0);
        assert_eq!(scratch.ids_b.capacity(), 0);
        assert_eq!(scratch.intern.slots.capacity(), 0);
        assert_eq!(scratch.span_best.capacity(), 0);
    }

    fn word_diff_reference(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
        if old == new || exceeds_line_diff_limit(old) || exceeds_line_diff_limit(new) {
            return (None, None);
        }
        let mut ta = Vec::new();
        let mut tb = Vec::new();
        tokenize_into(old, &mut ta);
        tokenize_into(new, &mut tb);
        let (pre, mut suf) = common_affixes(old, &ta, new, &tb);
        let ta_end = ta.len() - suf;
        let tb_end = tb.len() - suf;
        if pre == ta_end && pre == tb_end {
            return (None, None);
        }
        if suf > 0 {
            let anchor = &old[ta[ta_end].clone()];
            let anchor_in_mid = ta[pre..ta_end].iter().any(|r| &old[r.clone()] == anchor)
                || tb[pre..tb_end].iter().any(|r| &new[r.clone()] == anchor);
            if anchor_in_mid {
                suf = 0;
            }
        }
        let ta_mid = &ta[pre..ta.len() - suf];
        let tb_mid = &tb[pre..tb.len() - suf];
        if ta_mid.is_empty() || tb_mid.is_empty() || (ta_mid.len() == 1 && tb_mid.len() == 1) {
            return (full_span(ta_mid), full_span(tb_mid));
        }
        let mut nodes = Vec::new();
        let mut best = Vec::new();
        let last = diff_tokens(
            Tokens {
                text: old,
                ranges: ta_mid,
            },
            Tokens {
                text: new,
                ranges: tb_mid,
            },
            &mut nodes,
            &mut best,
        );
        enclosing_spans(&nodes, ta_mid, tb_mid, last)
    }

    #[test]
    fn boundary_absence_shortcut_skips_myers_and_guards_present_edges() {
        let mut scratch = WordDiffScratch::default();
        let skipped = [
            ("alpha;beta", "gamma;delta", (Some(0..10), Some(0..11))),
            ("let x = 1 + 2;", "let y = 3 + 4;", (Some(4..13), Some(4..13))),
            ("alpha beta gamma", "delta epsilon", (Some(0..16), Some(0..13))),
            ("{a:1,b:2}", "[c;3.d;4]", (Some(0..9), Some(0..9))),
            ("x;y", "z", (Some(0..3), Some(0..1))),
        ];
        for (old, new, expected) in skipped {
            assert_eq!(word_diff_with_scratch(old, new, &mut scratch), expected);
            assert_eq!(expected, word_diff_reference(old, new));
        }
        assert_eq!(scratch.ids_a.capacity(), 0);
        assert_eq!(scratch.ids_b.capacity(), 0);
        assert_eq!(scratch.intern.slots.capacity(), 0);
        assert_eq!(scratch.span_best.capacity(), 0);

        for (old, new) in [("x;a;y", "p;q;a"), ("a;x", "b;a;y"), (";;", ":;")] {
            assert_eq!(
                word_diff_with_scratch(old, new, &mut scratch),
                word_diff_reference(old, new),
            );
        }
        assert!(scratch.span_best.capacity() > 0);
        assert!(scratch.span_best.iter().all(Option::is_none));
        assert!(scratch.intern.slots.iter().all(|&s| s == NO_TOKEN));
    }

    #[test]
    fn enclosing_span_myers_matches_reference_on_small_alphabet() {
        let mut scratch = WordDiffScratch::default();
        let mut binary = vec![String::new()];
        let mut start = 0;
        for _ in 0..4 {
            let end = binary.len();
            for i in start..end {
                let base = binary[i].clone();
                binary.push(format!("{base};"));
                binary.push(format!("{base}:"));
            }
            start = end;
        }
        for old in &binary {
            for new in &binary {
                assert_eq!(
                    word_diff_with_scratch(old, new, &mut scratch),
                    word_diff_reference(old, new),
                    "mismatch for {old:?} vs {new:?}",
                );
                assert!(scratch.span_best.iter().all(Option::is_none));
            }
        }
        let alphabet = ['a', 'b', 'c', ';', ':'];
        let mut state = 0xD301_u64;
        let mut next_u32 = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 32) as u32
        };
        let mut old = String::new();
        let mut new = String::new();
        for _ in 0..500 {
            old.clear();
            new.clear();
            let old_len = next_u32() % 13;
            for _ in 0..old_len {
                old.push(alphabet[next_u32() as usize % alphabet.len()]);
            }
            let new_len = next_u32() % 13;
            for _ in 0..new_len {
                new.push(alphabet[next_u32() as usize % alphabet.len()]);
            }
            assert_eq!(
                word_diff_with_scratch(&old, &new, &mut scratch),
                word_diff_reference(&old, &new),
                "mismatch for {old:?} vs {new:?}",
            );
        }
        for (a, b) in [
            ("a;b;a", "b;a;b"),
            ("a;;a", "a;;;a"),
            ("a;b", "a;b;a;b"),
            ("a;b;a;b", "a;b"),
            ("", ""),
            ("a", "a"),
        ] {
            assert_eq!(
                word_diff_with_scratch(a, b, &mut scratch),
                word_diff_reference(a, b),
            );
        }
        assert!(scratch.span_best.iter().all(Option::is_none));
        assert!(scratch.intern.slots.iter().all(|&s| s == NO_TOKEN));
    }

    #[test]
    fn repeated_suffix_anchor_preserves_forward_myers_tie_breaking() {
        assert_eq!(word_diff(";;", ":;"), (Some(1..2), Some(0..1)));
        assert_eq!(word_diff("::;", ":;;"), (Some(1..2), Some(2..3)));
        assert_eq!(word_diff("b;a;a", "a"), (Some(0..5), None));
        assert_eq!(word_diff("a", "b;a;a"), (None, Some(0..5)));
        assert_eq!(word_diff("a;x", "b;a;y"), (Some(2..3), Some(0..5)));
        assert_eq!(
            word_diff("let a = 1 + 2;", "let b = 3 + 4;"),
            (Some(4..13), Some(4..13)),
        );
        assert_eq!(word_diff_ranges("let x = 1;", "let y = 1;"), (vec![4..5], vec![4..5]));
        assert_eq!(word_diff_ranges("foo(a, b);", "foo(a);"), (vec![5..8], Vec::new()));
    }
}

#[cfg(test)]
#[path = "words_fast_tests.rs"]
mod words_fast_tests;
