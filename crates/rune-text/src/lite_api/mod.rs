//! Non-`text-full` public API surface for `rune-text` (`feature = "lite-api"`, implied by
//! `text-system`).
//!
//! Exports the same root symbols and hidden submodules as `text-full` (`exports.rs` plus
//! `TextSystem`, `engine`, `fonts`, `icon`, `outline`, `profile`, and `segmenter`), reusing the
//! canonical POD definitions from `rune-text-types` without depending on `rune-font`, `rune-svg`,
//! or `rune-justify`:
//! - With `feature = "text-system-core"` (also implied by `text-system`), [`TextSystem`] delegates
//!   shaping and `R8Unorm` glyph-mask rasterization to [`crate::system_text::SystemTextEngine`]
//!   and packs glyphs into a lazily allocated single-page `2048 × 2048` shelf [`Atlas`]
//!   implementing `rune_paint::atlas::GlyphAtlas` (plus an inert `OutlineStore` implementing
//!   `OutlineSurface`).
//! - Without `feature = "text-system-core"`, [`TextSystem`] and [`Atlas`] are zero-allocation inert
//!   stubs returning empty layouts and empty dirty rects.

#![forbid(unsafe_code)]

mod atlas;
mod cache;
mod cursor;
mod deco;
mod dynicon;
mod emit;
#[doc(hidden)]
pub mod engine;
mod flow;
mod fontdb;
#[doc(hidden)]
pub mod fonts;
mod hash;
#[doc(hidden)]
pub mod icon;
mod layout;
mod measure;
mod measurer;
#[doc(hidden)]
pub mod outline;
mod paragraphs;
#[doc(hidden)]
pub mod profile;
mod raster;
mod shaping;
mod sysicons;
mod system;
mod views;

#[cfg(all(test, not(feature = "text-full"), feature = "lite-api"))]
mod tests;

use rune_text_types::block;
#[doc(hidden)]
pub use rune_text_types::locale as locales;
use rune_text_types::positioned;
use rune_text_types::span as styles;

mod dir {
    use std::borrow::Cow;

    pub use rune_text_types::direction::{
        Direction, Flow, TextDir, first_strong_char, paragraph_ranges,
    };

    pub fn collapse_whitespace(s: &str) -> Cow<'_, str> {
        let trimmed = s.trim();
        let mut needs_alloc = trimmed.len() != s.len();
        if !needs_alloc {
            let mut prev_ws = false;
            for c in trimmed.chars() {
                if c.is_whitespace() {
                    if c != ' ' || prev_ws {
                        needs_alloc = true;
                        break;
                    }
                    prev_ws = true;
                } else {
                    prev_ws = false;
                }
            }
        }
        if !needs_alloc {
            return Cow::Borrowed(s);
        }
        let mut out = String::with_capacity(trimmed.len());
        let mut prev_ws = false;
        for c in trimmed.chars() {
            if c.is_whitespace() {
                if !prev_ws {
                    out.push(' ');
                    prev_ws = true;
                }
            } else {
                out.push(c);
                prev_ws = false;
            }
        }
        Cow::Owned(out)
    }

    pub fn collapse_whitespace_owned(s: String) -> String {
        match collapse_whitespace(&s) {
            Cow::Borrowed(_) => s,
            Cow::Owned(owned) => owned,
        }
    }
}

pub mod segmenter {
    pub use rune_text_types::segmenter::{
        GraphemeIndices, Graphemes, WORD_WINDOW_HALF, WordBoundIndices, ceil_grapheme_boundary,
        first_segment_is_word, floor_grapheme_boundary, grapheme_indices, graphemes,
        is_word_segment, next_grapheme_boundary, non_complex_word_starts, prev_grapheme_boundary,
        split_word_bound_indices, word_ends, word_starts_for_lengths, word_window, words,
    };

    #[doc(hidden)]
    pub fn install() {}

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn first_frame_presented() {}
}

mod span {
    #[doc(hidden)]
    pub type BareIcon = rune_text_types::BareIcon<rune_image::pixels::Pixels>;
    pub type PillChip = rune_text_types::PillChip<rune_image::pixels::Pixels>;

    pub use rune_text_types::span::{
        CertifiedSpans, ColorSpan, Ink, PillMetrics, Replace, Span, SpanProof, SpanProofStats,
        TextHighlight, flatten_color_spans, flatten_spans, is_hidden_size, record_spans_converted,
        replaced_pill_index, reset_span_proof_stats, span_proof_stats,
    };
}

