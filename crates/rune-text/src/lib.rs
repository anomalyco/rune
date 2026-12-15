//! Text shaping, layout, font discovery, glyph rasterization, outline filling and icon rendering
//! for Rune: Parley layout (wrapping, rich spans, registered families) over embedded and system
//! fonts, with skrifa, zeno and platform pipelines rasterising glyphs and SVG icons into one greyscale
//! atlas. Apps normally reach this crate through `rune::text`.
//!
//! Invariants: layouts are in device pixels; every layout is cached by a 64-bit hash of
//! (text, spans, style, scale, width), kept for the current commit and then while a budget of
//! stale layouts lasts (`STALE_BYTES`), least recently used out first; a width not cached re-breaks
//! a cached layout of the same text and style rather than shaping it again; glyph keys include
//! the run's variation coordinates, so one variable font serves every weight.

use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;

use fonts::collection::{FamilyId, FontCollection as Collection};
use fonts::locale::{FallbackKey, Script};
use parley::{FontContext, FontFamilyName};
use skrifa::FontRef;

use rune_core::color::Color;
use rune_core::{HashMap as FxHashMap, HashSet as FxHashSet};
use rune_core::tok::{Family, TextStyle};

mod atlas;
mod block;
mod direction;
#[doc(hidden)]
pub mod engine;
#[doc(hidden)]
pub mod fonts;
#[doc(hidden)]
pub mod icon;
mod layout;
mod measure;
mod measurer;
#[doc(hidden)]
pub mod outline;
mod paragraphs;
pub(crate) use rune_svg::path_stroke;
mod positioned;
#[doc(hidden)]
pub mod profile;
mod raster;
#[doc(hidden)]
pub mod segmenter;
mod system;
mod whitespace;

