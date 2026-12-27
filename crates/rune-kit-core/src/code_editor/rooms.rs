//! Inline block rooms ([`CodeEditor::line_room`]), gutter line buttons
//! ([`CodeEditor::line_button`]), and full-row hover tracking ([`CodeEditor::on_line_hover`]).

use std::cell::RefCell;
use std::rc::Rc;

use rune::el::TextStr;
use rune::{
    Align, BoolHandler, Color, Direction, El, LineWidgetHeight, MotionIntent, PointerHandler, Span, Spring,
    StateAccess, TextStyle, Transition, Tx, col, row, text,
};

use super::fold::{FoldMap, line_content_end};
use super::gutter::GutterPlan;
use crate::code_editor::fold::FoldMarker;

/// Type-erased callback invoked when the hovered 0-based source line changes.
pub(super) type LineHoverFn = Rc<dyn Fn(StateAccess<'_>, Option<usize>, &mut Tx)>;

pub(super) fn erase_line_hover<S: 'static>(
    f: impl Fn(&mut S, Option<usize>, &mut Tx) + 'static,
) -> LineHoverFn {
    Rc::new(move |s: StateAccess<'_>, line, tx| {
        if let Some(state) = s.cast::<S>() {
            f(state, line, tx);
        }
    })
}

pub(super) struct LineRoom {
    pub(super) line: usize,
    pub(super) height: f32,
    pub(super) child: El,
}

pub(super) struct LineButton {
    pub(super) line: usize,
    pub(super) child: El,
}

/// Optional per-line overlay slots attached to a [`super::CodeEditor`].
/// Zero heap allocations when none of the three builders is called.
#[derive(Default)]
pub(super) struct LineOverlays {
    pub(super) rooms: Vec<LineRoom>,
    pub(super) buttons: Vec<LineButton>,
    pub(super) on_hover: Option<LineHoverFn>,
}

/// Resolved room gaps and gutter buttons passed into `build_gutter`.
#[derive(Default)]
pub(super) struct GutterOverlays {
    pub(super) room_gaps: Vec<(usize, f32)>,
    pub(super) buttons: Vec<LineButton>,
}

/// Filters `rooms` to visible, in-bounds, positive-height entries in call order and returns
/// `(line_widgets, source_line_gaps)`.
pub(super) fn resolve_line_rooms(
    rooms: Vec<LineRoom>,
    source: &str,
    starts: &[usize],
    fold_map: &FoldMap,
    is_secure: bool,
) -> (Vec<(usize, LineWidgetHeight, El)>, Vec<(usize, f32)>) {
    if is_secure || rooms.is_empty() || starts.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut widgets = Vec::with_capacity(rooms.len());
    let mut gaps = Vec::with_capacity(rooms.len());
    for room in rooms {
        if !room.height.is_finite() || room.height <= 0.0 {
            continue;
        }
        if room.line >= starts.len() || fold_map.is_line_hidden(room.line) {
            continue;
        }
        let at = line_content_end(source, starts, room.line);
        widgets.push((at, LineWidgetHeight::Fixed(room.height), room.child));
        gaps.push((room.line, room.height));
    }
    (widgets, gaps)
}

