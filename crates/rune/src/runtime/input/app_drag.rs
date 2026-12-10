//! In-app payload drag-and-drop state machine and runtime dispatch.
//!
//! Lifecycle: `Idle` -> `Pending` (primary press on an `app_drag` source) -> `Dragging` (pointer
//! crossed `drag_threshold` and source yielded `Some(DragPayload)`) -> `Idle` (dropped,
//! cancelled, escaped, or completed remotely in another window).

use crate::app_drag::{
    ActiveAppDrag, AppDragId, AppDragWindowId, DragPayload, PayloadDragEndFn,
    PayloadDragOutcome, PayloadHover, PayloadHoverFn, PayloadHoverPhase,
};
use crate::machine::Effects;

use super::*;
mod handoff;

/// Explicit lifecycle state machine for an in-app payload drag owned by one window.
#[derive(Clone, Debug, Default)]
pub(crate) enum AppDragPhase {
    /// No in-app drag is armed or active from this window.
    #[default]
    Idle,
    /// Primary press landed on an `app_drag` source; waiting to cross `threshold`.
    Pending {
        path: String,
        origin: (f32, f32),
        threshold: f32,
    },
    /// Threshold crossed; payload drag session `id` is published in the process-global slot.
    Dragging {
        id: AppDragId,
        source_path: String,
        payload: DragPayload,
        source_window: AppDragWindowId,
    },
}

/// Events driving [`step_app_drag`].
#[derive(Clone, Debug)]
pub(crate) enum AppDragEvent {
    /// Primary press landed on an `app_drag` source at `origin`.
    Arm { path: String, origin: (f32, f32), threshold: f32 },
    /// Pointer moved while armed.
    Move { at: (f32, f32) },
    /// Source element returned `Some(payload)` after crossing threshold.
    Started { id: AppDragId, payload: DragPayload, source_window: AppDragWindowId },
    /// Source element declined (`None`) or unmounted before starting.
    Declined,
    /// Primary button released in this window.
    Release,
    /// User pressed Escape.
    Escape,
    /// Cancelled externally (new press, focus/modal cancel, `cancel_pointer`, stage clear).
    Cancel,
    /// Handed off cleanly to an OS `drag_out` session.
    Handoff,
    /// Another window finished session `id` with `outcome`.
    RemoteFinished { id: AppDragId, outcome: PayloadDragOutcome },
}

/// Side effects emitted by [`step_app_drag`].
#[derive(Clone, Debug)]
pub(crate) enum AppDragEffect {
    /// Ask the runtime to evaluate the source element's payload builder at `path`.
    RequestStart { path: String },
    /// Drag session started: notify `on_payload_drag_start`.
    NotifyStart { source_path: String, payload: DragPayload },
    /// Release arrived in this window while dragging: resolve drop locally.
    ResolveLocalDrop { id: AppDragId, source_path: String, payload: DragPayload },
    /// Drag ended without a local drop (escaped, cancelled, or finished remotely).
    Finish { id: AppDragId, source_path: String, outcome: PayloadDragOutcome },
}

