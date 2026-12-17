//! Gutter-only line decorations ([`GutterLineFill`]) and full-bleed row-fill projection for
//! [`LineNumberGutter`](super::LineNumberGutter), [`CodeEditor`](crate::code_editor::CodeEditor),
//! and [`CodeView`](crate::code_editor::CodeView).

use rune::{Align, Color, Direction, El, LineFill, MotionIntent, Span, Spring, TextEdit, TextStyle, Transition, el, text};

use super::GutterPlan;
use super::plan::AlignedGutterLine;
use crate::Kit;

/// Diameter of a [`GutterLineFill::dot`] circular marker in logical points.
const DOT_SIZE: f32 = 5.0;

#[inline]
fn f32_hash_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else if x.is_nan() { f32::NAN.to_bits() } else { x.to_bits() }
}

/// Per-line gutter decoration over an inclusive 0-based logical line range (`start_line..=end_line`)
/// for [`LineNumberGutter`](super::LineNumberGutter),
/// [`CodeEditor`](crate::code_editor::CodeEditor), and [`CodeView`](crate::code_editor::CodeView).
///
/// Supports a full-bleed gutter background fill ([`Self::bg`]), a flush left-edge vertical bar
/// ([`Self::left_bar`]), a line-number ink override ([`Self::number_color`]), and a `5.0 × 5.0` pt
/// circular marker dot centered horizontally inside the left gutter padding and vertically on each
/// covered line's first visual subrow ([`Self::dot`]) without widening the gutter.
///
/// ```
/// # use rune::Color;
/// # use rune_kit_core::GutterLineFill;
/// let diff_add = GutterLineFill::new(2, 4)
///     .bg(Color { r: 0.1, g: 0.7, b: 0.3, a: 0.15 })
///     .left_bar(2.0, Color { r: 0.1, g: 0.8, b: 0.3, a: 1.0 });
/// let breakpoint = GutterLineFill::line(7).dot(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GutterLineFill {
    start_line: usize,
    end_line: usize,
    bg: Option<Color>,
    left_bar: Option<(f32, Color)>,
    number_color: Option<Color>,
    dot: Option<Color>,
}

impl std::hash::Hash for GutterLineFill {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.start_line.hash(state);
        self.end_line.hash(state);
        self.bg.hash(state);
        self.left_bar.map(|(w, c)| (f32_hash_bits(w), c)).hash(state);
        self.number_color.hash(state);
        self.dot.hash(state);
    }
}

impl GutterLineFill {
    /// Creates a gutter decoration covering inclusive 0-based logical lines
    /// `start_line..=end_line`. Reversed ranges (`start_line > end_line`) are ignored cleanly.
    pub const fn new(start_line: usize, end_line: usize) -> Self {
        Self { start_line, end_line, bg: None, left_bar: None, number_color: None, dot: None }
    }

    /// Creates a gutter decoration targeting a single 0-based logical `line`.
    pub const fn line(line: usize) -> Self {
        Self::new(line, line)
    }

    /// Full-bleed background fill behind the covered gutter lines.
    pub const fn bg(mut self, color: Color) -> Self {
        self.bg = Some(color);
        self
    }

    /// Vertical bar `width` points wide along the outer left edge of the covered gutter lines
    /// (ignored when `width` is not finite and positive).
    pub const fn left_bar(mut self, width: f32, color: Color) -> Self {
        self.left_bar = if width.is_finite() && width > 0.0 { Some((width, color)) } else { None };
        self
    }

    /// Overrides the rendered line-number ink colour on covered visible lines.
    pub const fn number_color(mut self, color: Color) -> Self {
        self.number_color = Some(color);
        self
    }

    /// Draws a `5.0 × 5.0` pt circular marker dot centered horizontally inside the gutter's left
    /// padding and vertically on each covered line's first visual subrow without adding gutter width.
    pub const fn dot(mut self, color: Color) -> Self {
        self.dot = Some(color);
        self
    }

    /// Inclusive 0-based start logical line.
    pub const fn start_line(&self) -> usize {
        self.start_line
    }

    /// Inclusive 0-based end logical line.
    pub const fn end_line(&self) -> usize {
        self.end_line
    }

    /// Background fill colour set by [`Self::bg`], if any.
    pub const fn bg_color(&self) -> Option<Color> {
        self.bg
    }

    /// Left vertical bar `(width, color)` set by [`Self::left_bar`], if any.
    pub const fn left_bar_spec(&self) -> Option<(f32, Color)> {
        self.left_bar
    }

    /// Line-number ink colour set by [`Self::number_color`], if any.
    pub const fn line_number_color(&self) -> Option<Color> {
        self.number_color
    }

