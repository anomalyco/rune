//! Process-wide shared `fontique::Collection`, `SourceCache`, `FamilyAliases`, and `LoadedFiles`
//! for multi-window and thread-local `TextSystem`s constructed with default (`fonts.is_empty()`)
//! or repeated custom `&'static [u8]` font slices.
//!
//! Each distinct custom `&'static [u8]` font set (up to [`MAX_CUSTOM_FONT_SETS`]) gets its own
//! isolated shared store keyed by exact `(ptr, len)` slice identities. `TextSystem::empty()`,
//! `TextSystem::with_config`, overflow custom font sets, and isolated unit-test instances keep
//! private collections so independent apps and parallel tests never interfere with each other.

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(test, feature = "embedded-sans"),
))]
use std::sync::atomic::AtomicU8;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use parley::fontique::{Collection as ParleyCollection, CollectionOptions, SourceCache};

use crate::fonts::collection::{FamilyId, FontCollection as Collection};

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
    /// Serializes draining pending `FontCollection` ops into the shared `parley::FontContext`.
    pub(crate) parley_sync_lock: Mutex<()>,
    /// Shared `rune.text.fonts` lease for this shared `Collection`'s metadata (counted once across
    /// all windows sharing the collection).
    collection_gauge: Mutex<procwatch::Lease>,
    /// Monotonic counter bumped whenever any `TextSystem` sharing this collection registers new
    /// font faces, weights, or aliases into it, so sibling `TextSystem`s invalidate cached
    /// plain-ASCII plans and primary face lookups even when family/file counts are unchanged.
    mutation_epoch: AtomicU64,
    /// Bitmask of native bundled Inter weights (`BundledInterMask`) currently registered in this
    /// shared collection (`ALL` for custom-font stores where lazy bundled Inter does not apply).
    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    bundled_inter_mask: AtomicU8,
    /// Serializes lazy inflation/registration of `Medium500` / `SemiBold600` into the shared
    /// collection so concurrent windows or `warm_fonts` never register duplicate faces.
    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    bundled_inter_lock: Mutex<()>,
}

impl Default for SharedCollectionState {
    fn default() -> Self {
        Self::with_bundled_inter(
            #[cfg(all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(test, feature = "embedded-sans"),
            ))]
            default_fonts::BundledInterMask::ALL,
        )
    }
}

impl SharedCollectionState {
    fn with_bundled_inter(
        #[cfg(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(test, feature = "embedded-sans"),
        ))]
        initial_mask: default_fonts::BundledInterMask,
    ) -> Self {
        Self {
            faces_applied: Mutex::new(SharedRuntimeFaces::default()),
            cjk_fallbacks: Mutex::new(Vec::new()),
            script_fallbacks: Mutex::new(()),
            parley_sync_lock: Mutex::new(()),
            collection_gauge: Mutex::new(procwatch::Lease::empty(&crate::fonts::FONTS_GAUGE)),
            mutation_epoch: AtomicU64::new(0),
            #[cfg(all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(test, feature = "embedded-sans"),
            ))]
            bundled_inter_mask: AtomicU8::new(initial_mask.bits()),
            #[cfg(all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(test, feature = "embedded-sans"),
            ))]
            bundled_inter_lock: Mutex::new(()),
        }
    }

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

    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn bundled_inter_mask(&self) -> default_fonts::BundledInterMask {
        default_fonts::BundledInterMask::from_bits(self.bundled_inter_mask.load(Ordering::Acquire))
    }

    /// Ensures every native bundled Inter face in `needed` is inflated and registered in
    /// `collection`. Fast-paths with a single atomic load once registered.
    #[cfg(all(
        test,
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    #[inline]
    pub(crate) fn ensure_bundled_inter(
        &self,
        collection: &mut Collection,
        needed: default_fonts::BundledInterMask,
    ) -> bool {
        self.ensure_bundled_inter_with_faces(collection, needed, face_weights::declared_snapshot)
    }

    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    #[inline]
    pub(crate) fn ensure_bundled_inter_with_faces(
        &self,
        collection: &mut Collection,
        needed: default_fonts::BundledInterMask,
        faces: impl FnOnce() -> &'static [FaceWeights],
    ) -> bool {
        if needed.is_empty() {
            return false;
        }
        let have = default_fonts::BundledInterMask::from_bits(
            self.bundled_inter_mask.load(Ordering::Acquire),
        );
        if have.contains(needed) {
            return false;
        }
        self.ensure_bundled_inter_slow(collection, needed, faces())
    }

    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    #[cold]
    #[inline(never)]
    fn ensure_bundled_inter_slow(
        &self,
        collection: &mut Collection,
        needed: default_fonts::BundledInterMask,
        faces: &[FaceWeights],
    ) -> bool {
        let missing_before = needed.difference(default_fonts::BundledInterMask::from_bits(
            self.bundled_inter_mask.load(Ordering::Acquire),
        ));
        default_fonts::preinflate_bundled_inter_mask(missing_before);
        let _guard = self.bundled_inter_lock.lock().unwrap_or_else(|e| e.into_inner());
        let have = default_fonts::BundledInterMask::from_bits(
            self.bundled_inter_mask.load(Ordering::Acquire),
        );
        let missing = needed.difference(have);
        if missing.is_empty() {
            return false;
        }
        default_fonts::register_bundled_inter_mask(collection, missing, faces);
        self.bundled_inter_mask.store(have.union(missing).bits(), Ordering::Release);
        self.bump_mutation_epoch();
        true
    }
}

