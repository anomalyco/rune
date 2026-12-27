//! Localized and alternate family-name aliases for `FontCollection`.
//!
//! `FontCollection::register_fonts` registers each face under its English-or-first family
//! name only (`TypographicFamily` ID 16, else `Family` ID 1). Platform font resolvers
//! (DirectWrite, CoreText, fontconfig, Android `fonts.xml`) resolve a family by any of its
//! localized or aliased names and return its font files, so registering those blobs alone leaves
//! `Collection::family_id(localized_name)` as `None`.
//!
//! [`FamilyAliases`] indexes the localized family names carried in each registered face's `name`
//! table (IDs 16, 21, and 1) — plus any unambiguous requested-name alias resolved by the platform
//! — mapping lowercase aliases to the canonical family name registered in `Collection`. Canonical
//! names in `Collection` always take precedence over aliases.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use crate::fonts::css::FontFamilyName;

use super::collection::{FaceInfo as FontInfo, FamilyId, FontCollection as Collection};
use rune_font::{FontRef, Name, name_id};

/// Runs `f` with the Unicode-lowercased form of `s`, using zero heap allocations for ASCII
/// strings up to 128 bytes (borrowing `s` directly when already lowercase, or folding into a
/// stack buffer) and preserving full Unicode case folding for non-ASCII strings.
pub fn with_lowercase<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    if s.is_ascii() {
        if !s.bytes().any(|b| b.is_ascii_uppercase()) {
            return f(s);
        }
        let mut buf = [0u8; 128];
        if s.len() <= buf.len() {
            for (dst, &src) in buf.iter_mut().zip(s.as_bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            if let Ok(lower) = std::str::from_utf8(&buf[..s.len()]) {
                return f(lower);
            }
        }
        return f(&s.to_ascii_lowercase());
    }
    f(&s.to_lowercase())
}

pub use rune_text_types::font_types::to_lowercase_owned;

/// Returns whether `s.to_lowercase() == raw.to_lowercase()`, where `non_ascii_lower` is
/// `(!raw.is_ascii()).then(|| raw.to_lowercase())`. Uses a zero-allocation ASCII fast path
/// whenever both strings are ASCII and preserves exact Unicode case folding otherwise.
#[cfg(any(target_vendor = "apple", target_os = "android", all(test, not(target_arch = "wasm32"))))]
pub fn eq_ignore_case_with_lower(s: &str, raw: &str, non_ascii_lower: Option<&str>) -> bool {
    match non_ascii_lower {
        None if s.is_ascii() => s.eq_ignore_ascii_case(raw),
        None => s.to_lowercase().eq_ignore_ascii_case(raw),
        Some(w) if s.is_ascii() => w.is_ascii() && s.eq_ignore_ascii_case(w),
        Some(w) => s.to_lowercase() == w,
    }
}

/// Visits every non-blank family-name string in `names` that [`FamilyAliases`] indexes for a face:
/// typographic family (ID 16), WWS family (ID 21), and legacy family (ID 1) when ID 16 is absent
/// or any ID 1 string matches `canonical_lower`.
pub(crate) fn for_each_face_family_name(
    names: &Name<'_>,
    canonical_lower: &str,
    scratch: &mut String,
    mut visit: impl FnMut(&str),
) {
    let mut has_typographic = false;
    for s in names.localized_strings(name_id::TYPO_FAMILY) {
        scratch.clear();
        scratch.extend(s.chars());
        if !scratch.trim().is_empty() {
            has_typographic = true;
            visit(scratch);
        }
    }
    for s in names.localized_strings(name_id::WWS_FAMILY) {
        scratch.clear();
        scratch.extend(s.chars());
        if !scratch.trim().is_empty() {
            visit(scratch);
        }
    }
    // Legacy ID 1: always read when ID 16 is absent (matching `FontCollection`'s family selection),
    // and also on base faces whose ID 1 carries the canonical family name without a subfamily
    // suffix (for fonts that set ID 16 only in English and put localized names in ID 1).
    let include_id1 = !has_typographic
        || names.localized_strings(name_id::FAMILY).any(|s| {
            scratch.clear();
            scratch.extend(s.chars());
            !scratch.trim().is_empty()
                && with_lowercase(scratch, |lower| lower == canonical_lower)
        });
    if include_id1 {
        for s in names.localized_strings(name_id::FAMILY) {
            scratch.clear();
            scratch.extend(s.chars());
            if !scratch.trim().is_empty() {
                visit(scratch);
            }
        }
    }
}

struct SharedAliasTable {
    map: HashMap<Box<str>, Arc<str>>,
    gauge: procwatch::Lease,
}

