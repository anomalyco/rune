//! `--inspect-socket` input batches: synthetic `drag_out` sessions, per-window and
//! cross-window event dispatch.

use super::*;

/// Native host presenter to dismiss after [`dispatch_inspect_one_event`] or
/// [`dispatch_inspect_events`] resolves a pending dialog or pop-up menu synthetically.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum InspectDismiss { FileDialog, PopupMenu }

/// Synthetic `drag_out` session carried across events (and across `Kind::SelectWindow` hops)
/// inside one `--inspect-socket` `input` batch when a `drag_out` source crosses its threshold or
/// an in-app drag hands off to `drag_out`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct SyntheticDragOut {
    source_path: String,
    item: rune_transfer::drag_out::DragItem,
    end_sink: rune_transfer::drag_out::DragEnds,
    hovered_window: Option<String>,
    hovered_at: Option<(f32, f32)>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl SyntheticDragOut {
    #[doc(hidden)] pub fn capture(rt: &mut crate::runtime::RuntimeCore) -> Option<Self> {
        let start = rt.take_drag_out()?;
        Some(Self { source_path: start.path, item: start.item, end_sink: rt.drag_end_sink(), hovered_window: None, hovered_at: None })
    }
    #[doc(hidden)] pub fn hovered_window(&self) -> Option<&str> { self.hovered_window.as_deref() }
    #[doc(hidden)] pub fn hovered_at(&self) -> Option<(f32, f32)> { self.hovered_at }

    #[doc(hidden)] pub fn hover(&mut self, rt: &mut crate::runtime::RuntimeCore, window_key: &str, at: (f32, f32)) {
        if point_outside_viewport(rt, at) { self.leave_if_hovered(rt, window_key); return; }
        let (allowed, mods, paths, text) = (self.item.operations(), crate::Mods::default(), self.item.paths(), self.item.plain_text());
        match (!paths.is_empty(), text.is_some()) {
            (true, true) => rt.drag_files_and_text_with_selected(paths.to_vec(), Some(at), mods, allowed, None),
            (true, false) => rt.drag_files_with(paths.to_vec(), Some(at), mods, allowed),
            (false, true) => rt.drag_text_with(Some(at), mods, allowed),
            (false, false) => {}
        }
        self.hovered_window = Some(window_key.to_owned());
        self.hovered_at = Some(at);
    }

    #[doc(hidden)] pub fn leave_if_hovered(&mut self, rt: &mut crate::runtime::RuntimeCore, window_key: &str) -> bool {
        if self.hovered_window.as_deref() == Some(window_key) {
            rt.drag_files_leave();
            self.hovered_window = None;
            self.hovered_at = None;
            return true;
        }
        false
    }

    #[doc(hidden)] pub fn drop_at(mut self, rt: &mut crate::runtime::RuntimeCore, window_key: &str, at: (f32, f32)) {
        if point_outside_viewport(rt, at) {
            self.leave_if_hovered(rt, window_key);
            return self.finish_without_drop(None, rune_transfer::drag_out::DragOutcome::NotAccepted);
        }
        let (allowed, mods, paths, text) = (self.item.operations(), crate::Mods::default(), self.item.paths(), self.item.plain_text());
        let delivered = match (!paths.is_empty(), text) {
            (true, Some(t)) => { rt.drop_files_and_text_with(paths.to_vec(), t, Some(at), mods, allowed, None); true }
            (true, None) => { rt.drop_files_with(paths.to_vec(), Some(at), mods, allowed, None); true }
            (false, Some(t)) => { rt.drop_text_with(t, Some(at), mods, allowed, None); true }
            (false, None) => false,
        };
        let outcome = match delivered.then(|| allowed.resolve(mods)).flatten() {
            Some(rune_transfer::drag_out::DragOperation::Move) => rune_transfer::drag_out::DragOutcome::Moved,
            Some(rune_transfer::drag_out::DragOperation::Link) => rune_transfer::drag_out::DragOutcome::Linked,
            Some(_) => rune_transfer::drag_out::DragOutcome::Copied,
            None => rune_transfer::drag_out::DragOutcome::NotAccepted,
        };
        self.finish_without_drop(None, outcome);
    }

    #[doc(hidden)] pub fn finish_without_drop(mut self, leave_rt: Option<&mut crate::runtime::RuntimeCore>, outcome: rune_transfer::drag_out::DragOutcome) {
        if let Some(rt) = leave_rt { rt.drag_files_leave(); }
        self.hovered_window = None;
        self.hovered_at = None;
        self.end_sink.borrow_mut().push((self.source_path, outcome));
    }
}

