//! The fonts text falls back to when the app registers none, with `embedded-sans` / `embedded-mono`
//! (both enabled by `embedded-fonts`): Inter on native (pre-packed as raw DEFLATE streams and
//! inflated lazily per face), Inter (`embedded-sans`) and IBM Plex Mono (`embedded-mono`) on web.
//! An app that registers its own fonts (`AppSpec::fonts`) builds without those features and carries
//! none of their bytes — or, even with them enabled, pays zero decompression and zero heap RAM when
//! custom fonts are supplied.

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
use std::sync::Arc;
#[cfg(any(any(test, feature = "test-hooks"), feature = "embedded-sans"))]
use std::sync::OnceLock;

#[cfg(any(any(test, feature = "test-hooks"), feature = "embedded-sans"))]
use super::blob::FontBlob as Blob;
use super::collection::{FamilyId, FontCollection as Collection};

use super::aliases::FamilyAliases;
use super::face_weights;

/// Canonical family name of the bundled default Inter faces (Regular 400, Medium 500, SemiBold 600).
#[cfg(any(any(test, feature = "test-hooks"), feature = "embedded-sans"))]
pub const BUNDLED_INTER_FAMILY: &str = "Inter";

/// Canonical OS/2 weights of the three bundled default Inter faces, in bundled order.
#[cfg(any(any(test, feature = "test-hooks"), feature = "embedded-sans"))]
pub const BUNDLED_INTER_WEIGHTS: [f32; 3] = [400.0, 500.0, 600.0];

/// Explicit bitmask of native bundled Inter weights (`Regular400`, `Medium500`, `SemiBold600`)
/// registered into a shared default collection.
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BundledInterMask(u8);

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
))]
impl BundledInterMask {
    pub const NONE: Self = Self(0);
    pub const REGULAR_400: Self = Self(1 << 0);
    pub const MEDIUM_500: Self = Self(1 << 1);
    pub const SEMIBOLD_600: Self = Self(1 << 2);
    pub const ALL: Self =
        Self(Self::REGULAR_400.0 | Self::MEDIUM_500.0 | Self::SEMIBOLD_600.0);

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & Self::ALL.0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Returns the bundled Inter face mask needed to match CSS Fonts Level 4 weight selection
    /// identically to a fully-warmed `[400, 500, 600]` collection (zero timing variance):
    /// - `<= 400.0` (and non-finite) always selects `Regular400`;
    /// - `400.0 < w <= 500.0` searches ascending to `500` and selects `Medium500`;
    /// - `500.0 < w < 550.0` loads both `Medium500` and `SemiBold600` for exact parity;
    /// - `>= 550.0` selects `SemiBold600`.
    #[inline]
    pub const fn for_weight(weight: f32, has_face_weight_overrides: bool) -> Self {
        if has_face_weight_overrides {
            Self(Self::MEDIUM_500.0 | Self::SEMIBOLD_600.0)
        } else if !weight.is_finite() || weight <= 400.0 {
            Self::NONE
        } else if weight <= 500.0 {
            Self::MEDIUM_500
        } else if weight < 550.0 {
            Self(Self::MEDIUM_500.0 | Self::SEMIBOLD_600.0)
        } else {
            Self::SEMIBOLD_600
        }
    }
}

/// Canonical family name of the bundled web monospace face.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-mono"), any(test, feature = "test-hooks")))]
const BUNDLED_MONO_FAMILY: &str = "IBM Plex Mono";

/// Number of bundled cut-Inter faces on web (Regular, Medium, SemiBold).
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"), any(test, feature = "test-hooks")))]
pub const EMBEDDED_INTER_COUNT: usize = 3;

/// Number of bundled default faces registered when the caller passes no custom fonts.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const DEFAULT_FONTS_CAPACITY: usize =
    if cfg!(any(any(test, feature = "test-hooks"), feature = "embedded-sans")) { 3 } else { 0 };
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[allow(dead_code)]
const DEFAULT_FONTS_CAPACITY: usize =
    (if cfg!(any(any(test, feature = "test-hooks"), feature = "embedded-sans")) { 3 } else { 0 })
        + (if cfg!(any(any(test, feature = "test-hooks"), feature = "embedded-mono")) { 1 } else { 0 });

// Back each embedded font payload with a single `static` byte array so every `const` reference
// across CGUs and crates shares one `.rodata` symbol without altering `pub const` signatures.
#[cfg(any(
    any(test, feature = "test-hooks"),
    feature = "embedded-sans",
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-mono"),
))]
#[allow(unused_macros)]
macro_rules! static_bytes {
    ($name:ident, $bytes:expr) => {
        static $name: [u8; $bytes.len()] = *$bytes;
    };
}

