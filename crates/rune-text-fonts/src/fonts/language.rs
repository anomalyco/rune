//! The language an app's text is in. Chinese, Japanese and Korean share the Han characters
//! but draw many of them differently, so the language picks which CJK fonts Han text falls
//! back to, and shaping gets it for the font's locale forms (`locl`). Kana always prefers
//! Japanese fonts, Hangul Korean ones and Bopomofo Traditional Chinese ones, whatever the
//! language.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};


use super::collection::{FamilyId, FontCollection as Collection};
use super::locale::{FallbackKey, Language, Script};

use super::FontState;

static CHOSEN: Mutex<Option<Language>> = Mutex::new(None);
/// Counts changes to `CHOSEN`, so a text system notices one with an atomic load.
static EPOCH: AtomicU64 = AtomicU64::new(0);
/// Count of active [`ThreadLanguageGuard`] overrides across threads so production calls pay a
/// single relaxed atomic load and skip TLS when no thread-local override is installed.
static LOCAL_ACTIVE: AtomicUsize = AtomicUsize::new(0);

struct LocalLanguage {
    active: bool,
    epoch: u64,
    chosen: Option<Language>,
}

rune_core::tls::thread_local! {
    static LOCAL: RefCell<LocalLanguage> = const {
        RefCell::new(LocalLanguage { active: false, epoch: 0, chosen: None })
    };
}

/// Bit distinguishing thread-local language epochs from process-wide [`EPOCH`] values.
const LOCAL_EPOCH_BIT: u64 = 1 << 63;

fn current_epoch_and_choice() -> (u64, Option<Language>) {
    if LOCAL_ACTIVE.load(Ordering::Relaxed) != 0 {
        let local = LOCAL.with_borrow(|l| l.active.then_some((LOCAL_EPOCH_BIT | l.epoch, l.chosen)));
        if let Some(pair) = local {
            return pair;
        }
    }
    let epoch = EPOCH.load(Ordering::Acquire);
    let chosen = *CHOSEN.lock().unwrap_or_else(|e| e.into_inner());
    (epoch, chosen)
}

/// RAII thread-local override for [`set_language`] so parallel tests can exercise
/// `TextSystem::follow_language` and `sync_external_fonts` without mutating process-wide language
/// state on other test threads.
#[doc(hidden)]
pub struct ThreadLanguageGuard {
    prev_active: bool,
    prev_chosen: Option<Language>,
    /// Marks this guard `!Send` and `!Sync` so it always drops on the thread whose TLS it overrode.
    _not_send: std::marker::PhantomData<*const ()>,
}

impl ThreadLanguageGuard {
    /// Installs a thread-local language override initially set to `None` until dropped.
    pub fn new() -> Self {
        LOCAL_ACTIVE.fetch_add(1, Ordering::Relaxed);
        super::families::enter_tls_font_override();
        LOCAL.with_borrow_mut(|l| {
            let prev = Self {
                prev_active: l.active,
                prev_chosen: l.chosen,
                _not_send: std::marker::PhantomData,
            };
            l.active = true;
            l.epoch = l.epoch.wrapping_add(1);
            l.chosen = None;
            prev
        })
    }

    /// Updates this thread's language override identically to [`set_language`].
    pub fn set(&self, tag: Option<&str>) {
        let language = tag.and_then(|tag| Language::parse(tag).ok());
        LOCAL.with_borrow_mut(|l| {
            if l.chosen != language {
                l.chosen = language;
                l.epoch = l.epoch.wrapping_add(1);
            }
        });
    }
}

impl Default for ThreadLanguageGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ThreadLanguageGuard {
    fn drop(&mut self) {
        LOCAL.with_borrow_mut(|l| {
            l.active = self.prev_active;
            l.chosen = self.prev_chosen;
            if self.prev_active {
                l.epoch = l.epoch.wrapping_add(1);
            }
        });
        LOCAL_ACTIVE.fetch_sub(1, Ordering::Relaxed);
        super::families::exit_tls_font_override();
    }
}

/// Sets the language of every text system's text: a BCP 47 tag such as `ja`, `zh-Hans`,
/// `zh-Hant` or `ko`, or `None`. An app passes its interface language. Han text then falls
/// back to that language's fonts (Hiragino Sans, Yu Gothic or Noto Sans CJK JP for `ja`)
/// instead of Chinese ones, and shapes with its locale forms. Text systems drop what they
/// shaped in the old language before their next layout. A tag that doesn't parse counts as
/// none.
pub fn set_language(tag: Option<&str>) {
    let language = tag.and_then(|tag| Language::parse(tag).ok());
    let mut chosen = CHOSEN.lock().unwrap_or_else(|e| e.into_inner());
    if *chosen != language {
        *chosen = language;
        EPOCH.fetch_add(1, Ordering::Release);
        super::families::bump_global_font_epoch();
    }
}

