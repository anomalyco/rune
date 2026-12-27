//! In-app payload drag-and-drop state machine and runtime dispatch.
//!
//! Lifecycle: `Idle` -> `Pending` (primary press on an `app_drag` source) -> `Dragging` (pointer
//! crossed `drag_threshold` and source yielded `Some(DragPayload)`) -> `Idle` (dropped,
//! cancelled, escaped, or completed remotely in another window).

use rune_el::app_drag::{
    ActiveAppDragInfo, AppDragId, AppDragWindowId, DragPayload, PayloadDragEndFn, PayloadDragOutcome, PayloadHoverFn,
};
use crate::machine::Effects;

use super::*;

#[doc(hidden)] pub mod dispatch;
#[doc(hidden)] pub mod global;
#[doc(hidden)] pub mod handoff;
#[doc(hidden)] pub mod pointer;

/// Explicit lifecycle state machine for an in-app payload drag owned by one window.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub enum AppDragPhase {
    /// No in-app drag is armed or active from this window.
    #[default]
    Idle,
    /// Primary press landed on an `app_drag` source; waiting to cross `threshold`.
    Pending {
        path: types::NodePath,
        origin: (f32, f32),
        threshold: f32,
    },
    /// Threshold crossed; payload drag session `id` is published in the process-global slot.
    Dragging {
        id: AppDragId,
        source_path: types::NodePath,
        payload: DragPayload,
        source_window: AppDragWindowId,
    },
}

/// Events driving [`step_app_drag`].
#[derive(Clone, Debug)]
#[doc(hidden)] pub enum AppDragEvent {
    /// Primary press landed on an `app_drag` source at `origin`.
    Arm { path: types::NodePath, origin: (f32, f32), threshold: f32 },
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
#[doc(hidden)] pub enum AppDragEffect {
    /// Ask the runtime to evaluate the source element's payload builder at `path`.
    RequestStart { path: types::NodePath },
    /// Drag session started: notify `on_payload_drag_start`.
    NotifyStart { source_path: types::NodePath, payload: DragPayload },
    /// Release arrived in this window while dragging: resolve drop locally.
    ResolveLocalDrop { id: AppDragId, source_path: types::NodePath, payload: DragPayload },
    /// Drag ended without a local drop (escaped, cancelled, or finished remotely).
    Finish { id: AppDragId, source_path: types::NodePath, outcome: PayloadDragOutcome },
}

/// Pure transition function for an in-app payload drag owned by one window.
#[doc(hidden)] pub fn step_app_drag(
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
#[doc(hidden)] pub enum AppDragAction {
    Start {
        path: types::NodePath,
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
        source_path: types::NodePath,
    },
    End {
        path: types::NodePath,
        outcome: PayloadDragOutcome,
    },
}

/// Currently hovered in-app drop target in this window, with a fallback handler so `Leave` still
/// fires if the target unmounts mid-drag.
struct HoveredAppDrop {
    #[doc(hidden)] pub path: types::NodePath,
    #[doc(hidden)] pub id: AppDragId,
    #[doc(hidden)] pub payload: DragPayload,
    on_hover: Option<PayloadHoverFn>,
}

/// Per-window in-app drag state owned by [`capture::PointerState`].
#[doc(hidden)] pub struct AppDragState {
    window_id: AppDragWindowId,
    #[doc(hidden)] pub phase: AppDragPhase,
    end_handler: Option<PayloadDragEndFn>,
    #[doc(hidden)] pub hovered: Option<HoveredAppDrop>,
    handoff: Option<handoff::DualDragOut>,
    fallbacks: handoff::HandoffFallbacks,
    #[doc(hidden)] pub preview: super::paint::state::AppDragPreviewState,
}

impl AppDragState {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            window_id: global::alloc_window_id(),
            phase: AppDragPhase::Idle,
            end_handler: None,
            hovered: None,
            handoff: None,
            fallbacks: Default::default(),
            preview: Default::default(),
        }
    }

    #[inline] #[doc(hidden)] pub fn is_idle(&self) -> bool { matches!(self.phase, AppDragPhase::Idle) }
    #[inline] #[doc(hidden)] pub fn is_pending(&self) -> bool { matches!(self.phase, AppDragPhase::Pending { .. }) }
    #[inline] #[doc(hidden)] pub fn pending_path(&self) -> Option<&str> { match &self.phase { AppDragPhase::Pending { path, .. } => Some(path.as_str()), _ => None } }
    #[inline] #[doc(hidden)] pub fn owns_active(&self) -> bool { matches!(&self.phase, AppDragPhase::Dragging { id, .. } if global::is_global_id(*id)) }
    #[inline] #[doc(hidden)] pub fn has_hover(&self) -> bool { self.hovered.is_some() }
    #[inline] #[doc(hidden)] pub fn hovered_path(&self) -> Option<&types::NodePath> { self.hovered.as_ref().map(|h| &h.path) }

    #[doc(hidden)] pub fn rebind_path(&mut self, old: &str, next: &str) {
        if let AppDragPhase::Pending { path, .. } = &mut self.phase
            && path.as_str() == old
        {
            *path = types::NodePath::from(next);
        }
    }

    #[doc(hidden)] pub fn clear_for_stage(&mut self) {
        if let AppDragPhase::Dragging { id, source_window, .. } = &self.phase {
            global::clear_global_if_owner(*source_window, *id);
        }
        global::clear_pending_ends_for(self.window_id);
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
            global::clear_global_if_owner(*source_window, *id);
        }
        global::clear_pending_ends_for(self.window_id);
    }
}

