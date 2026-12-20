//! Build a cold layout using first-party Stage-1 [`ShapedParagraph`] + Stage-2 [`BrokenParagraph`],
//! reusing its backing `BrokenParagraph` across correction passes.

use rune_core::zeroize::Zeroizing;

use crate::engine::{
    LineHeight as EngineLineHeight, SpanInput, VerticalAlign as EngineVerticalAlign,
};
use crate::fonts::locale::{FontStyle, FontWeight};
use super::compose::{
    ComposeScratch, InlineFeatures, Prop, SpanArena, push_inline_boxes, push_span_props,
    resolve_default_features, resolve_engine_variations, resolve_family_stack,
    resolve_family_stack_split,
};
use super::*;

#[path = "cold_ascii.rs"]
mod ascii;
#[path = "pre_trak.rs"]
mod pre_trak;
pub(crate) use ascii::printable_ascii_fully_covered_rune;
#[cfg(test)]
pub(crate) use ascii::take_plain_ascii_fast_hits;

type Spacings = [(Range<usize>, f32)];

const EXT_NNBSP_BIT: u16 = 1 << 10;
const EXT_ZW_FMT_MASK: u16 = (1 << 11) | (1 << 12) | (1 << 13);
const EXT_FMT_MASK: u16 = EXT_NNBSP_BIT | EXT_ZW_FMT_MASK;
const _: () = {
    use crate::engine::ascii_table::PUNCT_CHARS;
    assert!(PUNCT_CHARS[10] == '\u{202F}' && PUNCT_CHARS[11] == '\u{200B}');
    assert!(PUNCT_CHARS[12] == '\u{2066}' && PUNCT_CHARS[13] == '\u{2069}');
};

struct BuildPass<'a> {
    exact: &'a Spacings,
    weights: &'a Spacings,
    fits: &'a Spacings,
    font_scales: &'a Spacings,
    bold: &'a [Range<usize>],
    family_overrides: &'a [crate::fonts::family_features::FamilyFeatureOverride],
    mono_quant: &'a crate::layout::mono_cells::MonoQuant,
}