/// Pure transition function for an in-app payload drag owned by one window.
pub(crate) fn step_app_drag(
    state: &mut AppDragPhase,
    event: AppDragEvent,
) -> Effects<AppDragEffect> {
    match (std::mem::take(state), event) {
        (
            AppDragPhase::Dragging { id, source_path, .. },
            AppDragEvent::Arm { path, origin, threshold },
        ) => {
            *state = AppDragPhase::Pending { path, origin, threshold };
            Effects::one(AppDragEffect::Finish {
                id,
                source_path,
                outcome: PayloadDragOutcome::Cancelled,
            })
        }
        (_, AppDragEvent::Arm { path, origin, threshold }) => {
            *state = AppDragPhase::Pending { path, origin, threshold };
            Effects::none()
        }
        (AppDragPhase::Pending { path, origin, threshold }, AppDragEvent::Move { at }) => {
            let crossed = crate::drag_out::past_threshold(origin, at, threshold);
            let req = crossed.then(|| AppDragEffect::RequestStart { path: path.clone() });
            *state = AppDragPhase::Pending { path, origin, threshold };
            match req {
                Some(e) => Effects::one(e),
                None => Effects::none(),
            }
        }
        (
            AppDragPhase::Pending { path, .. },
            AppDragEvent::Started { id, payload, source_window },
        ) => {
            *state = AppDragPhase::Dragging {
                id,
                source_path: path.clone(),
                payload: payload.clone(),
                source_window,
            };
            Effects::one(AppDragEffect::NotifyStart { source_path: path, payload })
        }
        (
            AppDragPhase::Pending { .. },
            AppDragEvent::Declined | AppDragEvent::Release | AppDragEvent::Escape | AppDragEvent::Cancel | AppDragEvent::Handoff,
        ) => { *state = AppDragPhase::Idle; Effects::none() }
        (AppDragPhase::Dragging { id, source_path, payload, .. }, AppDragEvent::Release) => {
            *state = AppDragPhase::Idle;
            Effects::one(AppDragEffect::ResolveLocalDrop { id, source_path, payload })
        }
        (AppDragPhase::Dragging { id, source_path, .. }, AppDragEvent::Escape) => {
            *state = AppDragPhase::Idle;
            Effects::one(AppDragEffect::Finish { id, source_path, outcome: PayloadDragOutcome::Escaped })
        }
        (AppDragPhase::Dragging { id, source_path, .. }, AppDragEvent::Cancel) => {
            *state = AppDragPhase::Idle;
            Effects::one(AppDragEffect::Finish { id, source_path, outcome: PayloadDragOutcome::Cancelled })
        }
        (AppDragPhase::Dragging { id, source_path, .. }, AppDragEvent::Handoff) => {
            *state = AppDragPhase::Idle;
            Effects::one(AppDragEffect::Finish { id, source_path, outcome: PayloadDragOutcome::HandedOff })
        }
        (
            AppDragPhase::Dragging { id, source_path, .. },
            AppDragEvent::RemoteFinished { id: done_id, outcome },
        ) if id == done_id => {
            *state = AppDragPhase::Idle;
            Effects::one(AppDragEffect::Finish { id, source_path, outcome })
        }
        (prev, _) => {
            *state = prev;
            Effects::none()
        }
    }
}

/// Queued in-app drag actions drained on the next frame.
pub(in crate::runtime) enum AppDragAction {
    Start {
        path: String,
        payload: DragPayload,
    },
    HoverMove {
        id: AppDragId,
        payload: DragPayload,
        at: (f32, f32),
    },
    HoverLeave,
    Drop {
        id: AppDragId,
        payload: DragPayload,
        at: (f32, f32),
        outside: bool,
        screen: Option<(i32, i32)>,
        source_window: AppDragWindowId,
        source_path: String,
    },
    End {
        path: String,
        outcome: PayloadDragOutcome,
    },
}

/// Currently hovered in-app drop target in this window, with a fallback handler so `Leave` still
/// fires if the target unmounts mid-drag.
struct HoveredAppDrop {
    path: String,
    id: AppDragId,
    payload: DragPayload,
    on_hover: Option<PayloadHoverFn>,
}

/// Per-window in-app drag state owned by [`capture::PointerState`].
pub(in crate::runtime) struct AppDragState {
    window_id: AppDragWindowId,
    phase: AppDragPhase,
    end_handler: Option<PayloadDragEndFn>,
    hovered: Option<HoveredAppDrop>,
    handoff: Option<handoff::DualDragOut>,
    fallbacks: handoff::HandoffFallbacks,
    pub(in crate::runtime) preview: super::paint::build::drag_preview::AppDragPreviewState,
}

impl AppDragState {
    pub(in crate::runtime) fn new() -> Self {
        Self {
            window_id: crate::app_drag::alloc_window_id(),
            phase: AppDragPhase::Idle,
            end_handler: None,
            hovered: None,
            handoff: None,
            fallbacks: Default::default(),
            preview: Default::default(),
        }
    }

    #[inline] pub(in crate::runtime) fn is_idle(&self) -> bool { matches!(self.phase, AppDragPhase::Idle) }
    #[inline] pub(in crate::runtime) fn is_pending(&self) -> bool { matches!(self.phase, AppDragPhase::Pending { .. }) }
    #[inline] pub(in crate::runtime) fn pending_path(&self) -> Option<&str> { match &self.phase { AppDragPhase::Pending { path, .. } => Some(path), _ => None } }
    #[inline] pub(in crate::runtime) fn owns_active(&self) -> bool { matches!(&self.phase, AppDragPhase::Dragging { id, .. } if crate::app_drag::is_global_id(*id)) }
    #[inline] pub(in crate::runtime) fn has_hover(&self) -> bool { self.hovered.is_some() }

