//! Line breaking with paragraph indents, line caps and pills kept with their labels.

use crate::*;

mod pills;

#[cfg(test)]
thread_local! { static LINE_BREAK_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
#[inline]
fn count_line_break_pass() { LINE_BREAK_PASSES.with(|c| c.set(c.get() + 1)); }
#[cfg(not(test))]
#[inline]
fn count_line_break_pass() {}
#[cfg(test)]
pub(crate) fn take_line_break_passes() -> usize { LINE_BREAK_PASSES.with(|c| c.replace(0)) }

/// Per-line breaking constraint applied by [`BreakParams::break_capped`].
#[derive(Clone, Copy, PartialEq)]
pub(super) enum LineCap {
    /// Available content advance in device pixels (narrowed to push a split pill onto the next
    /// line, or widened to keep an unbreakable pill or trailing box on this line).
    Width(f32),
    /// Exact Parley item/character count for [`parley::BreakLines::break_next_with_length`], used
    /// when `overflow-wrap` breaks inside a word after an inline box that starts the line (where
    /// Parley's soft break opportunity after the inline box would otherwise win over emergency
    /// breaks and strand the inline box alone on a zero-height line).
    Chars(u32),
}

/// Line start anchor: `(byte_offset, Some(first_box_id))` when the line begins with an in-flow
/// [`InlineBox`](parley::InlineBox) (`box_start <= text_start`), or `(text_start, None)` when text
/// precedes any inline box on the line.
pub(super) type Anchor = (usize, Option<u64>);

#[derive(Clone, Copy, PartialEq)]
pub(super) struct ActiveCap {
    pub(super) cap: LineCap,
    /// `Some(anchor)` for a pill/span-box cap; `None` for an initial `pretty` cap.
    pub(super) anchor: Option<Anchor>,
}

/// O(1) per-line cap map (`(para_idx, line_in_para) -> ActiveCap`) backed by anchored
/// `(para_idx, Anchor)` caps so shifted downstream lines never inherit stale caps and
/// inline-box-only lines never collide with following text at the same byte offset.
#[derive(Default)]
pub(super) struct CapsMap {
    pub(super) base: FxHashMap<(usize, usize), LineCap>,
    pub(super) active: FxHashMap<(usize, usize), ActiveCap>,
    pub(super) by_anchor: FxHashMap<(usize, Anchor), LineCap>,
    tried: FxHashSet<((usize, Anchor), u8, u32)>,
    /// Total-fit lines' content widths to justify to (see [`super::justify`]).
    set: FxHashMap<(usize, usize), f32>,
}

impl CapsMap {
    fn cap_bits(cap: LineCap) -> (u8, u32) {
        match cap {
            LineCap::Width(w) => (0, if w == 0.0 { 0.0f32.to_bits() } else { w.to_bits() }),
            LineCap::Chars(n) => (1, n),
        }
    }

    fn from_pretty(pretty: Vec<((usize, usize), f32)>) -> Self {
        let mut map = Self::default();
        for (k, w) in pretty {
            let cap = LineCap::Width(w);
            map.base.insert(k, cap);
            map.active.insert(k, ActiveCap { cap, anchor: None });
        }
        map
    }

    fn from_fit(plan: FxHashMap<(usize, usize), super::justify::FitLine>) -> Self {
        let mut map = Self::from_pretty(plan.iter().map(|(&k, l)| (k, l.cap)).collect());
        map.set = plan.into_iter().map(|(k, l)| (k, l.width)).collect();
        map
    }

    #[inline]
    fn is_empty(&self) -> bool { self.active.is_empty() }

    #[inline]
    pub(super) fn get(&self, key: (usize, usize)) -> Option<LineCap> { self.active.get(&key).map(|a| a.cap) }

    #[inline]
    pub(super) fn contains_anchored(&self, para: usize, anchor: Anchor, cap: LineCap) -> bool {
        let (tag, bits) = Self::cap_bits(cap);
        self.tried.contains(&((para, anchor), tag, bits))
    }

    pub(super) fn insert_anchored(&mut self, key: (usize, usize), anchor: Anchor, cap: LineCap) -> bool {
        let (tag, bits) = Self::cap_bits(cap);
        if !self.tried.insert(((key.0, anchor), tag, bits)) { return false; }
        self.by_anchor.insert((key.0, anchor), cap);
        self.active.insert(key, ActiveCap { cap, anchor: Some(anchor) });
        true
    }
}

/// Inline-box id -> `(byte_index, ordinal)` lookup built once per multi-pass break.
pub(super) type BoxMetaMap = FxHashMap<u64, (usize, usize)>;

use super::indent::{ResolvedHanging, resolve_hanging, resolve_line_box, trim_line_layouts};
pub(crate) use super::indent::indent_px;

/// Configures Parley's native `set_text_indent` for `first_indent` and `hanging`, returning
/// whether `hanging` is handled natively by Parley (`true`) or needs per-line capping (`false`).
fn apply_parley_indent(layout: &mut Layout<Ink>, first_indent: f32, hanging: &ResolvedHanging) -> bool {
    if first_indent == 0.0 && let Some(h) = hanging.uniform() {
        layout.set_text_indent(h, parley::IndentOptions { each_line: true, hanging: true });
        true
    } else {
        layout.set_text_indent(first_indent, parley::IndentOptions::default());
        false
    }
}

/// Resolved per-paragraph breaking context shared across [`rebreak_at_y_with_gaps`],
/// [`break_new`], multi-pass pill fixup, and capped line-breaking passes.
struct BreakParams<'a> {
    blocks: &'a [crate::Block],
    code_block: crate::CodeBlockLayout,
    first_indent: f32,
    hanging: ResolvedHanging,
    parley_hanging: bool,
    line_layouts: &'a [LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
}

