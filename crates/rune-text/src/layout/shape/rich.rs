//! Outlined cold rich-span arena assembly, correction passes, symbol-spacing rebreak, and
//! `.notdef` fallback handling for [`TextSystem::layout_with_scratch`].

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::num::NonZeroU64;

use crate::engine::{
    EngineScratch, FamilyStack, Feature, LineHeight as EngineLineHeight, SpanInput, Variation,
    VerticalAlign as EngineVerticalAlign,
};
use crate::fonts::aliases::FamilyAliases;
use crate::fonts::family_features::FamilyFeatureOverride;
use crate::fonts::locale::{FontStyle, FontWeight, Language};
use crate::layout::mono_cells::MonoQuant;
use crate::layout::shape_styles::SpanLetterSpacings;
use crate::{BreakReason, HangingIndent, SpanStyle};

use super::super::compose::{
    ComposeScratch, InlineFeatures, Prop, ResolvedVariations, SpanArena, push_inline_boxes, push_span_props,
    resolve_default_features, resolve_family_stack, resolve_family_stack_split,
};
use super::super::*;

pub(super) type Spacings = [(Range<usize>, f32)];

#[derive(Clone, Copy)]
pub(super) struct TrakSpacing {
    pub(super) scale: f32,
    pub(super) style_size: f32,
    pub(super) optical: Option<f32>,
}

impl TrakSpacing {
    #[inline]
    pub(super) fn eval(self, trak: Option<Rc<Trak>>, size: f32, on: bool) -> f32 {
        let px = size * self.scale;
        let points = self.optical.map_or(size, |o| {
            if (size - self.style_size).abs() <= self.style_size * 1e-6 { o } else { o * size / self.style_size }
        });
        trak.map_or(0.0, |t| t.spacing(px, points, on) / self.scale)
    }
}

#[inline]
fn same_span_style_attrs(a: &SpanStyle, b: &SpanStyle) -> bool {
    a.same_attrs(b)
}

/// Borrows `styles` when empty, all-ineffective, or already sorted, disjoint, and non-coalescable,
/// avoiding the `styles.to_vec()` allocation and `SpanStyle` clones in `flatten_span_styles`.
#[inline]
pub(super) fn flatten_span_styles_cow(styles: &[SpanStyle]) -> Cow<'_, [SpanStyle]> {
    if styles.is_empty() {
        return Cow::Borrowed(&[]);
    }
    flatten_span_styles_non_empty(styles)
}

#[inline(never)]
fn flatten_span_styles_non_empty(styles: &[SpanStyle]) -> Cow<'_, [SpanStyle]> {
    let mut any_effect = false;
    let mut already_flat = true;
    let mut prev: Option<&SpanStyle> = None;
    for s in styles {
        if !s.has_effect() {
            already_flat = false;
            continue;
        }
        any_effect = true;
        if already_flat
            && let Some(p) = prev
            && !(p.end() < s.start() || (p.end() == s.start() && !same_span_style_attrs(p, s)))
        {
            already_flat = false;
        }
        prev = Some(s);
    }
    if !any_effect {
        return Cow::Borrowed(&[]);
    }
    if already_flat {
        return Cow::Borrowed(styles);
    }
    Cow::Owned(crate::layout::span::flatten_span_styles(styles))
}

/// Skips `resized_span_ranges` unless both a `Relative` `SpanStyle` and a sized `Span` exist.
#[inline]
pub(super) fn resized_span_ranges_if_needed(
    text: &str,
    spans: &[Span],
    flat_styles: &[SpanStyle],
) -> Vec<Range<usize>> {
    if spans.is_empty()
        || flat_styles.is_empty()
        || !flat_styles.iter().any(|s| s.span_line_height_mode() == Some(LineHeightMode::Relative))
        || !spans.iter().any(|s| s.start < s.end && s.size.is_some())
    {
        return Vec::new();
    }
    crate::layout::shape_styles::resized_span_ranges(text, spans, flat_styles)
}

#[derive(Clone, Copy)]
pub(super) struct BuildPass<'a> {
    pub(super) exact: &'a Spacings,
    pub(super) weights: &'a Spacings,
    pub(super) fits: &'a Spacings,
    pub(super) font_scales: &'a Spacings,
    pub(super) bold: &'a [Range<usize>],
    pub(super) family_overrides: &'a [FamilyFeatureOverride],
    pub(super) mono_quant: &'a MonoQuant,
}