pub use atlas::ATLAS_SIZE;
pub use atlas::Atlas;
#[doc(hidden)]
pub use atlas::AtlasBacking;
pub use atlas::AtlasCpuResidency;
pub use outline::OutlineBacking;
pub use atlas::AtlasPage;
pub use atlas::GlyphQuad;
#[doc(hidden)]
pub use atlas::path_emit::PathGlyph;
#[doc(hidden)]
pub use atlas::MAX_OVERFLOW_PAGES;
#[doc(hidden)]
pub use atlas::fill::QueuedFill;
#[doc(hidden)]
pub use atlas::fill_bench;
#[doc(hidden)]
pub use atlas::glyph_emit::GLIDE_PHASES;
#[doc(hidden)]
pub use atlas::glyph_emit::band_glyphs_exceed;
#[doc(hidden)]
pub use atlas::glyph_emit::certified_run_x_limits;
#[doc(hidden)]
pub use layout::mono_cells::center_shift_px as mono_center_shift_px;
pub use atlas::mask_cache;
pub use block::Block;
#[doc(hidden)]
pub use block::CodeBlockLayout;
#[doc(hidden)]
pub use block::CodeLineGeometry;
pub use block::MAX_HEADING_LEVEL;
pub use block::MAX_LIST_LEVEL;
#[doc(hidden)]
pub use block::code_digits_for_count;
#[doc(hidden)]
pub use block::code_run_digits;
pub use direction::Direction;
#[doc(hidden)]
pub use engine::{
    Alignment, AlignmentOptions, BaseDirection, BoundingBox, BreakReason, BrokenParagraph,
    ClusterView, GlyphRunView, InlineBoxKind, InlineBoxView, LineHeight, LineMetrics, LineView,
    PositionedItem, RunView, ShapedParagraph, VerticalAlign, VisualClusterItem,
};
#[doc(hidden)]
pub use direction::Flow;
#[doc(hidden)]
pub use direction::TextDir;
#[doc(hidden)]
pub use direction::first_strong_char;
#[doc(hidden)]
pub use direction::paragraph_ranges;
pub use fonts::collate::compare_names;
#[doc(hidden)]
pub use fonts::face_weights;
pub use fonts::face_weights::FaceWeights;
pub use fonts::face_weights::set_face_weights;
#[doc(hidden)]
pub use fonts::fallback::is_keyboard_symbol;
pub use fonts::fallback::is_pictographic;
#[doc(hidden)]
pub use fonts::families::choose_emoji_family;
#[doc(hidden)]
pub use fonts::families::choose_families;
#[doc(hidden)]
pub use fonts::families::normalize_emoji_family;
#[doc(hidden)]
pub use fonts::families::resolved_family_of;
#[doc(hidden)]
pub use fonts::family_features::FamilyFeatureMap;
#[doc(hidden)]
pub use fonts::family_features::build_family_feature_map;
#[doc(hidden)]
pub use fonts::family_features::choose_all_family_features;
#[doc(hidden)]
pub use fonts::family_features::choose_family_feature_list;
#[doc(hidden)]
pub use fonts::family_features::choose_family_features;
pub use fonts::family_features::clear_family_features;
#[doc(hidden)]
pub use fonts::family_features::normalize_family_feature_key;
#[doc(hidden)]
pub use fonts::family_features::normalize_feature_list;
pub use fonts::family_features::set_all_family_features;
pub use fonts::family_features::set_family_features;
#[doc(hidden)]
pub use fonts::full_faces;
pub use fonts::full_faces::add_font;
pub use fonts::full_faces::add_static_font;
#[doc(hidden)]
pub use fonts::language::ThreadLanguageGuard;
pub use fonts::language::set_language;
pub use fonts::lazy_pua::register_lazy_pua_fonts;
#[doc(hidden)]
pub use fonts::on_demand;
pub use fonts::on_demand::LazyFont;
pub use fonts::on_demand::register_lazy_font;
pub use fonts::on_demand::register_lazy_font_for;
pub use fonts::on_demand::register_lazy_font_with;
#[doc(hidden)]
pub use fonts::script_fonts::ScriptFallbackMap;
pub use fonts::script_fonts::ScriptTag;
#[doc(hidden)]
pub use fonts::script_fonts::build_script_map;
#[doc(hidden)]
pub use fonts::script_fonts::choose_script_fallback;
#[doc(hidden)]
pub use fonts::script_fonts::choose_script_fallbacks;
pub use fonts::script_fonts::clear_script_fonts;
#[doc(hidden)]
pub use fonts::script_fonts::parse_script_families;
pub use fonts::script_fonts::set_script_fonts;
pub use fonts::system_fonts::InstalledFamily;
pub use fonts::system_fonts::family_coverage;
pub use fonts::system_fonts::family_maps;
pub use fonts::system_fonts::installed_families;
pub use fonts::system_fonts::prewarm_system_fonts;
pub use fonts::system_fonts::set_system_fonts;
pub use fonts::system_fonts::system_fonts_enabled;
pub use fonts::woff2::MAX_WOFF2_DECOMPRESSED_BYTES;
pub use fonts::woff2::Woff2Error;
pub use fonts::woff2::decode_woff2;
pub use fonts::woff2::decode_woff2_with_limit;
pub use fonts::woff2::is_woff2;
pub use icon::DynamicIconCache;
pub use icon::DynamicIconError;
pub use icon::DynamicIconId;
pub use icon::DynamicIconLimits;
#[doc(hidden)]
pub use icon::Facing;
pub use icon::Icon;
#[doc(hidden)]
pub use icon::IconCacheKey;
pub use icon::IconSource;
pub use icon::OwnedIcon;
pub use icon::SanitizedSvg;
pub use icon::SvgDiagnostic;
pub use icon::SvgDiagnosticKind;
pub use icon::SvgLimits;
pub use icon::admit_icon_svg;
#[doc(hidden)]
pub use icon::anim::AnimState;
#[doc(hidden)]
pub use icon::anim::AnimatedQuad;
#[doc(hidden)]
pub use icon::anim::PlaybackInput;
#[doc(hidden)]
pub use icon::color::IconKind;
pub use icon::icon_coverage;
pub use icon::icon_coverage_placed;
pub use icon::icon_coverage_scaled;
pub use icon::icon_coverage_source;
pub use icon::sanitize_svg;
pub use icon::set_icon_swap;
pub use icon::set_icon_swap_size;
#[doc(hidden)]
pub use layout::box_decos::span_box_decorations;
#[doc(hidden)]
pub use layout::box_decos::span_box_decorations_in_lines;
#[doc(hidden)]
pub use layout::cache::CachedElision;
#[doc(hidden)]
pub use layout::cache::Keep;
#[doc(hidden)]
pub use layout::case::Source as CaseSource;
pub use layout::case::TextCase;
pub use layout::columns::ColumnLayout;
pub use layout::columns::ColumnPolicy;
pub use layout::columns::ColumnSlice;
pub use layout::columns::TextColumns;
#[doc(hidden)]
pub use layout::cursor::Cursor;
#[doc(hidden)]
pub use layout::cursor::cursor_from_point;
#[doc(hidden)]
pub use layout::cursor::cursor_geometry;
#[doc(hidden)]
pub use layout::cursor::line_edge;
#[doc(hidden)]
pub use layout::cursor::move_line;
#[doc(hidden)]
pub use layout::cursor::range_boxes;
#[doc(hidden)]
pub use layout::cursor::space_ahead;
#[doc(hidden)]
pub use layout::cursor::visual_step;
pub use layout::decorations::Deco;
#[doc(hidden)]
pub use layout::decorations::DecoPattern;
#[doc(hidden)]
pub use layout::decorations::PaintedDeco;
#[doc(hidden)]
pub use layout::decorations::PaintedDecoKind;
pub use layout::decorations::SPAN_RADIUS;
#[doc(hidden)]
pub use layout::decorations::{
    custom_fragment_byte_range, line_fragment_byte_range, snap_custom_range,
    snap_range_to_clusters, wrapped_edge_pads,
};
#[doc(hidden)]
pub use layout::hash::byte_ordered;
#[doc(hidden)]
pub use layout::hash::directed;
#[doc(hidden)]
pub use layout::hash::elide_key;
#[doc(hidden)]
pub use layout::hash::mix_element_features;
#[doc(hidden)]
pub use layout::hash::mix_family_features;
#[doc(hidden)]
pub use layout::hash::mix_inline_boxes;
#[doc(hidden)]
pub use layout::hash::mix_line_height_mode;
#[doc(hidden)]
pub use layout::hash::mix_line_layouts;
#[doc(hidden)]
pub use layout::hash::mix_line_widgets;
#[doc(hidden)]
pub use layout::hash::mix_mono_tab_columns;
#[doc(hidden)]
pub use layout::hash::mix_no_wrap_ranges;
#[doc(hidden)]
pub use layout::hash::mix_span_boxes;
#[doc(hidden)]
pub use layout::hash::mix_span_styles;
#[doc(hidden)]
pub use layout::hash::shape_key;
#[doc(hidden)]
pub use layout::hash::shape_key_certified;
pub use layout::hash::text_hash;
pub use layout::hash::text_hash_certified;
#[doc(hidden)]
pub use layout::id::LayoutId;
#[doc(hidden)]
pub use layout::indent::HangingIndent;
pub use layout::indent::LineLayout;
#[doc(hidden)]
pub use layout::indent::trim_line_layouts;
pub use layout::line_metrics::last_line_fill;
pub use layout::line_metrics::layout_height;
pub use layout::line_metrics::layout_height_with_mode;
#[doc(hidden)]
pub use layout::line_metrics::spec_height;
#[doc(hidden)]
pub use layout::line_metrics::spec_height_with_mode;
pub use layout::line_metrics::stream_height_lag;
#[doc(hidden)]
pub use layout::line_metrics::text_width;
pub use layout::ltr_units::ltr_units;
#[doc(hidden)]
pub use layout::pill_chips::{PillIcon, bare_icons, bare_icons_in_lines, pill_chip_boxes, pill_chips};
pub use layout::pill_chips::pill_chips_with_images;
#[doc(hidden)]
pub use layout::pill_chips::pill_chips_with_images_in_lines;
#[doc(hidden)]
pub use layout::pretty::pretty_wrap;
pub use layout::pretty::set_pretty_wrap;
pub use layout::rich::DEFAULT_MONO_TAB_COLUMNS;
pub use layout::rich::RichLayoutOptions;
#[doc(hidden)]
pub use layout::rich::TextInput;
pub use layout::run::Run;
pub use layout::run::RunLayout;
#[doc(hidden)]
pub use layout::span::BareIcon;
pub use layout::span::CertifiedSpans;
pub use layout::span::ColorSpan;
#[doc(hidden)]
pub use layout::span::INLINE_BOX;
pub use layout::span::Ink;
pub use layout::span::InlineAlign;
pub use layout::span::InlineBox;
#[doc(hidden)]
pub use layout::span::InlineBoxRun;
pub use layout::span::LineHeightMode;
pub use layout::span::LineWidgetHeight;
#[doc(hidden)]
pub use layout::span::LineWidgetRun;
pub use layout::span::Link;
pub use layout::span::LinkPaint;
#[doc(hidden)]
pub use layout::span::PillChip;
#[doc(hidden)]
pub use layout::span::PillMetrics;
#[doc(hidden)]
pub use layout::span::Replace;
pub use layout::span::Span;
pub use layout::span::SpanBox;
#[doc(hidden)]
pub use layout::span::SpanBoxRun;
pub use layout::span::SpanFamily;
pub use layout::span::SpanProof;
pub use layout::span::SpanProofStats;
pub use layout::span::SpanStyle;
pub use layout::span::DecorationLine;
pub use layout::span::DecorationStyle;
pub use layout::span::TextDecoration;
pub use layout::span::TextHighlight;
#[doc(hidden)]
pub use layout::span::flatten_color_spans;
#[doc(hidden)]
pub use layout::span::flatten_spans;
#[doc(hidden)]
pub use layout::span::parse_css_features;
#[doc(hidden)]
pub use layout::span::push_feature;
#[doc(hidden)]
pub use layout::span::is_hidden_size;
#[doc(hidden)]
pub use layout::span::record_spans_converted;
#[doc(hidden)]
pub use layout::span::replaced_pill_index;
pub use layout::span::reset_span_proof_stats;
pub use layout::span::span_proof_stats;
#[doc(hidden)]
pub use layout::tabular::TabularGlyphs;
#[doc(hidden)]
pub use layout::underline::line_end;
#[doc(hidden)]
pub use layout::underline::underline_edges;
#[doc(hidden)]
pub use layout::underline::underline_edges_with_end;
pub use measure::FamiliesGuard;
pub use measure::FontsGuard;
pub use measure::MeasuredLineMetrics;
pub use measure::MiddleFit;
pub use measure::MiddleTruncate;
pub use measure::TextInk;
#[doc(hidden)]
pub use measure::active_measurer;
pub use measure::advance;
#[doc(hidden)]
pub use measure::ascii_metrics;
pub use measure::content_widths;
pub use measure::content_widths_styled;
pub use measure::content_widths_with;
pub use measure::fit_middle;
pub use measure::font_epoch;
pub use measure::ink;
#[doc(hidden)]
pub use measure::lend;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub use measure::line_starts;
pub use measure::measure;
#[doc(hidden)]
pub use measure::measure_byte_x_with;
#[doc(hidden)]
pub use measure::measure_byte_x_with_measurer;
pub use measure::measure_inline;
pub use measure::measure_inline_with;
#[doc(hidden)]
pub use measure::measure_line_heights_with;
pub use measure::measure_line_metrics;
pub use measure::measure_line_metrics_styled;
pub use measure::measure_line_metrics_with;
pub use measure::measure_lines;
pub use measure::measure_lines_styled;
pub use measure::measure_lines_with;
pub use measure::measure_styled;
pub use measure::measure_with;
pub use measure::primary_extents;
pub use measure::with_families;
pub use measure::with_fonts;
pub use measurer::CaretSide;
pub use measurer::CaretStop;
#[doc(hidden)]
pub use measurer::CustomTextLayout;
pub use measurer::LineEnd;
pub use measurer::MeasuredLine;
pub use measurer::MeasuredText;
pub use measurer::PlainAlign;
pub use measurer::PlainWrap;
pub use measurer::TextMeasureRequest;
pub use measurer::TextMeasurer;
pub use measurer::TextWidth;
pub use measurer::VisualCluster;
pub use outline::Outline;
#[doc(hidden)]
pub use paragraphs::AsciiLine;
#[doc(hidden)]
pub use paragraphs::BlockLine;
#[doc(hidden)]
pub use paragraphs::Hit;
#[doc(hidden)]
pub use paragraphs::Paragraph;
#[doc(hidden)]
pub use paragraphs::ParagraphLayout;
#[doc(hidden)]
pub use paragraphs::Piece;
#[doc(hidden)]
pub use paragraphs::Pieces;
#[doc(hidden)]
pub use paragraphs::PlacedLineWidget;
pub use paragraphs::TextFlow;
#[doc(hidden)]
pub use paragraphs::TextLayout;
pub use paragraphs::common_end;
pub use paragraphs::common_start;
pub use parley;
#[doc(hidden)]
pub use positioned::PositionedA11yChunk;
#[doc(hidden)]
pub use positioned::PositionedA11yLines;
pub use positioned::PositionedText;
#[doc(hidden)]
pub use raster::coretext_match;
pub use raster::coretext_match::FontSmoothing;
#[doc(hidden)]
pub use raster::effects::GlyphEffect;
pub use raster::macos::smoothing::ApplePipeline;
#[doc(hidden)]
pub use raster::subpixel;
pub use raster::subpixel::SubpixelOrder;
pub use raster::support::SmoothingSupport;
#[doc(hidden)]
pub use raster::support::note_dual_source;
#[doc(hidden)]
pub use raster::support::with_dual_source_for_test;
pub use rune_core::Affinity;
pub use rune_motion::AnimLoop;
pub use rune_motion::AnimPlayback;
pub use rune_motion::AnimRate;
pub use rune_motion::PlaybackClock;
pub use rune_motion::PlaybackSample;
pub use system::FontConfig;
pub use whitespace::collapse_whitespace;
pub use whitespace::collapse_whitespace_owned;