impl<'a> BreakParams<'a> {
    #[allow(clippy::too_many_arguments)]
    fn resolve(
        layout: &mut Layout<Ink>,
        text: &str,
        blocks: &'a [crate::Block],
        code_block: crate::CodeBlockLayout,
        text_indent: f32,
        hanging_indent: HangingIndent,
        line_layouts: &'a [LineLayout],
        font_size: f32,
        scale: f32,
        max_width: Option<f32>,
    ) -> Self {
        let line_layouts = trim_line_layouts(line_layouts);
        let first_indent = indent_px(text_indent, scale);
        let hanging = resolve_hanging(layout, text, blocks, code_block, first_indent, hanging_indent, line_layouts, font_size, scale, max_width);
        let parley_hanging = apply_parley_indent(layout, first_indent, &hanging);
        Self { blocks, code_block, first_indent, hanging, parley_hanging, line_layouts, font_size, scale, max_width }
    }

    fn has_manual_hanging(&self) -> bool { !self.hanging.is_none() && !self.parley_hanging }

    /// Breaks `layout` into lines, each paragraph indented by its block. A pill's chip that would
    /// end a line apart from its label, or run past the line's end, moves to the next line. `caps`
    /// start as the room given lines (pretty wrapping's); a pill's adjustments come after them.
    fn break_with_blocks(&self, layout: &mut Layout<Ink>, wrap_anywhere: bool, mut caps: CapsMap, y_frac: f64, line_gaps: &[(usize, f64)]) {
        let pills = layout.inline_boxes().filter(|b| b.id & PILL_BOX != 0).count() / 2;
        let span_boxes = layout.inline_boxes().filter(|b| b.id & SPAN_BOX != 0).count();
        let mut box_meta = BoxMetaMap::default();
        if self.max_width.is_some() && (pills > 0 || span_boxes > 0) {
            for (ord, b) in layout.inline_boxes().enumerate() { box_meta.entry(b.id).or_insert((b.index, ord)); }
        }
        // `(para_idx, line_in_para)` and the cap it gets instead: narrowed to break before a chip,
        // widened to keep an unbreakable chip with its label, or char-capped when `overflow-wrap`
        // breaks inside a long label after a leading box. Each pass collects caps across all
        // non-adjacent misplaced lines in every paragraph at once.
        let mut lines_meta = Vec::new();
        for _ in 0..=4 * (pills + span_boxes) {
            count_line_break_pass();
            self.break_capped(layout, &caps, &mut lines_meta, y_frac, line_gaps);
            if self.max_width.is_none() || (pills == 0 && span_boxes == 0)
                || !pills::collect_misplaced_pills(layout, &box_meta, &lines_meta, wrap_anywhere, &mut caps)
            {
                return;
            }
        }
    }

