//! Prepare per-run spacing, font routing, and embedded boxes for cold shaping.
use crate::layout::shape_styles::{
    DIRTY_PLACED_BOXES, DIRTY_SPAN_AXES, DIRTY_SPAN_SPACING, DIRTY_STACKS,
};
use super::*;

/// Single-pass byte classification of source text at the top of `layout_with_scratch`, avoiding
/// redundant full-string ASCII / tab / newline scans across PUA, zero-spacing, script, route,
/// language, fallback, symbol-spacing, and mono-quantization gates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextScanFlags {
    pub(crate) is_ascii: bool,
    pub(crate) is_ascii_or_ui_punct: bool,
    pub(crate) is_ascii_or_ext_punct: bool,
    pub(crate) ui_punct_mask: u16,
    pub(crate) ext_punct_mask: u16,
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
        let (mut non_ui_punct, mut non_ext_punct) = (false, false);
        let (mut ui_punct_mask, mut ext_punct_mask) = (0u16, 0u16);
        const LO: u64 = 0x0101_0101_0101_0101;
        const HI: u64 = 0x8080_8080_8080_8080;
        let mut i = 0;
        while i < bytes.len() {
            for c in bytes[i..].chunks_exact(8) {
                let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
                let bad = (w | w.wrapping_add(LO) | w.wrapping_sub(LO * 0x20)) & HI;
                if bad != 0 {
                    i += (bad.trailing_zeros() >> 3) as usize;
                    break;
                }
                i += 8;
            }
            if i >= bytes.len() {
                break;
            }
            let b = bytes[i];
            if b < 0x80 {
                if b < 0x20 || b == 0x7F {
                    match b {
                        b'\t' => { let _ = first_tab.get_or_insert(i); }
                        b'\n' | b'\r' => has_newline = true,
                        _ => has_ctrl = true,
                    }
                }
                i += 1;
            } else {
                non_ascii = 0x80;
                if let Some((slot, len)) = crate::engine::ascii_table::decode_punct_at(bytes, i) {
                    let bit = 1u16 << slot;
                    ext_punct_mask |= bit;
                    if slot < crate::engine::ascii_table::UI_PUNCT_COUNT {
                        ui_punct_mask |= bit;
                    } else {
                        non_ui_punct = true;
                    }
                    i += len;
                    continue;
                }
                non_ui_punct = true;
                non_ext_punct = true;
                if b >= 0xE1 {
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
                i += 1;
            }
        }
        Self {
            is_ascii: non_ascii == 0,
            is_ascii_or_ui_punct: !non_ui_punct,
            is_ascii_or_ext_punct: !non_ext_punct,
            ui_punct_mask,
            ext_punct_mask,
            has_ctrl, first_tab, has_newline,
            has_para_break: has_newline || has_para_sep, may_have_cjk_lang, may_have_guarded_symbol,
        }
    }

    #[inline]
    pub(crate) const fn analysis_hint(self) -> crate::engine::analyze::AnalysisScanHint {
        let ok = !self.has_ctrl && self.first_tab.is_none();
        crate::engine::analyze::AnalysisScanHint {
            is_plain_ascii: self.is_ascii && ok,
            is_plain_ascii_or_ext_punct: self.is_ascii_or_ext_punct && ok,
            has_newline: self.has_newline,
            ext_punct_mask: self.ext_punct_mask, compact: false,
        }
    }
}

/// Populates `ranges` via `zero_spacing_ranges_into` once when `!*ready`.
#[inline]
pub(super) fn ensure_zero_spacing(
    text: &str,
    scan: TextScanFlags,
    ranges: &mut Vec<Range<usize>>,
    ready: &mut bool,
) {
    if !*ready {
        zero_spacing_ranges_into(text, scan.is_ascii_or_ext_punct, ranges);
        *ready = true;
    }
}