/// Clears active cross-window drag hover (both `AppDrag` and [`SyntheticDragOut`]) on the
/// outgoing window when `Kind::SelectWindow` switches targets mid-batch, preserving any globally
/// active drag session. Returns true when the outgoing window needs a redraw.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn leave_window_on_inspect_switch(
    rt: &mut crate::runtime::RuntimeCore,
    window_key: &str,
    active_drag_out: &mut Option<SyntheticDragOut>,
) -> bool {
    let mut dirty = active_drag_out.as_mut().is_some_and(|d| d.leave_if_hovered(rt, window_key));
    if crate::app_drag::is_globally_active() || rt.has_app_drag_hover() || rt.drag_edge_scroll_active() {
        rt.pointer_leave();
        dirty = true;
    }
    dirty
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn resolve_inspect_point(
    rt: &crate::runtime::RuntimeCore,
    ev: &Ev,
    window_key: &str,
    last_down: (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    active_drag_out: Option<&SyntheticDragOut>,
) -> Result<(f32, f32), String> {
    if ev.kind.is_up() && matches!(ev.pos, Pos::Rel(dx, dy) if dx == 0.0 && dy == 0.0) {
        if let Some(drag) = active_drag_out && drag.hovered_window() == Some(window_key) && let Some(pt) = drag.hovered_at() {
            return Ok(pt);
        }
        if crate::app_drag::is_globally_active() && !rt.owns_active_app_drag() && let Some(pt) = rt.pointer() {
            return Ok(pt);
        }
    }
    script_point(rt, ev, last_down, drag_target)
}

/// Dispatches one pointer, keyboard, or runtime input event to `rt`, routing `Move`, `Up`,
/// `PointerLeave`, and `Escape` through an active [`SyntheticDragOut`] when one is in flight, and
/// capturing any newly armed `drag_out_request`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn dispatch_inspect_runtime_event(
    rt: &mut crate::runtime::RuntimeCore,
    driver: &mut dyn crate::runtime::AppDriver,
    idx: usize,
    ev: &Ev,
    window_key: &str,
    last_down: &mut (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    active_drag_out: &mut Option<SyntheticDragOut>,
) -> Result<(), String> {
    if ev.kind.is_down() { *drag_target = None; }
    let at = resolve_inspect_point(rt, ev, window_key, *last_down, drag_target, active_drag_out.as_ref())
        .map_err(|why| format!("event {idx}: {why}"))?;
    if active_drag_out.is_some() {
        match &ev.kind {
            k if k.is_move() => { if let Some(d) = active_drag_out.as_mut() { d.hover(rt, window_key, at); } return Ok(()); }
            Kind::PointerLeave => { if let Some(d) = active_drag_out.as_mut() { d.leave_if_hovered(rt, window_key); } rt.pointer_leave(); return Ok(()); }
            Kind::Up | Kind::PointerWith { step: PointerStep::Up, .. } => { if let Some(d) = active_drag_out.take() { d.drop_at(rt, window_key, at); } *drag_target = None; return Ok(()); }
            Kind::Key(k, _) if k.key == Key::Escape => {
                if let Some(d) = active_drag_out.take() {
                    let leave = (d.hovered_window() == Some(window_key)).then_some(rt);
                    d.finish_without_drop(leave, rune_transfer::drag_out::DragOutcome::Escaped);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    if !script_input(rt, driver, &ev.kind, at) {
        return Err(format!("event {idx}: live inspect socket does not support input event {:?}", ev.kind));
    }
    if active_drag_out.is_none() && let Some(drag) = SyntheticDragOut::capture(rt) {
        *active_drag_out = Some(drag);
    }
    if ev.kind.is_down() { *last_down = at; }
    if ev.kind.is_up() { *drag_target = None; }
    Ok(())
}

/// Dispatches one parsed `--inspect-socket` event (dialogs, pop-up/native menus, or runtime
/// pointer/keyboard input) into a single window without requiring OS focus.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn dispatch_inspect_one_event(
    rt: &mut crate::runtime::RuntimeCore,
    driver: &mut dyn crate::runtime::AppDriver,
    idx: usize,
    ev: &Ev,
    window_key: &str,
    last_down: &mut (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    active_drag_out: &mut Option<SyntheticDragOut>,
    mut fire_menu: impl FnMut(&str) -> Result<(), rune_host::app::shell_hooks::MenuError>,
    mut on_dismiss: impl FnMut(InspectDismiss),
) -> Result<(), String> {
    match &ev.kind {
        Kind::FileDialog(path) => { rt.resolve_file_dialog(path.clone()).map_err(|e| inspect_event_err(idx, "file dialog", &e))?; on_dismiss(InspectDismiss::FileDialog); Ok(()) }
        Kind::FileDialogFiles(paths) => { rt.resolve_file_dialog_files(Some(paths.clone())).map_err(|e| inspect_event_err(idx, "file dialog", &e))?; on_dismiss(InspectDismiss::FileDialog); Ok(()) }
        Kind::FileDialogChoice(choice) => { rt.resolve_file_dialog_choice(Some(choice.clone())).map_err(|e| inspect_event_err(idx, "file dialog", &e))?; on_dismiss(InspectDismiss::FileDialog); Ok(()) }
        Kind::PopupMenu(picked) => { rt.resolve_popup(driver, picked.as_deref()).map_err(|e| inspect_event_err(idx, "pop-up menu", &e))?; on_dismiss(InspectDismiss::PopupMenu); Ok(()) }
        Kind::Menu(item) => fire_menu(item).map_err(|e| inspect_event_err(idx, "menu", &e)),
        _ => dispatch_inspect_runtime_event(rt, driver, idx, ev, window_key, last_down, drag_target, active_drag_out),
    }
}

/// `event {idx}: {what}: {e}` for an `--inspect-socket` event that failed, outlined so each
/// closure-generic dispatcher copy doesn't carry its own formatting code.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn inspect_event_err(idx: usize, what: &str, e: &dyn std::fmt::Display) -> String {
    format!("event {idx}: {what}: {e}")
}

/// Outcome of dispatching an `--inspect-socket` `input` batch across one or more windows.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct InspectInputOutcome {
    #[doc(hidden)] pub dispatched: usize,
    #[doc(hidden)] pub final_idx: usize,
    #[doc(hidden)] pub final_key: String,
    #[doc(hidden)] pub touched: Vec<usize>,
}

/// Multi-window view used by [`dispatch_inspect_window_batch`] so live native hosts and unit tests
/// share cross-window `Kind::SelectWindow`, `AppDrag`, and [`SyntheticDragOut`] dispatch.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub trait InspectWindowSet {
    fn find_window(&self, key: &str) -> Option<usize>;
    fn window_key(&self, idx: usize) -> &str;
    fn available_keys(&self) -> Vec<String>;
    fn with_window_rt<R>(&mut self, idx: usize, f: impl FnOnce(&mut crate::runtime::RuntimeCore) -> R) -> R;
    fn dispatch_one(&mut self, idx: usize, event_idx: usize, ev: &Ev, active_drag_out: &mut Option<SyntheticDragOut>) -> Result<(), String>;
}

/// Cancels any global `AppDrag` session started during a batch that aborted with an error,
/// scheduling its `Cancelled` end callback on the source window's next frame.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn cancel_batch_app_drag(prior: Option<crate::app_drag::AppDragId>) {
    if crate::app_drag::global_id() != prior && let Some(active) = crate::app_drag::take_global() {
        crate::app_drag::push_pending_end(active.source_window, active.id, crate::app_drag::PayloadDragOutcome::Cancelled);
    }
}

/// Dispatches an `--inspect-socket` `input` event sequence across live windows, supporting
/// mid-gesture `Kind::SelectWindow` switches while preserving cross-window `AppDrag` and
/// [`SyntheticDragOut`] state.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn dispatch_inspect_window_batch<W: InspectWindowSet>(
    windows: &mut W,
    initial_idx: usize,
    events: &[Ev],
) -> Result<InspectInputOutcome, (String, Vec<usize>)> {
    let prior_app_drag = crate::app_drag::global_id();
    let (mut cur_idx, mut cur_key) = (initial_idx, windows.window_key(initial_idx).to_owned());
    let (mut dispatched, mut touched, mut active_drag_out) = (0usize, Vec::new(), None);
    let mark = |t: &mut Vec<usize>, i: usize| { if !t.contains(&i) { t.push(i); } };
    let mut err: Option<String> = None;
    for (idx, ev) in events.iter().enumerate() {
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                let Some(next_idx) = windows.find_window(target) else {
                    err = Some(format!("event {idx}: window {target:?} not found (open: {})", windows.available_keys().join(", ")));
                    break;
                };
                if next_idx != cur_idx {
                    if windows.with_window_rt(cur_idx, |rt| leave_window_on_inspect_switch(rt, &cur_key, &mut active_drag_out)) {
                        mark(&mut touched, cur_idx);
                    }
                    cur_idx = next_idx;
                    cur_key = windows.window_key(cur_idx).to_owned();
                }
                continue;
            }
            _ => {}
        }
        if let Err(msg) = windows.dispatch_one(cur_idx, idx, ev, &mut active_drag_out) {
            mark(&mut touched, cur_idx);
            err = Some(msg);
            break;
        }
        mark(&mut touched, cur_idx);
        dispatched += 1;
    }
    if let Some(drag) = active_drag_out.take() {
        if let Some(h_idx) = drag.hovered_window().and_then(|k| windows.find_window(k)) {
            windows.with_window_rt(h_idx, |rt| drag.finish_without_drop(Some(rt), rune_transfer::drag_out::DragOutcome::Cancelled));
            mark(&mut touched, h_idx);
        } else {
            drag.finish_without_drop(None, rune_transfer::drag_out::DragOutcome::Cancelled);
        }
    }
    if err.is_some() {
        cancel_batch_app_drag(prior_app_drag);
    }
    match err {
        Some(msg) => Err((msg, touched)),
        None => Ok(InspectInputOutcome { dispatched, final_idx: cur_idx, final_key: cur_key, touched }),
    }
}

