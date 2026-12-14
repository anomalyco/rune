//! Process-wide shared `fontique::Collection`, `SourceCache`, `FamilyAliases`, and `LoadedFiles`
//! for multi-window and thread-local `TextSystem`s constructed with default (`fonts.is_empty()`)
//! or repeated custom `&'static [u8]` font slices.
//!
//! Each distinct custom `&'static [u8]` font set (up to [`MAX_CUSTOM_FONT_SETS`]) gets its own
//! isolated shared store keyed by exact `(ptr, len)` slice identities. `TextSystem::empty()`,
//! `TextSystem::with_config`, overflow custom font sets, and isolated unit-test instances keep
//! private collections so independent apps and parallel tests never interfere with each other.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use parley::fontique::{Collection, CollectionOptions, FamilyId, SourceCache};

use crate::fonts::aliases::FamilyAliases;
use crate::fonts::default_fonts;
use crate::fonts::face_weights::{self, FaceWeights};
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::fonts::platform_face;
use crate::fonts::system_fonts::LoadedFiles;

/// Maximum number of distinct custom `&'static [u8]` font sets retained in the process-wide cache.
/// Callers beyond this bound fall back to an isolated per-`TextSystem` collection.
pub(crate) const MAX_CUSTOM_FONT_SETS: usize = 8;

/// Cache key pairing the exact `(ptr, len)` slice identities of a custom font set with the
/// [`FaceWeights`] declaration snapshot active when it was registered, so a startup prewarm run
/// before `App::init` calls [`face_weights::set_face_weights`] never serves stale weights.
struct FontSetKey {
    slices: Box<[(usize, usize)]>,
    face_weights: &'static [FaceWeights],
}

impl FontSetKey {
    fn matches(&self, fonts: &[&'static [u8]], faces: &[FaceWeights]) -> bool {
        self.slices.iter().copied().eq(fonts.iter().copied().map(slice_identity))
            && face_weights::same_declared(self.face_weights, faces)
    }
}

type FontSetSlot = Arc<OnceLock<Arc<SharedDefaultFonts>>>;

#[inline]
fn slice_identity(data: &'static [u8]) -> (usize, usize) {
    (data.as_ptr() as usize, data.len())
}

/// Tracks runtime-added faces (`full_faces::ARRIVED`) already swapped into a shared
/// `fontique::Collection` and the deduplicated `FamilyId`s they registered, so sibling and
/// newly opened `TextSystem`s populate `fallbacks.own_families` identically to boot fonts.
#[derive(Default)]
pub(crate) struct SharedRuntimeFaces {
    pub(crate) applied: usize,
    pub(crate) families: Vec<FamilyId>,
    pub(crate) replaced_inter: bool,
}

/// Coordinates collection-wide mutations across every `TextSystem` sharing one
/// `fontique::Collection` (either the default store or a cached custom `&'static [u8]` font set).
pub(crate) struct SharedCollectionState {
    /// Count and registered `FamilyId`s of runtime-added faces (`full_faces::ARRIVED`) already
    /// swapped into the shared collection, so `add_font` / `add_static_font` / `arrive` swaps
    /// faces once instead of racing across windows.
    pub(crate) faces_applied: Mutex<SharedRuntimeFaces>,
    /// Monotonic union of CJK fallback `FamilyId`s registered in the shared collection, so one
    /// window's `sync_cjk_fallbacks` or `record_system_cjk_ids` never clears fallbacks loaded by
    /// another window.
    pub(crate) cjk_fallbacks: Mutex<Vec<FamilyId>>,
    /// Serializes non-CJK script fallback appends so concurrent windows never append duplicate
    /// `FamilyId`s to a `FallbackKey`.
    pub(crate) script_fallbacks: Mutex<()>,
    /// Shared `rune.text.fonts` lease for this shared `Collection`'s metadata (counted once across
    /// all windows sharing the collection).
    collection_gauge: Mutex<procwatch::Lease>,
    /// Monotonic counter bumped whenever any `TextSystem` sharing this collection registers new
    /// font faces, weights, or aliases into it, so sibling `TextSystem`s invalidate cached
    /// plain-ASCII plans and primary face lookups even when family/file counts are unchanged.
    mutation_epoch: AtomicU64,
}

impl Default for SharedCollectionState {
    fn default() -> Self {
        Self {
            faces_applied: Mutex::new(SharedRuntimeFaces::default()),
            cjk_fallbacks: Mutex::new(Vec::new()),
            script_fallbacks: Mutex::new(()),
            collection_gauge: Mutex::new(procwatch::Lease::empty(&crate::fonts::FONTS_GAUGE)),
            mutation_epoch: AtomicU64::new(0),
        }
    }
}

impl SharedCollectionState {
    pub(crate) fn set_collection_gauge(&self, bytes: usize) {
        if procwatch::gauges_enabled() {
            self.collection_gauge.lock().unwrap_or_else(|e| e.into_inner()).set(bytes);
        }
    }

