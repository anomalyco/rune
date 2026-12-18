//! Line-number gutter layout, soft-wrap row alignment, and active-line band geometry.

mod caches;
mod fills;
#[cfg(test)]
mod fills_tests;
mod markers;
#[cfg(test)]
mod markers_tests;
mod plan;
mod wrap_rows;
#[cfg(test)]
mod wrap_open_tests;
#[cfg(test)]
mod wrap_site_tests;
#[cfg(test)]
mod wrap_rows_tests;
#[cfg(test)]
#[path = "gutter/wrap_rows_rest_tests.rs"]
mod wrap_rows_rest_tests;

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Direction, Drag, DragHandler, EditLens, El, Mods, MotionIntent, Phase, Spring, StateAccess,
    TextEdit, TextStyle, Tx, TxHandler, col, el, text,
};

pub(crate) use self::caches::{GutterCaches, gutter_caches_slot};
use self::fills::{
    build_aligned_gutter_lines, build_gutter_fills, build_gutter_number_spans, resolve_gutter_number_colors,
};
pub use self::fills::GutterLineFill;
pub use self::markers::{GutterMarker, MARKER_LANE_WIDTH, MarkerEvent, MarkerTone};
pub(super) use self::markers::{
    GutterMarkersConfig, MarkerPressFn, erase_marker_press, resolve_marker_lanes,
};
use self::markers::{build_marker_controls, gutter_horizontal_padding, resolve_visible_markers};
pub(super) use self::fills::{
    ProjectedRowFill, build_code_pane_row_fills, project_display_line_fills, project_line_fills,
};
pub(super) use self::plan::{GutterOptions, GutterPlan};
#[cfg(test)]
pub(super) use self::wrap_rows::visual_rows_per_logical_line;
use super::fold::{
    FOLD_LANE_WIDTH, FoldLabel, FoldLabelsFn, FoldMap, FoldRange, FoldToggleFn, build_fold_controls, erase_fold_toggle,
};
use crate::Kit;

/// Phase of a primary pointer gesture on a code gutter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GutterPhase {
    /// Primary pointer went down on a gutter line.
    Down,
    /// Held pointer moved onto a different gutter line.
    Move,
    /// Primary pointer released without cancellation.
    Up,
    /// Gesture was cancelled (Escape, focus loss, touch scroll-pan, or `cancel_pointer`).
    Cancel,
}

/// Pointer gesture event emitted by [`CodeEditor::on_gutter_press`](super::CodeEditor::on_gutter_press),
/// [`CodeView::on_gutter_press`](super::CodeView::on_gutter_press), and
/// [`LineNumberGutter::on_gutter_press`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GutterEvent {
    /// Current phase of the gutter pointer gesture.
    pub phase: GutterPhase,
    /// 0-based source line where the gesture began.
    pub anchor_line: usize,
    /// 0-based source line currently under the pointer (or last hit line on `Up` / `Cancel`).
    pub line: usize,
    /// 1-based line number configured for the first logical line (`>= 1`).
    pub first_line: usize,
    /// Click count of the originating press (`1` for single click, `2` for double, etc.).
    pub clicks: u32,
    /// Keyboard modifiers held when the gesture started (`Drag::press_mods()`).
    pub mods: Mods,
}

impl GutterEvent {
    /// 1-based displayed line number of [`Self::line`].
    pub const fn line_number(&self) -> usize {
        self.first_line.saturating_add(self.line)
    }

    /// 1-based displayed line number of [`Self::anchor_line`].
    pub const fn anchor_line_number(&self) -> usize {
        self.first_line.saturating_add(self.anchor_line)
    }

    /// Converts this gutter gesture event into a [`LineEvent<u32>`](crate::line_selection::LineEvent)
    /// addressed by 1-based [`Self::line_number`] on [`Column::Numbers`](crate::line_selection::Column::Numbers).
    pub fn to_line_event(&self) -> crate::line_selection::LineEvent<u32> {
        let at = u32::try_from(self.line_number()).unwrap_or(u32::MAX);
        match self.phase {
            GutterPhase::Down => crate::line_selection::LineEvent::Press {
                at,
                column: crate::line_selection::Column::Numbers,
                shift: self.mods.shift,
            },
            GutterPhase::Move => crate::line_selection::LineEvent::Move { at },
            GutterPhase::Up => crate::line_selection::LineEvent::Release,
            GutterPhase::Cancel => crate::line_selection::LineEvent::Cancel,
        }
    }
}

