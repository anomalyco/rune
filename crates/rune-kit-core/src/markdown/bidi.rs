//! Direction in a document: each block reads the way its own prose does, and the runs inside a
//! line that must keep their own order (inline code, a URL, paths) are isolated from the words
//! around them.
//!
//! Strict UAX #9 P2/P3 first-strong lookup stays in [`Direction::of`]. Markdown prose blocks and
//! tables resolve from the strong letters, words, leading label separators, and leading explicit
//! BiDi marks outside isolated runs, so Arabic/RTL blocks that open with a Latin brand, API name,
//! code span, URL, or short label (for example `**Error:** …` or `API: …`) still lay out RTL,
//! while blocks with no strong prose (a number, a code chip alone) inherit their surroundings.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::*;
use rune::Direction;
use rune_unicode::BidiClass;

#[derive(Default)]
struct PtrHasher(u64);

impl Hasher for PtrHasher {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_mul(0x517cc1b727220a95) ^ u64::from(b);
        }
    }
    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.0 = (i as u64).wrapping_mul(0x517cc1b727220a95).rotate_left(5);
    }
}

/// Precomputed first-strong direction for every [`Block`] in a document, evaluated bottom-up in
/// one iterative pass so deep neutral lists and quotes never re-scan their subtrees.
#[derive(Default)]
pub(super) struct Dirs(HashMap<usize, Direction, BuildHasherDefault<PtrHasher>>);

enum DirWork<'a> {
    Enter(&'a [Block]),
    Visit(&'a Block),
    FinishQuote(&'a Block, &'a [Block]),
    FinishList(&'a Block, &'a [Vec<Block>]),
}

impl Dirs {
    pub(super) fn new(blocks: &[Block]) -> Self {
        let cap = blocks.iter().filter(|b| {
            matches!(b, Block::Para(_) | Block::Heading(_, _) | Block::Table(_) | Block::Quote(_) | Block::List { .. })
        }).count();
        if cap == 0 { return Self::default(); }
        let mut map: HashMap<usize, Direction, BuildHasherDefault<PtrHasher>> =
            HashMap::with_capacity_and_hasher(cap, BuildHasherDefault::default());
        let mut stack = vec![DirWork::Enter(blocks)];
        while let Some(work) = stack.pop() {
            match work {
                DirWork::Enter(slice) => {
                    for b in slice.iter().rev() { stack.push(DirWork::Visit(b)); }
                }
                DirWork::Visit(b) => match b {
                    Block::Para(inl) | Block::Heading(_, inl) => {
                        if let Some(d) = inline_dir(inl) { map.insert(std::ptr::from_ref(b).addr(), d); }
                    }
                    Block::Table(t) => {
                        if let Some(d) = table_dir(t) { map.insert(std::ptr::from_ref(b).addr(), d); }
                    }
                    Block::Quote(inner) => {
                        stack.push(DirWork::FinishQuote(b, inner));
                        stack.push(DirWork::Enter(inner));
                    }
                    Block::List { items, .. } => {
                        stack.push(DirWork::FinishList(b, items));
                        for item in items.iter().rev() { stack.push(DirWork::Enter(item)); }
                    }
                    _ => {}
                },
                DirWork::FinishQuote(b, inner) => {
                    if let Some(d) = inner.iter().find_map(|c| map.get(&std::ptr::from_ref(c).addr()).copied()) {
                        map.insert(std::ptr::from_ref(b).addr(), d);
                    }
                }
                DirWork::FinishList(b, items) => {
                    if let Some(d) = items.iter().find_map(|item| {
                        item.iter().find_map(|c| map.get(&std::ptr::from_ref(c).addr()).copied())
                    }) {
                        map.insert(std::ptr::from_ref(b).addr(), d);
                    }
                }
            }
        }
        Self(map)
    }

    #[inline(always)]
    pub(super) fn of(&self, b: &Block) -> Option<Direction> {
        self.0.get(&std::ptr::from_ref(b).addr()).copied()
    }

    #[inline]
    pub(super) fn of_slice(&self, blocks: &[Block]) -> Option<Direction> {
        blocks.iter().find_map(|b| self.of(b))
    }
}

/// Whether `text` contains any right-to-left character (`R`, `AL`, `AN`, including `RLM`/`ALM`) or
/// explicit bidirectional control (`LRE`, `LRO`, `RLE`, `RLO`, `PDF`, `LRI`, `RLI`, `FSI`, `PDI`,
/// or `LRM`).
///
/// ASCII (`U+0000..=U+007F`) holds none of these under UAX #9 and returns `false` immediately.
fn has_rtl_or_bidi_controls(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(|c| {
        if c.is_ascii() {
            return false;
        }
        c == '\u{200E}'
            || matches!(
                rune_unicode::bidi_class(c),
                BidiClass::RightToLeft
                    | BidiClass::ArabicLetter
                    | BidiClass::ArabicNumber
                    | BidiClass::LeftToRightEmbedding
                    | BidiClass::LeftToRightOverride
                    | BidiClass::RightToLeftEmbedding
                    | BidiClass::RightToLeftOverride
                    | BidiClass::PopDirectionalFormat
                    | BidiClass::FirstStrongIsolate
                    | BidiClass::LeftToRightIsolate
                    | BidiClass::RightToLeftIsolate
                    | BidiClass::PopDirectionalIsolate
            )
    })
}

#[derive(Default)]
struct ProseScore {
    rtl_chars: usize,
    ltr_chars: usize,
    rtl_words: usize,
    ltr_words: usize,
    ltr_words_before_rtl: usize,
    ltr_words_after_rtl: usize,
    first: Option<Direction>,
    last: Option<Direction>,
    leading_mark: Option<Direction>,
    sep_before_first_rtl: bool,
}

impl ProseScore {
    fn dir(&self) -> Option<Direction> {
        if let Some(mark) = self.leading_mark {
            return Some(mark);
        }
        if self.rtl_chars == 0 && self.ltr_chars == 0 {
            return None;
        }
        if self.rtl_chars == 0 {
            return Some(Direction::Ltr);
        }
        if self.first == Some(Direction::Rtl) {
            return Some(Direction::Rtl);
        }
        if self.rtl_chars >= self.ltr_chars
            || self.rtl_words > self.ltr_words
            || (self.rtl_words == self.ltr_words && self.last == Some(Direction::Rtl))
            || (self.sep_before_first_rtl
                && self.ltr_words_before_rtl <= 4
                && self.rtl_words > self.ltr_words_after_rtl)
        {
            Some(Direction::Rtl)
        } else {
            Some(Direction::Ltr)
        }
    }
}

fn has_dir_candidate(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_alphabetic() || b >= 0x80)
}

fn has_ascii_alpha_outside(text: &str, runs: &[Range<usize>]) -> bool {
    let mut at = 0;
    for r in runs {
        if text.get(at..r.start).is_some_and(|s| s.bytes().any(|b| b.is_ascii_alphabetic())) {
            return true;
        }
        at = at.max(r.end);
    }
    text.get(at..).is_some_and(|s| s.bytes().any(|b| b.is_ascii_alphabetic()))
}

fn is_word_sep(c: char) -> bool {
    matches!(
        c,
        ':' | '\u{2014}' | '\u{2013}' | '-' | '/' | ',' | ';' | '\u{061B}' | '\u{060C}'
            | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '\u{00AB}' | '\u{00BB}'
    )
}

fn for_each_gap(text: &str, runs: &[Range<usize>], mut f: impl FnMut(&str)) {
    let mut at = 0;
    for r in runs {
        if let Some(seg) = text.get(at..r.start).filter(|s| !s.is_empty()) {
            f(seg);
        }
        at = at.max(r.end);
    }
    if let Some(seg) = text.get(at..).filter(|s| !s.is_empty()) {
        f(seg);
    }
}

