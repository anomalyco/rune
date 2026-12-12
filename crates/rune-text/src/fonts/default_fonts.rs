//! The fonts text falls back to when the app registers none, with the `embedded-fonts` feature:
//! Inter on native, Inter and IBM Plex Mono on web. An app that registers its own fonts
//! (`AppSpec::fonts`) builds without the feature and carries none of these bytes.

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"),
    test,
))]
use std::sync::{Arc, OnceLock};

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"),
    test,
))]
use parley::fontique::Blob;
use parley::fontique::{Collection, FamilyId};

use super::aliases::FamilyAliases;
use super::face_weights;

/// Number of bundled cut-Inter faces at the start of web's [`DEFAULT_FONTS`] (Regular, Medium,
/// SemiBold).
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"),
    test,
))]
pub(crate) const EMBEDDED_INTER_COUNT: usize = 3;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(test, feature = "embedded-fonts")))]
pub(crate) const DEFAULT_FONTS: &[&[u8]] = &[
    include_bytes!("../../../rune/assets/Inter-Regular.ttf"),
    include_bytes!("../../../rune/assets/Inter-Medium.ttf"),
    include_bytes!("../../../rune/assets/Inter-SemiBold.ttf"),
];
// Inter without TrueType hinting or glyph names (`scripts/web-fonts.sh`): the web rasterizes
// with Rune's own pipeline, which reads neither. Cut to Latin, Greek and Cyrillic text, under
// half the full faces, which the app fetches on demand once shaped text actually uses them
// (`full_faces`).
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"),
    test,
))]
const EMBEDDED_INTER_BYTES: [&[u8]; 3] = [
    include_bytes!("../../../rune/assets/web/first/Inter-Regular.ttf"),
    include_bytes!("../../../rune/assets/web/first/Inter-Medium.ttf"),
    include_bytes!("../../../rune/assets/web/first/Inter-SemiBold.ttf"),
];
#[cfg(all(target_arch = "wasm32", target_os = "unknown", any(test, feature = "embedded-fonts")))]
pub(crate) const DEFAULT_FONTS: &[&[u8]] = &[
    EMBEDDED_INTER_BYTES[0],
    EMBEDDED_INTER_BYTES[1],
    EMBEDDED_INTER_BYTES[2],
    include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf"),
];
/// Each of [`DEFAULT_FONTS`]' families, in order.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"))]
pub(crate) const DEFAULT_FAMILIES: [&str; 4] = ["Inter", "Inter", "Inter", "IBM Plex Mono"];
#[cfg(not(any(test, feature = "embedded-fonts")))]
pub(crate) const DEFAULT_FONTS: &[&[u8]] = &[];

#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"),
    test,
))]
static EMBEDDED_INTER_BLOBS: OnceLock<[Blob<u8>; 3]> = OnceLock::new();

/// Returns the cached `fontique::Blob` handle for cut-Inter face `index` (`0..3`: Regular, Medium,
/// SemiBold) so shared and isolated collections share canonical blob IDs for O(1) detection.
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"),
    test,
))]
pub(crate) fn embedded_inter_blob(index: usize) -> &'static Blob<u8> {
    let blobs = EMBEDDED_INTER_BLOBS
        .get_or_init(|| EMBEDDED_INTER_BYTES.map(|bytes| Blob::new(Arc::new(bytes))));
    &blobs[index]
}

/// Whether `font` is one of the bundled cut-Inter faces (`0..3`), checked in O(1) by comparing its
/// `Blob` ID against the cached handles without locking or allocating.
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"),
    test,
))]
#[inline]
pub(crate) fn is_embedded_inter_font(font: &parley::FontData) -> bool {
    let id = font.data.id();
    EMBEDDED_INTER_BLOBS
        .get()
        .is_some_and(|blobs| blobs.iter().any(|b| b.id() == id))
}

/// Registers boot-time fonts (`fonts`, or [`DEFAULT_FONTS`] when empty) into `collection` and
/// `family_aliases`. On web with `embedded-fonts`, registers the bundled cut-Inter faces through
/// [`embedded_inter_blob`] whenever `fonts` omits `"Inter"` and returns `true` in the second
/// tuple element so the owning `TextSystem` tracks cut-Inter demand during shaping.
pub(crate) fn register_boot_fonts(
    collection: &mut Collection,
    family_aliases: &mut FamilyAliases,
    fonts: &[&'static [u8]],
) -> (Vec<FamilyId>, bool) {
    let mut registered =
        Vec::with_capacity(if fonts.is_empty() { DEFAULT_FONTS.len() } else { fonts.len() });
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts"))]
    {
        let has_embedded_inter = if fonts.is_empty() {
            for (i, data) in DEFAULT_FONTS.iter().enumerate() {
                let mut added = if i < EMBEDDED_INTER_COUNT {
                    face_weights::register_blob_normalized(
                        collection,
                        family_aliases,
                        embedded_inter_blob(i).clone(),
                    )
                } else {
                    face_weights::register(collection, family_aliases, data)
                };
                added.sort_unstable();
                registered.extend(added);
            }
            true
        } else {
            for data in fonts {
                let mut added = face_weights::register(collection, family_aliases, data);
                added.sort_unstable();
                registered.extend(added);
            }
            // A web app's own fonts first: the embedded faces fill in only a family it brought
            // none of, so they never stand in for its own. Full Inter faces are fetched on demand
            // only once shaped text actually uses cut-Inter or explicitly names Inter.
            let fill: Vec<bool> = DEFAULT_FAMILIES
                .iter()
                .map(|f| family_aliases.resolve_id(collection, f).is_none())
                .collect();
            for (i, (data, &should_fill)) in DEFAULT_FONTS.iter().zip(&fill).enumerate() {
                if !should_fill {
                    continue;
                }
                if i < EMBEDDED_INTER_COUNT {
                    face_weights::register_blob_normalized(
                        collection,
                        family_aliases,
                        embedded_inter_blob(i).clone(),
                    );
                } else {
                    face_weights::register(collection, family_aliases, data);
                }
            }
            fill[0]
        };
        (registered, has_embedded_inter)
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "embedded-fonts")))]
    {
        let list: &[&'static [u8]] = if fonts.is_empty() { DEFAULT_FONTS } else { fonts };
        for data in list {
            let mut added = face_weights::register(collection, family_aliases, data);
            added.sort_unstable();
            registered.extend(added);
        }
        (registered, false)
    }
}

#[cfg(test)]
#[path = "default_fonts_tests.rs"]
mod tests;
