//! What an app styles a text element's byte ranges with: spans, links, highlights and pills.

use rune_core::color::Color;

use crate::icon::Icon;

mod boxes;
mod decoration;
mod highlight_key;
mod link;
#[doc(hidden)]
pub mod map;
mod proof;
mod style;
mod text_box;

#[doc(hidden)]
pub use boxes::SPAN_BOX;
pub use boxes::{INLINE_BOX, InlineAlign, InlineBox, InlineBoxRun, LineWidgetHeight, LineWidgetRun, SpanBox, SpanBoxRun};
pub use decoration::{DecorationLine, DecorationStyle, SPAN_RADIUS, TextDecoration};
pub use highlight_key::HighlightKey;
pub use link::{Link, LinkPaint};
pub use proof::{
    CertifiedSpans, SpanProof, SpanProofStats, record_spans_converted, reset_span_proof_stats,
    span_proof_stats,
};
#[doc(hidden)]
pub use proof::{
    is_slice_sorted_disjoint, record_layout_spans_allocated, record_spans_classified,
    record_spans_scanned, resolve_layout_spans,
};
pub use style::{
    LineHeightMode, SpanFamily, SpanStyle, TextWrap, WordBreak, parse_css_features, push_feature,
};
pub use text_box::{TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder};
#[doc(hidden)]
pub use style::{flatten_span_styles, merge_features, merge_variations, push_variation};

/// Brush carried through Parley: 0 is unspanned, n is the nth layout-affecting span; glyph
/// colour is resolved from [`TextSystem::set_glyph_inks`] at emission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ink(pub u32);

/// A styled byte range of a text element (markdown inline code, bold, links).
///
/// `Span` stays literal-constructible; to keep a byte range on one line without inserting
/// non-breaking spaces (CSS `white-space: nowrap`), attach `El::no_wrap_range` or
/// `El::no_wrap_ranges` on the text element.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub weight: Option<f32>,
    pub mono: bool,
    pub size: Option<f32>,
    pub color: Option<Color>,
    /// Rounded background behind the span's runs (inline code), padded by `bg_pad` points.
    pub bg: Option<Color>,
    pub bg_pad: f32,
    pub underline: Option<Color>,
    /// The family's italic face, or a synthetic oblique when it has none.
    pub italic: bool,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Span {
        Span { start: start as u32, end: end as u32, ..Default::default() }
    }

    pub fn weight(mut self, weight: f32) -> Span {
        self.weight = Some(weight);
        self
    }

    /// Weight 600.
    pub fn bold(mut self) -> Span {
        self.weight = Some(600.0);
        self
    }

    pub fn italic(mut self) -> Span {
        self.italic = true;
        self
    }

    pub fn mono(mut self) -> Span {
        self.mono = true;
        self
    }

    pub fn size(mut self, size: f32) -> Span {
        self.size = Some(size);
        self
    }

    pub fn color(mut self, color: Color) -> Span {
        self.color = Some(color);
        self
    }

    /// Whether this span alters font selection, glyph shaping, or line metrics, excluding
    /// paint-only `color`, `bg`, `bg_pad`, and `underline`.
    #[doc(hidden)]
    #[inline]
    pub fn affects_shaping(&self) -> bool {
        self.weight.is_some() || self.mono || self.size.is_some() || self.italic
    }

    /// Whether this span changes shaping, line metrics or painted decorations (`decorations.rs`),
    /// rather than glyph ink alone.
    #[doc(hidden)]
    pub fn affects_layout(&self) -> bool {
        self.affects_shaping() || self.bg.is_some() || self.underline.is_some()
    }

    /// What [`Self::affects_layout`] depends on, hashed into a layout's key.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)]
    pub fn hash_layout(&self, h: &mut impl std::hash::Hasher) {
        let Self { start, end, weight, mono, size, color: _, bg, bg_pad, underline, italic } = self;
        let has_bg = bg.is_some();
        let flags = u64::from(*mono)
            | (u64::from(*italic) << 1)
            | (u64::from(has_bg) << 2)
            | (u64::from(underline.is_some()) << 3)
            | (u64::from(weight.is_some()) << 4)
            | (u64::from(size.is_some()) << 5);
        let weight_bits = weight.map_or(0, f32::to_bits);
        let size_bits = size.map_or(0, f32::to_bits);
        let bg_pad_bits = if has_bg { bg_pad.to_bits() } else { 0 };
        h.write_u64(u64::from(*start) | (u64::from(*end) << 32));
        h.write_u64(flags | (u64::from(weight_bits) << 32));
        h.write_u64(u64::from(size_bits) | (u64::from(bg_pad_bits) << 32));
    }

    /// Non-range fields that affect shaping, line metrics, or decorations.
    #[doc(hidden)]
    pub fn layout_attr_key(&self) -> (bool, Option<u32>, Option<u32>, bool, bool, Option<u32>, bool) {
        (self.mono, self.weight.map(f32::to_bits), self.size.map(f32::to_bits), self.italic, self.bg.is_some(), self.bg.map(|_| self.bg_pad.to_bits()), self.underline.is_some())
    }

    /// A rounded `color` background padded by `pad` points, as inline code draws.
    pub fn bg(mut self, color: Color, pad: f32) -> Span {
        self.bg = Some(color);
        self.bg_pad = pad;
        self
    }

    pub fn underline(mut self, color: Color) -> Span {
        self.underline = Some(color);
        self
    }
}

