//! Platform word segmentation for Parley dictionaries and double-click / accessibility word
//! boundaries: `icu.dll` on Windows, `libicucore.A.dylib` on macOS and iOS, and `libicuuc.so` on
//! Linux (unless `segmenter-dictionaries` is enabled), `Intl.Segmenter` on web, and ICU4X's
//! compiled dictionaries on Android and other native targets.

mod grapheme;
#[cfg(all(target_vendor = "apple", not(feature = "segmenter-dictionaries")))]
mod macos;
#[cfg(all(target_os = "linux", not(feature = "segmenter-dictionaries")))]
mod unix;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
mod web;
#[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
mod win32;

#[doc(hidden)]
pub use grapheme::{
    GraphemeIndices, Graphemes, WordBoundIndices, ceil_grapheme_boundary, floor_grapheme_boundary,
    grapheme_indices, graphemes, next_grapheme_boundary, prev_grapheme_boundary,
    split_word_bound_indices,
};

/// Installs the platform dictionary word segmenter into Parley.
#[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
#[doc(hidden)]
pub fn install() {
    win32::install();
}

/// Installs Apple's system ICU (`libicucore.A.dylib`, macOS and iOS) dictionary segmenter into
/// Parley.
#[cfg(all(target_vendor = "apple", not(feature = "segmenter-dictionaries")))]
#[doc(hidden)]
pub fn install() {
    macos::install();
}

/// Installs Linux's system ICU (`libicuuc.so`) dictionary segmenter into Parley.
#[cfg(all(target_os = "linux", not(feature = "segmenter-dictionaries")))]
#[doc(hidden)]
pub fn install() {
    unix::install();
}

/// Opens Windows' cold-launch `icu.dll` gate after the first frame is on screen and dispatches
/// background warm jobs only for complex-script languages encountered before presentation.
#[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
#[doc(hidden)]
pub fn first_frame_presented() {
    win32::first_frame_presented();
}

/// Installs the browser's `Intl.Segmenter` word segmenter into Parley.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[doc(hidden)]
pub fn install() {
    web::install();
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
#[doc(hidden)]
pub fn install() {}

/// Appends OS/browser or ICU4X dictionary word boundaries strictly inside `text` (ascending byte
/// offsets) for a single dictionary language (`th`, `lo`, `km`, `my`, `ja`). Returns `true`
/// when a dictionary backend handled the run.
#[allow(unused_variables)]
pub(crate) fn dictionary_words(text: &str, language: &str, out: &mut Vec<usize>) -> bool {
    #[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
    { win32::dictionary_words(text, language, out); return true; }
    #[cfg(all(target_vendor = "apple", not(feature = "segmenter-dictionaries")))]
    { macos::dictionary_words(text, language, out); return true; }
    #[cfg(all(target_os = "linux", not(feature = "segmenter-dictionaries")))]
    { unix::dictionary_words(text, language, out); return true; }
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    { web::dictionary_words(text, language, out); return true; }
    #[cfg(not(any(
        all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"),
        all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser"), not(feature = "segmenter-dictionaries")),
        all(
            any(target_os = "windows", target_vendor = "apple", target_os = "linux"),
            not(feature = "segmenter-dictionaries"),
        ),
    )))]
    {
        use icu_segmenter::{WordSegmenter, options::WordBreakInvariantOptions};
        let seg = WordSegmenter::new_dictionary(WordBreakInvariantOptions::default());
        out.extend(seg.segment_str(text).filter(|&b| b > 0 && b < text.len()));
        return true;
    }
    #[allow(unreachable_code)]
    false
}