fn score_outside(text: &str, runs: &[Range<usize>]) -> ProseScore {
    let mut score = ProseScore::default();
    if text.is_ascii() {
        let mut ltr_chars = 0;
        for_each_gap(text, runs, |seg| {
            ltr_chars += seg.bytes().filter(|b| b.is_ascii_alphabetic()).count();
        });
        if ltr_chars > 0 {
            score.ltr_chars = ltr_chars;
            score.first = Some(Direction::Ltr);
            score.last = Some(Direction::Ltr);
        }
        return score;
    }

    let mut isolates = 0u32;
    let mut saw_rtl = false;
    let mut seen_ltr_before_rtl = false;
    let mut pending_sep = false;
    let mut word_ltr = false;
    let mut word_rtl = false;
    let flush_word = |score: &mut ProseScore, saw_rtl: bool, word_ltr: &mut bool, word_rtl: &mut bool| {
        if *word_rtl {
            score.rtl_words += 1;
            *word_rtl = false;
        } else if *word_ltr {
            score.ltr_words += 1;
            if saw_rtl {
                score.ltr_words_after_rtl += 1;
            } else {
                score.ltr_words_before_rtl += 1;
            }
            *word_ltr = false;
        }
    };

    for_each_gap(text, runs, |seg| {
        for c in seg.chars() {
            let cls = rune_unicode::bidi_class(c);
            match cls {
                BidiClass::LeftToRightIsolate | BidiClass::RightToLeftIsolate | BidiClass::FirstStrongIsolate => {
                    isolates += 1;
                    continue;
                }
                BidiClass::PopDirectionalIsolate => {
                    isolates = isolates.saturating_sub(1);
                    continue;
                }
                BidiClass::ParagraphSeparator => {
                    flush_word(&mut score, saw_rtl, &mut word_ltr, &mut word_rtl);
                    isolates = 0;
                    continue;
                }
                _ => {}
            }
            if isolates > 0 {
                continue;
            }
            if matches!(c, '\u{200F}' | '\u{061C}') {
                if score.first.is_none() && score.leading_mark.is_none() {
                    score.leading_mark = Some(Direction::Rtl);
                }
                continue;
            }
            if c == '\u{200E}' {
                if score.first.is_none() && score.leading_mark.is_none() {
                    score.leading_mark = Some(Direction::Ltr);
                }
                continue;
            }
            if c.is_whitespace() || is_word_sep(c) {
                flush_word(&mut score, saw_rtl, &mut word_ltr, &mut word_rtl);
                if !saw_rtl && seen_ltr_before_rtl && matches!(c, ':' | '\u{2014}' | '\u{2013}' | '-') {
                    pending_sep = true;
                }
                continue;
            }
            match cls {
                BidiClass::RightToLeft | BidiClass::ArabicLetter => {
                    if word_ltr {
                        flush_word(&mut score, saw_rtl, &mut word_ltr, &mut word_rtl);
                    }
                    if !saw_rtl {
                        if seen_ltr_before_rtl && pending_sep {
                            score.sep_before_first_rtl = true;
                        }
                        saw_rtl = true;
                    }
                    score.first.get_or_insert(Direction::Rtl);
                    score.last = Some(Direction::Rtl);
                    score.rtl_chars += 1;
                    word_rtl = true;
                }
                BidiClass::LeftToRight => {
                    if word_rtl {
                        flush_word(&mut score, saw_rtl, &mut word_ltr, &mut word_rtl);
                    }
                    score.first.get_or_insert(Direction::Ltr);
                    score.last = Some(Direction::Ltr);
                    score.ltr_chars += 1;
                    word_ltr = true;
                    if !saw_rtl {
                        seen_ltr_before_rtl = true;
                        pending_sep = false;
                    }
                }
                _ => {}
            }
        }
        flush_word(&mut score, saw_rtl, &mut word_ltr, &mut word_rtl);
    });
    score
}

const fn ascii_mask(bytes: &[u8]) -> u128 {
    let (mut mask, mut i) = (0u128, 0);
    while i < bytes.len() {
        mask |= 1u128 << bytes[i];
        i += 1;
    }
    mask
}

/// ASCII subsets of `rune_text::layout::ltr_units::{OPEN, CLOSE, END}` and Unicode `White_Space`.
const ASCII_OPEN_MASK: u128 = ascii_mask(b"([{\"'<");
const ASCII_CLOSE_MASK: u128 = ascii_mask(b")]}>");
const ASCII_END_MASK: u128 = ascii_mask(b".,;:!?)]}\"'>");
const ASCII_WS_MASK: u128 = ascii_mask(b" \t\n\x0b\x0c\r");

#[inline(always)] const fn has_ascii(mask: u128, b: u8) -> bool { b < 128 && (mask & (1u128 << b)) != 0 }
#[inline(always)] const fn is_ascii_ws(b: u8) -> bool { has_ascii(ASCII_WS_MASK, b) }
#[inline(always)] const fn is_ascii_sep(b: u8, split_ps: bool) -> bool { is_ascii_ws(b) || (split_ps && matches!(b, 0x1c..=0x1e)) }
#[inline(always)] fn is_isolated_style(st: Style) -> bool { matches!(st, Style::Code | Style::CodePad | Style::Math) }
#[inline(always)] fn is_isolate_control(c: char) -> bool { matches!(c, '\u{2066}'..='\u{2069}') }

#[inline(always)]
const fn ascii_pair(b: u8) -> u8 {
    match b {
        b'(' => b')', b'[' => b']', b'{' => b'}', b'<' => b'>',
        b')' => b'(', b']' => b'[', b'}' => b'{', b'>' => b'<',
        other => other,
    }
}

/// ASCII mirror of `rune::text::ltr_units`'s per-word classifier using `u128` punctuation masks.
fn ascii_unit(word: &[u8]) -> Option<Range<usize>> {
    if word.iter().all(u8::is_ascii_alphabetic) { return None; }
    let (mut a, mut b) = (0, word.len());
    while a < b && has_ascii(ASCII_OPEN_MASK, word[a]) {
        let close = ascii_pair(word[a]);
        if close != word[a] && word[a + 1..b].contains(&close) { break; }
        a += 1;
    }
    while a < b && has_ascii(ASCII_END_MASK, word[b - 1]) {
        if has_ascii(ASCII_CLOSE_MASK, word[b - 1]) && word[a..b - 1].contains(&ascii_pair(word[b - 1])) { break; }
        b -= 1;
    }
    let (mut alnum, mut symbol) = (false, false);
    for &ch in &word[a..b] {
        if ch.is_ascii_alphanumeric() { alnum = true; } else { symbol = true; }
    }
    (alnum && symbol).then_some(a..b)
}

fn scan_ascii_words(bytes: &[u8], lo: usize, hi: usize, split_ps: bool, mut on_word: impl FnMut(usize, usize) -> bool) -> bool {
    let mut i = lo;
    while i < hi {
        while i < hi && is_ascii_sep(bytes[i], split_ps) { i += 1; }
        let start = i;
        while i < hi && !is_ascii_sep(bytes[i], split_ps) { i += 1; }
        if start < i && on_word(start, i) { return true; }
    }
    false
}

fn push_ascii_ltr_units(text: &str, base: usize, split_ps: bool, out: &mut Vec<Range<usize>>, has_alpha: &mut bool) {
    let bytes = text.as_bytes();
    scan_ascii_words(bytes, 0, bytes.len(), split_ps, |s, e| {
        if let Some(r) = ascii_unit(&bytes[s..e]) { out.push((base + s + r.start)..(base + s + r.end)); }
        else if !*has_alpha && bytes[s..e].iter().any(u8::is_ascii_alphabetic) { *has_alpha = true; }
        false
    });
}

#[inline(always)]
fn is_ascii_prose_word(word: &[u8]) -> bool {
    word.iter().all(u8::is_ascii_alphabetic) || (word.iter().any(u8::is_ascii_alphabetic) && ascii_unit(word).is_none())
}

#[inline]
fn has_ascii_prose_word_in(bytes: &[u8], lo: usize, hi: usize, split_ps: bool, mut allow: impl FnMut(usize, usize) -> bool) -> bool {
    scan_ascii_words(bytes, lo, hi, split_ps, |s, e| is_ascii_prose_word(&bytes[s..e]) && allow(s, e))
}

