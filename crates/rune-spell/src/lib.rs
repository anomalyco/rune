//! The platform's spell checker for text fields that ask for it (`El::spellcheck`): Windows'
//! spell checking API (`ISpellChecker`), AppKit's `NSSpellChecker` on macOS, Android's
//! `SpellCheckerSession` (`android.rs`), installed system Hunspell dictionaries on Linux
//! (`linux.rs`, default-on `hunspell` feature), and lazily fetched `spell.wasm` + Hunspell
//! dictionaries in a browser (`web.rs` / `wasm_host.rs`, `hunspell` feature), none elsewhere.
//! A field's misspelled words get a red marker under them and their suggestions in its menu.
//!
//! Where the platform checks one language at a time (Windows, Linux, web), an app picks the
//! dictionaries: [`available_languages`], [`set_languages`] and the fields' Spellcheck Languages
//! menu (`El::on_spellcheck_languages`). A word is misspelled when every chosen dictionary says
//! so, as Chromium's multilingual checking does. macOS picks each text's language itself.
//! Apps normally reach this crate through `rune::spell`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::fx::FxHashMap;

#[cfg(any(test, target_os = "android"))]
#[doc(hidden)]
pub mod android;
#[cfg(any(test, all(any(target_os = "linux", all(target_arch = "wasm32", target_os = "unknown")), feature = "hunspell")))]
mod hunspell;
#[cfg(any(test, all(any(target_os = "linux", all(target_arch = "wasm32", target_os = "unknown")), feature = "hunspell")))]
mod word_bounds;
#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
mod linux;
#[doc(hidden)]
pub mod pause;
mod revision;
mod sort;
mod substitutions;
#[doc(hidden)]
pub use revision::{TestOverrideGuard, revision, thread_learn_count, with_test_misspelled};
pub use substitutions::{
    SystemSubstitutionPrefs, refresh_user_replacements, system_substitution_prefs, user_quotes,
    user_replacements,
};
#[doc(hidden)]
pub use substitutions::{
    TestQuotesGuard, TestReplacementsGuard, TestSubstitutionPrefsGuard, with_test_quotes,
    with_test_replacements, with_test_substitution_prefs,
};
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;
#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "android",
    all(any(target_os = "linux", all(target_arch = "wasm32", target_os = "unknown")), feature = "hunspell"),
)))]
mod platform {
    pub(super) const OFF_THREAD: bool = false;
    pub(super) fn misspelled(_: &str) -> Vec<(usize, usize)> { Vec::new() }
    pub(super) fn suggest(_: &str) -> Vec<String> { Vec::new() }
    pub(super) fn learn(_: &str) {}
    pub(super) fn available() -> Vec<String> { Vec::new() }
    pub(super) fn preferred() -> Vec<String> { Vec::new() }
    pub(super) fn english_name(tag: &str) -> String { tag.to_owned() }
    pub(super) fn name_in(_: &str, _: &str) -> Option<String> { None }
    pub(super) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool { false }
}
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
mod wasm_host;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell")))]
mod wasm_state;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell")))]
mod web;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell")))]
mod wire;
#[cfg(target_os = "android")]
use android as platform;
#[cfg(all(target_os = "linux", feature = "hunspell"))]
use linux as platform;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
use web as platform;

/// The most suggestions a field's menu offers, as Chromium's.
const MAX_SUGGESTIONS: usize = 5;

/// A text's misspelled words, as byte ranges.
#[doc(hidden)]
pub type Ranges = Rc<[(usize, usize)]>;

/// The dictionaries [`set_languages`] chose; empty follows the system languages.
static CHOSEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Bumped on each [`set_languages`], so each thread's checkers and checked texts start over.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Rust-heap breakdown gauge tracking thread-local spellcheck caches (`CHECKED`, `WORDS`) and
/// pending background worker results (`worker::DONE`).
pub(crate) static SPELL_CACHES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.spell.caches");

/// The most words [`WORDS`] keeps before it starts over.
const MAX_WORDS: usize = 8192;

/// Bounded capacity floor kept after clearing an overflowing [`WORDS`] table so a large paste does
/// not pin an 8,192-slot `HashMap` bucket allocation indefinitely.
const RESET_CAPACITY: usize = 256;