/// Per-span `Route::Emoji` stack overriding an inline `SpanStyle::family` slice.
pub(super) struct ExtraEmojiStack {
    pub(super) families: Vec<FontFamilyName<'static>>,
    pub(super) primary_len: usize,
    pub(super) span_idx: usize,
    pub(super) is_mono: bool,
    pub(super) selected_color: Vec<String>,
}

pub(super) struct BuildCtx<'a, 'b> {
    pub(super) spec: &'a TextInput<'b>,
    pub(super) text: &'a str,
    pub(super) flat_styles: &'a [SpanStyle],
    pub(super) sans: &'a [FontFamilyName<'static>],
    pub(super) mono: &'a [FontFamilyName<'static>],
    pub(super) sans_ids: &'a FamilyStack,
    pub(super) mono_ids: Option<&'a FamilyStack>,
    pub(super) base_axes: &'a [Variation],
    pub(super) features: &'a [Feature],
    pub(super) ligated_features: Option<&'a [Feature]>,
    pub(super) unligated: &'a [Feature],
    pub(super) predicted_family_feats: Option<&'a [([u8; 4], u16)]>,
    pub(super) mono_span_feats: &'a [Feature],
    pub(super) default_vars: &'a [Variation],
    pub(super) extra_emoji_stacks: &'a [ExtraEmojiStack],
    pub(super) extra_emoji_routed: &'a [(Range<usize>, usize)],
    pub(super) pua_stacks: &'a [Vec<FontFamilyName<'a>>],
    pub(super) pua_routed: &'a [(Range<usize>, usize)],
    pub(super) resized_ranges: &'a [Range<usize>],
    pub(super) widen: &'a [(Range<usize>, f32)],
    pub(super) given_map: &'a SpanMap<(f32, f32)>,
    pub(super) span_ls: &'a SpanLetterSpacings,
    pub(super) scratch: &'a ShapeScratch,
    pub(super) scale: f32,
    pub(super) platform_scale: f32,
    pub(super) max_width: Option<f32>,
    pub(super) align: Alignment,
    pub(super) indented: bool,
    pub(super) has_indented_blocks: bool,
    pub(super) fit: bool,
    pub(super) pretty: bool,
    pub(super) mono_style: bool,
    pub(super) has_mono_span: bool,
    pub(super) stripped: bool,
    pub(super) selected_emoji_sans: &'a [String],
    pub(super) selected_emoji_mono: &'a [String],
    pub(super) explicit_trak: Option<bool>,
    pub(super) line_px: f32,
    pub(super) rel_ratio: f32,
    pub(super) base_spacing: f32,
    pub(super) engine_lang: Option<Language>,
    pub(super) scan: prepare::TextScanFlags,
    pub(super) can_record_incr: bool,
}

pub(super) struct BuildTargets<'a> {
    pub(super) target: &'a mut BrokenParagraph,
    pub(super) engine_scratch: &'a mut EngineScratch,
    pub(super) fonts: &'a Collection,
    pub(super) aliases: &'a FamilyAliases,
    pub(super) preferred_emoji: Option<&'a str>,
    pub(super) family_size_adjust: &'a crate::fonts::family_size_adjust::FamilySizeAdjustMap,
    pub(super) family_size_adjust_blobs: &'a mut rune_core::HashMap<(u64, u32), Option<f32>>,
}

pub(super) struct BuildBuffers<'a> {
    pub(super) arena: &'a mut SpanArena,
    pub(super) compose: &'a mut ComposeScratch,
    pub(super) engine_boxes: &'a mut Vec<crate::engine::InlineBox>,
    pub(super) zero_spacing: &'a mut Vec<Range<usize>>,
    pub(super) zero_spacing_ready: &'a mut bool,
    pub(super) final_default_span: &'a mut Option<incremental::OwnedDefaultSpan>,
    pub(super) final_certified_ascii: &'a mut Option<NonZeroU64>,
}