use atlas::{AtlasGlyph, COLOR_GLYPH_BUDGET, ColorGlyph, GlyphKey, GlyphMap, IconKey, Rasterized};
#[cfg(test)]
use atlas::MAX_STEADY_PAGES;
use atlas::{glyph_cache, glyph_emit};
use atlas::glyph_emit::Face;
use fonts::hidden_axes::hidden_axes;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use fonts::platform_face;
#[cfg(test)]
use fonts::fallback::{self, Route};
#[cfg(test)]
use fonts::system_fonts::{CJK_FONT_FILES, system_font_files};
use fonts::system_fonts::{LoadedFiles, family_list, named_list, named_list_uses_system_mono, names_system_mono};
use fonts::trak::{Trak, Traks, font_trak};
use fonts::{families, system_fonts, system_weight};
use icon::anim::AnimatedIcons;
use icon::color::ColorIcons;
use icon::rasterize_icon;
use layout::cache::{Cache, Entry};
#[cfg(test)]
use layout::cache::STALE_BYTES;
use layout::decorations::Decoration;
use layout::id::LayoutIds;
use layout::rich::mono_tab_stops;
use layout::span::{HIDDEN_SIZE, PILL_BARE, PILL_BOX, SPAN_BOX, pill_index};
use layout::{cursor, hash, line_break, line_metrics, span};
use raster::{macos, support, windfoil, windows};