#[inline]
fn table_bytes<T>(cap: usize) -> usize { cap.saturating_mul(std::mem::size_of::<T>().saturating_add(1)) }
#[inline]
fn parts_bytes(parts: &Parts) -> usize { parts.len().saturating_mul(std::mem::size_of::<(u32, u32)>()) }
#[inline]
fn ranges_bytes(ranges: &Ranges) -> usize { ranges.len().saturating_mul(std::mem::size_of::<(usize, usize)>()) }

/// Thread-local cache of checked whole-text misspelled ranges for one dictionary generation.
pub(crate) struct CheckedCache {
    generation: u64,
    entries: FxHashMap<u64, Ranges>,
    payload_bytes: usize,
    gauge: procwatch::Lease,
}

impl Default for CheckedCache {
    fn default() -> Self {
        Self { generation: 0, entries: FxHashMap::default(), payload_bytes: 0, gauge: procwatch::Lease::empty(&SPELL_CACHES_GAUGE) }
    }
}

impl CheckedCache {
    fn backing_bytes(&self) -> usize {
        table_bytes::<(u64, Ranges)>(self.entries.capacity()).saturating_add(self.payload_bytes)
    }

    #[inline]
    pub(crate) fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() { self.gauge.set(self.backing_bytes()); }
    }

    #[cfg(test)]
    pub(crate) fn get(&self, key: &u64) -> Option<&Ranges> { self.entries.get(key) }

    pub(crate) fn insert(&mut self, key: u64, found: Ranges) {
        let new_bytes = if procwatch::gauges_enabled() { ranges_bytes(&found) } else { 0 };
        let old = self.entries.insert(key, found);
        if procwatch::gauges_enabled() {
            let old_bytes = old.as_ref().map_or(0, ranges_bytes);
            self.payload_bytes = self.payload_bytes.saturating_sub(old_bytes).saturating_add(new_bytes);
        }
    }

    fn reset(&mut self, generation: u64) {
        self.generation = generation;
        self.entries = FxHashMap::default();
        self.payload_bytes = 0;
        self.sync_gauge();
    }

    pub(crate) fn clear_overflow(&mut self) -> bool {
        if self.entries.len() <= 256 { return false; }
        self.entries = FxHashMap::default();
        self.payload_bytes = 0;
        true
    }
}

thread_local! {
    /// Each checked text's misspelled words, by the text's hash, for one generation. The keys are
    /// already `FxHasher` digests, so re-hashing them with SipHash buys nothing.
    static CHECKED: RefCell<CheckedCache> = RefCell::new(CheckedCache::default());
    /// Each checked word's misspelled parts, for one generation (`Words`): a key typed into a
    /// long draft checks the one word it changed, not the draft.
    static WORDS: RefCell<Words> = RefCell::new(Words::default());
}

/// The dictionaries a field's Spellcheck Languages menu offers, as language tags (`en-US`).
/// Empty where the platform finds each text's language itself (macOS) or has no checker.
pub fn available_languages() -> Vec<String> {
    let mut found = platform::available();
    sort::by_cached_str_key(&mut found, |tag| language_name(tag));
    found
}

/// The dictionaries checking text now: those [`set_languages`] chose that the platform has, else
/// one per system language (matched exactly or by base language, `de-AT` to `de` or `de-DE`),
/// with US English added when none of them is English, as Desktop's `defaultSpellcheckLanguages`.
pub fn languages() -> Vec<String> {
    let available = platform::available();
    let chosen = CHOSEN.lock().map(|c| c.clone()).unwrap_or_default();
    resolve_languages(&available, &chosen, &platform::preferred())
}

/// In a browser, the Hunspell dictionaries the page has beside it, as `spell/<tag>.aff` and
/// `spell/<tag>.dic` (`en-US`): each is fetched the first time a field checks text in it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn set_web_dictionaries(tags: &[&str]) {
    #[cfg(feature = "hunspell")]
    {
        platform::set_tags(tags.iter().map(|t| (*t).to_owned()).collect());
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
    #[cfg(not(feature = "hunspell"))]
    {
        let _ = tags;
    }
}

