//! POD text styling, spans, direction, locale, shape-key hashing, icon handles, and layout query
//! traits for Rune, with zero `rune-image`, `rune-font`, `rune-paint`, or `rune-svg` dependencies.

// Remains `forbid(unsafe_code)` on every target except macOS `full-raster`, where a single
// `#[allow(unsafe_code)]` FFI helper in `raster.rs` reads `AppleFontSmoothing` via CoreFoundation
// (under workspace `unsafe_code = "deny"`).
#![cfg_attr(not(all(target_os = "macos", feature = "full-raster")), forbid(unsafe_code))]

pub mod block;
pub mod case;
pub mod css;
pub mod direction;
pub mod edit;
pub mod engine_types;
pub mod external_glyph;
pub mod font_types;
pub mod hash;
pub mod icon;
pub mod locale;
pub mod positioned;
#[doc(hidden)]
pub mod profile;
pub mod raster;
pub mod segmenter;
pub mod span;
pub mod spec;
/// Focused Unicode segmentation (UAX #29) and monospace display-width (UAX #11) helpers backed by
/// `rune-unicode`.
pub mod unicode {
    pub use rune_unicode::{
        EastAsianWidth, GraphemeBoundaries, GraphemeIndices, Graphemes, WordBoundIndices,
        WordBoundaries, ceil_grapheme_boundary, char_width, char_width_cjk, east_asian_width,
        floor_grapheme_boundary, grapheme_boundaries, grapheme_indices, graphemes,
        next_grapheme_boundary, prev_grapheme_boundary, split_word_bound_indices, str_width,
        str_width_cjk, word_break_boundaries,
    };
}

pub use block::{Block, MAX_HEADING_LEVEL, MAX_LIST_LEVEL};
#[doc(hidden)]
pub use block::{CodeBlockLayout, CodeLineGeometry, code_digits_for_count, code_run_digits};
#[doc(hidden)]
pub use case::Source as CaseSource;
pub use case::TextCase;
pub use direction::Direction;
#[doc(hidden)]
pub use direction::{Flow, TextDir, first_strong_char, paragraph_ranges};
pub use edit::hints::{common_end, common_start};
#[doc(hidden)]
pub use edit::{EditFlow, EditFlowRef, EditParagraph, EditPiece, VisualLineLayout};
#[doc(hidden)]
pub use engine_types::{
    Alignment, AlignmentOptions, BaseDirection, BoundingBox, BreakReason, InlineBoxKind,
    LineHeight, VerticalAlign,
};
pub use external_glyph::{ExternalFont, ExternalGlyph};
pub use font_types::FontFace;
pub use font_types::LazyFont;
pub use font_types::TextEmojiFallback;
#[doc(hidden)]
pub use font_types::{
    FamilyFeatureMap, FamilySizeAdjustMap, ScriptFallbackMap, ScriptTag, build_family_feature_map,
    build_script_map, is_keyboard_symbol, is_pictographic, normalize_emoji_family,
    normalize_family_feature_key, normalize_family_size_adjust, normalize_feature_list,
    normalize_unicode_ranges, parse_script_families, unicode_ranges_contain,
};
#[doc(hidden)]
pub use hash::{
    byte_ordered, directed, elide_key, mix_element_features, mix_family_features, mix_inline_boxes,
    mix_language, mix_line_height_mode, mix_line_layouts, mix_line_widgets, mix_mono_tab_columns,
    mix_font_extras, mix_no_wrap_ranges, mix_span_boxes, mix_span_styles, mix_text_box_trim, mix_word_break, mix_wrap_trailing_spaces,
    shape_key, shape_key_certified,
};
pub use hash::{text_hash, text_hash_certified};
pub use icon::{
    DynamicIconError, DynamicIconId, DynamicIconLimits, Icon, IconSource, OwnedIcon, SanitizedSvg,
    SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg, sanitize_svg, set_icon_swap,
    set_icon_swap_size,
};
#[doc(hidden)]
pub use icon::{Facing, IconCacheKey, IconKind};
pub use locale::{FontSynthesis, FontWidth};
#[doc(hidden)]
pub use locale::{GenericFamily, Language, Script, Synthesis};
pub use positioned::PositionedText;
#[doc(hidden)]
pub use positioned::{PositionedA11yChunk, PositionedA11yLines};
#[doc(hidden)]
pub use raster::GlyphEffect;
pub use raster::{ApplePipeline, FontSmoothing, SmoothingSupport, SubpixelOrder, TextTuning};
pub use rune_core::Affinity;
pub use rune_motion::{AnimLoop, AnimPlayback, AnimRate, PlaybackClock, PlaybackSample};
pub use segmenter::word_ends;
#[doc(hidden)]
pub use span::{
    BareIcon, INLINE_BOX, Ink, InlineBoxRun, LineWidgetRun, SpanBoxRun, flatten_color_spans,
    flatten_spans, is_hidden_size, parse_css_features, push_feature, record_spans_converted,
    replaced_pill_index,
};
pub use span::{
    CertifiedSpans, ColorSpan, DecorationLine, DecorationStyle, HighlightKey, InlineAlign,
    InlineBox,
    LineHeightMode, LineWidgetHeight, Link, LinkPaint, PillChip, PillMetrics, Replace, SPAN_RADIUS,
    Span, SpanBox, SpanFamily, SpanProof, SpanProofStats, SpanStyle, TextBoxEdge, TextBoxOver,
    TextBoxTrim, TextBoxUnder, TextDecoration, TextHighlight, TextWrap, WordBreak,
    reset_span_proof_stats, span_proof_stats,
};
pub use spec::{
    ColumnPolicy, DEFAULT_MONO_TAB_COLUMNS, LineLayout, MiddleFit, MiddleTruncate,
    MiddleTruncateOptions, Run,
    TextColumns, set_pretty_wrap,
};
#[doc(hidden)]
pub use spec::{HangingIndent, TextInput, pretty_wrap, trim_line_layouts};
