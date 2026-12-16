//! Pointer selection in `text_input`: single-click caret placement, click-and-drag character
//! selection, double-click word selection (and word-by-word drag), triple-click line/paragraph
//! selection (and line-by-line drag), and Shift-click selection extension.
//!
//! Word and paragraph boundaries and drag extension share `selectable`'s `Unit`, `unit_at` and
//! `extend`.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::collections::VecDeque;

pub(in crate::runtime) use super::field_lines::{geometry_word_hit, hit_input_geometry, resolve_input_hit};
use super::selectable::Unit;
use super::*;

#[derive(Clone, Copy, Debug)]
enum Step {
    Down { clicks: u8, mods: crate::Mods, direct: bool, touch: bool },
    Drag,
    Cancelled,
}

#[derive(Clone, Copy)]
pub(in crate::runtime) struct Hit {
    pub(in crate::runtime) caret: usize,
    /// The side of `caret` the press was on, where two runs of different direction meet.
    pub(in crate::runtime) side: crate::text::Affinity,
    cluster: usize,
    pub(super) display_cluster: usize,
}

/// Whether the runtime's held press belongs to a text field.
#[derive(Default)]
enum Capture {
    #[default]
    Free,
    /// An input-selection press holds the pointer. `dragging` is the field whose selection its
    /// moves extend, until focus leaves that field or it unmounts; the press stays the field's.
    Held { dragging: Option<String> },
}

#[derive(Default)]
pub(in crate::runtime) struct InputClick {
    /// The run of non-Shift presses on inputs.
    pub(super) presses: press_run::PressRun,
    /// What the press that started the current selection selects by, and the unit range it
    /// began on, which a drag keeps whole. They outlive the press: drag steps it queued still
    /// read them after the release.
    pub(super) unit: Unit,
    pub(super) origin: (usize, usize),
    /// Existing carets snapshotted on an additive multi-caret press (`El::multi_caret_click`),
    /// restored and merged on each drag move so dragging extends only the newly added caret and
    /// dragging back off an earlier caret restores it losslessly.
    pub(super) additive_base: Option<Vec<crate::edit::SavedCaret>>,
    capture: Capture,
    /// Queued press/drag steps paired with `Action::Focus` entries in `Runtime::queue`.
    steps: VecDeque<(String, Step)>,
}

impl InputClick {
    pub(in crate::runtime) fn dragging_path(&self) -> Option<&str> {
        match &self.capture {
            Capture::Held { dragging } => dragging.as_deref(),
            Capture::Free => None,
        }
    }

    /// The runtime's held press is an input-selection press.
    pub(in crate::runtime) fn captured(&self) -> bool { matches!(self.capture, Capture::Held { .. }) }

    pub(in crate::runtime) fn clear(&mut self) {
        self.presses.clear();
        self.additive_base = None;
        self.capture = Capture::Free;
        self.cancel_drag_steps();
    }

    pub(in crate::runtime) fn clear_last(&mut self) {
        self.presses.clear();
    }

    /// Holds an input press without arming selection-extension dragging (used while a press inside
    /// a non-empty selection waits for drag-threshold travel or plain-click release).
    pub(in crate::runtime) fn hold_for_text_drag(&mut self) {
        self.capture = Capture::Held { dragging: None };
    }

    /// Enqueues a single-click `Step::Down` paired with an `Action::Focus` (used when a plain
    /// click inside a selection releases without dragging past threshold).
    pub(in crate::runtime) fn push_down_step(&mut self, path: String, clicks: u8, mods: crate::Mods, direct: bool, touch: bool) {
        self.steps.push_back((path, Step::Down { clicks, mods, direct, touch }));
    }

    /// The field stops following the press: queued drag steps do nothing, and the press keeps
    /// the pointer until it releases.
    pub(in crate::runtime) fn drop_drag(&mut self) {
        self.additive_base = None;
        if let Capture::Held { dragging } = &mut self.capture { *dragging = None; }
        self.cancel_drag_steps();
    }

    /// Queued drag steps stay, paired with their `Action::Focus` entries, but do nothing.
    fn cancel_drag_steps(&mut self) {
        for (_, step) in &mut self.steps {
            if matches!(step, Step::Drag) {
                *step = Step::Cancelled;
            }
        }
    }

