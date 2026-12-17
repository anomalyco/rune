//! Text shaping, layout, font discovery, glyph rasterization, outline filling and icon rendering
//! for Rune: first-party two-stage shaping & line-breaking layout (wrapping, rich spans, registered families) over embedded and system
//! fonts, with skrifa, rune-svg and platform pipelines rasterising glyphs and SVG icons into one greyscale
//! atlas. Apps normally reach this crate through `rune::text`.
//!
//! Invariants: layouts are in device pixels; every layout is cached by a 64-bit hash of
//! (text, spans, style, scale, width), kept for the current commit and then while a budget of
//! stale layouts lasts (`STALE_BYTES`), least recently used out first; a width not cached re-breaks
//! a cached layout of the same text and style rather than shaping it again; glyph keys include
//! the run's variation coordinates, so one variable font serves every weight.

#[cfg(feature = "text-full")]
use {
    fonts::collection::{FamilyId, FontCollection as Collection},
    fonts::css::FontFamilyName,
    fonts::locale::FallbackKey,
    rune_core::color::Color,
    rune_core::tok::{Family, TextStyle},
    rune_core::{HashMap as FxHashMap, HashSet as FxHashSet},
    std::collections::HashMap,
    std::hash::Hash,
    std::rc::Rc,
};

#[cfg(feature = "text-full")]
mod atlas;
#[cfg(feature = "text-full")]
pub(crate) use rune_text_types::block;
#[cfg(feature = "text-full")]
pub(crate) use rune_text_types::direction;
#[cfg(all(
    target_os = "windows",
    any(feature = "text-full", feature = "text-system-core")
))]
pub(crate) use rune_core::dwrite_com;
#[cfg(feature = "text-full")]
#[doc(hidden)]
pub mod engine;
#[cfg(feature = "text-full")]
mod exports;
#[cfg(feature = "text-full")]
#[doc(hidden)]
pub mod fonts;
#[cfg(feature = "text-full")]
#[doc(hidden)]
pub mod icon;
#[cfg(feature = "text-full")]
mod layout;
#[cfg(all(not(feature = "text-full"), feature = "lite-api"))]
mod lite_api;
#[cfg(feature = "text-full")]
mod measure;
#[cfg(feature = "text-full")]
mod measurer;
#[cfg(feature = "text-full")]
#[doc(hidden)]
pub mod outline;
#[cfg(feature = "text-full")]
mod paint_impl;
#[cfg(feature = "text-full")]
mod paragraphs;
#[cfg(feature = "text-full")]
pub(crate) use rune_svg::path_stroke;
#[cfg(feature = "text-full")]
pub(crate) use rune_text_types::positioned;
#[cfg(feature = "text-full")]
#[doc(hidden)]
pub mod profile;
#[cfg(feature = "text-full")]
mod raster;
#[cfg(feature = "text-full")]
pub mod segmenter;
#[cfg(feature = "text-full")]
mod system;
#[cfg(feature = "text-system-core")]
pub mod system_text;
#[cfg(feature = "text-full")]
mod whitespace;

#[cfg(feature = "text-full")]
pub use exports::*;
#[cfg(all(not(feature = "text-full"), feature = "lite-api"))]
pub use lite_api::*;

#[cfg(feature = "text-system-core")]
pub use system_text::GlyphMask;
#[cfg(feature = "text-system-core")]
pub use system_text::GlyphPlacement;
#[cfg(feature = "text-system-core")]
pub use system_text::ShapedLine;
#[cfg(feature = "text-system-core")]
pub use system_text::SystemFontFamily;
#[cfg(feature = "text-system-core")]
pub use system_text::SystemFontStyle;
#[cfg(feature = "text-system-core")]
pub use system_text::SystemTextEngine;
#[cfg(feature = "text-system-core")]
pub use system_text::rasterize_alpha_mask;

#[cfg(feature = "text-full")]
use {
    atlas::{
        AtlasGlyph, COLOR_GLYPH_BUDGET, ColorGlyph, GlyphKey, GlyphMap, IconKey, Rasterized,
        glyph_emit::{self, Face},
    },
    fonts::{
        families,
        hidden_axes::hidden_axes,
        system_fonts::{
            self, LoadedFiles, family_list, named_list, named_list_uses_system_mono,
            names_system_mono,
        },
        system_weight,
        trak::{Trak, Traks, font_trak},
    },
    icon::{anim::AnimatedIcons, color::ColorIcons, rasterize_icon},
    layout::{
        cache::{Cache, Entry},
        cursor,
        decorations::Decoration,
        hash, line_break, line_metrics,
        rich::mono_tab_stops,
        span::{self, HIDDEN_SIZE, PILL_BARE, PILL_BOX, SPAN_BOX, pill_index},
    },
    raster::{macos, support, windfoil, windows},
};
#[cfg(all(feature = "text-full", target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
use fonts::platform_face;
#[cfg(all(test, feature = "text-full"))]
use {
    atlas::MAX_STEADY_PAGES,
    fonts::fallback::{self, Route},
    fonts::system_fonts::{CJK_FONT_FILES, system_font_files},
    layout::cache::STALE_BYTES,
};

/// Lean of a synthetic oblique, in degrees, for faces with no italic.
#[cfg(feature = "text-full")]
const SYNTHETIC_OBLIQUE: u8 = 12;

