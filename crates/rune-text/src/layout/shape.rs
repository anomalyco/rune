//! Shaping and line-breaking a keyed rich text layout ([`TextSystem::layout_keyed`]).

use std::rc::Rc;

use parley::{
    Alignment, FontContext, FontFamily, FontFamilyName, FontStyle, FontWeight, Layout, LayoutContext,
    LineHeight, StyleProperty,
};

use crate::fonts::fallback::{self, Route};
use crate::fonts::{language, system_weight};
use crate::raster::synthetic_bold;
use crate::{
    Entry, HIDDEN_SIZE, INLINE_BOX, InlineAlign, InlineBoxRun, Ink, Keep, LineHeightMode, PILL_BARE, PILL_BOX, PillChip, SPAN_BOX, Span, SpanBoxRun, TextInput, TextSystem, Trak,
    font_trak, mono_tab_stops, shape_key,
};
use rune_core::tok::{Family, OpticalSize, TextStyle};

use super::shape_styles::{ShapeScratch, resolve_variations as variations};
use super::span_map::SpanMap;
use super::{hash, inline_fit, justify, line_break};

/// How strictly Japanese and Chinese lines break, one switch. `Strict` (JIS X 4051, UAX #14's
/// default) never starts a line with a small kana (ぁ ッ ャ), ー or 々. `Normal` is Chromium's
/// `line-break: auto`, which lets them start one. Native Japanese readers decide which reads
/// better; this is the one place to change.
const LINE_BREAK: parley::LineBreak = parley::LineBreak::Strict;

