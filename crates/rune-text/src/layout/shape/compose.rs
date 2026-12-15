//! Direct `SpanInput` sweep-line compositor converting Rune's [`ShapeScratch`] and pass overrides
//! into first-party [`crate::engine::SpanInput`]s and [`crate::engine::InlineBox`]es with zero
//! `parley::RangedBuilder` allocations on plain text.

#![forbid(unsafe_code)]

use std::ops::Range;

use parley::FontFamilyName;
use rune_core::tok::TextStyle;

use crate::engine::{
    self, FamilyStack, Feature, InlineBox as EngineInlineBox, InlineBoxKind, LineHeight,
    SpanInput, Variation, VerticalAlign,
};
use crate::fonts::aliases::FamilyAliases;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily, Language};
use crate::layout::shape_styles::{ShapeScratch, resolve_variations};
use crate::layout::span::LIGATURES_OFF;
use crate::{HIDDEN_SIZE, INLINE_BOX, LineHeightMode, PILL_BARE, PILL_BOX, SPAN_BOX, Span, SpanStyle};

#[inline]
pub(super) fn map_generic(g: parley::GenericFamily) -> GenericFamily {
    match g {
        parley::GenericFamily::Serif => GenericFamily::Serif,
        parley::GenericFamily::SansSerif => GenericFamily::SansSerif,
        parley::GenericFamily::Monospace => GenericFamily::Monospace,
        parley::GenericFamily::Cursive => GenericFamily::Cursive,
        parley::GenericFamily::Fantasy => GenericFamily::Fantasy,
        parley::GenericFamily::SystemUi => GenericFamily::SystemUi,
        parley::GenericFamily::UiSerif => GenericFamily::UiSerif,
        parley::GenericFamily::UiSansSerif => GenericFamily::UiSansSerif,
        parley::GenericFamily::UiMonospace => GenericFamily::UiMonospace,
        parley::GenericFamily::UiRounded => GenericFamily::UiRounded,
        parley::GenericFamily::Emoji => GenericFamily::Emoji,
        parley::GenericFamily::Math => GenericFamily::Math,
        parley::GenericFamily::FangSong => GenericFamily::FangSong,
    }
}