/// Monotonic overlap cursor for queries `(ws, we)` with non-decreasing `we` (exact on
/// overlapping sorted intervals via running `max_end`; linear fallback when unsorted).
struct SortedOverlap { sorted: bool, cur: usize, max_end: usize }

impl SortedOverlap {
    fn new<T>(items: &[T], mut start: impl FnMut(&T) -> usize) -> Self {
        Self { sorted: items.windows(2).all(|w| start(&w[0]) <= start(&w[1])), cur: 0, max_end: 0 }
    }
    fn overlaps<T>(&mut self, items: &[T], ws: usize, we: usize, mut bounds: impl FnMut(&T) -> (usize, usize), mut pred: impl FnMut(&T) -> bool) -> bool {
        if !self.sorted { return items.iter().any(|it| { let (a, b) = bounds(it); a < we && ws < b && pred(it) }); }
        if ws < self.max_end { return true; }
        while self.cur < items.len() {
            let it = &items[self.cur];
            let (a, b) = bounds(it);
            if a >= we { break; }
            self.cur += 1;
            if b > self.max_end && pred(it) { self.max_end = b; if ws < b { return true; } }
        }
        false
    }
}

/// Pure-ASCII prose word outside isolated spans and address links (non-ASCII tokens are skipped).
fn has_ascii_prose_word_with_iso(inl: &Inline, has_iso: bool) -> bool {
    let mut spans = if has_iso { SortedOverlap::new(&inl.spans, |s| s.0 as usize) } else { SortedOverlap { sorted: true, cur: inl.spans.len(), max_end: 0 } };
    let mut links = SortedOverlap::new(&inl.links, |l| l.0);
    has_ascii_prose_word_in(inl.text.as_bytes(), 0, inl.text.len(), false, |ws, we| {
        !spans.overlaps(&inl.spans, ws, we, |s| (s.0 as usize, s.1 as usize), |s| is_isolated_style(s.2))
            && !links.overlaps(&inl.links, ws, we, |l| (l.0, l.1), |l| shows_address(inl, l.0, l.1, &l.2))
    })
}
fn has_ascii_prose_word(inl: &Inline) -> bool { has_ascii_prose_word_with_iso(inl, inl.spans.iter().any(|s| is_isolated_style(s.2))) }

/// Resolves the prose direction of `text` outside the sorted `runs`.
fn dir_outside(text: &str, runs: &[Range<usize>]) -> Option<Direction> {
    if text.is_ascii() { return has_ascii_alpha_outside(text, runs).then_some(Direction::Ltr); }
    let (mut all_ascii, mut has_alpha) = (true, false);
    for_each_gap(text, runs, |seg| {
        if all_ascii {
            if !seg.is_ascii() { all_ascii = false; }
            else if !has_alpha { has_alpha = seg.bytes().any(|b| b.is_ascii_alphabetic()); }
        }
    });
    if all_ascii { has_alpha.then_some(Direction::Ltr) } else { score_outside(text, runs).dir() }
}

/// Byte scan for UAX #9 isolate controls `U+2066..=U+2069` (`E2 81 A6..=A9` in UTF-8).
fn has_isolate_control(text: &str) -> bool {
    let (bytes, mut i) = (text.as_bytes(), 0);
    while let Some(rel) = bytes[i..].iter().position(|&b| b == 0xE2) {
        let pos = i + rel;
        if bytes.get(pos + 1..pos + 3).is_some_and(|t| t[0] == 0x81 && (0xA6..=0xA9).contains(&t[1])) {
            return true;
        }
        i = pos + 3;
    }
    false
}

#[inline(always)]
fn is_ltr_unit_boundary(c: char) -> bool {
    if c.is_ascii() { matches!(c, '\n' | '\r' | '\x1c'..='\x1e') }
    else { is_isolate_control(c) || rune_unicode::bidi_class(c) == BidiClass::ParagraphSeparator }
}

#[inline]
fn is_split_char(c: char, split_ps: bool) -> bool {
    if c.is_ascii() { is_ascii_sep(c as u8, split_ps) } else { c.is_whitespace() || (split_ps && is_ltr_unit_boundary(c)) }
}

#[inline]
fn is_split_at(text: &str, pos: usize, split_ps: bool) -> bool {
    pos == 0 || pos == text.len()
        || text.get(..pos).and_then(|s| s.chars().next_back()).is_some_and(|c| is_split_char(c, split_ps))
        || text.get(pos..).and_then(|s| s.chars().next()).is_some_and(|c| is_split_char(c, split_ps))
}

/// Pushes `rune::text::ltr_units` ranges for `seg` (offset by `base`) directly into `out`,
/// splitting on isolate controls and paragraph separators when `split_ps` is set.
fn push_ltr_units_seg(seg: &str, base: usize, split_ps: bool, out: &mut Vec<Range<usize>>) {
    if seg.is_empty() { return; }
    if seg.is_ascii() { push_ascii_ltr_units(seg, base, split_ps, out, &mut false); return; }
    if !split_ps {
        out.extend(rune::text::ltr_units(seg).into_iter().map(|r| (base + r.start)..(base + r.end)));
        return;
    }
    let mut start = 0;
    for (idx, c) in seg.char_indices() {
        if is_ltr_unit_boundary(c) {
            if idx > start { push_ltr_units_seg(&seg[start..idx], base + start, false, out); }
            start = idx + c.len_utf8();
        }
    }
    if start < seg.len() { push_ltr_units_seg(&seg[start..], base + start, false, out); }
}

/// Calls `rune::text::ltr_units` without letting a detected unit swallow an explicit UAX #9
/// isolate control (`LRI`/`RLI`/`FSI`/`PDI`) or paragraph separator.
fn ltr_units_preserving_isolates(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    push_ltr_units_seg(text, 0, !text.is_ascii() && has_isolate_control(text), &mut out);
    out
}

/// Resolves the prose direction of plain `text`, ignoring inline left-to-right units (such as
/// paths, URLs, flags, and file names) reported by `rune::text::ltr_units`.
pub fn prose_dir(text: &str) -> Option<Direction> {
    if !has_dir_candidate(text) { return None; }
    if text.is_ascii() {
        return has_ascii_prose_word_in(text.as_bytes(), 0, text.len(), false, |_, _| true).then_some(Direction::Ltr);
    }
    dir_outside(text, &ltr_units_preserving_isolates(text))
}

/// Computes `inl`'s direction and the isolated runs to apply in a single pass. Pure-LTR inlines
/// without RTL or bidi controls drop their runs; `Style::CodePad` stays isolated via `has_iso`.
pub(super) fn inline_dir_and_units(inl: &Inline) -> (Option<Direction>, Vec<Range<usize>>) {
    let is_ascii = inl.text.is_ascii();
    let mut has_rtl = if is_ascii { Some(false) } else { None };
    if is_ascii {
        if has_ascii_prose_word(inl) { return (Some(Direction::Ltr), Vec::new()); }
    } else if !inl.spans.iter().any(|s| is_isolated_style(s.2)) {
        let rtl = has_rtl_or_bidi_controls(&inl.text);
        has_rtl = Some(rtl);
        if !rtl
            && inl.links.iter().all(|(a, b, _)| *a <= *b && inl.text.is_char_boundary(*a) && inl.text.is_char_boundary(*b))
            && has_ascii_prose_word_with_iso(inl, false) { return (Some(Direction::Ltr), Vec::new()); }
    }
    let (mut runs, all_ascii_gaps, has_alpha, has_iso) = units_with_meta(inl, is_ascii);
    let dir = if all_ascii_gaps { has_alpha.then_some(Direction::Ltr) } else { score_outside(&inl.text, &runs).dir() };
    if dir == Some(Direction::Ltr) && !runs.is_empty() && !has_iso && !has_rtl.unwrap_or_else(|| has_rtl_or_bidi_controls(&inl.text)) { runs.clear(); }
    (dir, runs)
}

