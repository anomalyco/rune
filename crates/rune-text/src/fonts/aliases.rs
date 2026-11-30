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

use parley::FontFamilyName;
use parley::fontique::{Collection, FamilyId, FontInfo};
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

/// Maps lowercase localized or alternate family names to the canonical family name registered in
/// `fontique::Collection`.
#[derive(Default)]
pub(crate) struct FamilyAliases {
    by_lower: HashMap<String, String>,
}

impl FamilyAliases {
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
        if key.is_empty() || key == canonical_lower || self.by_lower.contains_key(&key) {
            return false;
        }
        self.by_lower.insert(key, canonical.to_owned());
        true
    }

    /// Resolves `name` to a `FamilyId` in `collection`, checking direct canonical names first and
    /// falling back to registered localized/alternate aliases.
    pub(crate) fn resolve_id(&self, collection: &mut Collection, name: &str) -> Option<FamilyId> {
        collection.family_id(name).or_else(|| {
            if self.by_lower.is_empty() {
                return None;
            }
            let canonical = self.by_lower.get(&name.to_lowercase())?;
            collection.family_id(canonical)
        })
    }

    /// Returns the canonical name registered in `collection` for `name` when `name` is an alias
    /// not directly registered in `collection`, or `name` itself otherwise.
    pub(crate) fn resolve_name<'a>(&'a self, collection: &mut Collection, name: &'a str) -> &'a str {
        if self.by_lower.is_empty() || collection.family_id(name).is_some() {
            return name;
        }
        self.by_lower
            .get(&name.to_lowercase())
            .map(String::as_str)
            .unwrap_or(name)
    }

    /// Rewrites any aliased `FontFamilyName::Named` entries in `families` to their canonical name
    /// in `collection` so Parley resolves them directly.
    pub(crate) fn resolve_family_names<'a>(
        &'a self,
        collection: &mut Collection,
        families: Vec<FontFamilyName<'a>>,
    ) -> Vec<FontFamilyName<'a>> {
        if self.by_lower.is_empty() {
            return families;
        }
        families
            .into_iter()
            .map(|entry| match entry {
                FontFamilyName::Named(name) => {
                    if collection.family_id(&name).is_some() {
                        FontFamilyName::Named(name)
                    } else if let Some(canonical) = self.by_lower.get(&name.to_lowercase()) {
                        FontFamilyName::Named(Cow::Borrowed(canonical.as_str()))
                    } else {
                        FontFamilyName::Named(name)
                    }
                }
                generic => generic,
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "aliases_tests.rs"]
mod tests;