// macOS keeps the full `assets/Inter-*.ttf` faces because CoreGraphics' y-autohinter looks up
// `'o'` and `'X'` by `post` format 2 glyph name. Every other native/WASI target embeds the
// unhinted `assets/web/Inter-*.ttf` copies (identical cmap, metrics, advances, shaping, and design
// outlines, without TrueType hints or glyph names) so `WindfoilChromium`, `WindfoilRgb`, and
// DirectWrite draw Inter's design outlines instead of stretching small sizes vertically (#13540).
#[cfg(all(target_os = "macos", feature = "embedded-sans"))]
static_bytes!(PACKED_NATIVE_INTER_REGULAR, include_bytes!("../../assets/Inter-Regular.ttf.deflate"));
#[cfg(all(target_os = "macos", feature = "embedded-sans"))]
static_bytes!(PACKED_NATIVE_INTER_MEDIUM, include_bytes!("../../assets/Inter-Medium.ttf.deflate"));
#[cfg(all(target_os = "macos", feature = "embedded-sans"))]
static_bytes!(PACKED_NATIVE_INTER_SEMIBOLD, include_bytes!("../../assets/Inter-SemiBold.ttf.deflate"));

#[cfg(all(not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
static_bytes!(PACKED_NATIVE_INTER_REGULAR, include_bytes!("../../assets/web/Inter-Regular.ttf.deflate"));
#[cfg(all(not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
static_bytes!(PACKED_NATIVE_INTER_MEDIUM, include_bytes!("../../assets/web/Inter-Medium.ttf.deflate"));
#[cfg(all(not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
static_bytes!(PACKED_NATIVE_INTER_SEMIBOLD, include_bytes!("../../assets/web/Inter-SemiBold.ttf.deflate"));

/// Pre-packed raw RFC 1951 DEFLATE level-9 payloads of the three native bundled Inter faces
/// (Regular, Medium, SemiBold).
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
pub const PACKED_NATIVE_INTER: [&[u8]; 3] = [
    &PACKED_NATIVE_INTER_REGULAR,
    &PACKED_NATIVE_INTER_MEDIUM,
    &PACKED_NATIVE_INTER_SEMIBOLD,
];

/// Exact uncompressed byte lengths of [`PACKED_NATIVE_INTER`] (Regular, Medium, SemiBold), kept in
/// sync with `assets/Inter-*.ttf` (macOS) and `assets/web/Inter-*.ttf` (other native/WASI targets)
/// by `packed_native_inter_inflates_byte_for_byte_and_shrinks_binary_payload`.
#[cfg(all(target_os = "macos", feature = "embedded-sans"))]
pub const UNPACKED_NATIVE_INTER_LENS: [usize; 3] = [411_640, 417_300, 419_744];
#[cfg(all(not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
pub const UNPACKED_NATIVE_INTER_LENS: [usize; 3] = [292_856, 297_888, 297_952];

#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
static_bytes!(DEFAULT_INTER_REGULAR, include_bytes!("../../assets/Inter-Regular.ttf"));
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
static_bytes!(DEFAULT_INTER_MEDIUM, include_bytes!("../../assets/Inter-Medium.ttf"));
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
static_bytes!(DEFAULT_INTER_SEMIBOLD, include_bytes!("../../assets/Inter-SemiBold.ttf"));

#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
static_bytes!(DEFAULT_INTER_REGULAR, include_bytes!("../../assets/web/Inter-Regular.ttf"));
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
static_bytes!(DEFAULT_INTER_MEDIUM, include_bytes!("../../assets/web/Inter-Medium.ttf"));
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
static_bytes!(DEFAULT_INTER_SEMIBOLD, include_bytes!("../../assets/web/Inter-SemiBold.ttf"));

/// Raw uncompressed native Inter bytes for unit tests that pass `&'static [u8]` font slices
/// directly (`measure/tests.rs`, `layout/shaper_tests.rs`, `default_fonts_tests.rs`). Never
/// compiled into non-test binaries.
#[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub const DEFAULT_FONTS: &[&[u8]] = &[
    &DEFAULT_INTER_REGULAR,
    &DEFAULT_INTER_MEDIUM,
    &DEFAULT_INTER_SEMIBOLD,
];