/// Populates `scratch.zero_spacing` before `prepare_pre_trak` only when its eligibility guard
/// can reach `scratch.zero_spacing.is_empty()`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn ensure_pre_trak_zero_spacing(
    scan: TextScanFlags,
    text: &str,
    is_secret: bool,
    first_tab: Option<usize>,
    spans: &[Span],
    flat_styles: &[crate::SpanStyle],
    no_inline_extras: bool,
    inline_boxes: &[crate::InlineBoxRun],
    system: bool,
    mono_style: bool,
    base_trak: f32,
    ranges: &mut Vec<Range<usize>>,
    ready: &mut bool,
) {
    if !*ready
        && !scan.is_ascii
        && !text.is_empty()
        && !is_secret
        && first_tab.is_none()
        && spans.is_empty()
        && flat_styles.is_empty()
        && no_inline_extras
        && inline_boxes.is_empty()
        && !system
        && !mono_style
        && base_trak == 0.0
        && !scan.may_have_guarded_symbol
    {
        ensure_zero_spacing(text, scan, ranges, ready);
    }
}

/// Pushes per-span `LineHeightMode` overrides from `flat_styles` into `arena` (device px).
#[allow(clippy::too_many_arguments)]
pub(super) fn push_span_line_height_modes(
    arena: &mut super::compose::SpanArena,
    text: &str,
    flat_styles: &[crate::SpanStyle],
    resized_ranges: &[Range<usize>],
    paragraph_mode: LineHeightMode,
    line_px: f32,
    rel_ratio: f32,
    scale: f32,
) {
    use super::compose::Prop;
    use crate::engine::{LineHeight, VerticalAlign};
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
                        arena.push(
                            lo..hi,
                            Prop::LineHeight(LineHeight::FontSizeRelative(rel_ratio)),
                        );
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
pub(super) fn push_no_wrap_props(
    arena: &mut super::compose::SpanArena,
    text: &str,
    no_wrap: &[(usize, usize)],
) {
    for &(start, end) in no_wrap {
        let last_rel = crate::segmenter::prev_grapheme_boundary(&text[start..end], end - start);
        if last_rel > 0 {
            arena.push(start..start + last_rel, super::compose::Prop::TextWrap(false));
        }
    }
}

/// Resolves the paragraph's default language and (for multi-paragraph text that may contain CJK
/// scripts) fills `scratch.lang_overrides` in place without per-call heap allocations.
pub(super) fn resolve_paragraph_languages(
    text: &str,
    chosen: Option<crate::fonts::locale::Language>,
    scan: TextScanFlags,
    scratch: &mut ShapeScratch,
) -> Option<crate::fonts::locale::Language> {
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
    /// Single-pass check that a plain-ASCII, span-free layout uses one face with no `trak`,
    /// optical-scale correction, or family feature override (skipping pre-`align` post-passes).
    pub(super) fn plain_ascii_single_face_clean(
        &mut self,
        layout: &BrokenParagraph,
        predicted: Option<&[([u8; 4], u16)]>,
        has_ctrl: bool,
    ) -> bool {
        if has_ctrl { return false; }
        let mut single: Option<(u64, u32, crate::fonts::blob::FontBlob)> = None;
        for run in &layout.shaped.runs {
            if run.font_size <= 0.0 || crate::is_hidden_size(run.font_size) { return false; }
            let f = &layout.shaped.faces[run.face_id as usize];
            match &single {
                Some((id, idx, _)) if *id == f.blob.id() && *idx == f.index => {}
                Some(_) => return false,
                None => single = Some((f.blob.id(), f.index, f.blob.clone())),
            }
        }
        let Some((_, idx, blob)) = single else { return false };
        #[cfg(any(windows, test))]
        if crate::fonts::optical_scale::scale_for_font(&blob, idx).is_some() {
            return false;
        }
        !self.font_state.traks.has_trak(&blob, idx)
            && (self.font_state.family_features.is_empty()
                || self.face_family_features(&blob, idx).as_deref().unwrap_or(&[])
                    == predicted.unwrap_or(&[]))
    }
    /// Whether `layout_with_scratch` can skip `load_fallbacks` (and CJK override loading) for a
    /// paragraph whose non-ASCII scalars are limited to `U+200B`/`U+2066`/`U+2069` and covered
    /// `U+202F`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn should_skip_fallbacks(
        &mut self,
        scan: TextScanFlags,
        only_ext_fmt: bool,
        ext_nnbsp_bit: u16,
        flat_styles: &[crate::SpanStyle],
        style: TextStyle,
        has_mono_span: bool,
    ) -> bool {
        scan.is_ascii
            || (only_ext_fmt
                && ((scan.ext_punct_mask & ext_nnbsp_bit) == 0
                    || (self.font_state.script_fallbacks.is_empty()
                        && flat_styles.iter().all(|s| s.span_family().is_none())
                        && !self.font_state.needs_segoe_upgrade_check()
                        && self.font_state.active_covers_nnbsp_cached(
                            (&self.sans, &self.mono),
                            style.family,
                            style.weight,
                            style.italic,
                            false,
                        )
                        && (!has_mono_span
                            || style.family == Family::Mono
                            || self.font_state.active_covers_nnbsp_cached(
                                (&self.sans, &self.mono),
                                style.family,
                                style.weight,
                                style.italic,
                                true,
                            )))))
    }

    /// Checks whether any shaped face carries an AAT `trak` table (`O(F)`) or (only when
    /// `base_spacing.abs() > 1e-4`) any non-empty shaped run has `font_size / scale <= 0.0`.
    pub(super) fn runs_need_exact_spacing(
        &mut self,
        layout: &BrokenParagraph,
        base_spacing: f32,
        scale: f32,
    ) -> bool {
        if layout
            .shaped
            .faces
            .iter()
            .any(|f| self.font_state.traks.has_trak(&f.blob, f.index))
        {
            return true;
        }
        base_spacing.abs() > 1e-4
            && layout
                .shaped
                .runs
                .iter()
                .any(|r| r.byte_start < r.byte_end && r.font_size / scale <= 0.0)
    }

    /// Populates `ranges` before `resolve_exact_spacings` whenever its untracked skip cannot fire.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn ensure_exact_zero_spacing(
        &mut self,
        layout: &BrokenParagraph,
        text: &str,
        scan: TextScanFlags,
        applied_pre_exact: bool,
        given_map_empty: bool,
        base_trak: f32,
        base_spacing: f32,
        style_size: f32,
        scale: f32,
        ranges: &mut Vec<Range<usize>>,
        ready: &mut bool,
    ) {
        if *ready {
            return;
        }
        let can_skip = !applied_pre_exact
            && given_map_empty
            && base_trak == 0.0
            && style_size > 0.0
            && scale.is_finite()
            && scale > 0.0
            && !self.runs_need_exact_spacing(layout, base_spacing, scale);
        if !can_skip {
            ensure_zero_spacing(text, scan, ranges, ready);
        }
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
        let has_font_span = spans.iter().any(Span::affects_shaping);
        if has_font_span {
            scratch.dirty |= DIRTY_SPAN_SPACING;
            scratch.span_spacing.clear();
            scratch.span_spacing.extend(spans.iter().map(|s| {
                if !(s.start < s.end && s.affects_shaping()) {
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
                    crate::engine::VerticalAlign::BASELINE,
                    ib.slot.baseline_offset().map(scale_dim),
                ),
                InlineAlign::TextCenter => {
                    let (asc, desc) = center_extents;
                    let font_px = style.size * scale;
                    (
                        crate::engine::VerticalAlign::BASELINE,
                        Some(((h_px + (asc - desc) * font_px) * 0.5).round()),
                    )
                }
                InlineAlign::Middle => (crate::engine::VerticalAlign::MIDDLE, None),
                InlineAlign::TextTop => (crate::engine::VerticalAlign::TEXT_TOP, None),
                InlineAlign::TextBottom => (crate::engine::VerticalAlign::TEXT_BOTTOM, None),
                _ => (
                    crate::engine::VerticalAlign::BASELINE,
                    ib.slot.baseline_offset().map(scale_dim),
                ),
            };
            scratch.placed_boxes.push(crate::engine::InlineBox {
                id: crate::INLINE_BOX | (i as u64),
                kind: crate::engine::InlineBoxKind::InFlow,
                index: at,
                width: w_px,
                height: h_px,
                baseline,
                vertical_align,
                keep_with_prev: ib.slot.keeps_with_prev(),
                keep_with_next: ib.slot.keeps_with_next(),
                transparent_break: ib.slot.width() == 0.0,
            });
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
        sans_tail_len: usize,
        mono: &[FontFamilyName<'static>],
        mono_tail_len: usize,
        preferred_emoji: &[String],
        selected_emoji_mono: &[String],
        selected_emoji_sans: &[String],
        keyboard_families: &[String],
    ) {
        if scratch.routes.is_empty() {
            return;
        }
        let math = self.font_state.math.as_deref().unwrap_or(&[]);
        let emoji = self.font_state.fallback_emoji_families();
        // Routed clusters try their preferred font(s) first, then the run's own stack (mono spans
        // included). For `Route::Emoji`, any colour emoji family explicitly selected by the app
        // precedes the system emoji fallback so monochrome text fonts still cannot steal emoji.
        // Each of the six {math, emoji, keyboard} × {sans, mono} stacks is built at most once.
        scratch.dirty |= DIRTY_STACKS;
        for s in &mut scratch.stacks {
            s.clear();
        }
        scratch.stack_primary_lens = [0; 6];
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
                        let (base, base_tail) = if mono_span { (mono, mono_tail_len) } else { (sans, sans_tail_len) };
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
                        scratch.stack_primary_lens[stack] = scratch.stacks[stack].len().saturating_sub(base_tail);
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
                    let stack = ROUTE_EMOJI_SANS_STACK + mono_span as usize;
                    if scratch.stacks[stack].is_empty() {
                        let (base, base_tail) = if mono_span { (mono, mono_tail_len) } else { (sans, sans_tail_len) };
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
                        scratch.stack_primary_lens[stack] = scratch.stacks[stack].len().saturating_sub(base_tail);
                    }
                    scratch.routed.push((range.clone(), stack));
                }
                Route::Keyboard => {
                    if keyboard_families.is_empty() {
                        continue;
                    }
                    let stack = 4 + mono_span as usize;
                    if scratch.stacks[stack].is_empty() {
                        let (base, base_tail) = if mono_span { (mono, mono_tail_len) } else { (sans, sans_tail_len) };
                        scratch.stacks[stack].extend(
                            keyboard_families
                                .iter()
                                .map(|n| FontFamilyName::Named(std::borrow::Cow::Owned(n.clone())))
                                .chain(base.iter().cloned()),
                        );
                        scratch.stack_primary_lens[stack] = scratch.stacks[stack].len().saturating_sub(base_tail);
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
        layout: &BrokenParagraph,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        let wanted = |at: usize| weight_map.get(at).unwrap_or(style.weight);
        let mut weight_corr = if system {
            system_weight::corrections(
                &mut self.font_state.system_faces,
                &self.font_state.fonts,
                &self.font_state.font_files,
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
                        .font_state.system_faces
                        .is_non_variable_system_face(font.blob.id(), font.index)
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

impl TextSystem {
    /// Computes monospace tab widening overrides for `text` when `first_tab.is_some()`.
    #[allow(clippy::too_many_arguments)]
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
        keep: Keep,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        if mono_tab_columns.get() <= 1 || first_tab.is_none() {
            return Vec::new();
        }
        let tabs = if flat_styles.is_empty() {
            mono_tab_stops(text, spans, mono_style, mono_tab_columns)
        } else {
            crate::layout::rich::mono_tab_stops_with_styles(text, spans, flat_styles, mono_style, mono_tab_columns)
        };
        if tabs.is_empty() {
            Vec::new()
        } else {
            self.mono_tab_widening_for_keep(&tabs, spans, flat_styles, style, scale, keep)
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
