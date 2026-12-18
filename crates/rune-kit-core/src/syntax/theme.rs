//! [`SyntaxTheme`]: token colour and font-weight mapping for [`Syntax`](super::Syntax) kinds.

use std::rc::Rc;

use rune::{Color, ColorSpan, Span, oklch};

use super::{Highlight, Paint, Syntax};
use crate::Kit;
use crate::tokens::legible::{legible_on_all, opaque_over};

const _: () = assert!(Syntax::COUNT <= u32::BITS as usize);

/// Bit for `p`'s [`Syntax`] kind (`1u32 << (kind as usize)`), or `0` for direct colours.
#[inline]
pub(super) fn paint_mask(p: Paint) -> u32 {
    match p {
        Paint::Kind(k) => 1u32 << (k as usize),
        Paint::Color(_) => 0,
    }
}

/// A colour per kind of token, and optionally a weight. [`SyntaxTheme::from_kit`] follows the
/// kit's light or dark theme; [`SyntaxTheme::with`] overrides one kind's colour.
///
/// Highlighting changes colour only unless a theme gives a kind a weight
/// ([`with_weight`](Self::with_weight)), as Desktop bolds Markdown headings; in a monospace
/// face whose bold keeps the same advances, that still moves no glyph.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct SyntaxTheme {
    pub(super) colors: [Color; Syntax::COUNT],
    /// Font weight per kind; 0 keeps the text's.
    pub(super) weights: [u16; Syntax::COUNT],
}

impl SyntaxTheme {
    /// Muted token colours: the familiar hues (violet keywords, green strings, orange numbers,
    /// teal types, blue functions, rose properties) at one lightness a step from the text's, so
    /// contrast follows the theme. Comments and punctuation are the theme's quieter text greys,
    /// and a diff's lines its success and danger colours.
    ///
    /// The hues are fixed rather than taken from the theme's status colours: those vary too much
    /// between themes (some palettes use magenta for "info") to keep the token kinds apart.
    pub fn from_kit(k: &Kit) -> SyntaxTheme {
        let c = &k.c;
        let text_l = c.text_base.to_oklab()[0];
        let (l, chroma) =
            if k.dark { ((text_l - 0.16).clamp(0.62, 0.84), 0.1) } else { ((text_l + 0.3).clamp(0.38, 0.52), 0.12) };
        let paint = |h: f32| oklch(l, chroma, h);
        let mut s = [c.text_base; Syntax::COUNT];
        s[Syntax::Keyword as usize] = paint(305.0);
        s[Syntax::String as usize] = paint(145.0);
        s[Syntax::Number as usize] = paint(60.0);
        s[Syntax::Comment as usize] = c.text_muted.mix(c.text_faint, 0.4);
        s[Syntax::Type as usize] = paint(195.0);
        s[Syntax::Function as usize] = paint(255.0);
        s[Syntax::Property as usize] = paint(15.0);
        s[Syntax::Punctuation as usize] = c.text_muted;
        s[Syntax::Inserted as usize] = k.role_color(crate::TextRole::Added);
        s[Syntax::Deleted as usize] = k.role_color(crate::TextRole::Removed);
        s[Syntax::Heading as usize] = paint(335.0);
        s[Syntax::Link as usize] = paint(225.0);
        s[Syntax::Operator as usize] = c.text_muted.mix(c.text_base, 0.5);
        s[Syntax::Regex as usize] = paint(170.0);
        s[Syntax::Attribute as usize] = paint(40.0);
        s[Syntax::Variable as usize] = c.text_base.mix(c.text_contrast, 0.25);
        let floor = k.text_floor();
        let surfaces = k.text_surfaces();
        for color in &mut s {
            *color = legible_on_all(opaque_over(*color, c.bg_base), &surfaces, floor);
        }
        SyntaxTheme { colors: s, weights: [0; Syntax::COUNT] }
    }

    /// Rune's neutral light or dark look ([`Kit::neutral`]'s tokens), for apps without a kit.
    pub fn neutral(dark: bool) -> SyntaxTheme {
        SyntaxTheme::from_kit(&Kit::neutral(dark))
    }

    pub fn color(&self, kind: Syntax) -> Color {
        self.colors[kind as usize]
    }

    /// Colours one kind of token `c`.
    pub fn with(mut self, kind: Syntax, c: Color) -> SyntaxTheme {
        self.colors[kind as usize] = c;
        self
    }

    /// Draws one kind of token at font weight `weight` (100 to 900), ignoring non-finite values.
    pub fn with_weight(mut self, kind: Syntax, weight: f32) -> SyntaxTheme {
        if weight.is_finite() {
            self.weights[kind as usize] = weight.clamp(1.0, 1000.0) as u16;
        }
        self
    }

    /// The weight [`with_weight`](Self::with_weight) gave `kind`, if any.
    pub fn weight(&self, kind: Syntax) -> Option<f32> {
        Some(self.weights[kind as usize]).filter(|&w| w > 0).map(f32::from)
    }