/// Configures the URL from which browser `wasm32-unknown-unknown` builds fetch `spell.wasm`
/// (defaults to `"spell.wasm"`). No-op on native and non-browser targets or when the `hunspell`
/// feature is disabled.
///
/// Empty, whitespace-only, or unchanged URLs are ignored. Changing the URL while a previous load
/// is in flight supersedes the old attempt immediately; changing the URL after failure or once
/// already ready resets the module and web dictionary state so the next spellcheck fetches cleanly
/// from the new URL.
pub fn set_web_spell_url(url: impl AsRef<str>) {
    set_web_spell_url_inner(url.as_ref());
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
fn set_web_spell_url_inner(url: &str) {
    platform::set_spell_url(url);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell")))]
fn set_web_spell_url_inner(_url: &str) {}

/// Check with these dictionaries. None, or none the platform has, follows the system languages.
pub fn set_languages(tags: &[String]) {
    let prev = {
        let Ok(mut chosen) = CHOSEN.lock() else {
            GENERATION.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if chosen.as_slice() == tags {
            return;
        }
        std::mem::replace(&mut *chosen, tags.to_vec())
    };
    drop(prev);
    GENERATION.fetch_add(1, Ordering::AcqRel);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
    platform::sync_active_languages();
}

/// A language tag's English name as a browser's `Intl.DisplayNames` gives it: `en-US` is
/// "American English", `fr-FR` "French (France)".
pub fn language_name(tag: &str) -> String {
    DIALECTS.iter().find(|(t, _)| tags_match(t, tag)).map_or_else(|| platform::english_name(tag), |(_, name)| (*name).to_owned())
}

/// A language tag's name in `locale`'s language as a browser's `Intl.DisplayNames(locale)`
/// gives it, from the platform's ICU: `en-US` in `de` is "Amerikanisches Englisch". `None`
/// where the platform has no ICU to ask (only Windows provides ICU display names here).
#[doc(hidden)]
pub fn language_name_in(tag: &str, locale: &str) -> Option<String> {
    platform::name_in(tag, locale)
}

/// Sorts `items` by their names as `locale` sorts text (`String.localeCompare`), else by their
/// lowercased names.
#[doc(hidden)]
pub fn sort_names_in<T>(items: &mut [(String, T)], locale: &str) {
    if !platform::sort_in(items, locale) {
        sort::by_cached_str_key(items, |(name, _)| name.to_lowercase());
    }
}

/// CLDR's English dialect names, which `Intl.DisplayNames` uses over "Language (Region)".
const DIALECTS: &[(&str, &str)] = &[
    ("ar-001", "Modern Standard Arabic"),
    ("de-AT", "Austrian German"),
    ("de-CH", "Swiss High German"),
    ("en-AU", "Australian English"),
    ("en-CA", "Canadian English"),
    ("en-GB", "British English"),
    ("en-US", "American English"),
    ("es-419", "Latin American Spanish"),
    ("es-ES", "European Spanish"),
    ("es-MX", "Mexican Spanish"),
    ("fa-AF", "Dari"),
    ("fr-CA", "Canadian French"),
    ("fr-CH", "Swiss French"),
    ("nl-BE", "Flemish"),
    ("pt-BR", "Brazilian Portuguese"),
    ("pt-PT", "European Portuguese"),
    ("ro-MD", "Moldavian"),
    ("sw-CD", "Congo Swahili"),
    ("zh-Hans", "Simplified Chinese"),
    ("zh-Hant", "Traditional Chinese"),
];

/// Primary language subtag of a BCP 47 / POSIX tag (`en-AU` and `en_AU` both yield `en`).
fn base_language(tag: &str) -> &str {
    let tag = tag.trim();
    tag.split_once(['-', '_']).map_or(tag, |(base, _)| base)
}

/// Exact tag equality ignoring ASCII case and `-` vs `_` separators.
pub(crate) fn tags_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim().as_bytes(), b.trim().as_bytes());
    let norm = |c: u8| if c == b'_' { b'-' } else { c.to_ascii_lowercase() };
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| norm(x) == norm(y))
}