    /// Runs one capped line-breaking pass, filling `out` with `((para_idx, line_in_para), uncapped_content_room)`.
    fn break_capped(&self, layout: &mut Layout<Ink>, caps: &CapsMap, out: &mut Vec<((usize, usize), f32)>, y_frac: f64, line_gaps: &[(usize, f64)]) {
        out.clear();
        let is_rtl = layout.is_rtl();
        let layout_max = self.max_width.unwrap_or(f32::MAX);
        let mut breaker = layout.break_lines();
        if y_frac != 0.0 { breaker.state_mut().set_line_y(y_frac); }
        breaker.state_mut().set_layout_max_advance(layout_max);
        let (mut para_idx, mut line_in_para, mut vis_line, mut gap_cursor) = (0usize, 0usize, 0usize, 0usize);
        while !breaker.is_done() {
            let blk = self.blocks.get(para_idx).copied().unwrap_or(crate::Block::Paragraph);
            let digits = if blk == crate::Block::Code && self.code_block.line_numbers {
                if self.code_block.digits_override > 0 { self.code_block.digits_override } else { crate::code_run_digits(self.blocks, para_idx) }
            } else { 0 };
            let [indent, right_pad] = blk.pad_px_with(self.font_size, self.scale, self.code_block, digits);
            let key = (para_idx, line_in_para);
            let (parley_indent, extra_hang) = if self.parley_hanging {
                (if line_in_para > 0 { self.hanging.for_para(para_idx) } else { 0.0 }, 0.0)
            } else {
                (if key == (0, 0) { self.first_indent } else { 0.0 }, if line_in_para > 0 { self.hanging.for_para(para_idx) } else { 0.0 })
            };
            let (line_x, line_max, line_nowrap) = resolve_line_box(self.line_layouts, para_idx, line_in_para, indent, right_pad, extra_hang, is_rtl, self.scale, self.max_width, layout_max);
            let content_room = if line_nowrap { f32::MAX } else { self.max_width.map_or(f32::MAX, |_| (line_max - parley_indent).max(1.0)) };
            out.push((key, content_room));
            let cap = if line_nowrap { None } else { caps.get(key) };
            match cap {
                Some(LineCap::Chars(n)) => {
                    breaker.state_mut().set_line_x(line_x);
                    breaker.state_mut().set_layout_max_advance(layout_max.max(line_max));
                    breaker.state_mut().set_line_max_advance(line_max);
                    match breaker.break_next_with_length(n) {
                        Some(()) => {
                            if self.max_width.is_some() { breaker.set_prior_line_width(line_max); }
                            advance_line_gap(&mut breaker, line_gaps, &mut gap_cursor, vis_line);
                            vis_line += 1;
                            line_in_para += 1;
                        }
                        None => break,
                    }
                }
                _ => {
                    // Width caps express content advance; Parley subtracts `parley_indent` from `line_max_advance`.
                    let capped = if line_nowrap {
                        f32::MAX
                    } else if let Some(LineCap::Width(c)) = cap {
                        c + parley_indent
                    } else {
                        line_max
                    };
                    breaker.state_mut().set_line_x(line_x);
                    // Parley wants no line wider than the layout: a widened line widens it while it breaks.
                    breaker.state_mut().set_layout_max_advance(layout_max.max(capped));
                    breaker.state_mut().set_line_max_advance(capped);
                    match breaker.break_next() {
                        Some(parley::YieldData::LineBreak(data)) => {
                            // Keep the line's alignment box at `line_max` when a cap or per-line `nowrap`
                            // changed the break width (avoids `f32::MAX` alignment boxes in RTL/Center/End).
                            if let Some(&set) = (!line_nowrap).then(|| caps.set.get(&key)).flatten() {
                                breaker.set_prior_line_width(parley_indent + set);
                            } else if (line_nowrap || cap.is_some()) && self.max_width.is_some() {
                                breaker.set_prior_line_width(line_max);
                            }
                            advance_line_gap(&mut breaker, line_gaps, &mut gap_cursor, vis_line);
                            vis_line += 1;
                            if data.reason == parley::BreakReason::Explicit {
                                para_idx += 1;
                                line_in_para = 0;
                            } else {
                                line_in_para += 1;
                            }
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
            }
        }
        breaker.state_mut().set_layout_max_advance(layout_max);
    }
}

/// Breaks a shaped `layout` at `max_width` again and aligns its lines, as
/// [`TextSystem::layout_keyed`] breaks the layouts it shapes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebreak(layout: &mut Layout<Ink>, text: &str, blocks: &[crate::Block], code_block: crate::CodeBlockLayout, text_indent: f32, hanging_indent: HangingIndent, line_layouts: &[LineLayout], font_size: f32, scale: f32, max_width: Option<f32>, wrap_anywhere: bool, align: Alignment) {
    rebreak_at_y(layout, text, blocks, code_block, text_indent, hanging_indent, line_layouts, font_size, scale, max_width, wrap_anywhere, align, 0.0);
}

/// [`rebreak`] starting at fractional vertical pixel phase `y_frac` (`y - y.floor()`), so a
/// wrapped paragraph in a [`ParagraphLayout`](super::ParagraphLayout) quantizes each sub-line's
/// `y` identically to [`Layout`](parley::Layout)'s accumulated `line_y`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebreak_at_y(layout: &mut Layout<Ink>, text: &str, blocks: &[crate::Block], code_block: crate::CodeBlockLayout, text_indent: f32, hanging_indent: HangingIndent, line_layouts: &[LineLayout], font_size: f32, scale: f32, max_width: Option<f32>, wrap_anywhere: bool, align: Alignment, y_frac: f64) {
    rebreak_at_y_with_gaps(layout, text, blocks, code_block, text_indent, hanging_indent, line_layouts, font_size, scale, max_width, wrap_anywhere, align, y_frac, &[]);
}

/// [`rebreak_at_y`] with extra vertical gaps (sorted `(visual_line_index, gap_px)`) inserted
/// immediately below the specified visual lines for `El::line_widget` block widgets.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebreak_at_y_with_gaps(layout: &mut Layout<Ink>, text: &str, blocks: &[crate::Block], code_block: crate::CodeBlockLayout, text_indent: f32, hanging_indent: HangingIndent, line_layouts: &[LineLayout], font_size: f32, scale: f32, max_width: Option<f32>, wrap_anywhere: bool, align: Alignment, y_frac: f64, line_gaps: &[(usize, f64)]) {
    let params = BreakParams::resolve(layout, text, blocks, code_block, text_indent, hanging_indent, line_layouts, font_size, scale, max_width);
    let need_capped = !params.line_layouts.is_empty()
        || blocks.iter().any(|&b| b != crate::Block::Paragraph)
        || layout.inline_boxes().next().is_some()
        || params.has_manual_hanging();
    if need_capped {
        params.break_with_blocks(layout, wrap_anywhere, CapsMap::default(), y_frac, line_gaps);
    } else if y_frac == 0.0 && line_gaps.is_empty() {
        layout.break_all_lines(max_width);
    } else if line_gaps.is_empty() {
        let mut breaker = layout.break_lines();
        breaker.state_mut().set_line_y(y_frac);
        breaker.break_remaining(max_width.unwrap_or(f32::MAX));
    } else {
        let mut breaker = layout.break_lines();
        if y_frac != 0.0 { breaker.state_mut().set_line_y(y_frac); }
        let max_adv = max_width.unwrap_or(f32::MAX);
        breaker.state_mut().set_layout_max_advance(max_adv);
        let (mut vis_line, mut gap_cursor) = (0usize, 0usize);
        while !breaker.is_done() {
            breaker.state_mut().set_line_max_advance(max_adv);
            match breaker.break_next() {
                Some(parley::YieldData::LineBreak(_)) => {
                    advance_line_gap(&mut breaker, line_gaps, &mut gap_cursor, vis_line);
                    vis_line += 1;
                }
                Some(_) => {}
                None => break,
            }
        }
        breaker.finish();
    }
    layout.align(align, parley::AlignmentOptions::default());
}

