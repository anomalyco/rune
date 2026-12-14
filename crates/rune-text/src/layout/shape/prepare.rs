//! Prepare per-run spacing, font routing, and embedded boxes for cold shaping.
use crate::layout::shape_styles::{
    DIRTY_PLACED_BOXES, DIRTY_SPAN_AXES, DIRTY_SPAN_SPACING, DIRTY_STACKS,
};
use super::*;

/// Single-pass byte classification of source text at the top of `layout_with_scratch`, avoiding
/// redundant full-string ASCII / tab / newline scans across PUA, zero-spacing, script, route,
/// language, fallback, symbol-spacing, and mono-quantization gates.
#[derive(Clone, Copy)]
pub(crate) struct TextScanFlags {
    pub(crate) is_ascii: bool,
    pub(crate) has_ctrl: bool,
    pub(crate) first_tab: Option<usize>,
    pub(crate) has_newline: bool,
    pub(crate) has_para_break: bool,
    pub(crate) may_have_cjk_lang: bool,
    pub(crate) may_have_guarded_symbol: bool,
}

impl TextScanFlags {
    #[inline]
    pub(crate) fn scan(text: &str) -> Self {
        let bytes = text.as_bytes();
        let (mut non_ascii, mut has_ctrl, mut first_tab) = (0u8, false, None);
        let (mut has_newline, mut has_para_sep) = (false, false);
        let (mut may_have_cjk_lang, mut may_have_guarded_symbol) = (false, false);
        for (i, &b) in bytes.iter().enumerate() {
            non_ascii |= b & 0x80;
            if b < 0x20 || b == 0x7F {
                match b {
                    b'\t' => { let _ = first_tab.get_or_insert(i); }
                    b'\n' | b'\r' => has_newline = true,
                    _ => has_ctrl = true,
                }
            } else if b >= 0xE1 {
                if b == 0xE2 {
                    if let Some(&b1) = bytes.get(i + 1) {
                        if b1 == 0x83 || (0x86..=0xAB).contains(&b1) {
                            may_have_guarded_symbol = true;
                        } else if b1 == 0x80 && bytes.get(i + 2) == Some(&0xA9) {
                            has_para_sep = true;
                        }
                    }
                } else if b <= 0xEF || (b == 0xF0 && bytes.get(i + 1).is_some_and(|&b1| b1 >= 0xA0)) {
                    may_have_cjk_lang = true;
                }
            }
        }
        Self {
            is_ascii: non_ascii == 0, has_ctrl, first_tab, has_newline,
            has_para_break: has_newline || has_para_sep, may_have_cjk_lang, may_have_guarded_symbol,
        }
    }
}

/// Resolves the paragraph's default language and (for multi-paragraph text that may contain CJK
/// scripts) fills `scratch.lang_overrides` in place without per-call heap allocations.
pub(super) fn resolve_paragraph_languages(
    text: &str,
    chosen: Option<parley::fontique::Language>,
    scan: TextScanFlags,
    scratch: &mut ShapeScratch,
) -> Option<parley::fontique::Language> {
    if !scan.may_have_cjk_lang {
        return chosen;
    }
    if !scan.has_para_break {
        return language::of_text_non_ascii(text, chosen);
    }
    let lang = language::paragraph_languages_into(text, chosen, &mut scratch.lang_overrides);
    if !scratch.lang_overrides.is_empty() {
        scratch.dirty |= crate::layout::shape_styles::DIRTY_LANG_OVERRIDES;
    }
    lang
}