/// Compact 24-byte paint-only span carrying a UTF-8 byte range `start..end` and glyph [`Color`].
///
/// Guaranteed paint-only by construction (never alters font family, weight, size, italics,
/// background, or underline), cutting heap memory by 73.9% compared to 92-byte [`Span`] for
/// colour-only syntax highlighting and token streams.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorSpan {
    pub start: u32,
    pub end: u32,
    pub color: Color,
}

const _: () = assert!(std::mem::size_of::<ColorSpan>() == 24);

impl ColorSpan {
    /// Creates a paint-only colour span covering UTF-8 byte range `start..end`.
    #[inline]
    pub const fn new(start: u32, end: u32, color: Color) -> Self {
        Self { start, end, color }
    }

    /// Expands this compact colour span into a full 92-byte [`Span`].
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
    #[inline]
    fn from(span: ColorSpan) -> Self {
        span.to_span()
    }
}

/// Flattens unsorted, overlapping, or empty [`ColorSpan`]s into sorted, non-overlapping,
/// non-empty ranges where later entries win on overlap, matching [`flatten_spans`].
#[doc(hidden)]
pub fn flatten_color_spans(spans: &[ColorSpan]) -> Vec<ColorSpan> {
    let mut input: Vec<(u32, u32, usize)> = Vec::with_capacity(spans.len());
    for (i, s) in spans.iter().enumerate() {
        if s.start < s.end {
            input.push((s.start, s.end, i));
        }
    }
    if input.is_empty() {
        return Vec::new();
    }
    let mut flat: Vec<(u32, u32, usize)> = Vec::with_capacity(input.len());
    map::flatten_into(&input, &mut flat);
    let mut out: Vec<ColorSpan> = Vec::with_capacity(flat.len());
    for (start, end, idx) in flat {
        let color = spans[idx].color;
        if let Some(last) = out.last_mut()
            && last.end == start
            && last.color == color
        {
            last.end = end;
        } else {
            out.push(ColorSpan::new(start, end, color));
        }
    }
    out
}

/// Non-empty spans in `spans` that change shaping, line metrics or painted decorations.
/// Shared by the shaping key, Parley `Brush` ordinals, `decorations_into` and `synthetic_bold`,
/// so a span gets a brush ordinal if and only if it entered the shaping key.
#[doc(hidden)]
pub fn layout_spans(spans: &[Span]) -> impl Iterator<Item = &Span> {
    spans.iter().filter(|s| s.start < s.end && s.affects_layout())
}

/// An atomic pill drawn as a chip: byte range `start..end` of the content, and its leading icon.
/// A `bare` one is an [`InlineIcon`](crate::InlineIcon): no chip, only the icon before the
/// word it keeps to its line.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct PillChip<P> {
    pub start: u32,
    pub end: u32,
    pub icon: Option<&'static Icon>,
    pub icon_anim_rate: Option<crate::AnimRate>,
    pub icon_playback: Option<crate::AnimPlayback>,
    pub image: Option<P>,
    pub bg: Option<Color>,
    pub fg: Option<Color>,
    pub ring: Option<(Color, f32)>,
    pub radius: Option<f32>,
    pub pad_x: Option<f32>,
    pub margin_x: Option<f32>,
    pub bare: Option<Box<BareIcon<P>>>,
}