fn alias_map_heap_bytes(map: &HashMap<Box<str>, Arc<str>>) -> usize {
    let table = map.capacity() * (std::mem::size_of::<(Box<str>, Arc<str>)>() + 1);
    // Canonical `Arc<str>` values are cloned from `FontCollection` and already counted there.
    let keys: usize = map.keys().map(|k| k.len()).sum();
    table + keys
}

struct SharedAliases {
    /// Lock-free mirror of `by_lower.len()` so the common empty case acquires no lock.
    count: AtomicUsize,
    by_lower: RwLock<SharedAliasTable>,
}

/// Maps lowercase localized or alternate family names to the canonical family name registered in
/// `FontCollection`.
#[derive(Clone)]
pub struct FamilyAliases {
    inner: FamilyAliasesInner,
}

#[derive(Clone)]
enum FamilyAliasesInner {
    Private(HashMap<Box<str>, Arc<str>>),
    Shared(Arc<SharedAliases>),
}

impl Default for FamilyAliases {
    fn default() -> Self {
        Self {
            inner: FamilyAliasesInner::Private(HashMap::new()),
        }
    }
}

impl FamilyAliases {
    /// A shared alias map backed by an `Arc<RwLock<...>>` so aliases recorded when one window
    /// loads a system or runtime font are immediately visible to every sibling `TextSystem`
    /// sharing the same `FontCollection`.
    pub fn new_shared() -> Self {
        Self {
            inner: FamilyAliasesInner::Shared(Arc::new(SharedAliases {
                count: AtomicUsize::new(0),
                by_lower: RwLock::new(SharedAliasTable {
                    map: HashMap::new(),
                    gauge: procwatch::Lease::empty(&crate::fonts::FONTS_GAUGE),
                }),
            })),
        }
    }

    /// Heap bytes owned privately by this instance (`0` when shared, since `SharedAliases` reports
    /// its own table once on `rune.text.fonts`).
    pub fn private_heap_bytes(&self) -> usize {
        match &self.inner {
            FamilyAliasesInner::Private(map) => alias_map_heap_bytes(map),
            FamilyAliasesInner::Shared(_) => 0,
        }
    }

    /// Heap bytes owned by the shared alias table (`0` when private).
    pub fn shared_heap_bytes(&self) -> usize {
        match &self.inner {
            FamilyAliasesInner::Private(_) => 0,
            FamilyAliasesInner::Shared(shared) => {
                if shared.count.load(Ordering::Acquire) == 0 {
                    return 0;
                }
                let guard = shared.by_lower.read().unwrap_or_else(|e| e.into_inner());
                alias_map_heap_bytes(&guard.map)
            }
        }
    }