impl TextSystem {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn layout_with_scratch(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
        no_wrap_analysis: bool,
        stamp_id: bool,
        allow_keyboard_route: bool,
        byte_order: bool,
        base: BaseDirection,
        has_indented_blocks: bool,
        fit: bool,
        pretty: bool,
        cache: bool,
        no_inline_extras: bool,
        shape_key: u64,
        key: u64,
        g: u32,
        scratch: &mut ShapeScratch,
        prev_hint: Option<&BrokenParagraph>,
    ) -> Rc<BrokenParagraph> {
        let TextInput {
            content: text,
            spans,
            blocks,
            text_indent,
            hanging_indent,
            pills,
            span_boxes,
            inline_boxes,
            no_wrap_ranges,
            span_styles,
            element_features,
            style,
            wrap_anywhere,
            ..
        } = *spec;
        scratch.populate_inline_extras(text, pills, span_boxes, no_wrap_ranges, style.size, scale);
        let indented =
            has_indented_blocks || !scratch.pills.is_empty() || !scratch.padded_boxes.is_empty();
        let plain_single = align == Alignment::Start
            && !fit
            && !indented
            && inline_boxes.is_empty()
            && spec.line_layouts.is_empty()
            && scratch.no_wrap.is_empty()
            && hanging_indent == crate::HangingIndent::None
            && text_indent == 0.0;
        if cache
            && !no_inline_extras
            && let Some(l) = self.try_rebreak_cached(
                spec,
                scale,
                max_width,
                align,
                fit,
                pretty,
                has_indented_blocks || spec.code_block != crate::CodeBlockLayout::default(),
                indented,
                plain_single,
                &scratch.no_wrap,
                shape_key,
                key,
                g,
            )
        {
            return l;
        }
        self.shaped += 1;
        rune_core::marks::add("text.shaped", 1);
        let _shape_ns = rune_core::marks::Timed::start("text.shape_ns", true);
        let _shape_time = crate::profile::TextScope::enter();
        if let Some(l) = self.try_layout_incremental(
            spec, scale, max_width, align, keep, no_wrap_analysis, stamp_id,
            allow_keyboard_route, byte_order, base, has_indented_blocks, fit, pretty,
            cache, no_inline_extras, plain_single, shape_key, key, g, prev_hint,
        ) {
            return l;
        }
        let scan = prepare::TextScanFlags::scan(text);
        if scan.is_ascii_or_ui_punct
            && !scan.has_ctrl
            && scan.first_tab.is_none()
            && (!scan.has_newline || !pretty)
            && !text.is_empty()
            && plain_single
            && no_inline_extras
            && spans.is_empty()
            && span_styles.is_empty()
            && style.size > 0.0
            && self.font_state.script_fallbacks.is_empty()
            && (scan.is_ascii || !matches!(style.family, Family::Mono | Family::SystemMono))
            && let Some(l) = self.try_layout_plain_ascii(
                spec, scale, max_width, align, pretty, scan.has_newline, keep, no_wrap_analysis, stamp_id,
                allow_keyboard_route, byte_order, base, cache, shape_key, key, g, scan.ui_punct_mask,
            )
        {
            return l;
        }
        if !scan.is_ascii_or_ext_punct {
            self.ensure_lazy_pua_fonts(text);
        }
        let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
        let flat_styles = crate::layout::span::flatten_span_styles(span_styles);
        let first_tab = scan.first_tab;
        let widen = self.resolve_tab_widening(
            text, spans, &flat_styles, mono_style, spec.mono_tab_columns, first_tab, style, scale, keep,
        );
        let spaced;
        let orig_text = text;
        let text = if let Some(first) = first_tab {
            spaced = Zeroizing::new(crate::layout::rich::replace_tabs_with_spaces(text, first));
            spaced.as_str()
        } else {
            text
        };
        let mut zero_spacing_ready = scan.is_ascii_or_ext_punct && (scan.ext_punct_mask & EXT_ZW_FMT_MASK) == 0;
        let script_runs = if self.font_state.script_fallbacks.is_empty()
            || (scan.is_ascii && !self.font_state.script_fallbacks.contains_key(b"Latn"))
        {
            Vec::new()
        } else {
            crate::fonts::script_fonts::script_runs(text, &self.font_state.script_fallbacks)
        };
        let has_mono_span = spans.iter().any(|s| s.mono);
        if self.needs_system_mono(style.family, has_mono_span) {
            self.system_mono();
        }
        if let Family::Named(list) = style.family {
            self.load_installed(list);
        }
        if !flat_styles.is_empty() || !script_runs.is_empty() {
            self.load_span_and_script_families(&flat_styles, &script_runs);
        }
        let only_ext_fmt = scan.is_ascii_or_ext_punct && (scan.ext_punct_mask & !EXT_FMT_MASK) == 0;
        if !only_ext_fmt {
            Self::populate_non_ascii_routes(text, style.family, allow_keyboard_route, &flat_styles, scratch);
        }
        let language = match spec.language {
            Some(explicit) => Some(explicit),
            None => prepare::resolve_paragraph_languages(text, self.font_state.language, scan, scratch),
        };
        let has_resolved = !flat_styles.is_empty()
            || !script_runs.is_empty()
            || self.font_state.script_fallbacks.contains_key(b"Zmth");
        let needs_mono_quant = crate::layout::mono_cells::needs_quantization(
            text, spans, &flat_styles, mono_style, has_mono_span,
            scan.is_ascii, scan.is_ascii_or_ext_punct, scan.ext_punct_mask, EXT_ZW_FMT_MASK,
        );
        let skip_fallbacks = self.should_skip_fallbacks(
            scan, only_ext_fmt, EXT_NNBSP_BIT, &flat_styles, style, has_mono_span,
        );
        let built_mono_spans = has_mono_span
            && (!skip_fallbacks || !only_ext_fmt || has_resolved
                || !self.font_state.family_features.is_empty() || needs_mono_quant);
        let mut mono_spans = if built_mono_spans {
            SpanMap::new(spans.iter().filter(|s| s.mono).map(|s| (s.start as usize..s.end as usize, ())))
        } else { SpanMap::empty() };
        if !skip_fallbacks {
            self.load_fallbacks(text, style, spans, &mono_spans, &flat_styles, &scratch.routes, language);
            if !scratch.lang_overrides.is_empty() {
                self.load_cjk_overrides(text, style, &scratch.lang_overrides);
            }
            for s in &flat_styles {
                if let Some(slang) = s.span_lang() {
                    self.load_cjk_overrides(text, style, &[(s.range(), Some(slang))]);
                }
            }
        }
        let resolved_features = self.feature_cache.resolve(style.features, element_features);
        let (features, ligated_features, explicit_trak, stripped) = (
            resolved_features.features(),
            resolved_features.ligated(),
            resolved_features.explicit_trak(),
            resolved_features.stripped(),
        );
        let predicted_family_feats = self.primary_family_features(style.family, style.weight, style.italic);
        let predicted_tracked =
            crate::fonts::family_features::resolve_tracked(predicted_family_feats.as_deref(), explicit_trak);
        let optical = match style.optical_size {
            OpticalSize::Fixed(o) if o.is_finite() && o > 0.0 && style.size > 0.0 => Some(o),
            _ => None,
        };
        let trak_spacing = |trak: Option<Rc<Trak>>, size: f32, on: bool| {
            let px = size * scale;
            let points = optical.map_or(size, |o| {
                if (size - style.size).abs() <= style.size * 1e-6 { o } else { o * size / style.size }
            });
            trak.map_or(0.0, |t| t.spacing(px, points, on) / scale)
        };
        let (base_trak, base_spacing) = self.predict_spacing(
            style, spans, predicted_tracked, explicit_trak, trak_spacing, scratch,
        );
        let base_axes = self.primary_axes(style.family, style.weight, style.italic);
        let strut = (has_mono_span && spec.line_height_mode == LineHeightMode::Relative
            && style.size > 0.0 && scale > 0.0
            && spans.iter().any(|s| !s.mono && s.size.is_some_and(|z| z < style.size)))
            .then(|| self.primary_extents(style.family, style.weight, style.italic)).flatten();
        self.prepare_inline(spec, scale, strut, scratch);
        let (preferred_emoji, selected_emoji_sans, selected_emoji_mono, keyboard_families) =
            self.resolve_route_families(scratch, style.family, has_mono_span);
        let unligated: std::borrow::Cow<'_, [crate::engine::Feature]> = if mono_style && !features.is_empty() {
            std::borrow::Cow::Owned(
                features.iter().chain(&crate::layout::span::LIGATURES_OFF).copied().collect(),
            )
        } else {
            std::borrow::Cow::Borrowed(&crate::layout::span::LIGATURES_OFF[..])
        };
        if has_resolved {
            scratch.dirty |= crate::layout::shape_styles::DIRTY_RESOLVED;
            self.resolve_span_and_script_styles_into(
                text, spans, &flat_styles, &script_runs, style, features, &unligated, None,
                mono_style, &mono_spans, &mut scratch.resolved_styles, &mut scratch.mono_ranges,
                &mut scratch.cuts,
            );
        }
        let (sans_stack, mono_stack) = self.resolve_base_family_stacks(style.family, has_mono_span);
        let sans = sans_stack.as_slice();
        let mono = mono_stack.as_ref().map_or(&[][..], crate::layout::shape_styles::FamilyStack::as_slice);
        let mono_tail_len = mono_stack.as_ref().map_or(0, crate::layout::shape_styles::FamilyStack::tail_len);
        self.route_stacks(
            scratch, &mono_spans, sans, sans_stack.tail_len(), mono, mono_tail_len,
            &preferred_emoji, &selected_emoji_mono, &selected_emoji_sans, &keyboard_families,
        );
        let (pua_ranges, pua_families) = if scan.is_ascii_or_ext_punct {
            (Vec::new(), Vec::new())
        } else {
            self.lazy_pua_families_for(text)
        };
        let (pua_stacks, pua_routed) = crate::fonts::lazy_pua::build_pua_stacks(
            &pua_ranges, &pua_families, sans, mono, has_mono_span, &mono_spans,
            &scratch.resolved_styles.families,
        );
        let line_height_mode = spec.line_height_mode;
        let line_px = style.line_px();
        let rel_ratio = if style.size > 0.0 { line_px / style.size } else { 1.25 };
        let span_range = |s: &Span| (s.start as usize).min(text.len())..(s.end as usize).min(text.len());
        let resized_ranges = crate::layout::shape_styles::resized_span_ranges(text, spans, &flat_styles);
        let given_map = SpanMap::new(
            spans.iter().zip(&scratch.span_spacing).filter_map(|(s, &v)| v.map(|v| (span_range(s), v))),
        );
        let span_ls = crate::layout::shape_styles::SpanLetterSpacings::new(
            &scratch.resolved_styles.letter_spacings,
            |at| given_map.get(at).map_or(base_trak, |v| v.1),
        );
        let mono_span_feats = crate::fonts::family_features::mono_span_features(
            mono_style, features, explicit_trak, unligated.as_ref(), predicted_family_feats.as_deref(),
        );

        let sans_ids = self.resolve_cached_family_ids(style.family, &sans_stack);
        let mono_ids = mono_stack.as_ref().map(|m| self.resolve_cached_family_ids(Family::Mono, m));
        let engine_lang = language;
        let default_vars = resolve_engine_variations(style, style.size, &base_axes);
        let analysis_mode = AnalysisMode { byte_order_ltr: byte_order, no_wrap: no_wrap_analysis };

