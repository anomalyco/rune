//! Build a cold layout using first-party Stage-1 [`ShapedParagraph`] + Stage-2 [`BrokenParagraph`],
//! reusing its backing `BrokenParagraph` across correction passes.

use rune_core::zeroize::Zeroizing;

use super::compose::resolve_engine_variations;
use super::*;

#[path = "cold_ascii.rs"]
mod ascii;
#[path = "pre_trak.rs"]
mod pre_trak;
#[path = "rich.rs"]
mod rich;
pub(crate) use ascii::printable_ascii_fully_covered_rune;
#[cfg(test)]
pub(crate) use ascii::take_plain_ascii_fast_hits;

const EXT_NNBSP_BIT: u16 = 1 << 10;
const EXT_ZW_FMT_MASK: u16 = (1 << 11) | (1 << 12) | (1 << 13);
const EXT_FMT_MASK: u16 = EXT_NNBSP_BIT | EXT_ZW_FMT_MASK;
const _: () = {
    use crate::engine::ascii_table::PUNCT_CHARS;
    assert!(PUNCT_CHARS[10] == '\u{202F}' && PUNCT_CHARS[11] == '\u{200B}');
    assert!(PUNCT_CHARS[12] == '\u{2066}' && PUNCT_CHARS[13] == '\u{2069}');
};

