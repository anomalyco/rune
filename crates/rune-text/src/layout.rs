//! Text shaping, line breaking, caching, spans, decorations, cursors and runs.

#[cfg(test)]
mod analysis_ascii_tests;
pub(crate) mod box_decos;
pub(crate) mod cache;
pub(crate) use rune_text_types::case;
pub(crate) mod columns;
pub(crate) mod cursor;
pub(crate) mod decorations;
pub(crate) mod hash;
pub(crate) mod id;
pub(crate) mod indent;
#[cfg(test)]
mod inline_box_tests;
pub(crate) mod inline_fit;
pub(crate) mod justify;
#[cfg(test)]
mod justify_tests;
pub(crate) mod line_break;
#[cfg(test)]
mod line_height_mode_tests;
pub(crate) mod line_metrics;
pub(crate) mod ltr_units;
pub(crate) mod mono_cells;
#[cfg(test)]
mod mono_features_tests;
pub(crate) mod pill_chips;
pub(crate) mod pretty;
pub(crate) mod rich;
pub(crate) mod run;
pub(crate) mod shape;
pub(crate) mod shape_styles;
pub(crate) mod shaper_gauge;
#[cfg(test)]
mod shaper_tests;
pub(crate) mod span;
#[cfg(test)]
mod font_extras_tests;
#[cfg(test)]
mod span_style_tests;
pub(crate) use rune_text_types::span::map as span_map;
pub(crate) mod symbol_spacing;
pub(crate) mod tabular;
#[cfg(test)]
mod trak_span_spacing_tests;
pub(crate) mod underline;
#[cfg(test)]
mod underline_tests;
