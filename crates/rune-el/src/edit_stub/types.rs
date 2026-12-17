//! Value, model, IME, HTML, display-map, command, and substitution stub types for `edit_stub`.

use std::ops::Range;

use rune_core::color::{Color, oklch, oklcha};
use rune_core::keys::KeySide;
use rune_core::Affinity;
use rune_text_types::Block;

pub const IMAGE_FALLBACK_LABEL: &str = "\u{fffc}";
#[doc(hidden)]
pub const IME_WINDOW_BYTES: usize = 4096;
#[doc(hidden)]
pub const MULTILINE_SECURE_MASK: &str = "••••••••••••";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditOutcome {
    pub submit: bool,
    pub copy: Option<String>,
    pub blur: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LengthUnit {
    #[default]
    Chars,
    Utf16,
}

impl LengthUnit {
    pub fn measure(self, s: &str) -> usize {
        match self {
            Self::Chars => s.chars().count(),
            Self::Utf16 => s.encode_utf16().count(),
        }
    }

    pub const fn char_len(self, c: char) -> usize {
        match self {
            Self::Chars => 1,
            Self::Utf16 => c.len_utf16(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BudgetScope {
    #[default]
    AllEdits,
    UserInputOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InputBudget {
    max: usize,
    unit: LengthUnit,
    scope: BudgetScope,
}

impl InputBudget {
    pub const fn new(max: usize, unit: LengthUnit, scope: BudgetScope) -> Self {
        Self { max, unit, scope }
    }
    pub const fn chars(max: usize) -> Self {
        Self::new(max, LengthUnit::Chars, BudgetScope::AllEdits)
    }
    pub const fn utf16(max: usize) -> Self {
        Self::new(max, LengthUnit::Utf16, BudgetScope::AllEdits)
    }
    pub const fn utf16_user(max: usize) -> Self {
        Self::new(max, LengthUnit::Utf16, BudgetScope::UserInputOnly)
    }
    pub const fn with_unit(mut self, unit: LengthUnit) -> Self {
        self.unit = unit;
        self
    }
    pub const fn with_scope(mut self, scope: BudgetScope) -> Self {
        self.scope = scope;
        self
    }
    pub const fn user_input_only(mut self) -> Self {
        self.scope = BudgetScope::UserInputOnly;
        self
    }
    pub const fn max(self) -> usize { self.max }
    pub const fn unit(self) -> LengthUnit { self.unit }
    pub const fn scope(self) -> BudgetScope { self.scope }
    pub fn measure(self, s: &str) -> usize { self.unit.measure(s) }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrow { Left, Right, WordLeft, WordRight }

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing { At(usize, Affinity), Edge }

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaretMove {
    Left, Right, WordLeft, WordRight, Up, Down, ParagraphUp, ParagraphDown,
    LineStart, LineEnd, DocStart, DocEnd, PageUp, PageDown,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditCmd {
    MoveForward { extend: bool },
    MoveBackward { extend: bool },
    MoveLeft { extend: bool },
    MoveRight { extend: bool },
    MoveUp { extend: bool },
    MoveDown { extend: bool },
    MoveWordForward { extend: bool },
    MoveWordBackward { extend: bool },
    MoveWordLeft { extend: bool },
    MoveWordRight { extend: bool },
    MoveToBeginningOfLine { extend: bool },
    MoveToEndOfLine { extend: bool },
    MoveToLeftEndOfLine { extend: bool },
    MoveToRightEndOfLine { extend: bool },
    MoveToBeginningOfParagraph { extend: bool },
    MoveToEndOfParagraph { extend: bool },
    MoveToBeginningOfDocument { extend: bool },
    MoveToEndOfDocument { extend: bool },
    PageUp { extend: bool },
    PageDown { extend: bool },
    MoveParagraphForward { extend: bool },
    MoveParagraphBackward { extend: bool },
    DeleteBackward,
    DeleteForward,
    DeleteWordBackward,
    DeleteWordForward,
    DeleteToBeginningOfLine,
    DeleteToEndOfLine,
    DeleteToBeginningOfParagraph,
    DeleteToEndOfParagraph,
    Transpose,
    Yank,
    SelectAll,
    SelectLine,
    SelectParagraph,
    SelectWord,
    InsertNewline,
    InsertNewlineIgnoringFieldEditor,
    InsertLineBreak,
    InsertTab,
    InsertBacktab,
}

impl EditCmd {
    pub fn from_macos_selector(_selector: &str) -> Option<Self> { None }
    pub const fn is_read_only_safe(self) -> bool { false }
}

#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyCommands {
    pub cmds: Vec<EditCmd>,
    pub from_selector: bool,
}

impl KeyCommands {
    pub fn from_macos_selectors<S: AsRef<str>>(_selectors: &[S]) -> Self { Self::default() }
    pub fn is_empty(&self) -> bool { !self.from_selector && self.cmds.is_empty() }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirChord { #[default] Idle, Ctrl, Armed(KeySide) }

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreeditDisplay {
    pub text: Box<str>,
    pub base_hash: u64,
    pub display_hash: u64,
    pub at: u32,
    pub removed: u32,
    pub inserted: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySpan {
    pub model: Range<usize>,
    pub display: Range<usize>,
}

impl DisplaySpan {
    pub const fn is_concealed(&self) -> bool { self.display.start >= self.display.end }
    pub const fn is_replacement(&self) -> bool { self.display.start < self.display.end }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayMap {
    model_len: usize,
    display_len: usize,
    spans: Vec<DisplaySpan>,
}

impl DisplayMap {
    pub const fn identity(len: usize) -> Self {
        Self { model_len: len, display_len: len, spans: Vec::new() }
    }
    pub fn from_concealed(text: &str, _concealed: &[Range<usize>]) -> Self {
        Self::identity(text.len())
    }
    pub fn from_replacements(model_len: usize, _replacements: &[(Range<usize>, usize)]) -> Self {
        Self::identity(model_len)
    }
    pub fn is_identity(&self) -> bool { self.spans.is_empty() }
    pub const fn model_len(&self) -> usize { self.model_len }
    pub const fn display_len(&self) -> usize { self.display_len }
    pub fn spans(&self) -> &[DisplaySpan] { &self.spans }
    pub fn model_to_display(&self, model_byte: usize) -> usize { model_byte }
    pub fn model_to_display_end(&self, model_byte: usize) -> usize { model_byte }
    pub fn display_to_model(&self, display_byte: usize) -> usize { display_byte }
    pub fn display_to_model_start(&self, display_byte: usize) -> usize { display_byte }
    pub fn display_to_model_nearest(&self, display_byte: usize) -> usize { display_byte }
    pub fn replacement_at_display(&self, _display_byte: usize) -> Option<Range<usize>> { None }
    pub fn map_range(&self, start: usize, end: usize) -> Vec<(u32, u32)> {
        if start < end { vec![(start as u32, end as u32)] } else { Vec::new() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DraggedSlice;

impl DraggedSlice {
    pub fn plain(&self) -> &str { "" }
    pub fn is_empty(&self) -> bool { true }
}

#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HtmlPill { id: String, label: String }

impl HtmlPill {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self { id: id.into(), label: label.into() }
    }
    pub fn from_alt(id: impl Into<String>, alt: Option<&str>) -> Self {
        Self { id: id.into(), label: alt.unwrap_or(IMAGE_FALLBACK_LABEL).to_owned() }
    }
    pub fn id(&self) -> &str { &self.id }
    pub fn label(&self) -> &str { &self.label }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HtmlImage { src: String, alt: Option<String> }

impl HtmlImage {
    pub fn new(src: impl Into<String>) -> Self { Self { src: src.into(), alt: None } }
    pub fn alt(mut self, alt: impl Into<String>) -> Self { self.alt = Some(alt.into()); self }
    pub fn pill_alt(mut self, label: &str) -> Self {
        if label != IMAGE_FALLBACK_LABEL { self.alt = Some(label.to_owned()); }
        self
    }
    pub fn src(&self) -> &str { &self.src }
    pub fn alt_text(&self) -> Option<&str> { self.alt.as_deref() }
}

pub type NoHtmlImportImage = fn(&str, Option<&str>) -> Option<HtmlPill>;
pub type NoHtmlExportImage = fn(&str, &str) -> Option<HtmlImage>;

#[derive(Clone, Copy)]
pub struct HtmlOptions<I = NoHtmlImportImage, E = NoHtmlExportImage> {
    allow_color: bool,
    keep_pills: Option<bool>,
    import_image: Option<I>,
    export_image: Option<E>,
}

impl<I, E> std::fmt::Debug for HtmlOptions<I, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HtmlOptions")
            .field("allow_color", &self.allow_color)
            .field("keep_pills", &self.keep_pills)
            .field("has_import_image", &self.import_image.is_some())
            .field("has_export_image", &self.export_image.is_some())
            .finish()
    }
}

impl HtmlOptions {
    pub const fn new() -> Self {
        Self { allow_color: false, keep_pills: None, import_image: None, export_image: None }
    }
}

impl Default for HtmlOptions {
    fn default() -> Self { Self::new() }
}

impl<I, E> HtmlOptions<I, E> {
    pub const fn allow_color(mut self, on: bool) -> Self { self.allow_color = on; self }
    pub const fn keep_pills(mut self, on: bool) -> Self { self.keep_pills = Some(on); self }
    pub fn import_images<F>(self, f: F) -> HtmlOptions<F, E>
    where F: FnMut(&str, Option<&str>) -> Option<HtmlPill> {
        HtmlOptions { allow_color: self.allow_color, keep_pills: self.keep_pills, import_image: Some(f), export_image: self.export_image }
    }
    pub fn export_images<G>(self, f: G) -> HtmlOptions<I, G>
    where G: FnMut(&str, &str) -> Option<HtmlImage> {
        HtmlOptions { allow_color: self.allow_color, keep_pills: self.keep_pills, import_image: self.import_image, export_image: Some(f) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ime {
    Preedit(String, Option<(usize, usize)>, Vec<Clause>),
    Commit(String),
    Select(Range<usize>),
    Enabled,
    Disabled,
}

impl Drop for Ime {
    fn drop(&mut self) {
        match self {
            Self::Preedit(text, ..) | Self::Commit(text) => rune_core::wipe(text),
            Self::Select(_) | Self::Enabled | Self::Disabled => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Clause { range: Range<usize>, target: bool }

impl Clause {
    pub fn new(range: Range<usize>) -> Clause { Clause { range, target: false } }
    pub fn target(mut self) -> Clause { self.target = true; self }
    pub fn range(&self) -> Range<usize> { self.range.clone() }
    pub fn is_target(&self) -> bool { self.target }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImeText {
    pub text: String,
    pub start: usize,
    pub selection: Range<usize>,
}

impl ImeText {
    pub fn word_at(&self, at: usize) -> Range<usize> { at..at }
}

#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    Bold, Italic, Underline, Strike, Code,
    Link(String), Pill(String), Color(String),
}

impl Mark {
    pub fn same_kind(&self, other: &Mark) -> bool {
        matches!(
            (self, other),
            (Self::Bold, Self::Bold) | (Self::Italic, Self::Italic)
                | (Self::Underline, Self::Underline) | (Self::Strike, Self::Strike)
                | (Self::Code, Self::Code) | (Self::Link(_), Self::Link(_))
                | (Self::Pill(_), Self::Pill(_)) | (Self::Color(_), Self::Color(_))
        )
    }
    pub fn link_url(&self) -> Option<&str> { match self { Self::Link(u) => Some(u), _ => None } }
    pub fn pill_id(&self) -> Option<&str> { match self { Self::Pill(id) => Some(id), _ => None } }
    pub fn color_hex(&self) -> Option<&str> { match self { Self::Color(h) => Some(h), _ => None } }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MarkRange { pub start: usize, pub end: usize, pub mark: Mark }

impl MarkRange {
    pub fn new(range: Range<usize>, mark: Mark) -> Self {
        Self { start: range.start, end: range.end, mark }
    }
    pub fn range(&self) -> Range<usize> { self.start..self.end }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParagraphInfo {
    pub index: usize,
    pub range: Range<usize>,
    pub block: Block,
    pub soft_break: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RichStyle {
    pub code_fg: Option<Color>,
    pub code_bg: Color,
    pub code_block_bg: Color,
    pub link: Color,
    pub quote_bar: Color,
    pub marker: Option<Color>,
}

impl Default for RichStyle {
    fn default() -> Self {
        Self {
            code_fg: None,
            code_bg: oklcha(0.55, 0.02, 260.0, 0.16),
            code_block_bg: oklcha(0.5, 0.02, 260.0, 0.12),
            link: oklch(0.68, 0.16, 250.0),
            quote_bar: oklcha(0.6, 0.04, 255.0, 0.45),
            marker: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodeBlockStyle {
    layout: rune_text_types::CodeBlockLayout,
    line_number_color: Option<Color>,
    gutter_divider: Option<Color>,
}

const fn nonneg_pt(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

impl CodeBlockStyle {
    pub const DEFAULT: Self = Self {
        layout: rune_text_types::CodeBlockLayout::DEFAULT,
        line_number_color: None,
        gutter_divider: None,
    };
    pub const fn new() -> Self { Self::DEFAULT }
    pub const fn line_numbers(mut self, on: bool) -> Self { self.layout.line_numbers = on; self }
    pub const fn padding(mut self, pad_x: f32, pad_y: f32) -> Self {
        self.layout.pad_x = Some(nonneg_pt(pad_x));
        self.layout.pad_y = Some(nonneg_pt(pad_y));
        self
    }
    pub const fn spacing(mut self, margin_y: f32) -> Self {
        self.layout.margin_y = nonneg_pt(margin_y);
        self
    }
    pub const fn line_number_color(mut self, color: Color) -> Self {
        self.line_number_color = Some(color);
        self
    }
    pub const fn gutter_divider(mut self, color: Color) -> Self {
        self.gutter_divider = Some(color);
        self
    }
    pub const fn has_line_numbers(self) -> bool { self.layout.line_numbers }
    pub const fn pad_x(self) -> Option<f32> { self.layout.pad_x }
    pub const fn pad_y(self) -> Option<f32> { self.layout.pad_y }
    pub const fn spacing_y(self) -> f32 { self.layout.margin_y }
    pub const fn line_number_color_value(self) -> Option<Color> { self.line_number_color }
    pub const fn gutter_divider_value(self) -> Option<Color> { self.gutter_divider }
    #[doc(hidden)]
    pub const fn layout(self) -> rune_text_types::CodeBlockLayout { self.layout }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Caret { pub anchor: usize, pub focus: usize }

impl Caret {
    pub const fn caret(at: usize) -> Self { Self { anchor: at, focus: at } }
    pub const fn selection(anchor: usize, focus: usize) -> Self { Self { anchor, focus } }
    pub const fn range(self) -> (usize, usize) {
        if self.anchor <= self.focus { (self.anchor, self.focus) } else { (self.focus, self.anchor) }
    }
    pub const fn is_empty(self) -> bool { self.anchor == self.focus }
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub enum CaretStamp { Single(usize, usize, Affinity), Multi(Vec<Caret>, Affinity, u64) }

impl CaretStamp {
    pub fn same_carets(&self, other: &Self) -> bool { self == other }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedCaret { anchor: usize, focus: usize }

impl SavedCaret {
    pub const fn anchor(&self) -> usize { self.anchor }
    pub const fn focus(&self) -> usize { self.focus }
    pub const fn as_caret(&self) -> Caret { Caret::selection(self.anchor, self.focus) }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastEdit {
    pub prev_rev: u64,
    pub new_rev: u64,
    pub prev_hash: u64,
    pub new_hash: u64,
    pub at: u32,
    pub removed: u32,
    pub inserted: u32,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Masking { Plain, Shown, Hidden { multiline: bool } }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QuoteStyle {
    pub double_open: String,
    pub double_close: String,
    pub single_open: String,
    pub single_close: String,
}

impl Default for QuoteStyle {
    fn default() -> Self { Self::english() }
}

impl QuoteStyle {
    pub fn english() -> Self {
        Self {
            double_open: "\u{201C}".into(),
            double_close: "\u{201D}".into(),
            single_open: "\u{2018}".into(),
            single_close: "\u{2019}".into(),
        }
    }
    pub fn from_quad([double_open, double_close, single_open, single_close]: [String; 4]) -> Self {
        let fb = Self::english();
        Self {
            double_open: if double_open.is_empty() { fb.double_open } else { double_open },
            double_close: if double_close.is_empty() { fb.double_close } else { double_close },
            single_open: if single_open.is_empty() { fb.single_open } else { single_open },
            single_close: if single_close.is_empty() { fb.single_close } else { single_close },
        }
    }
    pub fn double_quote(&self, opening: bool) -> &str {
        if opening { &self.double_open } else { &self.double_close }
    }
    pub fn single_quote(&self, opening: bool) -> &str {
        if opening { &self.single_open } else { &self.single_close }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextSubstitutions {
    pub smart_quotes: bool,
    pub smart_dashes: bool,
    pub text_replacement: bool,
    pub smart_period: bool,
}

impl TextSubstitutions {
    pub const NONE: Self = Self { smart_quotes: false, smart_dashes: false, text_replacement: false, smart_period: false };
    pub const PROSE: Self = Self { smart_quotes: true, smart_dashes: true, text_replacement: true, smart_period: true };
    pub const ALL: Self = Self::PROSE;
    pub const fn any(self) -> bool { self.smart_quotes || self.smart_dashes || self.text_replacement || self.smart_period }
    pub const fn with_smart_quotes(mut self, on: bool) -> Self { self.smart_quotes = on; self }
    pub const fn with_smart_dashes(mut self, on: bool) -> Self { self.smart_dashes = on; self }
    pub const fn with_text_replacement(mut self, on: bool) -> Self { self.text_replacement = on; self }
    pub const fn with_smart_period(mut self, on: bool) -> Self { self.smart_period = on; self }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextReplacement { pub replace: String, pub with: String }

impl TextReplacement {
    pub fn new(replace: impl Into<String>, with: impl Into<String>) -> Self {
        Self { replace: replace.into(), with: with.into() }
    }
}

impl From<(String, String)> for TextReplacement {
    fn from((replace, with): (String, String)) -> Self { Self { replace, with } }
}

impl From<(&str, &str)> for TextReplacement {
    fn from((replace, with): (&str, &str)) -> Self { Self::new(replace, with) }
}
