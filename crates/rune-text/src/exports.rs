//! Public re-exports of the full `text-full` text engine (re-exported at the crate root).

pub use crate::atlas::ATLAS_SIZE;
pub use crate::atlas::Atlas;
#[doc(hidden)]
pub use crate::atlas::AtlasBacking;
pub use crate::atlas::AtlasCpuResidency;
pub use crate::outline::OutlineBacking;
pub use crate::atlas::AtlasPage;
pub use crate::atlas::GlyphQuad;
#[doc(hidden)]
pub use crate::atlas::path_emit::PathGlyph;
#[doc(hidden)]
pub use crate::atlas::MAX_OVERFLOW_PAGES;
#[doc(hidden)]
pub use crate::atlas::fill::QueuedFill;
#[doc(hidden)]
pub use crate::atlas::fill_bench;
#[doc(hidden)]
pub use crate::atlas::glyph_emit::GLIDE_PHASES;
#[doc(hidden)]
pub use crate::atlas::glyph_emit::band_glyphs_exceed;
#[doc(hidden)]
pub use crate::atlas::glyph_emit::certified_run_x_limits;
#[doc(hidden)]
pub use crate::layout::mono_cells::center_shift_px as mono_center_shift_px;
pub use crate::atlas::mask_cache;
pub use crate::block::Block;
#[doc(hidden)]
pub use crate::block::CodeBlockLayout;
#[doc(hidden)]
pub use crate::block::CodeLineGeometry;
pub use crate::block::MAX_HEADING_LEVEL;
pub use crate::block::MAX_LIST_LEVEL;
#[doc(hidden)]
pub use crate::block::code_digits_for_count;
#[doc(hidden)]
pub use crate::block::code_run_digits;
pub use crate::direction::Direction;
pub use crate::engine::break_table::set_unicode_line_breaks;
pub use crate::engine::break_table::unicode_line_breaks;
#[doc(hidden)]
pub use crate::engine::{
    Alignment, AlignmentOptions, BaseDirection, BoundingBox, BreakReason, BrokenParagraph,
    ClusterView, GlyphRunView, InlineBoxKind, InlineBoxView, LineHeight, LineMetrics, LineView,
    PositionedItem, RunView, ShapedParagraph, VerticalAlign, VisualClusterItem,
};
#[doc(hidden)]
pub use crate::direction::Flow;
#[doc(hidden)]
pub use crate::direction::TextDir;
#[doc(hidden)]
pub use crate::direction::first_strong_char;
#[doc(hidden)]
pub use crate::direction::paragraph_ranges;
pub use crate::fonts::collate::compare_names;
#[doc(hidden)]
pub use crate::fonts::face_weights;
pub use crate::fonts::face_weights::FaceWeights;
pub use crate::fonts::face_weights::set_face_weights;
#[doc(hidden)]
pub use crate::fonts::fallback::is_keyboard_symbol;
pub use crate::fonts::fallback::TextEmojiFallback;
pub use crate::fonts::fallback::is_pictographic;
#[doc(hidden)]
pub use crate::fonts::families::choose_emoji_family;
#[doc(hidden)]
pub use crate::fonts::families::choose_families;
#[doc(hidden)]
pub use crate::fonts::families::normalize_emoji_family;
#[doc(hidden)]
pub use crate::fonts::family_features::FamilyFeatureMap;
#[doc(hidden)]
pub use crate::fonts::family_features::build_family_feature_map;
#[doc(hidden)]
pub use crate::fonts::family_features::choose_all_family_features;
#[doc(hidden)]
pub use crate::fonts::family_features::choose_family_feature_list;
#[doc(hidden)]
pub use crate::fonts::family_features::choose_family_features;
pub use crate::fonts::family_features::clear_family_features;
#[doc(hidden)]
pub use crate::fonts::family_features::normalize_family_feature_key;
#[doc(hidden)]
pub use crate::fonts::family_features::normalize_feature_list;
pub use crate::fonts::family_features::set_all_family_features;
pub use crate::fonts::family_features::set_family_features;
#[doc(hidden)]
pub use crate::fonts::family_size_adjust::FamilySizeAdjustMap;
#[doc(hidden)]
pub use crate::fonts::family_size_adjust::choose_all_family_size_adjust;
#[doc(hidden)]
pub use crate::fonts::family_size_adjust::choose_family_size_adjust;
pub use crate::fonts::family_size_adjust::clear_family_size_adjust;
#[doc(hidden)]
pub use crate::fonts::family_size_adjust::normalize_family_size_adjust;
pub use crate::fonts::family_size_adjust::set_family_size_adjust;
#[doc(hidden)]
pub use crate::fonts::full_faces;
pub use crate::fonts::full_faces::add_font;
pub use crate::fonts::full_faces::add_font_with;
pub use crate::fonts::full_faces::add_static_font;
pub use crate::fonts::full_faces::add_static_font_with;
pub use rune_text_types::font_types::FontFace;
#[doc(hidden)]
pub use crate::fonts::language::ThreadLanguageGuard;
pub use crate::fonts::language::set_language;
pub use crate::fonts::lazy_pua::register_lazy_pua_fonts;
#[doc(hidden)]
pub use crate::fonts::on_demand;
pub use crate::fonts::on_demand::LazyFont;
pub use crate::fonts::on_demand::register_lazy_font;
pub use crate::fonts::on_demand::register_lazy_font_for;
pub use crate::fonts::on_demand::register_lazy_font_with;
#[doc(hidden)]
pub use crate::fonts::script_fonts::ScriptFallbackMap;
pub use crate::fonts::script_fonts::ScriptTag;
#[doc(hidden)]
pub use crate::fonts::script_fonts::build_script_map;
#[doc(hidden)]
pub use crate::fonts::script_fonts::choose_script_fallback;
#[doc(hidden)]
pub use crate::fonts::script_fonts::choose_script_fallbacks;
pub use crate::fonts::script_fonts::clear_script_fonts;
#[doc(hidden)]
pub use crate::fonts::script_fonts::parse_script_families;
pub use crate::fonts::script_fonts::set_script_fonts;
pub use crate::fonts::system_fonts::InstalledFamily;
pub use crate::fonts::system_fonts::family_coverage;
pub use crate::fonts::system_fonts::family_maps;
pub use crate::fonts::system_fonts::installed_families;
pub use crate::fonts::system_fonts::prewarm_system_fonts;
pub use crate::fonts::system_fonts::set_system_fonts;
pub use crate::fonts::system_fonts::system_fonts_enabled;
pub use crate::fonts::woff2::MAX_WOFF2_DECOMPRESSED_BYTES;
pub use crate::fonts::woff2::Woff2Error;
pub use crate::fonts::woff2::decode_woff2;
pub use crate::fonts::woff2::decode_woff2_with_limit;
pub use crate::fonts::woff2::is_woff2;
pub use crate::icon::DynamicIconCache;
pub use crate::icon::DynamicIconError;
pub use crate::icon::DynamicIconId;
pub use crate::icon::DynamicIconLimits;
#[doc(hidden)]
pub use crate::icon::Facing;
pub use crate::icon::Icon;
#[doc(hidden)]
pub use crate::icon::IconCacheKey;
pub use crate::icon::IconSource;
pub use crate::icon::OwnedIcon;
pub use crate::icon::OwnedIconCoverage;
pub use crate::icon::SanitizedSvg;
pub use crate::icon::SvgDiagnostic;
pub use crate::icon::SvgDiagnosticKind;
pub use crate::icon::SvgLimits;
pub use crate::icon::admit_icon_svg;
#[doc(hidden)]
pub use crate::icon::anim::AnimState;
#[doc(hidden)]
pub use crate::icon::anim::AnimatedQuad;
#[doc(hidden)]
pub use crate::icon::anim::PlaybackInput;
#[doc(hidden)]
pub use crate::icon::color::IconKind;
pub use crate::icon::icon_coverage;
pub use crate::icon::icon_coverage_owned;
pub use crate::icon::icon_coverage_owned_scaled;
pub use crate::icon::icon_coverage_placed;
pub use crate::icon::icon_coverage_scaled;
pub use crate::icon::icon_coverage_source;
pub use crate::icon::sanitize_svg;
pub use crate::icon::set_icon_swap;
pub use crate::icon::set_icon_swap_size;
#[doc(hidden)]
pub use crate::layout::box_decos::span_box_decorations;
#[doc(hidden)]
pub use crate::layout::box_decos::span_box_decorations_in_lines;
#[doc(hidden)]
pub use crate::layout::cache::CachedElision;
#[doc(hidden)]
pub use crate::layout::cache::Keep;
#[doc(hidden)]
pub use crate::layout::case::Source as CaseSource;
pub use crate::layout::case::TextCase;
pub use crate::layout::columns::ColumnLayout;
pub use crate::layout::columns::ColumnPolicy;
pub use crate::layout::columns::ColumnSlice;
pub use crate::layout::columns::TextColumns;
#[doc(hidden)]
pub use crate::layout::cursor::Cursor;
#[doc(hidden)]
pub use crate::layout::cursor::cursor_from_point;
#[doc(hidden)]
pub use crate::layout::cursor::cursor_geometry;
#[doc(hidden)]
pub use crate::layout::cursor::line_edge;
#[doc(hidden)]
pub use crate::layout::cursor::move_line;
#[doc(hidden)]
pub use crate::layout::cursor::range_boxes;
#[doc(hidden)]
pub use crate::layout::cursor::space_ahead;
#[doc(hidden)]
pub use crate::layout::cursor::visual_step;
pub use crate::layout::decorations::Deco;
#[doc(hidden)]
pub use crate::layout::decorations::DecoPattern;
#[doc(hidden)]
pub use crate::layout::decorations::PaintedDeco;
#[doc(hidden)]
pub use crate::layout::decorations::PaintedDecoKind;
pub use crate::layout::decorations::SPAN_RADIUS;
#[doc(hidden)]
pub use crate::layout::decorations::{
    custom_fragment_byte_range, line_fragment_byte_range, snap_custom_range,
    snap_range_to_clusters, wrapped_edge_pads,
};
#[doc(hidden)]
pub use crate::layout::hash::byte_ordered;
#[doc(hidden)]
pub use crate::layout::hash::directed;
#[doc(hidden)]
pub use crate::layout::hash::elide_key;
#[doc(hidden)]
pub use crate::layout::hash::mix_element_features;
#[doc(hidden)]
pub use crate::layout::hash::mix_family_features;
#[doc(hidden)]
pub use crate::layout::hash::mix_inline_boxes;
#[doc(hidden)]
pub use crate::layout::hash::mix_language;
#[doc(hidden)]
pub use crate::layout::hash::mix_line_height_mode;
#[doc(hidden)]
pub use crate::layout::hash::mix_font_extras;
#[doc(hidden)]
pub use crate::layout::hash::mix_text_box_trim;
#[doc(hidden)]
pub use crate::layout::hash::mix_word_break;
#[doc(hidden)]
pub use crate::layout::hash::mix_wrap_trailing_spaces;
#[doc(hidden)]
pub use crate::layout::hash::mix_line_layouts;
#[doc(hidden)]
pub use crate::layout::hash::mix_line_widgets;
#[doc(hidden)]
pub use crate::layout::hash::mix_mono_tab_columns;
#[doc(hidden)]
pub use crate::layout::hash::mix_no_wrap_ranges;
#[doc(hidden)]
pub use crate::layout::hash::mix_span_boxes;
#[doc(hidden)]
pub use crate::layout::hash::mix_span_styles;
#[doc(hidden)]
pub use crate::layout::hash::shape_key;
#[doc(hidden)]
pub use crate::layout::hash::shape_key_certified;
pub use crate::layout::hash::text_hash;
pub use crate::layout::hash::text_hash_certified;
#[doc(hidden)]
pub use crate::layout::id::LayoutId;
#[doc(hidden)]
pub use crate::layout::indent::HangingIndent;
pub use crate::layout::indent::LineLayout;
#[doc(hidden)]
pub use crate::layout::indent::trim_line_layouts;
pub use crate::layout::line_metrics::last_line_fill;
pub use crate::layout::line_metrics::layout_height;
pub use crate::layout::line_metrics::layout_height_with_mode;
#[doc(hidden)]
pub use crate::layout::line_metrics::spec_height;
#[doc(hidden)]
pub use crate::layout::line_metrics::spec_height_with_mode;
#[doc(hidden)]
pub use crate::layout::line_metrics::trimmed_height_to_line;
pub use crate::layout::line_metrics::stream_height_lag;
#[doc(hidden)]
pub use crate::layout::line_metrics::text_width;
pub use crate::layout::ltr_units::ltr_units;
#[doc(hidden)]
pub use crate::layout::pill_chips::{PillIcon, bare_icons, bare_icons_in_lines, pill_chip_boxes, pill_chips};
pub use crate::layout::pill_chips::pill_chips_with_images;
#[doc(hidden)]
pub use crate::layout::pill_chips::pill_chips_with_images_in_lines;
#[doc(hidden)]
pub use crate::layout::pretty::pretty_wrap;
pub use crate::layout::pretty::set_pretty_wrap;
pub use crate::layout::rich::DEFAULT_MONO_TAB_COLUMNS;
pub use crate::layout::rich::RichLayoutOptions;
pub use crate::layout::rich::{TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder, TextWrap, WordBreak};
pub use rune_text_types::{FontSynthesis, FontWidth};
#[doc(hidden)]
pub use crate::layout::rich::TextInput;
pub use crate::layout::run::Run;
pub use crate::layout::run::RunLayout;
#[doc(hidden)]
pub use crate::layout::span::BareIcon;
pub use crate::layout::span::CertifiedSpans;
pub use crate::layout::span::ColorSpan;
#[doc(hidden)]
pub use crate::layout::span::INLINE_BOX;
pub use crate::layout::span::Ink;
pub use crate::layout::span::InlineAlign;
pub use crate::layout::span::InlineBox;
#[doc(hidden)]
pub use crate::layout::span::InlineBoxRun;
pub use crate::layout::span::LineHeightMode;
pub use crate::layout::span::LineWidgetHeight;
#[doc(hidden)]
pub use crate::layout::span::LineWidgetRun;
pub use crate::layout::span::Link;
pub use crate::layout::span::LinkPaint;
#[doc(hidden)]
pub use crate::layout::span::PillChip;
#[doc(hidden)]
pub use crate::layout::span::PillMetrics;
#[doc(hidden)]
pub use crate::layout::span::Replace;
pub use crate::layout::span::Span;
pub use crate::layout::span::SpanBox;
#[doc(hidden)]
pub use crate::layout::span::SpanBoxRun;
pub use crate::layout::span::SpanFamily;
pub use crate::layout::span::SpanProof;
pub use crate::layout::span::SpanProofStats;
pub use crate::layout::span::SpanStyle;
pub use crate::layout::span::DecorationLine;
pub use crate::layout::span::DecorationStyle;
pub use crate::layout::span::TextDecoration;
pub use crate::layout::span::TextHighlight;
#[doc(hidden)]
pub use crate::layout::span::flatten_color_spans;
#[doc(hidden)]
pub use crate::layout::span::flatten_spans;
#[doc(hidden)]
pub use crate::layout::span::parse_css_features;
#[doc(hidden)]
pub use crate::layout::span::push_feature;
#[doc(hidden)]
pub use crate::layout::span::is_hidden_size;
#[doc(hidden)]
pub use crate::layout::span::record_spans_converted;
#[doc(hidden)]
pub use crate::layout::span::replaced_pill_index;
pub use crate::layout::span::reset_span_proof_stats;
pub use crate::layout::span::span_proof_stats;
#[doc(hidden)]
pub use crate::layout::tabular::TabularGlyphs;
#[doc(hidden)]
pub use crate::layout::underline::UnderlineBounds;
#[doc(hidden)]
pub use crate::layout::underline::auto_underline_offset;
#[doc(hidden)]
pub use crate::layout::underline::auto_underline_thickness;
#[doc(hidden)]
pub use crate::layout::underline::for_each_skip_ink_segment;
#[doc(hidden)]
pub use crate::layout::underline::line_end;
#[doc(hidden)]
pub use crate::layout::underline::underline_bounds;
#[doc(hidden)]
pub use crate::layout::underline::underline_edges;
#[doc(hidden)]
pub use crate::layout::underline::underline_edges_with_end;
#[doc(hidden)]
pub use crate::layout::underline::underline_metrics;
#[doc(hidden)]
pub use crate::measure::ContentWidthsBatch;
pub use crate::measure::FamiliesGuard;
pub use crate::measure::FontsGuard;
pub use crate::measure::MeasuredGlyph;
pub use crate::measure::MeasuredGlyphRun;
pub use crate::measure::MeasuredLayout;
pub use crate::measure::MeasuredLineMetrics;
pub use crate::measure::MiddleFit;
pub use crate::measure::MiddleTruncate;
pub use crate::measure::MiddleTruncateOptions;
pub use crate::measure::TextInk;
#[doc(hidden)]
pub use crate::measure::active_measurer;
pub use crate::measure::advance;
#[doc(hidden)]
pub use crate::measure::ascii_metrics;
pub use crate::measure::content_widths;
pub use crate::measure::content_widths_styled;
pub use crate::measure::content_widths_with;
pub use crate::measure::fit_middle;
pub use crate::measure::fit_middle_with;
pub use crate::measure::font_epoch;
pub use crate::measure::ink;
pub use crate::measure::layout;
pub use crate::measure::layout_styled;
pub use crate::measure::layout_styled_no_wrap;
pub use crate::measure::layout_with;
#[doc(hidden)]
pub use crate::measure::lend;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub use crate::measure::line_starts;
pub use crate::measure::measure;
#[doc(hidden)]
pub use crate::measure::measure_byte_x_with;
#[doc(hidden)]
pub use crate::measure::measure_byte_x_with_measurer;
pub use crate::measure::measure_inline;
pub use crate::measure::measure_inline_with;
#[doc(hidden)]
pub use crate::measure::measure_line_heights_with;
pub use crate::measure::measure_line_metrics;
pub use crate::measure::measure_line_metrics_styled;
pub use crate::measure::measure_line_metrics_with;
pub use crate::measure::measure_lines;
pub use crate::measure::measure_lines_styled;
pub use crate::measure::measure_lines_with;
pub use crate::measure::measure_styled;
pub use crate::measure::measure_with;
#[doc(hidden)]
pub use crate::measure::metrics_invalidation_epoch;
#[doc(hidden)]
pub use crate::measure::metrics_scope_stamp;
pub use crate::measure::metrics_stamp;
pub use crate::measure::primary_extents;
#[doc(hidden)]
pub use crate::measure::stream_line_metrics_with;
#[doc(hidden)]
pub use crate::measure::with_content_widths;
pub use crate::measure::with_families;
pub use crate::measure::with_fonts;
pub use crate::measurer::CaretSide;
pub use crate::measurer::CaretStop;
#[doc(hidden)]
pub use crate::measurer::CustomTextLayout;
pub use crate::measurer::LineEnd;
pub use crate::measurer::MeasuredLine;
pub use crate::measurer::MeasuredText;
pub use crate::measurer::PlainAlign;
pub use crate::measurer::PlainWrap;
pub use crate::measurer::TextMeasureRequest;
pub use crate::measurer::TextMeasurer;
pub use crate::measurer::TextWidth;
pub use crate::measurer::VisualCluster;
pub use crate::outline::Outline;
#[doc(hidden)]
pub use crate::paragraphs::AsciiLine;
#[doc(hidden)]
pub use crate::paragraphs::BlockLine;
#[doc(hidden)]
pub use crate::paragraphs::Hit;
#[doc(hidden)]
pub use crate::paragraphs::Paragraph;
#[doc(hidden)]
pub use crate::paragraphs::ParagraphLayout;
#[doc(hidden)]
pub use crate::paragraphs::Piece;
#[doc(hidden)]
pub use crate::paragraphs::Pieces;
#[doc(hidden)]
pub use crate::paragraphs::{ResolvedParagraph, ResolvedParagraphs};
#[doc(hidden)]
pub use crate::paragraphs::PlacedLineWidget;
#[doc(hidden)]
pub use crate::paragraphs::{RangeBoundsCache, RangeEdgeBounds};
pub use crate::paragraphs::TextFlow;
#[doc(hidden)]
pub use crate::paragraphs::TextLayout;
pub use crate::paragraphs::common_end;
pub use crate::paragraphs::common_start;
pub use crate::fonts::blob::FontBlob;
#[doc(hidden)]
pub use crate::fonts::collection::FontCollection;
#[doc(hidden)]
pub use crate::fonts::locale::{GenericFamily, Language, Script, Synthesis};
#[doc(hidden)]
pub use crate::positioned::PositionedA11yChunk;
#[doc(hidden)]
pub use crate::positioned::PositionedA11yLines;
pub use crate::positioned::PositionedText;
#[doc(hidden)]
pub use crate::raster::coretext_match;
pub use crate::raster::coretext_match::FontSmoothing;
pub use crate::raster::coretext_match::TextTuning;
#[doc(hidden)]
pub use crate::raster::effects::GlyphEffect;
pub use crate::raster::macos::mask::MaskPlacement;
pub use crate::raster::macos::mask::SmoothingInk;
pub use crate::raster::macos::mask::smoothed_glyph;
pub use crate::raster::macos::smoothing::ApplePipeline;
#[doc(hidden)]
pub use crate::raster::subpixel;
pub use crate::raster::subpixel::SubpixelOrder;
pub use crate::raster::subpixel::system_font_smoothing;
pub use crate::raster::support::SmoothingSupport;
#[doc(hidden)]
pub use crate::raster::support::note_dual_source;
#[doc(hidden)]
pub use crate::raster::support::with_dual_source_for_test;
pub use rune_core::Affinity;
#[doc(hidden)]
pub use rune_text_types::{EditFlow, EditFlowRef, EditParagraph, EditPiece, VisualLineLayout};
pub use rune_motion::AnimLoop;
pub use rune_motion::AnimPlayback;
pub use rune_motion::AnimRate;
pub use rune_motion::PlaybackClock;
pub use rune_motion::PlaybackSample;
pub use crate::segmenter::word_ends;
pub use crate::system::FontConfig;
#[doc(hidden)]
pub use crate::system::epochs::resolved_family_of;
pub use crate::whitespace::collapse_whitespace;
pub use crate::whitespace::collapse_whitespace_owned;