/// Resolves a CSS family list into a stack-inline [`FamilyStack`] (`[FamilyId; 8]`).
pub(crate) fn resolve_family_stack(
    fonts: &FontCollection,
    aliases: &FamilyAliases,
    stack: &[FontFamilyName<'_>],
) -> FamilyStack {
    let mut out = FamilyStack::new();
    for fam in stack {
        match fam {
            FontFamilyName::Named(name) => {
                let resolved = aliases.resolve_name(fonts, name.as_ref());
                if let Some(id) = fonts.family_id(resolved.as_ref()) {
                    if !out.as_slice().contains(&id) {
                        out.push(id);
                    }
                }
            }
            FontFamilyName::Generic(g) => {
                for id in fonts.generic_families(map_generic(*g)) {
                    if !out.as_slice().contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
    }
    out
}

#[inline]
pub(super) fn map_language(lang: Option<parley::fontique::Language>) -> Option<Language> {
    let l = lang?;
    Language::parse(l.to_string().as_str()).ok()
}

#[inline]
pub(super) fn map_feature(f: parley::FontFeature) -> Feature {
    Feature::new(f.tag.to_bytes(), f.value)
}

#[inline]
pub(super) fn map_variation(v: parley::FontVariation) -> Variation {
    Variation::new(v.tag.to_bytes(), v.value)
}

#[inline]
pub(super) fn map_features_vec(feats: &[parley::FontFeature]) -> Vec<Feature> {
    feats.iter().copied().map(map_feature).collect()
}

#[inline]
pub(super) fn map_variations_vec(vars: &[parley::FontVariation]) -> Vec<Variation> {
    vars.iter().copied().map(map_variation).collect()
}

/// Converts a `parley::VerticalAlign` (already in points; `scale` converts `Length` to device px)
/// into [`engine::VerticalAlign`].
#[inline]
pub(super) fn map_vertical_align(va: parley::VerticalAlign, scale: f32) -> VerticalAlign {
    let alignment = match va.alignment {
        parley::AlignmentBaseline::Baseline => engine::AlignmentBaseline::Baseline,
        parley::AlignmentBaseline::TextTop => engine::AlignmentBaseline::TextTop,
        parley::AlignmentBaseline::TextBottom => engine::AlignmentBaseline::TextBottom,
        parley::AlignmentBaseline::Middle => engine::AlignmentBaseline::Middle,
    };
    let shift = match va.shift {
        parley::BaselineShift::Length(0.0) => engine::BaselineShift::Zero,
        parley::BaselineShift::Length(px) => engine::BaselineShift::Length(px * scale),
        parley::BaselineShift::Sub => engine::BaselineShift::Sub,
        parley::BaselineShift::Super => engine::BaselineShift::Super,
        parley::BaselineShift::Top => engine::BaselineShift::Top,
        parley::BaselineShift::Bottom => engine::BaselineShift::Bottom,
    };
    VerticalAlign { alignment, shift }
}

/// Single property override pushed in exact `RangedBuilder` order (later pushes win per property).
pub(super) enum Prop {
    SpanId(u32),
    Families(usize),
    FontSize(f32),
    Weight(FontWeight),
    FontStyle(FontStyle),
    LineHeight(LineHeight),
    VerticalAlign(VerticalAlign),
    LetterSpacing(f32),
    WordSpacing(f32),
    MonoShiftPx(f32),
    SynthBold(bool),
    Locale(Option<Language>),
    Features(usize),
    Variations(usize),
    TextWrap(bool),
}

/// Sweep-line property compositor backing owned feature/variation/family arenas for one shape pass.
#[derive(Default)]
pub(super) struct SpanArena {
    pub(super) families: Vec<FamilyStack>,
    pub(super) features: Vec<Vec<Feature>>,
    pub(super) variations: Vec<Vec<Variation>>,
    pub(super) props: Vec<(Range<usize>, Prop)>,
}

impl SpanArena {
    pub(super) fn clear(&mut self) {
        self.families.clear();
        self.features.clear();
        self.variations.clear();
        self.props.clear();
    }

    #[inline]
    pub(super) fn intern_families(&mut self, stack: FamilyStack) -> usize {
        let idx = self.families.len();
        self.families.push(stack);
        idx
    }

    #[inline]
    pub(super) fn intern_features(&mut self, feats: Vec<Feature>) -> usize {
        let idx = self.features.len();
        self.features.push(feats);
        idx
    }

    #[inline]
    pub(super) fn intern_variations(&mut self, vars: Vec<Variation>) -> usize {
        let idx = self.variations.len();
        self.variations.push(vars);
        idx
    }

    #[inline]
    pub(super) fn push(&mut self, range: Range<usize>, prop: Prop) {
        if range.start < range.end {
            self.props.push((range, prop));
        }
    }

    /// Composes all pushed property overlays onto `default_span` into sorted non-overlapping
    /// [`SpanInput`]s (zero allocations when `self.props` is empty).
    pub(super) fn compose<'a>(&'a self, text: &str, default_span: &SpanInput<'a>) -> Vec<SpanInput<'a>> {
        if self.props.is_empty() || text.is_empty() {
            return Vec::new();
        }
        let len = text.len();
        let mut cuts = Vec::with_capacity(2 + self.props.len() * 2);
        cuts.push(0);
        cuts.push(len);
        // Pre-snap and sort `(start, end, prop_idx)` by `start` so the sweep advances linearly.
        let mut events: Vec<(usize, usize, usize)> = Vec::with_capacity(self.props.len());
        for (idx, (r, _)) in self.props.iter().enumerate() {
            let s = snap_boundary(text, r.start.min(len));
            let e = snap_boundary(text, r.end.min(len));
            if s < e {
                cuts.push(s);
                cuts.push(e);
                events.push((s, e, idx));
            }
        }
        if events.is_empty() {
            return Vec::new();
        }
        cuts.sort_unstable();
        cuts.dedup();
        events.sort_unstable_by_key(|&(s, _, idx)| (s, idx));

        let mut active: Vec<(usize, usize)> = Vec::new();
        let mut ev_cursor = 0usize;
        let mut out: Vec<SpanInput<'a>> = Vec::with_capacity(cuts.len().saturating_sub(1));
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b {
                continue;
            }
            active.retain(|&(_, e)| e > a);
            while ev_cursor < events.len() && events[ev_cursor].0 <= a {
                let (_, e, idx) = events[ev_cursor];
                ev_cursor += 1;
                if e > a {
                    let pos = active.partition_point(|&(p, _)| p < idx);
                    active.insert(pos, (idx, e));
                }
            }
            if active.is_empty() {
                continue;
            }
            let mut cur = default_span.clone();
            cur.range = a..b;
            for &(idx, _) in &active {
                match self.props[idx].1 {
                    Prop::SpanId(id) => cur.span_id = id,
                    Prop::Families(i) => cur.families = self.families[i].clone(),
                    Prop::FontSize(sz) => cur.font_size = sz,
                    Prop::Weight(w) => cur.weight = w,
                    Prop::FontStyle(st) => cur.font_style = st,
                    Prop::LineHeight(lh) => cur.line_height = lh,
                    Prop::VerticalAlign(va) => cur.vertical_align = va,
                    Prop::LetterSpacing(ls) => cur.letter_spacing = ls,
                    Prop::WordSpacing(ws) => cur.word_spacing = ws,
                    Prop::MonoShiftPx(px) => cur.mono_shift_px = px,
                    Prop::SynthBold(v) => cur.synth_bold = v,
                    Prop::Locale(l) => cur.locale = l,
                    Prop::Features(i) => cur.features = self.features[i].as_slice(),
                    Prop::Variations(i) => cur.variations = self.variations[i].as_slice(),
                    Prop::TextWrap(v) => cur.text_wrap = v,
                }
            }
            if let Some(prev) = out.last_mut()
                && prev.range.end == a
                && same_span_fields(prev, &cur)
            {
                prev.range.end = b;
            } else {
                out.push(cur);
            }
        }
        out
    }
}

#[inline]
fn snap_boundary(text: &str, mut b: usize) -> usize {
    while b > 0 && !text.is_char_boundary(b) {
        b -= 1;
    }
    b
}

#[inline]
fn same_span_fields(a: &SpanInput<'_>, b: &SpanInput<'_>) -> bool {
    a.span_id == b.span_id
        && a.same_font_query_as(b)
        && a.same_shaping_as(b)
        && a.line_height == b.line_height
        && a.vertical_align == b.vertical_align
        && a.text_wrap == b.text_wrap
        && a.overflow_wrap == b.overflow_wrap
        && a.preserve_whitespace == b.preserve_whitespace
}

/// Builds engine [`InlineBox`] entries for pills, padded span boxes, and placed inline boxes
/// (all dimensions in device pixels) and pushes hidden-size pill overrides into `arena`.
pub(super) fn push_inline_boxes(
    arena: &mut SpanArena,
    scratch: &ShapeScratch,
    out: &mut Vec<EngineInlineBox>,
) {
    out.clear();
    for p in &scratch.pills {
        if p.stands.is_some() {
            arena.push(p.range.clone(), Prop::FontSize(HIDDEN_SIZE));
            arena.push(p.range.clone(), Prop::LineHeight(LineHeight::Absolute(0.0)));
            arena.push(p.range.clone(), Prop::LetterSpacing(0.0));
            arena.push(p.range.clone(), Prop::WordSpacing(0.0));
        }
        let bare_bit = if p.bare_icon { PILL_BARE } else { 0 };
        for (side, index, width) in [(0, p.range.start, p.lead), (1, p.range.end, p.trail)] {
            let (height, baseline) = p
                .stands
                .filter(|_| side == 0)
                .map_or((0.0, None), |(h, a)| (h, Some(a)));
            out.push(EngineInlineBox {
                id: PILL_BOX | bare_bit | (p.idx as u64) << 1 | side,
                kind: InlineBoxKind::InFlow,
                index,
                width,
                height,
                baseline,
                vertical_align: VerticalAlign::BASELINE,
            });
        }
    }
    for (i, r, lead, trail) in &scratch.padded_boxes {
        for (side, index, width) in [(0, r.start, *lead), (1, r.end, *trail)] {
            if width == 0 {
                continue;
            }
            out.push(EngineInlineBox {
                id: SPAN_BOX | (*i as u64) << 1 | side,
                kind: InlineBoxKind::InFlow,
                index,
                width: width as f32,
                height: 0.0,
                baseline: None,
                vertical_align: VerticalAlign::BASELINE,
            });
        }
    }
    for &(i, index, width, height, vertical_align, baseline) in &scratch.placed_boxes {
        out.push(EngineInlineBox {
            id: INLINE_BOX | (i as u64),
            kind: InlineBoxKind::InFlow,
            index,
            width,
            height,
            baseline,
            vertical_align: map_vertical_align(vertical_align, 1.0),
        });
    }
    out.sort_by_key(|b| b.index);
}

/// Computes the default OpenType feature list for a paragraph matching
/// `family_features::push_default_features`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_default_features(
    mono_style: bool,
    reenable_ligatures: bool,
    has_explicit_or_stripped: bool,
    features: &[parley::FontFeature],
    explicit_trak: Option<bool>,
    ligated_features: Option<&[parley::FontFeature]>,
    unligated: &[parley::FontFeature],
    predicted_family_defaults: Option<&[([u8; 4], u16)]>,
) -> Vec<Feature> {
    let Some(defaults) = predicted_family_defaults.filter(|d| !d.is_empty()) else {
        if mono_style {
            return map_features_vec(unligated);
        }
        if reenable_ligatures {
            return match ligated_features {
                Some(slice) => map_features_vec(slice),
                None => [b"liga", b"clig"]
                    .into_iter()
                    .map(|tag| Feature::new(*tag, 1))
                    .chain(features.iter().copied().map(map_feature))
                    .collect(),
            };
        }
        if has_explicit_or_stripped {
            return map_features_vec(features);
        }
        return Vec::new();
    };
    let merged = if mono_style {
        crate::fonts::family_features::merge_family_and_parley(
            defaults,
            features,
            explicit_trak,
            Some(&LIGATURES_OFF),
            &[],
        )
    } else {
        crate::fonts::family_features::merge_family_and_parley(
            defaults,
            features,
            explicit_trak,
            None,
            &[],
        )
    };
    if !mono_style && reenable_ligatures {
        let mut out = Vec::with_capacity(merged.len() + 2);
        for tag in [b"liga", b"clig"] {
            let ptag = parley::setting::Tag::new(tag);
            if !merged.iter().any(|f| f.tag == ptag) {
                out.push(Feature::new(*tag, 1));
            }
        }
        out.extend(merged.into_iter().map(map_feature));
        out
    } else {
        merged.into_iter().map(map_feature).collect()
    }
}

/// Resolves variations for `(style, size_pt, hidden_axes)` directly into `Vec<engine::Variation>`.
pub(super) fn resolve_engine_variations(
    style: TextStyle,
    size_pt: f32,
    axes: &[parley::FontVariation],
) -> Vec<Variation> {
    match resolve_variations(style, size_pt, axes) {
        (Some(one), _) => vec![map_variation(one)],
        (None, list) => map_variations_vec(&list),
    }
}

/// Pushes per-span `LineHeightMode` overrides from `flat_styles` into `arena` (device px).
#[allow(clippy::too_many_arguments)]
pub(super) fn push_span_line_height_modes(
    arena: &mut SpanArena,
    text: &str,
    flat_styles: &[SpanStyle],
    resized_ranges: &[Range<usize>],
    paragraph_mode: LineHeightMode,
    line_px: f32,
    rel_ratio: f32,
    scale: f32,
) {
    let abs_px = line_px * scale;
    for s in flat_styles {
        let Some(mode) = s.span_line_height_mode() else { continue };
        let start = (s.start() as usize).min(text.len());
        let end = (s.end() as usize).min(text.len());
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let range = start..end;
        match mode {
            LineHeightMode::Relative => {
                arena.push(range.clone(), Prop::LineHeight(LineHeight::Absolute(abs_px)));
                for rr in resized_ranges {
                    let lo = rr.start.max(range.start);
                    let hi = rr.end.min(range.end);
                    if lo < hi {
                        arena.push(lo..hi, Prop::LineHeight(LineHeight::FontSizeRelative(rel_ratio)));
                    }
                }
                if paragraph_mode == LineHeightMode::TopAligned {
                    arena.push(range, Prop::VerticalAlign(VerticalAlign::BASELINE));
                }
            }
            LineHeightMode::Absolute => {
                arena.push(range.clone(), Prop::LineHeight(LineHeight::Absolute(abs_px)));
                if paragraph_mode == LineHeightMode::TopAligned {
                    arena.push(range, Prop::VerticalAlign(VerticalAlign::BASELINE));
                }
            }
            LineHeightMode::FontMetrics => {
                arena.push(range.clone(), Prop::LineHeight(LineHeight::MetricsRelative(1.0)));
                if paragraph_mode == LineHeightMode::TopAligned {
                    arena.push(range, Prop::VerticalAlign(VerticalAlign::BASELINE));
                }
            }
            LineHeightMode::TopAligned => {
                arena.push(range.clone(), Prop::LineHeight(LineHeight::Absolute(abs_px)));
                arena.push(range, Prop::VerticalAlign(VerticalAlign::TOP));
            }
        }
    }
}

/// Pushes `no_wrap` `TextWrap(false)` ranges matching `prepare::push_no_wrap` so emergency breaks
/// under `wrap_anywhere` never split inside a no-wrap range.
pub(super) fn push_no_wrap_props(arena: &mut SpanArena, text: &str, no_wrap: &[(usize, usize)]) {
    for &(start, end) in no_wrap {
        let last_rel = crate::segmenter::prev_grapheme_boundary(&text[start..end], end - start);
        if last_rel > 0 {
            arena.push(start..start + last_rel, Prop::TextWrap(false));
        }
    }
}

/// Maps `Span` / `SpanStyle` / pass-override properties into `arena`.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_span_props(
    arena: &mut SpanArena,
    fonts: &FontCollection,
    aliases: &FamilyAliases,
    text: &str,
    spans: &[Span],
    style: TextStyle,
    scale: f32,
    line_height_mode: LineHeightMode,
    rel_ratio: f32,
    mono_stack_idx: Option<usize>,
    mono_feats_idx: Option<usize>,
    base_axes: &[parley::FontVariation],
    base_spacing: f32,
    mono_style: bool,
    corrected: bool,
    scratch: &ShapeScratch,
) {
    let span_range = |s: &Span| (s.start as usize).min(text.len())..(s.end as usize).min(text.len());
    let mut layout_span = 0u32;
    for (i, s) in spans.iter().enumerate() {
        if !(s.start < s.end && s.affects_layout()) {
            continue;
        }
        layout_span = layout_span.saturating_add(1);
        let r = span_range(s);
        if r.is_empty() {
            continue;
        }
        if layout_span <= crate::layout::mono_cells::INK_SPAN_MASK {
            arena.push(r.clone(), Prop::SpanId(layout_span));
        }
        if s.mono {
            if let Some(fi) = mono_stack_idx {
                arena.push(r.clone(), Prop::Families(fi));
            }
            if let Some(fi) = mono_feats_idx {
                arena.push(r.clone(), Prop::Features(fi));
            }
        }
        if let Some(w) = s.weight {
            arena.push(r.clone(), Prop::Weight(FontWeight::new(w)));
        }
        if s.italic {
            arena.push(r.clone(), Prop::FontStyle(FontStyle::Italic));
        }
        if let Some(sz) = s.size {
            arena.push(r.clone(), Prop::FontSize(sz * scale));
            if line_height_mode == LineHeightMode::Relative {
                arena.push(r.clone(), Prop::LineHeight(LineHeight::FontSizeRelative(rel_ratio)));
            }
        }
        let resized = s.size.is_some() && style.optical_size == rune_core::tok::OpticalSize::Auto;
        let axes = scratch
            .span_axes
            .get(i)
            .and_then(Option::as_deref)
            .unwrap_or(base_axes);
        if resized || axes != base_axes {
            let vars = resolve_engine_variations(style, s.size.unwrap_or(style.size), axes);
            let vi = arena.intern_variations(vars);
            arena.push(r.clone(), Prop::Variations(vi));
        }
        if let Some((v, _)) = scratch.span_spacing.get(i).copied().flatten()
            && v != base_spacing
        {
            arena.push(r.clone(), Prop::LetterSpacing(v * scale));
        }
    }

    for (range, stack) in &scratch.resolved_styles.families {
        let fi = arena.intern_families(resolve_family_stack(fonts, aliases, stack));
        arena.push(range.clone(), Prop::Families(fi));
    }
    for (range, feats) in &scratch.resolved_styles.features {
        let mut mapped = Vec::with_capacity(feats.len() + 2);
        if !mono_style && style.tracking == 0.0 && corrected {
            for tag in [b"liga", b"clig"] {
                let ptag = parley::setting::Tag::new(tag);
                if !feats.iter().any(|f| f.tag == ptag) {
                    mapped.push(Feature::new(*tag, 1));
                }
            }
        }
        mapped.extend(feats.iter().copied().map(map_feature));
        let fi = arena.intern_features(mapped);
        arena.push(range.clone(), Prop::Features(fi));
    }
}