#[inline]
fn advance_line_gap(breaker: &mut parley::BreakLines<'_, Ink>, line_gaps: &[(usize, f64)], cursor: &mut usize, vis_line: usize) {
    while *cursor < line_gaps.len() && line_gaps[*cursor].0 < vis_line { *cursor += 1; }
    if let Some(&(_, gap)) = line_gaps.get(*cursor).filter(|&&(li, _)| li == vis_line) {
        let next_y = breaker.state().line_y() + gap;
        breaker.state_mut().set_line_y(next_y);
    }
}

/// Breaks a layout [`TextSystem::layout_keyed`] shaped from `text`: by blocks and pills when
/// `indented` (it has either), else at `max_width`; then, when `pretty`, a plain one's paragraphs
/// that end on a lone short word again, as [`super::pretty`] scores them. A total-fit layout
/// (`fit`: its spaces' narrowing in device px, see [`super::justify`]) breaks where the
/// solver puts each line instead.
#[allow(clippy::too_many_arguments)]
pub(crate) fn break_new(layout: &mut Layout<Ink>, text: &str, blocks: &[crate::Block], code_block: crate::CodeBlockLayout, text_indent: f32, hanging_indent: HangingIndent, line_layouts: &[LineLayout], indented: bool, font_size: f32, scale: f32, max_width: Option<f32>, wrap_anywhere: bool, pretty: bool, no_wrap_ranges: &[(usize, usize)], fit: Option<f32>) {
    let params = BreakParams::resolve(layout, text, blocks, code_block, text_indent, hanging_indent, line_layouts, font_size, scale, max_width);
    if let Some(base) = fit {
        let mut rooms = Vec::new();
        params.break_capped(layout, &CapsMap::default(), &mut rooms, 0.0, &[]);
        let rooms: FxHashMap<(usize, usize), f32> = rooms.into_iter().collect();
        let room = |para: usize, first: bool| {
            let r = rooms.get(&(para, usize::from(!first))).or_else(|| rooms.get(&(para, 0)))?;
            (max_width.is_some() && *r < f32::MAX).then_some(*r)
        };
        let caps = CapsMap::from_fit(super::justify::plan(layout, text, no_wrap_ranges, base, room));
        params.break_with_blocks(layout, wrap_anywhere, caps, 0.0, &[]);
        return;
    }
    if indented || !params.line_layouts.is_empty() || params.has_manual_hanging() {
        params.break_with_blocks(layout, wrap_anywhere, CapsMap::default(), 0.0, &[]);
        // Pills (a link's icon, a mention's chip) wrap prettily too, as their inline boxes do in
        // Chromium; indented blocks (lists, quotes, code) and per-line layouts keep greedy lines.
        if let (true, Some(width)) = (pretty && params.line_layouts.is_empty() && blocks.iter().all(|&b| b == crate::Block::Paragraph), max_width) {
            let caps = CapsMap::from_pretty(super::pretty::caps(layout, text, no_wrap_ranges, font_size, scale, width));
            if !caps.is_empty() { params.break_with_blocks(layout, wrap_anywhere, caps, 0.0, &[]); }
        }
        return;
    }
    layout.break_all_lines(max_width);
    if let (true, Some(width)) = (pretty, max_width) {
        let caps = CapsMap::from_pretty(super::pretty::caps(layout, text, no_wrap_ranges, font_size, scale, width));
        if !caps.is_empty() {
            BreakParams { blocks: &[], code_block: crate::CodeBlockLayout::DEFAULT, line_layouts: &[], ..params }
                .break_capped(layout, &caps, &mut Vec::new(), 0.0, &[]);
        }
    }
}

#[cfg(test)]
#[path = "text_indent_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "line_break_tests.rs"]
mod line_break_tests;
