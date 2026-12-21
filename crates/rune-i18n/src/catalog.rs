//! The generated catalog: sorted key names, plural bases with their per-category keys, the
//! locales, and one text blob plus span table per locale.

use core::cmp::Ordering;
use std::collections::HashMap;
#[cfg(feature = "runtime")]
use std::sync::OnceLock;
#[cfg(feature = "runtime")]
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

#[cfg(feature = "codegen")]
use crate::format::PluralCategory;
#[cfg(feature = "runtime")]
use crate::packed_keys::{KeyTable, PackedKeys};

/// One supported locale: the app's id for it (`zht`), its BCP 47 tag (`zh-Hant`), the name it
/// shows in a language picker, in its own language (`繁體中文`), and whether it reads right to left.
#[cfg(feature = "runtime")]
#[derive(Clone, Copy, Debug)]
pub struct LocaleInfo {
    id: &'static str,
    tag: &'static str,
    label: &'static str,
    rtl: bool,
}

#[cfg(feature = "runtime")]
impl LocaleInfo {
    pub const fn new(id: &'static str, tag: &'static str, label: &'static str, rtl: bool) -> Self {
        Self {
            id,
            tag,
            label,
            rtl,
        }
    }

    pub const fn id(&self) -> &'static str {
        self.id
    }

    pub const fn tag(&self) -> &'static str {
        self.tag
    }

    pub const fn label(&self) -> &'static str {
        self.label
    }

    pub const fn rtl(&self) -> bool {
        self.rtl
    }
}

/// One locale's messages: every present message concatenated into `text`, and `spans` holding
/// a little-endian `(start, len)` pair of `u32`s per key, `start = u32::MAX` where the locale has
/// no message for the key.
///
/// A locale's messages are in the program ([`Messages::new`]) or come at run time
/// ([`Messages::later`], [`Catalog::load_json`]): a web build keeps only the source locale's in
/// its module and fetches the one a page shows.
#[cfg(feature = "runtime")]
#[derive(Debug)]
pub struct Messages {
    embedded: Option<(&'static str, &'static [u8])>,
    web_assets: Option<(&'static str, &'static str)>,
    loaded: OnceLock<(&'static str, &'static [u8])>,
    isolated: OnceLock<(&'static str, &'static [u8])>,
}

#[cfg(feature = "runtime")]
impl Messages {
    pub const fn new(text: &'static str, spans: &'static [u8]) -> Self {
        Self {
            embedded: Some((text, spans)),
            web_assets: None,
            loaded: OnceLock::new(),
            isolated: OnceLock::new(),
        }
    }

    /// A locale whose messages come at run time: until then it has none, so every lookup falls
    /// back to the source locale.
    pub const fn later() -> Self {
        Self {
            embedded: None,
            web_assets: None,
            loaded: OnceLock::new(),
            isolated: OnceLock::new(),
        }
    }

    /// A locale whose messages come at run time from hashed web asset paths (`i18n/<id>.<hash>.txt`
    /// and `i18n/<id>.<hash>.spans`), emitted by `codegen` for browser builds.
    pub const fn later_web(text_path: &'static str, spans_path: &'static str) -> Self {
        Self {
            embedded: None,
            web_assets: Some((text_path, spans_path)),
            loaded: OnceLock::new(),
            isolated: OnceLock::new(),
        }
    }

    /// The relative `(text_path, spans_path)` web assets registered for this locale, if any.
    pub const fn web_assets(&self) -> Option<(&'static str, &'static str)> {
        self.web_assets
    }

    /// Whether the messages are here: in the program, or loaded.
    pub fn present(&self) -> bool {
        self.embedded.is_some() || self.loaded.get().is_some()
    }

    fn slice_in((text, spans): (&'static str, &'static [u8]), key: usize) -> Option<&'static str> {
        let at = key.checked_mul(8)?;
        let end = at.checked_add(8)?;
        let span = spans.get(at..end)?;

