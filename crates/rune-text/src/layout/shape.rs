//! Shaping and line-breaking a keyed rich text layout ([`TextSystem::layout_keyed`]).

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::fonts::css::FontFamilyName;
use rune_core::tok::{Family, OpticalSize, TextStyle};

use crate::engine::{
    Alignment, AnalysisMode, BaseDirection, BreakParams as EngineBreakParams, BrokenParagraph,
    LineBreakConfig, LineBreakStrictness,
};
use crate::fonts::fallback::{self, Route};
use crate::fonts::{language, system_weight};
use crate::raster::synthetic_bold;
use crate::{
    Collection, Entry, FamilyId, InlineAlign, Keep, LineHeightMode, PillChip, Span, SpanBoxRun, TextInput,
    TextSystem, Trak, font_trak, mono_tab_stops, shape_key,
};

use super::shape_styles::ShapeScratch;
use super::span_map::SpanMap;
use super::{hash, inline_fit, justify, line_break};

/// How strictly Japanese and Chinese lines break, one switch (`Strict` matches JIS X 4051).
const LINE_BREAK_CONFIG: LineBreakConfig = LineBreakConfig {
    strictness: LineBreakStrictness::Strict,
    word_break: crate::engine::WordBreakMode::Normal,
    is_cj: false,
};

/// Cache key discriminator mixed in when `text-wrap: pretty` is active.
const PRETTY_KEY_MASK: u64 = 0x7072_6574_7479_0001;