pub(super) struct CorrectionCtx<'a> {
    pub(super) script_runs: &'a [(Range<usize>, [u8; 4])],
    pub(super) mono_spans: &'a mut SpanMap<()>,
    pub(super) built_mono_spans: bool,
    pub(super) needs_mono_quant: bool,
    pub(super) system: bool,
    pub(super) weight_map: &'a SpanMap<f32>,
    pub(super) weights: &'a mut Vec<(Range<usize>, f32)>,
    pub(super) pre_fits: &'a [(Range<usize>, f32)],
    pub(super) fit_rooms: &'a inline_fit::FitRooms,
    pub(super) pre_fits_exact_empty: bool,
    pub(super) strut: Option<(f32, f32)>,
    pub(super) pre_bold: &'a [Range<usize>],
    pub(super) base_trak: f32,
    pub(super) predicted_tracked: bool,
    pub(super) pre_trak_eligible: bool,
    pub(super) applied_pre_exact: bool,
    pub(super) pre_exact: &'a [(Range<usize>, f32)],
    pub(super) trak_spacing: TrakSpacing,
}

#[inline(never)]
pub(super) fn run_build_pass(
    ctx: &BuildCtx<'_, '_>,
    sys: &mut BuildTargets<'_>,
    bufs: &mut BuildBuffers<'_>,
    recycled_shaped: Option<Arc<crate::ShapedParagraph>>,
    pass: BuildPass<'_>,
) {
    let style = ctx.spec.style;
    let line_height_mode = ctx.spec.line_height_mode;
    bufs.arena.clear();
    let corrected = ctx.base_spacing != 0.0
        || ctx.scratch.span_spacing.iter().flatten().any(|&(v, _)| v != 0.0)
        || pass.exact.iter().any(|&(_, v)| v != 0.0);
    let default_feats = resolve_default_features(
        ctx.mono_style, style.tracking == 0.0 && corrected, ctx.stripped || !style.features.is_empty(),
        ctx.features, ctx.explicit_trak, ctx.ligated_features, ctx.unligated, ctx.predicted_family_feats,
    );
    let default_lh = match line_height_mode {
        LineHeightMode::Relative | LineHeightMode::Absolute | LineHeightMode::TopAligned => {
            EngineLineHeight::Absolute(ctx.line_px * ctx.scale)
        }
        LineHeightMode::FontMetrics => EngineLineHeight::MetricsRelative(1.0),
    };
    let default_va = if line_height_mode == LineHeightMode::TopAligned {
        EngineVerticalAlign::TOP
    } else {
        EngineVerticalAlign::BASELINE
    };
    let mut default_span = SpanInput::plain(ctx.sans_ids.clone(), style.size * ctx.scale);
    default_span.weight = FontWeight::new(style.weight);
    default_span.width = ctx.spec.font_width;
    default_span.font_style = if style.italic { FontStyle::Italic } else { FontStyle::Normal };
    default_span.line_height = default_lh;
    default_span.vertical_align = default_va;
    default_span.letter_spacing = ctx.base_spacing * ctx.scale;
    let base_ws = if ctx.fit { -justify::BASE_EM * style.size * ctx.scale } else { 0.0 };
    default_span.word_spacing = if ctx.spec.word_spacing == 0.0 { base_ws } else { base_ws + ctx.spec.word_spacing * ctx.scale };
    default_span.locale = ctx.engine_lang;
    default_span.features = default_feats.as_slice();
    default_span.variations = ctx.default_vars;
    default_span.overflow_wrap = ctx.spec.wrap_anywhere;

    populate_span_arena(ctx, sys.fonts, sys.aliases, bufs, pass, corrected);
    let BuildBuffers { arena, compose, engine_boxes, final_default_span, final_certified_ascii, .. } = bufs;
    arena.with_composed(compose, ctx.text, ctx.scan.is_ascii, &default_span, |override_spans| {
        if ctx.can_record_incr {
            **final_default_span = if override_spans.is_empty() {
                Some(incremental::OwnedDefaultSpan::from_span_input(&default_span, 0, None))
            } else if override_spans.len() == 1 && override_spans[0].range == (0..ctx.text.len()) {
                Some(incremental::OwnedDefaultSpan::from_span_input(&override_spans[0], 1, None))
            } else if pass.exact.is_empty()
                && pass.weights.is_empty()
                && pass.fits.is_empty()
                && pass.font_scales.is_empty()
                && pass.bold.is_empty()
                && pass.family_overrides.is_empty()
                && pass.mono_quant.is_empty()
            {
                Some(incremental::OwnedDefaultSpan::from_span_input(&default_span, 0, None))
            } else {
                None
            };
        }
        sys.engine_scratch.shaper.ascii_font_hint = None;
        **final_certified_ascii = None;
        sys.engine_scratch.shaper.clear_last_certified_ascii_table();
        let recycled = recycled_shaped.or_else(|| sys.target.take_shaped_if_unique());
        use crate::fonts::web_fallback::EmojiScopeStack;
        let emoji_routed = ctx
            .scratch
            .routed
            .iter()
            .filter_map(|(r, stack)| match *stack {
                ROUTE_EMOJI_SANS_STACK => Some((r.clone(), EmojiScopeStack::Base)),
                ROUTE_EMOJI_MONO_STACK => Some((r.clone(), EmojiScopeStack::Mono)),
                _ => None,
            })
            .chain(ctx.extra_emoji_routed.iter().map(|(r, stack)| {
                let extra = &ctx.extra_emoji_stacks[*stack];
                (
                    r.clone(),
                    EmojiScopeStack::Span {
                        span_idx: extra.span_idx,
                        is_mono: extra.is_mono,
                        selected: &extra.selected_color,
                    },
                )
            }));
        let mut shaped = crate::fonts::web_fallback::with_platform_family_scope_routed(
            ctx.text, ctx.sans, ctx.mono, ctx.mono_style, ctx.spec.spans,
            &ctx.scratch.resolved_styles.families, emoji_routed, sys.preferred_emoji,
            ctx.selected_emoji_sans, ctx.selected_emoji_mono,
            || {
                crate::fonts::web_fallback::with_platform_scale(ctx.platform_scale, || {
                    sys.engine_scratch.shape_analyzed_paragraph_with_recycled(
                        ctx.text, &default_span, override_spans, engine_boxes, true, sys.fonts, recycled,
                    )
                })
            },
        );
        if !ctx.spec.font_synthesis.is_all()
            && let Some(s) = std::sync::Arc::get_mut(&mut shaped)
        {
            for face in &mut s.faces {
                ctx.spec.font_synthesis.apply(&mut face.synthesis);
            }
        }
        **final_certified_ascii = sys.engine_scratch.shaper.take_last_certified_ascii_table();
        if !sys.family_size_adjust.is_empty()
            && apply_family_size_adjust(
                &mut shaped,
                sys.fonts,
                sys.aliases,
                sys.family_size_adjust,
                sys.family_size_adjust_blobs,
            )
        {
            sys.engine_scratch.shaper.clear_last_ascii_table();
            **final_certified_ascii = None;
        }
        line_break::break_new_with_trailing(
            sys.engine_scratch, sys.target, shaped, ctx.spec.content, ctx.spec.blocks,
            ctx.spec.code_block, ctx.spec.text_indent, ctx.spec.hanging_indent,
            ctx.spec.line_layouts, ctx.indented, style.size, ctx.scale, ctx.max_width,
            ctx.spec.wrap_anywhere, ctx.spec.wrap_trailing_spaces, ctx.pretty, &ctx.scratch.no_wrap,
            ctx.fit.then_some(-justify::BASE_EM * style.size * ctx.scale), ctx.align,
        );
    });
}

