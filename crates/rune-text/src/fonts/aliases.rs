//! Localized and alternate family-name aliases for `fontique::Collection`.
//!
//! `fontique::Collection::register_fonts` registers each face under its English-or-first family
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

use parley::FontFamilyName;
use parley::fontique::{Collection, FamilyId, FontInfo};
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

struct SharedAliasTable {
    map: HashMap<String, String>,
    gauge: procwatch::Lease,
}

fn alias_map_heap_bytes(map: &HashMap<String, String>) -> usize {
    let table = map.capacity() * (std::mem::size_of::<(String, String)>() + 1);
    let strings: usize = map.iter().map(|(k, v)| k.capacity() + v.capacity()).sum();
    table + strings
}

struct SharedAliases {
    /// Lock-free mirror of `by_lower.len()` so the common empty case acquires no lock.
    count: AtomicUsize,
    by_lower: RwLock<SharedAliasTable>,
}

/// Maps lowercase localized or alternate family names to the canonical family name registered in
/// `fontique::Collection`.
#[derive(Clone)]
pub(crate) struct FamilyAliases {
    inner: FamilyAliasesInner,
}

#[derive(Clone)]
enum FamilyAliasesInner {
    Private(HashMap<String, String>),
    Shared(Arc<SharedAliases>),
}

impl Default for FamilyAliases {
    fn default() -> Self {
        Self { inner: FamilyAliasesInner::Private(HashMap::new()) }
    }
}

