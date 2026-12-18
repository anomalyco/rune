//! Direct `SpanInput` sweep-line compositor converting Rune's [`ShapeScratch`] and pass overrides
//! into first-party [`crate::engine::SpanInput`]s and [`crate::engine::InlineBox`]es with zero
//! builder allocations on plain text.

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::fonts::css::FontFamilyName;
use rune_core::tok::TextStyle;

use crate::engine::{
    FamilyStack, Feature, InlineBox as EngineInlineBox, InlineBoxKind, LineHeight,
    SpanInput, Variation, VerticalAlign,
};
use crate::fonts::aliases::FamilyAliases;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{FontStyle, FontWeight, Language};
use crate::layout::shape_styles::{ShapeScratch, resolve_variations};
use crate::layout::span::LIGATURES_OFF;
use crate::{HIDDEN_SIZE, LineHeightMode, PILL_BARE, PILL_BOX, SPAN_BOX, Span, SpanStyle};


fn push_resolved_family(
    fonts: &FontCollection,
    aliases: &FamilyAliases,
    fam: &FontFamilyName<'_>,
    out: &mut FamilyStack,
) {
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
            for id in fonts.generic_families(*g) {
                if !out.as_slice().contains(&id) {
                    out.push(id);
                }
            }
        }
    }
}