#[inline(never)]
fn populate_span_arena(
    ctx: &BuildCtx<'_, '_>,
    fonts: &Collection,
    aliases: &FamilyAliases,
    bufs: &mut BuildBuffers<'_>,
    pass: BuildPass<'_>,
    corrected: bool,
) {
    let style = ctx.spec.style;
    let scale = ctx.scale;
    let arena = &mut *bufs.arena;
    for (range, lang) in &ctx.scratch.lang_overrides {
        arena.push(range.clone(), Prop::Locale(*lang));
    }
    prepare::push_no_wrap_props(arena, ctx.text, &ctx.scratch.no_wrap);
    let mono_stack_idx = ctx.mono_ids.map(|m| arena.intern_families(m.clone()));
    let mono_feats_idx = ctx
        .has_mono_span
        .then(|| arena.intern_features(InlineFeatures::from_slice(ctx.mono_span_feats)));
    push_span_props(
        arena, fonts, aliases, ctx.text, ctx.spec.spans, style, scale, ctx.spec.line_height_mode,
        ctx.rel_ratio, mono_stack_idx, mono_feats_idx, ctx.base_axes, ctx.base_spacing,
        ctx.mono_style, corrected, ctx.scratch,
    );
    for &(ref range, width) in &ctx.scratch.resolved_styles.widths {
        arena.push(range.clone(), Prop::Width(width));
    }
    if ctx.flat_styles.iter().any(|s| !s.span_variations().is_empty()) {
        for (range, vars) in crate::layout::shape_styles::resolve_span_style_variations(
            ctx.text, ctx.spec.spans, ctx.flat_styles, style, ctx.base_axes,
            &ctx.scratch.span_axes, ctx.default_vars,
        ) {
            let vi = arena.intern_variations(ResolvedVariations::Many(vars));
            arena.push(range, Prop::Variations(vi));
        }
    }
    for ov in pass.family_overrides {
        let reenable = !ov.is_mono && style.tracking == 0.0 && corrected;
        let fi = arena.intern_features(InlineFeatures::from_slice_with_ligatures(&ov.features, reenable));
        arena.push(ov.range.clone(), Prop::Features(fi));
    }
    prepare::push_span_line_height_modes(
        arena, ctx.text, ctx.flat_styles, ctx.resized_ranges, ctx.spec.line_height_mode,
        ctx.line_px, ctx.rel_ratio, scale,
    );
    for (i, (range, stack)) in ctx.scratch.resolved_styles.scripts.iter().enumerate() {
        let primary_len = ctx.scratch.resolved_styles.script_primary_lens.get(i).copied().unwrap_or(stack.len());
        let fi = arena.intern_families(resolve_family_stack_split(fonts, aliases, stack, primary_len));
        arena.push(range.clone(), Prop::Families(fi));
    }
    for (range, w) in pass.weights { arena.push(range.clone(), Prop::Weight(FontWeight::new(*w))); }
    for (range, lh) in pass.fits { arena.push(range.clone(), Prop::LineHeight(EngineLineHeight::Absolute(*lh * scale))); }
    for (range, sz) in pass.font_scales { arena.push(range.clone(), Prop::FontSize(*sz * scale)); }
    for &(ref range, offset, expand) in &ctx.scratch.resolved_styles.baselines {
        arena.push(range.clone(), Prop::VerticalAlign(EngineVerticalAlign::length(offset * scale)));
        if !expand {
            arena.push(range.clone(), Prop::LineHeight(EngineLineHeight::Absolute(0.0)));
        }
    }
    for range in pass.bold { arena.push(range.clone(), Prop::SynthBold(true)); }
    for (range, stack) in &ctx.scratch.routed {
        let fi = arena.intern_families(resolve_family_stack_split(
            fonts, aliases, &ctx.scratch.stacks[*stack], ctx.scratch.stack_primary_lens[*stack],
        ));
        arena.push(range.clone(), Prop::Families(fi));
    }
    for (range, stack) in ctx.extra_emoji_routed {
        let extra = &ctx.extra_emoji_stacks[*stack];
        let fi = arena.intern_families(resolve_family_stack_split(
            fonts, aliases, &extra.families, extra.primary_len,
        ));
        arena.push(range.clone(), Prop::Families(fi));
    }
    for (range, stack) in ctx.pua_routed {
        let fi = arena.intern_families(resolve_family_stack(fonts, aliases, &ctx.pua_stacks[*stack]));
        arena.push(range.clone(), Prop::Families(fi));
    }
    for (range, v) in &ctx.span_ls.pushed { arena.push(range.clone(), Prop::LetterSpacing(*v * scale)); }
    for (range, v) in pass.exact { arena.push(range.clone(), Prop::LetterSpacing(*v * scale)); }
    for (range, v) in &ctx.scratch.resolved_styles.word_spacings { arena.push(range.clone(), Prop::WordSpacing(*v * scale)); }
    for (range, v) in ctx.widen { arena.push(range.clone(), Prop::WordSpacing(*v * scale)); }
    let exact_map = if pass.bold.is_empty() || pass.exact.is_empty() {
        SpanMap::empty()
    } else {
        SpanMap::new(pass.exact.iter().map(|(r, v)| (r.clone(), *v)))
    };
    for range in pass.bold {
        let at = range.start;
        let v = exact_map.get(at).unwrap_or_else(|| {
            ctx.span_ls.given_at(at, ctx.given_map.get(at).map_or(ctx.base_spacing, |v| v.0))
        });
        arena.push(range.clone(), Prop::LetterSpacing((v + synthetic_bold::ADVANCE) * scale));
    }
    for (range, v) in &pass.mono_quant.spacings { arena.push(range.clone(), Prop::LetterSpacing(*v * scale)); }
    for (range, shift_px) in &pass.mono_quant.shifts { arena.push(range.clone(), Prop::MonoShiftPx(*shift_px)); }
    if ctx.base_spacing != 0.0
        || ctx.scratch.span_spacing.iter().any(|v| v.is_some_and(|(s, _)| s != ctx.base_spacing))
        || !ctx.span_ls.is_empty()
        || pass.exact.iter().any(|&(_, v)| v != 0.0)
        || !pass.bold.is_empty()
        || !pass.mono_quant.spacings.is_empty()
    {
        prepare::ensure_zero_spacing(ctx.text, ctx.scan, bufs.zero_spacing, bufs.zero_spacing_ready);
        for range in bufs.zero_spacing.iter() {
            arena.push(range.clone(), Prop::LetterSpacing(0.0));
        }
    }
    push_inline_boxes(arena, ctx.scratch, bufs.engine_boxes);
}

