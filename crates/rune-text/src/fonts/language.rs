//! The language an app's text is in. Chinese, Japanese and Korean share the Han characters
//! but draw many of them differently, so the language picks which CJK fonts Han text falls
//! back to, and shaping gets it for the font's locale forms (`locl`). Kana always prefers
//! Japanese fonts, Hangul Korean ones and Bopomofo Traditional Chinese ones, whatever the
//! language.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use parley::fontique::{Collection, FallbackKey, FamilyId, Language, Script};

use crate::TextSystem;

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

thread_local! {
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
    let epoch = EPOCH.load(Ordering::Relaxed);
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
}

impl ThreadLanguageGuard {
    /// Installs a thread-local language override initially set to `None` until dropped.
    pub fn new() -> Self {
        LOCAL_ACTIVE.fetch_add(1, Ordering::Relaxed);
        LOCAL.with_borrow_mut(|l| {
            let prev = Self { prev_active: l.active, prev_chosen: l.chosen };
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
        EPOCH.fetch_add(1, Ordering::Relaxed);
    }
}

/// The interface language's tag (`set_language`), if one is set.
pub(super) fn chosen_tag() -> Option<String> {
    current_epoch_and_choice().1.map(|l| l.to_string())
}

/// Changes with every new interface language.
pub(super) fn epoch() -> u64 {
    if LOCAL_ACTIVE.load(Ordering::Relaxed) != 0 {
        let local = LOCAL.with_borrow(|l| l.active.then_some(LOCAL_EPOCH_BIT | l.epoch));
        if let Some(ep) = local {
            return ep;
        }
    }
    EPOCH.load(Ordering::Relaxed)
}

/// The language `text` shapes and falls back in: Japanese when it has kana, Korean when it has
/// Hangul, Traditional Chinese when it has Bopomofo (each a script only that language writes),
/// so its Han characters take that language's forms and font whatever the interface language,
/// and one Japanese sentence never mixes a Chinese font's 設定 with a Japanese one's を開く.
/// Otherwise the interface language `chosen`; Han text under an interface that isn't Chinese,
/// Japanese or Korean takes Simplified Chinese, as Chromium's Han default is. One scan, ASCII
/// skipped at once.
pub(crate) fn of_text(text: &str, chosen: Option<Language>) -> Option<Language> {
    if text.is_ascii() {
        return chosen;
    }
    let mut han = false;
    let tag = text.chars().find_map(|ch| match ch as u32 {
        0x3041..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => Some(b"ja" as &[u8]),
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF => Some(b"ko"),
        0x3100..=0x312F | 0x31A0..=0x31BF => Some(b"zh-TW"),
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF => { han = true; None }
        _ => None,
    });
    let cjk = |l: &Language| matches!(l.language(), "ja" | "ko" | "zh");
    let tag = match tag {
        // The chosen language already writes that script (a `ja` interface for kana): its tag.
        Some(tag) if chosen.is_some_and(|c| c.language().as_bytes() == &tag[..2]) => return chosen,
        Some(tag) => tag,
        None if han && !chosen.as_ref().is_some_and(cjk) => b"zh-CN",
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

/// Per-paragraph language detection for multi-paragraph text.
///
/// Returns `(default_language, overrides)` where `default_language` applies to the whole layout
/// and `overrides` holds coalesced `(byte_range, language)` spans for paragraphs whose detected
/// script language differs from `default_language`. Single-paragraph and ASCII texts return an
/// empty `overrides` vector with zero allocations.
///
/// Detecting per paragraph (split on `\n`, `\r`, or `\u{2029}`, keeping `\r\n` as one break)
/// prevents a single Japanese kana or Korean Hangul character in one paragraph from hijacking Han
/// glyph selection in separate Simplified or Traditional Chinese paragraphs.
pub(crate) fn paragraph_languages(
    text: &str,
    chosen: Option<Language>,
) -> (Option<Language>, Vec<(std::ops::Range<usize>, Option<Language>)>) {
    if text.is_ascii() {
        return (chosen, Vec::new());
    }
    if !text.contains(['\n', '\r', '\u{2029}']) {
        return (of_text(text, chosen), Vec::new());
    }
    let mut default: Option<Option<Language>> = None;
    let mut overrides: Vec<(std::ops::Range<usize>, Option<Language>)> = Vec::new();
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
            match overrides.last_mut() {
                Some((last, prev)) if last.end == start && *prev == lang => last.end = end,
                _ => overrides.push((start..end, lang)),
            }
        }
        start = end;
    }
    (default.unwrap_or(chosen), overrides)
}
impl TextSystem {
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
    pub(crate) fn follow_language(&mut self) {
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
struct Writing {
    families: &'static [&'static str],
    not: &'static [&'static str],
}

const JAPANESE: Writing = Writing {
    families: &["Hiragino Sans", "Hiragino Kaku Gothic", "ヒラギノ角ゴ", "Yu Gothic", "Meiryo", "CJK JP", "Noto Sans JP", "Source Han Sans JP"],
    // Hiragino Sans GB is Simplified Chinese despite sharing the "Hiragino Sans" prefix.
    not: &["Hiragino Sans GB", " GB"],
};
const KOREAN: Writing = Writing {
    families: &["SD Gothic", "Malgun", "CJK KR", "Noto Sans KR", " KR", "AppleGothic", "Nanum"],
    not: &[],
};
const SIMPLIFIED: Writing = Writing {
    families: &["PingFang SC", "Microsoft YaHei", "CJK SC", "Noto Sans SC", "Source Han Sans SC", "Hiragino Sans GB"],
    not: &[],
};
const TRADITIONAL: Writing = Writing {
    families: &["PingFang TC", "Microsoft JhengHei", "CJK TC", "Noto Sans TC", "Source Han Sans TC"],
    not: &[],
};
const HONG_KONG: Writing = Writing {
    families: &["PingFang HK", "CJK HK", "Noto Sans HK", "Source Han Sans HC", "PingFang TC", "Microsoft JhengHei", "CJK TC", "Noto Sans TC"],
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
fn draws(writing: &Writing, name: &str) -> Option<usize> {
    if writing.not.iter().any(|part| contains_ascii_ci(name, part)) {
        return None;
    }
    writing.families.iter().position(|part| contains_ascii_ci(name, part))
}

/// `names` reordered for `writing`: its families first, in its order of preference, then
/// the rest as they were.
fn order(names: &[Option<String>], writing: &Writing) -> Vec<usize> {
    let mut preferred: Vec<(usize, usize)> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| Some((draws(writing, name.as_deref()?)?, i)))
        .collect();
    // Each index `i` is unique, so the pair order is total: unstable is exact.
    preferred.sort_unstable();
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
pub(super) fn register(collection: &mut Collection, fallbacks: &[FamilyId]) {
    let names: Vec<Option<String>> = fallbacks.iter().map(|id| collection.family_name(*id).map(str::to_owned)).collect();
    let ordered = |writing: &Writing| order(&names, writing).into_iter().map(|i| fallbacks[i]).collect::<Vec<_>>();
    let mut add = |script: &[u8; 4], locale: Option<&str>, writing: &Writing| {
        let locale = locale.and_then(|tag| Language::parse(tag).ok());
        collection.set_fallbacks(FallbackKey::new(Script::from_bytes(*script), locale.as_ref()), ordered(writing).into_iter());
    };
    // `zh-CN` is Han's default key, the one text with no language uses.
    add(b"Hani", None, &SIMPLIFIED);
    add(b"Hani", Some("zh-SG"), &SIMPLIFIED);
    add(b"Hani", Some("ja"), &JAPANESE);
    add(b"Hani", Some("ko"), &KOREAN);
    add(b"Hani", Some("zh-TW"), &TRADITIONAL);
    add(b"Hani", Some("zh-HK"), &HONG_KONG);
    add(b"Hani", Some("zh-MO"), &HONG_KONG);
    add(b"Hira", None, &JAPANESE);
    add(b"Kana", None, &JAPANESE);
    add(b"Hang", None, &KOREAN);
    add(b"Bopo", None, &TRADITIONAL);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &[&str]) -> Vec<Option<String>> {
        names.iter().map(|name| Some((*name).to_owned())).collect()
    }

    /// Each language's fonts come first, in its order, and the rest keep theirs.
    #[test]
    fn fallback_order_follows_the_language() {
        let mac = named(&["PingFang SC", "PingFang TC", "PingFang HK", "Hiragino Sans GB", "Hiragino Sans", "Apple SD Gothic Neo"]);
        assert_eq!(order(&mac, &JAPANESE)[0], 4, "Hiragino Sans, not Hiragino Sans GB");
        assert_eq!(order(&mac, &KOREAN)[0], 5);
        assert_eq!(order(&mac, &SIMPLIFIED)[..2], [0, 3]);
        assert_eq!(order(&mac, &TRADITIONAL)[0], 1);
        assert_eq!(order(&mac, &HONG_KONG)[..2], [2, 1]);
        let windows = named(&["Microsoft YaHei", "Yu Gothic", "Meiryo", "Malgun Gothic", "Microsoft JhengHei"]);
        assert_eq!(order(&windows, &JAPANESE), [1, 2, 0, 3, 4]);
        assert_eq!(order(&windows, &KOREAN)[0], 3);
        assert_eq!(order(&windows, &TRADITIONAL)[0], 4);
        let linux = named(&["Noto Sans CJK SC", "Noto Sans CJK TC", "Noto Sans CJK HK", "Noto Sans CJK JP", "Noto Sans CJK KR"]);
        assert_eq!(order(&linux, &JAPANESE)[0], 3);
        assert_eq!(order(&linux, &KOREAN)[0], 4);
        assert_eq!(order(&linux, &SIMPLIFIED)[0], 0);
        assert_eq!(order(&linux, &TRADITIONAL)[0], 1);
        assert_eq!(order(&linux, &HONG_KONG)[0], 2);
        // A family with no name keeps its place among the rest.
        assert_eq!(order(&[None, Some("Yu Gothic".into())], &JAPANESE), [1, 0]);
    }

    /// macOS's Hiragino Sans GB (any casing or weight suffix) classifies as Simplified Chinese,
    /// never as Japanese despite sharing the "Hiragino Sans" prefix.
    #[test]
    fn hiragino_sans_gb_classifies_as_simplified_chinese_not_japanese() {
        for name in ["Hiragino Sans GB", "Hiragino Sans GB W3", "hiragino sans gb"] {
            assert_eq!(draws(&JAPANESE, name), None, "{name} must not match JAPANESE");
            assert!(draws(&SIMPLIFIED, name).is_some(), "{name} must match SIMPLIFIED");
        }
        assert!(draws(&JAPANESE, "Hiragino Sans").is_some());
        assert!(draws(&JAPANESE, "hiragino sans").is_some());
    }

    /// Setting the language it already shapes in changes nothing.
    #[test]
    fn a_text_system_changes_language_once() {
        let _lang = ThreadLanguageGuard::new();
        let mut ts = TextSystem::default();
        // Sync `ts.language_epoch` with the active `ThreadLanguageGuard` before setting `ja`.
        ts.follow_language();
        let ja = Language::parse("ja").ok();
        assert!(ts.set_language(ja));
        assert!(!ts.set_language(ja));
        assert_eq!(ts.language(), ja);
        assert_eq!(ts.current_language(), ja);
    }

    /// A kana or Hangul paragraph must not hijack Han locale detection for separate Chinese
    /// paragraphs under `zh`, `zh-Hant`, or `en`.
    #[test]
    fn mixed_script_paragraphs_isolate_han_language() {
        let ja = Language::parse("ja").ok();
        let ko = Language::parse("ko").ok();
        let zh = Language::parse("zh").ok();
        let zht = Language::parse("zh-Hant").ok();
        let zh_cn = Language::parse("zh-CN").ok();
        let en = Language::parse("en").ok();

        let text = "日本語のテスト\n\n繁體中文：直骨角次令海\n\n한국어 漢字";
        let zh_start = text.find("繁體中文").unwrap();
        let ko_start = text.find("한국어").unwrap();

        let lang_at = |default: Option<Language>, overrides: &[(std::ops::Range<usize>, Option<Language>)], byte: usize| {
            overrides
                .iter()
                .find(|(r, _)| r.contains(&byte))
                .map_or(default, |(_, l)| *l)
        };

        // Under Traditional Chinese (`zh-Hant`), only the kana paragraph becomes `ja`; the Han
        // paragraph stays `zh-Hant` and the Hangul paragraph becomes `ko`.
        let (def, ovs) = paragraph_languages(text, zht);
        assert_eq!(lang_at(def, &ovs, 0), ja);
        assert_eq!(lang_at(def, &ovs, zh_start), zht);
        assert_eq!(lang_at(def, &ovs, ko_start), ko);

        // Under Simplified Chinese (`zh`), the Han paragraph stays `zh`.
        let (def, ovs) = paragraph_languages(text, zh);
        assert_eq!(lang_at(def, &ovs, 0), ja);
        assert_eq!(lang_at(def, &ovs, zh_start), zh);
        assert_eq!(lang_at(def, &ovs, ko_start), ko);

        // Under English (`en`), the Han-only paragraph falls back to `zh-CN`, not `ja`.
        let (def, ovs) = paragraph_languages(text, en);
        assert_eq!(lang_at(def, &ovs, 0), ja);
        assert_eq!(lang_at(def, &ovs, zh_start), zh_cn);
        assert_eq!(lang_at(def, &ovs, ko_start), ko);

        // Lone CR (`\r`) splits paragraphs just like `\n` so kana before `\r` never selects
        // Japanese forms for Han after `\r`.
        let cr_text = "日本語のテスト\r繁體中文：直骨角次令海\r한국어 漢字";
        let cr_zh = cr_text.find("繁體中文").unwrap();
        let cr_ko = cr_text.find("한국어").unwrap();
        let (def, ovs) = paragraph_languages(cr_text, zht);
        assert_eq!(lang_at(def, &ovs, 0), ja);
        assert_eq!(lang_at(def, &ovs, cr_zh), zht);
        assert_eq!(lang_at(def, &ovs, cr_ko), ko);
        let (def, ovs) = paragraph_languages(cr_text, en);
        assert_eq!(lang_at(def, &ovs, 0), ja);
        assert_eq!(lang_at(def, &ovs, cr_zh), zh_cn);
        assert_eq!(lang_at(def, &ovs, cr_ko), ko);

        // CRLF (`\r\n`) stays one atomic break with no spurious override on the `\n` byte.
        let (def, ovs) = paragraph_languages("日本語のテスト\r\n日本語のテスト", zht);
        assert_eq!(def, ja);
        assert!(ovs.is_empty());

        // Single-paragraph Japanese sentence stays unified with zero overrides.
        let (def, ovs) = paragraph_languages("設定を開く", zht);
        assert_eq!(def, ja);
        assert!(ovs.is_empty());
    }
    /// End-to-end shaping: a Japanese kana paragraph above a Traditional Chinese Han paragraph
    /// must keep the Japanese paragraph on a Japanese CJK family while shaping the Chinese
    /// paragraph with the Traditional Chinese family.
    #[test]
    fn multi_paragraph_shaping_isolates_japanese_and_traditional_chinese_han() {
        use std::sync::Arc;

        use parley::PositionedLayoutItem;
        use parley::fontique::Blob;
        use rune_core::tok::TextStyle;
        use skrifa::MetadataProvider;
        use skrifa::string::StringId;

        let shared = ['日', '本', '語', 'の', '直', '骨', '角'];
        let jp_bytes = crate::fonts::system_fonts::tests::make_test_font("Hiragino Sans", &shared, false);
        let tc_bytes = crate::fonts::system_fonts::tests::make_test_font("PingFang TC", &shared, false);

        // Isolate from global language mutations and OS CJK discovery (e.g. macOS Hiragino Sans GB).
        let mut ts = TextSystem::with_config(
            crate::FontConfig::new()
                .families("Inter", "Inter")
                .system_fonts(false)
                .language("zh-Hant"),
        );
        let jp_blob = Blob::new(Arc::new(jp_bytes));
        let tc_blob = Blob::new(Arc::new(tc_bytes));
        let mut ids = crate::fonts::system_fonts::register_blob(&mut ts.font_cx.collection, &mut ts.family_aliases, jp_blob);
        ids.extend(crate::fonts::system_fonts::register_blob(&mut ts.font_cx.collection, &mut ts.family_aliases, tc_blob));
        register(&mut ts.font_cx.collection, &ids);

        let text = "日本語の\n直骨角";
        let layout = ts.layout_rich(text, &[], TextStyle::new(14.0, 400.0), 2.0, None);

        let mut para1_fam = None;
        let mut para2_fam = None;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                let slice = &text[run.text_range()];
                let font = run.font();
                let fam = skrifa::FontRef::from_index(font.data.as_ref(), font.index)
                    .ok()
                    .and_then(|f| f.localized_strings(StringId::FAMILY_NAME).english_or_first())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if slice.contains('日') {
                    para1_fam = Some(fam);
                } else if slice.contains('直') {
                    para2_fam = Some(fam);
                }
            }
        }
        let para1 = para1_fam.expect("Japanese paragraph run");
        let para2 = para2_fam.expect("Traditional Chinese paragraph run");
        assert!(draws(&JAPANESE, &para1).is_some(), "expected Japanese font for kana paragraph, got {para1:?}");
        assert!(
            draws(&TRADITIONAL, &para2).is_some() && draws(&JAPANESE, &para2).is_none(),
            "Chinese paragraph must not be hijacked to Japanese font, got {para2:?}"
        );
    }
}
