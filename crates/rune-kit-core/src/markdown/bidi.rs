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
pub(super) struct Dirs(HashMap<usize, Option<Direction>, BuildHasherDefault<PtrHasher>>);

#[cfg(test)]
enum DirWork<'a> {
    Enter(&'a [Block]),
    Visit(&'a Block),
    FinishQuote(&'a Block, &'a [Block]),
    FinishList(&'a Block, &'a [Vec<Block>]),
}

impl Dirs {
    #[cfg(test)]
    pub(super) fn new(blocks: &[Block]) -> Self {
        let mut map: HashMap<usize, Option<Direction>, BuildHasherDefault<PtrHasher>> =
            HashMap::with_capacity_and_hasher(blocks.len() * 2, BuildHasherDefault::default());
        let mut stack = vec![DirWork::Enter(blocks)];
        while let Some(work) = stack.pop() {
            match work {
                DirWork::Enter(slice) => {
                    for b in slice.iter().rev() {
                        stack.push(DirWork::Visit(b));
                    }
                }
                DirWork::Visit(b) => match b {
                    Block::Para(inl) | Block::Heading(_, inl) => {
                        map.insert(std::ptr::from_ref(b).addr(), inline_dir(inl));
                    }
                    Block::Table(t) => {
                        map.insert(std::ptr::from_ref(b).addr(), table_dir(t));
                    }
                    Block::Quote(inner) => {
                        stack.push(DirWork::FinishQuote(b, inner));
                        stack.push(DirWork::Enter(inner));
                    }
                    Block::List { items, .. } => {
                        stack.push(DirWork::FinishList(b, items));
                        for item in items.iter().rev() {
                            stack.push(DirWork::Enter(item));
                        }
                    }
                    _ => {
                        map.insert(std::ptr::from_ref(b).addr(), None);
                    }
                },
                DirWork::FinishQuote(b, inner) => {
                    let d = inner.iter().find_map(|c| map.get(&std::ptr::from_ref(c).addr()).copied().flatten());
                    map.insert(std::ptr::from_ref(b).addr(), d);
                }
                DirWork::FinishList(b, items) => {
                    let d = items.iter().find_map(|item| {
                        item.iter().find_map(|c| map.get(&std::ptr::from_ref(c).addr()).copied().flatten())
                    });
                    map.insert(std::ptr::from_ref(b).addr(), d);
                }
            }
        }
        Self(map)
    }

    #[inline(always)]
    pub(super) fn of(&self, b: &Block) -> Option<Direction> {
        self.0.get(&std::ptr::from_ref(b).addr()).copied().flatten()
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

/// Resolves the prose direction of `text` outside the sorted `runs`.
fn dir_outside(text: &str, runs: &[Range<usize>]) -> Option<Direction> {
    if text.is_ascii() {
        return has_ascii_alpha_outside(text, runs).then_some(Direction::Ltr);
    }
    score_outside(text, runs).dir()
}

fn is_isolate_control(c: char) -> bool {
    matches!(c, '\u{2066}'..='\u{2069}')
}

fn is_ltr_unit_boundary(c: char) -> bool {
    is_isolate_control(c) || rune_unicode::bidi_class(c) == BidiClass::ParagraphSeparator
}

/// Calls `rune::text::ltr_units` without letting a detected unit swallow an explicit UAX #9
/// isolate control (`LRI`/`RLI`/`FSI`/`PDI`) or paragraph separator.
fn ltr_units_preserving_isolates(text: &str) -> Vec<Range<usize>> {
    if text.is_ascii() || !text.chars().any(is_isolate_control) {
        return rune::text::ltr_units(text);
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (idx, c) in text.char_indices() {
        if is_ltr_unit_boundary(c) {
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

/// Resolves the prose direction of plain `text`, ignoring inline left-to-right units (such as
/// paths, URLs, flags, and file names) reported by `rune::text::ltr_units`.
pub fn prose_dir(text: &str) -> Option<Direction> {
    if !has_dir_candidate(text) {
        return None;
    }
    let runs = ltr_units_preserving_isolates(text);
    if text.is_ascii() {
        return has_ascii_alpha_outside(text, &runs).then_some(Direction::Ltr);
    }
    dir_outside(text, &runs)
}

/// Computes `inl`'s direction and its isolated runs in a single [`units`] pass.
pub(super) fn inline_dir_and_units(inl: &Inline) -> (Option<Direction>, Vec<Range<usize>>) {
    let runs = units(inl);
    let dir = if has_dir_candidate(&inl.text) { dir_outside(&inl.text, &runs) } else { None };
    (dir, runs)
}

/// Resolves `inl`'s prose direction outside its isolated runs.
pub fn inline_dir(inl: &Inline) -> Option<Direction> {
    if !has_dir_candidate(&inl.text) {
        return None;
    }
    dir_outside(&inl.text, &units(inl))
}

/// Resolves a table's direction (which side its first column sits on) by majority of directed
/// cells across its header and body rows, breaking ties by total strong-character count.
pub fn table_dir(t: &Table) -> Option<Direction> {
    let (mut ltr_cells, mut rtl_cells) = (0usize, 0usize);
    let (mut total_ltr_chars, mut total_rtl_chars) = (0usize, 0usize);
    for cell in t.head.iter().chain(t.rows.iter().flatten()) {
        if !has_dir_candidate(&cell.text) {
            continue;
        }
        let score = score_outside(&cell.text, &units(cell));
        match score.dir() {
            Some(Direction::Rtl) => rtl_cells += 1,
            Some(Direction::Ltr) => ltr_cells += 1,
            _ => continue,
        }
        total_ltr_chars += score.ltr_chars;
        total_rtl_chars += score.rtl_chars;
    }
    if rtl_cells == 0 && ltr_cells == 0 {
        None
    } else if rtl_cells > ltr_cells {
        Some(Direction::Rtl)
    } else if ltr_cells > rtl_cells {
        Some(Direction::Ltr)
    } else if total_rtl_chars >= total_ltr_chars {
        Some(Direction::Rtl)
    } else {
        Some(Direction::Ltr)
    }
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

/// Applies `dir` to `e` and isolates precomputed `runs` as LTR only when the block is not already
/// strictly LTR (explicit `Direction::Ltr` with no RTL or bidirectional control characters).
///
/// Skipping redundant isolates on pure-LTR blocks avoids injecting `LRI`/`PDI` marks and keeps
/// plain-ASCII Markdown on the fast ASCII text-shaping path, while neutral (`dir == None`), RTL,
/// mixed-direction, and control-bearing blocks stay isolated.
pub(super) fn apply_inline_bidi_with(
    e: El,
    inl: &Inline,
    dir: Option<Direction>,
    runs: Vec<Range<usize>>,
) -> El {
    // Keep `Style::CodePad` blocks isolated: `parser::CLOSE` ends in `\u{202f}\u{202f}`, relying
    // on the outer `\u{2069}` so line wrapping preserves trailing pad width (already non-ASCII).
    let e = if runs.is_empty() || (dir == Some(Direction::Ltr) && !has_rtl_or_bidi_controls(&inl.text)) {
        e
    } else {
        runs.into_iter().fold(e, |e, r| e.isolate(r, Direction::Ltr))
    };
    directed(e, dir)
}

/// Computes `inl`'s direction and applies isolation when needed in a single [`units`] pass.
pub(super) fn apply_inline_bidi(e: El, inl: &Inline) -> El {
    let (dir, runs) = inline_dir_and_units(inl);
    apply_inline_bidi_with(e, inl, dir, runs)
}

/// Whether the link over bytes `a..b` of `inl`, to `url`, shows its own address (a bare or
/// autolinked URL, a `mailto:`), not a label.
pub(super) fn shows_address(inl: &Inline, a: usize, b: usize, url: &str) -> bool {
    let shown = inl.text.get(a..b).unwrap_or_default().trim();
    shown == url || ["http://", "https://", "www.", "file://", "mailto:"].iter().any(|p| shown.starts_with(p))
}

/// The runs of `inl` that keep their own order: each inline code chip with its padding, and each
/// link whose text is its address.
fn units(inl: &Inline) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut code: Vec<Range<usize>> = inl.spans.iter().filter(|s| matches!(s.2, Style::Code | Style::CodePad | Style::Math)).map(|s| s.0 as usize..s.1 as usize).collect();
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
    // Unmarked paths, calls, flags, file names, references and signed numbers in the prose.
    for r in ltr_units_preserving_isolates(&inl.text) {
        if !out.iter().any(|o| o.start < r.end && r.start < o.end) {
            out.push(r);
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.start < b.start);
    out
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
        let isolates = spec.cold.isolates.clone();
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
}
