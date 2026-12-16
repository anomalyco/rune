//! Layout cache key hashing, indent/line-layout types, line-metric helpers, and text-case mapping.

use std::hash::{Hash, Hasher};
use std::num::NonZeroU8;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_core::tok::TextStyle;

use super::block::Block;
use super::engine::{Alignment, BaseDirection, BrokenParagraph};
use super::fonts::FamilyFeatureMap;
use super::locales::Language;
use super::span::{CertifiedSpans, PillChip, Span};
use super::styles::{InlineBoxRun, LineHeightMode, LineWidgetRun, SpanBoxRun, SpanStyle};

#[inline]
fn f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

#[inline]
fn mix(key: u64, val: impl Hash) -> u64 {
    let mut h = rune_core::FxHasher::default();
    key.hash(&mut h);
    val.hash(&mut h);
    h.finish()
}

pub fn text_hash(text: &str, spans: &[Span], style: TextStyle, scale: f32, width: Option<f32>) -> u64 {
    let mut h = rune_core::FxHasher::default();
    text.hash(&mut h);
    spans.len().hash(&mut h);
    style.hash(&mut h);
    f32_bits(scale).hash(&mut h);
    width.map(f32_bits).hash(&mut h);
    h.finish()
}

pub fn text_hash_certified(
    text: &str,
    spans: &CertifiedSpans,
    style: TextStyle,
    scale: f32,
    width: Option<f32>,
) -> u64 {
    text_hash(text, spans.as_slice(), style, scale, width)
}

#[doc(hidden)]
pub fn shape_key(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip],
) -> u64 {
    mix(text_hash(text, spans, style, scale, None), (wrap_anywhere, pills.len()))
}

#[doc(hidden)]
pub fn shape_key_certified(
    text: &str,
    spans: &CertifiedSpans,
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip],
) -> u64 {
    shape_key(text, spans.as_slice(), style, scale, wrap_anywhere, pills)
}

