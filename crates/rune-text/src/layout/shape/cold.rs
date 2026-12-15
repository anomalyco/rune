//! Build a cold layout, reusing its backing storage across correction passes.
use super::*;

#[path = "cold_ascii.rs"]
mod ascii;
pub(crate) use ascii::printable_ascii_fully_covered_rune;

type Spacings = [(std::ops::Range<usize>, f32)];

struct BuildPass<'a> {
    exact: &'a Spacings,
    weights: &'a Spacings,
    fits: &'a Spacings,
    font_scales: &'a Spacings,
    bold: &'a [(std::ops::Range<usize>, u32)],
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
        base: parley::BaseDirection,
        has_indented_blocks: bool,
        fit: bool,
        pretty: bool,
        cache: bool,
        no_inline_extras: bool,
        shape_key: u64,
        key: u64,
        g: u32,
        scratch: &mut ShapeScratch,
    ) -> Rc<Layout<Ink>> {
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
        let scan = prepare::TextScanFlags::scan(text);
        if scan.is_ascii
            && !scan.has_ctrl
            && scan.first_tab.is_none()
            && !scan.has_newline
            && !text.is_empty()
            && plain_single
            && no_inline_extras
            && !pretty
            && spans.is_empty()
            && span_styles.is_empty()
            && style.size > 0.0
            && self.script_fallbacks.is_empty()
            && let Some(l) = self.try_layout_plain_ascii(
                spec, scale, max_width, align, keep, no_wrap_analysis, stamp_id, byte_order, base,
                cache, shape_key, key, g,
            )
        {
            return l;
        }
        if !scan.is_ascii {
            self.ensure_lazy_pua_fonts(text);
        }
        let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
        let flat_styles = crate::layout::span::flatten_span_styles(span_styles);
        let first_tab = scan.first_tab;
        let widen = self.resolve_tab_widening(
            text,
            spans,
            &flat_styles,
            mono_style,
            spec.mono_tab_columns,
            first_tab,
            style,
            scale,
            keep,
        );
        // Parley has no tab stops and fonts draw a tab as a missing glyph (or nothing): shape it
        // as a space, one byte like the tab, so every byte range still holds. Monospace tabs
        // then widen to the next `mono_tab_columns`-column stop through word spacing.
        let spaced;
        let orig_text = text;
        let text = if let Some(first) = first_tab {
            spaced =
                zeroize::Zeroizing::new(crate::layout::rich::replace_tabs_with_spaces(text, first));
            spaced.as_str()
        } else {
            text
        };
        if !scan.is_ascii {
            zero_spacing_ranges_into(text, &mut scratch.zero_spacing);
            if !scratch.zero_spacing.is_empty() {
                scratch.dirty |= crate::layout::shape_styles::DIRTY_ZERO_SPACING;
            }
        }
        let script_runs = if scan.is_ascii && !self.script_fallbacks.contains_key(b"Latn") {
            Vec::new()
        } else {
            crate::fonts::script_fonts::script_runs(text, &self.script_fallbacks)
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
        if !scan.is_ascii {
            Self::populate_non_ascii_routes(
                text,
                style.family,
                allow_keyboard_route,
                &flat_styles,
                scratch,
            );
        }
        let language = prepare::resolve_paragraph_languages(text, self.language, scan, scratch);
        let mono_spans = if has_mono_span
            && (!scan.is_ascii || !flat_styles.is_empty() || !self.family_features.is_empty())
        {
            SpanMap::new(
                spans
                    .iter()
                    .filter(|s| s.mono)
                    .map(|s| (s.start as usize..s.end as usize, ())),
            )
        } else {
            SpanMap::empty()
        };
        if !scan.is_ascii {
            self.load_fallbacks(
                text,
                style,
                spans,
                &mono_spans,
                &flat_styles,
                &scratch.routes,
                language,
            );
            if !scratch.lang_overrides.is_empty() {
                self.load_cjk_overrides(text, style, &scratch.lang_overrides);
            }
        }
        // `trak` tracking at the point size (see `trak.rs`), on top of `style.tracking`. An
        // explicit optical size `o` picks the entry instead, as Core Text tracks `o`-point text
        // scaled to the set size; spans scale the lookup with their size. Each style range gets
        // its predicted first font's spacing; runs in another font are checked after shaping.
        let resolved_features = self.feature_cache.resolve(style.features, element_features);
        let (features, ligated_features, explicit_trak, stripped) = (
            resolved_features.features(),
            resolved_features.ligated(),
            resolved_features.explicit_trak(),
            resolved_features.stripped(),
        );
        let predicted_family_feats =
            self.primary_family_features(style.family, style.weight, style.italic);
        let predicted_tracked = crate::fonts::family_features::resolve_tracked(
            predicted_family_feats.as_deref(),
            explicit_trak,
        );
        let optical = match style.optical_size {
            OpticalSize::Fixed(o) if o.is_finite() && o > 0.0 && style.size > 0.0 => Some(o),
            _ => None,
        };
        let trak_spacing = |trak: Option<Rc<Trak>>, size: f32, on: bool| {
            let px = size * scale;
            // `o` itself at the style's size (a run's size comes back through device px).
            let points = optical.map_or(size, |o| {
                if (size - style.size).abs() <= style.size * 1e-6 {
                    o
                } else {
                    o * size / style.size
                }
            });
            trak.map_or(0.0, |t| t.spacing(px, points, on) / scale)
        };
        let (base_trak, base_spacing) = self.predict_spacing(
            style,
            spans,
            predicted_tracked,
            explicit_trak,
            trak_spacing,
            scratch,
        );
        // Each style range's predicted first font at its weight, drawn at its named instance.
        let base_axes = self.primary_axes(style.family, style.weight, style.italic);
        // The strut inline code keeps inside (`inline_fit`).
        let strut = has_mono_span
            .then(|| self.primary_extents(style.family, style.weight, style.italic))
            .flatten();
        self.prepare_inline(spec, scale, strut, scratch);
        let (preferred_emoji, selected_emoji_sans, selected_emoji_mono, keyboard_families) =
            self.resolve_route_families(scratch, style.family, has_mono_span);
        // Code never takes ligatures (`->` stays two characters); later features override earlier.
        // Monospace spans inside prose (`!mono_style`) isolate from prose OpenType features while
        // whole-element monospace styles (`mono_style`) keep their own features.
        let has_resolved = !flat_styles.is_empty()
            || !script_runs.is_empty()
            || self.script_fallbacks.contains_key(b"Zmth");
        let unligated: std::borrow::Cow<'_, [parley::FontFeature]> =
            if mono_style && !features.is_empty() {
                std::borrow::Cow::Owned(
                    features
                        .iter()
                        .chain(&crate::layout::span::LIGATURES_OFF)
                        .copied()
                        .collect(),
                )
            } else {
                std::borrow::Cow::Borrowed(&crate::layout::span::LIGATURES_OFF[..])
            };
        if has_resolved {
            scratch.dirty |= crate::layout::shape_styles::DIRTY_RESOLVED;
            self.resolve_span_and_script_styles_into(
                text,
                spans,
                &flat_styles,
                &script_runs,
                style,
                features,
                &unligated,
                None,
                mono_style,
                &mono_spans,
                &mut scratch.resolved_styles,
                &mut scratch.mono_ranges,
                &mut scratch.cuts,
            );
        }
        let (sans_stack, mono_stack) = self.resolve_base_family_stacks(style.family, has_mono_span);
        let sans = sans_stack.as_slice();
        let mono = mono_stack
            .as_ref()
            .map_or(&[][..], crate::layout::shape_styles::FamilyStack::as_slice);
        self.route_stacks(
            scratch,
            &mono_spans,
            sans,
            mono,
            &preferred_emoji,
            &selected_emoji_mono,
            &selected_emoji_sans,
            &keyboard_families,
        );
        let (pua_ranges, pua_families) = if scan.is_ascii {
            (Vec::new(), Vec::new())
        } else {
            self.lazy_pua_families_for(text)
        };
        let (pua_stacks, pua_routed) = crate::fonts::lazy_pua::build_pua_stacks(
            &pua_ranges,
            &pua_families,
            sans,
            mono,
            has_mono_span,
            &mono_spans,
            &scratch.resolved_styles.families,
        );
        let line_height_mode = spec.line_height_mode;
        let line_px = style.line_px();
        let rel_ratio = if style.size > 0.0 {
            line_px / style.size
        } else {
            1.25
        };
        let span_range =
            |s: &Span| (s.start as usize).min(text.len())..(s.end as usize).min(text.len());
        let resized_ranges =
            crate::layout::shape_styles::resized_span_ranges(text, spans, &flat_styles);
        let given_map = SpanMap::new(
            spans
                .iter()
                .zip(&scratch.span_spacing)
                .filter_map(|(s, &v)| v.map(|v| (span_range(s), v))),
        );
        let span_ls = crate::layout::shape_styles::SpanLetterSpacings::new(
            &scratch.resolved_styles.letter_spacings,
            |at| given_map.get(at).map_or(base_trak, |v| v.1),
        );
        let mono_span_feats = crate::fonts::family_features::mono_span_features(
            mono_style,
            features,
            explicit_trak,
            unligated.as_ref(),
            predicted_family_feats.as_deref(),
        );
        let break_lines = |layout: &mut Layout<Ink>| {
            line_break::break_new(
                layout,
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
            )
        };
        // `exact` overrides the predicted spacing with each run's own, by byte range.
        let build_into =
            |layout: &mut Layout<Ink>,
             lcx: &mut LayoutContext<Ink>,
             fcx: &mut FontContext,
             p: BuildPass<'_>| {
                let BuildPass { exact, weights, fits, font_scales, bold, family_overrides, mono_quant } = p;
                let mut b = lcx.ranged_builder(fcx, text, scale, true);
                b.set_base_direction(base);
                // Lines break where Chromium breaks them: after every run of spaces, even before a
                // closing bracket or comma (UAX #14 LB13 forbids that), and by Blink's ASCII pair
                // table elsewhere, so "number }" wraps before "}" rather than before "number".
                if !no_wrap_analysis {
                    b.set_line_break_override(Some(parley::CHROMIUM_LINE_BREAK_OVERRIDE));
                }
                b.push_default(FontFamily::from(sans));
                b.push_default(StyleProperty::Locale(language));
                for (range, lang) in &scratch.lang_overrides {
                    b.push(StyleProperty::Locale(*lang), range.clone());
                }
                b.push_default(StyleProperty::FontSize(style.size));
                b.push_default(StyleProperty::FontWeight(FontWeight::new(style.weight)));
                if style.italic {
                    b.push_default(StyleProperty::FontStyle(FontStyle::Italic));
                }
                // Parley turns optional ligatures off under letter spacing; Core Text's tracking
                // keeps them, so spacing that only corrects `trak` turns them back on.
                let corrected = base_spacing != 0.0
                    || scratch
                        .span_spacing
                        .iter()
                        .flatten()
                        .any(|&(v, _)| v != 0.0)
                    || exact.iter().any(|&(_, v)| v != 0.0);
                crate::fonts::family_features::push_default_features(
                    &mut b,
                    mono_style,
                    style.tracking == 0.0 && corrected,
                    stripped || !style.features.is_empty(),
                    features,
                    explicit_trak,
                    ligated_features,
                    unligated.as_ref(),
                    predicted_family_feats.as_deref(),
                );
                match variations(style, style.size, &base_axes) {
                    (Some(one), _) => {
                        b.push_default(parley::FontVariations::List(std::borrow::Cow::Borrowed(&[
                            one,
                        ])))
                    }
                    (None, settings) if !settings.is_empty() => b.push_default(
                        parley::FontVariations::List(std::borrow::Cow::Owned(settings)),
                    ),
                    _ => {}
                }
                crate::layout::shape_styles::push_default_line_height(
                    &mut b,
                    line_height_mode,
                    line_px,
                    text.len(),
                );
                b.push_default(StyleProperty::LineBreak(LINE_BREAK));
                if wrap_anywhere {
                    b.push_default(StyleProperty::OverflowWrap(parley::OverflowWrap::Anywhere));
                }
                prepare::push_no_wrap(&mut b, text, scratch);
                if base_spacing != 0.0 {
                    b.push_default(StyleProperty::LetterSpacing(base_spacing));
                }
                if fit {
                    b.push_default(StyleProperty::WordSpacing(-justify::BASE_EM * style.size));
                }
                prepare::push_ranges(
                    &mut b,
                    text,
                    spec,
                    scratch,
                    mono,
                    mono_span_feats.as_ref(),
                    &base_axes,
                    base_spacing,
                    rel_ratio,
                    mono_style,
                    corrected,
                );
                crate::fonts::family_features::push_family_overrides(
                    &mut b,
                    family_overrides,
                    style.tracking == 0.0 && corrected,
                );
                crate::layout::shape_styles::push_span_line_height_modes(
                    &mut b,
                    text,
                    &flat_styles,
                    &resized_ranges,
                    line_height_mode,
                    line_px,
                    rel_ratio,
                );
                for (range, stack) in &scratch.resolved_styles.scripts {
                    b.push(FontFamily::from(stack.as_slice()), range.clone());
                }
                for (range, w) in weights {
                    b.push(
                        StyleProperty::FontWeight(FontWeight::new(*w)),
                        range.clone(),
                    );
                }
                for (range, lh) in fits {
                    b.push(LineHeight::Absolute(*lh), range.clone());
                }
                for (range, sz) in font_scales {
                    b.push(StyleProperty::FontSize(*sz), range.clone());
                }
                for (range, offset, expand) in &scratch.resolved_styles.baselines {
                    b.push(
                        StyleProperty::VerticalAlign(parley::VerticalAlign::length(*offset)),
                        range.clone(),
                    );
                    if !expand {
                        b.push(LineHeight::Absolute(0.0), range.clone());
                    }
                }
                for (range, ink) in bold {
                    b.push(StyleProperty::Brush(Ink(*ink)), range.clone());
                }
                for (range, stack) in &scratch.routed {
                    b.push(
                        FontFamily::from(scratch.stacks[*stack].as_slice()),
                        range.clone(),
                    );
                }
                for (range, stack) in &pua_routed {
                    b.push(
                        FontFamily::from(pua_stacks[*stack].as_slice()),
                        range.clone(),
                    );
                }
                prepare::push_spacing(
                    &mut b,
                    scratch,
                    &span_ls,
                    &given_map,
                    base_spacing,
                    exact,
                    &widen,
                    bold,
                    mono_quant,
                );
                prepare::push_boxes(&mut b, scratch, scale);
                crate::fonts::web_fallback::build_layout_into(
                    b,
                    layout,
                    text,
                    byte_order,
                    no_wrap_analysis,
                    sans,
                    mono,
                    mono_style,
                    spans,
                    &scratch.resolved_styles.families,
                );
                break_lines(layout);
            };
        // Reuse one `Layout<Ink>` across the initial pass and up-to-3 retry passes so Parley's
        // internal glyph, cluster, run, line, and style buffers grow in place instead of being
        // discarded and reallocated on every correction pass.
        if keep != Keep::Secret && text.len() > crate::layout::cache::LAYOUT_CX_RESET_TEXT_BYTES {
            self.layout_cx_scratch
                .step(crate::layout::cache::LayoutCxScratchEvent::OversizedShape);
        }
        // Pre-resolve Windows DirectWrite weight/synthetic-bold overrides and inline-code padding
        // fits from static font metrics before Pass 1, falling back to re-shape only if a dynamic
        // fallback font or optical scale differs after shaping.
        let system = cfg!(target_os = "windows") && !self.font_files.is_empty();
        let weight_map = if system {
            SpanMap::new(
                spans
                    .iter()
                    .filter_map(|s| s.weight.map(|w| (span_range(s), w))),
            )
        } else {
            SpanMap::empty()
        };
        let wanted = |at: usize| weight_map.get(at).unwrap_or(style.weight);
        let (mut weights, pre_bold) = if system {
            predict_windows_weights_and_bold(
                &self.fonts,
                &self.font_files,
                text,
                spans,
                &weight_map,
                &scratch.resolved_styles.families,
                &scratch.resolved_styles.scripts,
                &scratch.routed,
                &pua_routed,
                style,
                sans,
                mono,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let pre_fits = if line_height_mode == LineHeightMode::Relative {
            strut.map_or_else(Vec::new, |strut| {
                predict_mono_fits(
                    text,
                    spans,
                    &flat_styles,
                    &scratch.pills,
                    style,
                    scale,
                    strut,
                )
            })
        } else {
            Vec::new()
        };
        let (mut layout_rc, recycled_cap, _) = if keep == Keep::Secret {
            (Rc::new(Layout::default()), 0, false)
        } else {
            self.layouts.take_recycled(text.len(), keep == Keep::Owned)
        };
        self.sync_parley_fonts();
        let layout = Rc::make_mut(&mut layout_rc);
        let no_quant = crate::layout::mono_cells::MonoQuant::EMPTY;
        build_into(
            layout,
            &mut self.layout_cx,
            &mut self.font_cx,
            BuildPass { exact: &[], weights: &weights, fits: &pre_fits, font_scales: &[], bold: &pre_bold, family_overrides: &[], mono_quant: &no_quant },
        );
        let plain_ascii_clean = scan.is_ascii
            && spans.is_empty() && flat_styles.is_empty() && no_inline_extras
            && script_runs.is_empty() && !system && base_trak == 0.0 && style.size > 0.0
            && self.plain_ascii_single_face_clean(layout, predicted_family_feats.as_deref(), scan.has_ctrl);
        if !plain_ascii_clean {
            // On Windows, verify system faces match DirectWrite's pick and optical scales after Pass 1.
            let font_scales = self.optical_scale_corrections(layout, text, scale, style.family, &flat_styles, &mono_spans, &script_runs);
            let family_overrides = self.family_feature_overrides(
                layout, text, mono_style, &mono_spans, &flat_styles, features, explicit_trak,
                &scratch.resolved_styles.features, predicted_family_feats.as_deref(),
            );
            let weight_corr = self.verify_weights(system, &weights, &weight_map, style, layout);
            if !weight_corr.is_empty() || !font_scales.is_empty() || !family_overrides.is_empty() {
                weights.extend(weight_corr);
                build_into(
                    layout, &mut self.layout_cx, &mut self.font_cx,
                    BuildPass { exact: &[], weights: &weights, fits: &pre_fits, font_scales: &font_scales, bold: &pre_bold, family_overrides: &family_overrides, mono_quant: &no_quant },
                );
            }
            // Verify inline-code padding fits and synthetic bold against the shaped runs; re-shape
            // only when a dynamic fallback or optical scale produced a different result than Pass 1.
            let mut fits = if line_height_mode == LineHeightMode::Relative {
                strut.map_or_else(Vec::new, |strut| inline_fit::mono_fits(&*layout, text, spans, style, scale, strut))
            } else {
                Vec::new()
            };
            fits.retain(|(r, _)| {
                !flat_styles.iter().any(|s| {
                    s.span_line_height_mode().is_some_and(|m| m != LineHeightMode::Relative)
                        && (s.start() as usize) < r.end
                        && r.start < (s.end() as usize)
                })
            });
            // Bold asked of a system face with no bold draws synthetic bold, as Chromium's does.
            let bolds = system && (style.weight >= 600.0 || spans.iter().any(|s| s.weight.is_some_and(|w| w >= 600.0)));
            let bold = if bolds {
                synthetic_bold::inks(
                    &system_weight::synthetic_bold(&mut self.system_faces, &self.fonts, &self.font_files, layout, wanted),
                    spans,
                )
            } else {
                Vec::new()
            };
            if fits != pre_fits || bold != pre_bold {
                build_into(
                    layout, &mut self.layout_cx, &mut self.font_cx,
                    BuildPass { exact: &[], weights: &weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &no_quant },
                );
            }
            // The spacing each run got, against the spacing its own font needs.
            let can_skip_exact = span_ls.is_empty() && given_map.is_empty() && base_trak == 0.0 && scratch.zero_spacing.is_empty() && style.size > 0.0;
            let mut exact = if can_skip_exact && !self.runs_need_exact_spacing(layout, base_spacing) {
                Vec::new()
            } else {
                span_ls.exact_spacings(
                    layout,
                    &scratch.zero_spacing,
                    style.tracking,
                    scale,
                    |at| given_map.get(at).map_or(base_spacing, |v| v.0),
                    |font, sz| {
                        let Some(trak) = font_trak(&mut self.traks, &font.data, font.index) else { return 0.0 };
                        let run_feats = self.face_family_features(&font.data, font.index);
                        let on = crate::fonts::family_features::resolve_tracked(run_feats.as_deref(), explicit_trak);
                        trak_spacing(Some(trak), sz, on)
                    },
                )
            };
            if scan.may_have_guarded_symbol {
                crate::layout::symbol_spacing::merge_symbol_spacing(
                    layout, text, scale, &mut exact,
                    |at| span_ls.given_at(at, given_map.get(at).map_or(base_spacing, |v| v.0)),
                );
            }
            if !exact.is_empty() {
                build_into(
                    layout, &mut self.layout_cx, &mut self.font_cx,
                    BuildPass { exact: &exact, weights: &weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &no_quant },
                );
            }
            let has_mono_range = mono_style || has_mono_span || flat_styles.iter().any(|s| s.span_family().is_some_and(crate::SpanFamily::is_mono));
            if has_mono_range && !scan.is_ascii {
                let mono_quant = self.mono_cell_quantization(
                    layout, text, spans, &flat_styles, style, scale, mono_style, &mono_spans,
                    base_spacing, &given_map, &span_ls, &exact, &bold,
                );
                if !mono_quant.is_empty() {
                    build_into(
                        layout, &mut self.layout_cx, &mut self.font_cx,
                        BuildPass { exact: &exact, weights: &weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &mono_quant },
                    );
                }
            }
        }
        layout.align(align, justify::alignment(fit));
        self.request_on_demand_fonts(
            layout, text, style, spans, sans, mono,
            &scratch.resolved_styles.families, &scratch.resolved_styles.scripts, &scratch.routes,
        );
        self.check_embedded_inter_demand(layout, text, style, spans, &flat_styles);
        if !self.has_unresolved_fallback && crate::layout::shape_styles::layout_has_notdef(layout) {
            self.has_unresolved_fallback = true;
        }
        self.finish_cold_layout(
            layout_rc, recycled_cap, text, max_width, keep, stamp_id,
            plain_single && !scan.has_newline, cache, shape_key, key, g,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_cold_layout(
        &mut self,
        layout_rc: Rc<Layout<Ink>>,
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
    ) -> Rc<Layout<Ink>> {
        if stamp_id {
            self.layout_ids.build(&layout_rc);
        } else {
            // Clear any stale stamp left at a reused heap address by a previously freed layout.
            self.layout_ids.forget(&layout_rc);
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
            self.shapes.insert(shape_key, key);
        } else if keep == Keep::Owned && recycled_cap > 0 {
            self.layouts.remember_owned_cap(&layout_rc, text.len(), recycled_cap);
        }
        layout_rc
    }
}

#[cfg(test)]
#[path = "cold_tests.rs"]
mod tests;