/// The interface language's tag (`set_language`), if one is set.
pub fn chosen_tag() -> Option<String> {
    current_epoch_and_choice().1.map(|l| l.to_string())
}

/// Changes with every new interface language.
#[inline]
pub fn epoch() -> u64 {
    if LOCAL_ACTIVE.load(Ordering::Relaxed) != 0 {
        let local = LOCAL.with_borrow(|l| l.active.then_some(LOCAL_EPOCH_BIT | l.epoch));
        if let Some(ep) = local {
            return ep;
        }
    }
    EPOCH.load(Ordering::Acquire)
}

/// The language `text` shapes and falls back in: Japanese when it has kana, Korean when it has
/// Hangul, Traditional Chinese when it has Bopomofo (each a script only that language writes),
/// so its Han characters take that language's forms and font whatever the interface language,
/// and one Japanese sentence never mixes a Chinese font's 設定 with a Japanese one's を開く.
/// Otherwise the interface language `chosen`; Han text under an interface that isn't Chinese,
/// Japanese or Korean takes Simplified Chinese, as Chromium's Han default is. One scan, ASCII
/// skipped at once.
pub fn of_text(text: &str, chosen: Option<Language>) -> Option<Language> {
    if text.is_ascii() {
        return chosen;
    }
    of_text_non_ascii(text, chosen)
}

/// Like [`of_text`] for callers that have already confirmed `text` is non-ASCII.
pub fn of_text_non_ascii(text: &str, chosen: Option<Language>) -> Option<Language> {
    let mut han = 0usize;
    let mut hira = 0usize;
    let mut kata = 0usize;
    let mut other_tag: Option<&'static [u8]> = None;
    let mut kana_before_other = false;
    for ch in text.chars() {
        match ch as u32 {
            0x3041..=0x309F => {
                if other_tag.is_none() && hira == 0 && kata == 0 {
                    kana_before_other = true;
                }
                hira += 1;
            }
            0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => {
                if other_tag.is_none() && hira == 0 && kata == 0 {
                    kana_before_other = true;
                }
                kata += 1;
            }
            0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF => {
                other_tag.get_or_insert(b"ko");
            }
            0x3100..=0x312F | 0x31A0..=0x31BF => {
                other_tag.get_or_insert(b"zh-TW");
            }
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF => {
                han += 1;
            }
            _ => {}
        }
    }
    let kana = hira + kata;
    // Kana glyphs already fall back to Japanese fonts through their own `Hira` and `Kana` script
    // keys. Only switch the whole run's Han fallback to `ja` when kana makes up a meaningful share
    // of the CJK text (or there is no Han), so an isolated kana inside a Chinese paragraph does
    // not flip every surrounding Han glyph to a Japanese font.
    let is_ja = kana > 0
        && (han == 0
            || (hira > 0 && kana.saturating_mul(4) >= han)
            || (hira == 0 && kata.saturating_mul(2) >= han));
    let tag = if is_ja && (kana_before_other || other_tag.is_none()) {
        Some(b"ja" as &[u8])
    } else {
        other_tag
    };
    let cjk = |l: &Language| matches!(l.language(), "ja" | "ko" | "zh");
    let tag = match tag {
        // The chosen language already writes that script (a `ja` interface for kana): its tag.
        Some(tag) if chosen.is_some_and(|c| c.language().as_bytes() == &tag[..2]) => return chosen,
        Some(tag) => tag,
        None if han > 0 && !chosen.as_ref().is_some_and(cjk) => b"zh-CN",
        None => return chosen,
    };
    static TAGS: std::sync::OnceLock<[Option<Language>; 4]> = std::sync::OnceLock::new();
    let [ja, ko, tw, cn] = TAGS.get_or_init(|| ["ja", "ko", "zh-TW", "zh-CN"].map(|t| Language::parse(t).ok()));
    match tag {
        b"ja" => *ja,
        b"ko" => *ko,
        b"zh-TW" => *tw,
        _ => *cn,
    }
}