        let can_record_incr = keep != Keep::Secret
            && !spec.redacted
            && stamp_id
            && text.len() >= incremental::MIN_INCR_TEXT_BYTES
            && text.len() <= incremental::MAX_INCR_TEXT_BYTES
            && (keep == Keep::Owned || crate::paragraphs::keying::hints::lookup_edit_hint(text).is_some())
            && !scan.has_para_break
            && first_tab.is_none()
            && !scan.has_ctrl
            && !scan.may_have_guarded_symbol
            && spans.is_empty()
            && flat_styles.is_empty()
            && no_inline_extras
            && inline_boxes.is_empty()
            && !fit
            && !has_indented_blocks
            && !pretty
            && spec.line_layouts.is_empty()
            && spec.code_block == crate::CodeBlockLayout::DEFAULT
            && style.size > 0.0
            && self.font_state.script_fallbacks.is_empty()
            && !(mono_style && !scan.is_ascii)
            && pua_routed.is_empty();
        let system = cfg!(target_os = "windows") && !self.font_state.font_files.is_empty();
        let weight_map = if system {
            SpanMap::new(spans.iter().filter_map(|s| s.weight.map(|w| (span_range(s), w))))
        } else {
            SpanMap::empty()
        };
        let wanted = |at: usize| weight_map.get(at).unwrap_or(style.weight);
        let (mut weights, pre_bold) = if system {
            scratch.dirty |= crate::layout::shape_styles::DIRTY_CUTS;
            let (fonts, sys_ids) = self.font_state.fonts_and_loaded_family_ids();
            predict_windows_weights_and_bold(
                fonts, sys_ids, text, spans, &weight_map,
                &scratch.resolved_styles.families, &scratch.resolved_styles.scripts,
                &scratch.routed, &pua_routed, style, sans, mono, &mut scratch.cuts,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let mut final_default_span: Option<incremental::OwnedDefaultSpan> = None;
        let mut final_certified_ascii = None;
        let mut arena = std::mem::take(&mut scratch.arena);
        let mut compose = std::mem::take(&mut scratch.compose);
        let mut engine_boxes = std::mem::take(&mut scratch.engine_boxes);
        if keep != Keep::Secret && text.len() > crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES {
            self.engine_scratch.note_oversized_shape();
        }
        let (pre_fits, fit_rooms, pre_fits_exact_empty) =
            if line_height_mode == LineHeightMode::Relative && let Some(strut) = strut {
                inline_fit::predict_mono_fits(
                    text, spans, &flat_styles, &scratch.pills, style, scale, strut, has_mono_span,
                )
            } else {
                (Vec::new(), inline_fit::FitRooms::empty(), true)
            };
        let is_secret = keep == Keep::Secret || spec.redacted;
        let (mut layout_rc, recycled_cap, _) = if is_secret {
            (Rc::new(BrokenParagraph::default()), 0, false)
        } else {
            self.layouts.take_recycled(text.len(), keep == Keep::Owned)
        };
        let recycled_shaped = (!is_secret)
            .then(|| self.layouts.take_recycled_shaped(text.len()))
            .flatten();
        let layout = Rc::get_mut(&mut layout_rc).expect("exclusive BrokenParagraph");
        layout.redacted.set(is_secret);
        let no_quant = crate::layout::mono_cells::MonoQuant::EMPTY;
        let es = &mut *self.engine_scratch;
        es.analyzer.analyze_with_hint(
            text,
            base,
            analysis_mode,
            LINE_BREAK_CONFIG,
            &scratch.no_wrap,
            Some(prepare::TextScanFlags { first_tab: None, ..scan }.analysis_hint()),
            &mut es.analysis,
        );
        prepare::ensure_pre_trak_zero_spacing(scan, text, is_secret, first_tab, spans, &flat_styles, no_inline_extras, inline_boxes, system, mono_style, base_trak, &mut scratch.zero_spacing, &mut zero_spacing_ready);
        let (pre_trak_eligible, pre_exact) = self.prepare_pre_trak(
            scan, text, is_secret, first_tab, spans, &flat_styles, no_inline_extras, inline_boxes,
            system, mono_style, base_trak, base_spacing, style, scale, fit, wrap_anywhere,
            engine_lang, predicted_tracked, &sans_ids, &pua_stacks, &pua_routed, &span_ls,
            &given_map, scratch, &mut arena, &trak_spacing,
        );
        let mut applied_pre_exact = !pre_exact.is_empty();
        let mut zero_spacing = std::mem::take(&mut scratch.zero_spacing);
        let mut build_into = |target: &mut BrokenParagraph,
                              engine_scratch: &mut crate::engine::EngineScratch,
                              fonts: &Collection,
                              aliases: &crate::fonts::aliases::FamilyAliases,
                              arena: &mut SpanArena,
                              compose: &mut ComposeScratch,
                              engine_boxes: &mut Vec<crate::engine::InlineBox>,
                              zs: (&mut Vec<Range<usize>>, &mut bool),
                              recycled_shaped: Option<std::sync::Arc<crate::ShapedParagraph>>,
                              p: BuildPass<'_>| {
            let BuildPass { exact, weights, fits, font_scales, bold, family_overrides, mono_quant } = p;
            arena.clear();
            let corrected = base_spacing != 0.0
                || scratch.span_spacing.iter().flatten().any(|&(v, _)| v != 0.0)
                || exact.iter().any(|&(_, v)| v != 0.0);
            let default_feats = resolve_default_features(
                mono_style,
                style.tracking == 0.0 && corrected,
                stripped || !style.features.is_empty(),
                features,
                explicit_trak,
                ligated_features,
                unligated.as_ref(),
                predicted_family_feats.as_deref(),
            );
            let default_lh = match line_height_mode {
                LineHeightMode::Relative | LineHeightMode::Absolute | LineHeightMode::TopAligned => {
                    EngineLineHeight::Absolute(line_px * scale)
                }
                LineHeightMode::FontMetrics => EngineLineHeight::MetricsRelative(1.0),
            };
            let default_va = if line_height_mode == LineHeightMode::TopAligned {
                EngineVerticalAlign::TOP
            } else {
                EngineVerticalAlign::BASELINE
            };
            let mut default_span = SpanInput::plain(sans_ids.clone(), style.size * scale);
            default_span.weight = FontWeight::new(style.weight);
            default_span.font_style = if style.italic { FontStyle::Italic } else { FontStyle::Normal };
            default_span.line_height = default_lh;
            default_span.vertical_align = default_va;
            default_span.letter_spacing = base_spacing * scale;
            default_span.word_spacing = if fit { -justify::BASE_EM * style.size * scale } else { 0.0 };
            default_span.locale = engine_lang;
            default_span.features = default_feats.as_slice();
            default_span.variations = default_vars.as_slice();
            default_span.overflow_wrap = wrap_anywhere;

            for (range, lang) in &scratch.lang_overrides {
                arena.push(range.clone(), Prop::Locale(*lang));
            }
            prepare::push_no_wrap_props(arena, text, &scratch.no_wrap);
            let mono_stack_idx = mono_ids.as_ref().map(|m| arena.intern_families(m.clone()));
            let mono_feats_idx = has_mono_span
                .then(|| arena.intern_features(InlineFeatures::from_slice(mono_span_feats.as_ref())));
            push_span_props(
                arena, fonts, aliases, text, spans, style, scale, line_height_mode, rel_ratio,
                mono_stack_idx, mono_feats_idx, &base_axes, base_spacing, mono_style, corrected, scratch,
            );
            for ov in family_overrides {
                let reenable = !ov.is_mono && style.tracking == 0.0 && corrected;
                let fi = arena.intern_features(InlineFeatures::from_slice_with_ligatures(
                    &ov.features,
                    reenable,
                ));
                arena.push(ov.range.clone(), Prop::Features(fi));
            }
            prepare::push_span_line_height_modes(
                arena, text, &flat_styles, &resized_ranges, line_height_mode, line_px, rel_ratio, scale,
            );
            for (i, (range, stack)) in scratch.resolved_styles.scripts.iter().enumerate() {
                let primary_len = scratch.resolved_styles.script_primary_lens.get(i).copied().unwrap_or(stack.len());
                let fi = arena.intern_families(resolve_family_stack_split(fonts, aliases, stack, primary_len));
                arena.push(range.clone(), Prop::Families(fi));
            }
            for (range, w) in weights {
                arena.push(range.clone(), Prop::Weight(FontWeight::new(*w)));
            }
            for (range, lh) in fits {
                arena.push(range.clone(), Prop::LineHeight(EngineLineHeight::Absolute(*lh * scale)));
            }
            for (range, sz) in font_scales {
                arena.push(range.clone(), Prop::FontSize(*sz * scale));
            }
            for &(ref range, offset, expand) in &scratch.resolved_styles.baselines {
                arena.push(range.clone(), Prop::VerticalAlign(EngineVerticalAlign::length(offset * scale)));
                if !expand {
                    arena.push(range.clone(), Prop::LineHeight(EngineLineHeight::Absolute(0.0)));
                }
            }
            for range in bold {
                arena.push(range.clone(), Prop::SynthBold(true));
            }
            for (range, stack) in &scratch.routed {
                let fi = arena.intern_families(resolve_family_stack_split(fonts, aliases, &scratch.stacks[*stack], scratch.stack_primary_lens[*stack]));
                arena.push(range.clone(), Prop::Families(fi));
            }
            for (range, stack) in &pua_routed {
                let fi = arena.intern_families(resolve_family_stack(fonts, aliases, &pua_stacks[*stack]));
                arena.push(range.clone(), Prop::Families(fi));
            }
            for (range, v) in &span_ls.pushed {
                arena.push(range.clone(), Prop::LetterSpacing(*v * scale));
            }
            for (range, v) in exact {
                arena.push(range.clone(), Prop::LetterSpacing(*v * scale));
            }
            for (range, v) in &widen {
                arena.push(range.clone(), Prop::WordSpacing(*v * scale));
            }
            let exact_map = if bold.is_empty() || exact.is_empty() {
                SpanMap::empty()
            } else {
                SpanMap::new(exact.iter().map(|(r, v)| (r.clone(), *v)))
            };
            for range in bold {
                let at = range.start;
                let v = exact_map.get(at).unwrap_or_else(|| {
                    span_ls.given_at(at, given_map.get(at).map_or(base_spacing, |v| v.0))
                });
                arena.push(range.clone(), Prop::LetterSpacing((v + synthetic_bold::ADVANCE) * scale));
            }
            for (range, v) in &mono_quant.spacings {
                arena.push(range.clone(), Prop::LetterSpacing(*v * scale));
            }
            for (range, shift_px) in &mono_quant.shifts {
                arena.push(range.clone(), Prop::MonoShiftPx(*shift_px));
            }
            if base_spacing != 0.0
                || scratch.span_spacing.iter().any(|v| v.is_some_and(|(s, _)| s != base_spacing))
                || !span_ls.is_empty()
                || exact.iter().any(|&(_, v)| v != 0.0)
                || !bold.is_empty()
                || !mono_quant.spacings.is_empty()
            {
                prepare::ensure_zero_spacing(text, scan, zs.0, zs.1);
                for range in zs.0.iter() {
                    arena.push(range.clone(), Prop::LetterSpacing(0.0));
                }
            }
            push_inline_boxes(arena, scratch, engine_boxes);
            arena.with_composed(compose, text, scan.is_ascii, &default_span, |override_spans| {
            if can_record_incr {
                final_default_span = if override_spans.is_empty() {
                    Some(incremental::OwnedDefaultSpan::from_span_input(&default_span, 0, None))
                } else if override_spans.len() == 1 && override_spans[0].range == (0..text.len()) {
                    Some(incremental::OwnedDefaultSpan::from_span_input(&override_spans[0], 1, None))
                } else if exact.is_empty()
                    && weights.is_empty()
                    && fits.is_empty()
                    && font_scales.is_empty()
                    && bold.is_empty()
                    && family_overrides.is_empty()
                    && mono_quant.is_empty()
                {
                    Some(incremental::OwnedDefaultSpan::from_span_input(&default_span, 0, None))
                } else {
                    None
                };
            }
            engine_scratch.shaper.ascii_font_hint = None;
            final_certified_ascii = None;
            engine_scratch.shaper.clear_last_certified_ascii_table();
            let recycled = recycled_shaped.or_else(|| target.take_shaped_if_unique());
            let shaped = crate::fonts::web_fallback::with_platform_family_scope(
                text, sans, mono, mono_style, spans, &scratch.resolved_styles.families,
                || {
                    engine_scratch.shape_analyzed_paragraph_with_recycled(
                        text,
                        &default_span,
                        override_spans,
                        engine_boxes,
                        true,
                        fonts,
                        recycled,
                    )
                },
            );
            final_certified_ascii = engine_scratch.shaper.take_last_certified_ascii_table();
            line_break::break_new(
                engine_scratch,
                target,
                shaped,
                orig_text,
                blocks,
                spec.code_block,
                text_indent,
                hanging_indent,
                spec.line_layouts,
                indented,
                style.size,
                scale,
                max_width,
                wrap_anywhere,
                pretty,
                &scratch.no_wrap,
                fit.then_some(-justify::BASE_EM * style.size * scale),
                align,
            );
            });
        };
        build_into(
            layout, &mut self.engine_scratch, &self.font_state.fonts, &self.font_state.family_aliases,
            &mut arena, &mut compose, &mut engine_boxes, (&mut zero_spacing, &mut zero_spacing_ready), recycled_shaped,
            BuildPass { exact: &pre_exact, weights: &weights, fits: &pre_fits, font_scales: &[], bold: &pre_bold, family_overrides: &[], mono_quant: &no_quant },
        );
        let plain_ascii_clean = scan.is_ascii
            && spans.is_empty() && flat_styles.is_empty() && no_inline_extras
            && script_runs.is_empty() && !system && base_trak == 0.0 && style.size > 0.0
            && self.plain_ascii_single_face_clean(layout, predicted_family_feats.as_deref(), scan.has_ctrl);
        if !plain_ascii_clean {
            let font_scales = if crate::fonts::optical_scale::has_any() {
                if has_mono_span && !built_mono_spans {
                    mono_spans = SpanMap::new(spans.iter().filter(|s| s.mono).map(|s| (s.start as usize..s.end as usize, ())));
                }
                self.optical_scale_corrections(layout, text, scale, style.family, &flat_styles, &mono_spans, &script_runs)
            } else { Vec::new() };
            let family_overrides = self.family_feature_overrides(
                layout, text, mono_style, &mono_spans, &flat_styles, features, explicit_trak,
                &scratch.resolved_styles.features, predicted_family_feats.as_deref(),
            );
            let weight_corr = self.verify_weights(system, &weights, &weight_map, style, layout);
            if !weight_corr.is_empty() || !font_scales.is_empty() || !family_overrides.is_empty() {
                applied_pre_exact = false;
                weights.extend(weight_corr);
                build_into(
                    layout, &mut self.engine_scratch, &self.font_state.fonts, &self.font_state.family_aliases,
                    &mut arena, &mut compose, &mut engine_boxes, (&mut zero_spacing, &mut zero_spacing_ready), None,
                    BuildPass { exact: &[], weights: &weights, fits: &pre_fits, font_scales: &font_scales, bold: &pre_bold, family_overrides: &family_overrides, mono_quant: &no_quant },
                );
            }
            let mut fits = if (!pre_fits_exact_empty || !font_scales.is_empty())
                && !fit_rooms.is_empty()
                && let Some(strut) = strut
            {
                #[cfg(test)]
                { self.family_stacks.mono_fits_post_calls += 1; }
                inline_fit::mono_fits(layout, &fit_rooms, style, scale, strut)
            } else {
                Vec::new()
            };
            if !fits.is_empty() && !flat_styles.is_empty() {
                fits.retain(|(r, _)| {
                    !flat_styles.iter().any(|s| {
                        s.span_line_height_mode().is_some_and(|m| m != LineHeightMode::Relative)
                            && (s.start() as usize) < r.end
                            && r.start < (s.end() as usize)
                    })
                });
            }
            let bolds = system && (style.weight >= 600.0 || spans.iter().any(|s| s.weight.is_some_and(|w| w >= 600.0)));
            let bold = if bolds {
                system_weight::synthetic_bold(&mut self.font_state.system_faces, &self.font_state.fonts, &self.font_state.font_files, layout, wanted)
            } else {
                Vec::new()
            };
            if fits != pre_fits || bold != pre_bold {
                applied_pre_exact = false;
                build_into(
                    layout, &mut self.engine_scratch, &self.font_state.fonts, &self.font_state.family_aliases,
                    &mut arena, &mut compose, &mut engine_boxes, (&mut zero_spacing, &mut zero_spacing_ready), None,
                    BuildPass { exact: &[], weights: &weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &no_quant },
                );
            }
            self.ensure_exact_zero_spacing(layout, text, scan, applied_pre_exact, given_map.is_empty(), base_trak, base_spacing, style.size, scale, &mut zero_spacing, &mut zero_spacing_ready);
            let (mut exact, rebuild_exact) = self.resolve_exact_spacings(
                layout, text.len(), &zero_spacing, style, base_trak, base_spacing, scale,
                predicted_tracked, explicit_trak, &span_ls, &given_map, pre_trak_eligible,
                applied_pre_exact, !font_scales.is_empty(), &pre_exact, &trak_spacing,
            );
            if scan.may_have_guarded_symbol
                && scale.is_finite()
                && scale > 0.0
                && crate::layout::symbol_spacing::guarded_symbol_span(text).is_some()
            {
                // Compute collision clearance on the canonical unwrapped, start-aligned,
                // unindented break so Stage-1 `ShapedParagraph` advances remain independent of
                // wrap width, alignment, and indentation across cached and paragraph rebreaks.
                let canonical = !indented
                    && !has_indented_blocks
                    && spec.line_layouts.is_empty()
                    && text_indent == 0.0
                    && hanging_indent == crate::HangingIndent::None
                    && !fit
                    && !pretty
                    && align == Alignment::Start
                    && (max_width.is_none()
                        || (!layout.is_rtl()
                            && layout.shaped.para_base_levels.is_empty()
                            && layout.line_extras.is_empty()
                            && layout.lines().all(|l| {
                                matches!(
                                    l.break_reason(),
                                    crate::BreakReason::None | crate::BreakReason::Explicit
                                )
                            })));
                let base_at = |at: usize| span_ls.given_at(at, given_map.get(at).map_or(base_spacing, |v| v.0));
                if canonical {
                    crate::layout::symbol_spacing::merge_symbol_spacing(
                        layout, text, scale, &mut exact, base_at,
                    );
                } else {
                    let mut probe = BrokenParagraph::default();
                    self.engine_scratch.rebreak_into(
                        &mut probe,
                        Arc::clone(&layout.shaped),
                        &EngineBreakParams::default(),
                    );
                    crate::layout::symbol_spacing::merge_symbol_spacing(
                        &probe, text, scale, &mut exact, base_at,
                    );
                }
            }
            if !exact.is_empty() || rebuild_exact {
                build_into(
                    layout, &mut self.engine_scratch, &self.font_state.fonts, &self.font_state.family_aliases,
                    &mut arena, &mut compose, &mut engine_boxes, (&mut zero_spacing, &mut zero_spacing_ready), None,
                    BuildPass { exact: &exact, weights: &weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &no_quant },
                );
            }
            if needs_mono_quant {
                #[cfg(test)]
                { self.family_stacks.mono_quant_calls += 1; }
                let mono_quant = self.mono_cell_quantization(
                    layout, text, spans, &flat_styles, style, scale, mono_style, &mono_spans,
                    base_spacing, &given_map, &span_ls, &exact, &bold,
                );
                if !mono_quant.is_empty() {
                    build_into(
                        layout, &mut self.engine_scratch, &self.font_state.fonts, &self.font_state.family_aliases,
                        &mut arena, &mut compose, &mut engine_boxes, (&mut zero_spacing, &mut zero_spacing_ready), None,
                        BuildPass { exact: &exact, weights: &weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &mono_quant },
                    );
                }
            }
        }
        if pre_exact.capacity() > 0 {
            self.engine_scratch.shaper.put_pre_trak_scratch(pre_exact);
        }
        self.request_on_demand_fonts(
            layout, text, style, spans, sans, mono,
            &scratch.resolved_styles.families, &scratch.resolved_styles.scripts, &scratch.routes,
        );
        self.check_embedded_inter_demand(layout, text, style, spans, &flat_styles);
        if !self.font_state.has_unresolved_fallback && crate::layout::shape_styles::layout_has_notdef(layout) {
            self.font_state.has_unresolved_fallback = true;
        }
        drop(build_into);
        scratch.arena = arena;
        scratch.compose = compose;
        scratch.engine_boxes = engine_boxes;
        if !zero_spacing.is_empty() { scratch.dirty |= crate::layout::shape_styles::DIRTY_ZERO_SPACING; }
        scratch.zero_spacing = zero_spacing;
        scratch.dirty |= crate::layout::shape_styles::DIRTY_ARENA;
        let finished = self.finish_cold_layout(
            layout_rc, recycled_cap, text, max_width, keep, stamp_id,
            plain_single && !scan.has_newline, cache, shape_key, key, g,
        );
        if let Some(owned_span) = final_default_span
            && finished.shaped.para_base_levels.is_empty()
            && finished.shaped.isolate_events.is_empty()
            && finished.shaped.inline_boxes.is_empty()
        {
            let cert = final_certified_ascii.filter(|_| {
                finished.shaped.runs.len() == 1 && finished.shaped.faces.len() == 1 && !finished.shaped.base_level.is_rtl()
            });
            self.record_incremental_slot(
                spec, scale, max_width, keep, stamp_id, base, byte_order,
                no_wrap_analysis, allow_keyboard_route, shape_key, key, &finished, owned_span, cert,
            );
        }
        finished
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_cold_layout(
        &mut self,
        layout_rc: Rc<BrokenParagraph>,
        recycled_cap: usize,
        text: &str,
        max_width: Option<f32>,
        keep: Keep,
        stamp_id: bool,
        plain_single_line: bool,
        cache: bool,
        shape_key: u64,
        key: u64,
        g: u32,
    ) -> Rc<BrokenParagraph> {
        if stamp_id {
            crate::layout::id::stamp(&layout_rc);
        } else {
            crate::layout::id::forget(&layout_rc);
        }
        if cache {
            let adv = crate::layout::cache::single_line_advance(&layout_rc, text, plain_single_line);
            self.layouts.insert(
                key,
                Entry::new(layout_rc.clone(), g, text.len(), shape_key)
                    .with_min_cost(recycled_cap)
                    .with_single_line_adv(adv)
                    .with_unconstrained(max_width.is_none()),
            );
            self.layouts.prime_l1(key, g, &layout_rc);
            self.shape_index.insert(shape_key, key);
        } else if keep == Keep::Owned && recycled_cap > 0 {
            self.layouts.remember_owned_cap(&layout_rc, text.len(), recycled_cap);
        }
        layout_rc
    }
}

#[cfg(test)]
#[path = "cold_tests.rs"]
mod tests;

#[cfg(test)]
mod fallback_skip_tests {
    use super::prepare::TextScanFlags;
    use crate::fonts::blob::FontBlob;
    use crate::fonts::collection::FontCollection;
    use crate::fonts_tests::system_fonts::tests::make_test_font;
    use crate::{Family, FontConfig, RichLayoutOptions, Span, SpanStyle, TextStyle, TextSystem};