impl TextSystem {
    /// Single-pass check that a plain-ASCII, span-free layout uses one face with no `trak`, no
    /// optical-scale correction, and no family feature override so pre-`align` post-passes can be
    /// skipped. (`layout_has_notdef` still runs after `align` so GSUB `.notdef` is never missed.)
    pub(super) fn plain_ascii_single_face_clean(
        &mut self,
        layout: &Layout<Ink>,
        predicted_family_feats: Option<&[([u8; 4], u16)]>,
        has_ctrl: bool,
    ) -> bool {
        if has_ctrl { return false; }
        let mut single: Option<(u64, u32, parley::fontique::Blob<u8>)> = None;
        for line in layout.lines() {
            for run in line.runs() {
                if run.font_size() <= 0.0 || crate::is_hidden_size(run.font_size()) { return false; }
                let f = run.font();
                match &single {
                    Some((id, idx, _)) if *id == f.data.id() && *idx == f.index => {}
                    Some(_) => return false,
                    None => single = Some((f.data.id(), f.index, f.data.clone())),
                }
            }
        }
        let Some((_, index, blob)) = single else { return false };
        if self.traks.has_trak(&blob, index)
            || crate::fonts::optical_scale::scale_for_font(&blob, index).is_some()
        {
            return false;
        }
        self.family_features.is_empty()
            || self.face_family_features(&blob, index).as_deref().unwrap_or(&[])
                == predicted_family_feats.unwrap_or(&[])
    }
    /// Checks whether any shaped run requires `exact_spacings` (an AAT `trak` table or a
    /// zero-size run with non-zero `base_spacing`), caching the last face ID across lines so
    /// single-font wrapped paragraphs avoid `Rc<Trak>` clones and per-run subrange walks.
    pub(super) fn runs_need_exact_spacing(
        &mut self,
        layout: &Layout<Ink>,
        base_spacing: f32,
    ) -> bool {
        let mut last_face: Option<(u64, u32)> = None;
        for line in layout.lines() {
            for run in line.runs() {
                if run.font_size() <= 0.0 {
                    if base_spacing != 0.0 {
                        return true;
                    }
                    continue;
                }
                let f = run.font();
                let face = (f.data.id(), f.index);
                if last_face == Some(face) {
                    continue;
                }
                if self.traks.has_trak(&f.data, f.index) {
                    return true;
                }
                last_face = Some(face);
            }
        }
        false
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn predict_spacing(
        &mut self,
        style: TextStyle,
        spans: &[Span],
        predicted_tracked: bool,
        explicit_trak: Option<bool>,
        trak_spacing: impl Fn(Option<Rc<Trak>>, f32, bool) -> f32,
        scratch: &mut ShapeScratch,
    ) -> (f32, f32) {
        let base_trak = trak_spacing(
            self.primary_trak(style.family, style.weight, style.italic),
            style.size,
            predicted_tracked,
        );
        let base_spacing = if style.size <= 0.0 {
            0.0
        } else {
            style.tracking + base_trak
        };
        let has_font_span = spans
            .iter()
            .any(|s| s.mono || s.italic || s.weight.is_some() || s.size.is_some());
        if has_font_span {
            scratch.dirty |= DIRTY_SPAN_SPACING;
            scratch.span_spacing.clear();
            scratch.span_spacing.extend(spans.iter().map(|s| {
                if !(s.start < s.end
                    && (s.mono || s.italic || s.weight.is_some() || s.size.is_some()))
                {
                    return None;
                }
                let sz = s.size.unwrap_or(style.size);
                if sz <= 0.0 {
                    return (base_spacing != 0.0 || base_trak != 0.0).then_some((0.0, 0.0));
                }
                let family = if s.mono { Family::Mono } else { style.family };
                let (w, it) = (s.weight.unwrap_or(style.weight), s.italic || style.italic);
                let span_trak = self.primary_trak(family, w, it);
                let span_tracked = if span_trak.is_none() {
                    true
                } else if s.mono || s.weight.is_some() || s.italic {
                    let feats = self.primary_family_features(family, w, it);
                    crate::fonts::family_features::resolve_tracked(feats.as_deref(), explicit_trak)
                } else {
                    predicted_tracked
                };
                let trak = trak_spacing(span_trak, sz, span_tracked);
                let sp = style.tracking + trak;
                (sp != base_spacing || trak != base_trak).then_some((sp, trak))
            }));
        }

        (base_trak, base_spacing)
    }
    pub(super) fn prepare_inline(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        strut: Option<(f32, f32)>,
        scratch: &mut ShapeScratch,
    ) {
        let (spans, inline_boxes, text, style) =
            (spec.spans, spec.inline_boxes, spec.content, spec.style);
        let has_text_center = inline_boxes
            .iter()
            .any(|b| b.slot.alignment() == InlineAlign::TextCenter);
        let center_extents = if has_text_center {
            strut
                .or_else(|| self.primary_extents(style.family, style.weight, style.italic))
                .unwrap_or((0.95, 0.25))
        } else {
            (0.95, 0.25)
        };
        let scale_dim = |v: f32| {
            let p = v * scale;
            if p.is_finite() {
                p.clamp(0.0, 1e7)
            } else {
                1e7
            }
        };
        if !inline_boxes.is_empty() {
            scratch.dirty |= DIRTY_PLACED_BOXES;
            scratch.placed_boxes.clear();
        }
        for (i, ib) in inline_boxes.iter().enumerate() {
            let at = ib.at as usize;
            if at > text.len() || !text.is_char_boundary(at) {
                continue;
            }
            let w_px = scale_dim(ib.slot.width());
            let h_px = scale_dim(ib.slot.height());
            let (vertical_align, baseline) = match ib.slot.alignment() {
                InlineAlign::Baseline => (
                    parley::VerticalAlign::BASELINE,
                    ib.slot.baseline_offset().map(scale_dim),
                ),
                InlineAlign::TextCenter => {
                    let (asc, desc) = center_extents;
                    let font_px = style.size * scale;
                    (
                        parley::VerticalAlign::BASELINE,
                        Some(((h_px + (asc - desc) * font_px) * 0.5).round()),
                    )
                }
                InlineAlign::Middle => (parley::VerticalAlign::MIDDLE, None),
                InlineAlign::TextTop => (parley::VerticalAlign::TEXT_TOP, None),
                InlineAlign::TextBottom => (parley::VerticalAlign::TEXT_BOTTOM, None),
            };
            scratch
                .placed_boxes
                .push((i, at, w_px, h_px, vertical_align, baseline));
        }
        if spans
            .iter()
            .any(|s| s.mono || s.italic || s.weight.is_some())
        {
            scratch.dirty |= DIRTY_SPAN_AXES;
            scratch.span_axes.clear();
            scratch.span_axes.extend(spans.iter().map(|s| {
                (s.start < s.end && (s.mono || s.italic || s.weight.is_some())).then(|| {
                    let family = if s.mono { Family::Mono } else { style.family };
                    self.primary_axes(
                        family,
                        s.weight.unwrap_or(style.weight),
                        s.italic || style.italic,
                    )
                })
            }));
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn route_stacks(
        &self,
        scratch: &mut ShapeScratch,
        mono_spans: &SpanMap<()>,
        sans: &[FontFamilyName<'static>],
        mono: &[FontFamilyName<'static>],
        preferred_emoji: &[String],
        selected_emoji_mono: &[String],
        selected_emoji_sans: &[String],
        keyboard_families: &[String],
    ) {
        let math = self.math.as_deref().unwrap_or(&[]);
        let emoji = self.emoji.as_slice();
        // Routed clusters try their preferred font(s) first, then the run's own stack (mono spans
        // included). For `Route::Emoji`, any colour emoji family explicitly selected by the app
        // precedes the system emoji fallback so monochrome text fonts still cannot steal emoji.
        // Each of the six {math, emoji, keyboard} × {sans, mono} stacks is built at most once.
        if scratch.routes.is_empty() {
            return;
        }
        scratch.dirty |= DIRTY_STACKS;
        for s in &mut scratch.stacks {
            s.clear();
        }
        scratch.routed.clear();
        for (range, route) in &scratch.routes {
            let mono_span = mono_spans.overlaps(range.clone());
            match *route {
                Route::Math => {
                    if math.is_empty() && scratch.resolved_styles.math_script.is_empty() {
                        continue;
                    }
                    let stack = mono_span as usize;
                    if scratch.stacks[stack].is_empty() {
                        let base = if mono_span { mono } else { sans };
                        scratch.stacks[stack].extend(
                            scratch
                                .resolved_styles
                                .math_script
                                .iter()
                                .cloned()
                                .chain(math.iter().map(|&name| {
                                    FontFamilyName::Named(std::borrow::Cow::Borrowed(name))
                                }))
                                .chain(base.iter().cloned()),
                        );
                    }
                    scratch.routed.push((range.clone(), stack));
                }
                Route::Emoji => {
                    let selected = if mono_span {
                        selected_emoji_mono
                    } else {
                        selected_emoji_sans
                    };
                    if preferred_emoji.is_empty() && selected.is_empty() && emoji.is_empty() {
                        continue;
                    }
                    let stack = 2 + mono_span as usize;
                    if scratch.stacks[stack].is_empty() {
                        let base = if mono_span { mono } else { sans };
                        scratch.stacks[stack].extend(
                            preferred_emoji
                                .iter()
                                .map(|name| {
                                    FontFamilyName::Named(std::borrow::Cow::Owned(name.clone()))
                                })
                                .chain(
                                    selected
                                        .iter()
                                        .filter(|name| !preferred_emoji.iter().any(|p| p == *name))
                                        .map(|name| {
                                            FontFamilyName::Named(std::borrow::Cow::Owned(
                                                name.clone(),
                                            ))
                                        }),
                                )
                                .chain(
                                    emoji
                                        .iter()
                                        .filter(|name| !preferred_emoji.iter().any(|p| p == **name))
                                        .map(|&name| {
                                            FontFamilyName::Named(std::borrow::Cow::Borrowed(name))
                                        }),
                                )
                                .chain(base.iter().cloned()),
                        );
                    }
                    scratch.routed.push((range.clone(), stack));
                }
                Route::Keyboard => {
                    if keyboard_families.is_empty() {
                        continue;
                    }
                    let stack = 4 + mono_span as usize;
                    if scratch.stacks[stack].is_empty() {
                        let base = if mono_span { mono } else { sans };
                        scratch.stacks[stack].extend(
                            keyboard_families
                                .iter()
                                .map(|n| FontFamilyName::Named(std::borrow::Cow::Owned(n.clone())))
                                .chain(base.iter().cloned()),
                        );
                    }
                    scratch.routed.push((range.clone(), stack));
                }
            }
        }
    }
    pub(super) fn verify_weights(
        &mut self,
        system: bool,
        weights: &[(std::ops::Range<usize>, f32)],
        weight_map: &SpanMap<f32>,
        style: TextStyle,
        layout: &Layout<Ink>,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        let wanted = |at: usize| weight_map.get(at).unwrap_or(style.weight);
        let mut weight_corr = if system {
            system_weight::corrections(
                &mut self.system_faces,
                &mut self.font_cx,
                &self.font_files,
                layout,
                wanted,
            )
        } else {
            Vec::new()
        };
        if !weights.is_empty() {
            let pre_map = SpanMap::new(weights.iter().map(|(r, w)| (r.clone(), *w)));
            let corr_map = SpanMap::new(weight_corr.iter().map(|(r, w)| (r.clone(), *w)));
            for line in layout.lines() {
                for run in line.runs() {
                    let range = run.text_range();
                    if range.is_empty() || !pre_map.overlaps(range.clone()) {
                        continue;
                    }
                    let font = run.font();
                    // `system_weight::corrections` already verified every non-variable Windows
                    // system face (primary or fallback, such as CJK Microsoft YaHei / Yu Gothic);
                    // only restore raw `wanted` on variable or non-system faces that it ignores.
                    if self
                        .system_faces
                        .is_non_variable_system_face(font.data.id(), font.index)
                    {
                        continue;
                    }
                    corr_map.for_each_in(range, |sub, already| {
                        if already.is_some() {
                            return;
                        }
                        pre_map.for_each_in(sub, |piece, pre_w| {
                            let Some(pw) = pre_w else { return };
                            weight_map.for_each_in(piece, |seg, span_w| {
                                let w = span_w.unwrap_or(style.weight);
                                if (w - pw).abs() > f32::EPSILON {
                                    match weight_corr.last_mut() {
                                        Some((last, prev))
                                            if last.end == seg.start && *prev == w =>
                                        {
                                            last.end = seg.end
                                        }
                                        _ => weight_corr.push((seg, w)),
                                    }
                                }
                            });
                        });
                    });
                }
            }
        }

        weight_corr
    }
}

pub(super) fn push_boxes(
    b: &mut parley::RangedBuilder<'_, Ink>,
    scratch: &ShapeScratch,
    scale: f32,
) {
    // Boxes before and after a pill's label make room for its chip. The label may break
    // like any text; `break_lines_with_blocks` moves a split pill whole to the next line
    // and lets it wrap only when it is wider than a line, as a browser wraps a span.
    // A replaced label shapes so small it takes no room and draws nothing (`glyph_emit`
    // skips it), and its box before it stands as tall as its image.
    for p in &scratch.pills {
        if p.stands.is_some() {
            b.push(
                StyleProperty::FontSize(HIDDEN_SIZE / scale),
                p.range.clone(),
            );
            b.push(LineHeight::Absolute(0.0), p.range.clone());
            b.push(StyleProperty::LetterSpacing(0.0), p.range.clone());
            b.push(StyleProperty::WordSpacing(0.0), p.range.clone());
        }
        let bare_bit = if p.bare_icon { PILL_BARE } else { 0 };
        for (side, index, width) in [(0, p.range.start, p.lead), (1, p.range.end, p.trail)] {
            let (height, baseline) = p
                .stands
                .filter(|_| side == 0)
                .map_or((0.0, None), |(h, a)| (h, Some(a)));
            b.push_inline_box(parley::InlineBox {
                id: PILL_BOX | bare_bit | (p.idx as u64) << 1 | side,
                kind: parley::InlineBoxKind::InFlow,
                index,
                width,
                height,
                baseline,
                vertical_align: parley::VerticalAlign::BASELINE,
            });
        }
    }
    // Horizontal spacers for padded `SpanBox` ranges reserve room in the line
    // without changing UTF-8 byte offsets.
    for (i, r, lead, trail) in &scratch.padded_boxes {
        for (side, index, width) in [(0, r.start, *lead), (1, r.end, *trail)] {
            if width == 0 {
                continue;
            }
            b.push_inline_box(parley::InlineBox {
                id: SPAN_BOX | (*i as u64) << 1 | side,
                kind: parley::InlineBoxKind::InFlow,
                index,
                width: width as f32,
                height: 0.0,
                baseline: None,
                vertical_align: parley::VerticalAlign::BASELINE,
            });
        }
    }
    // In-flow atomic inline boxes reserve fixed room for child elements (CSS `inline-block`).
    for &(i, index, width, height, vertical_align, baseline) in &scratch.placed_boxes {
        b.push_inline_box(parley::InlineBox {
            id: INLINE_BOX | (i as u64),
            kind: parley::InlineBoxKind::InFlow,
            index,
            width,
            height,
            baseline,
            vertical_align,
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_ranges(
    b: &mut parley::RangedBuilder<'_, Ink>,
    text: &str,
    spec: &TextInput<'_>,
    scratch: &ShapeScratch,
    mono: &[FontFamilyName<'static>],
    mono_span_feats: &[parley::FontFeature],
    base_axes: &Rc<[parley::FontVariation]>,
    base_spacing: f32,
    rel_ratio: f32,
    mono_style: bool,
    corrected: bool,
) {
    let (style, spans, line_height_mode) = (spec.style, spec.spans, spec.line_height_mode);
    let span_range =
        |s: &Span| (s.start as usize).min(text.len())..(s.end as usize).min(text.len());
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
        let brush = if layout_span <= crate::layout::mono_cells::INK_SPAN_MASK {
            layout_span
        } else {
            0
        };
        b.push(StyleProperty::Brush(Ink(brush)), r.clone());
        if s.mono {
            b.push(FontFamily::from(mono), r.clone());
            b.push(
                StyleProperty::FontFeatures(mono_span_feats.into()),
                r.clone(),
            );
        }
        if let Some(w) = s.weight {
            b.push(StyleProperty::FontWeight(FontWeight::new(w)), r.clone());
        }
        if s.italic {
            b.push(StyleProperty::FontStyle(FontStyle::Italic), r.clone());
        }
        if let Some(sz) = s.size {
            b.push(StyleProperty::FontSize(sz), r.clone());
            if line_height_mode == LineHeightMode::Relative {
                // CSS's unitless line-height: a span of its own size (inline code, a smaller run) keeps the
                // paragraph's leading ratio, so its box fits inside the line instead of growing it
                b.push(LineHeight::FontSizeRelative(rel_ratio), r.clone());
            }
        }
        let resized = s.size.is_some() && style.optical_size == OpticalSize::Auto;
        let axes = scratch
            .span_axes
            .get(i)
            .and_then(Option::as_ref)
            .unwrap_or(base_axes);
        if resized || axes != base_axes {
            match variations(style, s.size.unwrap_or(style.size), axes) {
                (Some(one), _) => b.push(
                    parley::FontVariations::List(std::borrow::Cow::Borrowed(&[one])),
                    r.clone(),
                ),
                (None, settings) => b.push(
                    parley::FontVariations::List(std::borrow::Cow::Owned(settings)),
                    r.clone(),
                ),
            }
        }
        if let Some((v, _)) = scratch.span_spacing.get(i).copied().flatten()
            && v != base_spacing
        {
            b.push(StyleProperty::LetterSpacing(v), r.clone());
        }
    }

    for (range, stack) in &scratch.resolved_styles.families {
        b.push(FontFamily::from(stack.as_slice()), range.clone());
    }
    for (range, feats) in &scratch.resolved_styles.features {
        if !mono_style && style.tracking == 0.0 && corrected {
            let mut with_lig = Vec::with_capacity(feats.len() + 2);
            for tag in [b"liga", b"clig"] {
                let ptag = parley::setting::Tag::new(tag);
                if !feats.iter().any(|f| f.tag == ptag) {
                    with_lig.push(parley::FontFeature::new(ptag, 1));
                }
            }
            with_lig.extend_from_slice(feats);
            b.push(
                StyleProperty::FontFeatures(parley::FontFeatures::List(std::borrow::Cow::Owned(
                    with_lig,
                ))),
                range.clone(),
            );
        } else {
            b.push(
                StyleProperty::FontFeatures(feats.as_slice().into()),
                range.clone(),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_spacing(
    b: &mut parley::RangedBuilder<'_, Ink>,
    scratch: &ShapeScratch,
    span_ls: &crate::layout::shape_styles::SpanLetterSpacings,
    given_map: &SpanMap<(f32, f32)>,
    base_spacing: f32,
    exact: &[(std::ops::Range<usize>, f32)],
    widen: &[(std::ops::Range<usize>, f32)],
    bold: &[(std::ops::Range<usize>, u32)],
    mono_quant: &crate::layout::mono_cells::MonoQuant,
) {
    for (range, v) in &span_ls.pushed {
        b.push(StyleProperty::LetterSpacing(*v), range.clone());
    }
    for (range, v) in exact {
        b.push(StyleProperty::LetterSpacing(*v), range.clone());
    }
    for (range, v) in widen {
        b.push(StyleProperty::WordSpacing(*v), range.clone());
    }
    // Blink widens each glyph in synthetic bold by a pixel (`SyntheticBoldOffset`).
    let exact_map = if bold.is_empty() || exact.is_empty() {
        SpanMap::empty()
    } else {
        SpanMap::new(exact.iter().map(|(r, v)| (r.clone(), *v)))
    };
    for (range, _) in bold {
        let at = range.start;
        let v = exact_map.get(at).unwrap_or_else(|| {
            span_ls.given_at(at, given_map.get(at).map_or(base_spacing, |v| v.0))
        });
        b.push(
            StyleProperty::LetterSpacing(v + synthetic_bold::ADVANCE),
            range.clone(),
        );
    }
    for (range, v) in &mono_quant.spacings {
        b.push(StyleProperty::LetterSpacing(*v), range.clone());
    }
    for (range, ink) in &mono_quant.brushes {
        b.push(StyleProperty::Brush(Ink(*ink)), range.clone());
    }
    // CSS Text 3 § 7.2 / 4 § 8.2: letter-spacing skips invisible zero-width format controls.
    if !scratch.zero_spacing.is_empty()
        && (base_spacing != 0.0
            || scratch
                .span_spacing
                .iter()
                .any(|v| v.is_some_and(|(s, _)| s != base_spacing))
            || !span_ls.is_empty()
            || exact.iter().any(|&(_, v)| v != 0.0)
            || !bold.is_empty()
            || !mono_quant.spacings.is_empty())
    {
        for range in &scratch.zero_spacing {
            b.push(StyleProperty::LetterSpacing(0.0), range.clone());
        }
    }
}

pub(super) fn push_no_wrap(
    b: &mut parley::RangedBuilder<'_, Ink>,
    text: &str,
    scratch: &ShapeScratch,
) {
    // Parley lags `TextWrapMode` by one atom when checking soft/emergency break
    // opportunities before the next atom: marking `start..last_grapheme_start` as
    // `NoWrap` suppresses every soft break strictly inside `start..end` while preserving
    // breaks before `start` and after `end` (and still honoring explicit `\n` breaks).
    for &(start, end) in &scratch.no_wrap {
        if let Some((last_rel, _)) =
            unicode_segmentation::UnicodeSegmentation::grapheme_indices(&text[start..end], true)
                .next_back()
            && last_rel > 0
        {
            b.push(
                StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap),
                start..start + last_rel,
            );
        }
    }
}

impl TextSystem {
    /// Computes monospace tab widening overrides for `text` when `first_tab.is_some()`.
    pub(super) fn resolve_tab_widening(
        &mut self,
        text: &str,
        spans: &[Span],
        flat_styles: &[crate::SpanStyle],
        mono_style: bool,
        mono_tab_columns: std::num::NonZeroU8,
        first_tab: Option<usize>,
        style: TextStyle,
        scale: f32,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        if mono_tab_columns.get() <= 1 || first_tab.is_none() {
            return Vec::new();
        }
        let tabs = if flat_styles.is_empty() {
            mono_tab_stops(text, spans, mono_style, mono_tab_columns)
        } else {
            crate::layout::rich::mono_tab_stops_with_styles(
                text,
                spans,
                flat_styles,
                mono_style,
                mono_tab_columns,
            )
        };
        if tabs.is_empty() {
            Vec::new()
        } else if flat_styles.is_empty() {
            self.mono_tab_widening(&tabs, spans, style, scale)
        } else {
            self.mono_tab_widening_with_styles(&tabs, spans, flat_styles, style, scale)
        }
    }

    /// Populates fallback routes (`Math`/`Emoji`/`Keyboard`) for non-ASCII `text`, stripping
    /// keyboard routes where disallowed or overridden by named span families.
    pub(super) fn populate_non_ascii_routes(
        text: &str,
        family: Family,
        allow_keyboard_route: bool,
        flat_styles: &[crate::SpanStyle],
        scratch: &mut ShapeScratch,
    ) {
        fallback::routes_into(text, &mut scratch.routes);
        if !scratch.routes.is_empty() {
            scratch.dirty |= crate::layout::shape_styles::DIRTY_ROUTES;
        }
        if !allow_keyboard_route
            || matches!(family, Family::Mono | Family::SystemMono | Family::Named(_))
        {
            scratch.routes.retain(|(_, r)| *r != Route::Keyboard);
        } else if !flat_styles.is_empty()
            && scratch.routes.iter().any(|(_, r)| *r == Route::Keyboard)
        {
            scratch.named_excluded.clear();
            scratch.named_excluded.extend(
                flat_styles
                    .iter()
                    .filter(|s| matches!(s.span_family(), Some(crate::SpanFamily::Named(_))))
                    .map(crate::SpanStyle::range),
            );
            fallback::strip_keyboard_routes(&mut scratch.routes, &scratch.named_excluded);
        }
    }
    pub(super) fn resolve_route_families(
        &mut self,
        scratch: &ShapeScratch,
        family: Family,
        has_mono_span: bool,
    ) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
        if scratch.routes.is_empty() {
            return (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        }
        let has_emoji = scratch.routes.iter().any(|(_, r)| *r == Route::Emoji);
        let preferred_emoji = if has_emoji {
            self.preferred_emoji_family_names()
        } else {
            Vec::new()
        };
        let selected_emoji_sans = if has_emoji {
            self.selected_color_family_names(family, false)
        } else {
            Vec::new()
        };
        let selected_emoji_mono = if has_emoji && has_mono_span {
            self.selected_color_family_names(family, true)
        } else {
            Vec::new()
        };
        let keyboard_families = if scratch.routes.iter().any(|(_, r)| *r == Route::Keyboard) {
            self.keyboard_family_names()
        } else {
            Vec::new()
        };
        (preferred_emoji, selected_emoji_sans, selected_emoji_mono, keyboard_families)
    }
}