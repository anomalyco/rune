//! Font registration, family slots, OS discovery, fallback routing, tracking and locale collation.

pub(crate) mod aliases;
pub(crate) mod collate;
pub(crate) mod default_fonts;
#[doc(hidden)]
pub mod face_weights;
pub(crate) mod fallback;
pub(crate) mod families;
pub(crate) mod family_features;
#[doc(hidden)]
pub mod full_faces;
pub(crate) mod hidden_axes;
pub(crate) mod language;
pub(crate) mod lazy_pua;
#[doc(hidden)]
pub mod on_demand;
pub(crate) mod optical_scale;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[doc(hidden)]
pub mod platform_face;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
#[doc(hidden)]
pub mod platform_face {
    #[doc(hidden)]
    pub fn bump_generation() {}
}
pub(crate) mod script_fonts;
#[doc(hidden)]
pub mod system_fonts;
pub(crate) use system_fonts::needs_no_font;
pub(crate) mod system_weight;
pub(crate) mod trak;
pub(crate) mod web_fallback;
#[doc(hidden)]
pub mod woff2;

/// Rust-heap metadata gauge for loaded font collections, aliases, file tables, installed-family
/// catalogs, tracking tables, and face caches (never OS-mapped font bytes).
pub(crate) static FONTS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.fonts");

/// Estimated Rust heap bytes of `collection`'s family and face metadata (excluding OS-mapped font
/// file bytes and static bundled slices).
pub(crate) fn collection_heap_bytes(collection: &mut parley::fontique::Collection) -> usize {
    const FAMILY_OVERHEAD: usize = 256;
    let ids: Vec<parley::fontique::FamilyId> = collection.family_ids().collect();
    let mut bytes = 0usize;
    for id in ids {
        let Some(family) = collection.family(id) else {
            continue;
        };
        bytes += FAMILY_OVERHEAD + family.name().len() * 2;
        let fonts = family.fonts();
        bytes += std::mem::size_of_val(fonts);
        for font in fonts {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            if let parley::fontique::SourceKind::Path(path) = &font.source().kind {
                bytes += path.as_os_str().len() + 32;
            }
            if font.axes().len() > 1 {
                bytes += std::mem::size_of_val(font.axes());
            }
        }
    }
    bytes
}