        let start = u32::from_le_bytes([span[0], span[1], span[2], span[3]]);
        if start == u32::MAX {
            return None;
        }
        let len = u32::from_le_bytes([span[4], span[5], span[6], span[7]]);
        let text_end = start.checked_add(len)?;
        text.get(start as usize..text_end as usize)
    }

    /// The message for key index `key`, or `None` when this locale lacks it.
    pub fn get(&self, key: usize) -> Option<&'static str> {
        let raw = self.embedded.or_else(|| self.loaded.get().copied())?;
        Self::slice_in(raw, key)
    }

    /// The message for key index `key`, wrapped in LRI/PDI (`\u{2066}...\u{2069}`) so an LTR
    /// fallback renders in order inside an RTL locale, or `None` when this locale lacks it.
    ///
    /// Verifies `key` is present before initializing the isolated table so missing keys on
    /// intermediate LTR locales never allocate unnecessarily.
    pub(crate) fn get_isolated(&self, key: usize) -> Option<&'static str> {
        let raw = self.embedded.or_else(|| self.loaded.get().copied())?;
        Self::slice_in(raw, key)?;
        let iso = self.isolated.get_or_init(|| {
            let count = raw.1.len() / 8;
            let mut text =
                String::with_capacity(raw.0.len().saturating_add(count.saturating_mul(6)));
            let mut spans = Vec::with_capacity(count * 8);
            for idx in 0..count {
                let (start, len) = if let Some(msg) = Self::slice_in(raw, idx) {
                    let start = text.len() as u32;
                    text.push('\u{2066}');
                    text.push_str(msg);
                    text.push('\u{2069}');
                    (start, (text.len() - start as usize) as u32)
                } else {
                    (u32::MAX, 0)
                };
                spans.extend_from_slice(&start.to_le_bytes());
                spans.extend_from_slice(&len.to_le_bytes());
            }
            let text: &'static str = Box::leak(text.into_boxed_str());
            let spans: &'static [u8] = Box::leak(spans.into_boxed_slice());
            (text, spans)
        });
        Self::slice_in(*iso, key)
    }

    /// Publishes an owned `(text, spans)` table at most once, giving the buffers `'static`
    /// lifetime only for the single winning initializer and dropping them otherwise.
    fn publish_owned(&self, text: Box<str>, spans: Box<[u8]>) -> bool {
        self.publish_with(move || {
            let text: &'static str = Box::leak(text);
            let spans: &'static [u8] = Box::leak(spans);
            (text, spans)
        })
    }

    /// Initializes `self.loaded` at most once. Only the single winning caller invokes `init`; any
    /// concurrent loser or already-embedded locale drops `init` without running it.
    fn publish_with(&self, init: impl FnOnce() -> (&'static str, &'static [u8])) -> bool {
        if self.embedded.is_some() {
            return false;
        }
        let mut published = false;
        self.loaded.get_or_init(|| {
            published = true;
            init()
        });
        published
    }
}

/// The error for a locale index the catalog doesn't have (a cold path of the loaders).
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn no_locale(locale: usize) -> String {
    format!("no locale {locale}")
}

/// The error for a run-time span table whose length doesn't match the catalog's key count.
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn span_table_mismatch(bytes: usize, keys: usize) -> String {
    format!("the span table has {bytes} bytes, the catalog has {keys} keys")
}

/// The error for a run-time span entry that points outside the text blob or off a UTF-8 boundary.
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn invalid_span(key: usize, start: u32, len: u32, text_len: usize) -> String {
    format!("invalid span for key {key}: start={start}, len={len}, text_len={text_len}")
}

