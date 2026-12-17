//! Rich text spans, compact `ColorSpan`, pill chips, highlights, and certified span proofs.

use std::ops::{Deref, Range};

use rune_core::Affinity;
use rune_core::color::Color;
use rune_motion::{AnimPlayback, AnimRate};

use super::icon::Icon;

const PILL_BOX: u64 = 1 << 62;
const PILL_BARE: u64 = 1 << 59;
const HIDDEN_SIZE: f32 = 1e-3;

#[inline]
const fn nonneg_pt(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ink(pub u32);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub weight: Option<f32>,
    pub mono: bool,
    pub size: Option<f32>,
    pub color: Option<Color>,
    pub bg: Option<Color>,
    pub bg_pad: f32,
    pub underline: Option<Color>,
    pub italic: bool,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start: start as u32, end: end as u32, ..Self::default() }
    }
    pub fn weight(mut self, weight: f32) -> Self { self.weight = Some(weight); self }
    pub fn bold(mut self) -> Self { self.weight = Some(600.0); self }
    pub fn italic(mut self) -> Self { self.italic = true; self }
    pub fn mono(mut self) -> Self { self.mono = true; self }
    pub fn size(mut self, size: f32) -> Self { self.size = Some(size); self }
    pub fn color(mut self, color: Color) -> Self { self.color = Some(color); self }
    pub fn bg(mut self, color: Color, pad: f32) -> Self { self.bg = Some(color); self.bg_pad = pad; self }
    pub fn underline(mut self, color: Color) -> Self { self.underline = Some(color); self }
    fn affects_layout(&self) -> bool {
        self.weight.is_some()
            || self.mono
            || self.size.is_some()
            || self.italic
            || self.bg.is_some()
            || self.underline.is_some()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorSpan {
    pub start: u32,
    pub end: u32,
    pub color: Color,
}

const _: () = assert!(std::mem::size_of::<ColorSpan>() == 24);

impl ColorSpan {
    #[inline]
    pub const fn new(start: u32, end: u32, color: Color) -> Self {
        Self { start, end, color }
    }

    #[inline]
    pub const fn to_span(self) -> Span {
        Span {
            start: self.start,
            end: self.end,
            weight: None,
            mono: false,
            size: None,
            color: Some(self.color),
            bg: None,
            bg_pad: 0.0,
            underline: None,
            italic: false,
        }
    }
}

impl From<ColorSpan> for Span {
    fn from(span: ColorSpan) -> Self { span.to_span() }
}

#[doc(hidden)]
pub fn flatten_color_spans(spans: &[ColorSpan]) -> Vec<ColorSpan> {
    spans.iter().copied().filter(|s| s.start < s.end).collect()
}

#[doc(hidden)]
pub fn flatten_spans(spans: &[Span]) -> Vec<Span> {
    spans.iter().filter(|s| s.start < s.end).cloned().collect()
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct PillChip {
    pub start: u32,
    pub end: u32,
    pub icon: Option<&'static Icon>,
    pub icon_anim_rate: Option<AnimRate>,
    pub icon_playback: Option<AnimPlayback>,
    pub image: Option<rune_image::pixels::Pixels>,
    pub bg: Option<Color>,
    pub fg: Option<Color>,
    pub ring: Option<(Color, f32)>,
    pub radius: Option<f32>,
    pub pad_x: Option<f32>,
    pub margin_x: Option<f32>,
    pub bare: Option<Box<BareIcon>>,
}

impl PillChip {
    pub fn has_image(&self) -> bool {
        self.image.is_some() || self.bare.as_ref().is_some_and(|b| b.image.is_some())
    }
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct BareIcon {
    pub size: f32,
    pub gap: f32,
    pub radius: f32,
    pub image: Option<rune_image::pixels::Pixels>,
    pub replace: Option<Replace>,
    pub label: Option<String>,
    pub help: Option<String>,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Replace {
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    pub rise: f32,
    pub bleed: f32,
}

#[doc(hidden)]
pub fn is_hidden_size(font_size: f32) -> bool {
    font_size <= HIDDEN_SIZE * 2.0
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PillMetrics {
    pub margin: f32,
    pub pad: f32,
    pub icon: f32,
    pub icon_gap: f32,
}

impl PillMetrics {
    pub fn new(size: f32) -> Self {
        Self {
            margin: (size * 0.12).max(1.5),
            pad: (size * 0.36).max(3.0),
            icon: (size * 0.95).round(),
            icon_gap: (size * 0.22).max(2.0),
        }
    }
    pub fn for_chip(&self, chip: &PillChip) -> Self {
        Self {
            margin: chip.margin_x.map_or(self.margin, nonneg_pt),
            pad: chip.pad_x.map_or(self.pad, nonneg_pt),
            ..*self
        }
    }
    pub fn lead(&self, icon: bool) -> f32 {
        self.margin + self.pad + if icon { self.icon + self.icon_gap } else { 0.0 }
    }
    pub fn trail(&self) -> f32 { self.pad + self.margin }
}

#[doc(hidden)]
pub const fn replaced_pill_index(id: u64) -> Option<usize> {
    if id & PILL_BOX != 0 && id & PILL_BARE == 0 && id & 1 == 0 {
        Some(((id & !(PILL_BOX | PILL_BARE)) >> 1) as usize)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextHighlight {
    #[doc(hidden)]
    pub start: u32,
    #[doc(hidden)]
    pub end: u32,
    #[doc(hidden)]
    pub authored_start: u32,
    #[doc(hidden)]
    pub authored_end: u32,
    #[doc(hidden)]
    pub bg: Color,
    #[doc(hidden)]
    pub fg: Option<Color>,
    #[doc(hidden)]
    pub ring: Option<(Color, f32)>,
    #[doc(hidden)]
    pub pad: f32,
    #[doc(hidden)]
    pub radius: f32,
    #[doc(hidden)]
    pub vpad: f32,
    #[doc(hidden)]
    pub key: Option<String>,
    #[doc(hidden)]
    pub caret_width: f32,
    #[doc(hidden)]
    pub caret_inset: f32,
    #[doc(hidden)]
    pub caret_upstream: bool,
}

impl TextHighlight {
    pub const DEFAULT_CARET_WIDTH: f32 = 2.0;
    pub const MIN_CARET_WIDTH: f32 = 0.5;
    pub const MAX_CARET_WIDTH: f32 = 64.0;
    pub const MAX_CARET_INSET: f32 = 1024.0;

    pub fn new(range: Range<usize>, bg: Color) -> Self {
        let start = range.start.min(u32::MAX as usize) as u32;
        let end = range.end.min(u32::MAX as usize) as u32;
        Self {
            start,
            end,
            authored_start: start,
            authored_end: end,
            bg,
            fg: None,
            ring: None,
            pad: 1.5,
            radius: 4.0,
            vpad: 1.0,
            key: None,
            caret_width: 0.0,
            caret_inset: 0.0,
            caret_upstream: false,
        }
    }
    pub fn caret(at: usize, color: Color) -> Self {
        let mut h = Self::new(at..at, color);
        h.pad = 0.0;
        h.radius = 0.0;
        h.vpad = 0.0;
        h.caret_width = Self::DEFAULT_CARET_WIDTH;
        h
    }
    pub fn is_caret(&self) -> bool { self.start == self.end && self.caret_width > 0.0 }
    pub fn caret_width(mut self, width: f32) -> Self {
        self.caret_width = if width.is_finite() {
            width.clamp(Self::MIN_CARET_WIDTH, Self::MAX_CARET_WIDTH)
        } else {
            Self::DEFAULT_CARET_WIDTH
        };
        self
    }
    pub fn caret_inset(mut self, inset: f32) -> Self {
        self.caret_inset = if inset.is_finite() && inset > 0.0 {
            inset.min(Self::MAX_CARET_INSET)
        } else {
            0.0
        };
        self
    }
    pub fn upstream(mut self) -> Self { self.caret_upstream = true; self }
    pub fn downstream(mut self) -> Self { self.caret_upstream = false; self }
    pub fn caret_affinity(&self) -> Affinity {
        if self.caret_upstream { Affinity::Upstream } else { Affinity::Downstream }
    }
    pub fn color(mut self, c: Color) -> Self { self.fg = Some(c); self }
    pub fn ring(mut self, c: Color, width: f32) -> Self {
        self.ring = (width > 0.0 && width.is_finite()).then_some((c, width));
        self
    }
    pub fn pad(mut self, pad: f32) -> Self { self.pad = pad; self }
    pub fn radius(mut self, radius: f32) -> Self { self.radius = nonneg_pt(radius); self }
    pub fn vpad(mut self, vpad: f32) -> Self { self.vpad = vpad.max(0.0); self }
    pub fn key(mut self, key: impl Into<String>) -> Self { self.key = Some(key.into()); self }
    pub fn range(&self) -> Range<usize> { self.start as usize..self.end as usize }
    pub fn authored_range(&self) -> Range<usize> { self.authored_start as usize..self.authored_end as usize }
    pub fn with_range(mut self, range: Range<usize>) -> Self {
        let start = range.start.min(u32::MAX as usize) as u32;
        let end = range.end.min(u32::MAX as usize) as u32;
        self.start = start;
        self.end = end;
        self.authored_start = start;
        self.authored_end = end;
        self
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpanProofStats {
    pub converted: u64,
    pub classified: u64,
    pub scanned: u64,
    pub allocated: u64,
}

#[doc(hidden)]
pub fn span_proof_stats() -> SpanProofStats { SpanProofStats::default() }
#[doc(hidden)]
pub fn reset_span_proof_stats() -> SpanProofStats { SpanProofStats::default() }
#[doc(hidden)]
pub fn record_spans_converted(_count: usize) {}

#[doc(hidden)]
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SpanProof(u8);

impl SpanProof {
    const PAINT_ONLY: u8 = 1 << 0;
    const SORTED_DISJOINT: u8 = 1 << 1;
    pub const UNCERTIFIED: Self = Self(0);
    pub const EMPTY: Self = Self(Self::PAINT_ONLY | Self::SORTED_DISJOINT);

    pub const fn is_paint_only(self) -> bool { self.0 & Self::PAINT_ONLY != 0 }
    pub const fn is_sorted_disjoint(self) -> bool { self.0 & Self::SORTED_DISJOINT != 0 }
    pub const fn is_paint_only_and_disjoint(self) -> bool { self.is_paint_only() && self.is_sorted_disjoint() }

    pub fn verify(spans: &[Span]) -> Self {
        let mut paint_only = true;
        let mut sorted = true;
        let mut prev_end = 0u32;
        for s in spans {
            if s.affects_layout() { paint_only = false; }
            if s.start > s.end || s.start < prev_end { sorted = false; }
            prev_end = s.end;
        }
        let mut bits = 0u8;
        if paint_only { bits |= Self::PAINT_ONLY; }
        if sorted { bits |= Self::SORTED_DISJOINT; }
        Self(bits)
    }

    pub fn verify_color_spans(spans: &[ColorSpan]) -> Self {
        let mut sorted = true;
        let mut prev_end = 0u32;
        for s in spans {
            if s.start > s.end || s.start < prev_end { sorted = false; break; }
            prev_end = s.end;
        }
        Self(Self::PAINT_ONLY | if sorted { Self::SORTED_DISJOINT } else { 0 })
    }
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct CertifiedSpans {
    spans: Vec<Span>,
    proof: SpanProof,
}

impl Default for CertifiedSpans {
    fn default() -> Self { Self::new() }
}
impl PartialEq for CertifiedSpans {
    fn eq(&self, other: &Self) -> bool { self.spans == other.spans }
}
impl Deref for CertifiedSpans {
    type Target = [Span];
    fn deref(&self) -> &[Span] { &self.spans }
}
impl From<Vec<Span>> for CertifiedSpans {
    fn from(spans: Vec<Span>) -> Self { Self::from_spans(spans) }
}
impl From<CertifiedSpans> for Vec<Span> {
    fn from(c: CertifiedSpans) -> Self { c.spans }
}
impl Extend<Span> for CertifiedSpans {
    fn extend<T: IntoIterator<Item = Span>>(&mut self, iter: T) {
        self.spans.extend(iter);
        self.proof = SpanProof::UNCERTIFIED;
    }
}
impl FromIterator<Span> for CertifiedSpans {
    fn from_iter<T: IntoIterator<Item = Span>>(iter: T) -> Self {
        Self::from_spans(iter.into_iter().collect())
    }
}

impl CertifiedSpans {
    pub const fn new() -> Self { Self { spans: Vec::new(), proof: SpanProof::EMPTY } }
    pub fn with_capacity(capacity: usize) -> Self { Self { spans: Vec::with_capacity(capacity), proof: SpanProof::EMPTY } }
    pub fn from_spans(spans: Vec<Span>) -> Self {
        let proof = SpanProof::verify(&spans);
        Self { spans, proof }
    }
    pub const fn proof(&self) -> SpanProof { self.proof }
    pub const fn is_paint_only(&self) -> bool { self.proof.is_paint_only() }
    pub const fn is_sorted_disjoint(&self) -> bool { self.proof.is_sorted_disjoint() }
    pub const fn is_paint_only_and_disjoint(&self) -> bool { self.proof.is_paint_only_and_disjoint() }
    pub fn as_slice(&self) -> &[Span] { &self.spans }
    pub fn len(&self) -> usize { self.spans.len() }
    pub fn is_empty(&self) -> bool { self.spans.is_empty() }
    pub fn capacity(&self) -> usize { self.spans.capacity() }
    pub fn push(&mut self, span: Span) { self.spans.push(span); self.proof = SpanProof::UNCERTIFIED; }
    pub fn splice_in_place(&mut self, range: Range<usize>, replacement: Vec<Span>, _delta: isize) {
        let end = range.end.min(self.spans.len());
        let start = range.start.min(end);
        self.spans.splice(start..end, replacement);
        self.proof = SpanProof::UNCERTIFIED;
    }
    pub fn clear(&mut self) { self.spans.clear(); self.proof = SpanProof::EMPTY; }
    pub fn truncate(&mut self, len: usize) { self.spans.truncate(len); self.proof = SpanProof::verify(&self.spans); }
    pub fn shrink_to(&mut self, min_capacity: usize) { self.spans.shrink_to(min_capacity); }
    pub fn shrink_to_fit(&mut self) { self.spans.shrink_to_fit(); }
    pub fn invalidate_proof(&mut self) { self.proof = SpanProof::UNCERTIFIED; }
    pub fn recertify(&mut self) -> SpanProof { self.proof = SpanProof::verify(&self.spans); self.proof }
    pub fn as_mut_slice(&mut self) -> &mut [Span] { self.proof = SpanProof::UNCERTIFIED; &mut self.spans }
    pub fn get_mut(&mut self, index: usize) -> Option<&mut Span> {
        self.proof = SpanProof::UNCERTIFIED;
        self.spans.get_mut(index)
    }
    pub fn vec_mut(&mut self) -> &mut Vec<Span> { self.proof = SpanProof::UNCERTIFIED; &mut self.spans }
    pub fn merge(&mut self, extra: impl IntoIterator<Item = Span>) {
        self.spans.extend(extra);
        self.proof = SpanProof::UNCERTIFIED;
    }
    pub fn remap_ranges(&mut self, mut map: impl FnMut(u32, u32) -> (u32, u32)) {
        for s in &mut self.spans {
            let (a, b) = map(s.start, s.end);
            s.start = a;
            s.end = b;
        }
        self.proof = SpanProof::UNCERTIFIED;
    }
    pub fn replace_byte_range(&mut self, _old_range: Range<u32>, _new_len: u32) {
        self.proof = SpanProof::UNCERTIFIED;
    }
    pub fn into_vec(self) -> Vec<Span> { self.spans }
}
