//! Word and line-break boundaries in Thai, Lao, Khmer, Burmese, Chinese and Japanese from macOS's
//! own `CFStringTokenizer` (`CoreFoundation`, always present in the dyld shared cache): the macOS
//! build links none of ICU4X's complex-script dictionaries (about 3.8 MB: 2.0 MB CJK word data
//! plus 1.8 MB Thai/Lao/Khmer/Burmese word and line data). Parley takes these boundaries for both
//! word breaks inside those runs and line-break opportunities in Thai, Lao, Khmer and Burmese
//! (`parley_engine::dictionary`), and selection / word motion take them from [`words`].
//!
//! Unlike Windows (`win32.rs`, which defers loading `icu.dll` off the UI thread and keeps
//! `parley_engine/line-dictionaries` baked), `CoreFoundation` is already loaded at process start,
//! so `CFStringTokenizer` is synchronously available on the first frame with zero warmup thread.
//! ASCII and non-complex-script inputs stay on ICU4X's lightweight rule-based segmenter without
//! creating a `CFString`. The `segmenter-dictionaries` feature links ICU4X's dictionaries instead.

#![allow(unsafe_code)]

use std::cell::RefCell;

use objc2_core_foundation::{
    CFLocale, CFRange, CFRetained, CFString, CFStringTokenizer, CFStringTokenizerTokenType,
    kCFStringTokenizerUnitWordBoundary,
};

/// Gives Parley macOS's `CFStringTokenizer` word boundaries, once per process.
pub(crate) fn install() {
    parley_engine::dictionary::set_dictionary_segmenter(dictionary_words);
}

/// Appends the word boundaries strictly inside `text` (ascending UTF-8 byte offsets) for one
/// dictionary language (`th`, `lo`, `km`, `my`, or `ja`).
pub(super) fn dictionary_words(text: &str, language: &str, out: &mut Vec<usize>) {
    if text.is_empty() {
        return;
    }
    let Some(bounds) = word_bounds(text, language) else {
        return;
    };
    // CoreFoundation's word-boundary tokenizer can end a token where UAX #14 forbids a line break:
    // after standalone marks with no base letter (U+0E31 U+0308; LineBreakTest 17.0.0, case 14571),
    // and before a non-starter, combining mark or ZWJ (LB9, LB21: U+17D6 U+17D6; 16.0.0, cases
    // 16121 and 16123).
    out.extend(
        bounds
            .into_iter()
            .filter(|&b| super::is_valid_dictionary_boundary(text, b)),
    );
}

/// `text`'s word boundaries as strictly ascending UTF-8 byte offsets past `0`, ending with
/// `text.len()` (empty for empty `text`). ASCII and non-complex scripts run on ICU4X's rule-based
/// segmenter without touching CoreFoundation; complex-script runs delegate their strictly interior
/// boundaries to `CFStringTokenizer` with that script's dictionary locale.
pub(crate) fn words(text: &str) -> Vec<usize> {
    super::words_with_complex_segmenter(text, |run, language, out| {
        let Some(bounds) = word_bounds(run, language) else {
            return false;
        };
        out.extend(bounds);
        true
    })
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum LangSlot {
    Th = 0,
    Lo = 1,
    Km = 2,
    My = 3,
    Ja = 4,
    Root = 5,
}

impl LangSlot {
    const COUNT: usize = 6;

    fn from_language(language: &str) -> Self {
        match language {
            "th" => Self::Th,
            "lo" => Self::Lo,
            "km" => Self::Km,
            "my" => Self::My,
            "ja" => Self::Ja,
            _ => Self::Root,
        }
    }

    fn locale(self) -> Option<CFRetained<CFLocale>> {
        let tag = match self {
            Self::Th => "th",
            Self::Lo => "lo",
            Self::Km => "km",
            Self::My => "my",
            Self::Ja => "ja",
            Self::Root => return CFLocale::system(),
        };
        CFLocale::new(None, Some(&CFString::from_str(tag)))
    }
}

/// Thread-local reusable `CFStringTokenizer` instances (one per dictionary language).
/// `CFStringTokenizer` is not thread-safe; keeping one cache per thread avoids both mutex
/// contention and per-run tokenizer setup while allocating nothing on ASCII-only threads.
struct TokenizerCache {
    empty: CFRetained<CFString>,
    /// `None` = uninitialized; `Some(None)` = CoreFoundation failed to create the tokenizer.
    slots: [Option<Option<CFRetained<CFStringTokenizer>>>; LangSlot::COUNT],
    units: Vec<usize>,
}

impl TokenizerCache {
    fn new() -> Self {
        Self {
            empty: CFString::from_str(""),
            slots: [const { None }; LangSlot::COUNT],
            units: Vec::new(),
        }
    }
}

thread_local! {
    static CACHE: RefCell<Option<TokenizerCache>> = const { RefCell::new(None) };
}

/// macOS `CFStringTokenizer` (`kCFStringTokenizerUnitWordBoundary`) boundaries in `text` for
/// `language`, as strictly ascending UTF-8 byte offsets past `0`. Returns `None` if CoreFoundation
/// could not create a tokenizer for that locale.
fn word_bounds(text: &str, language: &str) -> Option<Vec<usize>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let cf_str = CFString::from_str(text);
    let cf_len = cf_str.length();
    if cf_len <= 0 {
        return Some(Vec::new());
    }
    let max_unit = cf_len as usize;
    let range = CFRange { location: 0, length: cf_len };
    let slot = LangSlot::from_language(language);

    CACHE.with_borrow_mut(|cell| {
        let cache = cell.get_or_insert_with(TokenizerCache::new);
        let entry = &mut cache.slots[slot as usize];
        let tokenizer = match entry {
            Some(existing) => {
                let tokenizer = existing.as_ref()?;
                // SAFETY: `cf_str` is a live `CFString` and `range` covers its exact UTF-16 length.
                unsafe { tokenizer.set_string(Some(&cf_str), range) };
                tokenizer
            }
            None => {
                let locale = slot.locale();
                // SAFETY: `None` selects the default allocator, `cf_str` is a live `CFString`,
                // `range` covers its exact UTF-16 length, and `locale` is a live `CFLocale` (or
                // `None` for automatic locale detection).
                let created = unsafe {
                    CFStringTokenizer::new(
                        None,
                        Some(&cf_str),
                        range,
                        kCFStringTokenizerUnitWordBoundary,
                        locale.as_deref(),
                    )
                };
                entry.insert(created).as_ref()?
            }
        };

        cache.units.clear();
        let mut last = 0usize;
        while tokenizer.advance_to_next_token() != CFStringTokenizerTokenType::None {
            let token = tokenizer.current_token_range();
            if token.location < 0 || token.length <= 0 {
                continue;
            }
            let start = (token.location as usize).min(max_unit);
            let end = start.saturating_add(token.length as usize).min(max_unit);
            if start > last {
                cache.units.push(start);
                last = start;
            }
            if end > last {
                cache.units.push(end);
                last = end;
            }
        }

        // Detach `cf_str` immediately so the thread-local tokenizer retains no caller text.
        // SAFETY: `cache.empty` is a live empty `CFString` and `(0, 0)` is within its bounds.
        unsafe {
            tokenizer.set_string(Some(&cache.empty), CFRange { location: 0, length: 0 });
        }

        Some(super::utf16_to_utf8_offsets(text, &cache.units))
    })
}