/// Validates every `(start, len)` span entry against `text` and `key_count` before publishing or
/// leaking heap buffers.
#[cfg(feature = "runtime")]
fn validate_spans(text: &str, spans: &[u8], key_count: usize) -> Result<(), String> {
    let Some(expected) = key_count.checked_mul(8) else {
        return Err(span_table_mismatch(spans.len(), key_count));
    };
    if spans.len() != expected {
        return Err(span_table_mismatch(spans.len(), key_count));
    }
    for (idx, span) in spans.chunks_exact(8).enumerate() {
        let start = u32::from_le_bytes([span[0], span[1], span[2], span[3]]);
        if start == u32::MAX {
            continue;
        }
        let len = u32::from_le_bytes([span[4], span[5], span[6], span[7]]);
        let Some(end) = start.checked_add(len) else {
            return Err(invalid_span(idx, start, len, text.len()));
        };
        let (start_usize, end_usize) = (start as usize, end as usize);
        if end_usize > text.len()
            || !text.is_char_boundary(start_usize)
            || !text.is_char_boundary(end_usize)
        {
            return Err(invalid_span(idx, start, len, text.len()));
        }
    }
    Ok(())
}

/// Normalizes a BCP 47 tag to lowercase `-`-separated subtags, treating `_` as `-` and
/// skipping surrounding whitespace or empty segments.
pub(crate) fn normalize_tag(tag: &str) -> String {
    let trimmed = tag.trim();
    let mut out = String::with_capacity(trimmed.len());
    for segment in trimmed.split(['-', '_']).filter(|s| !s.is_empty()) {
        if !out.is_empty() {
            out.push('-');
        }
        // ASCII-only lowercasing in place: non-ASCII bytes stay as they are.
        let start = out.len();
        out.push_str(segment);
        out[start..].make_ascii_lowercase();
    }
    out
}

/// Returns the immediate BCP 47 parent of a normalized (`-`-separated, lowercase) tag by dropping
/// the trailing subtag and any trailing single-character BCP 47 singleton subtags (RFC 4647 §3.4).
fn parent_tag(tag: &str) -> Option<&str> {
    let (mut prefix, _) = tag.rsplit_once('-')?;
    loop {
        let last = prefix.rsplit_once('-').map_or(prefix, |(_, tail)| tail);
        if last.len() != 1 {
            return Some(prefix);
        }
        prefix = prefix.rsplit_once('-')?.0;
    }
}

/// Computes each locale's immediate fallback parent index within `tags`.
///
/// Locale `0` is the source locale and terminates every chain (`None`). Every other locale walks
/// its BCP 47 parent tags (`zh-Hant-HK` -> `zh-Hant` -> `zh`) until it matches a catalog locale
/// (case- and separator-insensitively), or falls back to source locale `0`.
///
/// Because every matched parent has a strictly shorter normalized BCP 47 tag than its child and
/// locale `0` has no parent, the resulting links are strictly acyclic.
pub(crate) fn fallback_parents<'a>(
    tags: impl IntoIterator<Item = &'a str>,
) -> Box<[Option<usize>]> {
    let normalized: Vec<String> = tags.into_iter().map(normalize_tag).collect();
    let mut first_index: HashMap<&str, usize> = HashMap::with_capacity(normalized.len());
    for (idx, tag) in normalized.iter().enumerate() {
        if !tag.is_empty() {
            first_index.entry(tag.as_str()).or_insert(idx);
        }
    }

    normalized
        .iter()
        .enumerate()
        .map(|(idx, tag)| {
            if idx == 0 {
                return None;
            }
            let mut candidate = tag.as_str();
            while let Some(parent) = parent_tag(candidate) {
                if let Some(&parent_idx) = first_index.get(parent) {
                    return Some(parent_idx);
                }
                candidate = parent;
            }
            Some(0)
        })
        .collect()
}

/// Yields `locale` followed by its BCP 47 ancestors ending at source locale `0`, or nothing for
/// an empty catalog. Out-of-bounds `locale` indices fall back directly to `0` when non-empty.
pub(crate) struct FallbackChain<'a> {
    parents: &'a [Option<usize>],
    next: Option<usize>,
    remaining: usize,
}

impl<'a> FallbackChain<'a> {
    pub(crate) fn new(parents: &'a [Option<usize>], locale: usize) -> Self {
        let next = if parents.is_empty() {
            None
        } else if locale < parents.len() {
            Some(locale)
        } else {
            Some(0)
        };
        Self {
            parents,
            next,
            remaining: parents.len(),
        }
    }
}

