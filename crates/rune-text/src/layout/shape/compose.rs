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
use crate::layout::span::{LIGATURES_OFF, LIGATURES_ON};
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
    out.into_shared()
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
    pub(super) features: Vec<InlineFeatures>,
    pub(super) variations: Vec<ResolvedVariations>,
    pub(super) props: Vec<(Range<usize>, Prop)>,
}

impl SpanArena {
    pub(super) fn clear(&mut self) {
        self.families.clear();
        self.features.clear();
        self.variations.clear();
        self.props.clear();
    }

    /// Clears all arena vectors (dropping spilled inner vectors and heap family stacks) and caps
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
                FamilyStack::Shared { items, .. } => {
                    items.len() * std::mem::size_of::<crate::fonts::collection::FamilyId>()
                }
            })
            .sum();
        let feature_heap: usize = self.features.iter().map(InlineFeatures::heap_bytes).sum();
        let variation_heap: usize = self.variations.iter().map(ResolvedVariations::heap_bytes).sum();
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
    pub(super) fn intern_features(&mut self, feats: InlineFeatures) -> usize {
        let idx = self.features.len();
        self.features.push(feats);
        idx
    }

    #[inline]
    pub(super) fn intern_variations(&mut self, vars: ResolvedVariations) -> usize {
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
        let (mut cuts_sorted, mut prev_cut) = (true, 0usize);
        let (mut events_sorted, mut prev_start) = (true, 0usize);
        // Pre-snap and sort `(start, end, prop_idx)` by `start` so the sweep advances linearly.
        events.reserve(self.props.len());
        for (idx, (r, _)) in self.props.iter().enumerate() {
            let s = snap_boundary(text, r.start.min(len));
            let e = snap_boundary(text, r.end.min(len));
            if s < e {
                if events.is_empty() || s != prev_start || e != prev_cut {
                    cuts_sorted &= s >= prev_cut;
                    events_sorted &= s >= prev_start;
                    (prev_cut, prev_start) = (e, s);
                    if cuts.last() != Some(&s) { cuts.push(s); }
                    cuts.push(e);
                }
                events.push((s, e, idx));
            }
        }
        if events.is_empty() {
            return Vec::new();
        }
        if cuts.last() != Some(&len) { cuts.push(len); }
        if !cuts_sorted {
            rune_core::sort::sort_usize(cuts);
            cuts.dedup();
        }
        if !events_sorted {
            rune_core::sort::small_sort_unstable_by(events, |&(sa, _, ia), &(sb, _, ib)| (sa, ia) < (sb, ib));
        }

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
            let mut cur = SpanInput { range: a..b, families: FamilyStack::new(), ..*default_span };
            let mut fam_override = None;
            for &(idx, _) in active.iter() {
                match self.props[idx].1 {
                    Prop::SpanId(id) => cur.span_id = id,
                    Prop::Families(i) => fam_override = Some(i),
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
            let fam_ref = fam_override.map_or(&default_span.families, |i| &self.families[i]);
            if let Some(prev) = out.last_mut()
                && prev.range.end == a
                && same_span_fields_with_family(prev, &cur, fam_ref)
            {
                prev.range.end = b;
            } else {
                cur.families = fam_ref.clone();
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
fn same_span_fields_with_family(a: &SpanInput<'_>, b: &SpanInput<'_>, b_families: &FamilyStack) -> bool {
    a.span_id == b.span_id
        && a.attributes() == b.attributes() && &a.families == b_families
        && a.same_shaping_as(b)
        && a.line_height == b.line_height
        && a.vertical_align == b.vertical_align
        && a.text_wrap == b.text_wrap
        && a.overflow_wrap == b.overflow_wrap
        && a.preserve_whitespace == b.preserve_whitespace
}

#[cfg(test)]
#[inline]
fn same_span_fields(a: &SpanInput<'_>, b: &SpanInput<'_>) -> bool {
    same_span_fields_with_family(a, b, &b.families)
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

const INLINE_FEATURES_CAP: usize = 6;
const EMPTY_FEATURE: Feature = Feature::new([0; 4], 0);

/// Stack-inline (`<= 6` entries) or heap OpenType feature list, avoiding per-span `Vec<Feature>`
/// allocations for common monospace, inline-code, and override spans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InlineFeatures {
    Empty,
    Inline {
        buf: [Feature; INLINE_FEATURES_CAP],
        len: u8,
    },
    Heap(Vec<Feature>),
}

impl InlineFeatures {
    #[inline]
    pub(super) fn from_slice(slice: &[Feature]) -> Self {
        if slice.is_empty() {
            Self::Empty
        } else if slice.len() <= INLINE_FEATURES_CAP {
            let mut buf = [EMPTY_FEATURE; INLINE_FEATURES_CAP];
            buf[..slice.len()].copy_from_slice(slice);
            Self::Inline {
                buf,
                len: slice.len() as u8,
            }
        } else {
            Self::Heap(slice.to_vec())
        }
    }

    pub(super) fn from_slice_with_ligatures(feats: &[Feature], reenable: bool) -> Self {
        let mut out = Self::Empty;
        if reenable {
            for feat in LIGATURES_ON {
                if !feats.iter().any(|f| f.tag == feat.tag) {
                    out.push(feat);
                }
            }
        }
        out.extend_from_slice(feats);
        out
    }

    #[inline]
    fn push(&mut self, feat: Feature) {
        self.extend_from_slice(std::slice::from_ref(&feat));
    }

    fn extend_from_slice(&mut self, slice: &[Feature]) {
        if slice.is_empty() {
            return;
        }
        match self {
            Self::Empty => *self = Self::from_slice(slice),
            Self::Inline { buf, len } if usize::from(*len) + slice.len() <= INLINE_FEATURES_CAP => {
                let cur = usize::from(*len);
                buf[cur..cur + slice.len()].copy_from_slice(slice);
                *len = (cur + slice.len()) as u8;
            }
            Self::Inline { buf, len } => {
                let mut vec = Vec::with_capacity(usize::from(*len) + slice.len());
                vec.extend_from_slice(&buf[..usize::from(*len)]);
                vec.extend_from_slice(slice);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.extend_from_slice(slice),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Feature] {
        match self {
            Self::Empty => &[],
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::Inline { .. } => 0,
            Self::Heap(vec) => vec_heap_bytes(vec),
        }
    }
}

/// Borrowed, stack-inline (`<= 6` entries), or heap paragraph-default OpenType feature list,
/// avoiding per-paragraph `.to_vec()` clones on cold shapes.
#[derive(Debug)]
pub(super) enum ResolvedDefaultFeatures<'a> {
    Empty,
    Borrowed(&'a [Feature]),
    Inline {
        buf: [Feature; INLINE_FEATURES_CAP],
        len: u8,
    },
    Heap(Vec<Feature>),
}

impl<'a> ResolvedDefaultFeatures<'a> {
    #[inline]
    fn borrowed(slice: &'a [Feature]) -> Self {
        if slice.is_empty() {
            Self::Empty
        } else {
            Self::Borrowed(slice)
        }
    }

    #[inline]
    fn from_inline(feats: InlineFeatures) -> Self {
        match feats {
            InlineFeatures::Empty => Self::Empty,
            InlineFeatures::Inline { buf, len } => Self::Inline { buf, len },
            InlineFeatures::Heap(vec) => Self::Heap(vec),
        }
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[Feature] {
        match self {
            Self::Empty => &[],
            Self::Borrowed(slice) => slice,
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    #[inline]
    pub(super) fn into_boxed_slice(self) -> Box<[Feature]> {
        match self {
            Self::Empty => Box::default(),
            Self::Borrowed(s) if s.is_empty() => Box::default(),
            Self::Borrowed(s) => Box::from(s),
            Self::Inline { buf, len } => Box::from(&buf[..usize::from(len)]),
            Self::Heap(v) if v.is_empty() => Box::default(),
            Self::Heap(v) => v.into_boxed_slice(),
        }
    }
}

/// Computes the default OpenType feature list for a paragraph matching
/// `family_features::push_default_features`, borrowing input slices when unchanged.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_default_features<'a>(
    mono_style: bool,
    reenable_ligatures: bool,
    has_explicit_or_stripped: bool,
    features: &'a [Feature],
    explicit_trak: Option<bool>,
    ligated_features: Option<&'a [Feature]>,
    unligated: &'a [Feature],
    predicted_family_defaults: Option<&[([u8; 4], u16)]>,
) -> ResolvedDefaultFeatures<'a> {
    let Some(defaults) = predicted_family_defaults.filter(|d| !d.is_empty()) else {
        if mono_style {
            return ResolvedDefaultFeatures::borrowed(unligated);
        }
        if reenable_ligatures {
            return match ligated_features {
                Some(slice) => ResolvedDefaultFeatures::borrowed(slice),
                None => {
                    let mut out = InlineFeatures::from_slice(&LIGATURES_ON);
                    out.extend_from_slice(features);
                    ResolvedDefaultFeatures::from_inline(out)
                }
            };
        }
        if has_explicit_or_stripped {
            return ResolvedDefaultFeatures::borrowed(features);
        }
        return ResolvedDefaultFeatures::Empty;
    };
    let mono_off = mono_style.then_some(LIGATURES_OFF.as_slice());
    let merged = crate::fonts::family_features::merge_family_features(
        defaults, features, explicit_trak, mono_off, &[],
    );
    if !mono_style && reenable_ligatures {
        if LIGATURES_ON.iter().any(|l| !merged.iter().any(|f| f.tag == l.tag)) {
            ResolvedDefaultFeatures::from_inline(InlineFeatures::from_slice_with_ligatures(
                &merged, true,
            ))
        } else {
            ResolvedDefaultFeatures::Heap(merged)
        }
    } else if merged.is_empty() {
        ResolvedDefaultFeatures::Empty
    } else {
        ResolvedDefaultFeatures::Heap(merged)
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
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::One(_) => 0,
            Self::Many(list) => vec_heap_bytes(list),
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
            let vi = arena.intern_variations(vars);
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
    let reenable = !mono_style && style.tracking == 0.0 && corrected;
    for (range, feats) in &scratch.resolved_styles.features {
        let fi = arena.intern_features(InlineFeatures::from_slice_with_ligatures(feats, reenable));
        arena.push(range.clone(), Prop::Features(fi));
    }
    for &(ref range, lang) in &scratch.resolved_styles.locales {
        arena.push(range.clone(), Prop::Locale(Some(lang)));
    }
}

#[cfg(test)]
#[path = "compose_tests.rs"]
mod tests;