    /// Marker dot colour set by [`Self::dot`], if any.
    pub const fn dot_color(&self) -> Option<Color> {
        self.dot
    }

    #[inline]
    pub(super) const fn is_visible(&self) -> bool {
        self.start_line <= self.end_line
            && (self.bg.is_some() || self.left_bar.is_some() || self.number_color.is_some() || self.dot.is_some())
    }
}

/// One visible [`LineFill`] projected onto exact [`GutterPlan`] vertical coordinates for full-bleed
/// rendering across both the gutter and code pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::code_editor) struct ProjectedRowFill {
    pub(in crate::code_editor) y: f32,
    pub(in crate::code_editor) height: f32,
    pub(in crate::code_editor) bg: Option<Color>,
    pub(in crate::code_editor) left_bar: Option<(f32, Color)>,
}

/// Maps a non-empty UTF-8 byte range `start..end` onto the inclusive 0-based logical line range
/// satisfying `line_byte_start < end && start < line_byte_end`.
fn byte_range_to_source_lines(starts: &[usize], source_len: usize, start: usize, end: usize) -> Option<(usize, usize)> {
    if starts.is_empty() || start >= end {
        return None;
    }
    let p = starts.partition_point(|&s| s <= start);
    if p == 0 {
        return None;
    }
    let first_src = p - 1;
    if p == starts.len() && start >= source_len {
        return None;
    }
    let last_excl = starts.partition_point(|&s| s < end);
    (first_src < last_excl).then(|| (first_src, last_excl - 1))
}

fn visible_index_span_bounds(plan: &GutterPlan, vis_lo: usize, vis_hi: usize) -> Option<(f32, f32)> {
    let (y0, h0, _) = plan.visible_line_bounds(vis_lo)?;
    let height = if vis_lo == vis_hi {
        h0
    } else {
        let (y1, h1, _) = plan.visible_line_bounds(vis_hi)?;
        (y1 + h1 - y0).max(0.0)
    };
    (height > 0.0 && y0.is_finite() && height.is_finite()).then_some((y0, height))
}

fn visible_span_bounds(plan: &GutterPlan, start_line: usize, end_line: usize) -> Option<(f32, f32)> {
    let (vis_lo, vis_hi) = plan.visible_range_for_source_lines(start_line, end_line)?;
    visible_index_span_bounds(plan, vis_lo, vis_hi)
}

/// Projects visible [`LineFill`] byte ranges onto visible logical line bands using pre-resolved
/// line starts and [`GutterPlan`] geometry (suppressing hidden collapsed fold bodies).
pub(in crate::code_editor) fn project_line_fills(
    fills: &[LineFill],
    starts: &[usize],
    source_len: usize,
    plan: &GutterPlan,
) -> Vec<ProjectedRowFill> {
    if fills.is_empty() || starts.is_empty() || plan.visible_line_count() == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(fills.len());
    for fill in fills {
        let r = fill.range();
        let bg = fill.bg_color();
        let left_bar = fill.left_bar_spec();
        if r.start >= r.end || (bg.is_none() && left_bar.is_none()) {
            continue;
        }
        let Some((first_src, last_src)) = byte_range_to_source_lines(starts, source_len, r.start, r.end) else {
            continue;
        };
        let Some((y, height)) = visible_span_bounds(plan, first_src, last_src) else {
            continue;
        };
        out.push(ProjectedRowFill { y, height, bg, left_bar });
    }
    out
}

/// Projects visible [`LineFill`] model byte ranges through `display_edit`'s display/conceal/preedit
/// transforms onto `display_starts` using `bounds_plan`'s display-line geometry. When
/// `collapsed_source` is `Some`, ranges falling strictly inside collapsed fold bodies are suppressed
/// against the fold-aware plan before display projection.
pub(in crate::code_editor) fn project_display_line_fills(
    fills: &[LineFill],
    display_edit: &TextEdit,
    display_starts: &[usize],
    display_len: usize,
    collapsed_source: Option<(&[usize], usize, &GutterPlan)>,
    bounds_plan: &GutterPlan,
) -> Vec<ProjectedRowFill> {
    if fills.is_empty() || display_starts.is_empty() || bounds_plan.visible_line_count() == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(fills.len());
    for fill in fills {
        let r = fill.range();
        let bg = fill.bg_color();
        let left_bar = fill.left_bar_spec();
        if r.start >= r.end || (bg.is_none() && left_bar.is_none()) {
            continue;
        }
        if let Some((src_starts, src_len, fold_plan)) = collapsed_source {
            let Some((first_src, last_src)) = byte_range_to_source_lines(src_starts, src_len, r.start, r.end) else {
                continue;
            };
            if fold_plan.visible_range_for_source_lines(first_src, last_src).is_none() {
                continue;
            }
        }
        let mapped = display_edit.map_range_to_display(r.start, r.end);
        let (Some(&(ds, _)), Some(&(_, de))) = (mapped.first(), mapped.last()) else {
            continue;
        };
        if ds >= de {
            continue;
        }
        let Some((first_row, last_row)) =
            byte_range_to_source_lines(display_starts, display_len, ds as usize, de as usize)
        else {
            continue;
        };
        let Some((y, height)) = visible_index_span_bounds(bounds_plan, first_row, last_row) else {
            continue;
        };
        out.push(ProjectedRowFill { y, height, bg, left_bar });
    }
    out
}

