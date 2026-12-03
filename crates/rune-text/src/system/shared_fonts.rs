//! Process-wide shared default `fontique::Collection`, `SourceCache`, `FamilyAliases`, and
//! `LoadedFiles` for multi-window and thread-local `TextSystem`s constructed with default
//! (`fonts.is_empty()`) fonts.
//!
//! Custom non-empty `fonts` slices, `TextSystem::empty()`, and isolated unit-test instances keep
//! private collections so custom app fonts and parallel tests never interfere with each other.

use std::sync::{Arc, Mutex, OnceLock};

use parley::fontique::{Collection, CollectionOptions, FamilyId, SourceCache};

use crate::fonts::aliases::FamilyAliases;
use crate::fonts::default_fonts::DEFAULT_FONTS;
use crate::fonts::face_weights;
#[cfg(all(target_arch = "wasm32", feature = "embedded-fonts"))]
use crate::fonts::full_faces;
#[cfg(target_arch = "wasm32")]
use crate::fonts::platform_face;
use crate::fonts::system_fonts::LoadedFiles;

/// Coordinates collection-wide mutations across every `TextSystem` sharing one default
/// `fontique::Collection`.
#[derive(Default)]
pub(crate) struct SharedCollectionState {
    /// Count of runtime-added faces (`full_faces::ARRIVED`) already swapped into the shared
    /// collection, so `add_font` / `arrive` swaps faces once instead of racing across windows.
    pub(crate) faces_applied: Mutex<usize>,
    /// Monotonic union of CJK fallback `FamilyId`s registered in the shared collection, so one
    /// window's `sync_cjk_fallbacks` or `record_system_cjk_ids` never clears fallbacks loaded by
    /// another window.
    pub(crate) cjk_fallbacks: Mutex<Vec<FamilyId>>,
    /// Serializes non-CJK script fallback appends so concurrent windows never append duplicate
    /// `FamilyId`s to a `FallbackKey`.
    pub(crate) script_fallbacks: Mutex<()>,
}

/// Cloned per-`TextSystem` handles backed by one [`SharedDefaultFonts`] store.
pub(crate) struct SharedFontParts {
    pub(crate) collection: Collection,
    pub(crate) source_cache: SourceCache,
    pub(crate) registered: Vec<FamilyId>,
    pub(crate) family_aliases: FamilyAliases,
    pub(crate) font_files: LoadedFiles,
    pub(crate) state: Arc<SharedCollectionState>,
}

/// Process-wide template holding the default bundled faces (`DEFAULT_FONTS`) in a shared
/// `fontique::Collection` and `SourceCache` alongside shared alias and loaded-file tracking.
pub(crate) struct SharedDefaultFonts {
    collection: Collection,
    source_cache: SourceCache,
    registered: Vec<FamilyId>,
    family_aliases: FamilyAliases,
    font_files: LoadedFiles,
    state: Arc<SharedCollectionState>,
}

impl SharedDefaultFonts {
    /// Builds a fresh shared default store containing `DEFAULT_FONTS` (and web's `platform_face`).
    pub(crate) fn new() -> Self {
        let mut collection =
            Collection::new(CollectionOptions { shared: false, system_fonts: false });
        let mut family_aliases = FamilyAliases::new_shared();
        let mut registered = Vec::new();
        for data in DEFAULT_FONTS {
            let mut added = face_weights::register(&mut collection, &mut family_aliases, data);
            added.sort_unstable();
            registered.extend(added);
        }
        #[cfg(all(target_arch = "wasm32", feature = "embedded-fonts"))]
        full_faces::note_embedded_inter();
        #[cfg(target_arch = "wasm32")]
        platform_face::register(&mut collection);
        // Promote to a shared collection after initial registration so the template's local
        // `CommonData` starts synchronized with the shared backing store at version 0.
        collection.make_shared();
        Self {
            collection,
            source_cache: SourceCache::new_shared(),
            registered,
            family_aliases,
            font_files: LoadedFiles::new_shared(),
            state: Arc::new(SharedCollectionState::default()),
        }
    }

    /// The process-wide shared default store, initialized once on first default `TextSystem`.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn global() -> &'static Self {
        static DEFAULT: OnceLock<SharedDefaultFonts> = OnceLock::new();
        DEFAULT.get_or_init(Self::new)
    }

    /// Clones cheap shared handles for a new `TextSystem`.
    pub(crate) fn clone_parts(&self) -> SharedFontParts {
        SharedFontParts {
            collection: self.collection.clone(),
            source_cache: self.source_cache.clone(),
            registered: self.registered.clone(),
            family_aliases: self.family_aliases.clone(),
            font_files: self.font_files.clone(),
            state: Arc::clone(&self.state),
        }
    }
}

// Compile-time check that `SharedDefaultFonts` stays `Send + Sync` for lock-free `OnceLock` reuse.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedDefaultFonts>();
};

#[cfg(test)]
#[path = "shared_fonts_tests.rs"]
mod tests;