impl Iterator for FallbackChain<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let current = self.next?;
        if self.remaining == 0 {
            self.next = None;
            return None;
        }
        self.remaining -= 1;
        self.next = self.parents.get(current).copied().flatten();
        Some(current)
    }
}

/// The messages for `keys` concatenated, and a `(start, len)` little-endian `u32` pair per key,
/// `start = u32::MAX` for a key `message` has none for: a locale's blob, made the same way at
/// build time (`codegen`) and at run time (`Catalog::load_json`). When `message` lacks a key and
/// `isolate` returns an LTR fallback message for an RTL locale, the fallback is stored between LRI
/// and PDI (`\u{2066}...\u{2069}`) so LTR text renders in order inside an RTL row.
pub(crate) fn blob<'m, 's>(
    keys: &[&str],
    message: impl Fn(&str) -> Option<&'m str>,
    isolate: impl Fn(&str) -> Option<&'s str>,
) -> (String, Vec<u8>) {
    let mut text = String::new();
    let mut spans = Vec::with_capacity(keys.len() * 8);
    for key in keys {
        let (start, len) = if let Some(message) = message(key) {
            let start = text.len() as u32;
            text.push_str(message);
            (start, message.len() as u32)
        } else if let Some(fallback) = isolate(key) {
            let start = text.len() as u32;
            text.push('\u{2066}');
            text.push_str(fallback);
            text.push('\u{2069}');
            (start, (text.len() - start as usize) as u32)
        } else {
            (u32::MAX, 0)
        };
        spans.extend_from_slice(&start.to_le_bytes());
        spans.extend_from_slice(&len.to_le_bytes());
    }
    (text, spans)
}

/// Resolves the LTR fallback message to isolate with LRI/PDI (`\u{2066}...\u{2069}`) for a missing
/// `key` in an RTL locale, walking `ancestors` in BCP 47 parent order.
///
/// Returns `None` (leaving the key absent in the locale's blob so runtime lookup walks the parent
/// chain) when:
/// - `key` is a non-`other` plural category covered by the locale's own `base.other`,
/// - an RTL ancestor provides `key` (same direction: `RTL -> RTL` needs no LRI/PDI isolation),
/// - for a plural key, an RTL ancestor provides the winning form (or any form of `base` when
///   resolving `base.other`, so baking an LTR `other` does not shadow the RTL ancestor's forms),
/// - an LTR ancestor covers a missing non-`other` plural category via `base.other` (handled by the
///   isolated `base.other` slot), or
/// - no ancestor defines the key.
#[cfg(feature = "codegen")]
pub(crate) fn resolve_rtl_fallback<'m, 's>(
    key: &str,
    plurals: &[&str],
    own: &impl Fn(&str) -> Option<&'m str>,
    ancestors: impl Iterator<Item = usize>,
    is_rtl: impl Fn(usize) -> bool,
    ancestor_message: impl Fn(usize, &str) -> Option<&'s str>,
) -> Option<&'s str> {
    if let Some((base, category)) = plural_key(key, plurals) {
        if category != PluralCategory::Other {
            let other_key = [base, ".", PluralCategory::Other.suffix()].concat();
            if own(&other_key).is_some() {
                return None;
            }
            for anc in ancestors {
                if let Some(msg) = ancestor_message(anc, key) {
                    return (!is_rtl(anc)).then_some(msg);
                }
                if ancestor_message(anc, &other_key).is_some() {
                    return None;
                }
            }
            return None;
        }
        for anc in ancestors {
            if is_rtl(anc) {
                if ancestor_message(anc, key).is_some()
                    || ancestor_has_any_plural_form(anc, base, &ancestor_message)
                {
                    return None;
                }
            } else if let Some(msg) = ancestor_message(anc, key) {
                return Some(msg);
            }
        }
        return None;
    }

    for anc in ancestors {
        if let Some(msg) = ancestor_message(anc, key) {
            return (!is_rtl(anc)).then_some(msg);
        }
    }
    None
}