    /// The press released: whether it was an input-selection press.
    pub(in crate::runtime) fn end_press(&mut self) -> bool {
        matches!(std::mem::take(&mut self.capture), Capture::Held { .. })
    }

    pub(in crate::runtime) fn on_focus_change(&mut self, focused: Option<&str>) {
        self.presses.keep_on(focused);
        if self.dragging_path().is_some_and(|p| Some(p) != focused) {
            self.drop_drag();
        }
    }
}

impl Hit {
    pub(super) fn from_display(e: &crate::edit::TextEdit, index: usize, side: crate::text::Affinity, before: Option<usize>) -> Self {
        let display_cluster = before.unwrap_or(index);
        let (caret, cluster) = if e.is_secure() {
            let caret = e.model_index_nearest(index);
            (caret, before.map_or(caret, |b| e.model_index_nearest(b)))
        } else {
            let clamp = |idx: usize| e.text.floor_char_boundary(idx.min(e.text.len()));
            if e.preedit().is_some() {
                let map = e.display_map_cow();
                let caret = clamp(map.display_to_model_nearest(index));
                (caret, before.map_or(caret, |b| clamp(map.display_to_model_nearest(b))))
            } else {
                let caret = clamp(e.model_index_nearest(index));
                (caret, before.map_or(caret, |b| clamp(e.model_index_nearest(b))))
            }
        };
        Self { caret, side, cluster, display_cluster }
    }
}

pub(in crate::runtime) fn hit(e: &crate::edit::TextEdit, l: TextFlow<'_>, x: f32, y: f32, s: f32, single: bool) -> Hit {
    let h = (l.height() - 1e-3).max(0.0);
    let ys = if single || x < 0.0 { (y * s).clamp(0.0, h) } else { (y * s).max(0.0) };
    let at = l.hit(x * s, ys);
    Hit::from_display(e, at.index, at.side, at.before)
}

pub(in crate::runtime) fn unit_at(e: &crate::edit::TextEdit, h: Hit, unit: Unit) -> (usize, usize) {
    if unit == Unit::Char {
        let to = e
            .pills()
            .find_map(|(r, _)| (r.start < h.caret && h.caret < r.end).then(|| if h.caret - r.start < r.end - h.caret { r.start } else { r.end }))
            .unwrap_or(h.caret);
        return (to, to);
    }
    if e.is_secure() || (unit == Unit::Paragraph && e.is_single_line()) {
        return (0, e.text.len());
    }
    let pill = e.pills().find_map(|(r, _)| r.contains(&h.cluster).then_some((r.start, r.end)));
    if unit == Unit::Word
        && let Some(p) = pill
    {
        return p;
    }
    if unit == Unit::Word
        && let Some(rep) = e.replacement_at_display(h.display_cluster)
    {
        return (rep.start, rep.end);
    }
    let (mut a, mut b) = if e.has_display_transforms() {
        let disp = e.display_plain();
        let (da, db) = super::selectable::unit_at(&disp, h.display_cluster.min(disp.len()), unit);
        let (ma, mb) = (e.model_index_start(da), e.model_index(db));
        if ma < mb { (ma, mb) } else { (e.model_index(da), e.model_index_start(db)) }
    } else {
        super::selectable::unit_at(&e.text, h.cluster, unit)
    };
    if let Some((ps, pe)) = pill {
        (a, b) = (a.min(ps), b.max(pe));
    }
    for (r, _) in e.pills() {
        if r.start < a && a < r.end {
            a = r.start;
        }
        if r.start < b && b < r.end {
            b = r.end;
        }
    }
    (a, b)
}

#[derive(Clone, Default)]
pub(in crate::runtime) struct ViewEditOverrides {
    pub(in crate::runtime) concealed: Option<Vec<std::ops::Range<usize>>>,
    pub(in crate::runtime) replacements: Option<Vec<(std::ops::Range<usize>, String)>>,
    pub(in crate::runtime) byte_order: Option<bool>,
    pub(in crate::runtime) input_budget: Option<crate::edit::InputBudget>,
    pub(in crate::runtime) return_inserts_newline: Option<bool>,
    pub(in crate::runtime) substitutions: Option<crate::edit::TextSubstitutions>,
    pub(in crate::runtime) text_replacements: Option<std::sync::Arc<[crate::edit::TextReplacement]>>,
    pub(in crate::runtime) quote_style: Option<std::sync::Arc<crate::edit::QuoteStyle>>,
}