/// Resolves a CSS family list into a stack-inline [`FamilyStack`] (`[FamilyId; 8]`), treating all
/// resolved entries as explicit.
pub(crate) fn resolve_family_stack(
    fonts: &FontCollection,
    aliases: &FamilyAliases,
    stack: &[FontFamilyName<'_>],
) -> FamilyStack {
    resolve_family_stack_split(fonts, aliases, stack, stack.len())
}

/// Like [`resolve_family_stack`], marking IDs introduced by the leading `primary_len` raw entries
/// (captured when `stack` was constructed) as explicit and the remaining fallback tail as
/// non-explicit so CJK script fallbacks run ahead of symbol/math tails while explicit duplicates
/// stay explicit.
pub(crate) fn resolve_family_stack_split(
    fonts: &FontCollection,
    aliases: &FamilyAliases,
    stack: &[FontFamilyName<'_>],
    primary_len: usize,
) -> FamilyStack {
    let split = primary_len.min(stack.len());
    let mut out = FamilyStack::new();
    for fam in &stack[..split] {
        push_resolved_family(fonts, aliases, fam, &mut out);
    }
    let explicit = out.len();
    for fam in &stack[split..] {
        push_resolved_family(fonts, aliases, fam, &mut out);
    }
    out.set_explicit_len(explicit);
    out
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

#[inline]
fn clear_vec_bounded<T>(v: &mut Vec<T>, cap_limit: usize) {
    v.clear();
    if v.capacity() > cap_limit {
        v.shrink_to(cap_limit);
    }
}

#[inline]
fn vec_heap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

/// Reusable sweep-line buffers for [`SpanArena::compose_with_scratch`], kept separate from
/// [`SpanArena`] so `SpanInput<'a>` outputs borrow only the arena.
#[derive(Default)]
pub(in crate::layout) struct ComposeScratch {
    pub(super) cuts: Vec<usize>,
    pub(super) events: Vec<(usize, usize, usize)>,
    pub(super) active: Vec<(usize, usize)>,
}

impl ComposeScratch {
    /// Clears all sweep-line vectors and caps retained capacities to `cap_limit`.
    #[inline]
    pub(in crate::layout) fn clear_bounded(&mut self, cap_limit: usize) {
        clear_vec_bounded(&mut self.cuts, cap_limit);
        clear_vec_bounded(&mut self.events, cap_limit);
        clear_vec_bounded(&mut self.active, cap_limit);
    }

    pub(in crate::layout) fn heap_bytes(&self) -> usize {
        vec_heap_bytes(&self.cuts)
            .saturating_add(vec_heap_bytes(&self.events))
            .saturating_add(vec_heap_bytes(&self.active))
    }

    #[cfg(test)]
    pub(in crate::layout) fn total_capacity(&self) -> usize {
        self.cuts.capacity() + self.events.capacity() + self.active.capacity()
    }
}

/// Sweep-line property compositor backing owned feature/variation/family arenas for one shape pass.
#[derive(Default)]
pub(in crate::layout) struct SpanArena {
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

    /// Clears all arena vectors (dropping interned inner vectors and heap family stacks) and caps
    /// retained outer capacities to `cap_limit`.
    #[inline]
    pub(in crate::layout) fn clear_bounded(&mut self, cap_limit: usize) {
        clear_vec_bounded(&mut self.families, cap_limit);
        clear_vec_bounded(&mut self.features, cap_limit);
        clear_vec_bounded(&mut self.variations, cap_limit);
        clear_vec_bounded(&mut self.props, cap_limit);
    }

    pub(in crate::layout) fn heap_bytes(&self) -> usize {
        let family_heap: usize = self
            .families
            .iter()
            .map(|f| match f {
                FamilyStack::Inline { .. } => 0,
                FamilyStack::Heap { items, .. } => vec_heap_bytes(items),
            })
            .sum();
        let feature_heap: usize = self.features.iter().map(vec_heap_bytes).sum();
        let variation_heap: usize = self.variations.iter().map(vec_heap_bytes).sum();
        vec_heap_bytes(&self.families)
            .saturating_add(family_heap)
            .saturating_add(vec_heap_bytes(&self.features))
            .saturating_add(feature_heap)
            .saturating_add(vec_heap_bytes(&self.variations))
            .saturating_add(variation_heap)
            .saturating_add(vec_heap_bytes(&self.props))
    }

    #[cfg(test)]
    pub(in crate::layout) fn total_capacity(&self) -> usize {
        self.families.capacity()
            + self.features.capacity()
            + self.variations.capacity()
            + self.props.capacity()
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
        self.compose_with_scratch(&mut ComposeScratch::default(), text, default_span)
    }

    /// Like [`Self::compose`], reusing caller-supplied `scratch` sweep-line buffers across passes
    /// without tying the scratch borrow to the returned `SpanInput<'a>` slices.
    pub(super) fn compose_with_scratch<'a>(
        &'a self,
        scratch: &mut ComposeScratch,
        text: &str,
        default_span: &SpanInput<'a>,
    ) -> Vec<SpanInput<'a>> {
        scratch.cuts.clear();
        scratch.events.clear();
        scratch.active.clear();
        if self.props.is_empty() || text.is_empty() {
            return Vec::new();
        }
        let len = text.len();
        let cuts = &mut scratch.cuts;
        let events = &mut scratch.events;
        let active = &mut scratch.active;
        cuts.reserve(2 + self.props.len() * 2);
        cuts.push(0);
        cuts.push(len);
        // Pre-snap and sort `(start, end, prop_idx)` by `start` so the sweep advances linearly.
        events.reserve(self.props.len());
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
        rune_core::sort::sort_usize(cuts);
        cuts.dedup();
        rune_core::sort::small_sort_unstable_by(events, |&(sa, _, ia), &(sb, _, ib)| (sa, ia) < (sb, ib));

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
            for &(idx, _) in active.iter() {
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
        let glue = !p.bare_icon && p.stands.is_none();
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
                keep_with_prev: glue && side == 1,
                keep_with_next: glue && side == 0,
                transparent_break: false,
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
                keep_with_prev: false,
                keep_with_next: false,
                transparent_break: false,
            });
        }
    }
    out.extend_from_slice(&scratch.placed_boxes);
    rune_core::sort::sort_by_u64_key_stable(out, |b| b.index as u64);
}