/// Type-erased callback invoked across a gutter pointer gesture (`Down`, `Move`, `Up`, `Cancel`).
///
/// Returning `true` on [`GutterPhase::Down`] claims the gesture and suppresses built-in
/// [`CodeEditor`](super::CodeEditor) line selection and focus changes for the entire gesture.
pub(in crate::code_editor) type GutterPressFn = Rc<dyn Fn(StateAccess<'_>, GutterEvent, &mut Tx) -> bool>;

/// Wraps a typed gutter press handler into a type-erased [`GutterPressFn`].
pub(in crate::code_editor) fn erase_gutter_press<S: 'static>(
    f: impl Fn(&mut S, GutterEvent, &mut Tx) -> bool + 'static,
) -> GutterPressFn {
    Rc::new(move |s: StateAccess<'_>, ev, tx| s.cast::<S>().is_some_and(|state| f(state, ev, tx)))
}

/// Optional built-in `CodeEditor` line-selection wiring attached to an interactive gutter.
pub(super) struct EditorGutterSelect {
    pub(super) lens: EditLens,
    pub(super) on_selection: Option<TxHandler>,
}

pub(super) struct ActiveGutterDrag {
    down_line: usize,
    last_line: usize,
    select_anchor_line: usize,
    before_selection: Option<Box<dyn FnOnce(&mut TextEdit)>>,
    mods: Mods,
    clicks: u32,
    claimed: bool,
}

/// Horizontal padding inside the line-number gutter (left and right of the digits).
pub(super) const GUTTER_PAD_X: f32 = crate::GUTTER_PAD_X;

/// Computes the outer gutter width in points for a `digits`-wide digit lane in `style`
/// (clamped to at least 1 digit) without formatting or allocating line-number text.
pub fn gutter_width_for_digits(digits: usize, style: TextStyle) -> f32 {
    crate::gutter_width_for_digits(digits, style)
}

/// Computes the outer gutter width in points for up to `line_count` lines in `style` (minimum two
/// digits) without formatting or allocating line-number text.
///
/// Precompute this once for the total line count of a large file and pass it to
/// [`CodeView::gutter_width`](super::CodeView::gutter_width) or
/// [`LineNumberGutter::width`] so virtualized chunks share one consistent gutter lane without
/// re-measuring per chunk.
pub fn gutter_width_for_lines(line_count: usize, style: TextStyle) -> f32 {
    gutter_width_for_digits(digit_count(line_count).max(2), style)
}

pub(super) fn resolve_gutter_digits(first_line: usize, line_count: usize, min_digits: Option<usize>) -> usize {
    let first_line = first_line.max(1);
    let last_line = first_line.saturating_add(line_count.max(1) - 1);
    let natural = digit_count(last_line);
    match min_digits {
        Some(d) => d.max(1).max(natural),
        None => natural.max(2),
    }
}

pub(super) fn resolve_gutter_width_with_folds(
    first_line: usize,
    line_count: usize,
    style: TextStyle,
    min_digits: Option<usize>,
    explicit_width: Option<f32>,
    has_folds: bool,
) -> f32 {
    match explicit_width.filter(|&w| w.is_finite() && w > 0.0) {
        Some(w) => w,
        None => {
            let base = gutter_width_for_digits(resolve_gutter_digits(first_line, line_count, min_digits), style);
            if has_folds { base + FOLD_LANE_WIDTH } else { base }
        }
    }
}

/// Subtle layer tint used for the active-line band across both light and dark themes.
pub(super) fn active_line_bg(k: &Kit) -> Color {
    let c = &k.c;
    c.hover.alpha(if k.dark { (c.hover.a * 1.1).clamp(0.05, 0.14) } else { (c.hover.a * 1.1).clamp(0.04, 0.10) })
}

fn digit_count(n: usize) -> usize {
    if n < 10 { 1 } else { (n.ilog10() as usize) + 1 }
}

fn selection_anchor_source_line(edit: &TextEdit) -> usize {
    let bytes = edit.text.as_bytes();
    let anchor = edit.anchor.min(bytes.len());
    let focus = edit.focus.min(bytes.len());
    let probe = if anchor > focus && anchor > 0 && bytes[anchor - 1] == b'\n' { anchor - 1 } else { anchor };
    edit.line_of_byte(probe)
}

fn line_full_end(edit: &TextEdit, line: usize) -> usize {
    let r = edit.line_range(line);
    if r.end < edit.text.len() && edit.text.as_bytes()[r.end] == b'\n' { r.end + 1 } else { r.end }
}

fn apply_gutter_line_selection(edit: &mut TextEdit, plan: &GutterPlan, anchor_line: usize, line: usize) {
    let (anchor_byte, focus_byte) = if line >= anchor_line {
        (edit.line_range(anchor_line).start, line_full_end(edit, plan.fold_end_for(line)))
    } else {
        (line_full_end(edit, plan.fold_end_for(anchor_line)), edit.line_range(line).start)
    };
    edit.set_selection(anchor_byte, focus_byte);
}

fn snapshot_edit_selection(edit: &TextEdit) -> Box<dyn FnOnce(&mut TextEdit)> {
    let anchor = edit.anchor;
    let focus = edit.focus;
    let affinity = edit.affinity;
    let mut saved = edit.snapshot_carets();
    let secondary = if saved.len() > 1 { saved.split_off(1) } else { Vec::new() };
    Box::new(move |e: &mut TextEdit| {
        e.set_primary_with_saved_carets(anchor, focus, affinity, &secondary);
    })
}

fn build_gutter_drag_handler(
    plan: GutterPlan,
    pad_y: f32,
    slot: Rc<RefCell<GutterCaches>>,
    on_gutter_press: Option<GutterPressFn>,
    editor_select: Option<EditorGutterSelect>,
) -> DragHandler {
    DragHandler::from_erased(move |mut s: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
        let notify_selection = |s: StateAccess<'_>, tx: &mut Tx, sel: &Option<EditorGutterSelect>| {
            if let Some(cb) = sel.as_ref().and_then(|e| e.on_selection.as_ref()) {
                cb.call(s, tx);
            }
        };

        match d.phase {
            Phase::Down => {
                let Some(line) = plan.hit_source_line(d.y, pad_y) else {
                    slot.borrow_mut().active_drag = None;
                    return;
                };
                let mods = d.press_mods();
                let clicks = d.clicks;
                let ev = GutterEvent {
                    phase: GutterPhase::Down,
                    anchor_line: line,
                    line,
                    first_line: plan.first_line,
                    clicks,
                    mods,
                };
                let claimed = on_gutter_press.as_ref().is_some_and(|cb| cb(s.reborrow(), ev, tx));
                let mut select_anchor_line = line;
                let mut before_selection = None;
                let mut sel_changed = false;
                if !claimed
                    && let Some(sel) = &editor_select
                    && let Some(edit) = sel.lens.try_call(s.reborrow())
                {
                    let before = (edit.carets(), edit.affinity);
                    before_selection = Some(snapshot_edit_selection(edit));
                    select_anchor_line =
                        if mods.shift { plan.collapsed_header_for(selection_anchor_source_line(edit)) } else { line };
                    edit.focused = true;
                    apply_gutter_line_selection(edit, &plan, select_anchor_line, line);
                    sel_changed = (edit.carets(), edit.affinity) != before;
                }
                slot.borrow_mut().active_drag = Some(ActiveGutterDrag {
                    down_line: line,
                    last_line: line,
                    select_anchor_line,
                    before_selection,
                    mods,
                    clicks,
                    claimed,
                });
                if sel_changed {
                    notify_selection(s.reborrow(), tx, &editor_select);
                }
            }
            Phase::Move => {
                let next = {
                    let mut caches = slot.borrow_mut();
                    caches.active_drag.as_mut().and_then(|drag| {
                        let line = plan.hit_source_line(d.y, pad_y)?;
                        if line == drag.last_line {
                            return None;
                        }
                        drag.last_line = line;
                        Some((drag.down_line, drag.select_anchor_line, drag.mods, drag.clicks, drag.claimed, line))
                    })
                };
                let Some((down_line, select_anchor_line, mods, clicks, claimed, line)) = next else {
                    return;
                };
                let mut sel_changed = false;
                if !claimed
                    && let Some(sel) = &editor_select
                    && let Some(edit) = sel.lens.try_call(s.reborrow())
                {
                    let before = (edit.carets(), edit.affinity);
                    apply_gutter_line_selection(edit, &plan, select_anchor_line, line);
                    sel_changed = (edit.carets(), edit.affinity) != before;
                }
                if sel_changed {
                    notify_selection(s.reborrow(), tx, &editor_select);
                }
                if let Some(cb) = &on_gutter_press {
                    let _ = cb(
                        s.reborrow(),
                        GutterEvent {
                            phase: GutterPhase::Move,
                            anchor_line: down_line,
                            line,
                            first_line: plan.first_line,
                            clicks,
                            mods,
                        },
                        tx,
                    );
                }
            }
            Phase::Up if d.cancelled() => {
                let taken = slot.borrow_mut().active_drag.take();
                let Some(drag) = taken else {
                    return;
                };
                let mut sel_changed = false;
                if !drag.claimed
                    && let Some(sel) = &editor_select
                    && let Some(restore) = drag.before_selection
                    && let Some(edit) = sel.lens.try_call(s.reborrow())
                {
                    let cur = (edit.carets(), edit.affinity);
                    restore(edit);
                    sel_changed = (edit.carets(), edit.affinity) != cur;
                }
                if sel_changed {
                    notify_selection(s.reborrow(), tx, &editor_select);
                }
                if let Some(cb) = &on_gutter_press {
                    let _ = cb(
                        s.reborrow(),
                        GutterEvent {
                            phase: GutterPhase::Cancel,
                            anchor_line: drag.down_line,
                            line: drag.last_line,
                            first_line: plan.first_line,
                            clicks: drag.clicks,
                            mods: drag.mods,
                        },
                        tx,
                    );
                }
            }
            Phase::Up => {
                let taken = slot.borrow_mut().active_drag.take();
                let Some(drag) = taken else {
                    return;
                };
                let line = plan.hit_source_line(d.y, pad_y).unwrap_or(drag.last_line);
                let mut sel_changed = false;
                if !drag.claimed
                    && line != drag.last_line
                    && let Some(sel) = &editor_select
                    && let Some(edit) = sel.lens.try_call(s.reborrow())
                {
                    let before = (edit.carets(), edit.affinity);
                    apply_gutter_line_selection(edit, &plan, drag.select_anchor_line, line);
                    sel_changed = (edit.carets(), edit.affinity) != before;
                }
                if sel_changed {
                    notify_selection(s.reborrow(), tx, &editor_select);
                }
                if let Some(cb) = &on_gutter_press {
                    let _ = cb(
                        s.reborrow(),
                        GutterEvent {
                            phase: GutterPhase::Up,
                            anchor_line: drag.down_line,
                            line,
                            first_line: plan.first_line,
                            clicks: drag.clicks,
                            mods: drag.mods,
                        },
                        tx,
                    );
                }
            }
        }
    })
}