#[cfg(feature = "codegen")]
fn plural_key<'a>(key: &'a str, plurals: &[&str]) -> Option<(&'a str, PluralCategory)> {
    let (base, suffix) = key.rsplit_once('.')?;
    let category = PluralCategory::ALL
        .iter()
        .copied()
        .find(|c| c.suffix() == suffix)?;
    find(plurals, base)?;
    Some((base, category))
}

#[cfg(feature = "codegen")]
fn ancestor_has_any_plural_form<'s>(
    anc: usize,
    base: &str,
    ancestor_message: &impl Fn(usize, &str) -> Option<&'s str>,
) -> bool {
    let mut key = String::with_capacity(base.len() + 6);
    key.push_str(base);
    key.push('.');
    let prefix_len = key.len();
    PluralCategory::ALL.iter().any(|c| {
        key.truncate(prefix_len);
        key.push_str(c.suffix());
        ancestor_message(anc, &key).is_some()
    })
}

/// Everything `codegen::generate` emits, in one static.
#[cfg(feature = "runtime")]
#[derive(Debug)]
pub struct Catalog {
    keys: KeyTable,
    unpacked_keys: OnceLock<&'static [&'static str]>,
    plurals: &'static [&'static str],
    plural_forms: &'static [[u32; 6]],
    locales: &'static [LocaleInfo],
    messages: &'static [Messages],
    parents: OnceLock<Box<[Option<usize>]>>,
    revision: AtomicU64,
    tracked: OnceLock<rune_core::Tracked<()>>,
}