// Inter without TrueType hinting or glyph names (`scripts/web-fonts.sh`): the web rasterizes
// with Rune's own pipeline, which reads neither. Cut to Latin, Greek and Cyrillic text, under
// half the full faces, which the app fetches on demand once shaped text actually uses them
// (`full_faces`).
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans", not(feature = "web-platform-text")), any(test, feature = "test-hooks")))]
static_bytes!(EMBEDDED_INTER_REGULAR, include_bytes!("../../assets/web/first/Inter-Regular.ttf"));
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans", not(feature = "web-platform-text")), any(test, feature = "test-hooks")))]
static_bytes!(EMBEDDED_INTER_MEDIUM, include_bytes!("../../assets/web/first/Inter-Medium.ttf"));
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans", not(feature = "web-platform-text")), any(test, feature = "test-hooks")))]
static_bytes!(EMBEDDED_INTER_SEMIBOLD, include_bytes!("../../assets/web/first/Inter-SemiBold.ttf"));

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans", not(feature = "web-platform-text")), any(test, feature = "test-hooks")))]
static EMBEDDED_INTER_BYTES: [&[u8]; EMBEDDED_INTER_COUNT] = [
    &EMBEDDED_INTER_REGULAR,
    &EMBEDDED_INTER_MEDIUM,
    &EMBEDDED_INTER_SEMIBOLD,
];
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans", feature = "web-platform-text", not(any(test, feature = "test-hooks"))))]
static EMBEDDED_INTER_BYTES: [&[u8]; EMBEDDED_INTER_COUNT] = [&[], &[], &[]];

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-mono", not(feature = "web-platform-text")), any(test, feature = "test-hooks")))]
static_bytes!(EMBEDDED_MONO_REGULAR, include_bytes!("../../assets/IBMPlexMono-Regular.ttf"));

/// Bundled web monospace face (`IBMPlexMono-Regular.ttf`, ~152 KiB), gated on `embedded-mono` so
/// web apps using bundled Inter with a custom or browser monospace font omit these bytes.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-mono", not(feature = "web-platform-text")), any(test, feature = "test-hooks")))]
static EMBEDDED_MONO_BYTES: &[u8] = &EMBEDDED_MONO_REGULAR;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-mono", feature = "web-platform-text", not(any(test, feature = "test-hooks"))))]
static EMBEDDED_MONO_BYTES: &[u8] = &[];

#[cfg(all(target_arch = "wasm32", target_os = "unknown", any(test, feature = "test-hooks")))]
pub const DEFAULT_FONTS: &[&[u8]] = &[
    &EMBEDDED_INTER_REGULAR,
    &EMBEDDED_INTER_MEDIUM,
    &EMBEDDED_INTER_SEMIBOLD,
    &EMBEDDED_MONO_REGULAR,
];

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
static NATIVE_INTER_BYTES: [OnceLock<Arc<[u8]>>; 3] =
    [OnceLock::new(), OnceLock::new(), OnceLock::new()];

/// Lazily inflates native bundled Inter face `index` (`0..3`: Regular, Medium, SemiBold) once on
/// first demand into a shared `Arc<[u8]>`, so apps supplying custom `AppSpec::fonts` pay zero
/// decompression and zero heap RAM.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "embedded-sans"))]
pub fn native_inter_bytes(index: usize) -> &'static Arc<[u8]> {
    NATIVE_INTER_BYTES[index].get_or_init(|| {
        let packed = PACKED_NATIVE_INTER[index];
        let expected_len = UNPACKED_NATIVE_INTER_LENS[index];
        let mut raw = Vec::with_capacity(expected_len);
        let consumed = rune_deflate::inflate_raw_stream(packed, 0, &mut raw, 1_048_576)
            .expect("bundled Inter font deflate payload must be valid");
        debug_assert_eq!(consumed, packed.len());
        debug_assert_eq!(raw.len(), expected_len);
        Arc::from(raw)
    })
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(any(test, feature = "test-hooks"), feature = "embedded-sans")))]
static NATIVE_INTER_BLOBS: [OnceLock<Blob>; 3] =
    [OnceLock::new(), OnceLock::new(), OnceLock::new()];

/// Returns the cached `FontBlob` handle for native bundled Inter face `index` (`0..3`:
/// Regular, Medium, SemiBold), inflating that face lazily on first load.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(any(test, feature = "test-hooks"), feature = "embedded-sans")))]
pub fn native_inter_blob(index: usize) -> &'static Blob {
    NATIVE_INTER_BLOBS[index].get_or_init(|| {
        #[cfg(feature = "embedded-sans")]
        {
            Blob::from_arc_slice(Arc::clone(native_inter_bytes(index)))
        }
        #[cfg(not(feature = "embedded-sans"))]
        {
            Blob::from_static(DEFAULT_FONTS[index])
        }
    })
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"), any(test, feature = "test-hooks")))]
static EMBEDDED_INTER_BLOBS: OnceLock<[Blob; EMBEDDED_INTER_COUNT]> = OnceLock::new();

