//! Font registration, family slots, OS discovery, fallback routing, tracking and locale collation.

pub(crate) mod active_ids;
pub(crate) mod aliases;
#[forbid(unsafe_code)]
#[doc(hidden)]
pub mod blob;
pub(crate) mod collate;
#[forbid(unsafe_code)]
#[doc(hidden)]
pub mod collection;
pub(crate) use rune_text_types::css;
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
pub(crate) mod measure_scope;
#[doc(hidden)]
pub use rune_text_types::locale;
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
pub mod shaped_runs;
pub(crate) mod shared_fonts;
pub(crate) mod state;
#[doc(hidden)]
pub mod system_fonts;
#[doc(hidden)]
pub use state::FontState;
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
pub(crate) fn collection_heap_bytes(collection: &collection::FontCollection) -> usize {
    collection.heap_bytes()
}