#[cfg(feature = "runtime")]
impl Catalog {
    const fn with_keys(
        keys: KeyTable,
        plurals: &'static [&'static str],
        plural_forms: &'static [[u32; 6]],
        locales: &'static [LocaleInfo],
        messages: &'static [Messages],
    ) -> Self {
        Self {
            keys,
            unpacked_keys: OnceLock::new(),
            plurals,
            plural_forms,
            locales,
            messages,
            parents: OnceLock::new(),
            revision: AtomicU64::new(0),
            tracked: OnceLock::new(),
        }
    }

    pub const fn new(
        keys: &'static [&'static str],
        plurals: &'static [&'static str],
        plural_forms: &'static [[u32; 6]],
        locales: &'static [LocaleInfo],
        messages: &'static [Messages],
    ) -> Self {
        Self::with_keys(KeyTable::Slice(keys), plurals, plural_forms, locales, messages)
    }

    /// Creates a catalog backed by front-coded [`PackedKeys`] so `KEYS` stays compile-time-only.
    pub const fn new_packed(
        keys: PackedKeys,
        plurals: &'static [&'static str],
        plural_forms: &'static [[u32; 6]],
        locales: &'static [LocaleInfo],
        messages: &'static [Messages],
    ) -> Self {
        Self::with_keys(KeyTable::Packed(keys), plurals, plural_forms, locales, messages)
    }

    /// Monotonic counter incremented each time a previously unloaded locale is published into this
    /// catalog. Does not record a reactive read.
    pub fn revision(&self) -> u64 {
        self.revision.load(AtomicOrdering::Acquire)
    }

    /// The lightweight [`Copy`] reactive token touched whenever a previously unloaded locale is
    /// published into this catalog. Obtaining the token does not record a read.
    pub fn token(&self) -> rune_core::TrackedToken {
        rune_core::Tracked::token(self.tracked.get_or_init(|| rune_core::Tracked::new(())))
    }

    /// Returns every locale index in `locale`'s BCP 47 fallback chain (starting at `locale` and
    /// walking ancestors to the source locale) whose messages are not yet loaded.
    pub fn missing_chain(&self, locale: usize) -> Vec<usize> {
        if locale >= self.locales.len() {
            return Vec::new();
        }
        self.fallback_chain(locale)
            .filter(|&idx| !self.present(idx))
            .collect()
    }

    /// Relative `(text_path, spans_path)` web assets registered for `locale`, if any.
    pub fn web_assets(&self, locale: usize) -> Option<(&'static str, &'static str)> {
        self.messages.get(locale).and_then(Messages::web_assets)
    }

    fn notify_loaded(&self) {
        self.revision.fetch_add(1, AtomicOrdering::Release);
        if let Some(cell) = self.tracked.get() {
            rune_core::Tracked::touch(cell);
        }
    }

    /// Sorted key names (lazily unpacked once for [`Catalog::new_packed`]; prefer [`Self::key_count`]).
    pub fn keys(&self) -> &'static [&'static str] {
        self.keys.as_slice(&self.unpacked_keys)
    }

    /// Number of message keys in this catalog.
    pub const fn key_count(&self) -> usize { self.keys.len() }

    /// Looks up `name` in the catalog's sorted keys without referencing `KEYS`.
    pub fn find_key(&self, name: &str) -> Option<Key> {
        self.keys.find(name).map(|index| Key(index as u32))
    }

    pub const fn locales(&self) -> &'static [LocaleInfo] {
        self.locales
    }

    pub(crate) fn messages(&self, locale: usize) -> Option<&'static Messages> {
        self.messages.get(locale)
    }

    pub(crate) fn is_rtl(&self, locale: usize) -> bool {
        self.locales.get(locale).is_some_and(LocaleInfo::rtl)
    }

    fn parents(&self) -> &[Option<usize>] {
        self.parents
            .get_or_init(|| fallback_parents(self.locales.iter().map(LocaleInfo::tag)))
    }

    /// Walks `locale` followed by its BCP 47 parent chain in this catalog, ending at source
    /// locale `0`.
    pub(crate) fn fallback_chain(&self, locale: usize) -> FallbackChain<'_> {
        FallbackChain::new(self.parents(), locale)
    }

    /// Whether `locale`'s messages are here (in the program, or loaded).
    pub fn present(&self, locale: usize) -> bool {
        self.messages.get(locale).is_some_and(Messages::present)
    }

    /// Fills a locale the build left for run time (`Messages::later`) from its messages as one
    /// JSON object of key to message (the locale's layers merged, a later layer winning). Keys
    /// the program doesn't have are skipped, and a key the object lacks falls back through its
    /// BCP 47 parent locales to the source locale. A locale that's here already is left as it is.
    pub fn load_json(&self, locale: usize, json: &str) -> Result<(), String> {
        let Some(messages) = self.messages.get(locale) else {
            return Err(no_locale(locale));
        };
        if messages.present() {
            return Ok(());
        }
        let (text, spans) = self.parse_json(json)?;
        if messages.publish_owned(text, spans) {
            self.notify_loaded();
        }
        Ok(())
    }

    fn parse_json(&self, json: &str) -> Result<(Box<str>, Box<[u8]>), String> {
        let doc = rune_json::parse(json).map_err(|e| e.to_string())?;
        let Some(entries) = doc.root().iter_object() else {
            return Err("not a JSON object".into());
        };
        let mut map = HashMap::with_capacity(entries.len());
        for (key, value) in entries {
            if let Some(text) = value.as_str() {
                map.insert(key, text);
            } else {
                map.remove(key);
            }
        }
        // Store only the locale's own keys so load order across BCP 47 ancestors never freezes
        // fallbacks; RTL -> LTR LRI/PDI isolation happens lazily on lookup.
        let (text, spans) = self.keys.blob(|key| map.get(key).copied());
        Ok((text.into_boxed_str(), spans.into_boxed_slice()))
    }

    /// Fills a locale the build left for run time (`Messages::later` or `Messages::later_web`)
    /// from the blob the build wrote for it (`codegen::generate_later`: `<id>.txt` and
    /// `<id>.spans`), with nothing to parse. The blob must come from the same build as the
    /// program: its span table length and UTF-8 boundaries are validated before publishing. A
    /// locale that's here already is left as it is.
    pub fn load_blob(
        &self,
        locale: usize,
        text: &'static str,
        spans: &'static [u8],
    ) -> Result<(), String> {
        let Some(messages) = self.messages.get(locale) else {
            return Err(no_locale(locale));
        };
        if messages.present() {
            return Ok(());
        }
        validate_spans(text, spans, self.key_count())?;
        if messages.publish_with(|| (text, spans)) {
            self.notify_loaded();
        }
        Ok(())
    }

    /// Fills a locale left for run time from owned `text` and `spans` buffers (for example from a
    /// network fetch or disk read).
    ///
    /// Validates `spans` length and UTF-8 char boundaries before promoting the buffers to
    /// `'static`, so corrupt payloads are rejected without leaking memory. A locale that is
    /// already present is left untouched without bumping [`Catalog::revision`].
    pub fn load_blob_owned(
        &self,
        locale: usize,
        text: String,
        spans: Vec<u8>,
    ) -> Result<(), String> {
        let Some(messages) = self.messages.get(locale) else {
            return Err(no_locale(locale));
        };
        if messages.present() {
            return Ok(());
        }
        validate_spans(&text, &spans, self.key_count())?;
        if messages.publish_owned(text.into_boxed_str(), spans.into_boxed_slice()) {
            self.notify_loaded();
        }
        Ok(())
    }

    /// The key index for each CLDR category of a plural base, in [`crate::PluralCategory`] order.
    pub(crate) fn plural_forms(&self, key: PluralKey) -> [Option<usize>; 6] {
        let forms = self
            .plural_forms
            .get(key.0 as usize)
            .copied()
            .unwrap_or([u32::MAX; 6]);
        forms.map(|k| (k != u32::MAX).then_some(k as usize))
    }

    pub(crate) fn plural_name(&self, key: PluralKey) -> &'static str {
        self.plurals.get(key.0 as usize).copied().unwrap_or("")
    }
}