/// Shifts `plan`'s vertical coordinates down by the cumulative height of every visible room in
/// `src_gaps`, returning sorted, merged `(vis_idx, gap_height)` pairs.
pub(super) fn apply_line_rooms(plan: &mut GutterPlan, src_gaps: &[(usize, f32)]) -> Vec<(usize, f32)> {
    if src_gaps.is_empty() || plan.vis_count == 0 {
        return Vec::new();
    }
    let mut raw: Vec<(usize, usize, f64)> = Vec::with_capacity(src_gaps.len());
    for &(src_line, h) in src_gaps {
        if !h.is_finite() || h <= 0.0 {
            continue;
        }
        if let Some((vis_idx, _)) = plan.visible_range_for_source_lines(src_line, src_line) {
            raw.push((vis_idx, src_line, f64::from(h)));
        }
    }
    if raw.is_empty() {
        return Vec::new();
    }
    raw.sort_unstable_by_key(|&(vis_idx, _, _)| vis_idx);
    let mut merged: Vec<(usize, usize, f64)> = Vec::with_capacity(raw.len());
    for (vis_idx, src_line, h) in raw {
        if let Some(last) = merged.last_mut()
            && last.0 == vis_idx
        {
            last.2 += h;
        } else {
            merged.push((vis_idx, src_line, h));
        }
    }

    if let Some((count, row_h)) = plan.uniform_rows {
        let rh = f64::from(row_h);
        if !plan.gutter_text.is_empty() {
            let mut nr = Vec::with_capacity(count);
            for v in 0..count {
                let (s, e) = plan.visible_num_range(v).unwrap_or((0, 0));
                nr.push((u32::try_from(s).unwrap_or(u32::MAX), u32::try_from(e).unwrap_or(u32::MAX)));
            }
            plan.num_ranges = nr.into();
        }
        plan.line_bounds = (0..count).map(|v| ((v as f64 * rh) as f32, row_h, row_h)).collect();
        plan.row_to_source_line = (0..count).collect();
        plan.row_ys = (0..count).map(|v| (v as f64 * rh) as f32).collect();
        plan.uniform_rows = None;
    }

    let mut new_bounds = Vec::with_capacity(plan.line_bounds.len());
    let mut shift = 0.0f64;
    let mut gi = 0usize;
    for (vis_idx, &(y, h, fh)) in plan.line_bounds.iter().enumerate() {
        new_bounds.push(((f64::from(y) + shift) as f32, h, fh));
        if let Some(&(gv, _, gh)) = merged.get(gi)
            && gv == vis_idx
        {
            shift += gh;
            gi += 1;
        }
    }
    while let Some(&(_, _, gh)) = merged.get(gi) {
        shift += gh;
        gi += 1;
    }

    if let Some(av) = plan.active_vis
        && let Some(&(y, _, _)) = new_bounds.get(av)
    {
        plan.active_y = y;
    }
    plan.total_height = (f64::from(plan.total_height) + shift) as f32;

    if !plan.fold_markers.is_empty() {
        let updated: Vec<FoldMarker> = plan
            .fold_markers
            .iter()
            .map(|&m| {
                let y = plan
                    .visible_range_for_source_lines(m.start_line, m.start_line)
                    .and_then(|(v, _)| new_bounds.get(v))
                    .map_or(m.y, |&(ny, _, _)| ny);
                FoldMarker { y, ..m }
            })
            .collect();
        plan.fold_markers = updated.into();
    }

    if !plan.aligned_lines.is_empty() {
        let mut updated = plan.aligned_lines.to_vec();
        for (vis_idx, line) in updated.iter_mut().enumerate() {
            if let Some(&(ny, _, _)) = new_bounds.get(vis_idx) {
                line.y = ny;
            }
        }
        plan.aligned_lines = updated.into();
    }

    if !plan.row_ys.is_empty() && plan.row_ys.len() == plan.row_to_source_line.len() {
        let mut new_row_ys = Vec::with_capacity(plan.row_ys.len());
        let mut row_shift = 0.0f64;
        let mut rgi = 0usize;
        for (&y, &src) in plan.row_ys.iter().zip(plan.row_to_source_line.iter()) {
            while let Some(&(_, gsrc, gh)) = merged.get(rgi)
                && gsrc < src
            {
                row_shift += gh;
                rgi += 1;
            }
            new_row_ys.push((f64::from(y) + row_shift) as f32);
        }
        plan.row_ys = new_row_ys.into();
    }

    plan.line_bounds = new_bounds.into();
    merged.into_iter().map(|(vis_idx, _, h)| (vis_idx, h as f32)).collect()
}