    /// Number of recorded aliases; strictly monotonic because aliases are insert-only.
    pub fn len(&self) -> usize {
        match &self.inner {
            FamilyAliasesInner::Private(map) => map.len(),
            FamilyAliasesInner::Shared(shared) => shared.count.load(Ordering::Acquire),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_shared_with(&self, other: &Self) -> bool {
        match (&self.inner, &other.inner) {
            (FamilyAliasesInner::Shared(a), FamilyAliasesInner::Shared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Records every localized family name from the `name` table of each face in `registered`
    /// (returned by `Collection::register_fonts`), aliasing it to the face's canonical family name
    /// in `collection`.
    pub fn record_faces(
        &mut self,
        collection: &Collection,
        data: &[u8],
        registered: &[(FamilyId, Vec<FontInfo>)],
    ) {
        let mut scratch = String::new();
        for (id, fonts) in registered {
            let Some(canonical) = collection.family_name(*id) else {
                continue;
            };
            with_lowercase(&canonical, |canonical_lower| {
                for font in fonts {
                    self.record_face_names(data, font.index(), &canonical, canonical_lower, &mut scratch);
                }
            });
        }
    }

    fn record_face_names(
        &mut self,
        data: &[u8],
        index: u32,
        canonical: &Arc<str>,
        canonical_lower: &str,
        scratch: &mut String,
    ) {
        if crate::fonts::WEB_PLATFORM_TEXT {
            return;
        }
        let Ok(face) = FontRef::from_index(data, index) else {
            return;
        };
        let Ok(names) = face.name() else {
            return;
        };
        for_each_face_family_name(&names, canonical_lower, scratch, |alias| {
            self.insert(alias, canonical, canonical_lower);
        });
    }

    /// Records `requested` as an alias for the sole family in `added` when `requested` does not
    /// already resolve directly in `collection` or through an existing alias (for platform-level
    /// aliases such as fontconfig or Android `<alias>` rules that do not appear in the font's own
    /// `name` table). Returns `true` when a new alias was added.
    pub fn record_requested(
        &mut self,
        collection: &Collection,
        requested: &str,
        added: &[FamilyId],
    ) -> bool {
        if requested.trim().is_empty() || self.resolve_id(collection, requested).is_some() {
            return false;
        }
        let [id] = added else {
            return false;
        };
        let Some(canonical) = collection.family_name(*id) else {
            return false;
        };
        with_lowercase(&canonical, |canonical_lower| {
            self.insert(requested, &canonical, canonical_lower)
        })
    }

    fn insert(&mut self, alias: &str, canonical: &Arc<str>, canonical_lower: &str) -> bool {
        with_lowercase(alias, |key| {
            if key.is_empty() || key == canonical_lower {
                return false;
            }
            match &mut self.inner {
                FamilyAliasesInner::Private(map) => {
                    if map.contains_key(key) {
                        return false;
                    }
                    map.insert(Box::from(key), Arc::clone(canonical));
                    true
                }
                FamilyAliasesInner::Shared(shared) => {
                    let mut table = shared.by_lower.write().unwrap_or_else(|e| e.into_inner());
                    if table.map.contains_key(key) {
                        return false;
                    }
                    table.map.insert(Box::from(key), Arc::clone(canonical));
                    shared.count.store(table.map.len(), Ordering::Release);
                    if procwatch::gauges_enabled() {
                        let bytes = alias_map_heap_bytes(&table.map);
                        table.gauge.set(bytes);
                    }
                    true
                }
            }
        })
    }

    /// Resolves `name` to a `FamilyId` in `collection`, checking direct canonical names first and
    /// falling back to registered localized/alternate aliases.
    pub fn resolve_id(&self, collection: &Collection, name: &str) -> Option<FamilyId> {
        collection.family_id(name).or_else(|| {
            if self.is_empty() {
                return None;
            }
            with_lowercase(name, |lower| match &self.inner {
                FamilyAliasesInner::Private(map) => {
                    let canonical = map.get(lower)?;
                    collection.family_id(canonical)
                }
                FamilyAliasesInner::Shared(shared) => {
                    // Drop the read lock before touching `collection` to avoid any lock nesting.
                    let canonical = shared
                        .by_lower
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .map
                        .get(lower)
                        .cloned()?;
                    collection.family_id(&canonical)
                }
            })
        })
    }

    /// Returns the canonical name registered in `collection` for `name` when `name` is an alias
    /// not directly registered in `collection`, or `name` itself otherwise.
    pub fn resolve_name<'a>(&'a self, collection: &Collection, name: &'a str) -> Cow<'a, str> {
        if self.is_empty() || collection.family_id(name).is_some() {
            return Cow::Borrowed(name);
        }
        with_lowercase(name, |lower| match &self.inner {
            FamilyAliasesInner::Private(map) => {
                Cow::Borrowed(map.get(lower).map_or(name, AsRef::as_ref))
            }
            FamilyAliasesInner::Shared(shared) => {
                // Drop the read lock before allocating the owned `String`.
                let canonical = shared
                    .by_lower
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .map
                    .get(lower)
                    .cloned();
                match canonical {
                    Some(s) => Cow::Owned(String::from(&*s)),
                    None => Cow::Borrowed(name),
                }
            }
        })
    }

    /// Rewrites any aliased `FontFamilyName::Named` entries in `families` to their canonical name
    /// in `collection` so shaping resolves them directly.
    pub fn resolve_family_names<'a>(
        &'a self,
        collection: &Collection,
        mut families: Vec<FontFamilyName<'a>>,
    ) -> Vec<FontFamilyName<'a>> {
        if self.is_empty() {
            return families;
        }
        match &self.inner {
            FamilyAliasesInner::Private(map) => {
                for entry in &mut families {
                    if let FontFamilyName::Named(name) = entry
                        && collection.family_id(name.as_ref()).is_none()
                        && let Some(canonical) =
                            with_lowercase(name.as_ref(), |lower| map.get(lower).map(AsRef::as_ref))
                    {
                        *name = Cow::Borrowed(canonical);
                    }
                }
            }
            FamilyAliasesInner::Shared(shared) => {
                for entry in &mut families {
                    if let FontFamilyName::Named(name) = entry
                        && collection.family_id(name.as_ref()).is_none()
                        && let Some(canonical) = with_lowercase(name.as_ref(), |lower| {
                            shared
                                .by_lower
                                .read()
                                .unwrap_or_else(|e| e.into_inner())
                                .map
                                .get(lower)
                                .cloned()
                        })
                    {
                        *name = Cow::Owned(String::from(&*canonical));
                    }
                }
            }
        }
        families
    }
}
