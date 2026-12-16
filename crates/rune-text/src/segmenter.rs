//! Platform word segmentation for complex-script dictionaries and double-click / accessibility
//! word boundaries: `icu.dll` on Windows, `libicucore.A.dylib` on macOS and iOS, `libicu.so` on
//! Android, `libicuuc.so` on Linux/BSD, `Intl.Segmenter` on web, and `rune-unicode`'s pure UAX #29
//! rule-based fallback everywhere else (or when system ICU is unavailable).

mod grapheme;
#[cfg(target_vendor = "apple")]
mod macos;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
mod unix;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
mod web;
#[cfg(target_os = "windows")]
mod win32;

#[doc(hidden)]
pub use grapheme::{
    GraphemeIndices, Graphemes, WordBoundIndices, ceil_grapheme_boundary, floor_grapheme_boundary,
    grapheme_indices, graphemes, next_grapheme_boundary, prev_grapheme_boundary,
    split_word_bound_indices,
};

/// Installs the platform dictionary word segmenter.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn install() {
    win32::install();
}

/// Installs Apple's system ICU (`libicucore.A.dylib`, macOS and iOS) dictionary segmentation.
#[cfg(target_vendor = "apple")]
#[doc(hidden)]
pub fn install() {
    macos::install();
}

/// Installs Unix/Android system ICU (`libicu.so` / `libicuuc.so`) dictionary segmentation.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
#[doc(hidden)]
pub fn install() {
    unix::install();
}

/// Opens Windows' cold-launch `icu.dll` gate after the first frame is on screen and dispatches
/// background warm jobs only for complex-script languages encountered before presentation.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn first_frame_presented() {
    win32::first_frame_presented();
}

/// Installs the browser's `Intl.Segmenter` word segmenter.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[doc(hidden)]
pub fn install() {
    web::install();
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
#[doc(hidden)]
pub fn install() {}

/// Appends OS/browser dictionary word boundaries strictly inside `text` (ascending byte offsets)
/// for a single dictionary language (`th`, `lo`, `km`, `my`, `ja`). Returns `true` when a
/// dictionary backend handled the run (including when it produced zero interior breaks for a
/// single-word run), or `false` when no dictionary backend is available or ready.
#[allow(unused_variables)]
pub(crate) fn dictionary_words(text: &str, language: &str, out: &mut Vec<usize>) -> bool {
    #[cfg(target_os = "windows")]
    { return win32::dictionary_words(text, language, out); }
    #[cfg(target_vendor = "apple")]
    { return macos::dictionary_words(text, language, out); }
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    { return unix::dictionary_words(text, language, out); }
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    { return web::dictionary_words(text, language, out); }
    #[allow(unreachable_code)]
    false
}

/// Where each of `text`'s words ends, in order, ending at `text.len()` (empty for `""`), using
/// the platform ICU / `Intl.Segmenter` backend or `rune-unicode`'s UAX #29 rule-based fallback.
pub fn words(text: &str) -> Vec<usize> {
    #[cfg(target_os = "windows")]
    {
        win32::words(text)
    }
    #[cfg(target_vendor = "apple")]
    {
        macos::words(text)
    }
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    {
        unix::words(text)
    }
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    {
        web::words(text)
    }
    #[cfg(not(any(
        all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"),
        any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"),
    )))]
    {
        rune_unicode::word_break_boundaries(text).filter(|&b| b > 0).collect()
    }
}

/// Word ends of [`words`] with Chromium's tailoring: `.` and `:` split letters (`foo.bar`, `a:b`),
/// while `.` between digits (`1.5`, `1,000.50`) and apostrophes (`can't`) still join.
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

/// Full stop or colon (`MidNumLet`/`MidLetter`) split by Chromium; apostrophes and `·` stay joined.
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
    rune_unicode::word_break_boundaries(words)
        .filter(|&w| w > 0 && w < max_byte && w < 256)
        .map(|w| w as u8)
        .collect()
}