/// Builds the `gutter-numbers` element, splitting it into pinned contiguous segments around any
/// inline `room_gaps` so line numbers below each room stay aligned with the shifted text.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_gutter_numbers(
    plan: &mut GutterPlan,
    room_gaps: &[(usize, f32)],
    number_colors: &[(usize, Color)],
    number_spans: Vec<Span>,
    style: TextStyle,
    faint: Color,
    has_aligned: bool,
) -> El {
    if !room_gaps.is_empty() && !has_aligned && plan.vis_count > 0 && !plan.gutter_text.is_empty() {
        let mut box_el = col()
            .key("gutter-numbers")
            .dir(Direction::Ltr)
            .w_full()
            .h(plan.total_height.max(0.0))
            .motion(Spring::NONE)
            .motion_intent(MotionIntent::STEP);
        let text_len = plan.gutter_text.len();
        let mut seg_start = 0usize;
        let mut color_idx = 0usize;
        let mut part_idx = 0usize;
        let ends = room_gaps
            .iter()
            .map(|&(v, _)| v.min(plan.vis_count - 1))
            .chain(std::iter::once(plan.vis_count - 1));
        for seg_end in ends {
            if seg_start > seg_end {
                continue;
            }
            if let (Some((byte_start, _)), Some((seg_y, _, _))) =
                (plan.visible_num_range(seg_start), plan.visible_line_bounds(seg_start))
            {
                let byte_end = if seg_end + 1 < plan.vis_count {
                    plan.visible_num_range(seg_end + 1).map_or(text_len, |(next_s, _)| next_s.saturating_sub(1))
                } else {
                    text_len
                };
                if byte_start <= byte_end && byte_end <= text_len {
                    while color_idx < number_colors.len() && number_colors[color_idx].0 < seg_start {
                        color_idx += 1;
                    }
                    let mut spans = Vec::new();
                    let mut prev_end = 0usize;
                    while let Some(&(vis_idx, color)) = number_colors.get(color_idx)
                        && vis_idx <= seg_end
                    {
                        color_idx += 1;
                        if let Some((ns, ne)) = plan.visible_num_range(vis_idx)
                            && ns >= byte_start
                            && ne <= byte_end
                            && ns < ne
                            && ns - byte_start >= prev_end
                        {
                            spans.push(Span::new(ns - byte_start, ne - byte_start).color(color));
                            prev_end = ne - byte_start;
                        }
                    }
                    let slice = plan.gutter_text.as_str()[byte_start..byte_end].to_owned();
                    let mut part = text(slice)
                        .key(format!("gutter-numbers-{part_idx}"))
                        .dir(Direction::Ltr)
                        .font(style)
                        .align(Align::End)
                        .color(faint)
                        .pin(Some(0.0), Some(seg_y), Some(0.0), None)
                        .by_line()
                        .motion(Spring::NONE)
                        .motion_intent(MotionIntent::STEP);
                    if !spans.is_empty() {
                        part = part.spans(spans);
                    }
                    box_el = box_el.child(part);
                    part_idx += 1;
                }
            }
            seg_start = seg_end + 1;
        }
        plan.gutter_text = TextStr::default();
        return box_el;
    }

    let gutter_text = std::mem::take(&mut plan.gutter_text);
    let mut numbers = text(gutter_text)
        .key("gutter-numbers")
        .dir(Direction::Ltr)
        .font(style)
        .align(Align::End)
        .color(if has_aligned { Color::TRANSPARENT } else { faint })
        .w_full()
        .by_line()
        .motion(Spring::NONE)
        .motion_intent(MotionIntent::STEP);
    if has_aligned && plan.total_height > 0.0 {
        numbers = numbers.h(plan.total_height);
    } else if plan.total_height > 0.0 {
        numbers = numbers.min_h(plan.total_height);
    }
    if !number_spans.is_empty() {
        numbers = numbers.spans(number_spans);
    }
    numbers
}

/// Resolves and pins visible [`LineButton`]s over the trailing edge of their line numbers without
/// widening the gutter or overlapping the fold disclosure lane.
pub(super) fn build_line_buttons(
    plan: &GutterPlan,
    buttons: Vec<LineButton>,
    pad_y: f32,
    pad_r: f32,
) -> Vec<El> {
    if buttons.is_empty() || plan.vis_count == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(buttons.len());
    for (idx, btn) in buttons.into_iter().enumerate() {
        let Some((vis_idx, _)) = plan.visible_range_for_source_lines(btn.line, btn.line) else {
            continue;
        };
        let Some((y, _, first_h)) = plan.visible_line_bounds(vis_idx) else {
            continue;
        };
        out.push(
            row()
                .key(format!("line-button-{}-{idx}", btn.line))
                .dir(Direction::Ltr)
                .pin(None, Some(pad_y + y), Some(pad_r), None)
                .h(first_h)
                .items_center()
                .motion(Spring::NONE)
                .motion_intent(MotionIntent::STEP)
                .transition(Transition::none())
                .child(btn.child),
        );
    }
    out
}