#[inline]
fn pinned_bg_band(key: String, top: f32, height: f32, color: Color) -> El {
    el().key(key)
        .pin(Some(0.0), Some(top), Some(0.0), None)
        .h(height)
        .fill(color)
        .inert()
        .a11y_hidden()
        .motion(Spring::NONE)
        .motion_intent(MotionIntent::STEP)
        .transition(Transition::none())
}

#[inline]
fn pinned_left_bar(key: String, top: f32, width: f32, height: f32, color: Color) -> El {
    el().key(key)
        .pin(Some(0.0), Some(top), None, None)
        .w(width)
        .h(height)
        .fill(color)
        .inert()
        .a11y_hidden()
        .motion(Spring::NONE)
        .motion_intent(MotionIntent::STEP)
        .transition(Transition::none())
}

/// Builds full-bleed background bands (and outer-edge `left_bar`s when `include_left_bar` is true,
/// i.e. when the gutter is hidden) for `code-pane` in `bg -> left_bar` Z-order.
pub(in crate::code_editor) fn build_code_pane_row_fills(
    rows: &[ProjectedRowFill],
    pad_y: f32,
    include_left_bar: bool,
) -> Vec<El> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(rows.len() * if include_left_bar { 2 } else { 1 });
    for (idx, row) in rows.iter().enumerate() {
        if let Some(bg) = row.bg {
            out.push(pinned_bg_band(format!("code-line-fill-bg-{idx}"), pad_y + row.y, row.height, bg));
        }
    }
    if include_left_bar {
        for (idx, row) in rows.iter().enumerate() {
            if let Some((bar_w, color)) = row.left_bar {
                out.push(pinned_left_bar(format!("code-line-fill-bar-{idx}"), pad_y + row.y, bar_w, row.height, color));
            }
        }
    }
    out
}

/// Builds pinned gutter background bands, outer-left vertical bars, and centered `5.0 × 5.0` pt
/// marker dots in strict `bg -> left_bar / dot` Z-order.
pub(in crate::code_editor) fn build_gutter_fills(
    plan: &GutterPlan,
    row_fills: &[ProjectedRowFill],
    gutter_fills: &[GutterLineFill],
    pad_l: f32,
    pad_y: f32,
) -> Vec<El> {
    if row_fills.is_empty() && gutter_fills.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut bg_idx = 0usize;
    for row in row_fills {
        if let Some(bg) = row.bg {
            out.push(pinned_bg_band(format!("gutter-line-fill-bg-{bg_idx}"), pad_y + row.y, row.height, bg));
            bg_idx += 1;
        }
    }
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some(bg) = fill.bg else { continue };
        let Some((y, height)) = visible_span_bounds(plan, fill.start_line, fill.end_line) else {
            continue;
        };
        out.push(pinned_bg_band(format!("gutter-line-fill-bg-{bg_idx}"), pad_y + y, height, bg));
        bg_idx += 1;
    }

    let mut bar_idx = 0usize;
    for row in row_fills {
        if let Some((bar_w, color)) = row.left_bar {
            out.push(pinned_left_bar(format!("gutter-line-fill-bar-{bar_idx}"), pad_y + row.y, bar_w, row.height, color));
            bar_idx += 1;
        }
    }
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some((bar_w, color)) = fill.left_bar else { continue };
        let Some((y, height)) = visible_span_bounds(plan, fill.start_line, fill.end_line) else {
            continue;
        };
        out.push(pinned_left_bar(format!("gutter-line-fill-bar-{bar_idx}"), pad_y + y, bar_w, height, color));
        bar_idx += 1;
    }

    let dot_x = (pad_l - DOT_SIZE) * 0.5;
    let mut dot_idx = 0usize;
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some(color) = fill.dot else { continue };
        let Some((vis_lo, vis_hi)) = plan.visible_range_for_source_lines(fill.start_line, fill.end_line) else {
            continue;
        };
        for vis_idx in vis_lo..=vis_hi {
            let Some((y, _, first_subrow_h)) = plan.visible_line_bounds(vis_idx) else {
                continue;
            };
            let dot_y = pad_y + y + (first_subrow_h - DOT_SIZE) * 0.5;
            out.push(
                el().key(format!("gutter-line-fill-dot-{dot_idx}"))
                    .pin(Some(dot_x), Some(dot_y), None, None)
                    .size(DOT_SIZE, DOT_SIZE)
                    .radius(DOT_SIZE * 0.5)
                    .fill(color)
                    .inert()
                    .a11y_hidden()
                    .motion(Spring::NONE)
                    .motion_intent(MotionIntent::STEP)
                    .transition(Transition::none()),
            );
            dot_idx += 1;
        }
    }
    out
}