pub use atlas::{ATLAS_SIZE, Atlas, AtlasCpuResidency, QueuedFill};
pub use block::{
    Block, CodeBlockLayout, CodeLineGeometry, MAX_HEADING_LEVEL, MAX_LIST_LEVEL,
    code_digits_for_count, code_run_digits,
};
pub use cache::{
    AtlasBacking, AtlasPage, GLIDE_PHASES, GlyphQuad, MAX_OVERFLOW_PAGES, PathGlyph, fill_bench,
    mask_cache,
};
pub use cursor::{
    Cursor, cursor_from_point, cursor_geometry, line_edge, move_line, range_boxes, space_ahead,
    visual_step,
};
pub use deco::{
    Deco, DecoPattern, PaintedDeco, PaintedDecoKind, PillIcon, SPAN_RADIUS, UnderlineBounds,
    auto_underline_offset, auto_underline_thickness, band_glyphs_exceed, bare_icons,
    bare_icons_in_lines, certified_run_x_limits, custom_fragment_byte_range,
    for_each_skip_ink_segment, line_end, line_fragment_byte_range, ltr_units, mono_center_shift_px,
    pill_chip_boxes, pill_chips, pill_chips_with_images, pill_chips_with_images_in_lines,
    snap_custom_range, snap_range_to_clusters, span_box_decorations, span_box_decorations_in_lines,
    underline_bounds, underline_edges, underline_edges_with_end, underline_metrics,
    wrapped_edge_pads,
};
pub use dir::{
    Direction, Flow, TextDir, collapse_whitespace, collapse_whitespace_owned, first_strong_char,
    paragraph_ranges,
};
pub use dynicon::{
    DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits, IconCacheKey, IconSource,
    OwnedIcon,
};
pub use engine::{
    Alignment, AlignmentOptions, BaseDirection, BoundingBox, BreakReason, BrokenParagraph,
    InlineBoxKind, LineHeight, ShapedParagraph, VerticalAlign, set_unicode_line_breaks,
    unicode_line_breaks,
};
pub use flow::{Piece, Pieces, RangeBoundsCache, RangeEdgeBounds, TextFlow};
pub use fontdb::blob::FontBlob;
pub use fontdb::collection::FontCollection;
pub use fontdb::woff2::{
    MAX_WOFF2_DECOMPRESSED_BYTES, Woff2Error, decode_woff2, decode_woff2_with_limit, is_woff2,
};
pub use fonts::face_weights::{self, FaceWeights, set_face_weights};
pub use fonts::full_faces::{self, add_font, add_font_with, add_static_font, add_static_font_with};
pub use fonts::on_demand::{
    self, LazyFont, register_lazy_font, register_lazy_font_for, register_lazy_font_with,
};
pub use fonts::system_fonts::{
    InstalledFamily, family_coverage, family_maps, installed_families, prewarm_system_fonts,
    set_system_fonts, system_fonts_enabled,
};
pub use fonts::{
    FamilyFeatureMap, FamilySizeAdjustMap, FontFace, ScriptFallbackMap, ScriptTag,
    TextEmojiFallback, ThreadLanguageGuard, build_family_feature_map, build_script_map,
    choose_all_family_features, choose_all_family_size_adjust, choose_emoji_family,
    choose_families, choose_family_feature_list, choose_family_features, choose_family_size_adjust,
    choose_script_fallback, choose_script_fallbacks, clear_family_features,
    clear_family_size_adjust, clear_script_fonts, compare_names, is_keyboard_symbol,
    is_pictographic, normalize_emoji_family, normalize_family_feature_key,
    normalize_family_size_adjust, normalize_feature_list, parse_script_families,
    register_lazy_pua_fonts, resolved_family_of, set_all_family_features, set_family_features,
    set_family_size_adjust, set_language, set_script_fonts,
};
pub use hash::{
    HangingIndent, LineLayout, Source as CaseSource, TextCase, byte_ordered, directed, elide_key,
    last_line_fill, layout_height, layout_height_with_mode, mix_element_features,
    mix_family_features, mix_inline_boxes, mix_language, mix_line_height_mode, mix_line_layouts,
    mix_line_widgets, mix_mono_tab_columns, mix_no_wrap_ranges, mix_span_boxes, mix_span_styles,
    mix_font_extras, mix_text_box_trim, mix_word_break, mix_wrap_trailing_spaces,
    pretty_wrap, set_pretty_wrap, shape_key, shape_key_certified, spec_height,
    spec_height_with_mode, stream_height_lag, text_hash, text_hash_certified, text_width,
    trim_line_layouts, trimmed_height_to_line,
};
pub use icon::{
    AnimState, AnimatedQuad, Facing, Icon, IconKind, OwnedIconCoverage, PlaybackInput,
    SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg, icon_coverage,
    icon_coverage_owned, icon_coverage_owned_scaled, icon_coverage_placed, icon_coverage_scaled,
    icon_coverage_source, sanitize_svg, set_icon_swap, set_icon_swap_size,
};
pub use layout::{
    CachedElision, ColumnLayout, ColumnPolicy, ColumnSlice, DEFAULT_MONO_TAB_COLUMNS, Keep,
    FontSynthesis, FontWidth, LayoutId, RichLayoutOptions, Run, RunLayout, TabularGlyphs, TextBoxEdge, TextBoxOver,
    TextBoxTrim, TextBoxUnder, TextColumns, TextInput, TextWrap, WordBreak,
};
pub use locales::{GenericFamily, Language, Script, Synthesis};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use measure::line_starts;
pub use measure::{
    FamiliesGuard, FontsGuard, MeasuredGlyph, MeasuredGlyphRun, MeasuredLayout,
    MeasuredLineMetrics, MiddleFit, MiddleTruncate,
    MiddleTruncateOptions, TextInk, active_measurer, advance, ascii_metrics, content_widths,
    content_widths_styled, content_widths_with, fit_middle, fit_middle_with, font_epoch, ink, layout, layout_styled, layout_styled_no_wrap, layout_with, lend, measure, measure_byte_x_with,
    measure_byte_x_with_measurer, measure_inline, measure_inline_with, measure_line_heights_with,
    measure_line_metrics, measure_line_metrics_styled, measure_line_metrics_with, measure_lines,
    measure_lines_styled, measure_lines_with, measure_styled, measure_with, metrics_stamp,
    primary_extents,
    stream_line_metrics_with, with_families, with_fonts,
};
#[doc(hidden)]
pub use measure::{ContentWidthsBatch, metrics_invalidation_epoch, metrics_scope_stamp, with_content_widths};
pub use measurer::{
    CaretSide, CaretStop, CustomTextLayout, LineEnd, MeasuredLine, MeasuredText, PlainAlign,
    PlainWrap, TextMeasureRequest, TextMeasurer, TextWidth, VisualCluster,
};
pub use outline::{Outline, OutlineBacking};
pub use paragraphs::{
    AsciiLine, BlockLine, Hit, Paragraph, ParagraphLayout, PlacedLineWidget, ResolvedParagraph,
    ResolvedParagraphs, TextLayout, common_end, common_start,
};
pub use positioned::{PositionedA11yChunk, PositionedA11yLines, PositionedText};
pub use raster::{
    ApplePipeline, FontSmoothing, GlyphEffect, MaskPlacement, SmoothingInk, SmoothingSupport,
    SubpixelOrder, TextTuning, coretext_match, smoothed_glyph,
    note_dual_source, subpixel, with_dual_source_for_test,
};
pub use raster::subpixel::system_font_smoothing;
pub use rune_core::Affinity;
pub use rune_motion::{AnimLoop, AnimPlayback, AnimRate, PlaybackClock, PlaybackSample};
#[doc(hidden)]
pub use rune_text_types::{EditFlow, EditFlowRef, EditParagraph, EditPiece, VisualLineLayout};
pub use segmenter::word_ends;
pub use span::{
    BareIcon, CertifiedSpans, ColorSpan, Ink, PillChip, PillMetrics, Replace, Span, SpanProof,
    SpanProofStats, TextHighlight, flatten_color_spans, flatten_spans, is_hidden_size,
    record_spans_converted, replaced_pill_index, reset_span_proof_stats, span_proof_stats,
};
pub use styles::{
    DecorationLine, DecorationStyle, INLINE_BOX, InlineAlign, InlineBox, InlineBoxRun,
    LineHeightMode, LineWidgetHeight, LineWidgetRun, Link, LinkPaint, SpanBox, SpanBoxRun,
    SpanFamily, SpanStyle, TextDecoration, parse_css_features, push_feature,
};
pub use system::{FontConfig, TextSystem};
pub use views::{
    ClusterView, GlyphRunView, InlineBoxView, LineMetrics, LineView, PositionedItem, RunView,
    VisualClusterItem,
};