/// Per-paragraph language detection for multi-paragraph text, writing coalesced
/// `(byte_range, language)` overrides into caller-provided `out` and returning the default
/// layout language.
///
/// Detecting per paragraph (split on `\n`, `\r`, or `\u{2029}`, keeping `\r\n` as one break)
/// prevents a single Japanese kana or Korean Hangul character in one paragraph from hijacking Han
/// glyph selection in separate Simplified or Traditional Chinese paragraphs.
pub fn paragraph_languages_into(
    text: &str,
    chosen: Option<Language>,
    out: &mut Vec<(std::ops::Range<usize>, Option<Language>)>,
) -> Option<Language> {
    out.clear();
    if text.is_ascii() {
        return chosen;
    }
    if !text.contains(['\n', '\r', '\u{2029}']) {
        return of_text_non_ascii(text, chosen);
    }
    let mut default: Option<Option<Language>> = None;
    let bytes = text.as_bytes();
    let mut start = 0usize;
    while start < text.len() {
        let rest = &text[start..];
        let end = match rest.find(['\n', '\r', '\u{2029}']) {
            Some(rel) => {
                let mut e = start + rel + rest[rel..].chars().next().map_or(1, char::len_utf8);
                if bytes[start + rel] == b'\r' && bytes.get(e) == Some(&b'\n') {
                    e += 1;
                }
                e
            }
            None => text.len(),
        };
        let lang = of_text(&text[start..end], chosen);
        let base = *default.get_or_insert(lang);
        if lang != base {
            match out.last_mut() {
                Some((last, prev)) if last.end == start && *prev == lang => last.end = end,
                _ => out.push((start..end, lang)),
            }
        }
        start = end;
    }
    default.unwrap_or(chosen)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn paragraph_languages(
    text: &str,
    chosen: Option<Language>,
) -> (Option<Language>, Vec<(std::ops::Range<usize>, Option<Language>)>) {
    let mut overrides = Vec::new();
    let default = paragraph_languages_into(text, chosen, &mut overrides);
    (default, overrides)
}
impl FontState {
    /// The language this text system shapes in.
    pub fn language(&self) -> Option<Language> {
        self.language
    }

    /// The active language tag for this text system: [`set_language`]'s latest choice when it
    /// changed since this text system last shaped, else [`Self::language`].
    #[doc(hidden)]
    pub fn current_language(&self) -> Option<Language> {
        if !self.isolated && epoch() != self.language_epoch {
            current_epoch_and_choice().1
        } else {
            self.language
        }
    }

    /// Shapes in `language` from now on, dropping layouts shaped in another. False, dropping
    /// nothing, when it already does.
    pub fn set_language(&mut self, language: Option<Language>) -> bool {
        if self.language == language {
            return false;
        }
        self.language = language;
        self.drop_shaped();
        true
    }

    /// Takes up the language [`set_language`] chose since this text system last looked.
    pub fn follow_language(&mut self) {
        if self.isolated {
            return;
        }
        if epoch() == self.language_epoch {
            return;
        }
        let (ep, chosen) = current_epoch_and_choice();
        self.language_epoch = ep;
        self.set_language(chosen);
    }
}

/// A CJK writing system: the parts of the names of the font families that draw it, most
/// preferred first, and of families that match those but draw another.
pub struct Writing {
    families: &'static [&'static str],
    not: &'static [&'static str],
}

pub const JAPANESE: Writing = Writing {
    families: &["Hiragino Sans", "Hiragino Kaku Gothic", "ヒラギノ角ゴ", "Yu Gothic", "Meiryo", "CJK JP", "Noto Sans JP", "Source Han Sans JP"],
    // Hiragino Sans GB is Simplified Chinese despite sharing the "Hiragino Sans" prefix.
    not: &["Hiragino Sans GB", " GB"],
};
pub const KOREAN: Writing = Writing {
    families: &["SD Gothic", "Malgun", "CJK KR", "Noto Sans KR", " KR", "AppleGothic", "Nanum"],
    not: &[],
};
pub const SIMPLIFIED: Writing = Writing {
    families: &[
        "PingFang UI SC",
        "PingFang SC",
        "Microsoft YaHei",
        "CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
    ],
    not: &[],
};
pub const TRADITIONAL: Writing = Writing {
    #[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
    families: &[
        "PingFang UI TC",
        "PingFang TC",
        "PingFang UI SC",
        "PingFang SC",
        "Microsoft JhengHei",
        "CJK TC",
        "Noto Sans TC",
        "Source Han Sans TC",
        "Heiti TC",
        "Microsoft YaHei",
        "CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
    ],
    #[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
    families: &[
        "PingFang UI TC",
        "PingFang TC",
        "Microsoft JhengHei",
        "CJK TC",
        "Noto Sans TC",
        "Source Han Sans TC",
        "Heiti TC",
        "PingFang UI SC",
        "PingFang SC",
        "Microsoft YaHei",
        "CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
    ],
    not: &[],
};
pub const HONG_KONG: Writing = Writing {
    #[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
    families: &[
        "PingFang UI HK",
        "PingFang HK",
        "PingFang UI TC",
        "PingFang TC",
        "PingFang UI SC",
        "PingFang SC",
        "CJK HK",
        "Noto Sans HK",
        "Source Han Sans HC",
        "Microsoft JhengHei",
        "CJK TC",
        "Noto Sans TC",
        "Source Han Sans TC",
        "Heiti TC",
        "Microsoft YaHei",
        "CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
    ],
    #[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
    families: &[
        "PingFang UI HK",
        "PingFang HK",
        "CJK HK",
        "Noto Sans HK",
        "Source Han Sans HC",
        "PingFang UI TC",
        "PingFang TC",
        "Microsoft JhengHei",
        "CJK TC",
        "Noto Sans TC",
        "Source Han Sans TC",
        "Heiti TC",
        "PingFang UI SC",
        "PingFang SC",
        "Microsoft YaHei",
        "CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
    ],
    not: &[],
};
pub const MACAU: Writing = Writing {
    #[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
    families: &[
        "PingFang UI MO",
        "PingFang MO",
        "PingFang UI TC",
        "PingFang TC",
        "PingFang UI SC",
        "PingFang SC",
        "Microsoft JhengHei",
        "CJK TC",
        "Noto Sans TC",
        "Source Han Sans TC",
        "Heiti TC",
        "Microsoft YaHei",
        "CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
    ],
    #[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
    families: &[
        "PingFang UI MO",
        "PingFang MO",
        "PingFang UI TC",
        "PingFang TC",
        "Microsoft JhengHei",
        "CJK TC",
        "Noto Sans TC",
        "Source Han Sans TC",
        "Heiti TC",
        "PingFang UI SC",
        "PingFang SC",
        "Microsoft YaHei",
        "CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
    ],
    not: &[],
};

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    if needle.is_ascii() {
        haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    } else {
        haystack.contains(needle)
    }
}