/// Finds the best available dictionary for `requested`: exact match (case/`_`-insensitive),
/// then a bare base-language dictionary (`de`), then any regional dictionary sharing the
/// exact primary language subtag (`de-DE`), never matching unrelated languages by prefix.
fn match_tag(available: &[String], requested: &str) -> Option<String> {
    let base = base_language(requested);
    if base.is_empty() {
        return None;
    }
    available
        .iter()
        .find(|a| tags_match(a, requested))
        .or_else(|| available.iter().find(|a| tags_match(a, base)))
        .or_else(|| available.iter().find(|a| base_language(a).eq_ignore_ascii_case(base)))
        .cloned()
}

/// Resolves active dictionaries from explicit `chosen` overrides, falling back to `preferred`.
fn resolve_languages(available: &[String], chosen: &[String], preferred: &[String]) -> Vec<String> {
    let mut resolved = Vec::new();
    for tag in chosen {
        if let Some(matched) = match_tag(available, tag)
            && !resolved.iter().any(|existing: &String| tags_match(existing, &matched))
        {
            resolved.push(matched);
        }
    }
    if !resolved.is_empty() {
        return resolved;
    }
    default_languages(available, preferred)
}

/// Filters loaded dictionaries to only those in `active`, so deselected web dictionaries stop
/// being consulted without needing to unload them.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))), allow(dead_code))]
pub(crate) fn active_dicts<'a, T>(loaded: &'a [(Box<str>, T)], active: &[String]) -> Vec<&'a T> {
    loaded
        .iter()
        .filter(|(tag, _)| active.iter().any(|wanted| tags_match(tag, wanted)))
        .map(|(_, dict)| dict)
        .collect()
}

/// Desktop's `defaultSpellcheckLanguages` (spellcheck-languages.ts): one dictionary per preferred
/// language, then US English when none of them is English, as prompts mix prose with English
/// code terms.
fn default_languages(available: &[String], preferred: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for tag in preferred {
        if let Some(language) = match_tag(available, tag)
            && !found.iter().any(|f| base_language(f).eq_ignore_ascii_case(base_language(&language)))
        {
            found.push(language);
        }
    }
    if found.iter().any(|f| base_language(f).eq_ignore_ascii_case("en")) {
        return found;
    }
    if let Some(us) = available.iter().find(|a| tags_match(a, "en-US")) {
        found.push(us.clone());
    }
    found
}

/// The current generation, for a thread's checkers to know when to start over.
pub(crate) fn generation() -> u64 { GENERATION.load(Ordering::Acquire) }

/// Whether a whitespace-delimited token contains at least two alphabetic characters and is
/// therefore worth checking. Empty, whitespace-only, numeric, punctuation-only, and
/// single-letter tokens are intentionally skipped (matching `hunspell::checked`) so they
/// short-circuit before spawning the worker thread or initializing platform COM / dictionary
/// state.
pub(crate) fn is_checkable_token(token: &str) -> bool {
    token.chars().filter(|c| c.is_alphabetic()).take(2).count() >= 2
}

/// Whether `text` contains at least one checkable word token.
pub(crate) fn has_checkable_word(text: &str) -> bool {
    text.split_whitespace().any(is_checkable_token)
}