    #[inline]
    pub(crate) fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn bump_mutation_epoch(&self) {
        self.mutation_epoch.fetch_add(1, Ordering::Release);
    }
}

/// Cloned per-`TextSystem` handles backed by one [`SharedDefaultFonts`] store.
pub(crate) struct SharedFontParts {
    pub(crate) collection: Collection,
    pub(crate) source_cache: SourceCache,
    pub(crate) registered: Vec<FamilyId>,
    pub(crate) family_aliases: FamilyAliases,
    pub(crate) font_files: LoadedFiles,
    pub(crate) state: Arc<SharedCollectionState>,
    pub(crate) has_embedded_inter: bool,
}

/// Process-wide template holding default bundled faces (`DEFAULT_FONTS`) or a cached custom
/// `&'static [u8]` font set in a shared `fontique::Collection` and `SourceCache` alongside shared
/// alias and loaded-file tracking. Callers passing custom fonts should prefer `static` slices
/// over `const` items so `(ptr, len)` cache keys remain address-stable across call sites.
pub(crate) struct SharedDefaultFonts {
    collection: Collection,
    source_cache: SourceCache,
    registered: Box<[FamilyId]>,
    family_aliases: FamilyAliases,
    font_files: LoadedFiles,
    state: Arc<SharedCollectionState>,
    has_embedded_inter: bool,
}

impl SharedDefaultFonts {
    /// Builds a fresh shared default store containing `DEFAULT_FONTS` (and web's `platform_face`).
    pub(crate) fn new() -> Self {
        Self::with_fonts(&[])
    }

    /// Builds a fresh shared font store containing `fonts` (or `DEFAULT_FONTS` when `fonts` is
    /// empty), keeping web's fallback fill-in and `platform_face` registration identical to
    /// `TextSystem::new_isolated`.
    pub(crate) fn with_fonts(fonts: &[&'static [u8]]) -> Self {
        Self::with_fonts_and_weights(fonts, face_weights::declared_snapshot())
    }

    /// Builds a fresh shared font store containing `fonts` registered consistently against a
    /// single [`FaceWeights`] declaration snapshot `faces`.
    pub(crate) fn with_fonts_and_weights(fonts: &[&'static [u8]], faces: &[FaceWeights]) -> Self {
        let mut collection =
            Collection::new(CollectionOptions { shared: false, system_fonts: false });
        let mut family_aliases = FamilyAliases::new_shared();
        let (registered, has_embedded_inter) = default_fonts::register_boot_fonts_with(
            &mut collection,
            &mut family_aliases,
            fonts,
            faces,
        );
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        platform_face::register(&mut collection);
        // Promote to a shared collection after initial registration so the template's local
        // `CommonData` starts synchronized with the shared backing store at version 0.
        collection.make_shared();
        Self {
            collection,
            source_cache: SourceCache::new_shared(),
            registered: registered.into_boxed_slice(),
            family_aliases,
            font_files: LoadedFiles::new_shared(),
            state: Arc::new(SharedCollectionState::default()),
            has_embedded_inter,
        }
    }

    /// The process-wide shared default store, initialized once on first default `TextSystem`.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn global() -> &'static Self {
        static DEFAULT: OnceLock<SharedDefaultFonts> = OnceLock::new();
        DEFAULT.get_or_init(Self::new)
    }

    /// The process-wide shared store for a non-empty custom `&'static [u8]` font set, initialized
    /// once outside the cache lock. Returns `None` once [`MAX_CUSTOM_FONT_SETS`] distinct custom
    /// sets are already cached so callers fall back to an isolated collection.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn for_custom(fonts: &[&'static [u8]]) -> Option<Arc<Self>> {
        static CUSTOM: CustomFontCache = CustomFontCache::new();
        debug_assert!(!fonts.is_empty(), "empty fonts should use SharedDefaultFonts::global()");
        CUSTOM.get_or_init(fonts)
    }