#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct SingleInspectWindow<'a, 'b, F, D> {
    rt: &'a mut crate::runtime::RuntimeCore,
    driver: &'a mut (dyn crate::runtime::AppDriver + 'b),
    window_key: &'a str,
    last_down: &'a mut (f32, f32),
    drag_target: &'a mut Option<(f32, f32)>,
    fire_menu: F,
    on_dismiss: D,
}

impl<F: FnMut(&str) -> Result<(), rune_host::app::shell_hooks::MenuError>, D: FnMut(InspectDismiss)> InspectWindowSet for SingleInspectWindow<'_, '_, F, D> {
    fn find_window(&self, key: &str) -> Option<usize> { (key == self.window_key).then_some(0) }
    fn window_key(&self, _: usize) -> &str { self.window_key }
    fn available_keys(&self) -> Vec<String> { vec![self.window_key.to_owned()] }
    fn with_window_rt<R>(&mut self, _: usize, f: impl FnOnce(&mut crate::runtime::RuntimeCore) -> R) -> R { f(self.rt) }
    fn dispatch_one(&mut self, _: usize, event_idx: usize, ev: &Ev, active_drag_out: &mut Option<SyntheticDragOut>) -> Result<(), String> {
        dispatch_inspect_one_event(self.rt, self.driver, event_idx, ev, self.window_key, self.last_down, self.drag_target, active_drag_out, &mut self.fire_menu, &mut self.on_dismiss)
    }
}

/// Single-window `--inspect-socket` event batch dispatcher.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn dispatch_inspect_events(
    rt: &mut crate::runtime::RuntimeCore,
    driver: &mut dyn crate::runtime::AppDriver,
    events: &[Ev],
    window_key: &str,
    last_down: &mut (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    fire_menu: impl FnMut(&str) -> Result<(), rune_host::app::shell_hooks::MenuError>,
    on_dismiss: impl FnMut(InspectDismiss),
) -> Result<usize, String> {
    let mut single = SingleInspectWindow { rt, driver, window_key, last_down, drag_target, fire_menu, on_dismiss };
    dispatch_inspect_window_batch(&mut single, 0, events).map(|o| o.dispatched).map_err(|(err, _)| err)
}
