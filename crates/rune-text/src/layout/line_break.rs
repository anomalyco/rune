//! Line breaking with paragraph indents, line caps and pills kept with their labels.

use crate::*;

#[cfg(test)]
thread_local! {
    static LINE_BREAK_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
#[inline]
fn count_line_break_pass() {
    LINE_BREAK_PASSES.with(|c| c.set(c.get() + 1));
}
#[cfg(not(test))]
#[inline]
fn count_line_break_pass() {}
#[cfg(test)]
pub(crate) fn take_line_break_passes() -> usize {
    LINE_BREAK_PASSES.with(|c| c.replace(0))
}

/// Per-line breaking constraint applied by [`break_lines_capped`].
#[derive(Clone, Copy, PartialEq)]
enum LineCap {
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
type Anchor = (usize, Option<u64>);

#[derive(Clone, Copy, PartialEq)]
struct ActiveCap {
    cap: LineCap,
    /// `Some(anchor)` for a pill/span-box cap; `None` for an initial `pretty` cap.
    anchor: Option<Anchor>,
}

/// O(1) per-line cap map (`(para_idx, line_in_para) -> ActiveCap`) backed by anchored
/// `(para_idx, Anchor)` caps so shifted downstream lines never inherit stale caps and
/// inline-box-only lines never collide with following text at the same byte offset.
#[derive(Default)]
struct CapsMap {
    base: FxHashMap<(usize, usize), LineCap>,
    active: FxHashMap<(usize, usize), ActiveCap>,
    by_anchor: FxHashMap<(usize, Anchor), LineCap>,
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
    fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    #[inline]
    fn get(&self, key: (usize, usize)) -> Option<LineCap> {
        self.active.get(&key).map(|a| a.cap)
    }

    #[inline]
    fn contains_anchored(&self, para: usize, anchor: Anchor, cap: LineCap) -> bool {
        let (tag, bits) = Self::cap_bits(cap);
        self.tried.contains(&((para, anchor), tag, bits))
    }

    fn insert_anchored(&mut self, key: (usize, usize), anchor: Anchor, cap: LineCap) -> bool {
        let (tag, bits) = Self::cap_bits(cap);
        if !self.tried.insert(((key.0, anchor), tag, bits)) {
            return false;
        }
        self.by_anchor.insert((key.0, anchor), cap);
        self.active.insert(key, ActiveCap { cap, anchor: Some(anchor) });
        true
    }
}

/// Inline-box id -> `(byte_index, ordinal)` lookup built once per multi-pass break.
type BoxMetaMap = FxHashMap<u64, (usize, usize)>;

use super::indent::{ResolvedHanging, resolve_hanging, resolve_line_box, trim_line_layouts};
pub(crate) use super::indent::indent_px;

/// Configures Parley's native `set_text_indent` for `first_indent` and `hanging`, returning
/// whether `hanging` is handled natively by Parley (`true`) or needs per-line capping (`false`).
fn apply_parley_indent(layout: &mut Layout<Ink>, first_indent: f32, hanging: &ResolvedHanging) -> bool {
    if first_indent == 0.0
        && let Some(h) = hanging.uniform()
    {
        layout.set_text_indent(h, parley::IndentOptions { each_line: true, hanging: true });
        true
    } else {
        layout.set_text_indent(first_indent, parley::IndentOptions::default());
        false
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
pub(crate) fn rebreak_at_y_with_gaps(
    layout: &mut Layout<Ink>,
    text: &str,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    text_indent: f32,
    hanging_indent: HangingIndent,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    wrap_anywhere: bool,
    align: Alignment,
    y_frac: f64,
    line_gaps: &[(usize, f64)],
) {
    let line_layouts = trim_line_layouts(line_layouts);
    let indent = indent_px(text_indent, scale);
    let hanging = resolve_hanging(layout, text, blocks, code_block, indent, hanging_indent, line_layouts, font_size, scale, max_width);
    let parley_hanging = apply_parley_indent(layout, indent, &hanging);
    let need_capped = !line_layouts.is_empty()
        || blocks.iter().any(|&b| b != crate::Block::Paragraph)
        || layout.inline_boxes().next().is_some()
        || (!hanging.is_none() && !parley_hanging);
    if need_capped {
        break_lines_with_blocks_at(layout, blocks, code_block, indent, &hanging, parley_hanging, line_layouts, font_size, scale, max_width, wrap_anywhere, CapsMap::default(), y_frac, line_gaps);
    } else if y_frac == 0.0 && line_gaps.is_empty() {
        layout.break_all_lines(max_width);
    } else if line_gaps.is_empty() {
        let mut breaker = layout.break_lines();
        breaker.state_mut().set_line_y(y_frac);
        breaker.break_remaining(max_width.unwrap_or(f32::MAX));
    } else {
        let mut breaker = layout.break_lines();
        if y_frac != 0.0 {
            breaker.state_mut().set_line_y(y_frac);
        }
        let max_adv = max_width.unwrap_or(f32::MAX);
        breaker.state_mut().set_layout_max_advance(max_adv);
        let mut vis_line = 0usize;
        let mut gap_cursor = 0usize;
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
fn advance_line_gap(
    breaker: &mut parley::BreakLines<'_, Ink>,
    line_gaps: &[(usize, f64)],
    cursor: &mut usize,
    vis_line: usize,
) {
    while *cursor < line_gaps.len() && line_gaps[*cursor].0 < vis_line {
        *cursor += 1;
    }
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
    let line_layouts = trim_line_layouts(line_layouts);
    let indent = indent_px(text_indent, scale);
    let hanging = resolve_hanging(layout, text, blocks, code_block, indent, hanging_indent, line_layouts, font_size, scale, max_width);
    let parley_hanging = apply_parley_indent(layout, indent, &hanging);
    if let Some(base) = fit {
        let mut rooms = Vec::new();
        break_lines_capped(layout, blocks, code_block, indent, &hanging, parley_hanging, line_layouts, font_size, scale, max_width, &CapsMap::default(), &mut rooms, 0.0, &[]);
        let rooms: FxHashMap<(usize, usize), f32> = rooms.into_iter().collect();
        let room = |para: usize, first: bool| {
            let r = rooms.get(&(para, usize::from(!first))).or_else(|| rooms.get(&(para, 0)))?;
            (max_width.is_some() && *r < f32::MAX).then_some(*r)
        };
        let caps = CapsMap::from_fit(super::justify::plan(layout, text, no_wrap_ranges, base, room));
        break_lines_with_blocks(layout, blocks, code_block, indent, &hanging, parley_hanging, line_layouts, font_size, scale, max_width, wrap_anywhere, caps);
        return;
    }
    if indented || !line_layouts.is_empty() || (!hanging.is_none() && !parley_hanging) {
        break_lines_with_blocks(layout, blocks, code_block, indent, &hanging, parley_hanging, line_layouts, font_size, scale, max_width, wrap_anywhere, CapsMap::default());
        // Pills (a link's icon, a mention's chip) wrap prettily too, as their inline boxes do in
        // Chromium; indented blocks (lists, quotes, code) and per-line layouts keep greedy lines.
        if let (true, Some(width)) = (pretty && line_layouts.is_empty() && blocks.iter().all(|&b| b == crate::Block::Paragraph), max_width) {
            let caps = CapsMap::from_pretty(super::pretty::caps(layout, text, no_wrap_ranges, font_size, scale, width));
            if !caps.is_empty() {
                break_lines_with_blocks(layout, blocks, code_block, indent, &hanging, parley_hanging, line_layouts, font_size, scale, max_width, wrap_anywhere, caps);
            }
        }
        return;
    }
    layout.break_all_lines(max_width);
    if let (true, Some(width)) = (pretty, max_width) {
        let caps = CapsMap::from_pretty(super::pretty::caps(layout, text, no_wrap_ranges, font_size, scale, width));
        if !caps.is_empty() {
            break_lines_capped(layout, &[], crate::CodeBlockLayout::DEFAULT, indent, &hanging, parley_hanging, &[], font_size, scale, max_width, &caps, &mut Vec::new(), 0.0, &[]);
        }
    }
}

/// Breaks `layout` into lines, each paragraph indented by its block. A pill's chip that would
/// end a line apart from its label, or run past the line's end, moves to the next line. `caps`
/// start as the room given lines (pretty wrapping's); a pill's adjustments come after them.
#[allow(clippy::too_many_arguments)]
fn break_lines_with_blocks(
    layout: &mut Layout<Ink>,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    first_indent: f32,
    hanging: &ResolvedHanging,
    parley_hanging: bool,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    wrap_anywhere: bool,
    caps: CapsMap,
) {
    break_lines_with_blocks_at(layout, blocks, code_block, first_indent, hanging, parley_hanging, line_layouts, font_size, scale, max_width, wrap_anywhere, caps, 0.0, &[]);
}

#[allow(clippy::too_many_arguments)]
fn break_lines_with_blocks_at(
    layout: &mut Layout<Ink>,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    first_indent: f32,
    hanging: &ResolvedHanging,
    parley_hanging: bool,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    wrap_anywhere: bool,
    mut caps: CapsMap,
    y_frac: f64,
    line_gaps: &[(usize, f64)],
) {
    let pills = layout.inline_boxes().filter(|b| b.id & PILL_BOX != 0).count() / 2;
    let span_boxes = layout.inline_boxes().filter(|b| b.id & SPAN_BOX != 0).count();
    let mut box_meta = BoxMetaMap::default();
    if max_width.is_some() && (pills > 0 || span_boxes > 0) {
        for (ord, b) in layout.inline_boxes().enumerate() {
            box_meta.entry(b.id).or_insert((b.index, ord));
        }
    }
    // `(para_idx, line_in_para)` and the cap it gets instead: narrowed to break before a chip,
    // widened to keep an unbreakable chip with its label, or char-capped when `overflow-wrap`
    // breaks inside a long label after a leading box. Each pass collects caps across all
    // non-adjacent misplaced lines in every paragraph at once.
    let mut lines_meta = Vec::new();
    for _ in 0..=4 * (pills + span_boxes) {
        count_line_break_pass();
        break_lines_capped(layout, blocks, code_block, first_indent, hanging, parley_hanging, line_layouts, font_size, scale, max_width, &caps, &mut lines_meta, y_frac, line_gaps);
        if max_width.is_none() || (pills == 0 && span_boxes == 0) || !collect_misplaced_pills(layout, &box_meta, &lines_meta, wrap_anywhere, &mut caps) {
            return;
        }
    }
}

/// [`break_lines_with_blocks`] once, with `caps` setting the constraint on given
/// `(para_idx, line_in_para)` lines (the latest for a line wins). Fills `out` with
/// `((para_idx, line_in_para), uncapped_content_room)`.
#[allow(clippy::too_many_arguments)]
fn break_lines_capped(
    layout: &mut Layout<Ink>,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    first_indent: f32,
    hanging: &ResolvedHanging,
    parley_hanging: bool,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    caps: &CapsMap,
    out: &mut Vec<((usize, usize), f32)>,
    y_frac: f64,
    line_gaps: &[(usize, f64)],
) {
    out.clear();
    let is_rtl = layout.is_rtl();
    let layout_max = max_width.unwrap_or(f32::MAX);
    let mut breaker = layout.break_lines();
    if y_frac != 0.0 {
        breaker.state_mut().set_line_y(y_frac);
    }
    breaker.state_mut().set_layout_max_advance(layout_max);
    let (mut para_idx, mut line_in_para, mut vis_line, mut gap_cursor) = (0usize, 0usize, 0usize, 0usize);
    while !breaker.is_done() {
        let blk = blocks.get(para_idx).copied().unwrap_or(crate::Block::Paragraph);
        let digits = if blk == crate::Block::Code && code_block.line_numbers {
            if code_block.digits_override > 0 {
                code_block.digits_override
            } else {
                crate::code_run_digits(blocks, para_idx)
            }
        } else {
            0
        };
        let [indent, right_pad] = blk.pad_px_with(font_size, scale, code_block, digits);
        let key = (para_idx, line_in_para);
        let (parley_indent, extra_hang) = if parley_hanging {
            (if line_in_para > 0 { hanging.for_para(para_idx) } else { 0.0 }, 0.0)
        } else {
            (if key == (0, 0) { first_indent } else { 0.0 }, if line_in_para > 0 { hanging.for_para(para_idx) } else { 0.0 })
        };
        let (line_x, line_max, line_nowrap) = resolve_line_box(line_layouts, para_idx, line_in_para, indent, right_pad, extra_hang, is_rtl, scale, max_width, layout_max);
        let content_room = if line_nowrap { f32::MAX } else { max_width.map_or(f32::MAX, |_| (line_max - parley_indent).max(1.0)) };
        out.push((key, content_room));
        let cap = if line_nowrap { None } else { caps.get(key) };
        match cap {
            Some(LineCap::Chars(n)) => {
                breaker.state_mut().set_line_x(line_x);
                breaker.state_mut().set_layout_max_advance(layout_max.max(line_max));
                breaker.state_mut().set_line_max_advance(line_max);
                match breaker.break_next_with_length(n) {
                    Some(()) => {
                        if max_width.is_some() {
                            breaker.set_prior_line_width(line_max);
                        }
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
                } else {
                    match cap {
                        Some(LineCap::Width(c)) => c + parley_indent,
                        _ => line_max,
                    }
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
                        } else if (line_nowrap || cap.is_some()) && max_width.is_some() {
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

/// Logical advance before `first_box` on `line`, and the advance of any contiguous non-whitespace
/// prefix immediately preceding `first_start` on `line` (such as an opening `(` in `(https://…)`).
fn logical_prefix_before(
    layout: &Layout<Ink>,
    box_meta: &BoxMetaMap,
    line: &parley::Line<'_, Ink>,
    first_box: &parley::PositionedInlineBox,
    first_start: usize,
    at: impl Fn(f32) -> f32,
) -> (f32, f32) {
    let mut before: Vec<(usize, usize, f32, bool)> = Vec::new();
    let mut has_rtl = false;
    for run in line.runs() {
        has_rtl |= run.is_rtl();
        for c in run.clusters() {
            let r = c.text_range();
            if r.end <= first_start {
                before.push((r.start, r.end, c.advance(), c.is_space_or_nbsp() || c.is_hard_line_break()));
            }
        }
    }
    before.sort_by_key(|c| c.0);
    let logical_x = if has_rtl || layout.is_rtl() {
        let mut x: f32 = before.iter().map(|c| c.2).sum();
        let target_ord = box_meta.get(&first_box.id).map(|&(_, ord)| ord);
        for item in line.items() {
            if let PositionedLayoutItem::InlineBox(b) = item
                && b.kind == parley::InlineBoxKind::InFlow
                && b.id != first_box.id
                && let Some(&(_, ord)) = box_meta.get(&b.id)
                && target_ord.is_some_and(|t| ord < t)
            {
                x += b.width;
            }
        }
        x
    } else {
        at(first_box.x)
    };
    let mut prefix_w = 0.0f32;
    let mut expected_end = first_start;
    for &(start, end, adv, is_ws) in before.iter().rev() {
        if end != expected_end || is_ws {
            break;
        }
        if expected_end != first_start
            && line.items().any(|it| match it {
                PositionedLayoutItem::InlineBox(b) if b.id != first_box.id => {
                    box_meta.get(&b.id).is_some_and(|&(idx, _)| idx == expected_end)
                }
                _ => false,
            })
        {
            break;
        }
        prefix_w += adv;
        expected_end = start;
    }
    (logical_x, prefix_w)
}

/// Whether `line` contains at least one visible (non-zero advance) cluster in `lead_start..trail_end`.
fn has_label_on_line(line: &parley::Line<'_, Ink>, lead_start: usize, trail_end: usize) -> bool {
    line.runs().any(|run| {
        let r = run.text_range();
        r.start < trail_end
            && lead_start < r.end
            && run.clusters().any(|c| {
                let cr = c.text_range();
                cr.start < trail_end && lead_start < cr.end && c.advance() > 0.0
            })
    })
}

/// Cap for a line starting with a leading inline box (and optional unbreakable prefix) that Parley
/// broke right after, stranding it apart from its word on `next`.
#[allow(clippy::too_many_arguments)]
fn orphan_line_fix(
    box_meta: &BoxMetaMap,
    line: &parley::Line<'_, Ink>,
    next: &parley::Line<'_, Ink>,
    room: f32,
    wrap_anywhere: bool,
    trail_id: Option<u64>,
    caps: &CapsMap,
    key: (usize, usize),
) -> Option<LineCap> {
    let m = line.metrics();
    let mut next_clusters: Vec<(usize, usize, f32, bool, bool)> = Vec::new();
    for run in next.runs() {
        for c in run.clusters() {
            let r = c.text_range();
            next_clusters.push((r.start, r.end, c.advance(), c.is_space_or_nbsp(), c.is_hard_line_break()));
        }
    }
    next_clusters.sort_by_key(|c| c.0);
    let first = next_clusters.iter().find(|c| !c.4)?;

    let mut word_w = 0.0f32;
    let mut word_end = first.0;
    for &(_, end, adv, is_ws, is_nl) in &next_clusters {
        if is_ws || is_nl {
            break;
        }
        word_w += adv;
        word_end = end;
    }
    let trail_w = trail_id
        .and_then(|tid| {
            let &(idx, _) = box_meta.get(&tid)?;
            (idx <= word_end).then(|| {
                next.items()
                    .find_map(|it| match it {
                        PositionedLayoutItem::InlineBox(b) if b.id == tid => Some(b.width),
                        _ => None,
                    })
                    .unwrap_or(0.0)
            })
        })
        .unwrap_or(0.0);

    if wrap_anywhere {
        let mut chars_on_line: u32 = line
            .items()
            .filter(|it| matches!(it, PositionedLayoutItem::InlineBox(b) if b.kind == parley::InlineBoxKind::InFlow))
            .count() as u32;
        for run in line.runs() {
            chars_on_line += run.clusters().count() as u32;
        }
        let mut used = m.advance;
        let mut add_chars = 0u32;
        let mut took_visible = false;
        let mut broke_mid_word = false;
        for &(_, _, adv, is_ws, is_nl) in &next_clusters {
            if is_ws || is_nl {
                break;
            }
            if took_visible && used + adv > room + 0.5 {
                broke_mid_word = true;
                break;
            }
            used += adv;
            add_chars += 1;
            if adv > 0.0 {
                took_visible = true;
            }
        }
        if broke_mid_word && add_chars > 0 {
            let mut n = chars_on_line + add_chars;
            if let Some(LineCap::Chars(prev_n)) = caps.get(key)
                && n <= prev_n
            {
                n = prev_n + 1;
            }
            return Some(LineCap::Chars(n));
        }
    }

    (word_w > 0.0).then_some(LineCap::Width(m.advance + word_w + trail_w + 1.0))
}

fn line_anchor(line: &parley::Line<'_, Ink>, box_meta: &BoxMetaMap) -> Anchor {
    let lr = line.text_range();
    let text_start = if lr.start <= lr.end { lr.start } else { usize::MAX };
    let first_box = line
        .items()
        .filter_map(|it| match it {
            PositionedLayoutItem::InlineBox(b) if b.kind == parley::InlineBoxKind::InFlow => {
                let &(idx, ord) = box_meta.get(&b.id)?;
                Some((idx, ord, b.id))
            }
            _ => None,
        })
        .min_by_key(|&(idx, ord, _)| (idx, ord));
    match first_box {
        Some((box_start, _, id)) if box_start <= text_start => (box_start, Some(id)),
        _ => (text_start, None),
    }
}

/// Collects caps for misplaced pills and span-box spacers across all lines of every paragraph in
/// one pass, returning whether `caps` changed.
fn collect_misplaced_pills(
    layout: &Layout<Ink>,
    box_meta: &BoxMetaMap,
    lines_meta: &[((usize, usize), f32)],
    wrap_anywhere: bool,
    caps: &mut CapsMap,
) -> bool {
    let mut changed = false;
    let mut stale_lines: Vec<bool> = Vec::new();
    if !caps.by_anchor.is_empty() || !caps.active.is_empty() {
        stale_lines.resize(lines_meta.len(), false);
        let mut live_keys = FxHashSet::default();
        for (li, line) in layout.lines().enumerate() {
            let Some(&(key, _)) = lines_meta.get(li) else { break };
            live_keys.insert(key);
            let anchor = line_anchor(&line, box_meta);
            let prev = caps.active.get(&key).copied();
            if matches!(prev, Some(ActiveCap { anchor: Some(a), .. }) if a != anchor) {
                stale_lines[li] = true;
            }
            let target = caps
                .by_anchor
                .get(&(key.0, anchor))
                .map(|&cap| ActiveCap { cap, anchor: Some(anchor) })
                .or_else(|| caps.base.get(&key).map(|&cap| ActiveCap { cap, anchor: None }));
            if prev != target {
                match target {
                    Some(t) => {
                        caps.active.insert(key, t);
                    }
                    None => {
                        caps.active.remove(&key);
                    }
                }
                changed = true;
            }
        }
        let before_len = caps.active.len();
        caps.active.retain(|k, _| live_keys.contains(k));
        if caps.active.len() != before_len {
            changed = true;
        }
    }

    let mut skip_line: Option<(usize, usize)> = None;
    let mut boxes: Vec<parley::PositionedInlineBox> = Vec::new();
    for (li, line) in layout.lines().enumerate() {
        let Some(&(key, room)) = lines_meta.get(li) else { break };
        if stale_lines.get(li).copied().unwrap_or(false) || skip_line == Some(key) {
            continue;
        }
        let anchor = line_anchor(&line, box_meta);
        boxes.clear();
        boxes.extend(line.items().filter_map(|it| match it {
            PositionedLayoutItem::InlineBox(b) if b.id & PILL_BOX != 0 => Some(b),
            _ => None,
        }));
        let m = line.metrics();
        // Device px from the start of the line's content, as the breaker counts.
        let at = |x: f32| x - m.inline_min_coord - m.offset;
        let mut adjusted = false;
        for (k, lead) in boxes.iter().enumerate().filter(|(_, b)| b.id & 1 == 0) {
            let trail = boxes.iter().find(|b| b.id == lead.id | 1);
            if trail.is_some_and(|t| at(t.x) + t.width <= room + 0.5) {
                continue;
            }
            let Some(&(lead_index, _)) = box_meta.get(&lead.id) else { continue };
            let trail_end = box_meta
                .get(&(lead.id | 1))
                .map_or(usize::MAX, |&(idx, _)| idx);
            let bare_icon = lead.id & PILL_BARE != 0;
            let has_label = has_label_on_line(&line, lead_index, trail_end);
            if bare_icon && has_label && m.advance - m.hanging_advance <= room + 0.5 {
                continue;
            }
            let mut first = k;
            while first >= 2
                && boxes[first - 1].id & 1 == 1
                && (boxes[first - 1].x + boxes[first - 1].width - boxes[first].x).abs() < 0.5
                && boxes[first - 2].id == boxes[first - 1].id & !1
            {
                first -= 2;
            }
            let first_start = box_meta
                .get(&boxes[first].id)
                .map_or(lead_index, |&(idx, _)| idx);
            let (logical_x, prefix_w) = logical_prefix_before(layout, box_meta, &line, &boxes[first], first_start, at);
            let prefix_start = (logical_x - prefix_w).max(0.0);

let fix = if prefix_start < 0.5 {
                if trail.is_some() {
                    None
                } else if !has_label {
                    layout
                        .get(li + 1)
                        .and_then(|next| orphan_line_fix(box_meta, &line, &next, room, wrap_anywhere, Some(lead.id | 1), caps, key))
                } else {
                    // A chip starting a line whose trail alone went on to the next: widen this line
                    // to hold the whole pill. A label that itself went on is wider than a line: it wraps.
                    layout.get(li + 1).and_then(|next| {
                        let nm = next.metrics();
                        let t = next.items().find_map(|it| match it {
                            PositionedLayoutItem::InlineBox(b) if b.id == lead.id | 1 => Some(b),
                            _ => None,
                        })?;
                        let x = t.x - nm.inline_min_coord - nm.offset;
                        (x < 0.5).then_some(LineCap::Width(m.advance + x + t.width + 1.0))
                    })
                }
            } else if prefix_w > 0.0 {
                // Keep non-whitespace prefix (such as `(` before a link) attached to the box.
                Some(LineCap::Width(logical_x - (prefix_w * 0.5).min(0.5)))
            } else if boxes[first].width > 0.0 {
                Some(LineCap::Width(logical_x + boxes[first].width * 0.5))
            } else {
                Some(LineCap::Width((logical_x - 0.5).max(0.0)))
            };
            if let Some(cap_val) = fix
                && caps.insert_anchored(key, anchor, cap_val)
            {
                changed = true;
                skip_line = Some((key.0, key.1 + 1));
                adjusted = true;
                break;
            }
        }
        if adjusted {
            continue;
        }
        // Keep a padded `SpanBox`'s leading spacer with its first word and its trailing spacer
        // with its last word while still allowing multi-word span boxes to wrap inside.
        let lr = line.text_range();
        let orphaned_lead = line.items().find_map(|it| match it {
            PositionedLayoutItem::InlineBox(b) if b.id & SPAN_BOX != 0 && b.id & 1 == 0 => {
                let &(ib_index, _) = box_meta.get(&b.id)?;
                let empty_after = lr.start >= lr.end || ib_index >= lr.end;
                if !empty_after {
                    return None;
                }
                let (logical_x, prefix_w) = logical_prefix_before(layout, box_meta, &line, &b, ib_index, at);
                let prefix_start = (logical_x - prefix_w).max(0.0);
                if prefix_start < 0.5 {
                    layout
                        .get(li + 1)
                        .and_then(|next| orphan_line_fix(box_meta, &line, &next, room, wrap_anywhere, Some(b.id | 1), caps, key))
                } else if prefix_w > 0.0 {
                    Some(LineCap::Width(logical_x - (prefix_w * 0.5).min(0.5)))
                } else {
                    Some(LineCap::Width(logical_x + b.width * 0.5))
                }
            }
            _ => None,
        });
        if let Some(cap_val) = orphaned_lead
            && caps.insert_anchored(key, anchor, cap_val)
        {
            changed = true;
            skip_line = Some((key.0, key.1 + 1));
            continue;
        }
        if let Some(next) = layout.get(li + 1) {
            let nm = next.metrics();
            let nr = next.text_range();
            let orphaned_trail = next.items().find_map(|it| match it {
                PositionedLayoutItem::InlineBox(b) if b.id & SPAN_BOX != 0 && b.id & 1 == 1 => {
                    let &(ib_index, _) = box_meta.get(&b.id)?;
                    let x = b.x - nm.inline_min_coord - nm.offset;
                    (x < 0.5 && ib_index <= nr.start).then_some((x, b.width))
                }
                _ => None,
            });
            if let Some((x, tw)) = orphaned_trail {
                let shrink = (m.advance - 1.0).max(1.0);
                let cap_val = if m.advance > 1.5 && !caps.contains_anchored(key.0, anchor, LineCap::Width(shrink)) {
                    LineCap::Width(shrink)
                } else {
                    LineCap::Width(m.advance + x + tw + 1.0)
                };
                if caps.insert_anchored(key, anchor, cap_val) {
                    changed = true;
                    skip_line = Some((key.0, key.1 + 1));
                }
            }
        }
    }
    changed
}

#[cfg(test)]
#[path = "text_indent_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "line_break_tests.rs"]
mod line_break_tests;