/// Resolves `inl`'s prose direction outside its isolated runs.
pub fn inline_dir(inl: &Inline) -> Option<Direction> {
    if !has_dir_candidate(&inl.text) { return None; }
    let is_ascii = inl.text.is_ascii();
    if is_ascii {
        if has_ascii_prose_word(inl) { return Some(Direction::Ltr); }
    } else if let Some((has_ltr, has_alpha)) = ascii_gaps_outside_code(inl, true) {
        if has_ltr || !has_alpha { return has_ltr.then_some(Direction::Ltr); }
    }
    let (runs, all_ascii_gaps, has_alpha, _) = units_with_meta(inl, is_ascii);
    if all_ascii_gaps { has_alpha.then_some(Direction::Ltr) } else { score_outside(&inl.text, &runs).dir() }
}

/// Returns `Some((has_ltr, has_alpha))` when every gap outside sorted `Code`/`CodePad`/`Math` spans
/// is ASCII (so `cell` cannot score RTL), evaluating both flags only while `need_ltr` holds.
/// Returns `None` on non-ASCII gaps or unsorted spans.
fn ascii_gaps_outside_code(cell: &Inline, need_ltr: bool) -> Option<(bool, bool)> {
    let (text, bytes) = (cell.text.as_str(), cell.text.as_bytes());
    let (mut at, mut prev_start, mut has_ltr, mut has_alpha, mut split_ps) = (0usize, 0usize, false, false, None);
    let mut links: Option<SortedOverlap> = None;
    let mut check_gap = |lo: usize, hi: usize| -> Option<()> {
        let seg = text.get(lo..hi)?;
        if seg.is_empty() { return Some(()); }
        if !seg.is_ascii() { return None; }
        if need_ltr && !has_ltr && seg.bytes().any(|b| b.is_ascii_alphabetic()) {
            has_alpha = true;
            let split = *split_ps.get_or_insert_with(|| has_isolate_control(text));
            if is_split_at(text, lo, split) && is_split_at(text, hi, split) {
                let lk = links.get_or_insert_with(|| SortedOverlap::new(&cell.links, |l| l.0));
                has_ltr = has_ascii_prose_word_in(bytes, lo, hi, split, |ws, we| {
                    !lk.overlaps(&cell.links, ws, we, |l| (l.0, l.1), |l| shows_address(cell, l.0, l.1, &l.2))
                });
            }
        }
        Some(())
    };
    for &(a32, b32, st) in &cell.spans {
        if !is_isolated_style(st) { continue; }
        let (a, b) = (a32 as usize, b32 as usize);
        if a < prev_start || b > text.len() || a > b { return None; }
        prev_start = a;
        if a > at { check_gap(at, a)?; }
        at = at.max(b);
    }
    check_gap(at, text.len())?;
    Some((has_ltr, has_alpha))
}

/// Resolves a table's direction (which side its first column sits on) by majority of directed
/// cells across its header and body rows, breaking ties by total strong-character count.
pub fn table_dir(t: &Table) -> Option<Direction> {
    let (mut saw_ltr, mut saw_alpha, mut all_ascii_gaps) = (false, false, true);
    for cell in t.head.iter().chain(t.rows.iter().flatten()) {
        if cell.text.is_ascii() {
            if !saw_ltr {
                saw_ltr = has_ascii_prose_word(cell);
                saw_alpha |= saw_ltr || cell.text.bytes().any(|b| b.is_ascii_alphabetic());
            }
        } else if let Some((has_ltr, has_alpha)) = ascii_gaps_outside_code(cell, !saw_ltr) {
            saw_ltr |= has_ltr; saw_alpha |= has_alpha;
        } else { all_ascii_gaps = false; break; }
    }
    if all_ascii_gaps && saw_ltr { return Some(Direction::Ltr); }
    if all_ascii_gaps && !saw_alpha { return None; }
    let (mut ltr_cells, mut rtl_cells, mut total_ltr, mut total_rtl) = (0usize, 0usize, 0usize, 0usize);
    for cell in t.head.iter().chain(t.rows.iter().flatten()) {
        if !has_dir_candidate(&cell.text) { continue; }
        let score = score_outside(&cell.text, &units_with_meta(cell, cell.text.is_ascii()).0);
        match score.dir() {
            Some(Direction::Rtl) => rtl_cells += 1,
            Some(Direction::Ltr) => ltr_cells += 1,
            _ => continue,
        }
        total_ltr += score.ltr_chars;
        total_rtl += score.rtl_chars;
    }
    if rtl_cells == 0 && ltr_cells == 0 { None }
    else if rtl_cells > ltr_cells || (rtl_cells == ltr_cells && total_rtl >= total_ltr) { Some(Direction::Rtl) }
    else { Some(Direction::Ltr) }
}

/// Resolves `b`'s prose direction via an iterative pre-order walk, returning the first descendant
/// paragraph, heading, or table with a resolved direction.
pub fn block_dir(b: &Block) -> Option<Direction> {
    let mut stack = vec![b];
    while let Some(cur) = stack.pop() {
        match cur {
            Block::Para(inl) | Block::Heading(_, inl) => {
                if let Some(d) = inline_dir(inl) {
                    return Some(d);
                }
            }
            Block::Table(t) => {
                if let Some(d) = table_dir(t) {
                    return Some(d);
                }
            }
            Block::Quote(inner) => stack.extend(inner.iter().rev()),
            Block::List { items, .. } => {
                for item in items.iter().rev() {
                    stack.extend(item.iter().rev());
                }
            }
            _ => {}
        }
    }
    None
}

/// `e` in `dir` when it has one; otherwise it keeps the direction around it.
pub(super) fn directed(e: El, dir: Option<Direction>) -> El {
    match dir {
        Some(d) => e.dir(d),
        None => e,
    }
}

/// Applies `dir` to `e` and isolates precomputed `runs` as LTR (already filtered by
/// [`inline_dir_and_units`] to drop redundant isolates on strictly LTR blocks while preserving
/// `Style::CodePad`'s outer `\u{2069}` around trailing `\u{202f}\u{202f}`).
pub(super) fn apply_inline_bidi_with(e: El, dir: Option<Direction>, runs: Vec<Range<usize>>) -> El {
    directed(runs.into_iter().fold(e, |e, r| e.isolate(r, Direction::Ltr)), dir)
}

/// Computes `inl`'s direction and applies isolation when needed in a single pass.
pub(super) fn apply_inline_bidi(e: El, inl: &Inline) -> El {
    let (dir, runs) = inline_dir_and_units(inl);
    apply_inline_bidi_with(e, dir, runs)
}

/// Whether the link over bytes `a..b` of `inl`, to `url`, shows its own address (a bare or
/// autolinked URL, a `mailto:`), not a label.
pub(super) fn shows_address(inl: &Inline, a: usize, b: usize, url: &str) -> bool {
    let shown = inl.text.get(a..b).unwrap_or_default().trim();
    shown == url || ["http://", "https://", "www.", "file://", "mailto:"].iter().any(|p| shown.starts_with(p))
}