impl<P> PillChip<P> {
    /// Whether this chip or inline icon holds a Pixels image.
    #[doc(hidden)]
    pub fn has_image(&self) -> bool {
        self.image.is_some() || self.bare.as_ref().is_some_and(|b| b.image.is_some())
    }

    /// Whether a non-bare chip reserves leading room for an icon or image.
    #[doc(hidden)]
    pub fn has_lead_visual(&self) -> bool {
        self.icon.is_some() || self.image.is_some()
    }
}

/// An inline icon's room and look in points (see `InlineIcon`).
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct BareIcon<P> {
    pub size: f32,
    pub gap: f32,
    pub radius: f32,
    pub image: Option<P>,
    /// Set, the image takes the place of its pill's label instead of sitting before it.
    pub replace: Option<Replace>,
    /// Its name for assistive technology (`InlineIcon::label`).
    pub label: Option<String>,
    /// Its tooltip (`InlineIcon::help`).
    pub help: Option<String>,
}

/// An image set on the baseline in place of a pill's label (see `InlineImage`): `width`
/// points wide, `ascent` points above the baseline and `descent` below it, optionally shifted
/// vertically by `rise` points (positive raises above the baseline). The label still holds its
/// bytes, for selection and copy, but takes no room and draws nothing. The image draws `bleed`
/// points past each edge of that box.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Replace {
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    pub rise: f32,
    pub bleed: f32,
}

/// The font size a replaced label shapes at in device px: small enough to take no room.
#[doc(hidden)]
pub const HIDDEN_SIZE: f32 = 1e-3;

/// Whether a glyph run shaped at `font_size` device px is a replaced label, which draws nothing.
#[doc(hidden)]
pub fn is_hidden_size(font_size: f32) -> bool {
    font_size <= HIDDEN_SIZE * 2.0
}

/// A pill chip's horizontal geometry in points for text of `size` points: the room before its
/// label (outer margin, padding, then any icon and its gap) and after it (padding, margin).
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
        Self { margin: (size * 0.12).max(1.5), pad: (size * 0.36).max(3.0), icon: (size * 0.95).round(), icon_gap: (size * 0.22).max(2.0) }
    }

    /// Resolves defaults with any per-chip `pad_x` / `margin_x` overrides (clamped to `>= 0.0`).
    pub fn for_chip<P>(&self, chip: &PillChip<P>) -> Self {
        Self {
            margin: chip.margin_x.map_or(self.margin, nonneg_pt),
            pad: chip.pad_x.map_or(self.pad, nonneg_pt),
            ..*self
        }
    }

    /// Room before the label, inside the chip and out.
    pub fn lead(&self, icon: bool) -> f32 {
        self.margin + self.pad + if icon { self.icon + self.icon_gap } else { 0.0 }
    }

    pub fn trail(&self) -> f32 {
        self.pad + self.margin
    }
}

/// Tags the inline boxes around pill labels: the lower bits carry the pill's index shifted
/// left once, with the low bit set on the box after the label.
#[doc(hidden)]
pub const PILL_BOX: u64 = 1 << 62;

/// Set alongside [`PILL_BOX`] for a bare inline icon (no chip box, not a replaced image), whose
/// leading box only needs to stay on the line of its label's first characters.
#[doc(hidden)]
pub const PILL_BARE: u64 = 1 << 59;

/// Pill slice index stored in a [`PILL_BOX`] inline box id.
#[doc(hidden)]
pub const fn pill_index(id: u64) -> usize {
    ((id & !(PILL_BOX | PILL_BARE)) >> 1) as usize
}

/// Pill slice index of a leading pill inline box (`side == 0`, not a bare inline icon).
#[doc(hidden)]
pub const fn replaced_pill_index(id: u64) -> Option<usize> {
    if id & PILL_BOX != 0 && id & PILL_BARE == 0 && id & 1 == 0 {
        Some(pill_index(id))
    } else {
        None
    }
}