/// Computes the default OpenType feature list for a paragraph matching
/// `family_features::push_default_features`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_default_features(
    mono_style: bool,
    reenable_ligatures: bool,
    has_explicit_or_stripped: bool,
    features: &[Feature],
    explicit_trak: Option<bool>,
    ligated_features: Option<&[Feature]>,
    unligated: &[Feature],
    predicted_family_defaults: Option<&[([u8; 4], u16)]>,
) -> Vec<Feature> {
    let Some(defaults) = predicted_family_defaults.filter(|d| !d.is_empty()) else {
        if mono_style {
            return unligated.to_vec();
        }
        if reenable_ligatures {
            return match ligated_features {
                Some(slice) => slice.to_vec(),
                None => [b"liga", b"clig"]
                    .into_iter()
                    .map(|tag| Feature::new(*tag, 1))
                    .chain(features.iter().copied())
                    .collect(),
            };
        }
        if has_explicit_or_stripped {
            return features.to_vec();
        }
        return Vec::new();
    };
    let merged = if mono_style {
        crate::fonts::family_features::merge_family_features(
            defaults,
            features,
            explicit_trak,
            Some(&LIGATURES_OFF),
            &[],
        )
    } else {
        crate::fonts::family_features::merge_family_features(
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
            if !merged.iter().any(|f| f.tag == *tag) {
                out.push(Feature::new(*tag, 1));
            }
        }
        out.extend(merged);
        out
    } else {
        merged
    }
}

/// Stack-inline (`<= 1` setting, e.g. `opsz`) or heap variation list, avoiding `vec![opsz]` on
/// every cold shape with `OpticalSize::Auto`.
pub(super) enum ResolvedVariations {
    Empty,
    One([Variation; 1]),
    Many(Vec<Variation>),
}

impl ResolvedVariations {
    #[inline]
    pub(super) fn as_slice(&self) -> &[Variation] {
        match self {
            Self::Empty => &[],
            Self::One(one) => one,
            Self::Many(list) => list.as_slice(),
        }
    }

    #[inline]
    pub(super) fn into_vec(self) -> Vec<Variation> {
        match self {
            Self::Empty => Vec::new(),
            Self::One([one]) => vec![one],
            Self::Many(list) => list,
        }
    }
}