    #[test]
    fn text_scan_flags_tracks_ext_punct_without_widening_ui_punct() {
        let ext = TextScanFlags::scan("a\u{202F}\u{200B}\u{2066}\u{2069}b");
        assert!(!ext.is_ascii);
        assert!(!ext.is_ascii_or_ui_punct);
        assert_eq!(ext.ui_punct_mask, 0);
        assert!(ext.is_ascii_or_ext_punct);
        assert_eq!(ext.ext_punct_mask, (1 << 10) | (1 << 11) | (1 << 12) | (1 << 13));

        let ui = TextScanFlags::scan("a\u{00B7}\u{2022}b");
        assert!(ui.is_ascii_or_ui_punct);
        assert!(ui.is_ascii_or_ext_punct);
        assert_eq!(ui.ui_punct_mask, (1 << 0) | (1 << 1));
        assert_eq!(ui.ext_punct_mask, (1 << 0) | (1 << 1));

        let mixed = TextScanFlags::scan("a\u{202F}é");
        assert!(!mixed.is_ascii_or_ui_punct);
        assert!(!mixed.is_ascii_or_ext_punct);
    }

    #[test]
    fn load_fallbacks_skipped_only_when_nnbsp_covered_and_no_overrides() {
        let ascii: Vec<char> = (b' '..=b'~').map(char::from).collect();
        let mut with_nnbsp = ascii.clone();
        with_nnbsp.push('\u{202F}');
        let has_sans = make_test_font("HasNnbspSans", &with_nnbsp, false);
        let has_mono = make_test_font("HasNnbspMono", &with_nnbsp, false);
        let no_nnbsp = make_test_font("NoNnbspSans", &ascii, false);
        let swapped_sans = make_test_font("HasNnbspSans", &ascii, false);

        let mut ts = TextSystem::with_config(
            FontConfig::new()
                .families("HasNnbspSans", "HasNnbspMono")
                .bundled_fonts(false)
                .system_fonts(false)
                .with_font(has_sans)
                .with_font(has_mono)
                .with_font(no_nnbsp),
        );
        let style = TextStyle::new(14.0, 400.0);

        // ZWSP/LRI/PDI alone skip load_fallbacks without querying NNBSP coverage.
        let _ = ts.layout_rich("a\u{200B}\u{2066}b\u{2069}c", &[], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 0);
        assert_eq!(ts.font_state.active_ids.nnbsp_cov_misses(), 0);

        // Covered NNBSP probes once, then hits cache without calling load_fallbacks.
        let _ = ts.layout_rich("a\u{202F}b", &[], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 0);
        assert_eq!(ts.font_state.active_ids.nnbsp_cov_misses(), 1);
        let _ = ts.layout_rich("c\u{202F}d", &[], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 0);
        assert_eq!(ts.font_state.active_ids.nnbsp_cov_misses(), 1);
        assert!(ts.font_state.active_ids.nnbsp_cov_hits() >= 1);

        // Mono span also covered skips load_fallbacks.
        let _ = ts.layout_rich("e\u{202F}f", &[Span::new(0, 1).mono()], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 0);

        // SpanStyle::family forces load_fallbacks when NNBSP is present.
        let _ = ts.layout_rich_styled(
            "g\u{202F}h",
            &[],
            &[SpanStyle::new(0, 1).family("NoNnbspSans")],
            style,
            1.0,
            None,
            RichLayoutOptions::default(),
        );
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 1);