    /// Clones cheap shared handles for a new `TextSystem`.
    pub(crate) fn clone_parts(&self) -> SharedFontParts {
        SharedFontParts {
            collection: self.collection.clone(),
            source_cache: self.source_cache.clone(),
            registered: self.registered.to_vec(),
            family_aliases: self.family_aliases.clone(),
            font_files: self.font_files.clone(),
            state: Arc::clone(&self.state),
            has_embedded_inter: self.has_embedded_inter,
        }
    }
}

/// Bounded cache of shared font stores keyed by exact `(ptr, len)` tuples of `&'static [u8]`
/// slices. `'static` guarantees pointers and contents remain valid and immutable for the process
/// lifetime and are never freed or reused. Per-entry `OnceLock` slots keep the mutex unlocked
/// across font parsing while ensuring each distinct key is registered once.
#[derive(Default)]
pub(crate) struct CustomFontCache {
    entries: Mutex<Vec<(FontSetKey, FontSetSlot)>>,
}

impl CustomFontCache {
    pub(crate) const fn new() -> Self {
        Self { entries: Mutex::new(Vec::new()) }
    }

    /// Returns the shared store for `fonts` under the current [`face_weights::declared_snapshot`],
    /// or `None` when [`MAX_CUSTOM_FONT_SETS`] distinct custom font sets are already cached.
    pub(crate) fn get_or_init(&self, fonts: &[&'static [u8]]) -> Option<Arc<SharedDefaultFonts>> {
        let faces = face_weights::declared_snapshot();
        self.get_or_init_for_weights(fonts, faces, || {
            SharedDefaultFonts::with_fonts_and_weights(fonts, faces)
        })
    }

    /// Returns the shared store for `fonts` under the current [`face_weights::declared_snapshot`],
    /// running `build` at most once outside the cache mutex on first insertion, or `None` once
    /// [`MAX_CUSTOM_FONT_SETS`] entries are cached.
    #[cfg(test)]
    pub(crate) fn get_or_init_with(
        &self,
        fonts: &[&'static [u8]],
        build: impl FnOnce() -> SharedDefaultFonts,
    ) -> Option<Arc<SharedDefaultFonts>> {
        self.get_or_init_for_weights(fonts, face_weights::declared_snapshot(), build)
    }

    /// Returns the shared store for `(fonts, faces)`, running `build` at most once outside the
    /// cache mutex on first insertion, or `None` once [`MAX_CUSTOM_FONT_SETS`] entries are cached.
    pub(crate) fn get_or_init_for_weights(
        &self,
        fonts: &[&'static [u8]],
        faces: &'static [FaceWeights],
        build: impl FnOnce() -> SharedDefaultFonts,
    ) -> Option<Arc<SharedDefaultFonts>> {
        let slot = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, slot)) = entries.iter().find(|(k, _)| k.matches(fonts, faces)) {
                Arc::clone(slot)
            } else if entries.len() < MAX_CUSTOM_FONT_SETS {
                let key = FontSetKey {
                    slices: fonts.iter().copied().map(slice_identity).collect(),
                    face_weights: faces,
                };
                let slot = Arc::new(OnceLock::new());
                entries.push((key, Arc::clone(&slot)));
                slot
            } else {
                return None;
            }
        };
        Some(Arc::clone(slot.get_or_init(|| Arc::new(build()))))
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

// Compile-time check that shared stores stay `Send + Sync` for lock-free `OnceLock` reuse.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedDefaultFonts>();
    assert_send_sync::<CustomFontCache>();
};

#[cfg(test)]
#[path = "shared_fonts_tests.rs"]
mod tests;