#[doc(hidden)]
pub fn mix_span_boxes(key: u64, span_boxes: &[SpanBoxRun]) -> u64 { mix(key, span_boxes.len()) }
#[doc(hidden)]
pub fn mix_span_styles(key: u64, span_styles: &[SpanStyle]) -> u64 { mix(key, span_styles) }
#[doc(hidden)]
pub fn mix_element_features(key: u64, features: &[([u8; 4], u16)]) -> u64 { mix(key, features) }
#[doc(hidden)]
pub fn mix_family_features(key: u64, features: &FamilyFeatureMap) -> u64 { mix(key, features) }
#[doc(hidden)]
pub fn mix_mono_tab_columns(key: u64, tab_columns: NonZeroU8) -> u64 { mix(key, tab_columns) }
#[doc(hidden)]
pub fn mix_line_height_mode(key: u64, mode: LineHeightMode) -> u64 { mix(key, mode) }
#[doc(hidden)]
pub fn mix_language(key: u64, language: Option<Language>) -> u64 {
    let Some(lang) = language else {
        return key;
    };
    let mut h = rune_core::FxHasher::default();
    (key, 0x6c61_6e67_7561_6765u64, lang).hash(&mut h);
    h.finish()
}
#[doc(hidden)]
pub fn mix_no_wrap_ranges(key: u64, no_wrap_ranges: &[(u32, u32)]) -> u64 { mix(key, no_wrap_ranges) }
#[doc(hidden)]
pub fn mix_inline_boxes(key: u64, inline_boxes: &[InlineBoxRun]) -> u64 { mix(key, inline_boxes.len()) }
#[doc(hidden)]
pub fn mix_line_widgets(key: u64, line_widgets: &[LineWidgetRun]) -> u64 { mix(key, line_widgets.len()) }
#[doc(hidden)]
pub fn directed(key: u64, base: BaseDirection) -> u64 { mix(key, base) }
#[doc(hidden)]
pub fn byte_ordered(key: u64, byte_order: bool) -> u64 { mix(key, byte_order) }
#[doc(hidden)]
pub fn mix_line_layouts(key: u64, layouts: &[LineLayout]) -> u64 {
    let mut k = mix(key, layouts.len());
    for l in layouts { k = mix(k, l.hash_bits()); }
    k
}
#[doc(hidden)]
pub fn elide_key(
    shape: u64,
    mode: u8,
    param: usize,
    max_width: f32,
    align: Alignment,
    blocks: Option<&[Block]>,
) -> u64 {
    mix(shape, (mode, param, f32_bits(max_width), align, blocks))
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum HangingIndent {
    #[default]
    None,
    Points(f32),
    Chars(u32),
}

impl HangingIndent {
    pub fn points(points: f32) -> Option<Self> {
        (points.is_finite() && points >= 0.0).then_some(Self::Points(points))
    }
    pub fn chars(chars: usize) -> Self { Self::Chars(chars.min(u32::MAX as usize) as u32) }
    pub const fn is_none(self) -> bool { matches!(self, Self::None) }
    pub fn hash_bits(self) -> (u8, u32) {
        match self {
            Self::None => (0, 0),
            Self::Points(p) => (1, f32_bits(p)),
            Self::Chars(c) => (2, c),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LineLayout {
    pub first_line_x: f32,
    pub wrap_x: f32,
    pub nowrap: bool,
}

impl LineLayout {
    pub fn normalized(self) -> Self {
        Self {
            first_line_x: if self.first_line_x.is_finite() { self.first_line_x } else { 0.0 },
            wrap_x: if self.wrap_x.is_finite() { self.wrap_x } else { 0.0 },
            nowrap: self.nowrap,
        }
    }
    pub fn is_default(self) -> bool { self.first_line_x == 0.0 && self.wrap_x == 0.0 && !self.nowrap }
    pub fn has_negative_offset(self) -> bool { self.first_line_x < 0.0 || self.wrap_x < 0.0 }
    pub fn hash_bits(self) -> (u32, u32, bool) {
        (f32_bits(self.first_line_x), f32_bits(self.wrap_x), self.nowrap)
    }
}

#[doc(hidden)]
pub fn trim_line_layouts(layouts: &[LineLayout]) -> &[LineLayout] {
    let mut end = layouts.len();
    while end > 0 && layouts[end - 1].is_default() {
        end -= 1;
    }
    &layouts[..end]
}

#[inline]
pub fn text_width(px: f32) -> f32 {
    if px.is_finite() { px.ceil().max(0.0) } else { 0.0 }
}

pub fn layout_height(l: &BrokenParagraph, style: TextStyle, scale: f32) -> f32 {
    layout_height_with_mode(l, style, scale, LineHeightMode::Relative)
}

pub fn layout_height_with_mode(l: &BrokenParagraph, style: TextStyle, scale: f32, _mode: LineHeightMode) -> f32 {
    if l.height > 0.0 { l.height } else { (style.line_px() * scale).max(0.0) }
}

#[doc(hidden)]
pub fn spec_height(l: &BrokenParagraph, style: TextStyle, scale: f32, exact: bool) -> f32 {
    spec_height_with_mode(l, style, scale, exact, LineHeightMode::Relative)
}

#[doc(hidden)]
pub fn spec_height_with_mode(
    l: &BrokenParagraph,
    style: TextStyle,
    scale: f32,
    exact: bool,
    mode: LineHeightMode,
) -> f32 {
    let h = layout_height_with_mode(l, style, scale, mode);
    if exact { h } else { h.ceil() }
}

pub fn last_line_fill(l: &BrokenParagraph, width: f32) -> f32 {
    if width <= 0.0 || !width.is_finite() {
        return 0.0;
    }
    l.lines.last().map_or(0.0, |line| (line.advance / width).clamp(0.0, 1.0))
}

#[doc(hidden)]
pub fn stream_height_lag(_l: &BrokenParagraph, _width: f32, _scale: f32) -> f32 { 0.0 }

static PRETTY_WRAP: AtomicBool = AtomicBool::new(false);

#[doc(hidden)]
pub fn set_pretty_wrap(on: bool) { PRETTY_WRAP.store(on, Ordering::Relaxed); }

#[doc(hidden)]
pub fn pretty_wrap() -> bool { PRETTY_WRAP.load(Ordering::Relaxed) }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextCase {
    Uppercase,
    Lowercase,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Source {
    pub text: String,
    has_concealed: bool,
}

impl Source {
    pub fn new(case: TextCase, text: String) -> (String, Source) {
        let shown = match case {
            TextCase::Uppercase => text.to_uppercase(),
            TextCase::Lowercase => text.to_lowercase(),
        };
        (shown, Source { text, has_concealed: false })
    }

    pub fn project(
        text: String,
        default_case: Option<TextCase>,
        _case_ranges: &[(u32, u32, TextCase)],
        concealed: &[(u32, u32)],
        _replacements: &[(u32, u32, String)],
    ) -> (String, Source) {
        let shown = match default_case {
            Some(TextCase::Uppercase) => text.to_uppercase(),
            Some(TextCase::Lowercase) => text.to_lowercase(),
            None => text.clone(),
        };
        (shown, Source { text, has_concealed: !concealed.is_empty() })
    }

    pub fn canonicalize_concealed(
        text: &str,
        ranges: impl IntoIterator<Item = Range<usize>>,
    ) -> Vec<(u32, u32)> {
        let len = text.len();
        ranges
            .into_iter()
            .filter_map(|r| {
                let s = r.start.min(len);
                let e = r.end.min(len);
                (s < e).then_some((s as u32, e as u32))
            })
            .collect()
    }

    pub fn canonicalize_replacements<S: Into<String>>(
        text: &str,
        replacements: impl IntoIterator<Item = (Range<usize>, S)>,
    ) -> Vec<(u32, u32, String)> {
        let len = text.len();
        replacements
            .into_iter()
            .filter_map(|(r, s)| {
                let st = r.start.min(len);
                let en = r.end.min(len);
                (st <= en).then_some((st as u32, en as u32, s.into()))
            })
            .collect()
    }

    pub fn sort_dedup_replacements(reps: &mut Vec<(u32, u32, String)>) {
        rune_core::sort::sort_by_u64_key_stable(reps, |&(s, e, _)| (u64::from(s) << 32) | u64::from(e));
        reps.dedup_by_key(|(s, e, _)| (*s, *e));
    }

    pub const fn has_concealed(&self) -> bool { self.has_concealed }
    pub fn shown_len(&self) -> u32 { self.text.len().min(u32::MAX as usize) as u32 }
    pub fn shown(&self, b: u32, _up: bool) -> u32 { b.min(self.shown_len()) }
    pub fn source(&self, b: u32, _up: bool) -> u32 { b.min(self.shown_len()) }
    pub fn source_range(&self, start: u32, end: u32) -> Option<(u32, u32)> {
        Some((start.min(self.shown_len()), end.min(self.shown_len())))
    }
    pub fn inner_source_range(&self, start: u32, end: u32) -> Option<(u32, u32)> {
        self.source_range(start, end)
    }
}
