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

mod spans;
#[cfg(feature = "runtime")]
mod storage;

#[cfg(feature = "runtime")]
pub use self::spans::Messages;
#[cfg(feature = "runtime")]
pub(crate) use self::spans::BlobBuilder;
#[cfg(feature = "runtime")]
use self::spans::validate_spans;
pub(crate) use self::spans::blob;
#[cfg(feature = "runtime")]
use self::storage::{MessageStore, StrTable};

/// One supported locale: the app's id for it (`zht`), its BCP 47 tag (`zh-Hant`), the name it
/// shows in a language picker, in its own language (`繁體中文`), and whether it reads right to left.
#[cfg(feature = "runtime")]
#[derive(Clone, Copy)]
pub struct LocaleInfo {
    repr: LocaleInfoRepr,
}

#[cfg(feature = "runtime")]
#[derive(Clone, Copy)]
enum LocaleInfoRepr {
    Direct {
        id: &'static str,
        tag: &'static str,
        label: &'static str,
        rtl: bool,
    },
    Packed {
        data: &'static str,
        id_len: u32,
        tag_len: u32,
        rtl: bool,
    },
}

#[cfg(feature = "runtime")]
impl core::fmt::Debug for LocaleInfo {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LocaleInfo")
            .field("id", &self.id())
            .field("tag", &self.tag())
            .field("label", &self.label())
            .field("rtl", &self.rtl())
            .finish()
    }
}

#[cfg(feature = "runtime")]
const fn slice_str(data: &'static str, start: usize, end: usize) -> &'static str {
    let bytes = data.as_bytes();
    if start > end || end > bytes.len() {
        return "";
    }
    let (head, _) = bytes.split_at(end);
    let (_, tail) = head.split_at(start);
    match core::str::from_utf8(tail) {
        Ok(text) => text,
        Err(_) => "",
    }
}

#[cfg(feature = "runtime")]
impl LocaleInfo {
    pub const fn new(id: &'static str, tag: &'static str, label: &'static str, rtl: bool) -> Self {
        Self {
            repr: LocaleInfoRepr::Direct {
                id,
                tag,
                label,
                rtl,
            },
        }
    }

    /// Creates a locale entry whose `id`, `tag`, and `label` sit back-to-back in `data`, replacing
    /// three `&'static str` relocations with one while keeping `id`/`tag`/`label` `const fn`.
    #[doc(hidden)]
    pub const fn from_packed(data: &'static str, id_len: u32, tag_len: u32, rtl: bool) -> Self {
        Self {
            repr: LocaleInfoRepr::Packed {
                data,
                id_len,
                tag_len,
                rtl,
            },
        }
    }

    pub const fn id(&self) -> &'static str {
        match self.repr {
            LocaleInfoRepr::Direct { id, .. } => id,
            LocaleInfoRepr::Packed { data, id_len, .. } => slice_str(data, 0, id_len as usize),
        }
    }

    pub const fn tag(&self) -> &'static str {
        match self.repr {
            LocaleInfoRepr::Direct { tag, .. } => tag,
            LocaleInfoRepr::Packed {
                data,
                id_len,
                tag_len,
                ..
            } => {
                let start = id_len as usize;
                match start.checked_add(tag_len as usize) {
                    Some(end) => slice_str(data, start, end),
                    None => "",
                }
            }
        }
    }

    pub const fn label(&self) -> &'static str {
        match self.repr {
            LocaleInfoRepr::Direct { label, .. } => label,
            LocaleInfoRepr::Packed {
                data,
                id_len,
                tag_len,
                ..
            } => match (id_len as usize).checked_add(tag_len as usize) {
                Some(start) => slice_str(data, start, data.len()),
                None => "",
            },
        }
    }

    pub const fn rtl(&self) -> bool {
        match self.repr {
            LocaleInfoRepr::Direct { rtl, .. } | LocaleInfoRepr::Packed { rtl, .. } => rtl,
        }
    }
}

/// The error for a locale index the catalog doesn't have (a cold path of the loaders).
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn no_locale(locale: usize) -> String {
    format!("no locale {locale}")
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
    plurals: StrTable,
    plural_forms: &'static [[u32; 6]],
    locales: &'static [LocaleInfo],
    messages: MessageStore,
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
            plurals: StrTable::Slice(plurals),
            plural_forms,
            locales,
            messages: MessageStore::Slice(messages),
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

    /// Backs plural base-name fallback with a contiguous UTF-8 pool and `u32` byte offsets.
    #[doc(hidden)]
    pub const fn with_packed_plurals(mut self, pool: &'static str, offs: &'static [u32]) -> Self {
        self.plurals = StrTable::Packed { pool, offs };
        self
    }

    /// Stores the source locale separately from zero-initialized deferred slots and a pooled
    /// `(text_path, spans_path)` table for `codegen::generate_later` catalogs.
    #[doc(hidden)]
    pub const fn with_split_messages(
        mut self,
        source: &'static Messages,
        rest: &'static [Messages],
        web_pool: &'static str,
        web_offs: &'static [u32],
    ) -> Self {
        self.messages = MessageStore::Split {
            source,
            rest,
            web_assets: StrTable::Packed {
                pool: web_pool,
                offs: web_offs,
            },
        };
        self
    }

    /// Stores all embedded locale blobs in concatenated `text`/`spans` buffers indexed by `u32`
    /// byte offsets, keeping the per-locale `Messages` slots zero-initialized for isolation caches.
    #[doc(hidden)]
    pub const fn with_embedded_messages(
        mut self,
        text: &'static str,
        text_offs: &'static [u32],
        spans: &'static [u8],
        spans_offs: &'static [u32],
        slots: &'static [Messages],
    ) -> Self {
        self.messages = MessageStore::PackedEmbedded {
            text,
            text_offs,
            spans,
            spans_offs,
            slots,
        };
        self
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
        self.messages.web_assets(locale)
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

    pub(crate) fn get_message(&self, locale: usize, key: usize) -> Option<&'static str> {
        self.messages.get_message(locale, key)
    }

    pub(crate) fn get_message_isolated(&self, locale: usize, key: usize) -> Option<&'static str> {
        self.messages.get_message_isolated(locale, key)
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
        self.messages.present(locale)
    }

    /// Fills a locale the build left for run time (`Messages::later`) from its messages as one
    /// JSON object of key to message (the locale's layers merged, a later layer winning). Keys
    /// the program doesn't have are skipped, and a key the object lacks falls back through its
    /// BCP 47 parent locales to the source locale. A locale that's here already is left as it is.
    pub fn load_json(&self, locale: usize, json: &str) -> Result<(), String> {
        let Some(messages) = self.messages.slot(locale) else {
            return Err(no_locale(locale));
        };
        if self.messages.present(locale) {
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
        let Some(messages) = self.messages.slot(locale) else {
            return Err(no_locale(locale));
        };
        if self.messages.present(locale) {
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
        let Some(messages) = self.messages.slot(locale) else {
            return Err(no_locale(locale));
        };
        if self.messages.present(locale) {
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
        self.plurals.get(key.0 as usize).unwrap_or("")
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
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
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
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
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