/// Cloned per-`TextSystem` handles backed by one [`SharedDefaultFonts`] store.
pub(crate) struct SharedFontParts {
    pub(crate) collection: Collection,
    pub(crate) parley_collection: ParleyCollection,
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
    parley_collection: ParleyCollection,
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
        let mut collection = Collection::new_for_parley_sync();
        let mut family_aliases = FamilyAliases::new_shared();
        #[cfg(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(test, feature = "embedded-sans"),
        ))]
        let (registered, has_embedded_inter, initial_mask) = if fonts.is_empty() {
            let mask = default_fonts::BundledInterMask::REGULAR_400;
            let registered =
                default_fonts::register_bundled_inter_mask(&mut collection, mask, faces);
            (registered, false, mask)
        } else {
            let (registered, has_embedded_inter) = default_fonts::register_boot_fonts_with(
                &mut collection,
                &mut family_aliases,
                fonts,
                faces,
            );
            (registered, has_embedded_inter, default_fonts::BundledInterMask::ALL)
        };
        #[cfg(not(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(test, feature = "embedded-sans"),
        )))]
        let (registered, has_embedded_inter) = default_fonts::register_boot_fonts_with(
            &mut collection,
            &mut family_aliases,
            fonts,
            faces,
        );
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        platform_face::register(&mut collection);
        let mut parley_collection =
            ParleyCollection::new(CollectionOptions { shared: false, system_fonts: false });
        crate::system::fonts::apply_ops_to_parley(
            &mut parley_collection,
            collection.take_pending_ops(),
        );
        collection.make_shared();
        parley_collection.make_shared();
        Self {
            collection,
            parley_collection,
            source_cache: SourceCache::new_shared(),
            registered: registered.into_boxed_slice(),
            family_aliases,
            font_files: LoadedFiles::new_shared(),
            state: Arc::new(SharedCollectionState::with_bundled_inter(
                #[cfg(all(
                    not(all(target_arch = "wasm32", target_os = "unknown")),
                    any(test, feature = "embedded-sans"),
                ))]
                initial_mask,
            )),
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

    /// Inflates and registers any remaining native bundled Inter weights (`Medium500`,
    /// `SemiBold600`) into this shared store after `Regular400` has already been published.
    #[cfg(all(
        test,
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    pub(crate) fn bundled_inter_mask(&self) -> default_fonts::BundledInterMask {
        self.state.bundled_inter_mask()
    }

    #[cfg(all(
        test,
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    pub(crate) fn warm_remaining_bundled_inter(&self) {
        let mut collection = self.collection.clone();
        if self.state.ensure_bundled_inter(&mut collection, default_fonts::BundledInterMask::ALL) {
            let _guard = self.state.parley_sync_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut parley = self.parley_collection.clone();
            crate::system::fonts::apply_ops_to_parley(&mut parley, collection.take_pending_ops());
            collection.finish_parley_sync();
        }
    }

    /// Clones cheap shared handles for a new `TextSystem`.
    pub(crate) fn clone_parts(&self) -> SharedFontParts {
        SharedFontParts {
            collection: self.collection.clone(),
            parley_collection: self.parley_collection.clone(),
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
