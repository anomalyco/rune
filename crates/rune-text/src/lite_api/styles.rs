//! Span style overrides, styled text decorations, links, inline boxes, and span boxes.

use std::fmt;
use std::ops::Range;

use rune_core::color::Color;
use rune_core::tok::Family;

use super::deco::SPAN_RADIUS;
use super::locales::Language;

#[doc(hidden)]
pub const INLINE_BOX: u64 = 1 << 60;
const DEFAULT_SPAN_BOX_PAD_Y: f32 = 1.0;

#[inline]
const fn nonneg_pt(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FinitePt(u32);

impl FinitePt {
    fn new(v: f32) -> Option<Self> {
        if !v.is_finite() {
            return None;
        }
        let canonical = if v == 0.0 { 0.0 } else { v };
        Some(Self(canonical.to_bits()))
    }
    fn get(self) -> f32 { f32::from_bits(self.0) }
}

impl fmt::Debug for FinitePt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { self.get().fmt(f) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LineHeightMode {
    #[default]
    Relative,
    Absolute,
    FontMetrics,
    TopAligned,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SpanFamily {
    Sans,
    Mono,
    SystemMono,
    Named(String),
}

impl SpanFamily {
    pub fn named(family: impl Into<String>) -> Self { Self::Named(family.into()) }
}

impl From<Family> for SpanFamily {
    fn from(family: Family) -> Self {
        match family {
            Family::Sans => Self::Sans,
            Family::Mono => Self::Mono,
            Family::SystemMono => Self::SystemMono,
            Family::Named(name) => Self::Named(name.to_owned()),
        }
    }
}
impl From<&str> for SpanFamily {
    fn from(s: &str) -> Self { Self::Named(s.to_owned()) }
}
impl From<String> for SpanFamily {
    fn from(s: String) -> Self { Self::Named(s) }
}
impl From<&String> for SpanFamily {
    fn from(s: &String) -> Self { Self::Named(s.clone()) }
}

#[doc(hidden)]
pub fn push_feature(list: &mut Vec<([u8; 4], u16)>, tag: [u8; 4], value: u16) {
    if let Some(slot) = list.iter_mut().find(|(t, _)| *t == tag) {
        slot.1 = value;
    } else {
        list.push((tag, value));
    }
}

#[doc(hidden)]
pub fn parse_css_features(css: &str) -> Vec<([u8; 4], u16)> {
    let mut out = Vec::new();
    for part in css.split(',') {
        let mut tokens = part.split_whitespace();
        let Some(raw_tag) = tokens.next() else { continue };
        let tag_str = raw_tag.trim_matches(|c| c == '"' || c == '\'');
        let bytes = tag_str.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(u8::is_ascii_graphic) {
            continue;
        }
        let val = match tokens.next() {
            None | Some("on") => 1,
            Some("off") => 0,
            Some(num) => match num.parse::<u16>() {
                Ok(v) => v,
                Err(_) => continue,
            },
        };
        push_feature(&mut out, [bytes[0], bytes[1], bytes[2], bytes[3]], val);
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SpanStyle {
    start: u32,
    end: u32,
    family: Option<SpanFamily>,
    features: Vec<([u8; 4], u16)>,
    baseline_offset: Option<FinitePt>,
    expand_line_height: Option<bool>,
    line_height_mode: Option<LineHeightMode>,
    letter_spacing: Option<FinitePt>,
    lang: Option<Language>,
}

impl SpanStyle {
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start: start.min(u32::MAX as usize) as u32,
            end: end.min(u32::MAX as usize) as u32,
            ..Self::default()
        }
    }
    pub fn family(mut self, family: impl Into<SpanFamily>) -> Self { self.family = Some(family.into()); self }
    pub fn font_family(self, family: impl Into<SpanFamily>) -> Self { self.family(family) }
    pub fn feature(mut self, tag: [u8; 4], value: u16) -> Self { push_feature(&mut self.features, tag, value); self }
    pub fn features(mut self, features: impl IntoIterator<Item = ([u8; 4], u16)>) -> Self {
        for (t, v) in features { push_feature(&mut self.features, t, v); }
        self
    }
    pub fn font_features(self, features: impl IntoIterator<Item = ([u8; 4], u16)>) -> Self { self.features(features) }
    pub fn features_css(self, css: &str) -> Self { self.features(parse_css_features(css)) }
    pub fn baseline_offset(mut self, points: f32) -> Self { self.baseline_offset = FinitePt::new(points); self }
    pub fn expand_line_height(mut self, expand: bool) -> Self { self.expand_line_height = Some(expand); self }
    pub fn line_height_mode(mut self, mode: LineHeightMode) -> Self { self.line_height_mode = Some(mode); self }
    pub fn letter_spacing(mut self, points: f32) -> Self { self.letter_spacing = FinitePt::new(points); self }
    pub fn lang(mut self, tag: impl AsRef<str>) -> Self {
        let trimmed = tag.as_ref().trim();
        if !trimmed.is_empty()
            && let Ok(lang) = Language::parse(trimmed)
        {
            self.lang = Some(lang);
        }
        self
    }
    pub const fn start(&self) -> u32 { self.start }
    pub const fn end(&self) -> u32 { self.end }
    pub const fn range(&self) -> Range<usize> { self.start as usize..self.end as usize }
    pub fn span_family(&self) -> Option<&SpanFamily> { self.family.as_ref() }
    pub fn span_features(&self) -> &[([u8; 4], u16)] { &self.features }
    pub fn span_baseline_offset(&self) -> Option<f32> { self.baseline_offset.map(FinitePt::get) }
    pub fn expands_line_height(&self) -> bool { self.expand_line_height.unwrap_or(false) }
    pub const fn span_expand_line_height(&self) -> Option<bool> { self.expand_line_height }
    pub const fn span_line_height_mode(&self) -> Option<LineHeightMode> { self.line_height_mode }
    pub fn span_letter_spacing(&self) -> Option<f32> { self.letter_spacing.map(FinitePt::get) }
    pub const fn span_lang(&self) -> Option<Language> { self.lang }
    pub fn has_effect(&self) -> bool {
        self.start < self.end
            && (self.family.is_some()
                || !self.features.is_empty()
                || self.baseline_offset.is_some()
                || self.expand_line_height.is_some()
                || self.line_height_mode.is_some()
                || self.letter_spacing.is_some()
                || self.lang.is_some())
    }
    pub fn with_range(&self, start: u32, end: u32) -> Self {
        let mut copy = self.clone();
        copy.start = start;
        copy.end = end;
        copy
    }
    pub fn for_text_input(&self) -> Option<Self> {
        let out = Self {
            start: self.start,
            end: self.end,
            family: self.family.clone(),
            features: self.features.clone(),
            baseline_offset: None,
            expand_line_height: None,
            line_height_mode: None,
            letter_spacing: self.letter_spacing,
            lang: self.lang,
        };
        out.has_effect().then_some(out)
    }
    pub fn heap_bytes(&self) -> usize {
        let fam = match &self.family { Some(SpanFamily::Named(s)) => s.capacity(), _ => 0 };
        fam + self.features.capacity() * std::mem::size_of::<([u8; 4], u16)>()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DecorationLine {
    #[default]
    Underline,
    Strikethrough,
    Overline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DecorationStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct TextDecoration {
    #[doc(hidden)]
    pub start: u32,
    #[doc(hidden)]
    pub end: u32,
    line: DecorationLine,
    style: DecorationStyle,
    color: Option<Color>,
    thickness: Option<FinitePt>,
    offset: Option<FinitePt>,
}

impl TextDecoration {
    pub fn new(range: Range<usize>, line: DecorationLine) -> Self {
        Self {
            start: range.start.min(u32::MAX as usize) as u32,
            end: range.end.min(u32::MAX as usize) as u32,
            line,
            style: DecorationStyle::Solid,
            color: None,
            thickness: None,
            offset: None,
        }
    }
    pub fn underline(range: Range<usize>) -> Self { Self::new(range, DecorationLine::Underline) }
    pub fn overline(range: Range<usize>) -> Self { Self::new(range, DecorationLine::Overline) }
    pub fn strikethrough(range: Range<usize>) -> Self { Self::new(range, DecorationLine::Strikethrough) }
    pub fn line(mut self, line: DecorationLine) -> Self { self.line = line; self }
    pub fn style(mut self, style: DecorationStyle) -> Self { self.style = style; self }
    pub fn solid(self) -> Self { self.style(DecorationStyle::Solid) }
    pub fn double(self) -> Self { self.style(DecorationStyle::Double) }
    pub fn dotted(self) -> Self { self.style(DecorationStyle::Dotted) }
    pub fn dashed(self) -> Self { self.style(DecorationStyle::Dashed) }
    pub fn wavy(self) -> Self { self.style(DecorationStyle::Wavy) }
    pub fn color(mut self, color: Color) -> Self { self.color = Some(color); self }
    pub fn thickness(mut self, pt: f32) -> Self { self.thickness = FinitePt::new(pt); self }
    pub fn offset(mut self, pt: f32) -> Self { self.offset = FinitePt::new(pt); self }
    pub fn range(&self) -> Range<usize> { self.start as usize..self.end as usize }
    pub fn with_range(mut self, range: Range<usize>) -> Self {
        self.start = range.start.min(u32::MAX as usize) as u32;
        self.end = range.end.min(u32::MAX as usize) as u32;
        self
    }
    pub fn decoration_line(&self) -> DecorationLine { self.line }
    pub fn decoration_style(&self) -> DecorationStyle { self.style }
    pub fn decoration_color(&self) -> Option<Color> { self.color }
    pub fn decoration_thickness(&self) -> Option<f32> { self.thickness.map(FinitePt::get) }
    pub fn decoration_offset(&self) -> Option<f32> { self.offset.map(FinitePt::get) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LinkPaint {
    #[doc(hidden)]
    pub color: Option<Color>,
    #[doc(hidden)]
    pub bg: Option<Color>,
    #[doc(hidden)]
    pub ring: Option<(Color, f32)>,
    #[doc(hidden)]
    pub underline: Option<Color>,
}

impl LinkPaint {
    pub fn new() -> Self { Self::default() }
    pub fn color(mut self, c: Color) -> Self { self.color = Some(c); self }
    pub fn bg(mut self, c: Color) -> Self { self.bg = Some(c); self }
    pub fn ring(mut self, c: Color, width: f32) -> Self { self.ring = Some((c, width)); self }
    pub fn underline(mut self, c: Color) -> Self { self.underline = Some(c); self }
    pub fn is_empty(&self) -> bool {
        self.color.is_none() && self.bg.is_none() && self.ring.is_none() && self.underline.is_none()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    #[doc(hidden)]
    pub start: u32,
    #[doc(hidden)]
    pub end: u32,
    #[doc(hidden)]
    pub id: String,
    #[doc(hidden)]
    pub href: Option<String>,
    #[doc(hidden)]
    pub role: &'static str,
    #[doc(hidden)]
    pub label: Option<String>,
    #[doc(hidden)]
    pub hover: LinkPaint,
    #[doc(hidden)]
    pub pressed: Option<LinkPaint>,
    #[doc(hidden)]
    pub focused: Option<LinkPaint>,
    #[doc(hidden)]
    pub help: Option<String>,
}

impl Link {
    pub fn new(range: Range<usize>, id: impl Into<String>) -> Self {
        Self {
            start: range.start.min(u32::MAX as usize) as u32,
            end: range.end.min(u32::MAX as usize) as u32,
            id: id.into(),
            href: None,
            role: "link",
            label: None,
            hover: LinkPaint::default(),
            pressed: None,
            focused: None,
            help: None,
        }
    }
    pub fn href(mut self, url: impl Into<String>) -> Self { self.href = Some(url.into()); self }
    pub fn role(mut self, role: &'static str) -> Self { self.role = role; self }
    pub fn label(mut self, label: impl Into<String>) -> Self { self.label = Some(label.into()); self }
    pub fn hover(mut self, paint: LinkPaint) -> Self { self.hover = paint; self }
    pub fn pressed(mut self, paint: LinkPaint) -> Self { self.pressed = Some(paint); self }
    pub fn focused(mut self, paint: LinkPaint) -> Self { self.focused = Some(paint); self }
    pub fn help(mut self, text: impl Into<String>) -> Self { self.help = Some(text.into()); self }
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InlineAlign {
    #[default]
    Baseline,
    TextCenter,
    Middle,
    TextTop,
    TextBottom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineBox {
    width: f32,
    height: f32,
    align: InlineAlign,
    baseline: Option<f32>,
    keep_with_prev: bool,
    keep_with_next: bool,
}

const _: () = assert!(std::mem::size_of::<InlineBox>() == 20);

impl InlineBox {
    pub const fn new(width: f32, height: f32) -> Self {
        Self {
            width: nonneg_pt(width),
            height: nonneg_pt(height),
            align: InlineAlign::Baseline,
            baseline: None,
            keep_with_prev: false,
            keep_with_next: false,
        }
    }
    pub const fn align(mut self, align: InlineAlign) -> Self { self.align = align; self }
    pub const fn baseline(mut self, points: f32) -> Self {
        self.baseline = if points.is_finite() { Some(points) } else { None };
        self
    }
    pub const fn keep_with_next(mut self, keep: bool) -> Self { self.keep_with_next = keep; self }
    pub const fn keep_with_prev(mut self, keep: bool) -> Self { self.keep_with_prev = keep; self }
    pub const fn width(&self) -> f32 { self.width }
    pub const fn height(&self) -> f32 { self.height }
    pub const fn alignment(&self) -> InlineAlign { self.align }
    pub const fn baseline_offset(&self) -> Option<f32> { self.baseline }
    pub const fn keeps_with_prev(&self) -> bool { self.keep_with_prev }
    pub const fn keeps_with_next(&self) -> bool { self.keep_with_next }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineBoxRun {
    pub at: u32,
    pub slot: InlineBox,
    pub child: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineWidgetHeight {
    Fixed(f32),
    Auto,
}

impl From<f32> for LineWidgetHeight {
    fn from(h: f32) -> Self { Self::Fixed(h) }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineWidgetRun {
    pub at: u32,
    pub height: f32,
    pub child: u32,
    pub auto: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpanBox {
    bg: Option<Color>,
    pad_left: f32,
    pad_right: f32,
    pad_top: f32,
    pad_bottom: f32,
    corners: [f32; 4],
    border: Option<(Color, f32)>,
    open_start: bool,
    open_end: bool,
}

impl Default for SpanBox {
    fn default() -> Self { Self::new() }
}

impl SpanBox {
    pub const fn new() -> Self {
        Self {
            bg: None,
            pad_left: 0.0,
            pad_right: 0.0,
            pad_top: DEFAULT_SPAN_BOX_PAD_Y,
            pad_bottom: DEFAULT_SPAN_BOX_PAD_Y,
            corners: [SPAN_RADIUS; 4],
            border: None,
            open_start: false,
            open_end: false,
        }
    }
    pub const fn bg(mut self, color: Color) -> Self { self.bg = Some(color); self }
    pub const fn pad(mut self, pad: f32) -> Self { let p = nonneg_pt(pad); self.pad_left = p; self.pad_right = p; self }
    pub const fn pad_x(mut self, left: f32, right: f32) -> Self { self.pad_left = nonneg_pt(left); self.pad_right = nonneg_pt(right); self }
    pub const fn pad_y(mut self, top: f32, bottom: f32) -> Self { self.pad_top = nonneg_pt(top); self.pad_bottom = nonneg_pt(bottom); self }
    pub const fn vpad(self, pad: f32) -> Self { self.pad_y(pad, pad) }
    pub const fn radius(mut self, radius: f32) -> Self { let r = nonneg_pt(radius); self.corners = [r; 4]; self }
    pub const fn corners(mut self, corners: [f32; 4]) -> Self {
        self.corners = [nonneg_pt(corners[0]), nonneg_pt(corners[1]), nonneg_pt(corners[2]), nonneg_pt(corners[3])];
        self
    }
    pub const fn border(mut self, color: Color, width: f32) -> Self {
        self.border = if width.is_finite() && width > 0.0 { Some((color, width)) } else { None };
        self
    }
    pub const fn bg_color(&self) -> Option<Color> { self.bg }
    pub const fn pad_left(&self) -> f32 { self.pad_left }
    pub const fn pad_right(&self) -> f32 { self.pad_right }
    pub const fn pad_top(&self) -> f32 { self.pad_top }
    pub const fn pad_bottom(&self) -> f32 { self.pad_bottom }
    pub const fn corner_radii(&self) -> [f32; 4] { self.corners }
    pub const fn border_ring(&self) -> Option<(Color, f32)> { self.border }
    pub const fn with_open_edges(mut self, start: bool, end: bool) -> Self { self.open_start = start; self.open_end = end; self }
    pub const fn is_open_start(&self) -> bool { self.open_start }
    pub const fn is_open_end(&self) -> bool { self.open_end }
    pub const fn has_padding(&self) -> bool { self.pad_left > 0.0 || self.pad_right > 0.0 }
    pub const fn is_painted(&self) -> bool { self.bg.is_some() || self.border.is_some() }
    pub const fn has_effect(&self) -> bool { self.has_padding() || self.is_painted() }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpanBoxRun {
    pub start: u32,
    pub end: u32,
    pub style: SpanBox,
}