// ---------------------------------------------------------------------------------------------

#[cfg(feature = "text-full")]
pub struct TextSystem {
    pub(crate) font_state: fonts::FontState,
    engine_scratch: layout::shaper_gauge::TrackedEngineScratch,
    layouts: Cache<Rc<BrokenParagraph>>,
    /// Bounded LRU cache for non-redacted `layout_grid_spec` (`GridRow`) layouts, isolated from
    /// `layouts`, `shapes`, and `layout_ids`.
    grid_layouts: layout::cache::GridLayoutCache,
    /// `shape_key -> layout_key` index for single-line width reuse, deferred kept-touch tracking,
    /// and O(1) superseded-layout eviction. Backed by `CACHES_GAUGE`.
    shape_index: layout::cache::ShapeIndex,
    /// Shapings whose text was edited this commit (see [`Self::supersede`]).
    superseded: FxHashSet<u64>,
    elisions: Cache<CachedElision>,
    /// By-paragraph field layouts ([`ParagraphLayout`]), by their text's break key.
    paragraphs: Cache<Rc<ParagraphLayout>>,
    /// The last by-paragraph layout made this commit, which its text at another width breaks from.
    last_paragraphs: Option<Rc<ParagraphLayout>>,
    /// The bytes the last two texts compared this commit share at their start and end, and the
    /// two texts (address and length): measuring a field at its two widths compares it once.
    last_diff: Option<([usize; 4], usize, usize)>,
    /// A long paste's lines as one width's keying read them this layout pass, for the other's.
    line_scan: Option<paragraphs::LineScan>,
    /// Printable ASCII's advances and line height per style and scale (`paragraphs::AsciiLine`).
    ascii: FxHashMap<u64, Option<Rc<paragraphs::AsciiLine>>>,
    /// Shaper-verified tabular-digit templates for single-line live text (`layout::tabular`).
    tabular: layout::tabular::TabularCache,
    /// Zero-`Weak` 2-slot cache for incremental single-paragraph shaping and line breaking.
    incremental_edit: layout::shape::incremental::IncrementalEditCache,
    runs: Cache<Rc<RunLayout>>,
    generation: u32,
    /// Incremented whenever [`Self::drop_shaped`] clears shaped caches so stale
    /// [`ParagraphLayout`]s are not reused.
    shaped_epoch: u64,
    /// Inclusive epoch chain `(base, head)` connected solely by additive system fallback
    /// registrations; layouts built in `base..head` can be validated instead of rebuilt.
    pub(crate) fallback_chain: (u64, u64),
    /// ABA-safe 64-byte inline L0 front-cache for repeated short plain `layout_rich` hits.
    last_plain_hit: Option<Box<layout::cache::PlainHitL0>>,
    /// Mirrored from `font_state.sans` on mutation for zero cross-workspace churn.
    pub sans: String,
    /// Mirrored from `font_state.mono` on mutation for zero cross-workspace churn.
    pub mono: String,
    /// Cached resolved base family stacks and reusable per-shape scratch buffers (`layout::shape_styles`).
    family_stacks: layout::shape_styles::FamilyStackCache,
    feature_cache: layout::span::FeatureCache,
    pub atlas: Atlas,
    pub(crate) raster: raster::RasterState,
    /// Layouts shaped, a running count (shaping work counter for perf gates).
    pub shaped: u32,
    /// Layouts re-broken at a new width from an earlier shaping, a running count.
    pub rebroken: u32,
    /// Reused across lines and frames when mapping glyphs back to cluster start bytes.
    cluster_scratch: Vec<u32>,
    coords_scratch: Vec<i16>,
    /// The mode glyphs draw in: `requested`'s, or its grayscale twin while subpixel
    /// text can't draw (`FontSmoothing::drawn`). Mirrored from `raster.smoothing` on mutation.
    #[doc(hidden)]
    pub smoothing: FontSmoothing,
    /// Wrapping frame counter used by inline `BrokenParagraph` zoom-in-motion bypass.
    frame_counter: u16,
    /// Monotonic per-instance identifier for scoping lent `font_epoch()` values.
    pub(crate) instance_id: u64,
    /// Optional pluggable host text measurer (`None` on the default Parley path).
    measurer: Option<Rc<dyn TextMeasurer>>,
}

#[cfg(feature = "text-full")]
pub(crate) use rune_core::hash_usable_cap;

/// Installs the runtime callbacks that `rune-text-types` delegates to `rune-text` (dual-source
/// blending state and OS/browser dictionary word segmentation). Safe and idempotent.
#[cfg(feature = "text-full")]
pub(crate) fn install_text_type_hooks() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        rune_text_types::raster::register_dual_source_hook(rune_paint::atlas::dual_source_state);
        rune_text_types::segmenter::register_words_hook(segmenter::words);
    });
}

#[cfg(all(test, feature = "text-full", target_os = "macos"))]
mod core_text_tests;

#[cfg(all(test, feature = "text-full"))]
mod quality_tests;

#[cfg(all(test, feature = "text-full"))]
mod rewrap_tests;

#[cfg(all(test, feature = "text-full"))]
mod tests;

#[cfg(all(test, feature = "text-full"))]
mod web_browser_tests;