/// Invisible zero-width Unicode formatting controls (all 12 bidi controls plus sibling
/// standalone `Cf` default-ignorable controls that form their own grapheme cluster).
/// Excludes `Extend`/`ZWJ` controls such as U+200C (ZWNJ) and U+200D (ZWJ), which attach to
/// neighbouring clusters and must never split a shaping item.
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
fn zero_spacing_ranges_into(text: &str, ranges: &mut Vec<std::ops::Range<usize>>) {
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

impl TextSystem {
    /// `shape` is [`shape_key`] of the same text when the caller already has it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_keyed(&mut self, shape: Option<u64>, text: &str, spans: &[Span], blocks: &[crate::Block], text_indent: f32, pills: &[PillChip], span_boxes: &[SpanBoxRun], inline_boxes: &[InlineBoxRun], style: TextStyle, scale: f32, max_width: Option<f32>, align: Alignment, wrap_anywhere: bool, pretty: bool, keep: Keep, base: parley::BaseDirection) -> Rc<Layout<Ink>> {
        let input = TextInput { shape_key: shape, blocks, text_indent, pills, span_boxes, inline_boxes, wrap_anywhere, pretty, dir: super::rich::text_dir_of(base), ..TextInput::plain(text, spans, style) };
        self.layout_input(&input, scale, max_width, align, keep)
    }

    /// Shapes and breaks `spec` at `scale`, `max_width` and `align`, retaining the result per `keep`.
    pub(crate) fn layout_input(&mut self, spec: &TextInput<'_>, scale: f32, max_width: Option<f32>, align: Alignment, keep: Keep) -> Rc<Layout<Ink>> {
        self.layout_input_mode(spec, scale, max_width, align, keep, false, true, true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_input_mode(&mut self, spec: &TextInput<'_>, scale: f32, max_width: Option<f32>, align: Alignment, keep: Keep, no_wrap_analysis: bool, stamp_id: bool, allow_keyboard_route: bool) -> Rc<Layout<Ink>> {
        let byte_order = spec.is_byte_order();
        let (shape, text, spans, blocks, text_indent, hanging_indent, pills, span_boxes, inline_boxes, no_wrap_ranges, span_styles, element_features, style, wrap_anywhere, pretty, base) =
            (spec.shape_key, spec.content, spec.spans, spec.blocks, spec.text_indent, spec.hanging_indent, spec.pills, spec.span_boxes, spec.inline_boxes, spec.no_wrap_ranges, spec.span_styles, spec.element_features, spec.style, spec.wrap_anywhere, spec.pretty, spec.base());
        self.follow_language();
        self.follow_script_fonts();
        self.follow_lazy_pua_registration();
        let cache = keep == Keep::Cached;
        let shared = (keep == Keep::Secret).then(|| std::mem::replace(&mut *self.layout_cx, LayoutContext::new()));
        let has_indented_blocks = blocks.iter().any(|&b| b != crate::Block::Paragraph);
        // Total-fit text shapes its spaces narrower (`justify`), so it keys apart.
        let fit = spec.total_fit && align == Alignment::Justify && justify::eligible(text, blocks, style, base);
        // Pretty wrapping breaks only wrapped proportional text again.
        let pretty = pretty && max_width.is_some() && !matches!(style.family, Family::Mono | Family::SystemMono);
        let (shape_key, key) = if cache {
            let sk = shape.unwrap_or_else(|| {
                let k = shape_key(text, spans, style, scale, wrap_anywhere, pills);
                let k = hash::mix_span_boxes(k, span_boxes);
                let k = hash::mix_inline_boxes(k, inline_boxes);
                let k = hash::mix_no_wrap_ranges(k, no_wrap_ranges);
                let k = hash::mix_span_styles(k, span_styles);
                let k = hash::mix_element_features(k, element_features);
                let k = hash::mix_mono_tab_columns(k, spec.mono_tab_columns);
                let k = hash::mix_line_height_mode(k, spec.line_height_mode);
                hash::byte_ordered(hash::directed(k, base), byte_order)
            });
            let sk = if fit { sk ^ justify::KEY } else { sk };
            let k = hash::mix_line_layouts(hash::mix_code_block(hash::break_key(sk, max_width, align, has_indented_blocks.then_some(blocks), text_indent, hanging_indent), spec.code_block, has_indented_blocks.then_some(blocks)), spec.line_layouts) ^ if pretty { 0x7072_6574_7479_0001 } else { 0 };
            (sk, k)
        } else {
            (0, 0)
        };
        let g = self.generation;
        if cache && let Some(Entry { value: l, used, .. }) = self.layouts.get_mut(&key) {
            *used = g;
            // A width change re-breaks the newest layout, not one measured since at another.
            self.shapes.entry(shape_key).or_insert(key);
            return l.clone();
        }
        // Check the cached re-break fast path before allocating or borrowing scratch when the
        // input carries no pills, padded span boxes, or no-wrap ranges.
        let no_inline_extras = pills.is_empty() && span_boxes.is_empty() && no_wrap_ranges.is_empty();
        if cache && no_inline_extras {
            let plain_single = align == Alignment::Start && !fit && !pretty && !has_indented_blocks && inline_boxes.is_empty()
                && spec.line_layouts.is_empty() && hanging_indent == crate::HangingIndent::None && text_indent == 0.0;
            if let Some(l) = self.try_rebreak_cached(spec, scale, max_width, align, fit, pretty, has_indented_blocks, plain_single, &[], shape_key, key, g) {
                return l;
            }
        }
        // Take the reusable scratch box out of `self` for the shaping call; unwinds drop the owned
        // box cleanly without leaking or leaving partial state, and `Keep::Secret` uses a throwaway.
        let mut scratch = if keep == Keep::Secret { Box::default() } else { self.family_stacks.take_scratch() };
        let l = self.layout_with_scratch(
            spec,
            scale,
            max_width,
            align,
            keep,
            no_wrap_analysis,
            stamp_id,
            allow_keyboard_route,
            byte_order,
            base,
            has_indented_blocks,
            fit,
            pretty,
            cache,
            no_inline_extras,
            shape_key,
            key,
            g,
            &mut scratch,
        );
        if keep != Keep::Secret {
            self.family_stacks.put_scratch(scratch);
        }
        if let Some(shared) = shared { *self.layout_cx = shared; super::shaper_gauge::sync_shaper_gauge(); }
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
        indented: bool,
        plain_single: bool,
        no_wrap: &[(usize, usize)],
        shape_key: u64,
        key: u64,
        g: u32,
    ) -> Option<Rc<Layout<Ink>>> {
        let prev = self.shapes.get(&shape_key).copied()?;
        let entry = self.layouts.get_mut(&prev)?;
        if plain_single && entry.fits_single_line(max_width) {
            entry.used = g;
            if max_width.is_some() { entry.clear_unconstrained(); }
            return Some(entry.value.clone());
        }
        self.rebroken += 1;
        let _break_time = crate::profile::TextScope::enter();
        // One this commit hasn't used (or an unheld unconstrained probe moving to a definite
        // width) moves to the new width and re-breaks in place; otherwise shaped runs copy.
        let (moves, old_prepared, mut l) = (entry.can_rebreak_in_place(g, max_width), entry.prepared_pass(), entry.value.clone());
        if moves { self.layouts.remove(&prev); self.glyph_cache.forget(&l); }
        let layout = Rc::make_mut(&mut l);
        line_break::break_new(layout, spec.content, spec.blocks, spec.code_block, spec.text_indent, spec.hanging_indent, spec.line_layouts, indented, spec.style.size, scale, max_width, spec.wrap_anywhere, pretty, no_wrap, fit.then_some(-justify::BASE_EM * spec.style.size * scale));
        layout.align(align, justify::alignment(fit));
        // Re-broken, in place or as a copy: whatever it draws now is its own.
        self.layout_ids.build(&l);
        let adv = super::cache::single_line_advance(&l, spec.content, plain_single);
        self.layouts.insert(key, Entry::rebroken(l.clone(), g, spec.content.len(), shape_key, adv, max_width, if moves { old_prepared } else { 0 }));
        if moves || max_width.is_some() { self.shapes.insert(shape_key, key); }
        Some(l)
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_with_scratch(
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
        let (text, spans, blocks, text_indent, hanging_indent, pills, span_boxes, inline_boxes, no_wrap_ranges, span_styles, element_features, style, wrap_anywhere) =
            (spec.content, spec.spans, spec.blocks, spec.text_indent, spec.hanging_indent, spec.pills, spec.span_boxes, spec.inline_boxes, spec.no_wrap_ranges, spec.span_styles, spec.element_features, spec.style, spec.wrap_anywhere);
        scratch.populate_inline_extras(text, pills, span_boxes, no_wrap_ranges, style.size, scale);
        let indented = has_indented_blocks || !scratch.pills.is_empty() || !scratch.padded_boxes.is_empty();
        let plain_single = align == Alignment::Start && !fit && !pretty && !indented && inline_boxes.is_empty()
            && spec.line_layouts.is_empty() && scratch.no_wrap.is_empty() && hanging_indent == crate::HangingIndent::None && text_indent == 0.0;
        if cache && !no_inline_extras
            && let Some(l) = self.try_rebreak_cached(spec, scale, max_width, align, fit, pretty, indented, plain_single, &scratch.no_wrap, shape_key, key, g)
        {
            return l;
        }
        self.shaped += 1;
        rune_core::marks::add("text.shaped", 1);
        let _shape_ns = rune_core::marks::Timed::start("text.shape_ns", true);
        let _shape_time = crate::profile::TextScope::enter();
        self.ensure_lazy_pua_fonts(text);
        let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
        let flat_styles = super::span::flatten_span_styles(span_styles);
        let first_tab = text.as_bytes().iter().position(|&b| b == b'\t');
        let tabs = if spec.mono_tab_columns.get() <= 1 || first_tab.is_none() { Vec::new() } else if flat_styles.is_empty() { mono_tab_stops(text, spans, mono_style, spec.mono_tab_columns) } else { super::rich::mono_tab_stops_with_styles(text, spans, &flat_styles, mono_style, spec.mono_tab_columns) };
        let widen = if tabs.is_empty() { Vec::new() } else if flat_styles.is_empty() { self.mono_tab_widening(&tabs, spans, style, scale) } else { self.mono_tab_widening_with_styles(&tabs, spans, &flat_styles, style, scale) };
        // Parley has no tab stops and fonts draw a tab as a missing glyph (or nothing): shape it
        // as a space, one byte like the tab, so every byte range still holds. Monospace tabs
        // then widen to the next `mono_tab_columns`-column stop through word spacing.
        let spaced;
        let orig_text = text;
        let text = if let Some(first) = first_tab {
            spaced = zeroize::Zeroizing::new(super::rich::replace_tabs_with_spaces(text, first));
            spaced.as_str()
        } else {
            text
        };
        zero_spacing_ranges_into(text, &mut scratch.zero_spacing);
        let script_runs = crate::fonts::script_fonts::script_runs(text, &self.script_fallbacks);
        let has_mono_span = spans.iter().any(|s| s.mono);
        if self.needs_system_mono(style.family, has_mono_span) {
            self.system_mono();
        }
        if let Family::Named(list) = style.family {
            self.load_installed(list);
        }
        self.load_span_and_script_families(&flat_styles, &script_runs);
        fallback::routes_into(text, &mut scratch.routes);
        if !allow_keyboard_route || matches!(style.family, Family::Mono | Family::SystemMono | Family::Named(_)) {
            scratch.routes.retain(|(_, r)| *r != Route::Keyboard);
        } else if !flat_styles.is_empty() && scratch.routes.iter().any(|(_, r)| *r == Route::Keyboard) {
            scratch.named_excluded.clear();
            scratch.named_excluded.extend(flat_styles.iter().filter(|s| matches!(s.span_family(), Some(crate::SpanFamily::Named(_)))).map(crate::SpanStyle::range));
            fallback::strip_keyboard_routes(&mut scratch.routes, &scratch.named_excluded);
        }
        let (language, lang_overrides) = language::paragraph_languages(text, self.language);
        let mono_spans = if has_mono_span && (!text.is_ascii() || !flat_styles.is_empty()) {
            SpanMap::new(spans.iter().filter(|s| s.mono).map(|s| (s.start as usize..s.end as usize, ())))
        } else {
            SpanMap::empty()
        };
        self.load_fallbacks(text, style, spans, &mono_spans, &flat_styles, &scratch.routes, language);
        self.load_cjk_overrides(text, style, &lang_overrides);
        // `trak` tracking at the point size (see `trak.rs`), on top of `style.tracking`. An
        // explicit optical size `o` picks the entry instead, as Core Text tracks `o`-point text
        // scaled to the set size; spans scale the lookup with their size. Each style range gets
        // its predicted first font's spacing; runs in another font are checked after shaping.
        let resolved_features = self.feature_cache.resolve(style.features, element_features);
        let (features, ligated_features, tracked, stripped) = (
            resolved_features.features(),
            resolved_features.ligated(),
            resolved_features.tracked(),
            resolved_features.stripped(),
        );
        let optical = match style.optical_size {
            OpticalSize::Fixed(o) if o.is_finite() && o > 0.0 && style.size > 0.0 => Some(o),
            _ => None,
        };
        let trak_spacing = |trak: Option<Rc<Trak>>, size: f32| {
            let px = size * scale;
            // `o` itself at the style's size (a run's size comes back through device px).
            let points = optical.map_or(size, |o| if (size - style.size).abs() <= style.size * 1e-6 { o } else { o * size / style.size });
            trak.map_or(0.0, |t| t.spacing(px, points, tracked) / scale)
        };
        let base_trak = trak_spacing(self.primary_trak(style.family, style.weight, style.italic), style.size);
        let base_spacing = if style.size <= 0.0 { 0.0 } else { style.tracking + base_trak };
        let has_font_span = spans.iter().any(|s| s.mono || s.italic || s.weight.is_some() || s.size.is_some());
        scratch.span_spacing.clear();
        if has_font_span {
            scratch.span_spacing.extend(spans.iter().map(|s| {
                if !(s.start < s.end && (s.mono || s.italic || s.weight.is_some() || s.size.is_some())) { return None; }
                let sz = s.size.unwrap_or(style.size);
                if sz <= 0.0 {
                    return (base_spacing != 0.0 || base_trak != 0.0).then_some((0.0, 0.0));
                }
                let family = if s.mono { Family::Mono } else { style.family };
                let trak = trak_spacing(self.primary_trak(family, s.weight.unwrap_or(style.weight), s.italic || style.italic), sz);
                let sp = style.tracking + trak;
                (sp != base_spacing || trak != base_trak).then_some((sp, trak))
            }));
        }
        // Each style range's predicted first font at its weight, drawn at its named instance.
        let base_axes = self.primary_axes(style.family, style.weight, style.italic);
        // The strut inline code keeps inside (`inline_fit`).
        let strut = has_mono_span.then(|| self.primary_extents(style.family, style.weight, style.italic)).flatten();
        let has_text_center = inline_boxes.iter().any(|b| b.slot.alignment() == InlineAlign::TextCenter);
        let center_extents = if has_text_center {
            strut
                .or_else(|| self.primary_extents(style.family, style.weight, style.italic))
                .unwrap_or((0.95, 0.25))
        } else {
            (0.95, 0.25)
        };
        let scale_dim = |v: f32| {
            let p = v * scale;
            if p.is_finite() { p.clamp(0.0, 1e7) } else { 1e7 }
        };
        scratch.placed_boxes.clear();
        for (i, ib) in inline_boxes.iter().enumerate() {
            let at = ib.at as usize;
            if at > text.len() || !text.is_char_boundary(at) {
                continue;
            }
            let w_px = scale_dim(ib.slot.width());
            let h_px = scale_dim(ib.slot.height());
            let (vertical_align, baseline) = match ib.slot.alignment() {
                InlineAlign::Baseline => (parley::VerticalAlign::BASELINE, ib.slot.baseline_offset().map(scale_dim)),
                InlineAlign::TextCenter => {
                    let (asc, desc) = center_extents;
                    let font_px = style.size * scale;
                    (parley::VerticalAlign::BASELINE, Some(((h_px + (asc - desc) * font_px) * 0.5).round()))
                }
                InlineAlign::Middle => (parley::VerticalAlign::MIDDLE, None),
                InlineAlign::TextTop => (parley::VerticalAlign::TEXT_TOP, None),
                InlineAlign::TextBottom => (parley::VerticalAlign::TEXT_BOTTOM, None),
            };
            scratch.placed_boxes.push((i, at, w_px, h_px, vertical_align, baseline));
        }
        scratch.span_axes.clear();
        if spans.iter().any(|s| s.mono || s.italic || s.weight.is_some()) {
            scratch.span_axes.extend(spans.iter().map(|s| {
                (s.start < s.end && (s.mono || s.italic || s.weight.is_some())).then(|| {
                    let family = if s.mono { Family::Mono } else { style.family };
                    self.primary_axes(family, s.weight.unwrap_or(style.weight), s.italic || style.italic)
                })
            }));
        }
        let has_emoji_route = scratch.routes.iter().any(|(_, r)| *r == Route::Emoji);
        let preferred_emoji = if has_emoji_route { self.preferred_emoji_family_names() } else { Vec::new() };
        let selected_emoji_sans = if has_emoji_route { self.selected_color_family_names(style.family, false) } else { Vec::new() };
        let selected_emoji_mono = if has_emoji_route && has_mono_span { self.selected_color_family_names(style.family, true) } else { Vec::new() };
        let keyboard_families = if scratch.routes.iter().any(|(_, r)| *r == Route::Keyboard) { self.keyboard_family_names() } else { Vec::new() };
        // Code never takes ligatures (`->` stays two characters); later features override earlier.
        // Monospace spans inside prose (`!mono_style`) isolate from prose OpenType features while
        // whole-element monospace styles (`mono_style`) keep their own features.
        let has_resolved = !flat_styles.is_empty() || !script_runs.is_empty() || self.script_fallbacks.contains_key(b"Zmth");
        let unligated: std::borrow::Cow<'_, [parley::FontFeature]> = if mono_style && !features.is_empty() {
            std::borrow::Cow::Owned(features.iter().chain(&super::span::LIGATURES_OFF).copied().collect())
        } else {
            std::borrow::Cow::Borrowed(&super::span::LIGATURES_OFF[..])
        };
        if has_resolved {
            self.resolve_span_and_script_styles_into(
                text, spans, &flat_styles, &script_runs, style, features, &unligated, None, mono_style, &mono_spans,
                &mut scratch.resolved_styles, &mut scratch.mono_ranges, &mut scratch.cuts,
            );
        }
        let (sans_stack, mono_stack) = self.resolve_base_family_stacks(style.family, has_mono_span);
        let sans = sans_stack.as_slice();
        let mono = mono_stack.as_ref().map_or(&[][..], super::shape_styles::FamilyStack::as_slice);
        let math = self.math.as_deref().unwrap_or(&[]);
        let emoji = self.emoji.as_slice();
        // Routed clusters try their preferred font(s) first, then the run's own stack (mono spans
        // included). For `Route::Emoji`, any colour emoji family explicitly selected by the app
        // precedes the system emoji fallback so monochrome text fonts still cannot steal emoji.
        // Each of the six {math, emoji, keyboard} × {sans, mono} stacks is built at most once.
        for s in &mut scratch.stacks { s.clear(); }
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
                            scratch.resolved_styles
                                .math_script
                                .iter()
                                .cloned()
                                .chain(math.iter().map(|&name| FontFamilyName::Named(std::borrow::Cow::Borrowed(name))))
                                .chain(base.iter().cloned()),
                        );
                    }
                    scratch.routed.push((range.clone(), stack));
                }
                Route::Emoji => {
                    let selected = if mono_span { &selected_emoji_mono } else { &selected_emoji_sans };
                    if preferred_emoji.is_empty() && selected.is_empty() && emoji.is_empty() {
                        continue;
                    }
                    let stack = 2 + mono_span as usize;
                    if scratch.stacks[stack].is_empty() {
                        let base = if mono_span { mono } else { sans };
                        scratch.stacks[stack].extend(
                            preferred_emoji
                                .iter()
                                .map(|name| FontFamilyName::Named(std::borrow::Cow::Owned(name.clone())))
                                .chain(
                                    selected
                                        .iter()
                                        .filter(|name| !preferred_emoji.iter().any(|p| p == *name))
                                        .map(|name| FontFamilyName::Named(std::borrow::Cow::Owned(name.clone()))),
                                )
                                .chain(
                                    emoji
                                        .iter()
                                        .filter(|name| !preferred_emoji.iter().any(|p| p == **name))
                                        .map(|&name| FontFamilyName::Named(std::borrow::Cow::Borrowed(name))),
                                )
                                .chain(base.iter().cloned()),
                        );
                    }
                    scratch.routed.push((range.clone(), stack));
                }
                Route::Keyboard => {
                    if keyboard_families.is_empty() { continue; }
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
        let (pua_ranges, pua_families) = self.lazy_pua_families_for(text);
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
        let rel_ratio = if style.size > 0.0 { line_px / style.size } else { 1.25 };
        let span_range = |s: &Span| (s.start as usize).min(text.len())..(s.end as usize).min(text.len());
        let resized_ranges = super::shape_styles::resized_span_ranges(text, spans, &flat_styles);
        let given_map = SpanMap::new(spans.iter().zip(&scratch.span_spacing).filter_map(|(s, &v)| v.map(|v| (span_range(s), v))));
        let span_ls = super::shape_styles::SpanLetterSpacings::new(&scratch.resolved_styles.letter_spacings, |at| given_map.get(at).map_or(base_trak, |v| v.1));
        let break_lines = |layout: &mut Layout<Ink>| line_break::break_new(layout, orig_text, blocks, spec.code_block, text_indent, hanging_indent, spec.line_layouts, indented, style.size, scale, max_width, wrap_anywhere, pretty, &scratch.no_wrap, fit.then_some(-justify::BASE_EM * style.size * scale));
        // `exact` overrides the predicted spacing with each run's own, by byte range.
        type Spacings = [(std::ops::Range<usize>, f32)];
        let build_into = |layout: &mut Layout<Ink>, lcx: &mut LayoutContext<Ink>, fcx: &mut FontContext, exact: &Spacings, widen: &Spacings, weights: &Spacings, fits: &Spacings, font_scales: &Spacings, bold: &[(std::ops::Range<usize>, u32)], mono_quant: &super::mono_cells::MonoQuant| {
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
            for (range, lang) in &lang_overrides {
                b.push(StyleProperty::Locale(*lang), range.clone());
            }
            b.push_default(StyleProperty::FontSize(style.size));
            b.push_default(StyleProperty::FontWeight(FontWeight::new(style.weight)));
            if style.italic {
                b.push_default(StyleProperty::FontStyle(FontStyle::Italic));
            }
            // Parley turns optional ligatures off under letter spacing; Core Text's tracking
            // keeps them, so spacing that only corrects `trak` turns them back on.
            let corrected = base_spacing != 0.0 || scratch.span_spacing.iter().flatten().any(|&(v, _)| v != 0.0) || exact.iter().any(|&(_, v)| v != 0.0);
            if mono_style {
                b.push_default(StyleProperty::FontFeatures(unligated.as_ref().into()));
            } else if style.tracking == 0.0 && corrected {
                let feats: std::borrow::Cow<'_, [parley::FontFeature]> = match ligated_features {
                    Some(slice) => std::borrow::Cow::Borrowed(slice),
                    None => std::borrow::Cow::Owned(super::span::LIGATURES_ON.iter().chain(features.iter()).copied().collect()),
                };
                b.push_default(StyleProperty::FontFeatures(parley::FontFeatures::List(feats)));
            } else if stripped || !style.features.is_empty() {
                b.push_default(StyleProperty::FontFeatures(features.into()));
            }
            match variations(style, style.size, &base_axes) {
                (Some(one), _) => b.push_default(parley::FontVariations::List(std::borrow::Cow::Borrowed(&[one]))),
                (None, settings) if !settings.is_empty() => b.push_default(parley::FontVariations::List(std::borrow::Cow::Owned(settings))),
                _ => {}
            }
            super::shape_styles::push_default_line_height(&mut b, line_height_mode, line_px, text.len());
            b.push_default(StyleProperty::LineBreak(LINE_BREAK));
            if wrap_anywhere {
                b.push_default(StyleProperty::OverflowWrap(parley::OverflowWrap::Anywhere));
            }
            // Parley lags `TextWrapMode` by one atom when checking soft/emergency break
            // opportunities before the next atom: marking `start..last_grapheme_start` as
            // `NoWrap` suppresses every soft break strictly inside `start..end` while preserving
            // breaks before `start` and after `end` (and still honoring explicit `\n` breaks).
            for &(start, end) in &scratch.no_wrap {
                if let Some((last_rel, _)) = unicode_segmentation::UnicodeSegmentation::grapheme_indices(&text[start..end], true).next_back()
                    && last_rel > 0
                {
                    b.push(StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap), start..start + last_rel);
                }
            }
            if base_spacing != 0.0 {
                b.push_default(StyleProperty::LetterSpacing(base_spacing));
            }
            if fit {
                b.push_default(StyleProperty::WordSpacing(-justify::BASE_EM * style.size));
            }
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
                let brush = if layout_span <= super::mono_cells::INK_SPAN_MASK { layout_span } else { 0 };
                b.push(StyleProperty::Brush(Ink(brush)), r.clone());
                if s.mono {
                    b.push(FontFamily::from(mono), r.clone());
                    b.push(StyleProperty::FontFeatures(unligated.as_ref().into()), r.clone());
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
                let axes = scratch.span_axes.get(i).and_then(Option::as_ref).unwrap_or(&base_axes);
                if resized || *axes != base_axes {
                    match variations(style, s.size.unwrap_or(style.size), axes) {
                        (Some(one), _) => b.push(parley::FontVariations::List(std::borrow::Cow::Borrowed(&[one])), r.clone()),
                        (None, settings) => b.push(parley::FontVariations::List(std::borrow::Cow::Owned(settings)), r.clone()),
                    }
                }
                if let Some((v, _)) = scratch.span_spacing.get(i).copied().flatten() && v != base_spacing {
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
                    b.push(StyleProperty::FontFeatures(parley::FontFeatures::List(std::borrow::Cow::Owned(with_lig))), range.clone());
                } else {
                    b.push(StyleProperty::FontFeatures(feats.as_slice().into()), range.clone());
                }
            }
            super::shape_styles::push_span_line_height_modes(&mut b, text, &flat_styles, &resized_ranges, line_height_mode, line_px, rel_ratio);
            for (range, stack) in &scratch.resolved_styles.scripts {
                b.push(FontFamily::from(stack.as_slice()), range.clone());
            }
            for (range, w) in weights {
                b.push(StyleProperty::FontWeight(FontWeight::new(*w)), range.clone());
            }
            for (range, lh) in fits {
                b.push(LineHeight::Absolute(*lh), range.clone());
            }
            for (range, sz) in font_scales {
                b.push(StyleProperty::FontSize(*sz), range.clone());
            }
            for (range, offset, expand) in &scratch.resolved_styles.baselines {
                b.push(StyleProperty::VerticalAlign(parley::VerticalAlign::length(*offset)), range.clone());
                if !expand {
                    b.push(LineHeight::Absolute(0.0), range.clone());
                }
            }
            for (range, ink) in bold {
                b.push(StyleProperty::Brush(Ink(*ink)), range.clone());
            }
            for (range, stack) in &scratch.routed {
                b.push(FontFamily::from(scratch.stacks[*stack].as_slice()), range.clone());
            }
            for (range, stack) in &pua_routed {
                b.push(FontFamily::from(pua_stacks[*stack].as_slice()), range.clone());
            }
            for (range, v) in &span_ls.pushed { b.push(StyleProperty::LetterSpacing(*v), range.clone()); }
            for (range, v) in exact { b.push(StyleProperty::LetterSpacing(*v), range.clone()); }
            for (range, v) in widen { b.push(StyleProperty::WordSpacing(*v), range.clone()); }
            // Blink widens each glyph in synthetic bold by a pixel (`SyntheticBoldOffset`).
            let exact_map = if bold.is_empty() || exact.is_empty() { SpanMap::empty() } else { SpanMap::new(exact.iter().map(|(r, v)| (r.clone(), *v))) };
            for (range, _) in bold {
                let at = range.start;
                let v = exact_map.get(at).unwrap_or_else(|| span_ls.given_at(at, given_map.get(at).map_or(base_spacing, |v| v.0)));
                b.push(StyleProperty::LetterSpacing(v + synthetic_bold::ADVANCE), range.clone());
            }
            for (range, v) in &mono_quant.spacings { b.push(StyleProperty::LetterSpacing(*v), range.clone()); }
            for (range, ink) in &mono_quant.brushes { b.push(StyleProperty::Brush(Ink(*ink)), range.clone()); }
            // CSS Text 3 § 7.2 / 4 § 8.2: letter-spacing skips invisible zero-width format controls.
            if !scratch.zero_spacing.is_empty()
                && (base_spacing != 0.0 || scratch.span_spacing.iter().any(|v| v.is_some_and(|(s, _)| s != base_spacing)) || !span_ls.is_empty() || exact.iter().any(|&(_, v)| v != 0.0) || !bold.is_empty() || !mono_quant.spacings.is_empty())
            {
                for range in &scratch.zero_spacing { b.push(StyleProperty::LetterSpacing(0.0), range.clone()); }
            }
            // Boxes before and after a pill's label make room for its chip. The label may break
            // like any text; `break_lines_with_blocks` moves a split pill whole to the next line
            // and lets it wrap only when it is wider than a line, as a browser wraps a span.
            // A replaced label shapes so small it takes no room and draws nothing (`glyph_emit`
            // skips it), and its box before it stands as tall as its image.
            for p in &scratch.pills {
                if p.stands.is_some() {
                    b.push(StyleProperty::FontSize(HIDDEN_SIZE / scale), p.range.clone());
                    b.push(LineHeight::Absolute(0.0), p.range.clone());
                    b.push(StyleProperty::LetterSpacing(0.0), p.range.clone());
                    b.push(StyleProperty::WordSpacing(0.0), p.range.clone());
                }
                let bare_bit = if p.bare_icon { PILL_BARE } else { 0 };
                for (side, index, width) in [(0, p.range.start, p.lead), (1, p.range.end, p.trail)] {
                    let (height, baseline) = p.stands.filter(|_| side == 0).map_or((0.0, None), |(h, a)| (h, Some(a)));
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
            crate::fonts::web_fallback::build_layout_into(b, layout, text, byte_order, no_wrap_analysis, sans, mono, mono_style, spans, &scratch.resolved_styles.families);
            break_lines(layout);
        };
        // Reuse one `Layout<Ink>` across the initial pass and up-to-3 retry passes so Parley's
        // internal glyph, cluster, run, line, and style buffers grow in place instead of being
        // discarded and reallocated on every correction pass.
        if keep != Keep::Secret && text.len() > super::cache::LAYOUT_CX_RESET_TEXT_BYTES {
            self.layout_cx_scratch.step(super::cache::LayoutCxScratchEvent::OversizedShape);
        }
        let mut layout = Layout::default();
        let no_quant = super::mono_cells::MonoQuant::EMPTY;
        build_into(&mut layout, &mut self.layout_cx, &mut self.font_cx, &[], &widen, &[], &[], &[], &[], &no_quant);
        // On Windows, system faces as DirectWrite picks them for each run's weight, as Chromium.
        let system = cfg!(target_os = "windows") && !self.font_files.is_empty();
        let weight_map = if system {
            SpanMap::new(spans.iter().filter_map(|s| s.weight.map(|w| (span_range(s), w))))
        } else {
            SpanMap::empty()
        };
        let wanted = |at: usize| weight_map.get(at).unwrap_or(style.weight);
        let font_scales = crate::fonts::optical_scale::corrections(&layout, scale, |at, family_key| {
            self.is_explicit_family_at(at, family_key, style.family, &flat_styles, &mono_spans, &script_runs)
        });
        let weights = if system {
            system_weight::corrections(&mut self.system_faces, &mut self.font_cx, &self.font_files, &layout, wanted)
        } else {
            Vec::new()
        };
        if !weights.is_empty() || !font_scales.is_empty() {
            build_into(&mut layout, &mut self.layout_cx, &mut self.font_cx, &[], &widen, &weights, &[], &font_scales, &[], &no_quant);
        }
        // Inline code keeps inside the line box its text sets, as a browser's does.
        let mut fits = if line_height_mode == LineHeightMode::Relative {
            strut.map_or_else(Vec::new, |strut| inline_fit::mono_fits(&layout, text, spans, style, scale, strut))
        } else {
            Vec::new()
        };
        fits.retain(|(r, _)| !flat_styles.iter().any(|s| s.span_line_height_mode().is_some_and(|m| m != LineHeightMode::Relative) && (s.start() as usize) < r.end && r.start < (s.end() as usize)));
        // Bold asked of a system face with no bold draws synthetic bold, as Chromium's does.
        let bolds = system && (style.weight >= 600.0 || spans.iter().any(|s| s.weight.is_some_and(|w| w >= 600.0)));
        let bold = if bolds {
            synthetic_bold::inks(&system_weight::synthetic_bold(&mut self.system_faces, &mut self.font_cx, &self.font_files, &layout, wanted), spans)
        } else {
            Vec::new()
        };
        if !fits.is_empty() || !bold.is_empty() {
            build_into(&mut layout, &mut self.layout_cx, &mut self.font_cx, &[], &widen, &weights, &fits, &font_scales, &bold, &no_quant);
        }
        // The spacing each run got, against the spacing its own font needs.
        let mut exact = span_ls.exact_spacings(
            &layout,
            &scratch.zero_spacing,
            style.tracking,
            scale,
            |at| given_map.get(at).map_or(base_spacing, |v| v.0),
            |font, sz| trak_spacing(font_trak(&mut self.traks, &font.data, font.index), sz),
        );
        super::symbol_spacing::merge_symbol_spacing(&layout, text, scale, &mut exact, |at| {
            span_ls.given_at(at, given_map.get(at).map_or(base_spacing, |v| v.0))
        });
        if !exact.is_empty() {
            build_into(&mut layout, &mut self.layout_cx, &mut self.font_cx, &exact, &widen, &weights, &fits, &font_scales, &bold, &no_quant);
        }
        let has_mono_range = mono_style || has_mono_span || flat_styles.iter().any(|s| s.span_family().is_some_and(crate::SpanFamily::is_mono));
        if has_mono_range && !text.is_ascii() {
            let mono_quant = self.mono_cell_quantization(&layout, text, spans, &flat_styles, style, scale, mono_style, &mono_spans, base_spacing, &given_map, &span_ls, &exact, &bold);
            if !mono_quant.is_empty() {
                build_into(&mut layout, &mut self.layout_cx, &mut self.font_cx, &exact, &widen, &weights, &fits, &font_scales, &bold, &mono_quant);
            }
        }
        layout.align(align, justify::alignment(fit));
        if !self.has_unresolved_fallback && super::shape_styles::layout_has_notdef(&layout) {
            self.has_unresolved_fallback = true;
        }
        let l = Rc::new(layout);
        if stamp_id {
            self.layout_ids.build(&l);
        } else {
            // Clear any stale stamp left at a reused heap address by a previously freed layout.
            self.layout_ids.forget(&l);
        }
        if cache {
            let adv = super::cache::single_line_advance(&l, text, plain_single);
            self.layouts.insert(key, Entry::new(l.clone(), g, text.len(), shape_key).with_single_line_adv(adv).with_unconstrained(max_width.is_none()));
            self.shapes.insert(shape_key, key);
        }
        l
    }
}