#[inline]
fn build_correction_pass(
    sys: &mut TextSystem,
    ctx: &BuildCtx<'_, '_>,
    target: &mut BrokenParagraph,
    bufs: &mut BuildBuffers<'_>,
    pass: BuildPass<'_>,
) {
    let mut targets = BuildTargets {
        target, engine_scratch: &mut sys.engine_scratch,
        fonts: &sys.font_state.fonts, aliases: &sys.font_state.family_aliases,
        preferred_emoji: sys.font_state.preferred_emoji.as_deref(),
        family_size_adjust: &sys.font_state.family_size_adjust,
        family_size_adjust_blobs: &mut sys.font_state.family_size_adjust_blobs,
    };
    run_build_pass(ctx, &mut targets, bufs, None, pass);
}

/// Scales runs resolved to a family with a registered `size-adjust` multiplier (glyph draw size,
/// offsets, and advances) while leaving `span_metrics` untouched so the line box keeps the run's
/// own unadjusted metrics.
#[cold]
#[inline(never)]
fn apply_family_size_adjust(
    shaped: &mut Arc<crate::ShapedParagraph>,
    fonts: &Collection,
    aliases: &FamilyAliases,
    map: &crate::fonts::family_size_adjust::FamilySizeAdjustMap,
    cache: &mut rune_core::HashMap<(u64, u32), Option<f32>>,
) -> bool {
    let Some(para) = Arc::get_mut(shaped) else {
        return false;
    };
    let mut changed = false;
    for run in &mut para.runs {
        if run.font_size <= 0.0 || crate::is_hidden_size(run.font_size) {
            continue;
        }
        let face = &para.faces[run.face_id as usize];
        let Some(factor) = crate::fonts::family_size_adjust::resolve_face_size_adjust(
            map, aliases, fonts, &face.blob, face.index, face.family, cache,
        ) else {
            continue;
        };
        changed = true;
        run.font_size *= factor;
        for g in &mut para.glyphs[run.glyph_start as usize..run.glyph_end as usize] {
            g.x *= factor;
            g.y *= factor;
            g.advance *= factor;
        }
        let mut run_adv = 0.0_f32;
        for c in &mut para.clusters[run.cluster_start as usize..run.cluster_end as usize] {
            c.advance *= factor;
            run_adv += c.advance;
        }
        run.advance = run_adv;
        if let Some(rare) = para.rare.as_deref_mut() {
            let cr = run.cluster_start..run.cluster_end;
            for (ci, adv) in &mut rare.ligature_advances {
                if cr.contains(ci) {
                    *adv *= factor;
                }
            }
        }
    }
    changed
}