/// Returns the cached `FontBlob` handle for cut-Inter face `index` (`0..3`: Regular, Medium,
/// SemiBold) so shared and isolated collections share canonical blob IDs for O(1) detection.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"), any(test, feature = "test-hooks")))]
pub fn embedded_inter_blob(index: usize) -> &'static Blob {
    let blobs = EMBEDDED_INTER_BLOBS
        .get_or_init(|| EMBEDDED_INTER_BYTES.map(Blob::from_static));
    &blobs[index]
}

/// Whether `blob_id` matches one of the bundled cut-Inter faces (`0..3`), checked in O(1) against
/// the cached handles without locking or allocating.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"), any(test, feature = "test-hooks")))]
#[inline]
pub fn is_embedded_inter_blob_id(blob_id: u64) -> bool {
    EMBEDDED_INTER_BLOBS
        .get()
        .is_some_and(|blobs| blobs.iter().any(|b| b.id() == blob_id))
}

/// Pre-inflates the raw DEFLATE payloads for every native bundled Inter face in `mask` into the
/// process-wide `OnceLock` cache so callers can decompress outside collection locks.
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
))]
pub fn preinflate_bundled_inter_mask(mask: BundledInterMask) {
    for i in 0..BUNDLED_INTER_WEIGHTS.len() {
        if (mask.bits() & (1u8 << i)) != 0 {
            let _ = native_inter_blob(i);
        }
    }
}

/// Registers only the native bundled Inter faces selected by `mask` into `collection`, applying
/// `faces` weight overrides in O(1) without scanning OpenType `name` records.
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
))]
pub fn register_bundled_inter_mask(
    collection: &mut Collection,
    mask: BundledInterMask,
    faces: &[face_weights::FaceWeights],
) -> Vec<FamilyId> {
    let mut registered = Vec::with_capacity(mask.bits().count_ones() as usize);
    for (i, &weight) in BUNDLED_INTER_WEIGHTS.iter().enumerate() {
        if (mask.bits() & (1u8 << i)) == 0 {
            continue;
        }
        let mut added = face_weights::register_canonical_blob_with(
            collection,
            native_inter_blob(i).clone(),
            BUNDLED_INTER_FAMILY,
            weight,
            faces,
        );
        rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
        registered.extend(added);
    }
    registered
}