/// Builds the line-number gutter column aligned row-for-row with the code pane.
///
/// When no folds are present the entire gutter remains `a11y_hidden` (unchanged default). When
/// folds are present only the numeric text and active-line band are `a11y_hidden` so the fold
/// disclosure buttons remain accessible.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_gutter(
    k: &Kit,
    mut plan: GutterPlan,
    style: TextStyle,
    pad_y: f32,
    min_inner_h: f32,
    active_bg: Option<Color>,
    row_fills: &[ProjectedRowFill],
    gutter_fills: &[GutterLineFill],
    on_fold_toggle: Option<&FoldToggleFn>,
    fold_labels: Option<&FoldLabelsFn>,
    markers_cfg: GutterMarkersConfig<'_>,
    on_gutter_press: Option<&GutterPressFn>,
    editor_select: Option<EditorGutterSelect>,
    disabled: bool,
) -> El {
    let marker_lanes = markers_cfg.lane_count();
    if marker_lanes > 0 && !markers_cfg.explicit_width {
        plan.gutter_width += (marker_lanes as f32) * MARKER_LANE_WIDTH;
    }
    let placed_markers = resolve_visible_markers(&plan, markers_cfg.markers);
    let has_a11y_children = plan.has_folds || !placed_markers.is_empty();
    let has_aligned = !plan.aligned_lines.is_empty();
    let active_vis = active_bg.is_some().then_some(plan.active_vis).flatten();
    let number_colors = resolve_gutter_number_colors(&plan, active_vis, k.c.text_base, gutter_fills);
    let number_spans = if has_aligned { Vec::new() } else { build_gutter_number_spans(&plan, &number_colors) };
    let gutter_text = std::mem::take(&mut plan.gutter_text);
    let mut numbers = text(gutter_text)
        .key("gutter-numbers")
        .dir(Direction::Ltr)
        .font(style)
        .align(Align::End)
        .color(if has_aligned { Color::TRANSPARENT } else { k.c.text_faint })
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

    let mut gutter = col()
        .key("gutter")
        .dir(Direction::Ltr)
        .w(plan.gutter_width)
        .min_w(plan.gutter_width)
        .min_h(min_inner_h + 2.0 * pad_y)
        .py(pad_y)
        .fill(k.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_muted);

    let (pad_l, pad_r) = gutter_horizontal_padding(plan.gutter_width, marker_lanes, plan.has_folds);
    gutter = gutter.pl(pad_l).pr(pad_r);
    if has_a11y_children {
        numbers = numbers.a11y_hidden();
    } else {
        gutter = gutter.a11y_hidden();
    }

    if let Some(bg) = active_bg {
        let mut band = el()
            .key("gutter-active-line")
            .pin(Some(0.0), Some(pad_y + plan.active_y), Some(0.0), None)
            .h(plan.active_h)
            .fill(bg)
            .motion(Spring::NONE)
            .motion_intent(MotionIntent::STEP);
        if has_a11y_children {
            band = band.a11y_hidden();
        }
        gutter = gutter.child(band);
    }

    let gutter_fill_els = build_gutter_fills(&plan, row_fills, gutter_fills, pad_l, pad_y);
    if !gutter_fill_els.is_empty() {
        // Non-framing overlay clears `gutter`'s `snap_parent` so vertically centered row fills
        // pixel-snap identically to `code-pane`'s fills at fractional DPI (such as 1.25x).
        let mut fill_layer = el()
            .key("gutter-fills-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert()
            .a11y_hidden()
            .motion(Spring::NONE)
            .motion_intent(MotionIntent::STEP)
            .transition(rune::Transition::none());
        for fill_el in gutter_fill_els {
            fill_layer = fill_layer.child(fill_el);
        }
        gutter = gutter.child(fill_layer);
    }

    gutter = gutter.child(numbers);
    if has_aligned {
        for line_el in build_aligned_gutter_lines(k, &plan.aligned_lines, style, pad_l, pad_r, pad_y, &number_colors) {
            gutter = gutter.child(line_el);
        }
    }
    let interactive = !disabled && (on_gutter_press.is_some() || editor_select.is_some());
    if !placed_markers.is_empty() {
        for btn in build_marker_controls(k, &placed_markers, style, pad_y, markers_cfg.key_prefix, markers_cfg.on_press, interactive, disabled) {
            gutter = gutter.child(btn);
        }
    }
    let fold_markers = std::mem::take(&mut plan.fold_markers);
    if !fold_markers.is_empty() {
        for btn in build_fold_controls(k, &fold_markers, style, pad_y, on_fold_toggle, fold_labels, interactive, disabled) {
            gutter = gutter.child(btn);
        }
    }
    if interactive {
        let slot = gutter_caches_slot();
        gutter = gutter
            .preserve_focus_on_press(true)
            .cursor(Cursor::Pointer)
            .on_drag_handler(build_gutter_drag_handler(
                plan,
                pad_y,
                slot,
                on_gutter_press.cloned(),
                editor_select,
            ));
    }
    gutter
}

/// A standalone right-aligned, non-selectable, accessibility-hidden line-number gutter aligned
/// row-for-row with a borrowed `&str` source slice (including wrapped and `wrap_anywhere` lines).
///
/// Pair this with a custom code element, or use [`CodeView`](super::CodeView) for a complete
/// read-only source view with built-in selectable text and syntax highlighting.
///
/// ```
/// # use rune_kit_core::{Kit, LineNumberGutter};
/// # let k = Kit::neutral(true);
/// drop(
///     LineNumberGutter::new("fn a() {}\nfn b() {}")
///         .first_line(4201)
///         .digits(5)
///         .build(&k),
/// );
/// ```
pub struct LineNumberGutter<'a> {
    source: &'a str,
    style: Option<TextStyle>,
    first_line: usize,
    digits: Option<usize>,
    width: Option<f32>,
    line_starts: Option<&'a [usize]>,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    active_line: Option<usize>,
    pad_y: f32,
    min_inner_height: f32,
    folds: Vec<FoldRange>,
    gutter_line_fills: Vec<GutterLineFill>,
    on_fold_toggle: Option<FoldToggleFn>,
    fold_labels: Option<FoldLabelsFn>,
    markers: Vec<GutterMarker>,
    gutter_marker_lanes: usize,
    on_marker_press: Option<MarkerPressFn>,
    on_gutter_press: Option<GutterPressFn>,
}