#[inline(never)]
fn merge_guarded_symbol_spacing(
    engine_scratch: &mut EngineScratch,
    ctx: &BuildCtx<'_, '_>,
    layout: &BrokenParagraph,
    exact: &mut Vec<(Range<usize>, f32)>,
) {
    // Compute collision clearance on the canonical unwrapped, start-aligned,
    // unindented break so Stage-1 `ShapedParagraph` advances remain independent of
    // wrap width, alignment, and indentation across cached and paragraph rebreaks.
    let canonical = !ctx.indented
        && !ctx.has_indented_blocks
        && ctx.spec.line_layouts.is_empty()
        && ctx.spec.text_indent == 0.0
        && ctx.spec.hanging_indent == HangingIndent::None
        && !ctx.fit
        && !ctx.pretty
        && !ctx.spec.balance
        && ctx.spec.text_box_trim == crate::TextBoxTrim::None
        && ctx.align == Alignment::Start
        && (ctx.max_width.is_none()
            || (!layout.is_rtl()
                && layout.shaped.para_base_levels.is_empty()
                && layout.line_extras.is_empty()
                && layout.lines().all(|l| {
                    matches!(l.break_reason(), BreakReason::None | BreakReason::Explicit)
                })));
    let base_at = |at: usize| {
        ctx.span_ls.given_at(at, ctx.given_map.get(at).map_or(ctx.base_spacing, |v| v.0))
    };
    if canonical {
        crate::layout::symbol_spacing::merge_symbol_spacing(layout, ctx.text, ctx.scale, exact, base_at);
    } else {
        let mut probe = BrokenParagraph::default();
        engine_scratch.rebreak_into(&mut probe, Arc::clone(&layout.shaped), &EngineBreakParams::default());
        crate::layout::symbol_spacing::merge_symbol_spacing(&probe, ctx.text, ctx.scale, exact, base_at);
    }
}