/// Where each of `text`'s words ends, in order, the last at `text.len()` (empty for empty `text`):
/// ICU4X's dictionaries on Android and other native targets (or when `segmenter-dictionaries` is
/// enabled), the browser's (`Intl.Segmenter`) on web, Windows' own (`icu.dll`) on Windows, system
/// ICU (`libicucore.A.dylib`) on macOS and iOS, and system ICU (`libicuuc.so`) on Linux.
#[doc(hidden)]
pub fn words(text: &str) -> Vec<usize> {
    #[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
    {
        win32::words(text)
    }
    #[cfg(all(target_vendor = "apple", not(feature = "segmenter-dictionaries")))]
    {
        macos::words(text)
    }
    #[cfg(all(target_os = "linux", not(feature = "segmenter-dictionaries")))]
    {
        unix::words(text)
    }
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    {
        web::words(text)
    }
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser"), not(feature = "segmenter-dictionaries")))]
    {
        use icu_segmenter::{WordSegmenter, options::WordBreakInvariantOptions};
        WordSegmenter::new_for_non_complex_scripts(WordBreakInvariantOptions::default())
            .segment_str(text)
            .filter(|&b| b > 0)
            .collect()
    }
    #[cfg(not(any(
        all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"),
        all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser"), not(feature = "segmenter-dictionaries")),
        all(
            any(target_os = "windows", target_vendor = "apple", target_os = "linux"),
            not(feature = "segmenter-dictionaries"),
        ),
    )))]
    {
        use icu_segmenter::{WordSegmenter, options::WordBreakInvariantOptions};
        WordSegmenter::new_dictionary(WordBreakInvariantOptions::default())
            .segment_str(text)
            .filter(|&b| b > 0)
            .collect()
    }
}

/// Where each of `text`'s words ends, as a browser's selection and word motion take them: the
/// words of [`words`], with Chromium's tailoring of Unicode's rules. A full stop or a colon between
/// letters ends a word (`foo.bar` is `foo`, `.`, `bar`; `a:b` is `a`, `:`, `b`), while a full stop
/// between digits doesn't (`1.5`, `1,000.50`) and an apostrophe still joins (`can't`).
#[doc(hidden)]
pub fn word_ends(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut start = 0;
    for end in words(text) {
        for (i, c) in text[start..end].char_indices().filter(|&(i, c)| i > 0 && splits(c)) {
            let at = start + i;
            let next = at + c.len_utf8();
            let digits = text[..at].chars().next_back().is_some_and(|b| b.is_numeric())
                && text[next..].chars().next().is_some_and(|a| a.is_numeric());
            if full_stop(c) && digits {
                continue;
            }
            out.push(at);
            out.push(next);
        }
        out.push(end);
        start = end;
    }
    out.dedup();
    out
}

/// A full stop or colon Unicode joins letters across (`MidNumLet`, `MidLetter`) and Chromium
/// doesn't; apostrophes, the middle dot (Catalan `l·l`) and the other joiners are left alone.
fn splits(c: char) -> bool {
    full_stop(c) || matches!(c, ':' | '\u{FE13}' | '\u{FE55}' | '\u{FF1A}')
}

fn full_stop(c: char) -> bool {
    matches!(c, '.' | '\u{2024}' | '\u{FE52}' | '\u{FF0E}')
}

/// Non-complex-script word starts strictly inside `words` below `256` bytes, for waiting ASCII
/// accessibility text runs (`a11y::text`).
#[doc(hidden)]
pub fn non_complex_word_starts(words: &str, max_byte: usize) -> Vec<u8> {
    let wb_seg = const {
        icu_segmenter::WordSegmenter::new_for_non_complex_scripts(
            icu_segmenter::options::WordBreakInvariantOptions::default(),
        )
    };
    wb_seg
        .segment_str(words)
        .filter(|&w| w > 0 && w < max_byte && w < 256)
        .map(|w| w as u8)
        .collect()
}

/// Word start character indices (indices into `lengths`, `< 256`) for `text`, where `lengths`
/// partitions `text` into UTF-8 chunks summing to `text.len()`.
#[doc(hidden)]
pub fn word_starts_for_lengths(text: &str, lengths: &[u8]) -> Vec<u8> {
    let wb_seg = const {
        icu_segmenter::WordSegmenter::new_for_non_complex_scripts(
            icu_segmenter::options::WordBreakInvariantOptions::default(),
        )
    };
    let mut out = Vec::new();
    let mut byte_pos = 0usize;
    let mut char_idx = 0usize;
    for w in wb_seg.segment_str(text) {
        if w == 0 || w >= text.len() {
            continue;
        }
        while char_idx < lengths.len() && byte_pos < w {
            byte_pos += usize::from(lengths[char_idx]);
            char_idx += 1;
        }
        if char_idx >= 256 {
            break;
        }
        if byte_pos == w && char_idx < lengths.len() {
            out.push(char_idx as u8);
        }
    }
    out
}