/// Returns `(runs, all_ascii_gaps, has_alpha, has_iso)` for `inl`: isolated code/address/prose
/// runs plus whether every gap outside `runs` is ASCII, contains an ASCII letter, and has `LRI`..`PDI`.
fn units_with_meta(inl: &Inline, is_ascii: bool) -> (Vec<Range<usize>>, bool, bool, bool) {
    let mut out: Vec<Range<usize>> = Vec::new();
    let (mut sorted, mut code_valid) = (true, true);
    for &(a32, b32, st) in &inl.spans {
        if !is_isolated_style(st) { continue; }
        let (a, b) = (a32 as usize, b32 as usize);
        if a > b { code_valid = false; }
        match out.last_mut() {
            Some(last) if a < last.start => { sorted = false; out.push(a..b); }
            Some(last) if a <= last.end => last.end = last.end.max(b),
            _ => out.push(a..b),
        }
    }
    if !sorted {
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.start < b.start);
        let mut write = 0usize;
        for read in 0..out.len() {
            let r = out[read].clone();
            if write > 0 && r.start <= out[write - 1].end { out[write - 1].end = out[write - 1].end.max(r.end); }
            else { out[write] = r; write += 1; }
        }
        out.truncate(write);
    }
    if !inl.links.is_empty() {
        let code_len = out.len();
        let fast = code_valid && inl.links.iter().all(|(a, b, _)| *a <= *b) && inl.links.windows(2).all(|w| w[0].0 <= w[1].0);
        let (mut code_cur, mut cur_a, mut prev_end, mut max_end, mut out_sorted) = (0usize, 0usize, 0usize, 0usize, true);
        for (a, b, url) in &inl.links {
            let (a, b) = (*a, *b);
            let overlaps = if fast {
                if a > cur_a { prev_end = max_end; cur_a = a; }
                while code_cur < code_len && out[code_cur].end <= a { code_cur += 1; }
                (if a < b { a < max_end } else { a < prev_end }) || (code_cur < code_len && out[code_cur].start < b)
            } else { out.iter().any(|r| r.start < b && a < r.end) };
            if !overlaps && shows_address(inl, a, b, url) {
                if out.last().is_some_and(|last| (a, b) < (last.start, last.end)) { out_sorted = false; }
                out.push(a..b);
                max_end = max_end.max(b);
            }
        }
        if !out_sorted { rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.start < b.start); }
    }
    // Unmarked paths, calls, flags, file names, references and signed numbers in the prose.
    let text = inl.text.as_str();
    let split_ps = !is_ascii && has_isolate_control(text);
    let (mut all_ascii_gaps, mut has_alpha) = (true, false);
    if out.is_empty() {
        if is_ascii { push_ascii_ltr_units(text, 0, false, &mut out, &mut has_alpha); }
        else { all_ascii_gaps = false; push_ltr_units_seg(text, 0, split_ps, &mut out); }
        return (out, all_ascii_gaps, has_alpha, split_ps);
    }
    let (base_len, mut at) = (out.len(), 0usize);
    let delimited = out[..base_len].iter().all(|r| {
        let ok = r.start <= r.end && r.end <= text.len()
            && text.is_char_boundary(r.start) && text.is_char_boundary(r.end)
            && (r.start <= at || (is_split_at(text, at, split_ps) && is_split_at(text, r.start, split_ps)));
        at = at.max(r.end);
        ok
    }) && (at >= text.len() || is_split_at(text, at, split_ps));
    if delimited {
        let mut at = 0usize;
        let mut scan_gap = |lo: usize, hi: usize, out: &mut Vec<Range<usize>>| {
            if hi <= lo { return; }
            let seg = &text[lo..hi];
            if all_ascii_gaps && seg.is_ascii() { push_ascii_ltr_units(seg, lo, split_ps, out, &mut has_alpha); }
            else { all_ascii_gaps = false; push_ltr_units_seg(seg, lo, split_ps, out); }
        };
        for i in 0..base_len {
            let (start, end) = (out[i].start, out[i].end);
            scan_gap(at, start, &mut out);
            at = at.max(end);
        }
        scan_gap(at, text.len(), &mut out);
    } else {
        all_ascii_gaps = false;
        let mut prose = Vec::new();
        push_ltr_units_seg(text, 0, split_ps, &mut prose);
        // `out[..base_len]` is sorted by `start` above; `prose` is strictly increasing.
        let mut base = SortedOverlap { sorted: true, cur: 0, max_end: 0 };
        for r in prose {
            if !base.overlaps(&out[..base_len], r.start, r.end, |o| (o.start, o.end), |_| true) { out.push(r); }
        }
    }
    if out.len() > base_len { rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.start < b.start); }
    (out, all_ascii_gaps, has_alpha, split_ps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_md(src: &str) -> (Option<Direction>, Vec<(u32, u32, Direction)>, bool) {
        let blocks = parse(src);
        let Block::Para(inl) = &blocks[0] else {
            panic!("expected paragraph for {src:?}, got {blocks:?}");
        };
        let e = apply_inline_bidi(rune::text(inl.text.as_str()), inl);
        let dir = e.flags.dir();
        let spec = e.text.as_deref().expect("text spec");
        let has_cold = spec.cold.get().is_some();
        let isolates = spec.cold.isolates_slice().to_vec();
        (dir, isolates, has_cold)
    }

    #[test]
    fn skips_isolates_only_on_pure_ltr_inline_blocks() {
        for pure_ltr in [
            "Run src/app.ts --no-verify v2.14.0",
            "What's happening in half-open mode",
            "Visit https://example.com/a today",
            "Caf\u{00E9} \u{2014} see src/app.ts",
        ] {
            let (dir, isolates, has_cold) = apply_md(pure_ltr);
            assert_eq!(dir, Some(Direction::Ltr), "{pure_ltr:?} must resolve to LTR");
            assert!(isolates.is_empty(), "{pure_ltr:?} must not inject isolates: {isolates:?}");
            assert!(!has_cold, "{pure_ltr:?} must not allocate TextCold");
        }

        for neutral in ["--no-verify", "-42", "`foo`"] {
            let (dir, isolates, _) = apply_md(neutral);
            assert_eq!(dir, None, "{neutral:?} has no strong prose outside its unit");
            assert!(!isolates.is_empty(), "{neutral:?} must keep its LTR isolate");
        }

        for (src, expected_dir) in [
            ("Run `foo` now", Direction::Ltr),
            ("Run `test`", Direction::Ltr),
            ("See [`foo`](https://example.com)", Direction::Ltr),
            ("\u{0645}\u{0631}\u{062D}\u{0628}\u{0627} `foo`", Direction::Rtl),
            ("Run `foo` \u{0645}\u{0631}\u{062D}\u{0628}\u{0627}", Direction::Rtl),
            ("Run `foo` in \u{0645}\u{0631}\u{062D}\u{0628}\u{0627} mode", Direction::Ltr),
            ("\u{05E9}\u{05DC}\u{05D5}\u{05DD} `foo`", Direction::Rtl),
            ("Run `foo` \u{05E9}\u{05DC}\u{05D5}\u{05DD}", Direction::Rtl),
            ("Run `foo` in \u{05E9}\u{05DC}\u{05D5}\u{05DD} mode", Direction::Ltr),
            ("Run `\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}` now", Direction::Ltr),
            ("Run `foo` \u{202E}abc", Direction::Ltr),
            ("Run src/app.ts \u{202E}abc", Direction::Ltr),
            ("Run src/app.ts \u{200E}now", Direction::Ltr),
            ("Run src/app.ts \u{200F}now", Direction::Ltr),
            ("Run src/app.ts \u{061C}now", Direction::Ltr),
            ("Run src/app.ts \u{0661}2", Direction::Ltr),
            ("Run src/app.ts \u{2066}bar\u{2069}", Direction::Ltr),
        ] {
            let (dir, isolates, _) = apply_md(src);
            assert_eq!(dir, Some(expected_dir), "{src:?} direction mismatch");
            assert!(!isolates.is_empty(), "{src:?} must keep its LTR isolates");
        }
    }

    #[test]
    fn mixed_rtl_prose_with_leading_latin_code_urls_and_labels_resolves_rtl() {
        let first_dir = |src: &str| block_dir(&parse(src)[0]);
        for rtl in [
            "مرحبا بالعالم",
            "مرحبا",
            "OpenCode هو أداة برمجة رائعة",
            "`useState` يُستخدم لإدارة الحالة",
            "**Error:** حدث خطأ غير متوقع",
            "`src/main.rs`: نقطة البداية",
            "https://example.com رابط مهم",
            "API: مرحبا",
            "API:مرحبا",
            "foo مرحبا",
            "Serverless: مرحبا",
            "## Bigger and Better — عنوان يبدأ بالإنجليزية",
            "- **Bigger and Better** — لعبة قديمة تبدأ بمشبك ورق.",
            "1. **Save Karyn** — بند مرقم يبدأ بإنجليزية.",
            "**Potato Salad Kickstarter** — فقرة تبدأ باسم إنجليزي.",
            "> **Forehead ad auction** — اقتباس يبدأ باسم إنجليزي.",
            "**Model Context Protocol** — بروتوكول سياق.",
            "React Server Components — شرح",
            "\u{200F}Bigger and Better and more English — شرح",
            "\u{061C}Hello",
        ] {
            assert_eq!(first_dir(rtl), Some(Direction::Rtl), "{rtl:?} must resolve to RTL");
        }
        for ltr in [
            "\u{200E}مرحبا بالعالم",
            "The Arabic word مرحبا means hello",
            "English bullet with Arabic \"مرحباً بالعالم (اختبار)\" inside",
            "The Arabic word for hello is مرحبا.",
            "Translate the following word into English: مرحبا",
            "Note: English explanation with مرحبا inside.",
            "Use `fn main()` to run the app",
            "Run src/app.ts \u{200F}now",
            "Run src/app.ts \u{0661}2",
        ] {
            assert_eq!(first_dir(ltr), Some(Direction::Ltr), "{ltr:?} must resolve to LTR");
        }
        for neutral in ["12345", "`foo`", "--no-verify"] {
            assert_eq!(first_dir(neutral), None, "{neutral:?} must remain neutral");
        }

        assert_eq!(prose_dir("OpenCode هو أداة"), Some(Direction::Rtl));
        assert_eq!(prose_dir("src/main.rs"), None);
        assert_eq!(prose_dir("The word مرحبا"), Some(Direction::Ltr));

        let parse_table = |src: &str| match parse(src).into_iter().next() {
            Some(Block::Table(t)) => t,
            other => panic!("expected table for {src:?}, got {other:?}"),
        };
        assert_eq!(table_dir(&parse_table("| API | الوصف | الحالة |\n| --- | --- | --- |")), Some(Direction::Rtl));
        assert_eq!(
            table_dir(&parse_table("| Term | Script | Example |\n| --- | --- | --- |\n| سلام | Arabic | مرحبا |")),
            Some(Direction::Ltr),
        );
        assert_eq!(table_dir(&parse_table("| API | الوصف |\n| --- | --- |")), Some(Direction::Rtl));
        assert_eq!(table_dir(&parse_table("| Description | وصف |\n| --- | --- |")), Some(Direction::Ltr));
        assert_eq!(table_dir(&parse_table("| 1 | 2 |\n| --- | --- |")), None);

        assert_eq!(first_dir("| API | الوصف | الحالة |\n| --- | --- | --- |"), Some(Direction::Rtl));
        assert_eq!(first_dir("```rust\nfn main() {}\n```"), None);
        assert_eq!(block_dir(&Block::Para(Inline::default())), None);
        assert_eq!(block_dir(&Block::Quote(Vec::new())), None);
        assert_eq!(block_dir(&Block::List { start: None, items: vec![Vec::new()] }), None);
    }

    #[test]
    fn ltr_units_preserve_explicit_isolate_boundaries() {
        let inline_of = |src: &str| match parse(src).into_iter().next() {
            Some(Block::Para(inl)) => inline_dir(&inl),
            other => panic!("expected paragraph for {src:?}, got {other:?}"),
        };
        for (src, expected) in [
            ("\u{2066}src/main.rs \u{200F}x\u{2069} English", Some(Direction::Ltr)),
            ("\u{2066}abc /tmp/x\u{2069} مرحبا", Some(Direction::Rtl)),
            ("\u{2066}src/main.rs\u{2069}", None),
            ("src/\u{2066}x\u{2069}", None),
        ] {
            assert_eq!(prose_dir(src), expected, "prose_dir({src:?})");
            assert_eq!(inline_of(src), expected, "inline_dir({src:?})");
        }
        assert_eq!(
            inline_of("\u{2066}`\u{2069}`\u{200F}x\u{2069} English"),
            Some(Direction::Ltr),
            "unmatched PDI inside inline code must not close outer isolate",
        );
    }

    fn ref_ltr_units_preserving_isolates(text: &str) -> Vec<Range<usize>> {
        let is_boundary = |c: char| is_isolate_control(c) || rune_unicode::bidi_class(c) == BidiClass::ParagraphSeparator;
        if text.is_ascii() || !text.chars().any(is_isolate_control) {
            return rune::text::ltr_units(text);
        }
        let mut out = Vec::new();
        let mut start = 0;
        for (idx, c) in text.char_indices() {
            if is_boundary(c) {
                if idx > start {
                    for r in rune::text::ltr_units(&text[start..idx]) {
                        out.push((r.start + start)..(r.end + start));
                    }
                }
                start = idx + c.len_utf8();
            }
        }
        if start < text.len() {
            for r in rune::text::ltr_units(&text[start..]) {
                out.push((r.start + start)..(r.end + start));
            }
        }
        out
    }

    fn units(inl: &Inline) -> Vec<Range<usize>> { units_with_meta(inl, inl.text.is_ascii()).0 }

    fn ref_units(inl: &Inline) -> Vec<Range<usize>> {
        let mut out: Vec<Range<usize>> = Vec::new();
        let mut code: Vec<Range<usize>> = inl
            .spans
            .iter()
            .filter(|s| matches!(s.2, Style::Code | Style::CodePad | Style::Math))
            .map(|s| s.0 as usize..s.1 as usize)
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut code, |a, b| a.start < b.start);
        for r in code {
            match out.last_mut() {
                Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                _ => out.push(r),
            }
        }
        for (a, b, url) in &inl.links {
            if shows_address(inl, *a, *b, url) && !out.iter().any(|r| r.start < *b && *a < r.end) {
                out.push(*a..*b);
            }
        }
        for r in ref_ltr_units_preserving_isolates(&inl.text) {
            if !out.iter().any(|o| o.start < r.end && r.start < o.end) {
                out.push(r);
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.start < b.start);
        out
    }

    fn ref_table_dir(t: &Table) -> Option<Direction> {
        let (mut ltr_cells, mut rtl_cells) = (0usize, 0usize);
        let (mut total_ltr, mut total_rtl) = (0usize, 0usize);
        for cell in t.head.iter().chain(t.rows.iter().flatten()) {
            if !has_dir_candidate(&cell.text) {
                continue;
            }
            let score = score_outside(&cell.text, &ref_units(cell));
            match score.dir() {
                Some(Direction::Rtl) => rtl_cells += 1,
                Some(Direction::Ltr) => ltr_cells += 1,
                _ => continue,
            }
            total_ltr += score.ltr_chars;
            total_rtl += score.rtl_chars;
        }
        if rtl_cells == 0 && ltr_cells == 0 {
            None
        } else if rtl_cells > ltr_cells {
            Some(Direction::Rtl)
        } else if ltr_cells > rtl_cells {
            Some(Direction::Ltr)
        } else if total_rtl >= total_ltr {
            Some(Direction::Rtl)
        } else {
            Some(Direction::Ltr)
        }
    }

    #[test]
    fn fast_paths_match_reference_on_ascii_codepad_rtl_and_controls() {
        for b in 0..128u8 {
            let c = b as char;
            assert_eq!(is_ascii_ws(b), c.is_whitespace(), "ws mismatch for byte {b:#04x}");
            assert_eq!(
                is_ltr_unit_boundary(c),
                is_isolate_control(c) || rune_unicode::bidi_class(c) == BidiClass::ParagraphSeparator,
                "boundary mismatch for byte {b:#04x}",
            );
        }

        for s in [
            "",
            "   \t\n\x0b\x0c\r",
            "Hello",
            "Hello, world!",
            "(hello)",
            "(hello",
            "hello)",
            "[a] {b} <c>",
            "\"hello\" 'world'",
            "renderView() a[0] C++",
            "--no-verify -42 +12 #693",
            "Component 12.3 v2.14.0",
            "Paragraph 1.0 ... (123) (...)",
            "src/app.ts C:\\foo\\bar foo123 123",
            "a(b a)b () [] {}",
        ] {
            let mut got = Vec::new();
            push_ascii_ltr_units(s, 0, false, &mut got, &mut false);
            assert_eq!(got, rune::text::ltr_units(s), "ascii ltr_units mismatch for {s:?}");
            let ref_runs = rune::text::ltr_units(s);
            let want_dir = if has_dir_candidate(s) {
                has_ascii_alpha_outside(s, &ref_runs).then_some(Direction::Ltr)
            } else {
                None
            };
            assert_eq!(prose_dir(s), want_dir, "prose_dir mismatch for {s:?}");
        }

        for (s, want) in [
            ("plain ascii", false),
            ("em \u{2014} ellipsis \u{2026} zwsp \u{200B} nnbsp \u{202F}", false),
            ("marks \u{200E} \u{200F} \u{2065} \u{206A}", false),
            ("a\u{2066}b", true),
            ("a\u{2067}b", true),
            ("a\u{2068}b", true),
            ("a\u{2069}b", true),
        ] {
            assert_eq!(has_isolate_control(s), want, "has_isolate_control({s:?})");
        }

        let check_inline = |inl: &Inline, label: &str| {
            let want_runs = ref_units(inl);
            assert_eq!(units(inl), want_runs, "units mismatch: {label}");
            let want_dir = if has_dir_candidate(&inl.text) { score_outside(&inl.text, &want_runs).dir() } else { None };
            assert_eq!(inline_dir(inl), want_dir, "inline_dir mismatch: {label}");
            let (got_dir, got_runs) = inline_dir_and_units(inl);
            assert_eq!(got_dir, want_dir, "inline_dir_and_units dir mismatch: {label}");
            let got_el = apply_inline_bidi_with(rune::text(inl.text.as_str()), got_dir, got_runs);
            let want_iso = if want_dir == Some(Direction::Ltr) && !has_rtl_or_bidi_controls(&inl.text) {
                Vec::new()
            } else {
                want_runs
            };
            let want_el = apply_inline_bidi_with(rune::text(inl.text.as_str()), want_dir, want_iso);
            assert_eq!(got_el.flags.dir(), want_el.flags.dir(), "applied dir mismatch: {label}");
            assert_eq!(
                got_el.text.as_deref().unwrap().cold.isolates,
                want_el.text.as_deref().unwrap().cold.isolates,
                "applied isolates mismatch: {label}",
            );
        };

        for src in [
            "Component 12.3",
            "Verified invariant for row 1 in section 2",
            "Run `foo` now",
            "Paragraph 1.0 `subsystem_1` and [docs](https://example.com) with `subsystem_2`.",
            "a`foo`b",
            "`foo`.",
            "(`foo`)",
            "`foo`",
            "See [`foo`](https://example.com)",
            "Visit https://example.com.",
            "[foo](foo)",
            "--no-verify",
            "-42",
            "(hello)",
            "Run `مرحبا` now",
            "`مرحبا`",
            "مرحبا `foo` بالعالم",
            "שלום `foo` עולם",
            "Run `foo` \u{200E}now",
            "Run `foo` \u{200F}now",
            "Run src/app.ts \u{200E}now",
            "Run src/app.ts \u{200F}now",
            "Run \u{2066}bar\u{2069} now",
            "\u{2066}abc\u{2069} مرحبا",
            "123 `foo` !?!",
            "`مرحبا`: 42",
            "--flag `foo`",
            "**`foo`**",
            "**`مرحبا`**",
            "**bold `مرحبا`**",
            "[`foo`](https://example.com)",
            "[`مرحبا`](https://example.com)",
            "[**`foo`**](https://example.com)",
            "**bold `foo`** and [`bar`](https://example.com)",
            "\u{2067}foo\u{2069} `bar`",
            "\u{2068}foo\u{2069} `bar`",
            "\u{200F}Run `foo`",
            "Run `foo` \u{2067}x\u{2069}",
            "Run `foo` \u{202E}x",
        ] {
            let Some(Block::Para(inl)) = parse(src).into_iter().next() else {
                panic!("expected paragraph for {src:?}");
            };
            check_inline(&inl, src);
        }
        for neutral in ["123 `foo` !?!", "`مرحبا`: 42", "(`foo`)", "--flag `foo`", "**`foo`**", "[`foo`](https://example.com)"] {
            let Some(Block::Para(inl)) = parse(neutral).into_iter().next() else { panic!("{neutral:?}") };
            assert_eq!(inline_dir(&inl), None, "neutral {neutral:?}");
            assert_eq!(inline_dir_and_units(&inl).0, None, "neutral_and_units {neutral:?}");
        }
        check_inline(&Inline { text: "Run مرحبا now".into(), spans: vec![(4, 14, Style::Code)], links: Vec::new() }, "rtl code no pad");
        check_inline(&Inline { text: "Run café now".into(), spans: vec![(4, 9, Style::Code)], links: Vec::new() }, "latin1 code no pad");

        // Synthetic edge cases: unsorted/overlapping spans, split across ASCII word, FS/GS/RS
        // paragraph separators alongside `CodePad` isolate, and `BREAK_OPEN` without space.
        check_inline(
            &Inline {
                text: "a/b".to_owned(),
                spans: vec![(0, 2, Style::Code)],
                links: Vec::new(),
            },
            "ascii partial code overlap",
        );
        check_inline(
            &Inline {
                text: "xx a/b yy `c`".to_owned(),
                spans: vec![(10, 13, Style::Code), (3, 6, Style::Code)],
                links: Vec::new(),
            },
            "unsorted code spans",
        );
        check_inline(
            &Inline {
                text: "a\x1cb \u{202f}\u{202f}\u{2066}foo\u{2069}\u{202f}\u{202f}".to_owned(),
                spans: vec![(4, 13, Style::CodePad), (13, 16, Style::Code), (16, 25, Style::CodePad)],
                links: Vec::new(),
            },
            "ascii FS with codepad isolate",
        );
        check_inline(
            &Inline {
                text: "a/b\u{200b}\u{202f}\u{202f}\u{2066}c\u{2069}\u{202f}\u{202f}".to_owned(),
                spans: vec![(3, 15, Style::CodePad), (15, 16, Style::Code), (16, 25, Style::CodePad)],
                links: Vec::new(),
            },
            "break_open touching path",
        );

        // `table_dir` parity across all-ASCII, inline-code, neutral, RTL, and bidi-control tables.
        for src in [
            "| Key | Name | Size |\n| --- | --- | --- |\n| `key_0` | Component 1.0 | 64 KiB |",
            "| `key_0` | `key_1` |\n| --- | --- |",
            "| 1 | 2 |\n| --- | --- |",
            "| `مرحبا` | Key |\n| --- | --- |",
            "| `foo` | \u{200F}API |\n| --- | --- |",
            "| API | الوصف | الحالة |\n| --- | --- | --- |",
            "| Description | وصف |\n| --- | --- |",
            "| שלום | عربي |\n| --- | --- |",
            "| a | b |\n| --- | --- |\n| `c` | שלום |\n| `d` | עולם |\n| `e` | مرحبا |",
        ] {
            let Some(Block::Table(t)) = parse(src).into_iter().next() else {
                panic!("expected table for {src:?}");
            };
            assert_eq!(table_dir(&t), ref_table_dir(&t), "table_dir mismatch: {src:?}");
        }
    }

    #[test]
    fn utf8_punct_fast_path_overlap_cursors_and_dirs_match_reference() {
        let check_ref = |inl: &Inline, label: &str| {
            let want_runs = ref_units(inl);
            assert_eq!(units(inl), want_runs, "units mismatch: {label}");
            let want_dir = if has_dir_candidate(&inl.text) { score_outside(&inl.text, &want_runs).dir() } else { None };
            let want_iso = if want_dir == Some(Direction::Ltr) && !has_rtl_or_bidi_controls(&inl.text) {
                Vec::new()
            } else {
                want_runs
            };
            assert_eq!(inline_dir(inl), want_dir, "inline_dir mismatch: {label}");
            assert_eq!(inline_dir_and_units(inl), (want_dir, want_iso), "inline_dir_and_units mismatch: {label}");
        };

        for src in [
            "don\u{2019}t panic",
            "\u{201C}Hello\u{201D} world\u{2026}",
            "Don\u{2019}t panic \u{2014} see src/app.ts\u{2026}",
            "foo\u{2014}bar baz",
            "[docs](https://example.com) \u{2014} it\u{2019}s fast",
            "See https://example.com \u{2014} it\u{2019}s fast",
        ] {
            let (dir, isolates, has_cold) = apply_md(src);
            assert_eq!(dir, Some(Direction::Ltr), "{src:?}");
            assert!(isolates.is_empty(), "{src:?}: {isolates:?}");
            assert!(!has_cold, "{src:?} allocated TextCold");
        }

        for src in [
            "caf\u{00E9}",
            "don\u{2019}t",
            "foo\u{2014}bar",
            "foo\u{00E9}bar",
            "/foo\u{2014}bar",
            "src/foo\u{00E9}.rs",
            "a-b\u{00A0}c-d",
            "https://example.com",
            "https://example.com \u{2014}",
            "[foo](foo) \u{2014}",
            "hello\u{200E}",
            "Run src/app.ts \u{2014} \u{200E}now",
            "Run src/app.ts \u{2014} \u{200F}now",
            "Run src/app.ts \u{2014} \u{061C}now",
            "Run src/app.ts \u{2014} \u{202E}abc",
            "Run src/app.ts \u{2014} \u{0661}2",
            "Run src/app.ts \u{2014} \u{2066}x\u{2069}",
            "Don\u{2019}t panic \u{0645}\u{0631}\u{062D}\u{0628}\u{0627}",
            "Don\u{2019}t panic \u{05E9}\u{05DC}\u{05D5}\u{05DD}",
            "Run `foo` \u{2014} don\u{2019}t panic",
        ] {
            let Some(Block::Para(inl)) = parse(src).into_iter().next() else { panic!("{src:?}"); };
            check_ref(&inl, src);
        }
        assert!(!apply_md("Run `foo` \u{2014} don\u{2019}t panic").1.is_empty());

        for (inl, label) in [
            (Inline { text: "123 x \u{2014}".to_owned(), spans: vec![(4, 5, Style::Math)], links: Vec::new() }, "neutral math"),
            (Inline { text: "Run \u{2066}x\u{2069} \u{2014}".to_owned(), spans: vec![(4, 11, Style::Math)], links: Vec::new() }, "isolated math"),
            (Inline { text: "a \u{2014}".to_owned(), spans: Vec::new(), links: vec![(3, 3, String::new())] }, "mid-char empty link"),
            (Inline { text: "a/b c/d e/f g/h".to_owned(), spans: vec![(0, 2, Style::Code)], links: vec![(4, 7, "c/d".to_owned())] }, "undelimited prose cursor"),
            (Inline { text: "0123456789".to_owned(), spans: vec![(5, 2, Style::Code), (1, 3, Style::Code)], links: vec![(8, 4, String::new())] }, "reversed span and link fallback"),
            (
                Inline {
                    text: "0123456789abcde".to_owned(),
                    spans: vec![(2, 3, Style::Code)],
                    links: vec![
                        (5, 10, "56789".to_owned()),
                        (5, 5, String::new()),
                        (5, 8, "567".to_owned()),
                        (7, 7, String::new()),
                        (10, 15, "abcde".to_owned()),
                    ],
                },
                "sorted same-start and empty links",
            ),
            (
                Inline {
                    text: "aa/bb cc/dd ee/ff gg/hh".to_owned(),
                    spans: vec![(6, 11, Style::Code)],
                    links: vec![(18, 23, "gg/hh".to_owned()), (0, 5, "aa/bb".to_owned())],
                },
                "unsorted address links",
            ),
            (
                Inline {
                    text: "aa \u{2014} bb cc".to_owned(),
                    spans: vec![(3, 6, Style::Code)],
                    links: vec![(0, 2, "aa".to_owned()), (7, 9, "bb".to_owned())],
                },
                "ascii gaps with sorted links",
            ),
            (
                Inline {
                    text: "aa \u{2014} bb".to_owned(),
                    spans: vec![(3, 6, Style::Code)],
                    links: vec![(7, 9, "bb".to_owned()), (0, 2, "aa".to_owned())],
                },
                "ascii gaps with unsorted links",
            ),
        ] {
            check_ref(&inl, label);
        }
        assert_eq!(
            inline_dir_and_units(&Inline { text: "123 x \u{2014}".to_owned(), spans: vec![(4, 5, Style::Math)], links: Vec::new() }),
            (None, vec![4..5]),
        );

        // Overlapping sorted spans (0..100, 10..20) covering word at 30..35, plus unsorted fallback.
        let mut wide = " ".repeat(110);
        wide.replace_range(30..35, "hello");
        let covered = Inline { text: wide.clone(), spans: vec![(0, 100, Style::Code), (10, 20, Style::Code)], links: Vec::new() };
        assert!(!has_ascii_prose_word(&covered));
        assert_eq!(inline_dir_and_units(&covered), (None, vec![0..100]));
        let unsorted = Inline { text: wide.clone(), spans: vec![(10, 20, Style::Code), (0, 100, Style::Code)], links: Vec::new() };
        assert!(!has_ascii_prose_word(&unsorted));
        let wrapped_strong = Inline { text: wide.clone(), spans: vec![(0, 100, Style::Strong), (10, 20, Style::Code)], links: Vec::new() };
        assert!(has_ascii_prose_word(&wrapped_strong));
        wide.replace_range(102..107, "world");
        let trailing = Inline { text: wide, spans: vec![(0, 100, Style::Code), (10, 20, Style::Code)], links: Vec::new() };
        assert!(has_ascii_prose_word(&trailing));

        let mut link_wide = " ".repeat(110);
        link_wide.replace_range(0..9, "https://a");
        link_wide.replace_range(30..35, "hello");
        let link_cov = Inline {
            text: link_wide,
            spans: Vec::new(),
            links: vec![(0, 100, "https://a".to_owned()), (10, 20, "https://b".to_owned())],
        };
        assert!(!has_ascii_prose_word(&link_cov));
        check_ref(&link_cov, "overlapping sorted address links");

        // `Dirs::new` parity and skipped `None` entries across flat, neutral, and nested blocks.
        assert!(Dirs::new(&[]).0.is_empty());
        let neutral_blocks = [Block::Rule, Block::Code("let x = 1;".to_owned()), Block::Diff(String::new())];
        let neutral_dirs = Dirs::new(&neutral_blocks);
        assert!(neutral_dirs.0.is_empty());
        assert_eq!(neutral_dirs.of_slice(&neutral_blocks), None);

        let mixed = parse("# Title\n\n---\n\n12345\n\n```\ncode\n```\n\n| API | \u{0627}\u{0644}\u{0648}\u{0635}\u{0641} |\n| --- | --- |\n\n| 1 | 2 |\n| --- | --- |\n\n> \u{0645}\u{0631}\u{062D}\u{0628}\u{0627}\n\n> 999\n\n- 111\n- Hello\n\n- 222\n");
        let dirs = Dirs::new(&mixed);
        let mut expected_some = 0usize;
        let mut stack: Vec<&Block> = mixed.iter().collect();
        while let Some(b) = stack.pop() {
            let want = block_dir(b);
            assert_eq!(dirs.of(b), want, "Dirs::of mismatch for {b:?}");
            if want.is_some() { expected_some += 1; }
            match b {
                Block::Quote(inner) => stack.extend(inner.iter()),
                Block::List { items, .. } => stack.extend(items.iter().flatten()),
                _ => {}
            }
        }
        assert_eq!(dirs.0.len(), expected_some, "Dirs must omit None entries");
        assert_eq!(dirs.of_slice(&mixed), Some(Direction::Ltr));
    }
}