impl ViewEditOverrides {
    pub(in crate::runtime) fn from_input(inp: &crate::el::InputSpec) -> Self {
        let suppressed = inp.edit.is_secure()
            || !matches!(inp.input_mode, crate::InputMode::Text | crate::InputMode::Search);
        let substitutions = if suppressed {
            Some(crate::edit::TextSubstitutions::NONE)
        } else {
            inp.substitutions_override
        };
        let active_subs = inp.effective_substitutions(inp.edit.substitutions());
        let text_replacements = if active_subs.text_replacement {
            let sys = crate::spell::user_replacements();
            match (&inp.text_replacements, sys.is_empty()) {
                (Some(custom), true) => Some(std::sync::Arc::clone(custom)),
                (None, false) => Some(
                    sys.into_iter()
                        .map(crate::edit::TextReplacement::from)
                        .collect(),
                ),
                (Some(custom), false) => {
                    let mut merged: Vec<crate::edit::TextReplacement> = custom.to_vec();
                    for (replace, with) in sys {
                        if !merged.iter().any(|e| e.replace == replace) {
                            merged.push(crate::edit::TextReplacement::new(replace, with));
                        }
                    }
                    Some(std::sync::Arc::from(merged))
                }
                (None, true) => None,
            }
        } else {
            None
        };
        let quote_style = if active_subs.smart_quotes && inp.edit.quote_style().is_none() {
            let locale = crate::labels::locale();
            crate::spell::user_quotes(locale.as_deref().unwrap_or("en"))
                .map(|q| std::sync::Arc::new(crate::edit::QuoteStyle::from_quad(q)))
        } else {
            None
        };
        Self {
            concealed: inp.concealed_override.clone(),
            replacements: inp.replacements_override.clone(),
            byte_order: inp.byte_order_override,
            input_budget: inp.input_budget,
            return_inserts_newline: inp.return_inserts_newline_override,
            substitutions,
            text_replacements,
            quote_style,
        }
    }
}

pub(in crate::runtime) struct SavedEditOverrides {
    concealed: Option<Vec<std::ops::Range<usize>>>,
    replacements: Option<Vec<(std::ops::Range<usize>, String)>>,
    byte_order: Option<bool>,
    input_budget: Option<Option<crate::edit::InputBudget>>,
    return_inserts_newline: Option<bool>,
    substitutions: Option<crate::edit::TextSubstitutions>,
    text_replacements: Option<Option<std::sync::Arc<[crate::edit::TextReplacement]>>>,
    quote_style: Option<Option<std::sync::Arc<crate::edit::QuoteStyle>>>,
}

impl SavedEditOverrides {
    pub(in crate::runtime) fn apply(edit: &mut crate::edit::TextEdit, overrides: ViewEditOverrides) -> Self {
        let concealed = overrides.concealed.map(|ranges| {
            let prev = edit.concealed().to_vec();
            edit.set_concealed(ranges);
            prev
        });
        let replacements = overrides.replacements.map(|reps| {
            let prev = edit.replacements().to_vec();
            edit.set_replacements(reps);
            prev
        });
        let byte_order = overrides.byte_order.map(|bo| {
            let prev = edit.is_byte_order();
            edit.set_byte_order(bo);
            prev
        });
        let input_budget = overrides.input_budget.map(|budget| {
            let prev = edit.input_budget();
            edit.set_input_budget(Some(budget));
            prev
        });
        let return_inserts_newline = overrides.return_inserts_newline.map(|on| {
            let prev = edit.return_inserts_newline();
            edit.set_return_inserts_newline(on);
            prev
        });
        let substitutions = overrides.substitutions.map(|subs| {
            let prev = edit.substitutions();
            edit.set_substitutions(subs);
            prev
        });
        let text_replacements = overrides.text_replacements.map(|table| {
            let prev_slice = edit.text_replacements();
            let prev = (!prev_slice.is_empty()).then(|| std::sync::Arc::from(prev_slice));
            edit.set_text_replacements(Some(table));
            prev
        });
        let quote_style = overrides.quote_style.map(|style| {
            let prev = edit.quote_style().cloned().map(std::sync::Arc::new);
            edit.set_quote_style(Some(style));
            prev
        });
        Self {
            concealed,
            replacements,
            byte_order,
            input_budget,
            return_inserts_newline,
            substitutions,
            text_replacements,
            quote_style,
        }
    }

