//! Font registration, family slots, OS discovery, fallback routing, tracking and locale collation.

#[doc(hidden)]
pub mod active_ids;
#[doc(hidden)]
pub mod aliases;
#[forbid(unsafe_code)]
#[doc(hidden)]
pub mod blob;
#[doc(hidden)]
pub mod collate;
#[forbid(unsafe_code)]
#[doc(hidden)]
pub mod collection;
#[doc(hidden)]
pub use rune_text_types::css;
#[doc(hidden)]
pub mod default_fonts;
#[doc(hidden)]
pub mod face_weights;
#[doc(hidden)]
pub mod fallback;
#[doc(hidden)]
pub mod families;
#[doc(hidden)]
pub mod family_features;
#[doc(hidden)]
pub mod family_size_adjust;
#[doc(hidden)]
pub mod full_faces;
#[doc(hidden)]
pub mod hidden_axes;
#[doc(hidden)]
pub mod language;
#[doc(hidden)]
pub mod lazy_pua;
#[doc(hidden)]
pub mod measure_scope;
#[doc(hidden)]
pub use rune_text_types::locale;
#[doc(hidden)]
pub mod on_demand;
#[doc(hidden)]
pub mod optical_scale;
/// Whether the opt-in browser-only `web-platform-text` mode is active on this target.
#[doc(hidden)]
pub const WEB_PLATFORM_TEXT: bool =
    cfg!(all(target_arch = "wasm32", target_os = "unknown", feature = "web-platform-text"));
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[doc(hidden)]
pub mod platform_face;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
#[doc(hidden)]
pub mod platform_face {
    #[doc(hidden)]
    pub fn bump_generation() {}
}
#[doc(hidden)]
pub mod script_fonts;
#[doc(hidden)]
pub mod shaped_runs;
#[doc(hidden)]
pub mod shared_fonts;
#[doc(hidden)]
pub mod state;
#[doc(hidden)]
pub mod system_fonts;
#[doc(hidden)]
pub use state::FontState;
#[doc(hidden)]
pub use system_fonts::needs_no_font;
#[doc(hidden)]
pub mod system_weight;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
mod width_cache;
#[doc(hidden)]
pub mod trak;
#[doc(hidden)]
pub mod web_fallback;
#[doc(hidden)]
pub mod woff2;

/// Rust-heap metadata gauge for loaded font collections, aliases, file tables, installed-family
/// catalogs, tracking tables, and face caches (never OS-mapped font bytes).
#[doc(hidden)]
pub static FONTS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.fonts");

/// Estimated Rust heap bytes of `collection`'s family and face metadata (excluding OS-mapped font
/// file bytes and static bundled slices).
#[doc(hidden)]
pub fn collection_heap_bytes(collection: &collection::FontCollection) -> usize {
    collection.heap_bytes()
}