/// Where `name` stands in `writing`'s preference, if it draws it.
pub fn draws(writing: &Writing, name: &str) -> Option<usize> {
    if writing.not.iter().any(|part| contains_ascii_ci(name, part)) {
        return None;
    }
    writing.families.iter().position(|part| contains_ascii_ci(name, part))
}

/// `names` reordered for `writing`: its families first, in its order of preference, then
/// the rest as they were.
pub fn order(names: &[Option<String>], writing: &Writing) -> Vec<usize> {
    let mut preferred: Vec<(usize, usize)> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| Some((draws(writing, name.as_deref()?)?, i)))
        .collect();
    // Each index `i` is unique, so the pair order is total: unstable is exact.
    rune_core::sort::small_sort_unstable_by(&mut preferred, |a, b| a < b);
    let mut taken = vec![false; names.len()];
    let mut out: Vec<usize> = Vec::with_capacity(names.len());
    out.extend(preferred.into_iter().map(|(_, i)| {
        taken[i] = true;
        i
    }));
    // O(n) membership mask instead of an O(n^2) `out.contains` scan per name.
    out.extend((0..names.len()).filter(|&i| !taken[i]));
    out
}

/// Sets `fallbacks` (every CJK font, in load order) as each CJK script's, ordered for the
/// writing each script and language implies: Han by language (Simplified Chinese when none),
/// kana for Japanese, Hangul for Korean, Bopomofo for Traditional Chinese.
///
/// Returns `true` when any previously non-empty fallback list was reordered, shortened, or had an
/// entry inserted ahead of an existing entry (`!next.starts_with(&prev)`), and `false` for
/// first-time registrations and pure tail appends.
pub fn register(collection: &mut Collection, fallbacks: &[FamilyId]) -> bool {
    let names: Vec<Option<String>> = fallbacks.iter().map(|id| collection.family_name(*id).map(|s| s.to_string())).collect();
    let ordered = |writing: &Writing| order(&names, writing).into_iter().map(|i| fallbacks[i]).collect::<Vec<_>>();
    let mut reordered = false;
    let mut add = |script: &[u8; 4], locale: Option<&str>, writing: &Writing| {
        let locale = locale.and_then(|tag| Language::parse(tag).ok());
        let key = FallbackKey::new(Script::from_bytes(*script), locale.as_ref());
        let prev = collection.fallback_families(key);
        let next = ordered(writing);
        let changed_prefix = !prev.is_empty() && !next.starts_with(&prev);
        if collection.set_fallbacks(key, next) && changed_prefix {
            reordered = true;
        }
    };
    // `zh-CN` is Han's default key, the one text with no language uses.
    add(b"Hani", None, &SIMPLIFIED);
    add(b"Hani", Some("zh-SG"), &SIMPLIFIED);
    add(b"Hani", Some("ja"), &JAPANESE);
    add(b"Hani", Some("ko"), &KOREAN);
    add(b"Hani", Some("zh-TW"), &TRADITIONAL);
    add(b"Hani", Some("zh-HK"), &HONG_KONG);
    add(b"Hani", Some("zh-MO"), &MACAU);
    add(b"Hira", None, &JAPANESE);
    add(b"Kana", None, &JAPANESE);
    add(b"Hang", None, &KOREAN);
    add(b"Bopo", None, &TRADITIONAL);
    reordered
}