    /// Whether any [`Syntax`] kind sets an explicit font weight override via
    /// [`with_weight`](Self::with_weight).
    ///
    /// When `false` (all default themes), every emitted highlight span changes glyph ink only and
    /// can be represented with compact 24-byte [`ColorSpan`]s instead of 92-byte [`Span`]s.
    #[inline]
    pub fn has_weights(&self) -> bool {
        self.weights.iter().any(|&w| w > 0)
    }

    /// Bitmask of [`Syntax`] kinds (`1u32 << (kind as usize)`) that set an explicit font weight.
    #[inline]
    pub(crate) fn weight_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (i, &w) in self.weights.iter().enumerate() {
            if w > 0 {
                mask |= 1u32 << i;
            }
        }
        mask
    }

    /// Whether any highlight in `highlights` uses a [`Syntax`] kind with an explicit font weight
    /// override in this theme.
    ///
    /// Returns `false` immediately when [`Self::has_weights`] is `false` (all default themes), or
    /// when every weighted kind (such as [`Syntax::Heading`]) is absent from `highlights`.
    #[inline]
    pub fn has_weights_in(&self, highlights: &[Highlight]) -> bool {
        let mask = self.weight_mask();
        if mask == 0 {
            return false;
        }
        highlights.iter().any(|(_, p)| (mask & paint_mask(*p)) != 0)
    }

    pub fn paint(&self, p: Paint) -> Color {
        match p {
            Paint::Kind(k) => self.color(k),
            Paint::Color(c) => c,
        }
    }

    /// [`Span`]s for `highlights`, each range moved `offset` bytes on: where the code starts in
    /// the text the spans style. They set a colour, and a weight for kinds the theme gives one.
    pub fn spans(&self, highlights: &[Highlight], offset: usize) -> Vec<Span> {
        self.certified_spans(highlights, offset).into_vec()
    }

    /// [`CertifiedSpans`](rune::text::CertifiedSpans) for `highlights`, each range moved `offset`
    /// bytes on, classifying every emitted span as it is pushed so paint-only and sorted/disjoint
    /// proofs reflect the actual tokens emitted under this theme.
    pub fn certified_spans(&self, highlights: &[Highlight], offset: usize) -> rune::text::CertifiedSpans {
        let mut out = rune::text::CertifiedSpans::with_capacity(highlights.len());
        self.append_certified_spans(highlights, offset, &mut out);
        out
    }

    /// Appends themed [`Span`]s for `highlights` (shifted by `offset` bytes) onto `out`,
    /// updating `out`'s [`SpanProof`](rune::text::SpanProof) from each emitted span.
    pub fn append_certified_spans(
        &self,
        highlights: &[Highlight],
        offset: usize,
        out: &mut rune::text::CertifiedSpans,
    ) {
        rune::text::record_spans_converted(highlights.len());
        for (r, p) in highlights {
            let Some(start) = r.start.checked_add(offset).and_then(|v| u32::try_from(v).ok()) else {
                out.invalidate_proof();
                break;
            };
            let Some(end) = r.end.checked_add(offset).and_then(|v| u32::try_from(v).ok()) else {
                out.invalidate_proof();
                break;
            };
            let mut sp = Span::new(start as usize, end as usize);
            sp.color = Some(self.paint(*p));
            if let Paint::Kind(k) = p {
                sp.weight = self.weight(*k);
            }
            out.push(sp);
        }
    }

    /// Compact 24-byte [`ColorSpan`]s for `highlights`, each range moved `offset` bytes on.
    ///
    /// Intended for highlights with `!self.has_weights_in(highlights)`; any per-kind font weights
    /// are not represented in [`ColorSpan`].
    pub fn color_spans(&self, highlights: &[Highlight], offset: usize) -> Vec<ColorSpan> {
        let mut out = Vec::with_capacity(highlights.len());
        self.append_color_spans(highlights, offset, &mut out);
        out
    }

    /// Appends compact 24-byte [`ColorSpan`]s for `highlights` (shifted by `offset` bytes) onto
    /// `out`.
    pub fn append_color_spans(&self, highlights: &[Highlight], offset: usize, out: &mut Vec<ColorSpan>) {
        rune::text::record_spans_converted(highlights.len());
        for (r, p) in highlights {
            let Some(start) = r.start.checked_add(offset).and_then(|v| u32::try_from(v).ok()) else {
                break;
            };
            let Some(end) = r.end.checked_add(offset).and_then(|v| u32::try_from(v).ok()) else {
                break;
            };
            out.push(ColorSpan::new(start, end, self.paint(*p)));
        }
    }

    /// Shared `Rc<[ColorSpan]>` for `highlights` when [`Self::has_weights_in`] is `false`, or
    /// `None` when `highlights` contains a token whose kind configures a font weight.
    pub fn color_spans_shared(&self, highlights: &[Highlight], offset: usize) -> Option<Rc<[ColorSpan]>> {
        if self.has_weights_in(highlights) {
            return None;
        }
        Some(self.color_spans(highlights, offset).into())
    }
}