/// Lossless conversion from Rune's engine-independent [`Affinity`] to Parley's `Affinity`.
#[doc(hidden)]
#[inline]
pub const fn affinity_to_parley(affinity: Affinity) -> parley::Affinity {
    match affinity {
        Affinity::Downstream => parley::Affinity::Downstream,
        Affinity::Upstream => parley::Affinity::Upstream,
    }
}

/// Lossless conversion from Parley's `Affinity` to Rune's engine-independent [`Affinity`].
#[doc(hidden)]
#[inline]
pub const fn affinity_from_parley(affinity: parley::Affinity) -> Affinity {
    match affinity {
        parley::Affinity::Downstream => Affinity::Downstream,
        parley::Affinity::Upstream => Affinity::Upstream,
    }
}

/// Lean of a synthetic oblique, in degrees, for faces with no italic.
const SYNTHETIC_OBLIQUE: u8 = 12;

// ---------------------------------------------------------------------------------------------

pub struct TextSystem {
    pub(crate) fonts: Collection,
    #[allow(dead_code)]
    font_cx: FontContext,
    engine_scratch: layout::shaper_gauge::TrackedEngineScratch,
    layout_cx_scratch: layout::cache::LayoutCxScratch,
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
    /// The id of the layout at each address one was built or re-broken at (`layout::id`).
    layout_ids: LayoutIds,
    /// The slots' families as named; `sans` and `mono` are the lists text asks for.
    families: (String, String),
    /// The `choose_families` change these slots follow.
    chosen: u64,
    /// The language text shapes in, and the `set_language` change it follows.
    language: Option<parley::fontique::Language>,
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
    /// Localized and alternate family-name aliases mapping into `font_cx.collection`.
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
    /// Per-slot drawn-this-frame flags parallel to `color_pixels`, touched in O(1) by `GlyphCache`
    /// replays without hashing `color_glyphs`.
    color_used: Vec<bool>,
    /// Monotonic counter bumped whenever `color_pixels` indices compact or clear, invalidating
    /// cached colour glyph slots in `GlyphCache`.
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
    primary_axes: FxHashMap<(Family, u32, bool), Rc<[parley::FontVariation]>>,
    /// CoreGraphics' glyph pipeline for `smoothing`, and its per-ink state.
    apple: macos::smoothing::Smoothing,
    /// DirectWrite for `FontSmoothing::DirectWrite`, and its per-ink state.
    windows: windows::Rasterizer,
    #[doc(hidden)]
    pub glyph_cache: glyph_cache::GlyphCache,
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

#[cfg(all(test, target_os = "macos"))]
mod core_text_tests;

#[cfg(test)]
mod quality_tests;

#[cfg(test)]
mod rewrap_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod web_browser_tests;