/// Word start character indices (indices into `lengths`, `< 256`) for `text`, where `lengths`
/// partitions `text` into UTF-8 chunks summing to `text.len()`.
#[doc(hidden)]
pub fn word_starts_for_lengths(text: &str, lengths: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte_pos = 0usize;
    let mut char_idx = 0usize;
    for w in rune_unicode::word_break_boundaries(text) {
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
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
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
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
pub(crate) fn is_valid_dictionary_boundary(text: &str, b: usize) -> bool {
    b > 0
        && b < text.len()
        && text.is_char_boundary(b)
        && !marks_only(&text[..b])
        && !no_break_before(&text[b..])
}

#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
fn no_break_before(rest: &str) -> bool {
    use rune_unicode::LineBreakClass as LineBreak;
    rest.chars().next().is_some_and(|c| {
        matches!(
            rune_unicode::line_break_class(c),
            LineBreak::Nonstarter | LineBreak::CombiningMark | LineBreak::ZWJ
        )
    })
}

#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
fn marks_only(s: &str) -> bool {
    s.chars().all(|c| rune_unicode::general_category(c).is_mark())
}

/// Dictionary language code for scripts requiring dictionary word segmentation.
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
fn dictionary_language(script: rune_unicode::Script) -> Option<&'static str> {
    use rune_unicode::Script;
    Some(match script {
        Script::Thai => "th",
        Script::Lao => "lo",
        Script::Khmer => "km",
        Script::Myanmar => "my",
        Script::Han | Script::Hiragana | Script::Katakana => "ja",
        _ => return None,
    })
}

#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
fn continues_run(
    ch: char,
    script: rune_unicode::Script,
    category: rune_unicode::GeneralCategory,
) -> bool {
    matches!(script, rune_unicode::Script::Inherited)
        || category.is_mark()
        || matches!(ch, '\u{200C}' | '\u{200D}' | '\u{30FC}')
}

/// Dictionary language for a character that can start or carry a complex-script dictionary run.
/// Excludes UAX #29 `Numeric` digits (such as Thai/Lao/Khmer/Myanmar digits, preserving WB8 across
/// mixed-script numbers like `1๑2`) and standalone combining marks / format / ZWJ characters
/// (preserving WB4 when they follow a non-complex letter).
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
fn starts_complex_run(
    script: rune_unicode::Script,
    wb: rune_unicode::WordBreak,
) -> Option<&'static str> {
    use rune_unicode::WordBreak;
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
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
pub(crate) fn complex_script_runs(text: &str) -> Vec<(usize, usize, &'static str)> {
    if text.is_ascii() {
        return Vec::new();
    }
    let mut runs = Vec::new();
    let mut open: Option<(usize, &'static str)> = None;
    for (at, ch) in text.char_indices() {
        let props = rune_unicode::lookup(ch);
        let script = props.script();
        let wb = props.word_break();
        if let Some((start, lang)) = open {
            if continues_run(ch, script, props.general_category())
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
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
fn katakana_edge_joins(
    run_slice: &str,
    neighbor: Option<char>,
    from_end: bool,
) -> bool {
    use rune_unicode::{WordBreak, word_break};
    let Some(adj) = neighbor else {
        return false;
    };
    if word_break(adj) != WordBreak::ExtendNumLet {
        return false;
    }
    let edge = if from_end {
        run_slice.chars().rev().find(|&c| {
            !matches!(word_break(c), WordBreak::Extend | WordBreak::Format | WordBreak::ZWJ)
        })
    } else {
        run_slice.chars().next()
    };
    edge.is_some_and(|c| word_break(c) == WordBreak::Katakana)
}

/// Runs `rune-unicode`'s pure UAX #29 word segmenter over `slice`, which honors true
/// `WordBreak::Extend` / `Format` / `ZWJ` attachment (WB4) for `SA` marks such as `U+0E31`.
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
fn segment_rule_slice(slice: &str, mut emit: impl FnMut(usize)) {
    for b in rune_unicode::word_break_boundaries(slice) {
        emit(b);
    }
}

/// Computes UAX #29 word end byte offsets for `text`, running ICU4X's rule-based segmenter only on
/// non-complex gaps (avoiding missing-model log messages on complex runs) and delegating strictly
/// interior boundaries of multi-scalar complex-script runs to `segment_run`. When `segment_run`
/// returns `false`, the run stays intact as a fallback (matching `new_for_non_complex_scripts`).
#[cfg(any(test, any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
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
/// Kept in `segmenter` (compiled on Windows, and under
/// `#[cfg(test)]` on every target) so every state transition is unit-tested cross-platform.
#[cfg(any(test, target_os = "windows"))]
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
        #[cfg(target_os = "windows")]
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