impl<'a> LineNumberGutter<'a> {
    /// Creates a line-number gutter measuring `source` starting at line `1`.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            style: None,
            first_line: 1,
            digits: None,
            width: None,
            line_starts: None,
            wrap_width: None,
            wrap_anywhere: false,
            active_line: None,
            pad_y: 0.0,
            min_inner_height: 0.0,
            folds: Vec::new(),
            gutter_line_fills: Vec::new(),
            on_fold_toggle: None,
            fold_labels: None,
            markers: Vec::new(),
            gutter_marker_lanes: 0,
            on_marker_press: None,
            on_gutter_press: None,
        }
    }

    /// Overrides the monospace text style (defaults to `k.ty.mono`).
    pub fn style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Sets the 1-based line number for the first logical line in `source` (clamped to `>= 1`).
    pub fn first_line(mut self, line: usize) -> Self {
        self.first_line = line.max(1);
        self
    }

    /// Sets a minimum digit-lane width in characters (clamped to `>= 1`, expands automatically if
    /// the last line in `source` requires more digits).
    pub fn digits(mut self, digits: usize) -> Self {
        self.digits = Some(digits.max(1));
        self
    }

    /// Sets an explicit outer gutter width in points (finite values `> 0.0` skip digit
    /// measurement; other values revert to automatic sizing).
    pub fn width(mut self, width: f32) -> Self {
        self.width = (width.is_finite() && width > 0.0).then_some(width);
        self
    }

    /// Supplies precomputed ascending byte offsets for each logical line in `source` (either
    /// 0-based relative to `source` or a borrowed sub-slice of a parent file's line-start index;
    /// `starts[0]` is subtracted automatically). An empty slice falls back to scanning `'\n'`.
    pub fn line_starts(mut self, starts: &'a [usize]) -> Self {
        self.line_starts = Some(starts);
        self
    }

    /// Sets the code text's wrap width in points (`None` keeps one visual row per logical line).
    pub fn wrap_width(mut self, width: Option<f32>) -> Self {
        self.wrap_width = width.filter(|&w| w.is_finite() && w > 0.0);
        self
    }

    /// Matches [`El::wrap_anywhere`](rune::El::wrap_anywhere) when measuring wrapped visual rows
    /// (`false` by default).
    pub fn wrap_anywhere(mut self, on: bool) -> Self {
        self.wrap_anywhere = on;
        self
    }

    /// Highlights the 0-based logical line index within `source`, or `None` (default).
    pub fn active_line(mut self, line: Option<usize>) -> Self {
        self.active_line = line;
        self
    }

    /// Vertical padding above and below the gutter numbers in points (`0.0` by default).
    pub fn pad_y(mut self, pad_y: f32) -> Self {
        self.pad_y = if pad_y.is_finite() { pad_y.max(0.0) } else { 0.0 };
        self
    }

    /// Minimum inner height (excluding vertical padding) in points (`0.0` by default).
    pub fn min_inner_height(mut self, h: f32) -> Self {
        self.min_inner_height = if h.is_finite() { h.max(0.0) } else { 0.0 };
        self
    }

    /// Sets collapsible 0-based logical line ranges rendered as aligned disclosure controls.
    pub fn folds(mut self, folds: &[FoldRange]) -> Self {
        self.folds = folds.to_vec();
        self
    }

    /// Appends a single collapsible 0-based [`FoldRange`].
    pub fn fold(mut self, fold: FoldRange) -> Self {
        self.folds.push(fold);
        self
    }

    /// Adds a gutter-only [`GutterLineFill`] decoration over an inclusive 0-based logical line range.
    pub fn gutter_line_fill(mut self, fill: GutterLineFill) -> Self {
        self.gutter_line_fills.push(fill);
        self
    }

    /// Adds multiple gutter-only [`GutterLineFill`]s.
    pub fn gutter_line_fills(mut self, fills: impl IntoIterator<Item = GutterLineFill>) -> Self {
        self.gutter_line_fills.extend(fills);
        self
    }

    /// Invoked with the 0-based `start_line` when a gutter fold disclosure button is pressed.
    pub fn on_fold_toggle<S: 'static>(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.on_fold_toggle = Some(erase_fold_toggle(f));
        self
    }

    /// Customizes accessible labels for gutter fold disclosure buttons.
    ///
    /// Returning `None` or a blank string falls back to [`rune::labels::label`]
    /// ([`rune::Label::ExpandFold`] / [`rune::Label::CollapseFold`]) and then English
    /// (`"Expand fold at line {line}"` / `"Collapse fold at line {line}"`).
    pub fn fold_labels(mut self, f: impl Fn(FoldLabel) -> Option<String> + 'static) -> Self {
        self.fold_labels = Some(Rc::new(f));
        self
    }

    /// Sets domain-neutral [`GutterMarker`]s rendered in leading gutter lanes.
    pub fn markers(mut self, markers: impl IntoIterator<Item = GutterMarker>) -> Self {
        self.markers = markers.into_iter().collect();
        self
    }

    /// Reserves at least `lanes` marker slots (`MARKER_LANE_WIDTH` each) to keep chunked widths stable.
    pub fn gutter_marker_lanes(mut self, lanes: usize) -> Self {
        self.gutter_marker_lanes = lanes;
        self
    }

    /// Invoked when an interactive [`GutterMarker`] is activated; without it, markers render as
    /// non-focusable labeled images.
    pub fn on_marker_press<S: 'static>(mut self, f: impl Fn(&mut S, MarkerEvent, &mut Tx) + 'static) -> Self {
        self.on_marker_press = Some(erase_marker_press(f));
        self
    }

    /// Intercepts primary pointer gestures on the gutter (`Down`, deduplicated `Move`, `Up`, and
    /// `Cancel`).
    ///
    /// Return `true` on [`GutterPhase::Down`] to mark the gesture as claimed (ignored by
    /// standalone gutters; on [`CodeEditor`](super::CodeEditor), suppresses built-in gutter line
    /// selection and focus changes for the entire gesture).
    pub fn on_gutter_press<S: 'static>(
        mut self,
        f: impl Fn(&mut S, GutterEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_gutter_press = Some(erase_gutter_press(f));
        self
    }

    /// Builds the gutter element using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let style = self.style.unwrap_or(k.ty.mono);
        let line_starts = self.line_starts.filter(|s| !s.is_empty());
        let line_count =
            line_starts.map_or_else(|| self.source.bytes().filter(|&b| b == b'\n').count() + 1, <[usize]>::len);
        let fold_map =
            (!self.folds.is_empty()).then(|| FoldMap::new(line_count, &self.folds)).filter(FoldMap::has_folds);
        let byte_map = fold_map
            .as_ref()
            .filter(|fm| fm.has_collapsed())
            .map(|fm| fm.byte_map(self.source, line_starts));
        let display_text = byte_map.as_ref().map_or(Cow::Borrowed(self.source), |bm| bm.display_text(self.source));
        let plan = GutterPlan::build_with_folds(
            self.source,
            &display_text,
            line_count,
            style,
            GutterOptions {
                first_line: self.first_line,
                min_digits: self.digits,
                explicit_width: self.width,
                active_line: self.active_line,
                wrap_width: self.wrap_width,
                wrap_pending: false,
                wrap_anywhere: self.wrap_anywhere,
                line_starts,
                format_numbers: true,
            },
            fold_map.as_ref(),
            byte_map.as_ref(),
        );
        let active_bg = self.active_line.map(|_| active_line_bg(k));
        build_gutter(
            k,
            plan,
            style,
            self.pad_y,
            self.min_inner_height,
            active_bg,
            &[],
            &self.gutter_line_fills,
            self.on_fold_toggle.as_ref(),
            self.fold_labels.as_ref(),
            GutterMarkersConfig {
                markers: &self.markers,
                explicit_lanes: self.gutter_marker_lanes,
                explicit_width: self.width.is_some(),
                key_prefix: None,
                on_press: self.on_marker_press.as_ref(),
            },
            self.on_gutter_press.as_ref(),
            None,
            false,
        )
    }
}