impl RuntimeCore {
    /// Read-only snapshot of the currently active in-app payload drag session, if any.
    pub fn active_app_drag(&self) -> Option<ActiveAppDragInfo> {
        crate::app_drag::active_info_at(self.app_drag_window_pointer().map(|(x, y)| [x, y]))
    }

    /// Logical rect `[x, y, w, h]` of the in-app drag preview drawn on the last frame, if any.
    #[inline]
    pub fn app_drag_preview_rect(&self) -> Option<[f32; 4]> {
        self.pointer.app_drag.preview.drawn_rect()
    }

    /// Logical `[x, y, w, h]` of `node_idx` from the latest paint (falling back to layout target).
    #[doc(hidden)] pub fn source_drag_rect(&self, node_idx: usize) -> Option<[f32; 4]> {
        if let Some(d) = self.paint.drawn.get(node_idx).copied() && (d[2] > 0.0 || d[3] > 0.0) {
            return Some(self.spatial_offset_xywh(node_idx, d));
        }
        let _ = self.tree.get_node(node_idx)?;
        let t = self.node_target(node_idx);
        let (w, h) = ((t[2] - t[0]).max(0.0), (t[3] - t[1]).max(0.0));
        (w > 0.0 || h > 0.0).then_some([t[0], t[1], w, h])
    }

    /// Reconciles cross-window drag outcomes and stale hovers at the start of a frame.
    /// Zero lock acquisition when this window is neither dragging nor hovering a drop target.
    #[doc(hidden)] pub fn sync_remote_app_drag(&mut self) {
        if self.scroll.drag_edge.active()
            && !global::is_globally_active()
            && self.pointer.file_drag_pos().is_none()
            && self.pointer.press.held().is_none()
        {
            self.stop_drag_edge_scroll();
        }
        if self.pointer.app_drag.is_idle() && !self.pointer.app_drag.has_hover() {
            return;
        }
        if let Some(hovered) = &self.pointer.app_drag.hovered
            && !global::is_global_id(hovered.id)
        {
            self.app_drag_pointer_leave();
        }
        let ended = global::drain_pending_ends(self.pointer.app_drag.window_id);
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
    #[doc(hidden)] pub fn has_app_drag_pending(&self) -> bool {
        if self.pointer.app_drag.preview.has_stale_drawn()
            || (self.scroll.drag_edge.active()
                && !global::is_globally_active()
                && self.pointer.file_drag_pos().is_none()
                && self.pointer.press.held().is_none())
        {
            return true;
        }
        if self.pointer.app_drag.is_idle() && !self.pointer.app_drag.has_hover() {
            return false;
        }
        if let Some(hovered) = &self.pointer.app_drag.hovered
            && !global::is_global_id(hovered.id)
        {
            return true;
        }
        global::has_pending_ends_for(self.pointer.app_drag.window_id)
    }

    /// Whether an in-app payload drag session is currently active anywhere in this process.
    #[inline]
    pub fn is_app_dragging(&self) -> bool {
        global::is_globally_active()
    }

    /// Key (or path when unkeyed) of the currently hovered in-app drop target in this window.
    pub fn app_drag_hovered(&self) -> Option<String> {
        let hovered = self.pointer.app_drag.hovered.as_ref()?;
        Some(
            self.node(&hovered.path)
                .and_then(|n| n.key.as_deref())
                .unwrap_or(hovered.path.as_str())
                .to_owned(),
        )
    }

    /// Whether this window owns the currently active in-app payload drag.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn owns_active_app_drag(&self) -> bool {
        self.pointer.app_drag.owns_active()
    }

    /// Whether this window currently tracks a hovered in-app drop target.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn has_app_drag_hover(&self) -> bool {
        self.pointer.app_drag.has_hover()
    }

    /// Desktop pixel coordinates for logical point `(x, y)` when this window owns an active
    /// in-app drag (whether `(x, y)` lies inside or outside this window's viewport, so another
    /// window overlapping the source can still receive hover and drop).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn app_drag_screen_point(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        self.owns_active_app_drag()
            .then(|| self.screen_at(x, y))
            .flatten()
    }

    /// Desktop pixel coordinates for logical point `(x, y)` when this window owns an active
    /// in-app drag and `(x, y)` lies outside its viewport.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn app_drag_outside_screen_point(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        (!self.in_viewport(x, y))
            .then(|| self.app_drag_screen_point(x, y))
            .flatten()
    }

    /// Records pointer coordinates `(x, y)` on the drag source while another window covers that
    /// point (or while the pointer is outside every Rune window), clearing local hover without
    /// hovering drop targets underneath the covering window. Returns `true` if hover changed.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn track_covered_app_drag_move(&mut self, x: f32, y: f32) -> bool {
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
    #[doc(hidden)] pub fn finish_covered_app_drag_release(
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
            if global::take_global_if_id(id).is_some() {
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
    #[doc(hidden)] pub fn window_point_from_screen(&self, sx: i32, sy: i32) -> Option<(f32, f32)> {
        let (px, py) = self.host.window_pixels?;
        let s = self.input_scale();
        if s <= 0.0 {
            return None;
        }
        let x = (sx - px) as f32 / s;
        let y = (sy - py) as f32 / s;
        self.in_viewport(x, y).then_some((x, y))
    }
}
