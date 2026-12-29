//! Rich layout inputs, cached runs, elision entries, tabular glyphs, and multi-column layout types.

use std::num::NonZeroU8;
use std::ops::Range;
use std::rc::Rc;

use rune_core::Affinity;

use super::dir::{Direction, Flow};
use super::engine::{Alignment, BrokenParagraph};
use super::locales::Language;
use super::styles::LineHeightMode;

pub use rune_text_types::{FontSynthesis, FontWidth, TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder, TextWrap, WordBreak};
pub use rune_text_types::spec::{ColumnPolicy, DEFAULT_MONO_TAB_COLUMNS, Run, TextColumns};

#[doc(hidden)]
pub type TextInput<'a> = rune_text_types::TextInput<'a, rune_image::pixels::Pixels>;

#[doc(hidden)]
pub type LayoutId = u64;

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Cached,
    Owned,
    Secret,
}

#[doc(hidden)]
#[derive(Clone)]
pub struct CachedElision {
    pub layout: Rc<BrokenParagraph>,
    pub head: usize,
    pub tail: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RichLayoutOptions {
    pub(super) align: Alignment,
    wrap_anywhere: bool,
    wrap_trailing_spaces: bool,
    direction: Direction,
    flow: Option<Flow>,
    byte_order: bool,
    mono_tab_columns: NonZeroU8,
    line_height_mode: LineHeightMode,
    word_break: WordBreak,
    text_box_trim: TextBoxTrim,
    text_box_edge: TextBoxEdge,
    word_spacing_bits: u32,
    font_width_bits: u32,
    font_synthesis: FontSynthesis,
    language: Option<Language>,
}

impl Default for RichLayoutOptions {
    fn default() -> Self { Self::new() }
}

impl RichLayoutOptions {
    pub fn new() -> Self {
        Self {
            align: Alignment::Start,
            wrap_anywhere: false,
            wrap_trailing_spaces: false,
            direction: Direction::Auto,
            flow: None,
            byte_order: false,
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
            word_break: WordBreak::Normal,
            text_box_trim: TextBoxTrim::None,
            text_box_edge: TextBoxEdge::TEXT,
            word_spacing_bits: 0,
            font_width_bits: FontWidth::NORMAL.ratio().to_bits(),
            font_synthesis: FontSynthesis::ALL,
            language: None,
        }
    }
    pub fn align(mut self, align: Alignment) -> Self { self.align = align; self }
    pub fn wrap_anywhere(mut self) -> Self { self.wrap_anywhere = true; self }
    pub fn wrap_trailing_spaces(mut self) -> Self { self.wrap_trailing_spaces = true; self }
    pub fn direction(mut self, direction: Direction) -> Self { self.direction = direction; self }
    pub fn flow(mut self, flow: Option<Flow>) -> Self { self.flow = flow; self }
    pub fn byte_order(mut self, enabled: bool) -> Self { self.byte_order = enabled; self }
    pub fn mono_tab_columns(mut self, columns: NonZeroU8) -> Self { self.mono_tab_columns = columns; self }
    pub fn line_height_mode(mut self, mode: LineHeightMode) -> Self { self.line_height_mode = mode; self }
    pub fn word_break(mut self, mode: WordBreak) -> Self { self.word_break = mode; self }
    pub fn text_box_trim(mut self, trim: TextBoxTrim) -> Self { self.text_box_trim = trim; self }
    pub fn text_box_edge(mut self, over: TextBoxOver, under: TextBoxUnder) -> Self { self.text_box_edge = TextBoxEdge::new(over, under); self }
    pub fn word_spacing(mut self, points: f32) -> Self {
        let v = if points.is_finite() && points != 0.0 { points } else { 0.0 };
        self.word_spacing_bits = v.to_bits();
        self
    }
    pub fn font_width(mut self, width: FontWidth) -> Self {
        self.font_width_bits = width.sanitized().ratio().to_bits();
        self
    }
    pub const fn font_synthesis(mut self, weight: bool, style: bool) -> Self {
        self.font_synthesis = FontSynthesis::new(weight, style);
        self
    }
    #[doc(hidden)]
    pub const fn with_font_synthesis(mut self, synthesis: FontSynthesis) -> Self {
        self.font_synthesis = synthesis;
        self
    }
    pub fn language(mut self, tag: impl AsRef<str>) -> Self {
        let t = tag.as_ref().trim();
        if t.is_empty() {
            self.language = None;
        } else if let Ok(l) = Language::parse(t) {
            self.language = Some(l);
        }
        self
    }
    #[doc(hidden)]
    pub const fn with_language(mut self, language: Option<Language>) -> Self {
        self.language = language;
        self
    }
}

pub struct RunLayout {
    #[doc(hidden)]
    pub layout: Rc<BrokenParagraph>,
}

impl RunLayout {
    pub fn x(&self, _at: usize) -> Option<f32> { Some(0.0) }
    pub fn advance(&self, _at: usize, _scale: f32) -> Option<f32> { Some(self.layout.width) }
}

#[doc(hidden)]
#[derive(Clone)]
pub struct TabularGlyphs {
    value_id: u64,
    layout: Rc<BrokenParagraph>,
}

impl TabularGlyphs {
    pub fn value_id(&self) -> u64 { self.value_id }
    pub fn layout(&self) -> &Rc<BrokenParagraph> { &self.layout }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnSlice {
    pub lines: Range<usize>,
    pub x: f32,
    pub y_offset: f32,
    pub col_width: f32,
    pub height: f32,
    pub byte_range: Range<usize>,
}

pub struct ColumnLayout {
    pub layout: Rc<BrokenParagraph>,
    pub columns: Vec<ColumnSlice>,
    pub config: TextColumns,
    pub col_width: f32,
    pub gap_px: f32,
}

impl ColumnLayout {
    pub fn column_width_for(max_width: Option<f32>, config: TextColumns, scale: f32) -> Option<f32> {
        let mw = max_width?;
        let count = config.count().max(1) as f32;
        let gap_px = config.gap() * scale;
        Some(((mw - gap_px * (count - 1.0)) / count).max(0.0))
    }