/// The byte ranges of `text`'s misspelled words. Where the platform's checker is slow to call
/// (Windows' answers from another process, a cross-process call per misspelled word), the words
/// it hasn't seen go to a thread of its own and show marked once they're back: the frame never
/// waits on it. `wake` is the window to draw again then.
#[doc(hidden)]
pub fn misspelled(text: &str, wake: Option<&std::sync::Arc<rune_core::live::Wake>>) -> Ranges {
    if let Some(found) = revision::test_misspelled(text) {
        return found;
    }
    if !has_checkable_word(text) {
        return Rc::from([]);
    }
    let key = revision::hash_str(text);
    CHECKED.with_borrow_mut(|checked| {
        if checked.generation != self::generation() {
            checked.reset(self::generation());
        }
        #[cfg(any(target_os = "macos", target_os = "android"))]
        platform::drain_async(checked.generation, checked);
        if let Some(found) = checked.entries.get(&key) {
            return found.clone();
        }
        // Typing checks a new text per key: keep the cache to the latest few hundred, releasing
        // excess bucket allocations instead of pinning peak capacity.
        if checked.clear_overflow() {
            checked.sync_gauge();
        }
        #[cfg(any(target_os = "macos", target_os = "android"))]
        if let Some(wake) = wake {
            return platform::request_misspelled(key, checked.generation, text, wake);
        }
        // macOS and Android check full sentences asynchronously; a page fetches its dictionaries
        // the first time it checks: until they're in, nothing is marked and nothing kept, and the
        // window asking is woken when they arrive.
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
        let ready = platform::prepare(wake);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell")))]
        let ready = true;
        let (found, whole) = if cfg!(any(
            target_os = "windows",
            all(any(target_os = "linux", all(target_arch = "wasm32", target_os = "unknown")), feature = "hunspell"),
        )) {
            by_words(text, wake)
        } else if cfg!(target_os = "android") {
            (platform::misspelled(text), false)
        } else {
            (platform::misspelled(text), true)
        };
        let whole = whole && ready;
        let found: Ranges = Rc::from(found);
        // A text with words still on the checker thread is put together again when they're back.
        if whole {
            checked.insert(key, found.clone());
            checked.sync_gauge();
        }
        found
    })
}

/// `text`'s misspelled words, from each line's and word's cached answers, and whether every word
/// had one. The words not yet checked go to the platform together, one per line (on the checker
/// thread where it's slow to call). Words are what whitespace separates: the checker marks
/// nothing across it, and repeated words, its only check that reads neighbours, go unmarked. A
/// line's answer is kept once all its words have one, so a key in a long draft looks up the
/// lines it didn't change, not their words.
fn by_words(text: &str, wake: Option<&std::sync::Arc<rune_core::live::Wake>>) -> (Vec<(usize, usize)>, bool) {
    WORDS.with_borrow_mut(|w| {
        if w.generation != self::generation() {
            *w = Words { generation: self::generation(), ..Words::default() };
        }
        w.take_done();
        w.clear_lines_if_over();
        // The lines without a kept answer, and their words.
        // Each line is hashed once: a key in a 2,000-line draft hashes its lines, not twice.
        let keys: Vec<u64> = text.split('\n').map(revision::hash_str).collect();
        let mut open: Vec<(usize, &str, u64)> = Vec::new();
        let mut at = 0;
        for (line, &k) in text.split('\n').zip(&keys) {
            if !w.lines.contains_key(&k) { open.push((at, line, k)); }
            at += line.len() + 1;
        }
        let mut fresh: Vec<&str> = open.iter().flat_map(|&(_, l, _)| words(l).map(|(_, s)| s)).filter(|s| !w.known.contains_key(*s) && !w.asked.contains(*s)).collect();
        rune_core::sort::small_sort_unstable_by(&mut fresh, |a, b| a < b);
        fresh.dedup();
        if !fresh.is_empty() {
            w.clear_known_if_over(fresh.len());
            if platform::OFF_THREAD {
                for &s in &fresh {
                    w.insert_asked(Box::<str>::from(s));
                }
                worker::ask(w.generation, fresh.iter().map(|&s| s.to_owned()).collect(), wake);
            } else {
                for (word, parts) in check_words(&fresh) {
                    w.insert_known(word, parts);
                }
            }
        }
        let mut whole = true;
        // One `known` probe per word: gather its parts while checking every word has an answer.
        let mut parts: Vec<(u32, u32)> = Vec::new();
        for &(_, line, k) in &open {
            parts.clear();
            let complete = words(line).all(|(o, s)| match w.known.get(s) {
                Some(found) => {
                    parts.extend(found.iter().map(|&(a, b)| (o as u32 + a, o as u32 + b)));
                    true
                }
                None => false,
            });
            if complete {
                w.insert_line(k, Box::from(parts.as_slice()));
            } else {
                whole = false;
            }
        }
        let mut found = Vec::new();
        let mut at = 0;
        for (line, k) in text.split('\n').zip(&keys) {
            match w.lines.get(k) {
                Some(parts) => found.extend(parts.iter().map(|&(a, b)| (at + a as usize, at + b as usize))),
                None => found.extend(words(line).flat_map(|(o, s)| w.known.get(s).into_iter().flatten().map(move |&(a, b)| (at + o + a as usize, at + o + b as usize)))),
            }
            at += line.len() + 1;
        }
        w.clear_lines_if_over();
        w.clear_known_if_over(0);
        w.sync_gauge();
        (found, whole)
    })
}
/// `line`'s checkable words and where each starts in it.
fn words(line: &str) -> impl Iterator<Item = (usize, &str)> + '_ {
    line.split_whitespace()
        .filter(|s| is_checkable_token(s))
        .map(move |s| (s.as_ptr() as usize - line.as_ptr() as usize, s))
}