/// A message key: an index into the catalog's sorted key list.
#[cfg(feature = "runtime")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(pub(crate) u32);

#[cfg(feature = "runtime")]
impl Key {
    /// The key called `name` in `keys`, the generated sorted key list. Called in a `const`, a name
    /// missing from the catalog fails the build.
    #[track_caller]
    pub const fn named(keys: &[&str], name: &str) -> Key {
        match find(keys, name) {
            Some(index) => Key(index as u32),
            None => panic!("unknown i18n key"),
        }
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A plural base: `base` names the messages `base.one`, `base.other` and the locale's other
/// CLDR categories.
#[cfg(feature = "runtime")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PluralKey(pub(crate) u32);

#[cfg(feature = "runtime")]
impl PluralKey {
    /// The plural base `name` in `plurals`, the generated sorted base list. Called in a `const`,
    /// a base without `.one` and `.other` messages fails the build.
    #[track_caller]
    pub const fn named(plurals: &[&str], name: &str) -> PluralKey {
        match find(plurals, name) {
            Some(index) => PluralKey(index as u32),
            None => panic!("unknown i18n plural key"),
        }
    }
}

#[cfg(all(feature = "runtime", target_pointer_width = "64"))]
const _: () = {
    assert!(core::mem::size_of::<LocaleInfo>() <= 56);
    assert!(core::mem::size_of::<Key>() == 4);
    assert!(core::mem::size_of::<PluralKey>() == 4);
};

/// Binary search for `name` in byte-sorted `keys`, usable in `const`.
pub const fn find(keys: &[&str], name: &str) -> Option<usize> {
    let (mut lo, mut hi) = (0, keys.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        match compare(keys[mid].as_bytes(), name.as_bytes()) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

const fn compare(a: &[u8], b: &[u8]) -> Ordering {
    let mut i = 0;
    while i < a.len() && i < b.len() {
        if a[i] < b[i] {
            return Ordering::Less;
        }
        if a[i] > b[i] {
            return Ordering::Greater;
        }
        i += 1;
    }
    if a.len() < b.len() {
        return Ordering::Less;
    }
    if a.len() > b.len() {
        return Ordering::Greater;
    }
    Ordering::Equal
}

#[cfg(all(test, feature = "runtime"))]
#[path = "catalog_tests.rs"]
mod tests;