impl TextSystem {
    #[inline(never)]
    pub(super) fn load_cold_fallbacks(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        flat_styles: &[SpanStyle],
        mono_spans: &SpanMap<()>,
        scratch: &ShapeScratch,
        language: Option<Language>,
    ) {
        self.with_deferred_cjk_register(|ts| {
            ts.load_fallbacks(text, spec.style, spec.spans, mono_spans, flat_styles, &scratch.routes, language);
            if !scratch.lang_overrides.is_empty() {
                ts.load_cjk_overrides(text, spec.style, &scratch.lang_overrides);
            }
            for s in flat_styles {
                if let Some(slang) = s.span_lang() {
                    ts.load_cjk_overrides(text, spec.style, &[(s.range(), Some(slang))]);
                }
            }
        });
    }

    /// Runs `f` with CJK fallback list registration deferred until `f` returns, restoring
    /// `cjk_register_deferred` on unwind without flushing a partial batch during a panic.
    pub(crate) fn with_deferred_cjk_register<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        struct DeferCjkGuard<'a> {
            ts: &'a mut TextSystem,
            prev: bool,
        }
        impl Drop for DeferCjkGuard<'_> {
            fn drop(&mut self) {
                if self.prev {
                    return;
                }
                if std::thread::panicking() {
                    self.ts.font_state.fallbacks.cjk_register_deferred = false;
                    self.ts.font_state.fallbacks.cjk_register_dirty = false;
                } else {
                    self.ts.font_state.flush_deferred_cjk_fallbacks();
                }
            }
        }
        let prev = std::mem::replace(&mut self.font_state.fallbacks.cjk_register_deferred, true);
        let mut guard = DeferCjkGuard { ts: self, prev };
        f(guard.ts)
    }

    #[inline(never)]
    pub(super) fn run_correction_passes(
        &mut self,
        ctx: &BuildCtx<'_, '_>,
        corr: &mut CorrectionCtx<'_>,
        target: &mut BrokenParagraph,
        bufs: &mut BuildBuffers<'_>,
    ) {
        let style = ctx.spec.style;
        let spans = ctx.spec.spans;
        let no_quant = MonoQuant::EMPTY;
        let font_scales = if crate::fonts::optical_scale::has_any() {
            if ctx.has_mono_span && !corr.built_mono_spans {
                *corr.mono_spans = SpanMap::new(
                    spans.iter().filter(|s| s.mono).map(|s| (s.start as usize..s.end as usize, ())),
                );
            }
            self.optical_scale_corrections(
                target, ctx.text, ctx.scale, style.family, ctx.flat_styles, corr.mono_spans, corr.script_runs,
            )
        } else { Vec::new() };
        let family_overrides = self.family_feature_overrides(
            target, ctx.text, ctx.mono_style, corr.mono_spans, ctx.flat_styles, ctx.features,
            ctx.explicit_trak, &ctx.scratch.resolved_styles.features, ctx.predicted_family_feats,
        );
        let weight_corr = self.verify_weights(corr.system, corr.weights, corr.weight_map, style, target);
        let mut applied_pre_exact = corr.applied_pre_exact;
        if !weight_corr.is_empty() || !font_scales.is_empty() || !family_overrides.is_empty() {
            applied_pre_exact = false;
            corr.weights.extend(weight_corr);
            build_correction_pass(
                self, ctx, target, bufs,
                BuildPass { exact: &[], weights: corr.weights, fits: corr.pre_fits, font_scales: &font_scales, bold: corr.pre_bold, family_overrides: &family_overrides, mono_quant: &no_quant },
            );
        }
        let mut fits = if (!corr.pre_fits_exact_empty || !font_scales.is_empty())
            && !corr.fit_rooms.is_empty()
            && let Some(strut) = corr.strut
        {
            #[cfg(test)]
            { self.family_stacks.mono_fits_post_calls += 1; }
            inline_fit::mono_fits(target, corr.fit_rooms, style, ctx.scale, strut)
        } else { Vec::new() };
        if !fits.is_empty() && !ctx.flat_styles.is_empty() {
            fits.retain(|(r, _)| {
                !ctx.flat_styles.iter().any(|s| {
                    s.span_line_height_mode().is_some_and(|m| m != LineHeightMode::Relative)
                        && (s.start() as usize) < r.end
                        && r.start < (s.end() as usize)
                })
            });
        }
        let bolds = corr.system
            && ctx.spec.font_synthesis.weight
            && (style.weight >= 600.0 || spans.iter().any(|s| s.weight.is_some_and(|w| w >= 600.0)));
        let bold = if bolds {
            let wanted = |at: usize| corr.weight_map.get(at).unwrap_or(style.weight);
            system_weight::synthetic_bold(
                &mut self.font_state.system_faces, &self.font_state.fonts,
                &self.font_state.font_files, target, wanted,
            )
        } else { Vec::new() };
        if fits.as_slice() != corr.pre_fits || bold.as_slice() != corr.pre_bold {
            applied_pre_exact = false;
            build_correction_pass(
                self, ctx, target, bufs,
                BuildPass { exact: &[], weights: corr.weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &no_quant },
            );
        }
        self.ensure_exact_zero_spacing(
            target, ctx.text, ctx.scan, applied_pre_exact, ctx.given_map.is_empty(), corr.base_trak,
            ctx.base_spacing, style.size, ctx.scale, bufs.zero_spacing, bufs.zero_spacing_ready,
        );
        let trak = corr.trak_spacing;
        let (mut exact, rebuild_exact) = self.resolve_exact_spacings(
            target, ctx.text.len(), bufs.zero_spacing, style, corr.base_trak, ctx.base_spacing,
            ctx.scale, corr.predicted_tracked, ctx.explicit_trak, ctx.span_ls, ctx.given_map,
            corr.pre_trak_eligible, applied_pre_exact, !font_scales.is_empty(), corr.pre_exact,
            |t, sz, on| trak.eval(t, sz, on),
        );
        if ctx.scan.may_have_guarded_symbol
            && ctx.scale.is_finite()
            && ctx.scale > 0.0
            && crate::layout::symbol_spacing::guarded_symbol_span(ctx.text).is_some()
        {
            merge_guarded_symbol_spacing(&mut self.engine_scratch, ctx, target, &mut exact);
        }
        if !exact.is_empty() || rebuild_exact {
            build_correction_pass(
                self, ctx, target, bufs,
                BuildPass { exact: &exact, weights: corr.weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &no_quant },
            );
        }
        if corr.needs_mono_quant {
            #[cfg(test)]
            { self.family_stacks.mono_quant_calls += 1; }
            let mono_quant = self.mono_cell_quantization(
                target, ctx.text, spans, ctx.flat_styles, style, ctx.scale, ctx.mono_style,
                corr.mono_spans, ctx.base_spacing, ctx.given_map, ctx.span_ls, &exact, &bold,
            );
            if !mono_quant.is_empty() {
                build_correction_pass(
                    self, ctx, target, bufs,
                    BuildPass { exact: &exact, weights: corr.weights, fits: &fits, font_scales: &font_scales, bold: &bold, family_overrides: &family_overrides, mono_quant: &mono_quant },
                );
            }
        }
    }

    #[inline(never)]
    pub(super) fn finish_post_shape_fallbacks(
        &mut self,
        ctx: &BuildCtx<'_, '_>,
        layout: &BrokenParagraph,
    ) {
        self.request_on_demand_fonts(
            layout, ctx.text, ctx.spec.style, ctx.spec.spans, ctx.sans, ctx.mono,
            &ctx.scratch.resolved_styles.families, &ctx.scratch.resolved_styles.scripts,
            &ctx.scratch.routes,
        );
        self.check_embedded_inter_demand(layout, ctx.text, ctx.spec.style, ctx.spec.spans, ctx.flat_styles);
        if layout.shaped.has_notdef
            && (!self.font_state.has_unresolved_fallback || !self.font_state.fallbacks.unresolved_overflow)
        {
            crate::layout::shape_styles::record_layout_notdef(layout, ctx.text, &mut self.font_state);
        }
    }
}
