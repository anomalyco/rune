//! Platform word segmentation for Parley dictionaries and double-click / accessibility word
//! boundaries: `icu.dll` on Windows and `libicucore.A.dylib` on macOS (unless
//! `segmenter-dictionaries` is enabled), `Intl.Segmenter` on web, and ICU4X's compiled
//! dictionaries on Linux, iOS and Android.

#[cfg(all(target_os = "macos", not(feature = "segmenter-dictionaries")))]
mod macos;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
mod win32;

/// Installs the platform dictionary word segmenter into Parley.
#[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
#[doc(hidden)]
pub fn install() {
    win32::install();
}

/// Installs macOS's system ICU (`libicucore.A.dylib`) dictionary segmenter into Parley.
#[cfg(all(target_os = "macos", not(feature = "segmenter-dictionaries")))]
#[doc(hidden)]
pub fn install() {
    macos::install();
}

/// Wakes Windows' deferred `icu.dll` warmup thread once the first frame is on screen.
#[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
#[doc(hidden)]
pub fn first_frame_presented() {
    win32::first_frame_presented();
}

/// Installs the browser's `Intl.Segmenter` word segmenter into Parley.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub fn install() {
    web::install();
}

/// Where each of `text`'s words ends, in order, the last at `text.len()` (empty for empty `text`):
/// ICU4X's dictionaries on Linux/iOS/Android (or when `segmenter-dictionaries` is enabled), the
/// browser's (`Intl.Segmenter`) on web, Windows' own (`icu.dll`) on Windows, and system ICU
/// (`libicucore.A.dylib`) on macOS.
#[doc(hidden)]
pub fn words(text: &str) -> Vec<usize> {
    #[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
    {
        win32::words(text)
    }
    #[cfg(all(target_os = "macos", not(feature = "segmenter-dictionaries")))]
    {
        macos::words(text)
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        web::words(text)
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_os = "unknown"),
        all(any(target_os = "windows", target_os = "macos"), not(feature = "segmenter-dictionaries")),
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
        if byte_pos == w && char_idx < lengths.len() && char_idx < 256 {
            out.push(char_idx as u8);
        }
    }
    out
}

/// Converts ascending UTF-16 code-unit offsets into strictly ascending UTF-8 byte offsets in
/// `text`. Offsets landing inside a surrogate pair, duplicates, and offsets past `text` are skipped.
#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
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
#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
pub(crate) fn is_valid_dictionary_boundary(text: &str, b: usize) -> bool {
    b > 0
        && b < text.len()
        && text.is_char_boundary(b)
        && !marks_only(&text[..b])
        && !no_break_before(&text[b..])
}

#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
fn no_break_before(rest: &str) -> bool {
    use icu_properties::{CodePointMapData, props::LineBreak};
    rest.chars().next().is_some_and(|c| {
        matches!(
            CodePointMapData::<LineBreak>::new().get(c),
            LineBreak::Nonstarter | LineBreak::CombiningMark | LineBreak::ZWJ
        )
    })
}

#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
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
#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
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

#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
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

/// Contiguous `(start, end, language)` byte ranges in `text` whose scripts need a dictionary.
/// Callers skip invoking the dictionary segmenter on single-scalar runs since they have no
/// strictly interior boundary.
#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
pub(crate) fn complex_script_runs(text: &str) -> Vec<(usize, usize, &'static str)> {
    use icu_properties::{CodePointMapData, props::{GeneralCategory, Script}};
    if text.is_ascii() {
        return Vec::new();
    }
    let scripts = CodePointMapData::<Script>::new();
    let categories = CodePointMapData::<GeneralCategory>::new();
    let mut runs = Vec::new();
    let mut open: Option<(usize, &'static str)> = None;
    for (at, ch) in text.char_indices() {
        let script = scripts.get(ch);
        if let Some((start, lang)) = open {
            if continues_run(ch, script, categories.get(ch))
                || dictionary_language(script) == Some(lang)
            {
                continue;
            }
            runs.push((start, at, lang));
        }
        open = dictionary_language(script).map(|lang| (at, lang));
    }
    if let Some((start, lang)) = open {
        runs.push((start, text.len(), lang));
    }
    runs
}

/// Whether `slice` joins with an adjacent `ExtendNumLet` character (such as `_`) under UAX #29
/// rules WB4 + WB13a/WB13b (`Katakana × ExtendNumLet` / `ExtendNumLet × Katakana`).
#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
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

/// Computes UAX #29 word end byte offsets for `text`, running ICU4X's rule-based segmenter only on
/// non-complex gaps (avoiding missing-model log messages on complex runs) and delegating strictly
/// interior boundaries of multi-scalar complex-script runs to `segment_run`. When `segment_run`
/// returns `false`, the run stays intact as a fallback (matching `new_for_non_complex_scripts`).
#[cfg(any(test, all(target_os = "macos", not(feature = "segmenter-dictionaries"))))]
pub(crate) fn words_with_complex_segmenter(
    text: &str,
    mut segment_run: impl FnMut(&str, &'static str, &mut Vec<usize>) -> bool,
) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    let rule_seg = const {
        icu_segmenter::WordSegmenter::new_for_non_complex_scripts(
            icu_segmenter::options::WordBreakInvariantOptions::default(),
        )
    };
    let runs = complex_script_runs(text);
    if runs.is_empty() {
        return rule_seg.segment_str(text).filter(|&b| b > 0).collect();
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
            for b in rule_seg.segment_str(gap) {
                if b == 0 || (join_before && b == gap.len()) {
                    continue;
                }
                push_ascending(&mut out, cursor + b);
            }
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
        for b in rule_seg.segment_str(tail) {
            if b > 0 {
                push_ascending(&mut out, cursor + b);
            }
        }
    }
    if out.last() != Some(&text.len()) {
        out.push(text.len());
    }
    out
}

#[cfg(test)]
mod tests;