impl TextSystem {
    #[inline(never)]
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
        if let Some(l) = self.try_layout_stream_append(
            spec, scale, max_width, align, keep, no_wrap_analysis, stamp_id,
            allow_keyboard_route, byte_order, base, has_indented_blocks, fit, pretty,
            cache, no_inline_extras, plain_single, shape_key, key, g, scratch, prev_hint,
        ) {
            return l;
        }
        let balance = Self::balance_active(spec, max_width, align);
        let trimmed = spec.text_box_trim != crate::TextBoxTrim::None;
        let scan = prepare::TextScanFlags::scan(text);
        if scan.is_ascii_or_ui_punct
            && !scan.has_ctrl
            && scan.first_tab.is_none()
            && (!scan.has_newline || !pretty)
            && !balance && !trimmed && !spec.wrap_trailing_spaces
            && !text.is_empty()
            && plain_single
            && no_inline_extras
            && spans.is_empty()
            && span_styles.is_empty()
            && spec.has_default_font_extras()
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
        let flat_styles_buf = rich::flatten_span_styles_cow(span_styles);
        let flat_styles: &[crate::SpanStyle] = &flat_styles_buf;
        let first_tab = scan.first_tab;
        let widen = self.resolve_tab_widening(
            text, spans, flat_styles, mono_style, spec.mono_tab_columns, first_tab, style, scale, keep,
        );
        let spaced;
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
            self.load_span_and_script_families(flat_styles, &script_runs);
        }
        let only_ext_fmt = scan.is_ascii_or_ext_punct && (scan.ext_punct_mask & !EXT_FMT_MASK) == 0;
        if !only_ext_fmt {
            Self::populate_non_ascii_routes(text, style.family, allow_keyboard_route, self.font_state.text_emoji_fallback, flat_styles, scratch);
        }
        let language = match spec.language {
            Some(explicit) => Some(explicit),
            None => prepare::resolve_paragraph_languages(text, self.font_state.language, scan, scratch),
        };
        let has_resolved = !flat_styles.is_empty()
            || !script_runs.is_empty()
            || self.font_state.script_fallbacks.contains_key(b"Zmth");
        let needs_mono_quant = crate::layout::mono_cells::needs_quantization(
            text, spans, flat_styles, mono_style, has_mono_span,
            scan.is_ascii, scan.is_ascii_or_ext_punct, scan.ext_punct_mask, EXT_ZW_FMT_MASK,
        );
        let skip_fallbacks = self.should_skip_fallbacks(
            scan, only_ext_fmt, EXT_NNBSP_BIT, flat_styles, style, has_mono_span,
        );
        let built_mono_spans = has_mono_span
            && (!skip_fallbacks || !only_ext_fmt || has_resolved
                || !self.font_state.family_features.is_empty() || needs_mono_quant);
        let mut mono_spans = if built_mono_spans {
            SpanMap::new(spans.iter().filter(|s| s.mono).map(|s| (s.start as usize..s.end as usize, ())))
        } else { SpanMap::empty() };
        if !skip_fallbacks {
            self.load_cold_fallbacks(spec, text, flat_styles, &mono_spans, scratch, language);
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
        let trak_spacing = rich::TrakSpacing { scale, style_size: style.size, optical };
        let (base_trak, base_spacing) = self.predict_spacing(
            style, spans, predicted_tracked, explicit_trak, |t, sz, on| trak_spacing.eval(t, sz, on), scratch,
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
            std::borrow::Cow::Owned(crate::layout::span::with_ligatures_off(features))
        } else {
            std::borrow::Cow::Borrowed(&crate::layout::span::LIGATURES_OFF[..])
        };
        if has_resolved {
            scratch.dirty |= crate::layout::shape_styles::DIRTY_RESOLVED;
            self.resolve_span_and_script_styles_into(
                text, spans, flat_styles, &script_runs, style, features, &unligated, None,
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
            &keyboard_families,
        );
        let (extra_emoji_stacks, extra_emoji_routed) = self.route_emoji_stacks(
            text, scratch, flat_styles, &mono_spans, sans, sans_stack.tail_len(), mono,
            mono_tail_len, &preferred_emoji, &selected_emoji_sans, &selected_emoji_mono,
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
        let resized_ranges = rich::resized_span_ranges_if_needed(text, spans, flat_styles);
        let given_map = if spans.is_empty() || scratch.span_spacing.is_empty() {
            SpanMap::empty()
        } else {
            SpanMap::new(
                spans.iter().zip(&scratch.span_spacing).filter_map(|(s, &v)| v.map(|v| (span_range(s), v))),
            )
        };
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
            && spec.word_break == crate::WordBreak::Normal && !spec.wrap_trailing_spaces && spec.has_default_font_extras()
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
            && !pretty && !balance && !trimmed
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
        let mut pre_bold = if system { std::mem::take(&mut scratch.named_excluded) } else { Vec::new() };
        let mut weights = if system {
            scratch.dirty |= crate::layout::shape_styles::DIRTY_CUTS;
            let (fonts, sys_ids) = self.font_state.fonts_and_loaded_family_ids();
            predict_windows_weights_and_bold(
                fonts, sys_ids, text, spans, &weight_map,
                &scratch.resolved_styles.families, &scratch.resolved_styles.scripts,
                &scratch.routed, &extra_emoji_routed, &pua_routed, style, sans, mono,
                &mut scratch.cuts, &mut pre_bold,
            )
        } else {
            Vec::new()
        };
        if !spec.font_synthesis.weight { pre_bold.clear(); }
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
                    text, spans, flat_styles, &scratch.pills, style, scale, strut, has_mono_span,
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
            line_break_config(spec.word_break),
            &scratch.no_wrap,
            Some(prepare::TextScanFlags { first_tab: None, ..scan }.analysis_hint().with_compact(inline_boxes.is_empty() && !no_wrap_analysis && (byte_order || base != BaseDirection::Rtl))),
            &mut es.analysis,
        );
        prepare::ensure_pre_trak_zero_spacing(scan, text, is_secret, first_tab, spans, flat_styles, no_inline_extras, inline_boxes, system, mono_style, base_trak, &mut scratch.zero_spacing, &mut zero_spacing_ready);
        let (pre_trak_eligible, pre_exact) = if spec.has_default_font_extras() {
            self.prepare_pre_trak(
                scan, text, is_secret, first_tab, spans, flat_styles, no_inline_extras, inline_boxes,
                system, mono_style, base_trak, base_spacing, style, scale, fit, wrap_anywhere,
                engine_lang, predicted_tracked, &sans_ids, &pua_stacks, &pua_routed, &span_ls,
                &given_map, scratch, &mut arena, |t, sz, on| trak_spacing.eval(t, sz, on),
            )
        } else {
            (false, Vec::new())
        };
        let applied_pre_exact = !pre_exact.is_empty();
        let mut zero_spacing = std::mem::take(&mut scratch.zero_spacing);
        let build_ctx = rich::BuildCtx {
            spec, text, flat_styles, sans, mono, sans_ids: &sans_ids, mono_ids: mono_ids.as_ref(),
            base_axes: &base_axes, features, ligated_features, unligated: unligated.as_ref(),
            predicted_family_feats: predicted_family_feats.as_deref(),
            mono_span_feats: mono_span_feats.as_ref(), default_vars: default_vars.as_slice(),
            extra_emoji_stacks: &extra_emoji_stacks, extra_emoji_routed: &extra_emoji_routed,
            pua_stacks: &pua_stacks, pua_routed: &pua_routed, resized_ranges: &resized_ranges,
            widen: &widen, given_map: &given_map, span_ls: &span_ls, scratch, scale, platform_scale: self.platform_scale_for(scale), max_width,
            align, indented, has_indented_blocks, fit, pretty, mono_style, has_mono_span, stripped,
            selected_emoji_sans: &selected_emoji_sans, selected_emoji_mono: &selected_emoji_mono,
            explicit_trak, line_px, rel_ratio, base_spacing, engine_lang, scan, can_record_incr,
        };
        let mut bufs = rich::BuildBuffers {
            arena: &mut arena, compose: &mut compose, engine_boxes: &mut engine_boxes,
            zero_spacing: &mut zero_spacing, zero_spacing_ready: &mut zero_spacing_ready,
            final_default_span: &mut final_default_span,
            final_certified_ascii: &mut final_certified_ascii,
        };
        rich::run_build_pass(
            &build_ctx,
            &mut rich::BuildTargets {
                target: layout, engine_scratch: &mut self.engine_scratch,
                fonts: &self.font_state.fonts, aliases: &self.font_state.family_aliases,
                preferred_emoji: self.font_state.preferred_emoji.as_deref(),
                family_size_adjust: &self.font_state.family_size_adjust,
                family_size_adjust_blobs: &mut self.font_state.family_size_adjust_blobs,
            },
            &mut bufs,
            recycled_shaped,
            rich::BuildPass { exact: &pre_exact, weights: &weights, fits: &pre_fits, font_scales: &[], bold: &pre_bold, family_overrides: &[], mono_quant: &no_quant },
        );
        let plain_ascii_clean = scan.is_ascii
            && spans.is_empty() && flat_styles.is_empty() && no_inline_extras
            && script_runs.is_empty() && !system && base_trak == 0.0 && style.size > 0.0
            && self.plain_ascii_single_face_clean(layout, predicted_family_feats.as_deref(), scan.has_ctrl);
        if !plain_ascii_clean {
            let mut corr = rich::CorrectionCtx {
                script_runs: &script_runs, mono_spans: &mut mono_spans, built_mono_spans,
                needs_mono_quant, system, weight_map: &weight_map, weights: &mut weights,
                pre_fits: &pre_fits, fit_rooms: &fit_rooms, pre_fits_exact_empty, strut,
                pre_bold: &pre_bold, base_trak, predicted_tracked, pre_trak_eligible,
                applied_pre_exact, pre_exact: &pre_exact, trak_spacing,
            };
            self.run_correction_passes(&build_ctx, &mut corr, layout, &mut bufs);
        }
        if pre_exact.capacity() > 0 {
            self.engine_scratch.shaper.put_pre_trak_scratch(pre_exact);
        }
        self.finish_post_shape_fallbacks(&build_ctx, layout);
        if balance && let Some(width) = max_width {
            line_break::apply_balance(&mut self.engine_scratch, layout, spec, scale, width, indented, align);
        }
        if trimmed {
            line_metrics::seed_empty_trim_metrics(layout, &self.font_state.fonts, &sans_ids, style, spec.font_width, default_vars.as_slice(), scale);
            line_metrics::apply_text_box_trim(layout, spec.text_box_trim, spec.text_box_edge, style.size * scale);
        }
        if !pre_bold.is_empty() { scratch.dirty |= crate::layout::shape_styles::DIRTY_ROUTES; }
        if pre_bold.capacity() > 0 { scratch.named_excluded = pre_bold; }
        scratch.arena = arena;
        scratch.compose = compose;
        scratch.engine_boxes = engine_boxes;
        if !zero_spacing.is_empty() { scratch.dirty |= crate::layout::shape_styles::DIRTY_ZERO_SPACING; }
        scratch.zero_spacing = zero_spacing;
        scratch.dirty |= crate::layout::shape_styles::DIRTY_ARENA;
        let finished = self.finish_cold_layout(
            layout_rc, recycled_cap, text, max_width, keep, stamp_id,
            plain_single && !scan.has_newline, plain_single && !scan.has_newline && !pretty && !balance && !spec.wrap_trailing_spaces,
            wrap_anywhere, cache, shape_key, key, g,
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
        if !pretty && !balance && !trimmed && !fit && !has_indented_blocks && no_inline_extras {
            self.record_stream_append_slot(
                spec, scan, scale, max_width, keep, stamp_id, base, byte_order,
                no_wrap_analysis, allow_keyboard_route, shape_key, key, &finished,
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
        allow_interval: bool,
        wrap_anywhere: bool,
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
            if allow_interval && max_width.is_some_and(|w| w.is_finite() && w > 0.0) {
                self.layouts.record_break_interval(key, &layout_rc, text, wrap_anywhere);
            }
            self.layouts.prime_l1(key, g, &layout_rc);
            self.shape_index.insert(shape_key, key);
        } else if keep == Keep::Owned && recycled_cap > 0 {
            self.layouts.remember_owned_cap(&layout_rc, text.len(), recycled_cap);
        }
        layout_rc
    }

    /// Routes `Route::Emoji` clusters, splitting coalesced ranges at interior grapheme boundaries
    /// of `mono_spans` and `resolved_styles.families`, and preserving each inline `SpanFamily`'s
    /// selected colour fonts and fallback base stack ahead of the paragraph/platform fallback.
    #[allow(clippy::too_many_arguments)]
    fn route_emoji_stacks(
        &mut self,
        text: &str,
        scratch: &mut ShapeScratch,
        flat_styles: &[crate::SpanStyle],
        mono_spans: &SpanMap<()>,
        sans: &[FontFamilyName<'static>],
        sans_tail_len: usize,
        mono: &[FontFamilyName<'static>],
        mono_tail_len: usize,
        preferred_emoji: &[String],
        selected_emoji_sans: &[String],
        selected_emoji_mono: &[String],
    ) -> (Vec<rich::ExtraEmojiStack>, Vec<(Range<usize>, usize)>) {
        if !scratch.routes.iter().any(|(_, r)| matches!(r, Route::Emoji | Route::TextEmoji)) {
            return (Vec::new(), Vec::new());
        }
        let emoji_slot = self.font_state.fallback_emoji_families().first().copied();
        let emoji = emoji_slot.as_slice();
        let check_mono = !mono_spans.is_empty();
        let check_spans = !scratch.resolved_styles.families.is_empty();
        let mut extra_stacks: Vec<rich::ExtraEmojiStack> = Vec::new();
        let mut extra_routed: Vec<(Range<usize>, usize)> = Vec::new();
        let mut span_cache: Vec<[Option<Option<usize>>; 2]> = Vec::new();
        let mut cuts: Vec<usize> = Vec::new();

        let font_state = &mut self.font_state;
        let slot = (self.sans.as_str(), self.mono.as_str());
        let routes = &scratch.routes;
        let resolved_families = &scratch.resolved_styles.families;
        let family_style_indices = &scratch.resolved_styles.family_style_indices;
        let families_disjoint = check_spans
            && resolved_families.windows(2).all(|w| w[0].0.end <= w[1].0.start);
        let stacks = &mut scratch.stacks;
        let stack_primary_lens = &mut scratch.stack_primary_lens;
        let routed = &mut scratch.routed;

        let mut push_sub = |sub: Range<usize>, after_primary: bool| {
            let span_hit = if !check_spans {
                None
            } else if families_disjoint {
                let idx = resolved_families.partition_point(|(r, _)| r.end <= sub.start);
                resolved_families
                    .get(idx)
                    .filter(|(r, _)| r.start <= sub.start)
                    .map(|entry| (idx, entry))
            } else {
                resolved_families
                    .iter()
                    .enumerate()
                    .rfind(|(_, (r, _))| r.start <= sub.start && sub.start < r.end)
            };
            if let Some((span_idx, (_, span_stack))) = span_hit {
                if span_cache.is_empty() {
                    span_cache.resize(resolved_families.len(), [None; 2]);
                }
                let slot_idx = usize::from(after_primary);
                let cached = match span_cache[span_idx][slot_idx] {
                    Some(hit) => hit,
                    None => {
                        let span_fam = family_style_indices
                            .get(span_idx)
                            .and_then(|&si| flat_styles.get(si))
                            .and_then(crate::SpanStyle::span_family);
                        let span_selected = match span_fam {
                            Some(fam) => font_state.selected_color_family_names_for_span(slot, fam),
                            None => Vec::new(),
                        };
                        let built = if preferred_emoji.is_empty()
                            && span_selected.is_empty()
                            && emoji.is_empty()
                        {
                            None
                        } else {
                            let mut families = Vec::with_capacity(
                                preferred_emoji.len()
                                    + span_selected.len()
                                    + emoji.len()
                                    + span_stack.len(),
                            );
                            let primary_len = append_emoji_stack(
                                &mut families,
                                preferred_emoji,
                                &span_selected,
                                emoji,
                                span_stack.as_slice(),
                                span_stack.tail_len(),
                                after_primary,
                            );
                            let idx = extra_stacks.len();
                            extra_stacks.push(rich::ExtraEmojiStack {
                                families,
                                primary_len,
                                span_idx,
                                is_mono: span_fam.is_some_and(crate::SpanFamily::is_mono),
                                selected_color: span_selected,
                            });
                            Some(idx)
                        };
                        span_cache[span_idx][slot_idx] = Some(built);
                        built
                    }
                };
                if let Some(extra_idx) = cached {
                    extra_routed.push((sub, extra_idx));
                }
                return;
            }
            let mono_span = check_mono && mono_spans.get(sub.start).is_some();
            let selected = if mono_span { selected_emoji_mono } else { selected_emoji_sans };
            if preferred_emoji.is_empty() && selected.is_empty() && emoji.is_empty() {
                return;
            }
            let base_slot = if after_primary { ROUTE_TEXT_EMOJI_SANS_STACK } else { ROUTE_EMOJI_SANS_STACK };
            let stack = base_slot + mono_span as usize;
            if stacks[stack].is_empty() {
                let (base, base_tail) =
                    if mono_span { (mono, mono_tail_len) } else { (sans, sans_tail_len) };
                stack_primary_lens[stack] = append_emoji_stack(
                    &mut stacks[stack],
                    preferred_emoji,
                    selected,
                    emoji,
                    base,
                    base_tail,
                    after_primary,
                );
            }
            routed.push((sub, stack));
        };

        for (range, route) in routes {
            let after_primary = match *route {
                Route::Emoji => false,
                Route::TextEmoji => true,
                _ => continue,
            };
            if !check_mono && !check_spans {
                push_sub(range.clone(), after_primary);
                continue;
            }
            collect_emoji_route_cuts(text, range, mono_spans, resolved_families, families_disjoint, &mut cuts);
            if cuts.is_empty() {
                push_sub(range.clone(), after_primary);
                continue;
            }
            let mut prev = range.start;
            for &cut in &cuts {
                push_sub(prev..cut, after_primary);
                prev = cut;
            }
            push_sub(prev..range.end, after_primary);
        }
        (extra_stacks, extra_routed)
    }
}

fn append_emoji_stack(
    out: &mut Vec<FontFamilyName<'static>>,
    preferred_emoji: &[String],
    selected: &[String],
    emoji: &[&'static str],
    base: &[FontFamilyName<'static>],
    base_tail: usize,
    after_primary: bool,
) -> usize {
    let split = if after_primary { base.len().saturating_sub(base_tail) } else { 0 };
    out.extend(
        base[..split]
            .iter()
            .cloned()
            .chain(preferred_emoji.iter().map(|name| FontFamilyName::Named(std::borrow::Cow::Owned(name.clone()))))
            .chain(
                selected
                    .iter()
                    .filter(|name| !preferred_emoji.iter().any(|p| p == *name))
                    .map(|name| FontFamilyName::Named(std::borrow::Cow::Owned(name.clone()))),
            )
            .chain(
                emoji
                    .iter()
                    .filter(|name| {
                        !preferred_emoji.iter().any(|p| p == **name)
                            && !selected.iter().any(|s| s == **name)
                    })
                    .map(|&name| FontFamilyName::Named(std::borrow::Cow::Borrowed(name))),
            )
            .chain(base[split..].iter().cloned()),
    );
    out.len().saturating_sub(base_tail)
}

/// Collects strictly interior UTF-8 grapheme-start offsets of `range` where `mono_spans` or
/// `resolved_families` transitions, sorted and deduplicated in `cuts`.
fn collect_emoji_route_cuts(
    text: &str,
    range: &Range<usize>,
    mono_spans: &SpanMap<()>,
    resolved_families: &[(Range<usize>, crate::layout::shape_styles::FamilyStack)],
    families_disjoint: bool,
    cuts: &mut Vec<usize>,
) {
    cuts.clear();
    let first = if families_disjoint {
        resolved_families.partition_point(|(r, _)| r.end <= range.start)
    } else {
        0
    };
    for (r, _) in &resolved_families[first..] {
        if families_disjoint && r.start >= range.end {
            break;
        }
        if r.start < range.end && range.start < r.end {
            if r.start > range.start {
                cuts.push(r.start);
            }
            if r.end < range.end {
                cuts.push(r.end);
            }
        }
    }
    if !mono_spans.is_empty() {
        mono_spans.for_each_in(range.clone(), |sub, _| {
            if sub.start > range.start {
                cuts.push(sub.start);
            }
            if sub.end < range.end {
                cuts.push(sub.end);
            }
        });
    }
    if cuts.is_empty() {
        return;
    }
    rune_core::sort::sort_usize(cuts);
    cuts.dedup();
    if let Some(slice) = text.get(range.clone()) {
        let mut graphemes = rune_text_types::segmenter::grapheme_indices(slice)
            .map(|(off, _)| range.start + off)
            .peekable();
        let mut write = 0usize;
        for read in 0..cuts.len() {
            let c = cuts[read];
            while graphemes.peek().is_some_and(|&g| g < c) {
                graphemes.next();
            }
            let Some(&aligned) = graphemes.peek() else {
                break;
            };
            if aligned < range.end && (write == 0 || cuts[write - 1] != aligned) {
                cuts[write] = aligned;
                write += 1;
            }
        }
        cuts.truncate(write);
    } else {
        cuts.clear();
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