/// A word's misspelled parts, as byte ranges in it.
type Parts = Box<[(u32, u32)]>;

/// `words`' misspelled parts, as byte ranges in each word, from one call to the checker: each
/// call costs about the same whatever it's given.
fn check_words<S: AsRef<str>>(words: &[S]) -> Vec<(Box<str>, Parts)> {
    // One exact-size batch, words joined by `\n`: no intermediate `Vec<&str>`, no regrowth.
    let mut batch = String::with_capacity(words.iter().map(|w| w.as_ref().len() + 1).sum::<usize>().saturating_sub(1));
    for (i, word) in words.iter().enumerate() {
        if i > 0 {
            batch.push('\n');
        }
        batch.push_str(word.as_ref());
    }
    let found = platform::misspelled(&batch);
    let mut start = 0;
    words.iter().map(|word| {
        let word = word.as_ref();
        let end = start + word.len();
        let parts = found.iter().filter(|&&(a, b)| a >= start && b <= end).map(|&(a, b)| ((a - start) as u32, (b - start) as u32)).collect();
        start = end + 1;
        (word.into(), parts)
    }).collect()
}

/// A thread's checked words, for one generation of the chosen dictionaries.
struct Words {
    generation: u64,
    /// Each checked word's misspelled parts, as byte ranges in the word. Keyed by text a user
    /// typed or pasted, so it keeps SipHash.
    known: HashMap<Box<str>, Parts>,
    known_payload_bytes: usize,
    /// Each line's misspelled words once all its words are checked, by the line's `FxHasher`
    /// digest (bounded by `MAX_WORDS`).
    lines: FxHashMap<u64, Parts>,
    lines_payload_bytes: usize,
    /// Words on the checker thread.
    asked: std::collections::HashSet<Box<str>>,
    asked_payload_bytes: usize,
    gauge: procwatch::Lease,
}

impl Default for Words {
    fn default() -> Self {
        Self { generation: 0, known: HashMap::default(), known_payload_bytes: 0, lines: FxHashMap::default(), lines_payload_bytes: 0, asked: std::collections::HashSet::default(), asked_payload_bytes: 0, gauge: procwatch::Lease::empty(&SPELL_CACHES_GAUGE) }
    }
}

impl Words {
    fn backing_bytes(&self) -> usize {
        table_bytes::<(Box<str>, Parts)>(self.known.capacity())
            .saturating_add(self.known_payload_bytes)
            .saturating_add(table_bytes::<(u64, Parts)>(self.lines.capacity()))
            .saturating_add(self.lines_payload_bytes)
            .saturating_add(table_bytes::<Box<str>>(self.asked.capacity()))
            .saturating_add(self.asked_payload_bytes)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() { self.gauge.set(self.backing_bytes()); }
    }

    fn insert_known(&mut self, word: Box<str>, parts: Parts) {
        let (wb, pb) = if procwatch::gauges_enabled() { (word.len(), parts_bytes(&parts)) } else { (0, 0) };
        let old = self.known.insert(word, parts);
        if procwatch::gauges_enabled() {
            self.known_payload_bytes = match old {
                Some(o) => self.known_payload_bytes.saturating_sub(parts_bytes(&o)).saturating_add(pb),
                None => self.known_payload_bytes.saturating_add(wb).saturating_add(pb),
            };
        }
    }

