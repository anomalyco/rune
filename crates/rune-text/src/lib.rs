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
    skrifa::FontRef,
    std::collections::HashMap,
    std::hash::Hash,
    std::rc::Rc,
};

#[cfg(feature = "text-full")]
mod atlas;
#[cfg(feature = "text-full")]
mod block;
#[cfg(feature = "text-full")]
mod direction;
#[cfg(all(
    target_os = "windows",
    any(feature = "text-full", feature = "text-system-core")
))]
pub(crate) mod dwrite_com;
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
mod positioned;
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
    pub(crate) fonts: Collection,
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
    /// Whether any layout shaped in the current `shaped_epoch` produced a `.notdef` glyph or
    /// deferred an async fallback lookup. Synchronous fallback registration only invalidates
    /// earlier shaped caches and advances `shaped_epoch` when this is set.
    has_unresolved_fallback: bool,
    /// ABA-safe 64-byte inline L0 front-cache for repeated short plain `layout_rich` hits.
    last_plain_hit: Option<Box<layout::cache::PlainHitL0>>,
    /// The slots' families as named; `sans` and `mono` are the lists text asks for.
    families: (String, String),
    /// The `choose_families` change these slots follow.
    chosen: u64,
    /// The language text shapes in, and the `set_language` change it follows.
    language: Option<fonts::locale::Language>,
    language_epoch: u64,
    /// How many of the faces a web app adds after its first frame it registered (`full_faces`).
    faces_taken: usize,
    /// Whether this text system has the bundled cut-Inter fallback faces registered (cleared once
    /// full or app-supplied `"Inter"` faces replace them via `full_faces`).
    has_embedded_inter: bool,
    /// Optional per-instance embedded-Inter demand latch for parallel native unit tests.
    #[cfg(test)]
    local_embedded_inter: Option<std::sync::Arc<fonts::full_faces::EmbeddedInterDemand>>,
    /// Browser `document.fonts` generation last observed on `wasm32` (`platform_face`).
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    platform_font_gen: u32,
    pub sans: String,
    pub mono: String,
    symbol_families: Vec<&'static str>,
    /// The colour emoji family among `symbol_families`.
    emoji: Option<&'static str>,
    /// Opt-in app-preferred emoji family (`Self::set_emoji_family`), tried ahead of selected
    /// active-stack colour fonts and the lazily loaded system `emoji` family on `Route::Emoji`.
    preferred_emoji: Option<String>,
    /// Opt-in per-script fallback families (`Self::set_script_fallback`, `set_script_fonts`),
    /// tried after a run's own families and before mono-script, symbol, math, and system fallbacks.
    script_fallbacks: fonts::script_fonts::ScriptFallbackMap,
    /// The `set_script_fonts` / `choose_script_fallback` epoch this text system last followed.
    script_fonts_epoch: u64,
    /// Per-font-family default OpenType features (`Self::set_family_features`, `set_family_features`),
    /// scoped strictly to runs resolved to each matching family.
    family_features: fonts::family_features::FamilyFeatureMap,
    /// Precomputed 64-bit hash of `family_features` (`0` when empty, keeping plain keys unchanged).
    family_features_hash: u64,
    /// The `set_family_features` / `choose_family_features` epoch this text system last followed.
    family_features_epoch: u64,
    /// Predicted primary font's per-family default OpenType features per `(Family, weight, italic)`.
    primary_family_features: FxHashMap<(Family, u32, bool), Option<Rc<[([u8; 4], u16)]>>>,
    /// Resolved font face `(blob_id, face_index)` -> per-family default OpenType features cache.
    family_feature_blobs: FxHashMap<(u64, u32), Option<Rc<[([u8; 4], u16)]>>>,
    /// The installed math families, once a text has needed them.
    math: Option<Vec<&'static str>>,
    /// The installed monospace families with Arabic and Hebrew (`fallback::MONO_SCRIPT_FAMILIES`),
    /// once a text has needed them: code keeps its columns in those scripts too.
    mono_scripts: Option<Vec<&'static str>>,
    /// The installed `Family::SystemMono` families, once a text has needed them.
    system_mono: Option<Vec<String>>,
    /// Whether the sans (`[0]`) or mono (`[1]`) slot names `ui-monospace` (see `family_list`).
    slot_system_mono: [bool; 2],
    /// Bit `i` is set once `fallback::SCRIPT_FONTS[i]` has been looked up.
    scripts: u64,
    font_files: LoadedFiles,
    /// Shared mutation coordinator when this text system shares the default font collection.
    shared_fonts: Option<std::sync::Arc<system::shared_fonts::SharedCollectionState>>,
    /// The system fonts looked up so far, and the app's own (`load_fallbacks`).
    fallbacks: system_fonts::Fallbacks,
    /// The loaded system faces' families, for the face DirectWrite picks (`system_weight`).
    system_faces: system_weight::Faces,
    /// Localized and alternate family-name aliases mapping into `self.fonts`.
    family_aliases: fonts::aliases::FamilyAliases,
    /// Cached resolved base family stacks and reusable per-shape scratch buffers (`layout::shape_styles`).
    family_stacks: layout::shape_styles::FamilyStackCache,
    feature_cache: layout::span::FeatureCache,
    /// Installed families looked up by name (`load_installed`), lowercase.
    installed: std::collections::HashSet<String>,
    /// Raw CSS family lists already resolved by `load_installed` (non-emoji mode).
    installed_lists: rune_core::HashSet<String>,
    #[cfg(test)]
    installed_list_parses: u32,
    pub atlas: Atlas,
    color_glyphs: GlyphMap<ColorGlyph>,
    /// The faces the platform draws colour glyphs from (`raster::color_glyph`), a bounded few.
    color_faces: raster::color_glyph::ColorFaces,
    color_pixels: Vec<rune_image::pixels::Pixels>,
    /// Per-slot drawn-this-frame flags parallel to `color_pixels`, touched in O(1) by inline mask
    /// replays without hashing `color_glyphs`.
    color_used: Vec<bool>,
    /// Monotonic counter bumped whenever `color_pixels` indices compact or clear, invalidating
    /// cached inline colour glyph slots on `BrokenParagraph`.
    color_epoch: u64,
    color_bytes: usize,
    color_gauge: procwatch::Lease,
    fonts_gauge: procwatch::Lease,
    /// Colour glyphs placed so far, painted or from the mask cache: with the atlas's count, a
    /// change the cache's next write must carry.
    color_placed: u64,
    #[cfg(test)]
    color_lookups: u64,
    #[cfg(test)]
    color_replays: u64,
    color_icons: ColorIcons,
    animated_icons: AnimatedIcons,
    dynamic_icons: DynamicIconCache,
    /// Layouts shaped, a running count (shaping work counter for perf gates).
    pub shaped: u32,
    /// Layouts re-broken at a new width from an earlier shaping, a running count.
    pub rebroken: u32,
    /// Reused across lines and frames when mapping glyphs back to cluster start bytes.
    cluster_scratch: Vec<u32>,
    /// Byte ranges `(start, end, ink)` of coloured spans set by [`Self::set_glyph_inks`].
    ink_spans: Vec<(u32, u32, u32)>,
    coords_scratch: Vec<i16>,
    traks: Traks,
    /// The mode glyphs draw in: `Self::requested`'s, or its grayscale twin while subpixel
    /// text can't draw (`FontSmoothing::drawn`).
    #[doc(hidden)]
    pub smoothing: FontSmoothing,
    /// The mode the app asked for ([`Self::set_font_smoothing`]).
    requested: FontSmoothing,
    /// Whether `FontSmoothing::On` honours the host macOS `AppleFontSmoothing` user setting
    /// (`true` for live windows; `false` for deterministic headless runs and explicit overrides).
    respect_user_smoothing: bool,
    /// Active horizontal LCD subpixel order (lazy host detection or explicit override).
    subpixel: raster::subpixel::SubpixelState,
    /// The `trak` table of the first font of a family slot at a weight, upright or italic.
    primary_traks: FxHashMap<(Family, u32, bool), Option<Rc<Trak>>>,
    /// The hidden-axis coordinates (`hidden_axes`) of the same first font.
    primary_axes: FxHashMap<(Family, u32, bool), Rc<[engine::Variation]>>,
    /// CoreGraphics' glyph pipeline for `smoothing`, and its per-ink state.
    apple: macos::smoothing::Smoothing,
    /// DirectWrite for `FontSmoothing::DirectWrite`, and its per-ink state.
    windows: windows::Rasterizer,
    /// Wrapping frame counter used by inline `BrokenParagraph` zoom-in-motion bypass.
    frame_counter: u16,
    /// Device px `[x, y]` the next glyphs glide from their resting pixel ([`Self::set_glide`]).
    glide: [f32; 2],
    /// How the glyphs placed next draw ([`Self::begin_text`], [`Self::set_emit`]).
    emit: outline::Emit,
    /// Whether fixed-scale translation/scroll glides may switch Windfoil text to per-pixel
    /// `Emit::Outline` (`true` by default; `false` on low-fill-rate GPUs).
    outline_gliding: bool,
    /// Optional outline stroke or drop-shadow mask mode for subsequent glyph placements.
    glyph_effect: Option<GlyphEffect>,
    /// Each painted text's raster path (`outline::RasterPath`), by node.
    paths: outline::Paths,
    /// What each face (font, index) is, for drawing it from outlines.
    face_kinds: FxHashMap<(u64, u32), windfoil::FaceKind>,
    /// Variation coordinates (`(font_id, face_index, coords_key) -> coords`) recorded for outlined
    /// glyphs so rare CPU readers can re-extract a single glyph on demand after `OutlineBacking::Gpu`
    /// drops CPU texels without cross-face hash aliasing.
    outline_coords: FxHashMap<(u64, u32, u64), Box<[i16]>>,
    /// Masks kept across launches (`mask_cache`).
    masks: mask_cache::Masks,
    /// Monotonic per-instance identifier for scoping lent `font_epoch()` values.
    pub(crate) instance_id: u64,
    /// When `true` (`TextSystem::with_config`), never reads or mutates global font/measurement state.
    isolated: bool,
    /// Optional per-instance deferred PUA font state (`FontConfig::lazy_pua_fonts`).
    local_lazy_pua: Option<Box<fonts::lazy_pua::LazyPuaState>>,
    /// The `register_lazy_pua_fonts` epoch this text system last observed.
    lazy_pua_reg_epoch: u64,
    /// Optional per-instance on-demand font state for isolated unit tests.
    #[cfg(test)]
    local_on_demand: Option<Box<fonts::on_demand::LocalOnDemand>>,
    /// The `on_demand::reg_epoch` this text system last observed.
    on_demand_reg_epoch: u64,
    /// The `on_demand::fallback_epoch` this text system last observed.
    on_demand_fallback_epoch: u64,
    /// Optional per-instance OS system-font discovery override (`None` inherits process switch).
    system_fonts: Option<bool>,
    /// Optional pluggable host text measurer (`None` on the default Parley path).
    measurer: Option<Rc<dyn TextMeasurer>>,
}


/// Usable element capacity `hashbrown` allocates for `shrink_to(cap)` (`HashMap` / `HashSet`).
///
/// For `1..=14`, `hashbrown` uses up to 16 buckets (`14` usable entries) on 16-byte SIMD groups
/// (x86_64 SSE2 / aarch64 NEON) for small entries (`size_of::<T>() <= 8`); for `>= 15`,
/// `buckets = (cap * 8 / 7).next_power_of_two()` with `7/8` load factor. Gating
/// `m.shrink_to(cap)` on `m.capacity() > hash_usable_cap(cap)` keeps repeated idle trims
/// idempotent with zero reallocations across all entry sizes and architectures.
#[cfg(feature = "text-full")]
#[inline]
pub(crate) const fn hash_usable_cap(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    if cap <= 14 {
        return 14;
    }
    let Some(scaled) = cap.checked_mul(8) else {
        return usize::MAX;
    };
    let Some(buckets) = (scaled / 7).checked_next_power_of_two() else {
        return usize::MAX;
    };
    (buckets / 8) * 7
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