/// Invisible zero-width Unicode formatting controls (all 12 bidi controls plus sibling
/// standalone `Cf` default-ignorable controls that form their own grapheme cluster).
pub(super) fn is_zero_width_format_control(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Coalesced UTF-8 byte ranges of invisible zero-width formatting controls in `text`.
fn zero_spacing_ranges_into(text: &str, ranges: &mut Vec<Range<usize>>) {
    ranges.clear();
    if text.is_ascii() {
        return;
    }
    for (i, c) in text.char_indices() {
        if is_zero_width_format_control(c) {
            let end = i + c.len_utf8();
            match ranges.last_mut() {
                Some(last) if last.end == i => last.end = end,
                _ => ranges.push(i..end),
            }
        }
    }
}

#[inline]
fn inline_quantized(ascent: f32, descent: f32, line: f32) -> (f32, f32) {
    let (a, d) = (ascent.round(), descent.round());
    let over = a + ((line - a - d) / 2.0).floor();
    (over, line - over)
}

fn inline_fit_height(a: f32, d: f32, own: f32, over: f32, under: f32) -> Option<f32> {
    let (o, u) = inline_quantized(a, d, own);
    if o <= over && u <= under {
        return None;
    }
    let mut k = ((own - a - d) / 2.0).floor();
    for _ in 0..64 {
        let low = a + d + 2.0 * k;
        let h = own.min(under + a + k).min(low + 2.0 - 1.0 / 64.0);
        if a + k <= over && h >= low + 1e-3 && h > 0.0 {
            return Some(h);
        }
        k -= 1.0;
    }
    Some(0.0)
}

fn predict_mono_fits(
    text: &str,
    spans: &[Span],
    flat_styles: &[crate::SpanStyle],
    pills: &[super::shape_styles::ShapedPill],
    style: TextStyle,
    scale: f32,
    strut: (f32, f32),
) -> Vec<(Range<usize>, f32)> {
    if !spans.iter().any(|s| s.mono) || style.size <= 0.0 || scale <= 0.0 {
        return Vec::new();
    }
    let is_pad_char = |c: char| c.is_whitespace() || is_zero_width_format_control(c);
    let room = |s: &Span| {
        !s.mono
            && s.size.is_some_and(|z| z < style.size)
            && text
                .get(s.start as usize..s.end as usize)
                .is_some_and(|t| !t.is_empty() && t.chars().all(is_pad_char))
    };
    let rooms = SpanMap::new(spans.iter().filter(|s| room(s)).map(|s| {
        ((s.start as usize).min(text.len())..(s.end as usize).min(text.len()), s.size.unwrap())
    }));
    if rooms.is_empty() {
        return Vec::new();
    }
    let (ascent, descent) = (strut.0 * style.size * scale, strut.1 * style.size * scale);
    let line = style.line_px() * scale;
    let (over, under) = inline_quantized(ascent, descent, line);
    let mut out: Vec<(Range<usize>, f32)> = Vec::new();
    rooms.for_each_in(0..text.len(), |r, sz_opt| {
        let Some(sz_pt) = sz_opt else { return };
        if pills.iter().any(|p| p.stands.is_some() && p.range.start < r.end && r.start < p.range.end) {
            return;
        }
        let size = sz_pt * scale;
        if size > style.size * scale + 1e-3 {
            return;
        }
        let own = line / (style.size * scale) * size;
        let Some(fit_px) = inline_fit_height((strut.0 * size).round(), (strut.1 * size).round(), own, over, under) else {
            return;
        };
        let lh = fit_px / scale;
        match out.last_mut() {
            Some((last, v)) if last.end == r.start && *v == lh => last.end = r.end,
            _ => out.push((r, lh)),
        }
    });
    out.retain(|(r, _)| {
        !flat_styles.iter().any(|s| {
            s.span_line_height_mode().is_some_and(|m| m != LineHeightMode::Relative)
                && (s.start() as usize) < r.end
                && r.start < (s.end() as usize)
        })
    });
    out
}

fn dw_nearest_weight(wanted: f32, weights: impl Iterator<Item = f32>) -> Option<f32> {
    let lean = |w: f32| (w - 400.0) * (wanted - 400.0);
    weights.min_by(|a, b| {
        (a - wanted)
            .abs()
            .total_cmp(&(b - wanted).abs())
            .then_with(|| lean(*b).total_cmp(&lean(*a)))
    })
}

/// `sys_ids` must be sorted in ascending `FamilyId` order.
fn predict_stack_dw_face(
    fonts: &Collection,
    sys_ids: &[FamilyId],
    stack: &[FontFamilyName<'_>],
    wanted: f32,
    italic: bool,
) -> (Option<f32>, bool) {
    use crate::fonts::locale::{FontStyle as RuneFontStyle, FontWidth as RuneFontWidth};
    for fam in stack {
        let FontFamilyName::Named(name) = fam else { continue };
        let Some(fid) = fonts.family_id(name.as_ref()) else { continue };
        let Some(family) = fonts.family(fid) else { continue };
        if family.fonts().is_empty() { continue; }
        if sys_ids.binary_search(&fid).is_err() || family.fonts().iter().any(|f| f.has_weight_axis()) {
            return (None, false);
        }
        let has_italic = italic
            && family.fonts().iter().any(|f| {
                f.width() == RuneFontWidth::NORMAL && f.style() != RuneFontStyle::Normal
            });
        let near = dw_nearest_weight(
            wanted,
            family
                .fonts()
                .iter()
                .filter(|f| {
                    f.width() == RuneFontWidth::NORMAL
                        && if has_italic {
                            f.style() != RuneFontStyle::Normal
                        } else {
                            f.style() == RuneFontStyle::Normal
                        }
                })
                .map(|f| f.weight().value()),
        );
        let Some(near) = near else { return (None, false); };
        let weight_override = (near != wanted).then_some(near);
        let needs_bold = wanted >= 600.0 && near < 600.0;
        return (weight_override, needs_bold);
    }
    (None, false)
}

/// `sys_ids` must be sorted in ascending `FamilyId` order.
#[allow(clippy::too_many_arguments)]
fn predict_windows_weights_and_bold(
    fonts: &Collection,
    sys_ids: &[FamilyId],
    text: &str,
    spans: &[Span],
    weight_map: &SpanMap<f32>,
    resolved_families: &[(Range<usize>, super::shape_styles::FamilyStack)],
    resolved_scripts: &[(Range<usize>, super::shape_styles::FamilyStack)],
    routed: &[(Range<usize>, usize)],
    pua_routed: &[(Range<usize>, usize)],
    style: TextStyle,
    sans: &[FontFamilyName<'static>],
    mono: &[FontFamilyName<'static>],
    cuts: &mut Vec<usize>,
) -> (Vec<(Range<usize>, f32)>, Vec<Range<usize>>) {
    if text.is_empty() || sys_ids.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut pre_weights: Vec<(Range<usize>, f32)> = Vec::new();
    let mut pre_bold_ranges: Vec<Range<usize>> = Vec::new();
    let simple = spans
        .iter()
        .all(|s| !(s.start < s.end && (s.mono || s.italic || s.weight.is_some())))
        && resolved_families.is_empty()
        && resolved_scripts.is_empty()
        && routed.is_empty()
        && pua_routed.is_empty();
    if simple {
        let (w_ov, needs_bold) = predict_stack_dw_face(fonts, sys_ids, sans, style.weight, style.italic);
        if let Some(w) = w_ov { pre_weights.push((0..text.len(), w)); }
        if needs_bold { pre_bold_ranges.push(0..text.len()); }
    } else {
        let len = text.len();
        let routed_map = SpanMap::new(
            routed.iter().chain(pua_routed.iter()).map(|(r, _)| (r.start.min(len)..r.end.min(len), ())),
        );
        let script_map = SpanMap::new(resolved_scripts.iter().enumerate().map(|(i, (r, _))| (r.start.min(len)..r.end.min(len), i)));
        let family_map = SpanMap::new(resolved_families.iter().enumerate().map(|(i, (r, _))| (r.start.min(len)..r.end.min(len), i)));
        let mono_map = SpanMap::new(spans.iter().filter(|s| s.mono && s.start < s.end).map(|s| ((s.start as usize).min(len)..(s.end as usize).min(len), ())));
        let italic_map = if style.italic {
            SpanMap::empty()
        } else {
            SpanMap::new(spans.iter().filter(|s| s.italic && s.start < s.end).map(|s| ((s.start as usize).min(len)..(s.end as usize).min(len), ())))
        };
        cuts.clear();
        cuts.reserve(2 + spans.len() * 2 + resolved_families.len() * 2 + resolved_scripts.len() * 2);
        cuts.push(0);
        cuts.push(len);
        for s in spans {
            if s.start < s.end && (s.mono || s.italic || s.weight.is_some()) {
                cuts.push((s.start as usize).min(len));
                cuts.push((s.end as usize).min(len));
            }
        }
        for (r, _) in resolved_families { cuts.push(r.start.min(len)); cuts.push(r.end.min(len)); }
        for (r, _) in resolved_scripts { cuts.push(r.start.min(len)); cuts.push(r.end.min(len)); }
        for (r, _) in routed.iter().chain(pua_routed.iter()) { cuts.push(r.start.min(len)); cuts.push(r.end.min(len)); }
        rune_core::sort::sort_usize(cuts);
        cuts.dedup();
        for win in cuts.windows(2) {
            let (a, b) = (win[0], win[1]);
            if a >= b || routed_map.get(a).is_some() { continue; }
            let stack = script_map
                .get(a)
                .map(|i| resolved_scripts[i].1.as_slice())
                .or_else(|| family_map.get(a).map(|i| resolved_families[i].1.as_slice()))
                .unwrap_or_else(|| if mono_map.get(a).is_some() { mono } else { sans });
            let wanted = weight_map.get(a).unwrap_or(style.weight);
            let italic = style.italic || italic_map.get(a).is_some();
            let (w_ov, needs_bold) = predict_stack_dw_face(fonts, sys_ids, stack, wanted, italic);
            if let Some(w) = w_ov {
                match pre_weights.last_mut() {
                    Some((last, prev)) if last.end == a && *prev == w => last.end = b,
                    _ => pre_weights.push((a..b, w)),
                }
            }
            if needs_bold {
                match pre_bold_ranges.last_mut() {
                    Some(last) if last.end == a => last.end = b,
                    _ => pre_bold_ranges.push(a..b),
                }
            }
        }
    }
    (pre_weights, pre_bold_ranges)
}

impl TextSystem {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_keyed(
        &mut self,
        shape: Option<u64>,
        text: &str,
        spans: &[Span],
        blocks: &[crate::Block],
        text_indent: f32,
        pills: &[PillChip],
        span_boxes: &[SpanBoxRun],
        inline_boxes: &[crate::InlineBoxRun],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        wrap_anywhere: bool,
        pretty: bool,
        keep: Keep,
        base: BaseDirection,
    ) -> Rc<BrokenParagraph> {
        let input = TextInput {
            shape_key: shape,
            blocks,
            text_indent,
            pills,
            span_boxes,
            inline_boxes,
            wrap_anywhere,
            pretty,
            dir: super::rich::text_dir_of(base),
            ..TextInput::plain(text, spans, style)
        };
        self.layout_input(&input, scale, max_width, align, keep)
    }

    pub(crate) fn layout_input(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
    ) -> Rc<BrokenParagraph> {
        self.layout_input_with_prev(spec, scale, max_width, align, keep, None)
    }

    pub(crate) fn layout_input_with_prev(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
        prev_hint: Option<&BrokenParagraph>,
    ) -> Rc<BrokenParagraph> {
        self.layout_input_mode_with_prev(spec, scale, max_width, align, keep, false, true, true, prev_hint)
    }

    #[inline]
    pub(super) fn layout_mode_flags(
        spec: &TextInput<'_>,
        max_width: Option<f32>,
        align: Alignment,
    ) -> (bool, bool, bool) {
        let has_indented_blocks = spec.blocks.iter().any(|&b| b != crate::Block::Paragraph);
        let fit = spec.total_fit
            && align == Alignment::Justify
            && justify::eligible(spec.content, spec.blocks, spec.style, spec.base());
        let pretty = spec.pretty
            && max_width.is_some()
            && !matches!(spec.style.family, Family::Mono | Family::SystemMono);
        (has_indented_blocks, fit, pretty)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn compute_layout_keys(
        &self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        has_indented_blocks: bool,
        fit: bool,
        pretty: bool,
    ) -> (u64, u64) {
        let base = spec.base();
        let byte_order = spec.is_byte_order();
        let sk = spec.shape_key.unwrap_or_else(|| {
            let k = shape_key(spec.content, spec.spans, spec.style, scale, spec.wrap_anywhere, spec.pills);
            let k = hash::mix_span_boxes(k, spec.span_boxes);
            let k = hash::mix_inline_boxes(k, spec.inline_boxes);
            let k = hash::mix_no_wrap_ranges(k, spec.no_wrap_ranges);
            let k = hash::mix_span_styles(k, spec.span_styles);
            let k = hash::mix_element_features(k, spec.element_features);
            let k = hash::mix_mono_tab_columns(k, spec.mono_tab_columns);
            let k = hash::mix_line_height_mode(k, spec.line_height_mode);
            let k = hash::mix_language(k, spec.language);
            hash::byte_ordered(hash::directed(k, base), byte_order)
        });
        let sk = hash::mix_family_features_hash(sk, self.font_state.family_features_hash);
        let sk = if fit { sk ^ justify::KEY } else { sk };
        let k = hash::mix_line_layouts(
            hash::mix_code_block(
                hash::break_key(
                    sk,
                    max_width,
                    align,
                    has_indented_blocks.then_some(spec.blocks),
                    spec.text_indent,
                    spec.hanging_indent,
                ),
                spec.code_block,
                has_indented_blocks.then_some(spec.blocks),
            ),
            spec.line_layouts,
        ) ^ if pretty { PRETTY_KEY_MASK } else { 0 };
        (sk, k)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_input_mode(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
        no_wrap_analysis: bool,
        stamp_id: bool,
        allow_keyboard_route: bool,
    ) -> Rc<BrokenParagraph> {
        self.layout_input_mode_with_prev(
            spec, scale, max_width, align, keep, no_wrap_analysis, stamp_id, allow_keyboard_route, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_input_mode_with_prev(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
        no_wrap_analysis: bool,
        stamp_id: bool,
        allow_keyboard_route: bool,
        prev_hint: Option<&BrokenParagraph>,
    ) -> Rc<BrokenParagraph> {
        let byte_order = spec.is_byte_order();
        let (text_indent, hanging_indent, pills, span_boxes, inline_boxes, no_wrap_ranges, base) = (
            spec.text_indent,
            spec.hanging_indent,
            spec.pills,
            spec.span_boxes,
            spec.inline_boxes,
            spec.no_wrap_ranges,
            spec.base(),
        );
        self.follow_global_epochs();
        let cache = keep == Keep::Cached;
        let saved_scratch = (keep == Keep::Secret).then(|| {
            let mut secret = crate::engine::EngineScratch::new();
            secret.set_ascii_edit_reuse_enabled(false);
            std::mem::replace(&mut *self.engine_scratch, secret)
        });
        let (has_indented_blocks, fit, pretty) = Self::layout_mode_flags(spec, max_width, align);
        let (shape_key, key) = if cache {
            self.compute_layout_keys(spec, scale, max_width, align, has_indented_blocks, fit, pretty)
        } else {
            (0, 0)
        };
        let g = self.generation;
        if cache && let Some(l) = self.layouts.get_hit_rc(key, g) {
            if spec.redacted {
                l.redacted.set(true);
            }
            self.layouts.remove_culled_shape(shape_key);
            if self.shape_index.evict_debt() > 0 {
                self.shape_index.entry(shape_key).or_insert(key);
            }
            return l;
        }
        let no_inline_extras = pills.is_empty() && span_boxes.is_empty() && no_wrap_ranges.is_empty();
        if cache && no_inline_extras {
            let plain_single = align == Alignment::Start
                && !fit
                && !has_indented_blocks
                && inline_boxes.is_empty()
                && spec.line_layouts.is_empty()
                && hanging_indent == crate::HangingIndent::None
                && text_indent == 0.0;
            if let Some(l) = self.try_rebreak_cached(
                spec,
                scale,
                max_width,
                align,
                fit,
                pretty,
                has_indented_blocks || spec.code_block != crate::CodeBlockLayout::default(),
                has_indented_blocks,
                plain_single,
                &[],
                shape_key,
                key,
                g,
            ) {
                return l;
            }
        }
        let mut scratch = if keep == Keep::Secret {
            Box::default()
        } else {
            self.family_stacks.take_scratch()
        };
        let l = self.layout_with_scratch(
            spec, scale, max_width, align, keep, no_wrap_analysis, stamp_id,
            allow_keyboard_route, byte_order, base, has_indented_blocks, fit, pretty,
            cache, no_inline_extras, shape_key, key, g, &mut scratch, prev_hint,
        );
        if keep != Keep::Secret {
            self.family_stacks.put_scratch(scratch);
        }
        if let Some(saved) = saved_scratch {
            *self.engine_scratch = saved;
            super::shaper_gauge::sync_shaper_gauge();
        } else {
            super::shaper_gauge::sync_shaper_gauge_if_changed();
        }
        l
    }

    #[allow(clippy::too_many_arguments)]
    fn try_rebreak_cached(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        fit: bool,
        pretty: bool,
        has_indented_blocks: bool,
        indented: bool,
        plain_single: bool,
        no_wrap: &[(usize, usize)],
        shape_key: u64,
        key: u64,
        g: u32,
    ) -> Option<Rc<BrokenParagraph>> {
        enum Source {
            Intrinsic,
            Culled(usize),
            Moved(u32, bool, usize, usize, bool),
            Pooled(bool, usize, usize),
        }
        // 1. Check plain single-line width-widening reuse and existing Stage-1 `Arc<ShapedParagraph>` via `shape_index`.
        let mut removed = None;
        let (shaped, mut l, source) = if let Some(&prev) = self.shape_index.get(&shape_key)
            && let Some(entry) = self.layouts.get_mut(&prev)
        {
            if spec.redacted {
                entry.value.redacted.set(true);
            }
            if plain_single && entry.fits_single_line(max_width) {
                let (was_used, was_promoted, cost) = (entry.used, entry.is_promoted(), entry.cost);
                entry.touch(g);
                if max_width.is_some() {
                    entry.clear_unconstrained();
                }
                let hit = entry.value.clone();
                if was_used != g {
                    self.layouts.note_used_touch(g, cost, was_promoted);
                }
                self.layouts.remove_culled_shape(shape_key);
                return Some(hit);
            }
            let shaped = Arc::clone(&entry.value.shaped);
            let can_move = entry.can_rebreak_in_place(g, max_width, || {
                !has_indented_blocks
                    && spec.line_layouts.is_empty()
                    && !fit
                    && spec.text_indent == 0.0
                    && spec.hanging_indent == crate::HangingIndent::None
                    && {
                        let min_key = hash::break_key(shape_key, Some(0.0), align, None, 0.0, crate::HangingIndent::None);
                        prev == min_key || prev == (min_key ^ PRETTY_KEY_MASK)
                    }
            });
            let promoted_prev = entry.is_promoted() || entry.used != g;
            self.layouts.remove_culled_shape(shape_key);
            let source_key = if can_move {
                Some(prev)
            } else if max_width.is_some() {
                self.layouts.spare_width(shape_key, g)
            } else {
                None
            };
            if max_width.is_some() && source_key != Some(prev) {
                self.layouts.remember_width(shape_key, prev);
            }
            if let Some(sk_remove) = source_key
                && let Some(old) = self.layouts.remove(&sk_remove)
            {
                if spec.redacted {
                    old.value.redacted.set(true);
                }
                removed = Some((sk_remove, crate::layout::id::of(&old.value)));
                let pass = old.prepared_pass();
                let promoted = old.is_promoted() || old.used != g;
                let (stage2_floor, owned_s1) = self.layouts.split_moved_stage1(&old, &shaped);
                let repeat_probe = max_width.is_none() && old.used != g;
                (shaped, old.value, Source::Moved(pass, promoted, stage2_floor, owned_s1, repeat_probe))
            } else {
                let (recycled, cap, _) = if spec.redacted {
                    (Rc::new(BrokenParagraph::default()), 0, false)
                } else {
                    self.layouts.take_recycled(spec.content.len(), false)
                };
                (shaped, recycled, Source::Pooled(promoted_prev, cap, 0))
            }
        } else if let Some(shaped) = self.layouts.take_culled_shape(shape_key) {
            let (recycled, cap, _) = if spec.redacted {
                (Rc::new(BrokenParagraph::default()), 0, false)
            } else {
                self.layouts.take_recycled(spec.content.len(), false)
            };
            (shaped, recycled, Source::Culled(cap))
        } else {
            let probe_key = hash::break_key(shape_key, None, align, None, 0.0, crate::HangingIndent::None);
            let probe = self.layouts.take_intrinsic(probe_key)?;
            let shaped = Arc::clone(&probe.shaped);
            (shaped, probe, Source::Intrinsic)
        };

        self.rebroken += 1;
        let _break_time = crate::profile::TextScope::enter();
        let mut source = source;
        if Rc::get_mut(&mut l).is_none() {
            let is_culled = matches!(source, Source::Culled(_));
            let (promoted, owned_s1) = match source {
                Source::Moved(_, p, _, s1, _) | Source::Pooled(p, _, s1) => (p, s1),
                Source::Culled(_) => (true, 0),
                Source::Intrinsic => (false, 0),
            };
            let (mut fresh, cap, _) = if spec.redacted {
                (Rc::new(BrokenParagraph::default()), 0, false)
            } else {
                self.layouts.take_recycled(spec.content.len(), false)
            };
            if Rc::get_mut(&mut fresh).is_none() {
                fresh = Rc::new(BrokenParagraph::default());
            }
            l = fresh;
            source = if is_culled {
                Source::Culled(cap)
            } else {
                Source::Pooled(promoted, cap, owned_s1)
            };
        }
        let target = Rc::get_mut(&mut l).expect("exclusive BrokenParagraph");
        if spec.redacted {
            target.redacted.set(true);
        }
        let eligible_for_rebreak = !fit
            && !pretty
            && !indented
            && !has_indented_blocks
            && spec.line_layouts.is_empty()
            && no_wrap.is_empty()
            && max_width.is_some_and(|w| w > 0.0);
        let same_commit_rebreak = if eligible_for_rebreak {
            self.try_rebreak_incremental_same_commit(
                g, shape_key, spec, scale, max_width, align, &shaped, target,
            )
        } else {
            None
        };
        if same_commit_rebreak.is_none() {
            line_break::break_new(
                &mut self.engine_scratch,
                target,
                shaped,
                spec.content,
                spec.blocks,
                spec.code_block,
                spec.text_indent,
                spec.hanging_indent,
                spec.line_layouts,
                indented,
                spec.style.size,
                scale,
                max_width,
                spec.wrap_anywhere,
                pretty,
                no_wrap,
                fit.then_some(-justify::BASE_EM * spec.style.size * scale),
                align,
            );
        } else {
            drop(shaped);
        }
        let new_id = crate::layout::id::stamp(&l);
        if let Some((slot_idx, top2)) = same_commit_rebreak {
            self.finish_same_commit_rebreak(slot_idx, key, new_id, top2);
        } else if let Some((old_key, Some(old_id))) = removed {
            self.rebind_moved_rebreak(old_key, old_id, key, new_id, eligible_for_rebreak);
        }
        let adv = super::cache::single_line_advance(&l, spec.content, plain_single);
        let entry = match source {
            Source::Intrinsic => Entry::new(l.clone(), g, spec.content.len(), shape_key)
                .with_single_line_adv(adv)
                .with_unconstrained(max_width.is_none()),
            Source::Culled(cap) => Entry::rebroken(
                l.clone(), g, spec.content.len(), shape_key, adv, max_width, 0, true, cap, false,
            ),
            Source::Moved(pass, promoted, stage2_floor, owned_s1, repeat_probe) => Entry::rebroken(
                l.clone(), g, spec.content.len(), shape_key, adv, max_width, pass, promoted, stage2_floor, repeat_probe,
            )
            .with_owned_stage1(stage2_floor, owned_s1),
            Source::Pooled(promoted, cap, owned_s1) => Entry::rebroken(
                l.clone(), g, spec.content.len(), shape_key, adv, max_width, 0, promoted, cap, max_width.is_none(),
            )
            .with_owned_stage1(cap, owned_s1),
        };
        self.layouts.insert(key, entry);
        self.layouts.prime_l1(key, g, &l);
        if max_width.is_some_and(|w| w > 0.0) || !matches!(source, Source::Pooled(..)) {
            self.shape_index.insert(shape_key, key);
        }
        Some(l)
    }
}

mod cold;
pub(crate) mod compose;
pub(crate) mod incremental;
pub(super) mod min_content;
pub(crate) use cold::printable_ascii_fully_covered_rune;
#[cfg(test)]
pub(crate) use cold::take_plain_ascii_fast_hits;
pub(crate) mod prepare;

#[cfg(test)]
#[path = "rebreak_tests.rs"]
mod rebreak_tests;