    fn insert_line(&mut self, key: u64, parts: Parts) {
        let pb = if procwatch::gauges_enabled() { parts_bytes(&parts) } else { 0 };
        let old = self.lines.insert(key, parts);
        if procwatch::gauges_enabled() {
            let ob = old.as_ref().map_or(0, parts_bytes);
            self.lines_payload_bytes = self.lines_payload_bytes.saturating_sub(ob).saturating_add(pb);
        }
    }

    fn insert_asked(&mut self, word: Box<str>) {
        let len = word.len();
        if self.asked.insert(word) && procwatch::gauges_enabled() { self.asked_payload_bytes = self.asked_payload_bytes.saturating_add(len); }
    }

    fn remove_asked(&mut self, word: &str) {
        if self.asked.remove(word) && procwatch::gauges_enabled() { self.asked_payload_bytes = self.asked_payload_bytes.saturating_sub(word.len()); }
    }

    fn clear_lines_if_over(&mut self) {
        if self.lines.len() <= MAX_WORDS { return; }
        self.lines.clear();
        self.lines.shrink_to(RESET_CAPACITY);
        self.lines_payload_bytes = 0;
    }

    fn clear_known_if_over(&mut self, incoming: usize) {
        if self.known.len().saturating_add(incoming) <= MAX_WORDS { return; }
        self.known.clear();
        self.known.shrink_to(RESET_CAPACITY);
        self.known_payload_bytes = 0;
    }

    fn shrink_asked(&mut self) {
        if self.asked.is_empty() && self.asked.capacity() > RESET_CAPACITY.saturating_mul(2) {
            self.asked = std::collections::HashSet::default();
        } else {
            let floor = self.asked.len().saturating_mul(2).max(RESET_CAPACITY);
            if self.asked.capacity() > floor.saturating_mul(2) { self.asked.shrink_to(floor); }
        }
    }

    /// Takes in what the checker thread brought back for this generation.
    fn take_done(&mut self) {
        let done = worker::DONE.lock().unwrap_or_else(|e| e.into_inner()).take_all();
        if done.is_empty() { return; }
        for (generation, word, parts) in done {
            self.remove_asked(&word);
            if generation == self.generation { self.insert_known(word, parts); }
        }
        self.shrink_asked();
        self.sync_gauge();
    }
}

/// How many times the checker thread (or native async spell checker) has brought results back.
pub(crate) fn arrivals() -> u64 { worker::ARRIVED.load(Ordering::Acquire) }

#[cfg(any(test, target_os = "macos", target_os = "android"))]
pub(crate) fn note_async_arrival() {
    worker::ARRIVED.fetch_add(1, Ordering::AcqRel);
}