    pub(in crate::runtime) fn rebind_path(&mut self, old: &str, next: &str) {
        if let AppDragPhase::Pending { path, .. } = &mut self.phase
            && path == old
        {
            *path = next.to_owned();
        }
    }

    pub(in crate::runtime) fn clear_for_stage(&mut self) {
        if let AppDragPhase::Dragging { id, source_window, .. } = &self.phase {
            crate::app_drag::clear_global_if_owner(*source_window, *id);
        }
        crate::app_drag::clear_pending_ends_for(self.window_id);
        self.phase = AppDragPhase::Idle;
        self.end_handler = None;
        self.hovered = None;
        self.handoff = None;
        self.fallbacks.clear();
        self.preview.clear_all();
    }
}

impl Drop for AppDragState {
    fn drop(&mut self) {
        if let AppDragPhase::Dragging { id, source_window, .. } = &self.phase {
            crate::app_drag::clear_global_if_owner(*source_window, *id);
        }
        crate::app_drag::clear_pending_ends_for(self.window_id);
    }
}

impl RuntimeCore {
    /// Arms a pending in-app drag on primary press-down over an `app_drag` source element.
    pub(super) fn arm_app_drag(&mut self, path: String, origin: (f32, f32), threshold: f32) {
        let armed_rect = self.live_index(&path).and_then(|i| self.source_drag_rect(i));
        self.pointer.app_drag.preview.note_armed_rect(armed_rect);
        let effects = step_app_drag(
            &mut self.pointer.app_drag.phase,
            AppDragEvent::Arm { path, origin, threshold },
        );
        for effect in effects {
            if let AppDragEffect::Finish { id, source_path, outcome } = effect {
                crate::app_drag::clear_global_if_owner(self.pointer.app_drag.window_id, id);
                self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::End {
                    path: source_path,
                    outcome,
                })));
            }
        }
    }

    /// Advances a `Pending` in-app drag on pointer movement. Returns `true` if the drag crossed
    /// `drag_threshold` and started (claiming the press).
    pub(super) fn step_pending_app_drag(
        &mut self,
        app: &dyn ViewDriver,
        at: (f32, f32),
    ) -> bool {
        if !self.pointer.app_drag.is_pending() {
            return false;
        }
        let effects = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Move { at });
        let mut started = false;
        for effect in effects {
            if let AppDragEffect::RequestStart { path } = effect {
                started |= self.try_start_app_drag(app, &path, at);
            }
        }
        started
    }

    pub(super) fn try_start_app_drag(&mut self, app: &dyn ViewDriver, path: &str, at: (f32, f32)) -> bool {
        let Some(i) = self.live_index(path).filter(|&i| self.allowed(i) && !self.node_disabled(i)) else {
            let _ = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Declined);
            return false;
        };
        let Some(spec) = self.tree.nodes[i].handlers.app_drag.as_deref().cloned() else {
            let _ = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Declined);
            return false;
        };
        let Some(payload) = spec.payload.as_ref().and_then(|f| f(app.states_ref())) else {
            let _ = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Declined);
            return false;
        };
        let origin = match self.pointer.app_drag.phase { AppDragPhase::Pending { origin, .. } => origin, _ => at };
        let (grab_offset, source_size, prepared) = self.init_app_drag_preview(i, origin, &spec);
        let handoff = self.capture_app_drag_handoff(i, origin, grab_offset);
        let can_drag_out = handoff.has_drag_out();
        let (id, source_window) = (crate::app_drag::alloc_drag_id(), self.pointer.app_drag.window_id);
        crate::app_drag::publish_global(ActiveAppDrag {
            id, payload: payload.clone(), preview: spec.preview, source_window,
            source_path: path.to_owned(), grab_offset, source_size, can_drag_out, prepared,
        });
        self.pointer.app_drag.handoff = Some(handoff);
        self.pointer.app_drag.end_handler = spec.on_end;
        let effects = step_app_drag(
            &mut self.pointer.app_drag.phase,
            AppDragEvent::Started { id, payload: payload.clone(), source_window },
        );
        self.drop_press();
        for effect in effects {
            if let AppDragEffect::NotifyStart { source_path, payload } = effect {
                self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::Start {
                    path: source_path,
                    payload,
                })));
            }
        }
        self.queue_app_drag_hover_move(id, payload, at);
        self.drag_edge_scroll_moved(at.0, at.1);
        true
    }

    /// Routes pointer motion over this window while an in-app drag is globally active (same
    /// window or cross-window).
    pub(super) fn app_drag_pointer_move(&mut self, x: f32, y: f32) {
        self.pointer.app_drag.preview.set_pointer_left(false);
        let Some(active) = crate::app_drag::peek_global() else { return };
        self.queue_app_drag_hover_move(active.id, active.payload, (x, y));
    }

    pub(in crate::runtime) fn queue_app_drag_hover_move(&mut self, id: AppDragId, payload: DragPayload, at: (f32, f32)) {
        if let Some(Action::AppDrag(ev)) = self.frame.queue.last_mut()
            && let AppDragAction::HoverMove { id: prev_id, at: prev_at, .. } = &mut **ev
            && *prev_id == id
        {
            *prev_at = at;
            return;
        }
        self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::HoverMove { id, payload, at })));
    }

    /// Pointer left this window: clear any hovered in-app drop target here without cancelling the
    /// active cross-window drag session.
    pub(super) fn app_drag_pointer_leave(&mut self) {
        self.stop_drag_edge_scroll();
        self.pointer.app_drag.preview.set_pointer_left(true);
        self.frame.queue.retain(|a| {
            !matches!(a, Action::AppDrag(ev) if matches!(**ev, AppDragAction::HoverMove { .. }))
        });
        if self.pointer.app_drag.has_hover()
            && !matches!(
                self.frame.queue.last_mut(),
                Some(Action::AppDrag(ev)) if matches!(**ev, AppDragAction::HoverLeave)
            )
        {
            self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::HoverLeave)));
        }
    }

    /// Handles primary button release while an in-app drag is pending or globally active.
    /// Returns `true` if release was consumed by an active drag (preventing ordinary `on_press`).
    pub(super) fn finish_app_drag_on_up(&mut self, x: f32, y: f32) -> bool {
        if self.pointer.app_drag.is_pending() {
            let _ = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Release);
            return false;
        }
        self.stop_drag_edge_scroll();
        let outside = !self.in_viewport(x, y);
        let screen = outside.then(|| self.screen_at(x, y)).flatten();
        if let AppDragPhase::Dragging { id, .. } = &self.pointer.app_drag.phase {
            let id = *id;
            if crate::app_drag::take_global_if_id(id).is_some() {
                self.pointer.app_drag.handoff = None;
                let effects = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Release);
                for effect in effects {
                    if let AppDragEffect::ResolveLocalDrop { id, source_path, payload } = effect {
                        self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::Drop {
                            id,
                            payload,
                            at: (x, y),
                            outside,
                            screen,
                            source_window: self.pointer.app_drag.window_id,
                            source_path,
                        })));
                    }
                }
            }
            return true;
        }
        if let Some(active) = crate::app_drag::take_global() {
            self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::Drop {
                id: active.id,
                payload: active.payload,
                at: (x, y),
                outside,
                screen,
                source_window: active.source_window,
                source_path: active.source_path,
            })));
            return true;
        }
        false
    }

    /// Cancels an active in-app drag (via Escape, `cancel_pointer`, modal open, or new press).
    /// Returns `true` if an active drag was cancelled (and consumed Escape).
    pub(super) fn cancel_app_drag_with(&mut self, escaped: bool) -> bool {
        if self.pointer.app_drag.is_pending() {
            if !escaped {
                let _ = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Cancel);
            }
            return false;
        }
        if let AppDragPhase::Dragging { id, .. } = &self.pointer.app_drag.phase {
            let id = *id;
            let cleared = crate::app_drag::clear_global_if_owner(self.pointer.app_drag.window_id, id);
            if !cleared {
                self.app_drag_pointer_leave();
                return false;
            }
            self.pointer.app_drag.handoff = None;
            let event = if escaped { AppDragEvent::Escape } else { AppDragEvent::Cancel };
            let effects = step_app_drag(&mut self.pointer.app_drag.phase, event);
            self.app_drag_pointer_leave();
            for effect in effects {
                if let AppDragEffect::Finish { id: _, source_path, outcome } = effect {
                    self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::End {
                        path: source_path,
                        outcome,
                    })));
                }
            }
            return true;
        }
        if escaped && let Some(active) = crate::app_drag::take_global() {
            self.app_drag_pointer_leave();
            crate::app_drag::push_pending_end(
                active.source_window,
                active.id,
                PayloadDragOutcome::Escaped,
            );
            return true;
        }
        if !escaped && self.pointer.app_drag.has_hover() {
            self.app_drag_pointer_leave();
        }
        false
    }

    /// Reconciles cross-window drag outcomes and stale hovers at the start of a frame.
    /// Zero lock acquisition when this window is neither dragging nor hovering a drop target.
    pub(in crate::runtime) fn sync_remote_app_drag(&mut self) {
        if self.scroll.drag_edge.active() && !crate::app_drag::is_globally_active() && self.pointer.press.held().is_none() {
            self.stop_drag_edge_scroll();
        }
        if self.pointer.app_drag.is_idle() && !self.pointer.app_drag.has_hover() {
            return;
        }
        if let Some(hovered) = &self.pointer.app_drag.hovered
            && !crate::app_drag::is_global_id(hovered.id)
        {
            self.app_drag_pointer_leave();
        }
        let ended = crate::app_drag::drain_pending_ends(self.pointer.app_drag.window_id);
        for (id, outcome) in ended {
            let effects = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::RemoteFinished { id, outcome });
            for effect in effects {
                if let AppDragEffect::Finish { id: _, source_path, outcome } = effect {
                    self.pointer.app_drag.handoff = None;
                    self.pointer.note_button_up(crate::PointerButton::Primary);
                    self.leave_after_release(false);
                    self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::End {
                        path: source_path,
                        outcome,
                    })));
                }
            }
        }
    }

    /// True when this window has a pending cross-window end outcome or a stale hover whose drag
    /// already ended in another window.
    #[inline]
    pub(crate) fn has_app_drag_pending(&self) -> bool {
        if self.pointer.app_drag.preview.has_stale_drawn()
            || (self.scroll.drag_edge.active() && !crate::app_drag::is_globally_active() && self.pointer.press.held().is_none())
        {
            return true;
        }
        if self.pointer.app_drag.is_idle() && !self.pointer.app_drag.has_hover() {
            return false;
        }
        if let Some(hovered) = &self.pointer.app_drag.hovered
            && !crate::app_drag::is_global_id(hovered.id)
        {
            return true;
        }
        crate::app_drag::has_pending_ends_for(self.pointer.app_drag.window_id)
    }

    /// Whether an in-app payload drag session is currently active anywhere in this process.
    #[inline]
    pub fn is_app_dragging(&self) -> bool {
        crate::app_drag::is_globally_active()
    }

    /// Key (or path when unkeyed) of the currently hovered in-app drop target in this window.
    pub fn app_drag_hovered(&self) -> Option<String> {
        let hovered = self.pointer.app_drag.hovered.as_ref()?;
        Some(
            self.node(&hovered.path)
                .and_then(|n| n.key.clone())
                .as_deref().unwrap_or(hovered.path.as_str()).to_owned(),
        )
    }

    /// Whether this window owns the currently active in-app payload drag.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn owns_active_app_drag(&self) -> bool {
        self.pointer.app_drag.owns_active()
    }

    /// Whether this window currently tracks a hovered in-app drop target.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn has_app_drag_hover(&self) -> bool {
        self.pointer.app_drag.has_hover()
    }

    /// Desktop pixel coordinates for logical point `(x, y)` when this window owns an active
    /// in-app drag (whether `(x, y)` lies inside or outside this window's viewport, so another
    /// window overlapping the source can still receive hover and drop).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn app_drag_screen_point(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        self.owns_active_app_drag()
            .then(|| self.screen_at(x, y))
            .flatten()
    }

    /// Desktop pixel coordinates for logical point `(x, y)` when this window owns an active
    /// in-app drag and `(x, y)` lies outside its viewport.
    #[cfg(test)]
    pub(crate) fn app_drag_outside_screen_point(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        (!self.in_viewport(x, y))
            .then(|| self.app_drag_screen_point(x, y))
            .flatten()
    }

    /// Records pointer coordinates `(x, y)` on the drag source while another window covers that
    /// point (or while the pointer is outside every Rune window), clearing local hover without
    /// hovering drop targets underneath the covering window. Returns `true` if hover changed.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn track_covered_app_drag_move(&mut self, x: f32, y: f32) -> bool {
        let had_hover = self.pointer.app_drag.has_hover()
            || self.pointer.hovered.is_some()
            || self.pointer.app_drag.preview.drawn_rect().is_some();
        self.pointer.pos = Some((x, y));
        self.pointer_leave();
        had_hover
    }

    /// Ends an active in-app drag owned by this window when primary release landed outside every
    /// visible Rune content viewport (`outside = true` -> `ReleasedOutside { screen }`) or on a
    /// Rune window's non-content chrome (`outside = false` -> `Cancelled`), without hit-testing
    /// local drop targets underneath a covering window.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn finish_covered_app_drag_release(
        &mut self,
        outside: bool,
        screen: Option<(i32, i32)>,
    ) -> bool {
        if !self.owns_active_app_drag() {
            return false;
        }
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        self.pointer.note_button_up(crate::PointerButton::Primary);
        #[cfg(target_os = "linux")]
        self.primary_released();
        self.host.titlebar.release_primary();
        let outcome = if outside {
            log_event!(self, "app-drag-release-outside");
            PayloadDragOutcome::ReleasedOutside { screen }
        } else {
            PayloadDragOutcome::Cancelled
        };
        if let AppDragPhase::Dragging { id, .. } = &self.pointer.app_drag.phase {
            let id = *id;
            if crate::app_drag::take_global_if_id(id).is_some() {
                self.pointer.app_drag.handoff = None;
                let effects = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Cancel);
                self.app_drag_pointer_leave();
                for effect in effects {
                    if let AppDragEffect::Finish { source_path, .. } = effect {
                        self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::End {
                            path: source_path,
                            outcome,
                        })));
                    }
                }
            }
        }
        self.leave_after_release(true);
        true
    }

    /// Maps desktop pixel coordinates `(sx, sy)` into this window's logical points when they
    /// lie inside this window's viewport and the window's desktop origin is known.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn window_point_from_screen(&self, sx: i32, sy: i32) -> Option<(f32, f32)> {
        let (px, py) = self.host.window_pixels?;
        let s = self.input_scale();
        if s <= 0.0 {
            return None;
        }
        let x = (sx - px) as f32 / s;
        let y = (sy - py) as f32 / s;
        self.in_viewport(x, y).then_some((x, y))
    }

    // ── Action dispatch ──────────────────────────────────────────────────────────────────────

    pub(in crate::runtime) fn run_app_drag(
        &mut self,
        app: &mut dyn AppDriver,
        action: AppDragAction,
        tx: &mut Tx,
    ) -> bool {
        match action {
            AppDragAction::Start { path, payload } => {
                log_event!(self, "app-drag-start {path}");
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.app_drag.as_ref()?.on_start.clone())
                else {
                    return false;
                };
                f(app.states(), &payload, tx);
                true
            }
            AppDragAction::HoverMove { id, payload, at } => {
                if !crate::app_drag::is_global_id(id) {
                    return self.clear_app_drag_hover(app, tx);
                }
                self.update_app_drag_hover(app, id, payload, at, tx)
            }
            AppDragAction::HoverLeave => self.clear_app_drag_hover(app, tx),
            AppDragAction::Drop { id, payload, at, outside, screen, source_window, source_path } => {
                let mut ran = false;
                let outcome = if outside {
                    log_event!(self, "app-drag-release-outside");
                    PayloadDragOutcome::ReleasedOutside { screen }
                } else {
                    let chain = self.drop_hit_chain(Some(at));
                    let target = self.app_drop_target_in_chain(&chain, app.states_ref(), &payload, true);
                    if let Some(ti) = target
                        && let Some(drop_fn) = self.tree.nodes[ti]
                            .handlers
                            .app_drop
                            .as_ref()
                            .and_then(|d| d.on_drop.clone())
                    {
                        let point = self.pointer_event(ti, at.0, at.1);
                        log_event!(self, "app-drag-drop {}", self.tree.nodes[ti].path);
                        drop_fn(app.states(), &payload, point, tx);
                        ran = true;
                        PayloadDragOutcome::Dropped
                    } else {
                        PayloadDragOutcome::Cancelled
                    }
                };
                ran |= self.clear_app_drag_hover(app, tx);
                if source_window == self.pointer.app_drag.window_id {
                    ran |= self.deliver_app_drag_end(app, &source_path, outcome, tx);
                } else {
                    crate::app_drag::push_pending_end(source_window, id, outcome);
                }
                ran
            }
            AppDragAction::End { path, outcome } => {
                let mut ran = self.clear_app_drag_hover(app, tx);
                ran |= self.deliver_app_drag_end(app, &path, outcome, tx);
                ran
            }
        }
    }

    fn app_drop_target_in_chain(
        &self,
        chain: &[usize],
        states: crate::states::StatesRef<'_>,
        payload: &DragPayload,
        for_drop: bool,
    ) -> Option<usize> {
        chain.iter().copied().find(|&i| {
            let Some(spec) = self.tree.nodes[i].handlers.app_drop.as_deref() else {
                return false;
            };
            if for_drop {
                spec.accepts_for_drop(states, payload)
            } else {
                spec.accepts_for_hover(states, payload)
            }
        })
    }

    fn update_app_drag_hover(
        &mut self,
        app: &mut dyn AppDriver,
        id: AppDragId,
        payload: DragPayload,
        at: (f32, f32),
        tx: &mut Tx,
    ) -> bool {
        let chain = self.drop_hit_chain(Some(at));
        let next_idx = self.app_drop_target_in_chain(&chain, app.states_ref(), &payload, false);
        let next_path = next_idx.map(|i| self.tree.nodes[i].path.clone());
        let same_target = self
            .pointer
            .app_drag
            .hovered
            .as_ref()
            .is_some_and(|h| h.id == id && next_path.as_deref() == Some(h.path.as_str()));

        if same_target {
            let Some(ti) = next_idx else { return false };
            let on_hover = self.tree.nodes[ti]
                .handlers
                .app_drop
                .as_ref()
                .and_then(|d| d.on_hover.clone());
            if let Some(hovered) = &mut self.pointer.app_drag.hovered {
                hovered.on_hover = on_hover.clone();
            }
            let Some(f) = on_hover else { return false };
            let point = self.pointer_event(ti, at.0, at.1);
            let ev = PayloadHover::new(id, PayloadHoverPhase::Over, Some(point), payload);
            f(app.states(), &ev, tx);
            return true;
        }

        let mut ran = self.clear_app_drag_hover(app, tx);
        let Some(ti) = next_idx else { return ran };
        let path = self.tree.nodes[ti].path.clone();
        let on_hover = self.tree.nodes[ti]
            .handlers
            .app_drop
            .as_ref()
            .and_then(|d| d.on_hover.clone());
        self.pointer.app_drag.hovered = Some(HoveredAppDrop {
            path: path.to_string(),
            id,
            payload: payload.clone(),
            on_hover: on_hover.clone(),
        });
        if let Some(f) = on_hover {
            let point = self.pointer_event(ti, at.0, at.1);
            let ev = PayloadHover::new(id, PayloadHoverPhase::Enter, Some(point), payload);
            f(app.states(), &ev, tx);
            ran = true;
        }
        ran
    }

    fn clear_app_drag_hover(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        let Some(old) = self.pointer.app_drag.hovered.take() else { return false };
        let live_fn = self
            .node(&old.path)
            .and_then(|n| n.handlers.app_drop.as_ref()?.on_hover.clone());
        let Some(f) = live_fn.or(old.on_hover) else { return false };
        let ev = PayloadHover::new(old.id, PayloadHoverPhase::Leave, None, old.payload);
        f(app.states(), &ev, tx);
        true
    }

    fn deliver_app_drag_end(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        outcome: PayloadDragOutcome,
        tx: &mut Tx,
    ) -> bool {
        log_event!(self, "app-drag-end {outcome:?} {path}");
        self.pointer.app_drag.preview.clear_session();
        let fallback = self.pointer.app_drag.end_handler.take();
        let live = self
            .node(path)
            .and_then(|n| n.handlers.app_drag.as_ref()?.on_end.clone());
        let Some(f) = live.or(fallback) else { return false };
        f(app.states(), outcome, tx);
        true
    }
}

#[cfg(test)]
#[path = "app_drag/handoff_tests.rs"]
mod handoff_tests;
#[cfg(test)]
#[path = "app_drag_tests.rs"]
mod tests;