/// Converts ascending UTF-16 code-unit offsets into strictly ascending UTF-8 byte offsets in
/// `text`. Offsets landing inside a surrogate pair, duplicates, and offsets past `text` are skipped.
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
pub(crate) fn utf16_to_utf8_offsets(text: &str, units: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(units.len());
    let mut unit = 0usize;
    let mut wanted = units.iter().peekable();
    for (at, c) in text.char_indices().chain([(text.len(), '\0')]) {
        while wanted.peek().is_some_and(|&&w| w <= unit) {
            if wanted.next() == Some(&unit) && out.last() != Some(&at) {
                out.push(at);
            }
        }
        unit += c.len_utf16();
    }
    out
}

/// Whether byte offset `b` is a valid strictly interior dictionary break in `text` under UAX #14
/// rules LB9 and LB21 (rejecting breaks after standalone combining marks or before non-starters,
/// combining marks, and ZWJ).
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
pub(crate) fn is_valid_dictionary_boundary(text: &str, b: usize) -> bool {
    b > 0
        && b < text.len()
        && text.is_char_boundary(b)
        && !marks_only(&text[..b])
        && !no_break_before(&text[b..])
}

#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
fn no_break_before(rest: &str) -> bool {
    use icu_properties::{CodePointMapData, props::LineBreak};
    rest.chars().next().is_some_and(|c| {
        matches!(
            CodePointMapData::<LineBreak>::new().get(c),
            LineBreak::Nonstarter | LineBreak::CombiningMark | LineBreak::ZWJ
        )
    })
}

#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
fn marks_only(s: &str) -> bool {
    use icu_properties::{CodePointMapData, props::GeneralCategory};
    let category = CodePointMapData::<GeneralCategory>::new();
    s.chars().all(|c| {
        matches!(
            category.get(c),
            GeneralCategory::NonspacingMark
                | GeneralCategory::SpacingMark
                | GeneralCategory::EnclosingMark
        )
    })
}

/// Dictionary language code for scripts requiring dictionary word segmentation, matching
/// `parley_engine::dictionary`.
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
fn dictionary_language(script: icu_properties::props::Script) -> Option<&'static str> {
    use icu_properties::props::Script;
    Some(match script {
        Script::Thai => "th",
        Script::Lao => "lo",
        Script::Khmer => "km",
        Script::Myanmar => "my",
        Script::Han | Script::Hiragana | Script::Katakana => "ja",
        _ => return None,
    })
}

#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
fn continues_run(
    ch: char,
    script: icu_properties::props::Script,
    category: icu_properties::props::GeneralCategory,
) -> bool {
    use icu_properties::props::{GeneralCategory, Script};
    matches!(script, Script::Inherited)
        || matches!(
            category,
            GeneralCategory::NonspacingMark
                | GeneralCategory::SpacingMark
                | GeneralCategory::EnclosingMark
        )
        || matches!(ch, '\u{200C}' | '\u{200D}' | '\u{30FC}')
}

/// Dictionary language for a character that can start or carry a complex-script dictionary run.
/// Excludes UAX #29 `Numeric` digits (such as Thai/Lao/Khmer/Myanmar digits, preserving WB8 across
/// mixed-script numbers like `1๑2`) and standalone combining marks / format / ZWJ characters
/// (preserving WB4 when they follow a non-complex letter).
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
fn starts_complex_run(
    script: icu_properties::props::Script,
    wb: icu_properties::props::WordBreak,
) -> Option<&'static str> {
    use icu_properties::props::WordBreak;
    if matches!(
        wb,
        WordBreak::Numeric | WordBreak::Extend | WordBreak::Format | WordBreak::ZWJ
    ) {
        return None;
    }
    dictionary_language(script)
}