/// Cheap `O(1)` snapshot of [`GutterPlan`] vertical line spans used by `on_line_hover`.
pub(super) struct LineHitMap {
    line_px: f32,
    total_height: f32,
    uniform_rows: Option<(usize, f32)>,
    line_bounds: Rc<[(f32, f32, f32)]>,
    vis_sources: Rc<[usize]>,
    vis_count: usize,
}

impl LineHitMap {
    pub(super) fn from_plan(plan: &GutterPlan) -> Self {
        Self {
            line_px: plan.line_px,
            total_height: plan.total_height,
            uniform_rows: plan.uniform_rows,
            line_bounds: Rc::clone(&plan.line_bounds),
            vis_sources: Rc::clone(&plan.vis_sources),
            vis_count: plan.vis_count,
        }
    }

    fn hit(&self, local_y: f32, pad_y: f32) -> Option<usize> {
        if !local_y.is_finite()
            || !pad_y.is_finite()
            || !self.line_px.is_finite()
            || self.line_px <= 0.0
            || self.vis_count == 0
            || self.total_height <= 0.0
        {
            return None;
        }
        let rel_y = local_y - pad_y;
        if rel_y < 0.0 || rel_y >= self.total_height {
            return None;
        }
        if let Some((count, row_h)) = self.uniform_rows {
            if count == 0 || !row_h.is_finite() || row_h <= 0.0 {
                return None;
            }
            let rh = f64::from(row_h);
            let max_idx = count - 1;
            let est = (f64::from(rel_y) / rh).floor();
            let mut idx = if !est.is_finite() || est <= 0.0 {
                0
            } else if est >= max_idx as f64 {
                max_idx
            } else {
                est as usize
            };
            while idx < max_idx && ((idx + 1) as f64 * rh) as f32 <= rel_y {
                idx += 1;
            }
            while idx > 0 && (idx as f64 * rh) as f32 > rel_y {
                idx -= 1;
            }
            return Some(idx);
        }
        if self.line_bounds.is_empty() {
            return None;
        }
        let vis_idx = self
            .line_bounds
            .partition_point(|&(y, _, _)| y <= rel_y)
            .saturating_sub(1)
            .min(self.line_bounds.len() - 1);
        Some(self.vis_sources.get(vis_idx).copied().unwrap_or(vis_idx))
    }
}

const MAX_HOVER_SITES: usize = 64;

#[derive(Default)]
struct LineHoverState {
    entries: Vec<(u64, usize)>,
}

impl LineHoverState {
    fn clear(&mut self, _commit_gen: u64) {
        self.entries = Vec::new();
    }

    fn set(&mut self, site_key: u64, next: Option<usize>) -> bool {
        if let Some(pos) = self.entries.iter().position(|&(k, _)| k == site_key) {
            match next {
                Some(line) if self.entries[pos].1 == line => false,
                Some(line) => {
                    self.entries[pos].1 = line;
                    true
                }
                None => {
                    self.entries.swap_remove(pos);
                    true
                }
            }
        } else if let Some(line) = next {
            if self.entries.len() >= MAX_HOVER_SITES {
                self.entries.swap_remove(0);
            }
            self.entries.push((site_key, line));
            true
        } else {
            false
        }
    }
}

fn line_hover_slot() -> Rc<RefCell<LineHoverState>> {
    rune::runtime_slot_with_trim(LineHoverState::default, Some(LineHoverState::clear), Some(LineHoverState::clear))
}

/// Attaches deduplicated `on_line_hover` tracking across the full editor `body` row (gutter, text,
/// and trailing blank space).
pub(super) fn attach_line_hover(body: El, hit: LineHitMap, pad_y: f32, site_key: u64, cb: LineHoverFn) -> El {
    let slot = line_hover_slot();
    let leave_slot = Rc::clone(&slot);
    let leave_cb = Rc::clone(&cb);
    body.on_pointer_move_local_handler(PointerHandler::from_erased(move |s, ev, tx| {
        let next = hit.hit(ev.y, pad_y);
        if slot.borrow_mut().set(site_key, next) {
            cb(s, next, tx);
        } else {
            tx.live_only();
        }
    }))
    .on_hover_change_handler(BoolHandler::from_erased(move |s, inside, tx| {
        if !inside && leave_slot.borrow_mut().set(site_key, None) {
            leave_cb(s, None, tx);
        } else {
            tx.live_only();
        }
    }))
}