/// Resolves deduplicated, strictly ascending `(vis_idx, Color)` overrides combining optional
/// active-line highlighting with explicit [`GutterLineFill::number_color`] overrides (explicit
/// `number_color` overrides `active_line`, and later fills override earlier fills).
pub(in crate::code_editor) fn resolve_gutter_number_colors(
    plan: &GutterPlan,
    active_vis: Option<usize>,
    active_color: Color,
    gutter_fills: &[GutterLineFill],
) -> Vec<(usize, Color)> {
    let vis_count = plan.visible_line_count();
    let has_fill_colors = gutter_fills.iter().any(|f| f.is_visible() && f.number_color.is_some());
    if !has_fill_colors {
        return match active_vis.filter(|&v| v < vis_count) {
            Some(v) => vec![(v, active_color)],
            None => Vec::new(),
        };
    }
    let mut entries: Vec<(usize, usize, Color)> = Vec::new();
    let mut seq = 0usize;
    if let Some(av) = active_vis.filter(|&v| v < vis_count) {
        entries.push((av, seq, active_color));
        seq += 1;
    }
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some(color) = fill.number_color else { continue };
        let Some((vis_lo, vis_hi)) = plan.visible_range_for_source_lines(fill.start_line, fill.end_line) else {
            continue;
        };
        for vis_idx in vis_lo..=vis_hi {
            entries.push((vis_idx, seq, color));
        }
        seq += 1;
    }
    entries.sort_unstable_by_key(|&(vis_idx, order, _)| (vis_idx, order));
    let mut out: Vec<(usize, Color)> = Vec::with_capacity(entries.len());
    for (vis_idx, _, color) in entries {
        if let Some(last) = out.last_mut()
            && last.0 == vis_idx
        {
            last.1 = color;
        } else {
            out.push((vis_idx, color));
        }
    }
    out
}

/// Converts sorted unique `(vis_idx, Color)` pairs into strictly ascending, non-overlapping
/// [`Span`]s over `plan.gutter_text`.
pub(in crate::code_editor) fn build_gutter_number_spans(
    plan: &GutterPlan,
    resolved: &[(usize, Color)],
) -> Vec<Span> {
    if resolved.is_empty() {
        return Vec::new();
    }
    if let &[(vis_idx, color)] = resolved
        && plan.active_vis == Some(vis_idx)
        && plan.active_num_range.start < plan.active_num_range.end
    {
        return vec![Span::new(plan.active_num_range.start, plan.active_num_range.end).color(color)];
    }
    let mut spans = Vec::with_capacity(resolved.len());
    let mut prev_end = 0usize;
    for &(vis_idx, color) in resolved {
        let Some((start, end)) = plan.visible_num_range(vis_idx) else {
            continue;
        };
        if start < end && start >= prev_end {
            spans.push(Span::new(start, end).color(color));
            prev_end = end;
        }
    }
    spans
}

/// Builds pinned right-aligned line-number elements at each visible line's measured `y` coordinate
/// when CJK/fallback font metrics inflate one or more rows above `line_px`, applying the same
/// deduplicated `number_colors` resolved for standard `gutter-numbers`.
pub(super) fn build_aligned_gutter_lines(
    k: &Kit,
    lines: &[AlignedGutterLine],
    style: TextStyle,
    pad_l: f32,
    pad_r: f32,
    pad_y: f32,
    number_colors: &[(usize, Color)],
) -> Vec<El> {
    let mut color_idx = 0usize;
    lines
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            while color_idx < number_colors.len() && number_colors[color_idx].0 < idx {
                color_idx += 1;
            }
            let color = if number_colors.get(color_idx).is_some_and(|&(v, _)| v == idx) {
                number_colors[color_idx].1
            } else {
                k.c.text_faint
            };
            text(line.line_number.to_string())
                .key(format!("gutter-line-{idx}"))
                .dir(Direction::Ltr)
                .font(style)
                .align(Align::End)
                .color(color)
                .pin(Some(pad_l), Some(pad_y + line.y), Some(pad_r), None)
                .h(line.height)
                .motion(Spring::NONE)
                .motion_intent(MotionIntent::STEP)
                .a11y_hidden()
        })
        .collect()
}
