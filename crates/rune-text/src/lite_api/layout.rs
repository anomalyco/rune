//! Rich layout inputs, cached runs, elision entries, tabular glyphs, and multi-column layout types.

use std::hash::{Hash, Hasher};
use std::num::NonZeroU8;
use std::ops::Range;
use std::rc::Rc;

use rune_core::Affinity;
use rune_core::tok::TextStyle;

use super::block::{Block, CodeBlockLayout};
use super::dir::{Direction, Flow, TextDir};
use super::engine::{Alignment, BrokenParagraph};
use super::hash::{HangingIndent, LineLayout};
use super::locales::Language;
use super::span::{PillChip, Span};
use super::styles::{InlineBoxRun, LineHeightMode, LineWidgetRun, SpanBoxRun, SpanStyle};

pub const DEFAULT_MONO_TAB_COLUMNS: NonZeroU8 = NonZeroU8::new(4).unwrap();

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

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct TextInput<'a> {
    pub content: &'a str,
    pub spans: &'a [Span],
    pub blocks: &'a [Block],
    pub code_block: CodeBlockLayout,
    pub pills: &'a [PillChip],
    pub span_boxes: &'a [SpanBoxRun],
    pub inline_boxes: &'a [InlineBoxRun],
    pub line_widgets: &'a [LineWidgetRun],
    pub no_wrap_ranges: &'a [(u32, u32)],
    pub span_styles: &'a [SpanStyle],
    pub element_features: &'a [([u8; 4], u16)],
    pub mono_tab_columns: NonZeroU8,
    pub line_height_mode: LineHeightMode,
    pub text_indent: f32,
    pub hanging_indent: HangingIndent,
    pub line_layouts: &'a [LineLayout],
    pub style: TextStyle,
    pub shape_key: Option<u64>,
    pub wrap_anywhere: bool,
    pub pretty: bool,
    pub total_fit: bool,
    pub redacted: bool,
    pub masked_display: bool,
    pub by_line: bool,
    pub by_paragraph: bool,
    pub dir: TextDir,
    pub language: Option<Language>,
}

impl<'a> TextInput<'a> {
    #[doc(hidden)]
    pub fn plain(content: &'a str, spans: &'a [Span], style: TextStyle) -> Self {
        Self {
            content,
            spans,
            blocks: &[],
            code_block: CodeBlockLayout::DEFAULT,
            pills: &[],
            span_boxes: &[],
            inline_boxes: &[],
            line_widgets: &[],
            no_wrap_ranges: &[],
            span_styles: &[],
            element_features: &[],
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
            text_indent: 0.0,
            hanging_indent: HangingIndent::None,
            line_layouts: &[],
            style,
            shape_key: None,
            wrap_anywhere: false,
            pretty: false,
            total_fit: false,
            redacted: false,
            masked_display: false,
            by_line: false,
            by_paragraph: false,
            dir: TextDir::Auto,
            language: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RichLayoutOptions {
    pub(super) align: Alignment,
    wrap_anywhere: bool,
    direction: Direction,
    flow: Option<Flow>,
    byte_order: bool,
    mono_tab_columns: NonZeroU8,
    line_height_mode: LineHeightMode,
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
            direction: Direction::Auto,
            flow: None,
            byte_order: false,
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
            language: None,
        }
    }
    pub fn align(mut self, align: Alignment) -> Self { self.align = align; self }
    pub fn wrap_anywhere(mut self) -> Self { self.wrap_anywhere = true; self }
    pub fn direction(mut self, direction: Direction) -> Self { self.direction = direction; self }
    pub fn flow(mut self, flow: Option<Flow>) -> Self { self.flow = flow; self }
    pub fn byte_order(mut self, enabled: bool) -> Self { self.byte_order = enabled; self }
    pub fn mono_tab_columns(mut self, columns: NonZeroU8) -> Self { self.mono_tab_columns = columns; self }
    pub fn line_height_mode(mut self, mode: LineHeightMode) -> Self { self.line_height_mode = mode; self }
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

#[derive(Clone, Debug)]
pub struct Run {
    text: Rc<str>,
    #[doc(hidden)]
    pub hash: u64,
}

impl Run {
    pub fn new(text: impl Into<Rc<str>>) -> Self {
        let text: Rc<str> = text.into();
        let mut h = rune_core::FxHasher::default();
        text.hash(&mut h);
        Self { text, hash: h.finish() }
    }
    pub fn as_str(&self) -> &str { &self.text }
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColumnPolicy {
    #[default]
    Balanced,
    Sequential,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextColumns {
    count: u16,
    gap: f32,
    policy: ColumnPolicy,
    orphans: u16,
    widows: u16,
}

impl Default for TextColumns {
    #[inline]
    fn default() -> Self { Self::SINGLE }
}

impl Eq for TextColumns {}

impl TextColumns {
    pub const SINGLE: Self = Self {
        count: 1,
        gap: 0.0,
        policy: ColumnPolicy::Balanced,
        orphans: 1,
        widows: 1,
    };

    pub fn new(count: usize, gap: f32) -> Self {
        let count = count.clamp(1, u16::MAX as usize) as u16;
        let gap = if count > 1 && gap.is_finite() && gap > 0.0 { gap } else { 0.0 };
        Self { count, gap, policy: ColumnPolicy::Balanced, orphans: 1, widows: 1 }
    }
    pub fn policy(mut self, policy: ColumnPolicy) -> Self {
        if self.count > 1 { self.policy = policy; }
        self
    }
    pub fn orphans(mut self, min_lines: u16) -> Self { self.orphans = min_lines.max(1); self }
    pub fn widows(mut self, min_lines: u16) -> Self { self.widows = min_lines.max(1); self }
    pub const fn count(self) -> usize { self.count as usize }
    pub const fn gap(self) -> f32 { self.gap }
    pub const fn column_policy(self) -> ColumnPolicy { self.policy }
    pub const fn orphan_lines(self) -> u16 { self.orphans }
    pub const fn widow_lines(self) -> u16 { self.widows }
    pub const fn is_active(self) -> bool { self.count > 1 }
    pub fn hash_bits(self) -> (u16, u32, u8, u16, u16) {
        let gap_bits = if self.gap == 0.0 { 0.0f32.to_bits() } else { self.gap.to_bits() };
        (self.count, gap_bits, self.policy as u8, self.orphans, self.widows)
    }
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