    pub(in crate::runtime) fn is_empty(&self) -> bool {
        self.concealed.is_none()
            && self.replacements.is_none()
            && self.byte_order.is_none()
            && self.input_budget.is_none()
            && self.return_inserts_newline.is_none()
            && self.substitutions.is_none()
            && self.text_replacements.is_none()
            && self.quote_style.is_none()
    }

    pub(in crate::runtime) fn restore(&mut self, edit: &mut crate::edit::TextEdit) {
        if let Some(prev) = self.concealed.take() {
            edit.set_concealed(prev);
        }
        if let Some(prev) = self.replacements.take() {
            edit.set_replacements(prev);
        }
        if let Some(prev) = self.byte_order.take() {
            edit.set_byte_order(prev);
        }
        if let Some(prev) = self.input_budget.take() {
            edit.set_input_budget(prev);
        }
        if let Some(prev) = self.return_inserts_newline.take() {
            edit.set_return_inserts_newline(prev);
        }
        if let Some(prev) = self.substitutions.take() {
            edit.set_substitutions(prev);
        }
        if let Some(prev) = self.text_replacements.take() {
            edit.set_text_replacements(prev);
        }
        if let Some(prev) = self.quote_style.take() {
            edit.set_quote_style(prev);
        }
    }
}

/// Installs view-derived `(concealed, replacements, byte_order)` overrides on a borrowed
/// [`crate::edit::TextEdit`] and restores the saved values unconditionally on drop.
pub(in crate::runtime) struct EditOverrideGuard<'a> {
    edit: &'a mut crate::edit::TextEdit,
    saved: SavedEditOverrides,
}

impl<'a> EditOverrideGuard<'a> {
    pub(in crate::runtime) fn new(edit: &'a mut crate::edit::TextEdit, overrides: ViewEditOverrides) -> Self {
        let saved = SavedEditOverrides::apply(edit, overrides);
        Self { edit, saved }
    }
}

impl std::ops::Deref for EditOverrideGuard<'_> {
    type Target = crate::edit::TextEdit;
    fn deref(&self) -> &Self::Target {
        self.edit
    }
}

impl std::ops::DerefMut for EditOverrideGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.edit
    }
}

impl Drop for EditOverrideGuard<'_> {
    fn drop(&mut self) {
        self.saved.restore(self.edit);
    }
}

/// Restores [`SavedEditOverrides`] through `access(app.states())` on normal completion or unwind.
pub(in crate::runtime) struct StateOverrideGuard<'a> {
    pub(in crate::runtime) app: &'a mut dyn AppDriver,
    pub(in crate::runtime) access: &'a crate::el::EditFn,
    saved: SavedEditOverrides,
}

impl<'a> StateOverrideGuard<'a> {
    pub(in crate::runtime) fn new(
        app: &'a mut dyn AppDriver,
        access: &'a crate::el::EditFn,
        saved: SavedEditOverrides,
    ) -> Self {
        Self { app, access, saved }
    }
}

impl Drop for StateOverrideGuard<'_> {
    fn drop(&mut self) {
        if self.saved.is_empty() {
            return;
        }
        if std::thread::panicking() {
            drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(edit) = (self.access)(self.app.states()) {
                    self.saved.restore(edit);
                }
            })));
        } else if let Some(edit) = (self.access)(self.app.states()) {
            self.saved.restore(edit);
        }
    }
}

