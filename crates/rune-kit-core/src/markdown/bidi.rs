//! Direction in a document: each block reads the way its own words do, and the runs inside a line
//! that must keep their own order (inline code, a URL) are isolated from the words around them.
//!
//! A block's direction is its first strong character's outside those runs (UAX #9 P2, as
//! `dir="auto"` reads it). A block with none (a number, a code chip alone) takes the direction
//! around it. While a reply streams in, a block's first strong character only ever arrives once
//! and never changes after, so a block turns at most once: from the direction around it to its
//! own, when its first letter arrives.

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

/// Whether `slice` is one of the parser's synthetic `Style::CodePad` delimiters (which only hold
/// `U+200B`, `U+202F`, and paired `LRI`/`PDI` marks around inline code).
fn is_code_pad_delimiter(slice: &str) -> bool {
    matches!(
        slice,
        parser::OPEN
            | parser::CLOSE
            | parser::BREAK_OPEN
            | parser::BREAK_CLOSE
            | parser::LINK_OPEN
            | parser::LINK_CLOSE
    )
}

/// Like [`has_rtl_or_bidi_controls`], skipping the parser's own `Style::CodePad` delimiters so
/// pure-LTR prose with inline code is not wrapped in a redundant outer `LRI`/`PDI` pair. Code
/// contents (`Style::Code`) and any user-authored controls outside `Style::CodePad` are scanned.
fn inline_has_rtl_or_bidi_controls(inl: &Inline) -> bool {
    if inl.text.is_ascii() {
        return false;
    }
    let mut at = 0;
    for s in &inl.spans {
        if s.2 != Style::CodePad {
            continue;
        }
        let (a, b) = (s.0 as usize, s.1 as usize);
        if a < at {
            // Unsorted spans (not produced by the parser): keep isolates conservatively.
            return true;
        }
        if !inl.text.get(a..b).is_some_and(is_code_pad_delimiter) {
            continue;
        }
        if inl.text.get(at..a).is_some_and(has_rtl_or_bidi_controls) {
            return true;
        }
        at = b;
    }
    inl.text.get(at..).is_some_and(has_rtl_or_bidi_controls)
}

/// The direction of `text`'s first strong character outside the sorted `runs`.
fn dir_outside(text: &str, runs: &[Range<usize>]) -> Option<Direction> {
    let mut at = 0;
    for r in runs {
        if let Some(d) = text.get(at..r.start).and_then(Direction::of) {
            return Some(d);
        }
        at = at.max(r.end);
    }
    text.get(at..).and_then(Direction::of)
}

/// Computes `inl`'s direction and its isolated runs in a single [`units`] pass.
pub(super) fn inline_dir_and_units(inl: &Inline) -> (Option<Direction>, Vec<Range<usize>>) {
    let runs = units(inl);
    let dir = if inl.text.bytes().any(|b| b.is_ascii_alphabetic() || b >= 0x80) {
        dir_outside(&inl.text, &runs)
    } else {
        None
    };
    (dir, runs)
}

/// The direction of `inl`'s first strong character outside its isolated runs.
pub(super) fn inline_dir(inl: &Inline) -> Option<Direction> {
    if !inl.text.bytes().any(|b| b.is_ascii_alphabetic() || b >= 0x80) {
        return None;
    }
    dir_outside(&inl.text, &units(inl))
}

/// A table's direction (which side its first column sits on): its header's, else its rows'.
pub(super) fn table_dir(t: &Table) -> Option<Direction> {
    t.head.iter().chain(t.rows.iter().flatten()).find_map(inline_dir)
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
    let e = if runs.is_empty() || (dir == Some(Direction::Ltr) && !inline_has_rtl_or_bidi_controls(inl)) {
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
    for r in rune::text::ltr_units(&inl.text) {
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
            "Run `foo` now",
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
            ("\u{0645}\u{0631}\u{062D}\u{0628}\u{0627} `foo`", Direction::Rtl),
            ("Run `foo` \u{0645}\u{0631}\u{062D}\u{0628}\u{0627}", Direction::Ltr),
            ("\u{05E9}\u{05DC}\u{05D5}\u{05DD} `foo`", Direction::Rtl),
            ("Run `foo` \u{05E9}\u{05DC}\u{05D5}\u{05DD}", Direction::Ltr),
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
}