const fn nonneg_pt(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Flattens overlapping [`Span`]s into non-overlapping elementary intervals so that Parley's
/// single `Brush(Ink)` index per glyph run carries the combined colour, background, underline,
/// weight, italic, and monospace attributes of all overlapping spans.
#[doc(hidden)]
pub fn flatten_spans(spans: &[Span]) -> Vec<Span> {
    if spans.is_empty() {
        return Vec::new();
    }
    if spans.len() == 1 {
        return if spans[0].start < spans[0].end { vec![spans[0].clone()] } else { Vec::new() };
    }
    if spans
        .windows(2)
        .all(|w| w[0].start < w[0].end && w[0].end <= w[1].start)
    {
        let valid_len = if spans.last().is_some_and(|s| s.start < s.end) {
            spans.len()
        } else {
            spans.len() - 1
        };
        return spans[..valid_len].to_vec();
    }
    let mut bounds = Vec::with_capacity(spans.len() * 2);
    let mut order: Vec<usize> = Vec::with_capacity(spans.len());
    for (i, s) in spans.iter().enumerate() {
        if s.start < s.end {
            bounds.push(s.start);
            bounds.push(s.end);
            order.push(i);
        }
    }
    rune_core::sort::sort_u32(&mut bounds);
    bounds.dedup();
    // `order` holds unique indices, so `(start, i)` is the stable order with no merge scratch.
    rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| (spans[a].start, a) < (spans[b].start, b));
    // Sweep the elementary intervals, keeping the spans that cover the current one in input
    // order so later spans still win, without rescanning every span per interval.
    let mut active: Vec<usize> = Vec::new();
    let mut next = 0;
    let mut out: Vec<Span> = Vec::with_capacity(bounds.len());
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        active.retain(|&i| spans[i].end > a);
        while next < order.len() && spans[order[next]].start <= a {
            let i = order[next];
            let at = active.partition_point(|&j| j < i);
            active.insert(at, i);
            next += 1;
        }
        let mut merged: Option<Span> = None;
        for &i in &active {
            let s = &spans[i];
            let m = merged.get_or_insert_with(|| Span::new(a as usize, b as usize));
            if s.weight.is_some() {
                m.weight = s.weight;
            }
            m.mono |= s.mono;
            if s.size.is_some() {
                m.size = s.size;
            }
            if s.color.is_some() {
                m.color = s.color;
            }
            if s.bg.is_some() {
                m.bg = s.bg;
                m.bg_pad = s.bg_pad;
            }
            if s.underline.is_some() {
                m.underline = s.underline;
            }
            m.italic |= s.italic;
        }
        if let Some(m) = merged {
            if let Some(last) = out.last_mut()
                && last.end == m.start
                && last.weight == m.weight
                && last.mono == m.mono
                && last.size == m.size
                && last.color == m.color
                && last.bg == m.bg
                && last.bg_pad == m.bg_pad
                && last.underline == m.underline
                && last.italic == m.italic
            {
                last.end = m.end;
            } else {
                out.push(m);
            }
        }
    }
    out
}

/// A highlight over `start..end` UTF-8 bytes of a `text` element, or a non-editing collapsed
/// caret bar at a single UTF-8 byte offset (via [`TextHighlight::caret`]).
///
/// Drawn from the shaped layout's glyph or cursor boxes without splitting shaped runs, so adding,
/// moving or clearing highlights never reshapes text or shifts line breaks. Paint-only by default;
/// call [`TextHighlight::mark`] to also expose the range as highlighted (`mark`) to assistive
/// technologies.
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
    pub key: Option<HighlightKey>,
    #[doc(hidden)]
    pub caret_width: f32,
    #[doc(hidden)]
    pub caret_inset: f32,
    #[doc(hidden)]
    pub caret_upstream: bool,
    #[doc(hidden)]
    pub mark: bool,
}

impl TextHighlight {
    /// Default bar width in logical points for [`TextHighlight::caret`] (`2.0` pt).
    pub const DEFAULT_CARET_WIDTH: f32 = 2.0;
    /// Minimum sanitized caret bar width in logical points (`0.5` pt).
    pub const MIN_CARET_WIDTH: f32 = 0.5;
    /// Maximum sanitized caret bar width in logical points (`64.0` pt).
    pub const MAX_CARET_WIDTH: f32 = 64.0;
    /// Maximum sanitized vertical caret inset in logical points (`1024.0` pt).
    pub const MAX_CARET_INSET: f32 = 1024.0;