/// Contiguous `(start, end, language)` byte ranges in `text` whose scripts need a dictionary.
/// Callers skip invoking the dictionary segmenter on single-scalar runs since they have no
/// strictly interior boundary.
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
pub(crate) fn complex_script_runs(text: &str) -> Vec<(usize, usize, &'static str)> {
    use icu_properties::{CodePointMapData, props::{GeneralCategory, Script, WordBreak}};
    if text.is_ascii() {
        return Vec::new();
    }
    let scripts = CodePointMapData::<Script>::new();
    let categories = CodePointMapData::<GeneralCategory>::new();
    let word_breaks = CodePointMapData::<WordBreak>::new();
    let mut runs = Vec::new();
    let mut open: Option<(usize, &'static str)> = None;
    for (at, ch) in text.char_indices() {
        let script = scripts.get(ch);
        let wb = word_breaks.get(ch);
        if let Some((start, lang)) = open {
            if continues_run(ch, script, categories.get(ch))
                || starts_complex_run(script, wb) == Some(lang)
            {
                continue;
            }
            runs.push((start, at, lang));
        }
        open = starts_complex_run(script, wb).map(|lang| (at, lang));
    }
    if let Some((start, lang)) = open {
        runs.push((start, text.len(), lang));
    }
    runs
}

/// Whether `slice` joins with an adjacent `ExtendNumLet` character (such as `_`) under UAX #29
/// rules WB4 + WB13a/WB13b (`Katakana × ExtendNumLet` / `ExtendNumLet × Katakana`).
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
fn katakana_edge_joins(
    run_slice: &str,
    neighbor: Option<char>,
    from_end: bool,
) -> bool {
    use icu_properties::{CodePointMapData, props::WordBreak};
    let wb = CodePointMapData::<WordBreak>::new();
    let Some(adj) = neighbor else {
        return false;
    };
    if wb.get(adj) != WordBreak::ExtendNumLet {
        return false;
    }
    let edge = if from_end {
        run_slice.chars().rev().find(|&c| {
            !matches!(wb.get(c), WordBreak::Extend | WordBreak::Format | WordBreak::ZWJ)
        })
    } else {
        run_slice.chars().next()
    };
    edge.is_some_and(|c| wb.get(c) == WordBreak::Katakana)
}

/// Runs ICU4X's non-complex word segmenter over `slice`, preserving UAX #29 WB4 attachment for
/// `LineBreak::ComplexContext` (`SA`) characters whose `WordBreak` property is `Extend`, `Format`,
/// or `ZWJ` (such as Thai combining mark `U+0E31` inside `a\u{0E31}b`), which
/// `WordSegmenter::new_for_non_complex_scripts` otherwise treats as isolated `SA` breaks.
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
fn segment_rule_slice(slice: &str, mut emit: impl FnMut(usize)) {
    use icu_properties::{CodePointMapData, props::{LineBreak, WordBreak}};
    let rule_seg = const {
        icu_segmenter::WordSegmenter::new_for_non_complex_scripts(
            icu_segmenter::options::WordBreakInvariantOptions::default(),
        )
    };
    if slice.is_ascii() {
        for b in rule_seg.segment_str(slice) {
            emit(b);
        }
        return;
    }
    let lb = CodePointMapData::<LineBreak>::new();
    let wb = CodePointMapData::<WordBreak>::new();
    let needs_shadow = slice.chars().any(|c| {
        !c.is_ascii()
            && lb.get(c) == LineBreak::ComplexContext
            && matches!(wb.get(c), WordBreak::Extend | WordBreak::Format | WordBreak::ZWJ)
    });
    if !needs_shadow {
        for b in rule_seg.segment_str(slice) {
            emit(b);
        }
        return;
    }
    let mut shadow = String::with_capacity(slice.len());
    let mut shadow_to_orig: Vec<(usize, usize)> = Vec::with_capacity(slice.chars().count() + 1);
    for (orig_b, ch) in slice.char_indices() {
        shadow_to_orig.push((shadow.len(), orig_b));
        if !ch.is_ascii() && lb.get(ch) == LineBreak::ComplexContext {
            match wb.get(ch) {
                WordBreak::Extend => shadow.push('\u{0300}'),
                WordBreak::Format => shadow.push('\u{2060}'),
                WordBreak::ZWJ => shadow.push('\u{200D}'),
                _ => shadow.push(ch),
            }
        } else {
            shadow.push(ch);
        }
    }
    shadow_to_orig.push((shadow.len(), slice.len()));
    let mut cursor = 0usize;
    for sb in rule_seg.segment_str(&shadow) {
        while cursor < shadow_to_orig.len() && shadow_to_orig[cursor].0 < sb {
            cursor += 1;
        }
        if cursor < shadow_to_orig.len() && shadow_to_orig[cursor].0 == sb {
            emit(shadow_to_orig[cursor].1);
        }
    }
}

/// Computes UAX #29 word end byte offsets for `text`, running ICU4X's rule-based segmenter only on
/// non-complex gaps (avoiding missing-model log messages on complex runs) and delegating strictly
/// interior boundaries of multi-scalar complex-script runs to `segment_run`. When `segment_run`
/// returns `false`, the run stays intact as a fallback (matching `new_for_non_complex_scripts`).
#[cfg(any(test, all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries"))))]
pub(crate) fn words_with_complex_segmenter(
    text: &str,
    mut segment_run: impl FnMut(&str, &'static str, &mut Vec<usize>) -> bool,
) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    let runs = complex_script_runs(text);
    if runs.is_empty() {
        let mut out = Vec::new();
        segment_rule_slice(text, |b| {
            if b > 0 {
                out.push(b);
            }
        });
        return out;
    }

    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut bounds = Vec::new();
    let push_ascending = |out: &mut Vec<usize>, pos: usize| {
        if pos > 0 && out.last().is_none_or(|&prev| prev < pos) {
            out.push(pos);
        }
    };

    for (start, end, lang) in runs {
        let run_slice = &text[start..end];
        let join_before = cursor < start
            && katakana_edge_joins(run_slice, text[cursor..start].chars().next_back(), false);
        if cursor < start {
            let gap = &text[cursor..start];
            segment_rule_slice(gap, |b| {
                if b == 0 || (join_before && b == gap.len()) {
                    return;
                }
                push_ascending(&mut out, cursor + b);
            });
        }
        if run_slice.chars().nth(1).is_some() {
            bounds.clear();
            if segment_run(run_slice, lang, &mut bounds) {
                for &rel in &bounds {
                    if rel > 0 && rel < run_slice.len() && run_slice.is_char_boundary(rel) {
                        push_ascending(&mut out, start + rel);
                    }
                }
            }
        }
        let join_after = end < text.len()
            && katakana_edge_joins(run_slice, text[end..].chars().next(), true);
        if !join_after {
            push_ascending(&mut out, end);
        }
        cursor = end;
    }

    if cursor < text.len() {
        let tail = &text[cursor..];
        segment_rule_slice(tail, |b| {
            if b > 0 {
                push_ascending(&mut out, cursor + b);
            }
        });
    }
    if out.last() != Some(&text.len()) {
        out.push(text.len());
    }
    out
}

/// Explicit per-language load state machine for Windows' lazy `icu.dll` word segmenter.
///
/// Kept in `segmenter` (compiled on Windows without `segmenter-dictionaries`, and under
/// `#[cfg(test)]` on every target) so every state transition is unit-tested cross-platform.
#[cfg(any(test, all(target_os = "windows", not(feature = "segmenter-dictionaries"))))]
pub(crate) mod win32_state {
    use std::ffi::CStr;
    use std::sync::atomic::{AtomicU8, Ordering};

    /// Complex-script dictionary language slot for Windows' lazy per-language `icu.dll` loader.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(usize)]
    pub(crate) enum ComplexLang {
        Th = 0,
        Lo = 1,
        Km = 2,
        My = 3,
        Ja = 4,
    }

    impl ComplexLang {
        pub(crate) const COUNT: usize = 5;
        #[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
        pub(crate) const ALL: [Self; Self::COUNT] = [
            Self::Th,
            Self::Lo,
            Self::Km,
            Self::My,
            Self::Ja,
        ];

        pub(crate) const fn bit(self) -> u8 {
            1u8 << (self as u8)
        }

        pub(crate) fn from_language(language: &str) -> Option<Self> {
            match language {
                "th" => Some(Self::Th),
                "lo" => Some(Self::Lo),
                "km" => Some(Self::Km),
                "my" => Some(Self::My),
                "ja" => Some(Self::Ja),
                _ => None,
            }
        }

        pub(crate) fn locale(self) -> &'static CStr {
            match self {
                Self::Th => c"th",
                Self::Lo => c"lo",
                Self::Km => c"km",
                Self::My => c"my",
                Self::Ja => c"ja",
            }
        }

        pub(crate) fn sample(self) -> &'static str {
            match self {
                Self::Th => "\u{0E20}\u{0E32}\u{0E29}\u{0E32}\u{0E44}\u{0E17}\u{0E22}",
                Self::Lo => "\u{0E9E}\u{0EB2}\u{0EAA}\u{0EB2}",
                Self::Km => "\u{1797}\u{17B6}\u{179F}\u{17B6}",
                Self::My => "\u{1018}\u{102C}\u{101E}\u{102C}",
                Self::Ja => "\u{65E5}\u{672C}\u{8A9E}",
            }
        }

        pub(crate) fn task_name(self) -> &'static str {
            match self {
                Self::Th => "icu-warm-th",
                Self::Lo => "icu-warm-lo",
                Self::Km => "icu-warm-km",
                Self::My => "icu-warm-my",
                Self::Ja => "icu-warm-ja",
            }
        }
    }

    /// Explicit per-language load state for Windows' lazy `icu.dll` word segmenter.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u8)]
    pub(crate) enum LangLoadState {
        /// Neither `icu.dll` nor this language's dictionary has been requested yet.
        Unloaded = 0,
        /// One background warm job has been claimed for this language.
        Warming = 1,
        /// `icu.dll` loaded and this language's dictionary opened cleanly.
        Ready = 2,
        /// `icu.dll` or this language's break iterator is unavailable on this host.
        Unavailable = 3,
    }

    impl LangLoadState {
        pub(crate) fn from_u8(raw: u8) -> Self {
            match raw {
                0 => Self::Unloaded,
                1 => Self::Warming,
                2 => Self::Ready,
                _ => Self::Unavailable,
            }
        }
    }

    /// Events driving a single language slot's load state machine.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum LangLoadEvent {
        /// A complex-script run in this language was encountered on the caller thread.
        Encountered,
        /// Dispatching the background warm job failed (rolls back to `Unloaded`).
        SpawnFailed,
        /// The background warm job opened this language's dictionary cleanly.
        WarmSucceeded,
        /// The background warm job could not load `icu.dll` or open this language's dictionary.
        WarmFailed,
    }

    /// Caller effect returned by [`step_lang_load`] and [`LangLoadTable::transition`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum LangLoadEffect {
        /// Language dictionary is ready; call `icu.dll` synchronously.
        UseIcu,
        /// Language dictionary is not ready; return rule-based boundaries without stalling.
        Fallback,
        /// Caller won the `Unloaded -> Warming` claim; dispatch one background warm job and return
        /// rule-based boundaries for this call.
        SpawnWarmAndFallback,
    }

    /// Pure transition function for one language slot.
    pub(crate) fn step_lang_load(
        state: &mut LangLoadState,
        event: LangLoadEvent,
    ) -> LangLoadEffect {
        match (*state, event) {
            (LangLoadState::Unloaded, LangLoadEvent::Encountered) => {
                *state = LangLoadState::Warming;
                LangLoadEffect::SpawnWarmAndFallback
            }
            (LangLoadState::Warming, LangLoadEvent::SpawnFailed) => {
                *state = LangLoadState::Unloaded;
                LangLoadEffect::Fallback
            }
            (LangLoadState::Warming, LangLoadEvent::WarmSucceeded) => {
                *state = LangLoadState::Ready;
                LangLoadEffect::UseIcu
            }
            (LangLoadState::Warming, LangLoadEvent::WarmFailed) => {
                *state = LangLoadState::Unavailable;
                LangLoadEffect::Fallback
            }
            (LangLoadState::Ready, _) => LangLoadEffect::UseIcu,
            _ => LangLoadEffect::Fallback,
        }
    }

    /// Lock-free per-language state table (`[AtomicU8; 5]`) for `Th / Lo / Km / My / Ja` plus a
    /// cold-launch gate (`launch_gate`) that defers `icu.dll` loading until after
    /// `first_frame_presented()`.
    pub(crate) struct LangLoadTable {
        slots: [AtomicU8; ComplexLang::COUNT],
        /// Bit 7 (`GATE_OPEN`): set once the first frame has been presented.
        /// Bits 0..5 (`PENDING_MASK`): languages encountered while `GATE_OPEN == 0`.
        launch_gate: AtomicU8,
    }

    impl LangLoadTable {
        const GATE_OPEN: u8 = 1 << 7;
        const PENDING_MASK: u8 = (1 << ComplexLang::COUNT) - 1;

        pub(crate) const fn new() -> Self {
            Self {
                slots: [const { AtomicU8::new(LangLoadState::Unloaded as u8) }; ComplexLang::COUNT],
                launch_gate: AtomicU8::new(0),
            }
        }

        #[cfg(test)]
        pub(crate) fn state(&self, lang: ComplexLang) -> LangLoadState {
            LangLoadState::from_u8(self.slots[lang as usize].load(Ordering::Acquire))
        }

        #[cfg(test)]
        pub(crate) fn pending_mask(&self) -> u8 {
            self.launch_gate.load(Ordering::Acquire) & Self::PENDING_MASK
        }

        /// Records an encounter with `lang`.
        ///
        /// Before the first frame has been presented (`GATE_OPEN == 0`), an `Unloaded` language is
        /// recorded in `launch_gate`'s pending bitmask while keeping its slot `Unloaded` so cold
        /// launch never contends on the Windows DLL loader lock. Once the gate is open, the first
        /// caller claims `Unloaded -> Warming` and receives `SpawnWarmAndFallback`.
        pub(crate) fn encounter(&self, lang: ComplexLang) -> LangLoadEffect {
            let cur = LangLoadState::from_u8(self.slots[lang as usize].load(Ordering::Acquire));
            match cur {
                LangLoadState::Ready => return LangLoadEffect::UseIcu,
                LangLoadState::Warming | LangLoadState::Unavailable => {
                    return LangLoadEffect::Fallback;
                }
                LangLoadState::Unloaded => {}
            }

            let bit = lang.bit();
            let mut gate = self.launch_gate.load(Ordering::Acquire);
            loop {
                if gate & Self::GATE_OPEN != 0 {
                    return self.transition(lang, LangLoadEvent::Encountered);
                }
                if gate & bit != 0 {
                    return LangLoadEffect::Fallback;
                }
                match self.launch_gate.compare_exchange_weak(
                    gate,
                    gate | bit,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return LangLoadEffect::Fallback,
                    Err(observed) => gate = observed,
                }
            }
        }

        /// Opens the cold-launch gate once the first frame is on screen and atomically drains the
        /// bitmask of languages encountered before presentation (zero on pure ASCII/Latin launches
        /// or repeat calls).
        pub(crate) fn mark_first_frame_presented(&self) -> u8 {
            let mut cur = self.launch_gate.load(Ordering::Acquire);
            loop {
                if cur & Self::GATE_OPEN != 0 {
                    return 0;
                }
                match self.launch_gate.compare_exchange_weak(
                    cur,
                    Self::GATE_OPEN,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return cur & Self::PENDING_MASK,
                    Err(observed) => cur = observed,
                }
            }
        }

        /// Applies `event` to `lang`'s slot atomically using [`step_lang_load`]. On the steady
        /// `Ready` / `Warming` / `Unavailable` encounter paths this performs a single `Acquire` load
        /// with zero CAS traffic.
        pub(crate) fn transition(
            &self,
            lang: ComplexLang,
            event: LangLoadEvent,
        ) -> LangLoadEffect {
            let slot = &self.slots[lang as usize];
            let mut cur = LangLoadState::from_u8(slot.load(Ordering::Acquire));
            loop {
                let mut next = cur;
                let effect = step_lang_load(&mut next, event);
                if next == cur {
                    return effect;
                }
                match slot.compare_exchange_weak(
                    cur as u8,
                    next as u8,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return effect,
                    Err(observed) => cur = LangLoadState::from_u8(observed),
                }
            }
        }
    }
}

#[cfg(test)]
mod grapheme_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unix_tests;