/// Registers web boot-time fonts (`fonts`, plus whichever of bundled cut-Inter and bundled IBM
/// Plex Mono are enabled by `(embed_inter, embed_mono)` and not already supplied by `fonts`).
/// Returns `(registered_family_ids, has_embedded_inter)` where `registered_family_ids` contains
/// `fonts`' families when non-empty, or the bundled families when `fonts` is empty.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), any(test, feature = "test-hooks")))]
pub fn register_web_boot_fonts_with(
    collection: &mut Collection,
    family_aliases: &mut FamilyAliases,
    fonts: &[&'static [u8]],
    faces: &[face_weights::FaceWeights],
    embed_inter: bool,
    embed_mono: bool,
) -> (Vec<FamilyId>, bool) {
    if crate::fonts::WEB_PLATFORM_TEXT {
        return (Vec::new(), false);
    }
    let mut registered = Vec::with_capacity(if fonts.is_empty() {
        (if embed_inter { 3 } else { 0 }) + (if embed_mono { 1 } else { 0 })
    } else {
        fonts.len()
    });
    for data in fonts {
        let mut added = face_weights::register_with(collection, family_aliases, data, faces);
        rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
        registered.extend(added);
    }
    // A web app's own fonts first: each embedded family fills in only when the app brought
    // none of it, so bundled faces never stand in for the app's own. Full Inter faces are
    // fetched on demand only once shaped text actually uses cut-Inter or explicitly names Inter.
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"), any(test, feature = "test-hooks")))]
    let has_embedded_inter = if embed_inter
        && (fonts.is_empty()
            || family_aliases.resolve_id(collection, BUNDLED_INTER_FAMILY).is_none())
    {
        for (i, &weight) in BUNDLED_INTER_WEIGHTS.iter().enumerate() {
            let mut added = face_weights::register_canonical_blob_with(
                collection,
                embedded_inter_blob(i).clone(),
                BUNDLED_INTER_FAMILY,
                weight,
                faces,
            );
            if fonts.is_empty() {
                rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
                registered.extend(added);
            }
        }
        true
    } else {
        false
    };
    #[cfg(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-sans"), any(test, feature = "test-hooks"))))]
    let has_embedded_inter = {
        let _ = embed_inter;
        false
    };
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-mono"), any(test, feature = "test-hooks")))]
    if embed_mono
        && (fonts.is_empty()
            || family_aliases.resolve_id(collection, BUNDLED_MONO_FAMILY).is_none())
    {
        let mut added =
            face_weights::register_with(collection, family_aliases, EMBEDDED_MONO_BYTES, faces);
        if fonts.is_empty() {
            rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
            registered.extend(added);
        }
    }
    #[cfg(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-mono"), any(test, feature = "test-hooks"))))]
    let _ = embed_mono;
    (registered, has_embedded_inter)
}

/// Registers the bundled default faces into `collection` for isolated `FontConfig` construction.
pub fn register_bundled_fonts(
    collection: &mut Collection,
    family_aliases: &mut FamilyAliases,
) -> Vec<FamilyId> {
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(any(test, feature = "test-hooks"), feature = "embedded-sans")))]
    {
        let _ = family_aliases;
        let mut registered = Vec::with_capacity(DEFAULT_FONTS_CAPACITY);
        let faces = face_weights::declared_snapshot();
        for (i, &weight) in BUNDLED_INTER_WEIGHTS.iter().enumerate() {
            let mut added = face_weights::register_canonical_blob_with(
                collection,
                native_inter_blob(i).clone(),
                BUNDLED_INTER_FAMILY,
                weight,
                faces,
            );
            rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
            registered.extend(added);
        }
        registered
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let (registered, _) = register_web_boot_fonts_with(
            collection,
            family_aliases,
            &[],
            face_weights::declared_snapshot(),
            cfg!(any(any(test, feature = "test-hooks"), feature = "embedded-sans")),
            cfg!(any(any(test, feature = "test-hooks"), feature = "embedded-mono")),
        );
        registered
    }
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), not(any(any(test, feature = "test-hooks"), feature = "embedded-sans"))))]
    {
        let _ = (collection, family_aliases);
        Vec::new()
    }
}

/// Registers boot-time fonts (`fonts`, or bundled defaults when empty) into `collection` and
/// `family_aliases`. On web with `embedded-sans`, registers the bundled cut-Inter faces through
/// [`embedded_inter_blob`] whenever `fonts` omits `"Inter"` and returns `true` in the second
/// tuple element so the owning `TextSystem` tracks cut-Inter demand during shaping.
pub fn register_boot_fonts(
    collection: &mut Collection,
    family_aliases: &mut FamilyAliases,
    fonts: &[&'static [u8]],
) -> (Vec<FamilyId>, bool) {
    register_boot_fonts_with(
        collection,
        family_aliases,
        fonts,
        face_weights::declared_snapshot(),
    )
}

/// Registers boot-time fonts using a single consistent [`face_weights::FaceWeights`] snapshot so
/// every face in the store observes the same declared overrides even if [`face_weights::set_face_weights`]
/// runs concurrently during startup prewarming.
pub fn register_boot_fonts_with(
    collection: &mut Collection,
    family_aliases: &mut FamilyAliases,
    fonts: &[&'static [u8]],
    faces: &[face_weights::FaceWeights],
) -> (Vec<FamilyId>, bool) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        register_web_boot_fonts_with(
            collection,
            family_aliases,
            fonts,
            faces,
            cfg!(any(any(test, feature = "test-hooks"), feature = "embedded-sans")),
            cfg!(any(any(test, feature = "test-hooks"), feature = "embedded-mono")),
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let mut registered =
            Vec::with_capacity(if fonts.is_empty() { DEFAULT_FONTS_CAPACITY } else { fonts.len() });
        if fonts.is_empty() {
            #[cfg(any(any(test, feature = "test-hooks"), feature = "embedded-sans"))]
            for (i, &weight) in BUNDLED_INTER_WEIGHTS.iter().enumerate() {
                let mut added = face_weights::register_canonical_blob_with(
                    collection,
                    native_inter_blob(i).clone(),
                    BUNDLED_INTER_FAMILY,
                    weight,
                    faces,
                );
                rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
                registered.extend(added);
            }
        } else {
            for data in fonts {
                let mut added = face_weights::register_with(collection, family_aliases, data, faces);
                rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
                registered.extend(added);
            }
        }
        (registered, false)
    }
}

#[cfg(test)]
#[path = "default_fonts_tests.rs"]
mod tests;