impl RuntimeCore {
    /// Window point `(x, y)` in text field `i`'s layout points, using the same `text_x` origin and
    /// single-line horizontal scroll rule as paint (`links::origin`).
    pub(in crate::runtime) fn input_text_point(&self, i: usize, x: f32, y: f32) -> Option<[f32; 2]> {
        let n = &self.tree.nodes[i];
        let (inp, spec, laid) = (n.input.as_deref()?, n.text_spec()?, n.text_layout()?);
        let flow = laid.view();
        let s = self.env.scale;
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.nodes.len();
        let (rect, ux, uy) = if valid { self.unturned_box_and_point(i, x, y) } else { (n.target, x, y) };
        let z = if valid { self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4) } else { 1.0 };
        let [mut ox, oy] = links::origin(self.tree.tables.node_inset(n), spec, flow, rect, s, z);
        if inp.single_line {
            ox -= self.edit.single_line_scroll(&n.path) * z;
        }
        Some([(ux - ox) / z, (uy - oy) / z])
    }

    /// Whether dragging from `from` to `to` in text field `i` selects a non-empty range.
    pub(in crate::runtime) fn input_drag_selects(&self, i: usize, from: (f32, f32), to: (f32, f32)) -> bool {
        if from == to { return false; }
        let Some(inp) = self.tree.nodes[i].input.as_deref() else { return false };
        let (Some(ha), Some(hb)) = (
            self.input_hit_at(i, &inp.edit, from.0, from.1, inp.single_line),
            self.input_hit_at(i, &inp.edit, to.0, to.1, inp.single_line),
        ) else { return false };
        unit_at(&inp.edit, ha, Unit::Char) != unit_at(&inp.edit, hb, Unit::Char)
    }

    /// Whether text field node `i` shows `Cursor::Pointer` at window point `(x, y)` (over an
    /// `on_link` link or an `on_pill_press` pill chip when not dragging a selection).
    pub(in crate::runtime) fn input_pointer_cursor(&self, i: usize, x: f32, y: f32) -> bool {
        let Some(inp) = self.tree.nodes[i].input.as_deref() else { return false };
        let input_link = self.tree.nodes[i].text().is_some_and(|t| t.cold.on_link.is_some())
            && !self.is_additive_multi_caret_down(i, false)
            && (!self.edit.input_click.captured()
                || self.pointer.press_held().is_some_and(|h| !h.moved && h.link.is_some()))
            && self.link_at(i, x, y).is_some();
        if input_link {
            return true;
        }
        inp.on_pill_press.is_some()
            && !self.tree.nodes[i].a11y.disabled
            && !self.kbd.held_mods.shift
            && (self.edit.input_click.dragging_path().is_none()
                || self.pointer.press_held().is_some_and(|h| !h.moved))
            && self.input_pill_at(i, x, y).is_some()
    }

    /// A mouse press at (x, y) on text field `ji`, down at `down_at`; `second` when it's the
    /// second of a double press; `link` when the press landed on a link in `ji`'s own text;
    /// `direct` when the press landed directly on `ji` rather than an outer `role="textbox"` wrapper.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn input_down_impl(&mut self, ji: usize, (x, y): (f32, f32), down_at: f64, second: bool, link: Option<usize>, direct: bool, activation: Option<crate::PressActivation>) {
        let shift = self.kbd.held_mods.shift;
        let additive = self.is_additive_multi_caret_down(ji, false);
        let clicks = self.record_input_clicks(ji, (x, y), shift, false);
        if self.try_arm_text_drag(ji, (x, y), direct, clicks, shift, additive) {
            self.edit.input_click.hold_for_text_drag();
            self.edit.caret_blink.activity();
            let link = link.filter(|_| !shift && !additive && clicks == 1);
            self.hold_input_press(ji, (x, y), down_at, second, link, u32::from(clicks), false, activation);
            return;
        }
        self.edit.text_drag.cancel();
        self.queue_input_focus_step_with(ji, (x, y), direct, false, clicks);
        let link = link.filter(|_| !shift && !additive && clicks == 1);
        self.hold_input_press(ji, (x, y), down_at, second, link, u32::from(clicks), false, activation);
    }

    /// Touch down on text field `ji`: holds the press for active feedback and link tracking
    /// without moving focus, caret or selection until the finger lifts as a tap.
    pub(in crate::runtime) fn input_touch_down_impl(&mut self, ji: usize, (x, y): (f32, f32), down_at: f64, second: bool, link: Option<usize>) {
        self.hold_input_press(ji, (x, y), down_at, second, link, 1, true, None);
    }

    /// Touch tap-up on text field `ji`: focuses it and places its caret or word/line selection.
    pub(in crate::runtime) fn input_tap_up(&mut self, ji: usize, (x, y): (f32, f32), direct: bool) {
        self.edit.bump_touch_selection_rev();
        let shift = self.kbd.held_mods.shift;
        let clicks = self.queue_input_focus_step(ji, (x, y), direct, true);
        if shift || clicks > 1 {
            self.pointer.clear_press_link();
        }
    }

    fn record_input_clicks(&mut self, ji: usize, (x, y): (f32, f32), shift: bool, touch: bool) -> u8 {
        let now = self.now_clock();
        let path = self.tree.nodes[ji].path.clone();
        if shift {
            self.edit.input_click.presses.clear();
            1
        } else {
            self.edit.input_click.presses.press(&path, now, (x, y), self.double_click_interval, touch).min(3) as u8
        }
    }

    fn queue_input_focus_step(&mut self, ji: usize, (x, y): (f32, f32), direct: bool, touch: bool) -> u8 {
        let shift = self.kbd.held_mods.shift;
        let clicks = self.record_input_clicks(ji, (x, y), shift, touch);
        self.queue_input_focus_step_with(ji, (x, y), direct, touch, clicks);
        clicks
    }

    fn queue_input_focus_step_with(&mut self, ji: usize, (x, y): (f32, f32), direct: bool, touch: bool, clicks: u8) {
        let mods = self.kbd.held_mods;
        let path = self.tree.nodes[ji].path.clone();
        self.edit.input_click.capture = Capture::Held { dragging: Some(path.to_string()) };
        self.edit.caret_blink.activity();
        self.edit.input_click.steps.push_back((path.to_string(), Step::Down { clicks, mods, direct, touch }));
        self.frame.queue.push(Action::Focus(path.to_string(), x, y));
    }

    #[allow(clippy::too_many_arguments)]
    fn hold_input_press(&mut self, ji: usize, (x, y): (f32, f32), down_at: f64, second: bool, link: Option<usize>, clicks: u32, touch: bool, activation: Option<crate::PressActivation>) {
        // Its text drew scaled or rotated with its box: `down_drag` maps the press back to the
        // rest layout.
        let jn = &self.tree.nodes[ji];
        let path = jn.path.clone();
        let click_slop = jn.handlers.click_slop.filter(|_| !touch);
        let d = self.down_drag(ji, x, y, clicks, touch);
        let mut held = capture::Held::new(path.to_string(), d, crate::PointerButton::Primary, (x, y), down_at, second, None).on_link(link).activation(activation).velocity(self.start_drag_velocity(touch));
        held.click_slop = click_slop;
        held.touch = touch;
        self.pointer.hold_press(held);
        self.begin_pressing_observer();
    }

    /// Focuses text field `ji` with its caret at (x, y), as a single click does, but holds no
    /// press: nothing drags from it (Linux's middle-click paste, `primary_selection.rs`).
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(in crate::runtime) fn place_caret(&mut self, ji: usize, x: f32, y: f32) {
        let path = self.tree.nodes[ji].path.clone();
        self.edit.input_click.presses.clear();
        self.edit.input_click.steps.push_back((path.to_string(), Step::Down { clicks: 1, mods: crate::Mods::default(), direct: false, touch: false }));
        self.frame.queue.push(Action::Focus(path.to_string(), x, y));
    }

    pub(in crate::runtime) fn input_drag_impl(&mut self, x: f32, y: f32, drag_move: bool) {
        if !drag_move {
            return;
        }
        let Some(path) = self.edit.input_click.dragging_path().map(str::to_owned) else { return };
        if self.pointer.press_held().is_some_and(|h| !h.within_slop((x, y))) {
            self.edit.input_click.presses.clear();
        }
        if self.tree.find_path(&path, |i| !self.subtree_exiting(i) && self.tree.nodes[i].input.is_some()).is_none() {
            self.edit.drop_input_drag();
            return;
        }
        self.edit.input_click.steps.push_back((path.clone(), Step::Drag));
        self.frame.queue.push(Action::Focus(path, x, y));
    }

    fn build_input_press(&self, i: usize, x: f32, y: f32, mods: crate::Mods, clicks: u32, touch: bool) -> crate::InputPress {
        let pointer = self.pointer_event(i, x, y).with_touch(touch);
        let n = &self.tree.nodes[i];
        let (offset, glyph_offset) = if n.is_secure() || !x.is_finite() || !y.is_finite() {
            (None, None)
        } else if let Some(inp) = n.input.as_deref() {
            if let Some((lines, [gx, gy])) = inp.geometry.as_deref().zip(self.input_geometry_point(i, x, y))
                && let Some(h) = super::field_lines::hit_input_geometry(&inp.edit, lines, gx, gy)
            {
                (Some(h.caret), super::field_lines::geometry_glyph_offset(&inp.edit, lines, gx, gy))
            } else if let (Some(laid), Some([tx, ty])) = (n.text_layout(), self.input_text_point(i, x, y)) {
                let flow = laid.view();
                let s = self.env.scale;
                let h = hit(&inp.edit, flow, tx, ty, s, inp.single_line);
                let glyph = n
                    .text()
                    .and_then(|spec| super::additive::input_glyph_offset(&inp.edit, spec.display_str(Some(inp)), flow, h, tx, ty, s));
                (Some(h.caret), glyph)
            } else { (None, None) }
        } else { (None, None) };
        crate::InputPress::new(crate::PointerPress { x, y }, pointer, offset, glyph_offset, mods, clicks)
    }

    pub(in crate::runtime) fn focus_input_impl(&mut self, app: &mut dyn AppDriver, path: String, x: f32, y: f32, one: &mut Tx) -> bool {
        let step = if self.edit.input_click.steps.front().is_some_and(|(p, _)| *p == path) {
            self.edit.input_click.steps.pop_front().unwrap().1
        } else {
            Step::Down { clicks: 1, mods: crate::Mods::default(), direct: false, touch: false }
        };
        if matches!(step, Step::Cancelled) {
            return false;
        }
        let Some(i) = self.node_index(&path) else {
            self.edit.drop_input_drag();
            return false;
        };
        if self.node_disabled(i) {
            self.edit.drop_input_drag();
            if matches!(step, Step::Down { .. }) && self.can_focus(i) {
                self.set_focus(app, Some(path), false);
                one.commit = one.commit.instant();
                one.local_only = true;
                return true;
            }
            return false;
        }
        if let Step::Down { mods, direct: true, .. } = step
            && !mods.shift
            && self.allowed(i)
            && let Some(f) = self.tree.nodes[i].input.as_deref().and_then(|inp| inp.on_pill_press.clone())
            && let Some(pill_id) = self.input_pill_at(i, x, y)
            && Tx::took(f(app.states(), &pill_id, crate::PointerPress { x, y }, one), one)
        {
            log_event!(self, "pill press {path}");
            self.edit.input_click.presses.clear();
            self.edit.drop_input_drag();
            self.pointer.clear_press_link();
            return true;
        }
        if let Step::Down { clicks, mods, direct: true, touch } = step
            && self.allowed(i)
            && let Some(f) = self.tree.nodes[i].input.as_deref().and_then(|inp| inp.on_input_press.clone())
        {
            let live = match self.tree.nodes[i].input.as_deref().and_then(|inp| inp.access.clone()) {
                Some(access) => match access(app.states()) {
                    Some(e) => e.preedit().is_some(),
                    None => { self.edit.drop_input_drag(); return false; }
                },
                None => false,
            };
            let composing = live || self.tree.nodes[i].input.as_deref().is_some_and(|inp| inp.edit.preedit().is_some());
            if !composing {
                let press = self.build_input_press(i, x, y, mods, u32::from(clicks), touch);
                let prev_mods = std::mem::replace(&mut one.mods, mods);
                let claimed = Tx::took(f(app.states(), &press, one), one);
                one.mods = prev_mods;
                if claimed {
                    log_event!(self, "input press {path}");
                    self.edit.input_click.presses.clear();
                    self.edit.drop_input_drag();
                    self.pointer.clear_press_link();
                    return true;
                }
            }
        }
        let selection_change = self.tree.nodes[i].input.as_ref().and_then(|inp| inp.selection_change.clone());
        let Some(access) = self.tree.nodes[i].input.as_ref().and_then(|inp| inp.access.clone()) else {
            self.edit.drop_input_drag();
            return false;
        };
        let single = self.tree.nodes[i].input.as_ref().is_some_and(|inp| inp.single_line);
        let overrides = self.tree.nodes[i].input.as_deref().map(ViewEditOverrides::from_input).unwrap_or_default();
        let geometry = self.tree.nodes[i].input.as_deref().and_then(|inp| inp.geometry.clone());
        let geom_point = geometry.as_ref().and_then(|_| self.input_geometry_point(i, x, y));
        let layout = self.tree.nodes[i].text_layout().cloned();
        let point = self.input_text_point(i, x, y);
        let s = self.env.scale;
        let node_is_secure = self.tree.node_is_secure(i);
        match step {
            Step::Down { clicks, mods, touch, .. } => {
                let was_composing = match access(app.states()) {
                    Some(e) => e.preedit().is_some(),
                    None => {
                        self.edit.drop_input_drag();
                        return false;
                    }
                } || self.tree.nodes[i].input.as_deref().is_some_and(|inp| inp.edit.preedit().is_some());
                let mode = self.tree.nodes[i]
                    .input
                    .as_deref()
                    .map_or(crate::MultiCaretClick::Off, |inp| inp.multi_caret_click);
                let platform = self.kbd.key_platform;
                let trailing_space = self.trailing_space_on_double_click_for(i);
                self.set_focus(app, Some(path), false);
                if touch
                    && !self.is_node_read_only(i)
                    && self.tree.nodes[i].input.as_deref().is_some_and(|inp| inp.input_mode != crate::InputMode::None)
                {
                    self.edit.field_tap = true;
                }
                // A press mid-composition writes it into the text first, as a browser's field
                // does, then puts the caret where it landed: the layout it hits already shows
                // the composition in place.
                self.finish_ime_before_edit(app, one);
                let mut drop_drag = false;
                let changed_sel = {
                    let Some(e) = access(app.states()) else {
                        self.edit.drop_input_drag();
                        return false;
                    };
                    e.set_single_line(single);
                    e.break_history_group();
                    e.clear_typing_style();
                    if e.preedit().is_some() {
                        self.edit.clear_input_click();
                        one.commit = one.commit.instant();
                        return true;
                    }
                    let before = e.carets();
                    {
                        let mut e = EditOverrideGuard::new(e, overrides);
                        if let Some(h) = super::field_lines::resolve_input_hit(&e, geometry.as_deref().zip(geom_point), layout.as_ref().zip(point), s, single) {
                            drop_drag = super::additive::apply_down_selection(
                                &mut self.edit.input_click,
                                &mut e,
                                h,
                                super::additive::DownSelectionArgs {
                                    clicks, mods, touch, was_composing, node_is_secure,
                                    mode, platform, trailing_space,
                                },
                            );
                        } else {
                            self.edit.input_click.additive_base = None;
                        }
                    }
                    e.carets() != before
                };
                if drop_drag {
                    self.edit.drop_input_drag();
                }
                if changed_sel && let Some(selection_change) = selection_change {
                    selection_change(app.states(), one);
                }
                one.commit = one.commit.instant();
                true
            }
            Step::Drag => {
                if self.kbd.focus.path() != Some(path.as_str()) {
                    self.edit.drop_input_drag();
                    return false;
                }
                let changed_sel = {
                    let Some(e) = access(app.states()) else {
                        self.edit.drop_input_drag();
                        return false;
                    };
                    e.set_single_line(single);
                    if e.preedit().is_some() {
                        self.edit.clear_input_click();
                        return false;
                    }
                    let before = e.carets();
                    {
                        let mut e = EditOverrideGuard::new(e, overrides);
                        let Some(h) = super::field_lines::resolve_input_hit(&e, geometry.as_deref().zip(geom_point), layout.as_ref().zip(point), s, single) else { return false };
                        super::additive::apply_drag_selection(&self.edit.input_click, &mut e, h, node_is_secure);
                    }
                    if e.carets() == before {
                        return false;
                    }
                    e.break_history_group();
                    true
                };
                if changed_sel && let Some(selection_change) = selection_change {
                    selection_change(app.states(), one);
                }
                one.commit = one.commit.instant();
                true
            }
            Step::Cancelled => false,
        }
    }
}

#[cfg(test)]
#[path = "../input_click_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "input_press_tests.rs"]
mod input_press_tests;