    pub fn build(
        layout: Rc<BrokenParagraph>,
        config: TextColumns,
        scale: f32,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> Self {
        Self::build_clamped(layout, config, scale, max_width, max_height, usize::MAX)
    }

    pub fn build_clamped(
        layout: Rc<BrokenParagraph>,
        config: TextColumns,
        scale: f32,
        max_width: Option<f32>,
        _max_height: Option<f32>,
        max_lines: usize,
    ) -> Self {
        let gap_px = config.gap() * scale;
        let col_width = Self::column_width_for(max_width, config, scale).unwrap_or(layout.width);
        let n = layout.len().min(max_lines);
        let slice = ColumnSlice {
            lines: 0..n,
            x: 0.0,
            y_offset: 0.0,
            col_width,
            height: layout.height,
            byte_range: 0..layout.text_len(),
        };
        Self { layout, columns: vec![slice], config, col_width, gap_px }
    }

    pub fn column_count(&self) -> usize { self.columns.len() }
    pub fn is_rtl(&self) -> bool { self.layout.is_rtl() }
    pub fn column_for_line(&self, line_ix: usize) -> Option<&ColumnSlice> {
        self.columns.iter().find(|c| c.lines.contains(&line_ix))
    }
    pub fn column_for_byte(&self, at: usize, _affinity: Affinity) -> Option<&ColumnSlice> {
        self.columns.iter().find(|c| c.byte_range.contains(&at)).or_else(|| self.columns.first())
    }
    pub fn column_for_x(&self, x: f32) -> Option<&ColumnSlice> {
        self.columns.iter().find(|c| x >= c.x && x <= c.x + c.col_width).or_else(|| self.columns.first())
    }
}