        // Family::Named forces load_fallbacks.
        let named = TextStyle { family: Family::Named("HasNnbspSans"), ..style };
        let _ = ts.layout_rich("i\u{202F}j", &[], named, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 2);

        // Mono slot lacking NNBSP forces load_fallbacks when a mono span is present.
        ts.set_families("HasNnbspSans", "NoNnbspSans");
        let _ = ts.layout_rich("k\u{202F}l", &[Span::new(0, 1).mono()], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 3);

        // Custom sans font lacking NNBSP forces load_fallbacks.
        ts.set_families("NoNnbspSans", "HasNnbspMono");
        let _ = ts.layout_rich("m\u{202F}n", &[], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 4);

        // Distinct FontCollection with the same family name & family_count invalidates cache.
        ts.set_families("HasNnbspSans", "HasNnbspMono");
        let mut col1 = FontCollection::new();
        col1.register_fonts(FontBlob::from_vec(make_test_font("HasNnbspSans", &with_nnbsp, false)), None);
        ts.font_state.fonts = col1;
        let _ = ts.layout_rich("o\u{202F}p", &[], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 4);

        let mut col2 = FontCollection::new();
        col2.register_fonts(FontBlob::from_vec(swapped_sans), None);
        assert_eq!(col2.family_count(), ts.font_state.fonts.family_count());
        ts.font_state.fonts = col2;
        let _ = ts.layout_rich("q\u{202F}r", &[], style, 1.0, None);
        assert_eq!(ts.font_state.active_ids.load_fallbacks_calls(), 5);
    }
    #[test]
    fn zero_spacing_ranges_fast_path_matches_char_indices() {
        use crate::engine::ascii_table::PUNCT_CHARS;

        for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
            assert_eq!(
                super::super::is_zero_width_format_control(ch),
                slot >= 11,
                "PUNCT_CHARS[{slot}] = {ch:?}",
            );
        }
        let mut all_punct = String::new();
        for &ch in &PUNCT_CHARS {
            all_punct.push('x');
            all_punct.push(ch);
        }
        let cases = [
            "",
            "plain ascii 123",
            "\u{200B}",
            "\u{2066}",
            "\u{2069}",
            "\u{200B}\u{2066}\u{2069}",
            "a\u{202F}\u{202F}\u{2066}code\u{2069}\u{202F}\u{202F}\u{200B}b",
            "·•×–—…‘’“”\u{202F}",
            all_punct.as_str(),
        ];
        let (mut fast, mut slow) = (Vec::new(), Vec::new());
        for s in cases {
            super::super::zero_spacing_ranges_into(s, true, &mut fast);
            super::super::zero_spacing_ranges_into(s, false, &mut slow);
            assert_eq!(fast, slow, "mismatch for {s:?}");
        }
        // Non-ext-punct controls use the general `char_indices` path.
        let general = "a\u{00AD}\u{061C}b\u{200E}\u{200F}\u{202A}\u{202E}\u{2060}\u{2064}\u{2066}\u{2069}\u{FEFF}c";
        let mut expected: Vec<std::ops::Range<usize>> = Vec::new();
        for (i, c) in general.char_indices() {
            if super::super::is_zero_width_format_control(c) {
                let end = i + c.len_utf8();
                match expected.last_mut() {
                    Some(last) if last.end == i => last.end = end,
                    _ => expected.push(i..end),
                }
            }
        }
        super::super::zero_spacing_ranges_into(general, false, &mut slow);
        assert_eq!(slow, expected);
    }

    #[test]
    fn predict_and_post_mono_fits_parity_and_skip_gates() {
        use crate::engine::ascii_table::PUNCT_CHARS;
        use crate::layout::inline_fit::{is_pad_char, is_pad_str, mono_fits, predict_mono_fits};
        use crate::layout::shape_styles::ShapedPill;
        use crate::LineHeightMode;

        // `is_pad_str` must match `char::is_whitespace || is_zero_width_format_control` across all ASCII (incl. VT).
        assert!(!is_pad_str(""));
        for b in 0u8..128 {
            let ch = char::from(b);
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            assert_eq!(is_pad_str(s), is_pad_char(ch), "ASCII byte {b:#04x}");
        }
        for &ch in &PUNCT_CHARS {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            assert_eq!(is_pad_str(s), is_pad_char(ch), "punct {ch:?}");
        }
        for s in ["\u{00A0}", "\u{2000}", "\u{00AD}", "\u{FEFF}", "\u{3000}", " \u{000B}\u{202F}\u{2066}", "\u{202F}x", "é"] {
            assert_eq!(is_pad_str(s), s.chars().all(is_pad_char), "str {s:?}");
        }

        const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
        const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");
        let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
        let strut = ts.primary_extents(Family::Sans, 400.0, false).unwrap();

        // Standard Markdown inline code (14/22.4, 9.634 pt pad) fits inside strut and skips post-pass.
        let relaxed = TextStyle::new(14.0, 400.0).lh(22.4);
        let s = "say \u{202f}\u{202f}\u{2066}ok\u{2069}\u{202f}\u{202f} now";
        let open = "say ".len();
        let code_start = s.find("ok").unwrap();
        let code_end = code_start + 2;
        let close_end = s.find(" now").unwrap();
        let relaxed_spans = [
            Span::new(open, code_start).size(9.634),
            Span::new(code_start, code_end).mono().size(12.25),
            Span::new(code_end, close_end).size(9.634),
        ];
        let (pre, rooms, exact_empty) = predict_mono_fits(s, &relaxed_spans, &[], &[], relaxed, 1.0, strut, true);
        assert!(pre.is_empty() && exact_empty);
        let post0 = ts.family_stacks.mono_fits_post_calls;
        let laid = ts.layout_rich(s, &relaxed_spans, relaxed, 1.0, None);
        assert_eq!(ts.family_stacks.mono_fits_post_calls, post0);
        assert_eq!(mono_fits(&laid, &rooms, relaxed, 1.0, strut), pre);

        // Tight strut (14/15, 13.5 pt pad) overflows: runs post-pass and matches `predict_mono_fits`.
        let tight = TextStyle::new(14.0, 400.0).lh(15.0);
        let tight_spans = [
            Span::new(open, code_start).size(13.5),
            Span::new(code_start, code_end).mono().size(9.0),
            Span::new(code_end, close_end).size(13.5),
        ];
        let (pre_t, rooms_t, exact_empty_t) = predict_mono_fits(s, &tight_spans, &[], &[], tight, 1.0, strut, true);
        assert!(!pre_t.is_empty() && !exact_empty_t);
        let laid_t = ts.layout_rich(s, &tight_spans, tight, 1.0, None);
        assert_eq!(ts.family_stacks.mono_fits_post_calls, post0 + 1);
        assert_eq!(mono_fits(&laid_t, &rooms_t, tight, 1.0, strut), pre_t);

        // Replacement pill (`stands.is_some()`) and overlapping non-room sized span both force `exact_empty = false`.
        let pill = [ShapedPill { idx: 0, range: 0..1, lead: 0.0, trail: 0.0, stands: Some((10.0, 8.0)), bare_icon: false }];
        assert!(!predict_mono_fits(s, &relaxed_spans, &[], &pill, relaxed, 1.0, strut, true).2);
        let overlap_spans = [
            Span::new(open, code_start).size(9.634),
            Span::new(open, open + 3).size(15.0),
            Span::new(code_start, code_end).mono(),
        ];
        assert!(!predict_mono_fits(s, &overlap_spans, &[], &[], relaxed, 1.0, strut, true).2);

        // Non-`Relative` `SpanStyle` masking a coalesced overflowing entry must still leave `exact_empty = false`.
        let masked_text = "  a";
        let masked_spans = [Span::new(0, 1).size(13.5), Span::new(1, 2).size(13.5), Span::new(2, 3).mono()];
        let masked_styles = [SpanStyle::new(0, 1).line_height_mode(LineHeightMode::Absolute)];
        let (masked_pre, _, masked_exact_empty) =
            predict_mono_fits(masked_text, &masked_spans, &masked_styles, &[], tight, 1.0, strut, true);
        assert!(masked_pre.is_empty() && !masked_exact_empty);

        // `> 8` disjoint rooms spill to `SpanMap` and overlapping rooms resolve identically to `mono_fits`.
        let mut many_text = String::new();
        let mut many_spans = Vec::new();
        for i in 0..10 {
            let a = many_text.len();
            many_text.push(' ');
            many_spans.push(Span::new(a, a + 1).size(if i % 2 == 0 { 13.5 } else { 9.634 }));
            many_text.push('x');
        }
        many_spans.push(Span::new(1, 2).mono());
        let (many_pre, many_rooms, _) = predict_mono_fits(&many_text, &many_spans, &[], &[], tight, 1.0, strut, true);
        let many_laid = ts.layout_rich(&many_text, &many_spans, tight, 1.0, None);
        assert_eq!(mono_fits(&many_laid, &many_rooms, tight, 1.0, strut), many_pre);
    }

    #[test]
    fn primary_extents_stays_bounded_and_trims_at_rest() {
        const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
        let mut text = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
        for i in 0..12 {
            let _ = text.primary_extents(Family::Sans, 300.0 + i as f32 * 25.0, false);
        }
        assert_eq!(text.font_state.primary_extents.len(), 12);
        text.rest();
        assert_eq!(text.font_state.primary_extents.len(), 12);

        for i in 0..300 {
            let _ = text.primary_extents(Family::Sans, 300.0 + i as f32 * 1.1, false);
            assert!(text.font_state.primary_extents.len() <= 256);
        }
        for i in 0..100 {
            let _ = text.primary_extents(Family::Sans, 100.0 + i as f32 * 2.5, true);
        }
        assert!(text.font_state.primary_extents.len() > 64);
        text.rest();
        assert_eq!(text.font_state.primary_extents.len(), 0);
        assert!(text.font_state.primary_extents.capacity() <= 64);
        text.release_hidden();
        assert_eq!(text.font_state.primary_extents.capacity(), 0);
    }

    #[test]
    fn runs_need_exact_spacing_checks_zero_size_only_when_base_spacing_significant() {
        const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
        let mut ts = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
        let layout = ts.layout_rich("ab", &[Span::new(0, 1).size(0.0)], TextStyle::new(14.0, 400.0), 1.0, None);
        assert!(ts.runs_need_exact_spacing(&layout, 0.5, 1.0));
        assert!(ts.runs_need_exact_spacing(&layout, -0.5, 1.0));
        assert!(!ts.runs_need_exact_spacing(&layout, 0.0, 1.0));
        assert!(!ts.runs_need_exact_spacing(&layout, 1e-5, 1.0));
    }

    #[test]
    fn text_scan_flags_swar_matches_scalar_reference() {
        fn scan_scalar(text: &str) -> TextScanFlags {
            let bytes = text.as_bytes();
            let (mut non_ascii, mut has_ctrl, mut first_tab) = (0u8, false, None);
            let (mut has_newline, mut has_para_sep) = (false, false);
            let (mut may_have_cjk_lang, mut may_have_guarded_symbol) = (false, false);
            let (mut non_ui_punct, mut non_ext_punct) = (false, false);
            let (mut ui_punct_mask, mut ext_punct_mask) = (0u16, 0u16);
            let mut i = 0;
            while i < bytes.len() {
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
            TextScanFlags {
                is_ascii: non_ascii == 0,
                is_ascii_or_ui_punct: !non_ui_punct,
                is_ascii_or_ext_punct: !non_ext_punct,
                ui_punct_mask,
                ext_punct_mask,
                has_ctrl,
                first_tab,
                has_newline,
                has_para_break: has_newline || has_para_sep,
                may_have_cjk_lang,
                may_have_guarded_symbol,
            }
        }

        // Verify the SWAR printable-ASCII predicate on every single byte 0x00..=0xFF in every lane.
        const LO: u64 = 0x0101_0101_0101_0101;
        const HI: u64 = 0x8080_8080_8080_8080;
        for fill in [0x20u8, b'A', 0x7E] {
            for lane in 0..8usize {
                for b in 0u8..=255 {
                    let mut buf = [fill; 8];
                    buf[lane] = b;
                    let w = u64::from_ne_bytes(buf);
                    let fast_ok = ((w | w.wrapping_add(LO) | w.wrapping_sub(LO * 0x20)) & HI) == 0;
                    let exact_ok = (0x20..=0x7E).contains(&b);
                    assert_eq!(fast_ok, exact_ok, "fill={fill:#x} lane={lane} b={b:#x}");
                }
            }
        }

        // Verify all ASCII bytes and representative UTF-8 punct/bidi/CJK/symbol scalars at offsets 0..8.
        let mut samples: Vec<String> = (0u8..=0x7F).map(|b| (b as char).to_string()).collect();
        for ch in [
            '\u{0080}', '\u{00B7}', '\u{00D7}', '\u{00E9}', '\u{1000}', '\u{200B}',
            '\u{2013}', '\u{2014}', '\u{2022}', '\u{2026}', '\u{2028}', '\u{2029}',
            '\u{202F}', '\u{2066}', '\u{2069}', '\u{20D0}', '\u{2190}', '\u{2713}',
            '\u{2B50}', '\u{4E2D}', '\u{FFFD}', '\u{10000}', '\u{1F680}', '\u{20000}',
        ] {
            samples.push(ch.to_string());
        }
        for s in &samples {
            for off in 0..8usize {
                for tail in [0usize, 1, 7, 8, 9] {
                    let mut text = "a".repeat(off);
                    text.push_str(s);
                    text.push_str(&"~".repeat(tail));
                    assert_eq!(TextScanFlags::scan(&text), scan_scalar(&text), "off={off} tail={tail} s={s:?}");
                }
            }
        }
        assert_eq!(TextScanFlags::scan(""), scan_scalar(""));
        for len in 0..24usize {
            let s = "0123456789abcdefghijklm"[..len].to_string();
            assert_eq!(TextScanFlags::scan(&s), scan_scalar(&s));
        }
        // Verify `from_le_bytes` + `trailing_zeros() >> 3` reports the exact first non-printable lane.
        for lane in 0..8usize {
            for b in 0u8..=255 {
                if (0x20..=0x7E).contains(&b) {
                    continue;
                }
                for poison in [0x00u8, 0x1F, 0x41, 0x7F, 0x80, 0xFF] {
                    let mut buf = [b'A'; 8];
                    buf[lane] = b;
                    buf[lane + 1..].fill(poison);
                    let w = u64::from_le_bytes(buf);
                    let bad = (w | w.wrapping_add(LO) | w.wrapping_sub(LO * 0x20)) & HI;
                    assert_ne!(bad, 0);
                    assert_eq!((bad.trailing_zeros() >> 3) as usize, lane);
                }
            }
        }
        for s in ["", "abc", "a\nb", "a\tb", "a\x01b", "a\u{00B7}b", "a\u{202F}\u{2066}b", "a\u{05D0}"] {
            let f = TextScanFlags::scan(s);
            let h = f.analysis_hint();
            let ok = !f.has_ctrl && f.first_tab.is_none();
            assert_eq!(h.is_plain_ascii, f.is_ascii && ok);
            assert_eq!(h.is_plain_ascii_or_ext_punct, f.is_ascii_or_ext_punct && ok);
            assert_eq!(h.has_newline, f.has_newline);
            assert_eq!(h.ext_punct_mask, f.ext_punct_mask);
        }
    }
}