/// The checker thread, where the platform's checker is slow to call.
mod worker {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};

    /// Words to check: the generation they're for, and the window to wake.
    pub(super) struct Job {
        generation: u64,
        words: Vec<String>,
        wake: Option<Weak<rune_core::live::Wake>>,
    }

    /// Pending worker results paired with their `rune.spell.caches` lease so background arrivals
    /// and UI-thread drains stay balanced under the same lock.
    pub(super) struct DoneQueue {
        items: Vec<(u64, Box<str>, super::Parts)>,
        payload_bytes: usize,
        pub(super) gauge: procwatch::Lease,
    }

    impl DoneQueue {
        pub(super) const fn new() -> Self {
            Self { items: Vec::new(), payload_bytes: 0, gauge: procwatch::Lease::empty(&super::SPELL_CACHES_GAUGE) }
        }

        pub(super) fn backing_bytes(&self) -> usize {
            self.items.capacity().saturating_mul(std::mem::size_of::<(u64, Box<str>, super::Parts)>()).saturating_add(self.payload_bytes)
        }

        #[inline]
        fn sync_gauge(&mut self) {
            if procwatch::gauges_enabled() { self.gauge.set(self.backing_bytes()); }
        }

        pub(super) fn push_batch(&mut self, generation: u64, found: Vec<(Box<str>, super::Parts)>) {
            for (word, parts) in found {
                if procwatch::gauges_enabled() {
                    self.payload_bytes = self.payload_bytes.saturating_add(word.len()).saturating_add(super::parts_bytes(&parts));
                }
                self.items.push((generation, word, parts));
            }
            self.sync_gauge();
        }

        pub(super) fn take_all(&mut self) -> Vec<(u64, Box<str>, super::Parts)> {
            let taken = std::mem::take(&mut self.items);
            self.payload_bytes = 0;
            self.sync_gauge();
            taken
        }
    }

    /// Words checked and not taken in yet: generation, word, its misspelled parts.
    pub(super) static DONE: Mutex<DoneQueue> = Mutex::new(DoneQueue::new());
    pub(super) static ARRIVED: AtomicU64 = AtomicU64::new(0);
    static JOBS: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();

    #[cfg(all(test, target_os = "windows"))]
    pub(super) fn is_started() -> bool { JOBS.get().is_some() }

    pub(super) fn ask(generation: u64, words: Vec<String>, wake: Option<&Arc<rune_core::live::Wake>>) {
        if words.is_empty() { return; }
        let jobs = JOBS.get_or_init(|| {
            let (send, take) = mpsc::channel::<Job>();
            std::thread::Builder::new().name("rune-spell".into()).spawn(move || run(take)).ok().map(|_| send)
        });
        if let Some(send) = jobs {
            send.send(Job { generation, words, wake: wake.map(Arc::downgrade) }).ok();
        }
    }

    fn run(take: mpsc::Receiver<Job>) {
        while let Ok(first) = take.recv() {
            // A burst of keys asks for each word they made: check what's waiting in one call.
            let mut jobs = vec![first];
            jobs.extend(take.try_iter());
            let generation = super::generation();
            jobs.retain(|j| j.generation == generation);
            let words: Vec<&str> = jobs.iter().flat_map(|j| j.words.iter().map(String::as_str)).collect();
            // A word still out draws unmarked, as a correct one does: only an answer that marks
            // one changes what a window shows, so only that draws it again. The others are
            // taken when the window next builds (`take_done`).
            let mut marks = false;
            if !words.is_empty() {
                let found = super::check_words(&words);
                marks = found.iter().any(|(_, parts)| !parts.is_empty());
                DONE.lock().unwrap_or_else(|e| e.into_inner()).push_batch(generation, found);
                // The count a window's next frame compares to draw again (`pause::tick`): only
                // what marks a word counts.
                if marks { ARRIVED.fetch_add(1, Ordering::AcqRel); }
            }
            if marks {
                for wake in jobs.iter().filter_map(|j| j.wake.as_ref()?.upgrade()) { wake.notify(); }
            }
        }
    }
}

/// The misspelled word of `text` at UTF-8 byte offset `at` (inside the word or at its end),
/// as a `(start, end)` byte range once its words have been checked.
///
/// Useful alongside `Tx::text_offset_at` or `El::field_menu` when building custom spelling UI.
///
/// ```
/// assert_eq!(rune_spell::misspelled_at("", 0), None);
/// ```
pub fn misspelled_at(text: &str, at: usize) -> Option<(usize, usize)> {
    if at > text.len() {
        return None;
    }
    misspelled(text, None).iter().copied().find(|&(a, b)| a <= at && at <= b)
}

/// The platform spell checker's replacement suggestions for misspelled `word`, best first
/// (capped at 5, matching Chromium's context menu). Returns an empty list where no checker or
/// dictionary is available.
///
/// ```
/// let _suggestions: Vec<String> = rune_spell::suggest("teh");
/// ```
pub fn suggest(word: &str) -> Vec<String> {
    if !has_checkable_word(word) {
        return Vec::new();
    }
    let mut found = platform::suggest(word);
    found.retain(|s| s != word);
    found.truncate(MAX_SUGGESTIONS);
    found
}

/// Adds `word` to the user's dictionary so the platform spell checker no longer marks it as
/// misspelled and clears Rune's thread-local spellcheck cache.
pub fn learn(word: &str) {
    if word.trim().is_empty() {
        return;
    }
    if !revision::has_test_override() { platform::learn(word); }
    CHECKED.with_borrow_mut(|checked| checked.reset(checked.generation));
    WORDS.with_borrow_mut(|w| *w = Words::default());
    revision::note_learned();
}

#[cfg(test)]
mod android_tests;
#[cfg(test)]
mod linux_tests;
#[cfg(test)]
mod tests;