    /// Bytes `range` of the text, painted with a rounded `bg` fill behind each line's glyphs.
    pub fn new(range: std::ops::Range<usize>, bg: Color) -> TextHighlight {
        let start = range.start.min(u32::MAX as usize) as u32;
        let end = range.end.min(u32::MAX as usize) as u32;
        TextHighlight {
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
            mark: false,
        }
    }
    /// Collapsed non-editing caret bar at UTF-8 byte offset `at`, painted in `color` above glyphs
    /// (for remote collaborator cursors or passive position markers) without reshaping text.
    ///
    /// Defaults to [`Self::DEFAULT_CARET_WIDTH`] (`2.0` pt), sharp corners (`radius: 0.0`), and
    /// downstream soft-wrap affinity. Use [`Self::caret_width`], [`Self::caret_inset`],
    /// [`Self::radius`], [`Self::upstream`], and [`Self::key`] to customize its bar geometry or
    /// query its laid-out rect through `Tx::read_layout` and `Tx::read_highlights_after_layout`.
    pub fn caret(at: usize, color: Color) -> TextHighlight {
        let at = at.min(u32::MAX as usize) as u32;
        TextHighlight {
            start: at,
            end: at,
            authored_start: at,
            authored_end: at,
            bg: color,
            fg: None,
            ring: None,
            pad: 0.0,
            radius: 0.0,
            vpad: 0.0,
            key: None,
            caret_width: Self::DEFAULT_CARET_WIDTH,
            caret_inset: 0.0,
            caret_upstream: false,
            mark: false,
        }
    }
    /// Whether this highlight is a collapsed (`start == end`) caret marker.
    #[inline]
    pub fn is_caret(&self) -> bool {
        self.start == self.end && self.caret_width > 0.0
    }
    /// Width of a collapsed caret bar in logical points (default `2.0`, clamped to `0.5..=64.0`).
    ///
    /// Calling this on a collapsed `start == end` highlight also enables caret-bar rendering.
    pub fn caret_width(mut self, width: f32) -> Self {
        self.caret_width = if width.is_finite() {
            width.clamp(Self::MIN_CARET_WIDTH, Self::MAX_CARET_WIDTH)
        } else {
            Self::DEFAULT_CARET_WIDTH
        };
        self
    }
    /// Additional vertical inset in logical points from both top and bottom of a collapsed caret
    /// bar (default `0.0`, preserving the built-in 10% top/bottom line-box margin).
    pub fn caret_inset(mut self, inset: f32) -> Self {
        self.caret_inset = if !inset.is_finite() || inset <= 0.0 {
            0.0
        } else {
            inset.min(Self::MAX_CARET_INSET)
        };
        self
    }
    /// At a soft-wrap boundary byte, places a collapsed caret bar at the end of the preceding line
    /// instead of the start of the following line.
    pub fn upstream(mut self) -> Self {
        self.caret_upstream = true;
        self
    }
    /// At a soft-wrap boundary byte, places a collapsed caret bar at the start of the following
    /// line (the default).
    pub fn downstream(mut self) -> Self {
        self.caret_upstream = false;
        self
    }
    /// Parley line-boundary affinity for a collapsed caret bar.
    #[doc(hidden)]
    #[inline]
    pub fn caret_affinity(&self) -> crate::Affinity {
        if self.caret_upstream {
            crate::Affinity::Upstream
        } else {
            crate::Affinity::Downstream
        }
    }
    /// Glyph colour over the highlighted range.
    pub fn color(mut self, c: Color) -> Self {
        self.fg = Some(c);
        self
    }
    /// Inset `c` border ring `width` points wide inside the rounded background on each line.
    pub fn ring(mut self, c: Color, width: f32) -> Self {
        self.ring = (width > 0.0 && width.is_finite()).then_some((c, width));
        self
    }
    /// Horizontal padding around each line's background, in points (`1.5` by default).
    pub fn pad(mut self, pad: f32) -> Self {
        self.pad = pad;
        self
    }
    /// Corner radius of each line's background or caret bar, in points (`4.0` by default for range
    /// highlights; `0.0` for [`Self::caret`] and CSS `::highlight`).
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = if radius.is_finite() { radius.max(0.0) } else { 0.0 };
        self
    }
    /// Vertical padding above ascent and below descent on each line, in points (`1.0` by default).
    pub fn vpad(mut self, vpad: f32) -> Self {
        self.vpad = vpad.max(0.0);
        self
    }
    /// Exposes a non-empty highlight range as a semantic highlight (`mark`, like HTML `<mark>`) in
    /// the accessibility tree and web mirror (`false` by default). Does not affect painting or
    /// text shaping; collapsed caret markers are never exposed as marked ranges.
    pub fn mark(mut self, mark: bool) -> Self {
        self.mark = mark;
        self
    }
    /// Whether this highlight opts into semantic `mark` (highlight) accessibility exposure.
    #[inline]
    pub fn is_mark(&self) -> bool {
        self.mark
    }
    /// Optional key for `Tx::scroll_into_view`, `Tx::read_layout`,
    /// `Tx::read_highlights_after_layout`, `Cx::layout` and `Runtime::find`.
    pub fn key(mut self, key: impl Into<HighlightKey>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// The UTF-8 byte range of this highlight.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
    /// The original authored UTF-8 byte range of this highlight before display remapping
    /// (`El::conceal`, `El::replace_range`, `El::text_case`, `El::isolate`, or `text_input`
    /// preedit/display transforms).
    #[doc(hidden)]
    #[inline]
    pub fn authored_range(&self) -> std::ops::Range<usize> {
        self.authored_start as usize..self.authored_end as usize
    }
    /// Returns this highlight with its UTF-8 byte range replaced by `range`.
    pub fn with_range(mut self, range: std::ops::Range<usize>) -> Self {
        let start = range.start.min(u32::MAX as usize) as u32;
        let end = range.end.min(u32::MAX as usize) as u32;
        self.start = start;
        self.end = end;
        self.authored_start = start;
        self.authored_end = end;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::hash::Hasher;

    use super::*;

    fn hash_span(s: &Span) -> u64 {
        let mut h = crate::hash::KeyHasher::default();
        s.hash_layout(&mut h);
        h.finish()
    }

    #[test]
    fn hash_layout_distinguishes_every_layout_field_and_ignores_paint_only_fields() {
        let base = Span::new(1, 5);
        let h_base = hash_span(&base);

        // Paint-only `color`, `bg_pad` while `bg.is_none()`, and `bg`/`underline` color values
        // do not alter the layout hash.
        assert_eq!(hash_span(&base.clone().color(Color::WHITE)), h_base);
        assert_eq!(hash_span(&Span { bg_pad: 4.0, ..base.clone() }), h_base);
        assert_eq!(hash_span(&base.clone().bg(Color::WHITE, 2.0)), hash_span(&base.clone().bg(Color::BLACK, 2.0)));
        assert_eq!(hash_span(&base.clone().underline(Color::WHITE)), hash_span(&base.clone().underline(Color::BLACK)));

        let max_bits = f32::from_bits(u32::MAX);
        let variants = [
            Span::new(2, 5),
            Span::new(1, 6),
            Span::new(0, u32::MAX as usize),
            base.clone().mono(),
            base.clone().italic(),
            base.clone().underline(Color::WHITE),
            base.clone().weight(0.0),
            base.clone().weight(-0.0),
            base.clone().weight(600.0),
            base.clone().weight(max_bits),
            base.clone().size(0.0),
            base.clone().size(-0.0),
            base.clone().size(16.0),
            base.clone().size(max_bits),
            base.clone().bg(Color::WHITE, 0.0),
            base.clone().bg(Color::WHITE, -0.0),
            base.clone().bg(Color::WHITE, 2.5),
        ];
        let mut seen = std::collections::HashSet::with_capacity(variants.len() + 1);
        seen.insert(h_base);
        for v in &variants {
            assert!(seen.insert(hash_span(v)), "collision for span {v:?}");
        }
        assert!(!base.affects_shaping());
        assert!(!base.clone().color(Color::WHITE).affects_shaping());
        assert!(!base.clone().bg(Color::WHITE, 2.5).affects_shaping());
        assert!(!Span { bg_pad: 4.0, ..base.clone() }.affects_shaping());
        assert!(!base.clone().underline(Color::WHITE).affects_shaping());
        assert!(base.clone().bg(Color::WHITE, 2.5).affects_layout());
        assert!(base.clone().underline(Color::WHITE).affects_layout());
        assert!(base.clone().weight(600.0).affects_shaping());
        assert!(base.clone().mono().affects_shaping());
        assert!(base.clone().size(16.0).affects_shaping());
        assert!(base.italic().affects_shaping());
    }
}
