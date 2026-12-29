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
use super::{hash, inline_fit, justify, line_break, line_metrics};

/// How strictly Japanese and Chinese lines break, one switch (`Strict` matches JIS X 4051).
const LINE_BREAK_CONFIG: LineBreakConfig = LineBreakConfig {
    strictness: LineBreakStrictness::Strict,
    word_break: crate::engine::WordBreakMode::Normal,
    is_cj: false,
};

#[inline]
const fn line_break_config(word_break: crate::WordBreak) -> LineBreakConfig {
    match word_break {
        crate::WordBreak::Normal => LINE_BREAK_CONFIG,
        crate::WordBreak::KeepHangul => LineBreakConfig {
            strictness: LineBreakStrictness::Strict,
            word_break: crate::engine::WordBreakMode::KeepHangul,
            is_cj: false,
        },
    }
}

/// Cache key discriminator mixed in when `text-wrap: pretty` is active.
const PRETTY_KEY_MASK: u64 = 0x7072_6574_7479_0001;
/// Cache key discriminator mixed in when `text-wrap: balance` is active.
const BALANCE_KEY_MASK: u64 = 0x6261_6c61_6e63_0001;

/// Indices of the sans and mono `Route::Emoji` stacks in [`ShapeScratch::stacks`].
const ROUTE_EMOJI_SANS_STACK: usize = 2;
const ROUTE_EMOJI_MONO_STACK: usize = ROUTE_EMOJI_SANS_STACK + 1;
/// Index of the sans `Route::TextEmoji` stack in [`ShapeScratch::stacks`] (mono is `+ 1`).
const ROUTE_TEXT_EMOJI_SANS_STACK: usize = 6;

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
///
/// When `is_ascii_or_ext_punct` is `true`, only the three 3-byte `PUNCT_CHARS` controls
/// (`U+200B`, `U+2066`, `U+2069`) can match, so scan bytes directly without `char_indices()`.
fn zero_spacing_ranges_into(
    text: &str,
    is_ascii_or_ext_punct: bool,
    ranges: &mut Vec<Range<usize>>,
) {
    ranges.clear();
    if is_ascii_or_ext_punct {
        let bytes = text.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        while i < len {
            if bytes[i] == 0xE2 && i + 2 < len {
                if matches!((bytes[i + 1], bytes[i + 2]), (0x80, 0x8B) | (0x81, 0xA6 | 0xA9)) {
                    let end = i + 3;
                    match ranges.last_mut() {
                        Some(last) if last.end == i => last.end = end,
                        _ => ranges.push(i..end),
                    }
                    i = end;
                } else {
                    i += 3;
                }
            } else {
                i += 1;
            }
        }
        return;
    }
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
#[inline(never)]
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
    extra_emoji_routed: &[(Range<usize>, usize)],
    pua_routed: &[(Range<usize>, usize)],
    style: TextStyle,
    sans: &[FontFamilyName<'static>],
    mono: &[FontFamilyName<'static>],
    cuts: &mut Vec<usize>,
    pre_bold_ranges: &mut Vec<Range<usize>>,
) -> Vec<(Range<usize>, f32)> {
    pre_bold_ranges.clear();
    if text.is_empty() || sys_ids.is_empty() {
        return Vec::new();
    }
    let mut pre_weights: Vec<(Range<usize>, f32)> = Vec::new();
    let simple = spans
        .iter()
        .all(|s| !(s.start < s.end && (s.mono || s.italic || s.weight.is_some())))
        && resolved_families.is_empty()
        && resolved_scripts.is_empty()
        && routed.is_empty()
        && extra_emoji_routed.is_empty()
        && pua_routed.is_empty();
    if simple {
        let (w_ov, needs_bold) = predict_stack_dw_face(fonts, sys_ids, sans, style.weight, style.italic);
        if let Some(w) = w_ov { pre_weights.push((0..text.len(), w)); }
        if needs_bold { pre_bold_ranges.push(0..text.len()); }
    } else {
        let len = text.len();
        let routed_map = SpanMap::new(
            routed
                .iter()
                .chain(extra_emoji_routed.iter())
                .chain(pua_routed.iter())
                .map(|(r, _)| (r.start.min(len)..r.end.min(len), ())),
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
        for (r, _) in routed.iter().chain(extra_emoji_routed.iter()).chain(pua_routed.iter()) {
            cuts.push(r.start.min(len));
            cuts.push(r.end.min(len));
        }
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
    pre_weights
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
            && !spec.wrap_trailing_spaces
            && align == Alignment::Justify
            && justify::eligible(spec.content, spec.blocks, spec.style, spec.base());
        let pretty = spec.pretty
            && spec.word_break == crate::WordBreak::Normal
            && !spec.wrap_trailing_spaces
            && max_width.is_some()
            && !matches!(spec.style.family, Family::Mono | Family::SystemMono);
        (has_indented_blocks, fit, pretty)
    }

    #[inline]
    pub(super) fn balance_active(spec: &TextInput<'_>, max_width: Option<f32>, align: Alignment) -> bool {
        spec.balance && !spec.pretty && align != Alignment::Justify && max_width.is_some_and(|w| w.is_finite() && w > 0.0)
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
            let k = hash::mix_word_break(k, spec.word_break);
            let k = hash::mix_wrap_trailing_spaces(k, spec.wrap_trailing_spaces);
            let k = hash::mix_text_box_trim(k, spec.text_box_trim, spec.text_box_edge);
            let k = hash::mix_font_extras(k, spec.word_spacing, spec.font_width, spec.font_synthesis);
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
        ) ^ if pretty { PRETTY_KEY_MASK } else { 0 }
            ^ if Self::balance_active(spec, max_width, align) { BALANCE_KEY_MASK } else { 0 };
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

    #[inline(never)]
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
        let balance = Self::balance_active(spec, max_width, align);
        let mut removed = None;
        let (shaped, mut l, source) = if let Some(&prev) = self.shape_index.get(&shape_key)
            && let Some((entry, intervals)) = self.layouts.get_mut_with_intervals(&prev)
        {
            if spec.redacted {
                entry.value.redacted.set(true);
            }
            if plain_single
                && (entry.fits_single_line(max_width)
                    || (!pretty
                        && !balance
                        && entry.value.alignment == Alignment::Start
                        && max_width.is_some_and(|mw| {
                            mw.is_finite()
                                && mw > 0.0
                                && intervals.is_some_and(|iv| iv.contains(prev, mw))
                        })))
            {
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
                        prev == min_key || prev == (min_key ^ PRETTY_KEY_MASK) || prev == (min_key ^ BALANCE_KEY_MASK)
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
        // `split_moved_stage1` checked `old.cost >= l_base + s_cost` against pre-drop `l_base`;
        // in-place re-break drops `Box<InlineGlyphStorage>` via `invalidate_inline_glyphs`, so
        // exclude its bytes from `stage2_floor` to prevent a `+k * I` ratchet across resize+paint.
        if let Source::Moved(_, _, stage2_floor, _, _) = &mut source {
            *stage2_floor = stage2_floor.saturating_sub(target.inline_glyphs_heap_bytes());
        }
        let eligible_for_rebreak = !fit
            && !pretty
            && !balance
            && spec.text_box_trim == crate::TextBoxTrim::None
            && !indented
            && !has_indented_blocks
            && spec.line_layouts.is_empty()
            && no_wrap.is_empty()
            && max_width.is_some_and(|w| w > 0.0);
        let same_commit_rebreak = if eligible_for_rebreak {
            self.try_rebreak_incremental_same_commit(
                g, shape_key, spec, scale, max_width, align, &shaped, target,
            )
            .map(|r| (false, r))
            .or_else(|| {
                self.try_rebreak_append_same_commit(
                    g, shape_key, spec, scale, max_width, align, &shaped, target,
                )
                .map(|r| (true, r))
            })
        } else {
            None
        };
        if same_commit_rebreak.is_none() {
            line_break::break_new_with_trailing(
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
                spec.wrap_trailing_spaces,
                pretty,
                no_wrap,
                fit.then_some(-justify::BASE_EM * spec.style.size * scale),
                align,
            );
            if balance && let Some(width) = max_width {
                line_break::apply_balance(&mut self.engine_scratch, target, spec, scale, width, indented, align);
            }
            if spec.text_box_trim != crate::TextBoxTrim::None {
                line_metrics::apply_text_box_trim(target, spec.text_box_trim, spec.text_box_edge, spec.style.size * scale);
            }
        } else {
            drop(shaped);
        }
        let new_id = crate::layout::id::stamp(&l);
        if let Some((is_append, (slot_idx, top2))) = same_commit_rebreak {
            if is_append {
                self.finish_append_same_commit_rebreak(slot_idx, key, new_id, top2);
            } else {
                self.finish_same_commit_rebreak(slot_idx, key, new_id, top2);
            }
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
        if plain_single && !pretty && !balance && !spec.wrap_trailing_spaces && max_width.is_some_and(|w| w.is_finite() && w > 0.0) {
            self.layouts.record_break_interval(key, &l, spec.content, spec.wrap_anywhere);
        }
        self.layouts.prime_l1(key, g, &l);
        if max_width.is_some_and(|w| w > 0.0) || !matches!(source, Source::Pooled(..)) {
            self.shape_index.insert(shape_key, key);
        }
        Some(l)
    }
}

pub(crate) mod append;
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