impl FamilyAliases {
    /// A shared alias map backed by an `Arc<RwLock<...>>` so aliases recorded when one window
    /// loads a system or runtime font are immediately visible to every sibling `TextSystem`
    /// sharing the same `fontique::Collection`.
    pub(crate) fn new_shared() -> Self {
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
    pub(crate) fn private_heap_bytes(&self) -> usize {
        match &self.inner {
            FamilyAliasesInner::Private(map) => alias_map_heap_bytes(map),
            FamilyAliasesInner::Shared(_) => 0,
        }
    }

    /// Number of recorded aliases; strictly monotonic because aliases are insert-only.
    pub(crate) fn len(&self) -> usize {
        match &self.inner {
            FamilyAliasesInner::Private(map) => map.len(),
            FamilyAliasesInner::Shared(shared) => shared.count.load(Ordering::Acquire),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub(crate) fn is_shared_with(&self, other: &Self) -> bool {
        match (&self.inner, &other.inner) {
            (FamilyAliasesInner::Shared(a), FamilyAliasesInner::Shared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Records every localized family name from the `name` table of each face in `registered`
    /// (returned by `Collection::register_fonts`), aliasing it to the face's canonical family name
    /// in `collection`.
    pub(crate) fn record_faces(
        &mut self,
        collection: &mut Collection,
        data: &[u8],
        registered: &[(FamilyId, Vec<FontInfo>)],
    ) {
        for (id, fonts) in registered {
            let Some(canonical) = collection.family_name(*id).map(str::to_owned) else {
                continue;
            };
            let canonical_lower = canonical.to_lowercase();
            for font in fonts {
                self.record_face_names(data, font.index(), &canonical, &canonical_lower);
            }
        }
    }

    fn record_face_names(&mut self, data: &[u8], index: u32, canonical: &str, canonical_lower: &str) {
        let Ok(face) = FontRef::from_index(data, index) else {
            return;
        };
        let mut has_typographic = false;
        for s in face.localized_strings(StringId::TYPOGRAPHIC_FAMILY_NAME) {
            let name: String = s.chars().collect();
            if !name.trim().is_empty() {
                has_typographic = true;
                self.insert(&name, canonical, canonical_lower);
            }
        }
        for s in face.localized_strings(StringId::WWS_FAMILY_NAME) {
            let name: String = s.chars().collect();
            if !name.trim().is_empty() {
                self.insert(&name, canonical, canonical_lower);
            }
        }
        // Legacy ID 1: always read when ID 16 is absent (matching `fontique`'s family selection),
        // and also on base faces whose ID 1 carries the canonical family name without a subfamily
        // suffix (for fonts that set ID 16 only in English and put localized names in ID 1).
        let id1_names: Vec<String> = face
            .localized_strings(StringId::FAMILY_NAME)
            .map(|s| s.chars().collect::<String>())
            .filter(|s| !s.trim().is_empty())
            .collect();
        let include_id1 = !has_typographic
            || id1_names.iter().any(|name| name.to_lowercase() == canonical_lower);
        if include_id1 {
            for name in id1_names {
                self.insert(&name, canonical, canonical_lower);
            }
        }
    }

    /// Records `requested` as an alias for the sole family in `added` when `requested` does not
    /// already resolve directly in `collection` or through an existing alias (for platform-level
    /// aliases such as fontconfig or Android `<alias>` rules that do not appear in the font's own
    /// `name` table). Returns `true` when a new alias was added.
    pub(crate) fn record_requested(
        &mut self,
        collection: &mut Collection,
        requested: &str,
        added: &[FamilyId],
    ) -> bool {
        if requested.trim().is_empty() || self.resolve_id(collection, requested).is_some() {
            return false;
        }
        let [id] = added else {
            return false;
        };
        let Some(canonical) = collection.family_name(*id).map(str::to_owned) else {
            return false;
        };
        let canonical_lower = canonical.to_lowercase();
        self.insert(requested, &canonical, &canonical_lower)
    }

    fn insert(&mut self, alias: &str, canonical: &str, canonical_lower: &str) -> bool {
        let key = alias.to_lowercase();
        if key.is_empty() || key == canonical_lower {
            return false;
        }
        match &mut self.inner {
            FamilyAliasesInner::Private(map) => match map.entry(key) {
                std::collections::hash_map::Entry::Occupied(_) => false,
                std::collections::hash_map::Entry::Vacant(vac) => {
                    vac.insert(canonical.to_owned());
                    true
                }
            },
            FamilyAliasesInner::Shared(shared) => {
                let mut table = shared.by_lower.write().unwrap_or_else(|e| e.into_inner());
                match table.map.entry(key) {
                    std::collections::hash_map::Entry::Occupied(_) => false,
                    std::collections::hash_map::Entry::Vacant(vac) => {
                        vac.insert(canonical.to_owned());
                        shared.count.store(table.map.len(), Ordering::Release);
                        if procwatch::gauges_enabled() {
                            let bytes = alias_map_heap_bytes(&table.map);
                            table.gauge.set(bytes);
                        }
                        true
                    }
                }
            }
        }
    }

    /// Resolves `name` to a `FamilyId` in `collection`, checking direct canonical names first and
    /// falling back to registered localized/alternate aliases.
    pub(crate) fn resolve_id(&self, collection: &mut Collection, name: &str) -> Option<FamilyId> {
        collection.family_id(name).or_else(|| {
            if self.is_empty() {
                return None;
            }
            let lower = name.to_lowercase();
            match &self.inner {
                FamilyAliasesInner::Private(map) => {
                    let canonical = map.get(&lower)?;
                    collection.family_id(canonical)
                }
                FamilyAliasesInner::Shared(shared) => {
                    // Drop the read lock before touching `collection` to avoid any lock nesting.
                    let canonical = shared
                        .by_lower
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .map
                        .get(&lower)
                        .cloned()?;
                    collection.family_id(&canonical)
                }
            }
        })
    }

    /// Returns the canonical name registered in `collection` for `name` when `name` is an alias
    /// not directly registered in `collection`, or `name` itself otherwise.
    pub(crate) fn resolve_name<'a>(&'a self, collection: &mut Collection, name: &'a str) -> Cow<'a, str> {
        if self.is_empty() || collection.family_id(name).is_some() {
            return Cow::Borrowed(name);
        }
        let lower = name.to_lowercase();
        match &self.inner {
            FamilyAliasesInner::Private(map) => map
                .get(&lower)
                .map(|s| Cow::Borrowed(s.as_str()))
                .unwrap_or(Cow::Borrowed(name)),
            FamilyAliasesInner::Shared(shared) => shared
                .by_lower
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .map
                .get(&lower)
                .cloned()
                .map(Cow::Owned)
                .unwrap_or(Cow::Borrowed(name)),
        }
    }

    /// Rewrites any aliased `FontFamilyName::Named` entries in `families` to their canonical name
    /// in `collection` so Parley resolves them directly.
    pub(crate) fn resolve_family_names<'a>(
        &'a self,
        collection: &mut Collection,
        families: Vec<FontFamilyName<'a>>,
    ) -> Vec<FontFamilyName<'a>> {
        if self.is_empty() {
            return families;
        }
        match &self.inner {
            FamilyAliasesInner::Private(map) => families
                .into_iter()
                .map(|entry| match entry {
                    FontFamilyName::Named(name) => {
                        if collection.family_id(&name).is_some() {
                            FontFamilyName::Named(name)
                        } else if let Some(canonical) = map.get(&name.to_lowercase()) {
                            FontFamilyName::Named(Cow::Borrowed(canonical.as_str()))
                        } else {
                            FontFamilyName::Named(name)
                        }
                    }
                    generic => generic,
                })
                .collect(),
            FamilyAliasesInner::Shared(shared) => families
                .into_iter()
                .map(|entry| match entry {
                    FontFamilyName::Named(name) => {
                        if collection.family_id(&name).is_some() {
                            FontFamilyName::Named(name)
                        } else if let Some(canonical) = shared
                            .by_lower
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .map
                            .get(&name.to_lowercase())
                            .cloned()
                        {
                            FontFamilyName::Named(Cow::Owned(canonical))
                        } else {
                            FontFamilyName::Named(name)
                        }
                    }
                    generic => generic,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
#[path = "aliases_tests.rs"]
mod tests;