/// Resolves variations for `(style, size_pt, hidden_axes)` without heap allocation on the common
/// single-`opsz` path.
pub(super) fn resolve_engine_variations(
    style: TextStyle,
    size_pt: f32,
    axes: &[Variation],
) -> ResolvedVariations {
    match resolve_variations(style, size_pt, axes) {
        (Some(one), _) => ResolvedVariations::One([one]),
        (None, list) if list.is_empty() => ResolvedVariations::Empty,
        (None, list) => ResolvedVariations::Many(list),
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
    base_axes: &[Variation],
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
            let vi = arena.intern_variations(vars.into_vec());
            arena.push(r.clone(), Prop::Variations(vi));
        }
        if let Some((v, _)) = scratch.span_spacing.get(i).copied().flatten()
            && v != base_spacing
        {
            arena.push(r.clone(), Prop::LetterSpacing(v * scale));
        }
    }

    for (i, (range, stack)) in scratch.resolved_styles.families.iter().enumerate() {
        let primary_len = scratch.resolved_styles.family_primary_lens.get(i).copied().unwrap_or(stack.len());
        let fi = arena.intern_families(resolve_family_stack_split(fonts, aliases, stack, primary_len));
        arena.push(range.clone(), Prop::Families(fi));
    }
    for (range, feats) in &scratch.resolved_styles.features {
        let mut mapped = Vec::with_capacity(feats.len() + 2);
        if !mono_style && style.tracking == 0.0 && corrected {
            for tag in [b"liga", b"clig"] {
                if !feats.iter().any(|f| f.tag == *tag) {
                    mapped.push(Feature::new(*tag, 1));
                }
            }
        }
        mapped.extend_from_slice(feats);
        let fi = arena.intern_features(mapped);
        arena.push(range.clone(), Prop::Features(fi));
    }
    for &(ref range, lang) in &scratch.resolved_styles.locales {
        arena.push(range.clone(), Prop::Locale(Some(lang)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::collection::FamilyId;
    use crate::layout::shape_styles::{DIRTY_ARENA, DIRTY_CUTS};

    fn assert_spans_eq(got: &[SpanInput<'_>], expected: &[SpanInput<'_>]) {
        assert_eq!(got.len(), expected.len(), "span count mismatch");
        for (i, (a, b)) in got.iter().zip(expected.iter()).enumerate() {
            assert_eq!(a.range, b.range, "range mismatch at {i}");
            assert!(same_span_fields(a, b), "fields mismatch at {i}: {a:?} != {b:?}");
        }
    }

    #[test]
    fn compose_with_scratch_matches_fresh_across_passes() {
        let mut arena = SpanArena::default();
        let mut scratch = ComposeScratch::default();
        let default_span = SpanInput::plain(FamilyStack::new(), 14.0);

        // Pass 1: overlapping spans, features, variations, family stack, and mid-char snap.
        let text1 = "hello café world!";
        let fam = arena.intern_families(FamilyStack::from_slice(&[FamilyId::new(3)]));
        let feats_a = arena.intern_features(vec![Feature::new(*b"tnum", 1)]);
        let feats_b = arena.intern_features(vec![Feature::new(*b"ss01", 1), Feature::new(*b"liga", 0)]);
        let vars_a = arena.intern_variations(vec![Variation::new(*b"opsz", 18.0)]);
        let vars_b = arena.intern_variations(vec![Variation::new(*b"wght", 650.0)]);
        arena.push(0..12, Prop::SpanId(1));
        arena.push(2..15, Prop::Weight(FontWeight::new(700.0)));
        arena.push(4..10, Prop::Families(fam));
        arena.push(0..8, Prop::Features(feats_a));
        arena.push(6..14, Prop::Features(feats_b));
        arena.push(3..11, Prop::Variations(vars_a));
        arena.push(9..17, Prop::Variations(vars_b));
        arena.push(10..15, Prop::LetterSpacing(0.5));
        let got1 = arena.compose_with_scratch(&mut scratch, text1, &default_span);
        let exp1 = arena.compose(text1, &default_span);
        assert!(!got1.is_empty());
        assert_spans_eq(&got1, &exp1);
        drop(got1);
        drop(exp1);

        // Pass 2: smaller pass reuses existing capacity without leaking pass-1 entries.
        let cuts_cap = scratch.cuts.capacity();
        let events_cap = scratch.events.capacity();
        assert!(cuts_cap > 0 && events_cap > 0);
        arena.clear();
        arena.push(1..4, Prop::FontStyle(FontStyle::Italic));
        let got2 = arena.compose_with_scratch(&mut scratch, "short", &default_span);
        let exp2 = arena.compose("short", &default_span);
        assert_eq!(got2.len(), 1);
        assert_eq!(got2[0].range, 1..4);
        assert_spans_eq(&got2, &exp2);
        assert_eq!(scratch.cuts.capacity(), cuts_cap);
        assert_eq!(scratch.events.capacity(), events_cap);
        drop(got2);
        drop(exp2);

        // Pass 3: overlapping nested retry overrides with later-push-wins precedence, plus empty.
        arena.clear();
        let f1 = arena.intern_features(vec![Feature::new(*b"kern", 1)]);
        let f2 = arena.intern_features(vec![Feature::new(*b"liga", 1), Feature::new(*b"clig", 1)]);
        let v1 = arena.intern_variations(vec![Variation::new(*b"opsz", 14.0)]);
        let v2 = arena.intern_variations(vec![Variation::new(*b"opsz", 24.0)]);
        arena.push(0..16, Prop::Features(f1));
        arena.push(0..16, Prop::Variations(v1));
        arena.push(4..12, Prop::Features(f2));
        arena.push(8..16, Prop::Variations(v2));
        arena.push(0..8, Prop::LineHeight(LineHeight::Absolute(20.0)));
        let got3 = arena.compose_with_scratch(&mut scratch, "0123456789abcdef", &default_span);
        let exp3 = arena.compose("0123456789abcdef", &default_span);
        assert_spans_eq(&got3, &exp3);
        drop(got3);
        drop(exp3);

        assert!(arena.compose_with_scratch(&mut scratch, "", &default_span).is_empty());
        assert!(scratch.cuts.is_empty() && scratch.events.is_empty() && scratch.active.is_empty());
        arena.clear();
        arena.push(100..120, Prop::SynthBold(true));
        assert!(arena.compose_with_scratch(&mut scratch, "abc", &default_span).is_empty());
    }

    #[test]
    fn clear_bounded_drops_entries_and_shrinks_oversized_buffers() {
        const CAP: usize = 256;
        let mut arena = SpanArena::default();
        let mut scratch = ComposeScratch::default();
        let text = "a".repeat(400);
        for i in 0..320usize {
            let mut stack = FamilyStack::new();
            let count = if i == 0 { 10 } else { 1 };
            for k in 0..count {
                stack.push(FamilyId::new(k as u32 + 1));
            }
            let fi = arena.intern_families(stack);
            let fe = arena.intern_features(vec![Feature::new(*b"tnum", 1); 4]);
            let va = arena.intern_variations(vec![Variation::new(*b"opsz", 14.0 + i as f32); 2]);
            arena.push(0..(i + 1), Prop::Families(fi));
            arena.push(i..(i + 2), Prop::Features(fe));
            arena.push(i..(i + 3), Prop::Variations(va));
        }
        let default_span = SpanInput::plain(FamilyStack::new(), 14.0);
        let out = arena.compose_with_scratch(&mut scratch, &text, &default_span);
        assert!(!out.is_empty());
        drop(out);

        assert!(arena.families.capacity() > CAP);
        assert!(arena.features.capacity() > CAP);
        assert!(arena.variations.capacity() > CAP);
        assert!(arena.props.capacity() > CAP);
        assert!(scratch.cuts.capacity() > CAP);
        assert!(scratch.events.capacity() > CAP);
        assert!(scratch.active.capacity() > CAP);

        let arena_bytes_before = arena.heap_bytes();
        let scratch_bytes_before = scratch.heap_bytes();
        arena.clear_bounded(CAP);
        scratch.clear_bounded(CAP);

        assert!(arena.families.is_empty() && arena.families.capacity() <= CAP);
        assert!(arena.features.is_empty() && arena.features.capacity() <= CAP);
        assert!(arena.variations.is_empty() && arena.variations.capacity() <= CAP);
        assert!(arena.props.is_empty() && arena.props.capacity() <= CAP);
        assert!(scratch.cuts.is_empty() && scratch.cuts.capacity() <= CAP);
        assert!(scratch.events.is_empty() && scratch.events.capacity() <= CAP);
        assert!(scratch.active.is_empty() && scratch.active.capacity() <= CAP);
        assert!(arena.heap_bytes() < arena_bytes_before);
        assert!(scratch.heap_bytes() < scratch_bytes_before);

        let retained_props = arena.props.capacity();
        let retained_cuts = scratch.cuts.capacity();
        arena.clear_bounded(CAP);
        scratch.clear_bounded(CAP);
        assert_eq!(arena.props.capacity(), retained_props);
        assert_eq!(scratch.cuts.capacity(), retained_cuts);
    }

    #[test]
    fn shape_scratch_dirty_arena_and_cuts_clear_bounded() {
        let mut s = ShapeScratch::default();
        s.arena.props.reserve(300);
        s.arena.push(0..4, Prop::SynthBold(true));
        s.compose.cuts.extend(0..300usize);
        for i in 0..300u64 {
            s.engine_boxes.push(EngineInlineBox {
                id: i,
                kind: InlineBoxKind::InFlow,
                index: i as usize,
                width: 8.0,
                height: 8.0,
                baseline: None,
                vertical_align: VerticalAlign::BASELINE,
                keep_with_prev: false,
                keep_with_next: false,
                transparent_break: false,
            });
        }
        s.cuts.extend(0..300usize);
        s.dirty |= DIRTY_ARENA | DIRTY_CUTS;
        s.clear_for_reuse();
        assert_eq!(s.dirty, 0);
        assert!(s.arena.props.is_empty() && s.arena.props.capacity() <= 256);
        assert!(s.compose.cuts.is_empty() && s.compose.cuts.capacity() <= 256);
        assert!(s.engine_boxes.is_empty() && s.engine_boxes.capacity() <= 256);
        assert!(s.cuts.is_empty() && s.cuts.capacity() <= 256);
    }
}
