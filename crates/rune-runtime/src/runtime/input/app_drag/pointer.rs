//! Pointer input for arming, moving, releasing, and cancelling an in-app drag.

use crate::runtime::types::NodePath;

use super::global::ActiveAppDrag;

use super::{
    Action, AppDragAction, AppDragEffect, AppDragEvent, AppDragId, AppDragPhase, DragPayload,
    PayloadDragOutcome, RuntimeCore, ViewDriver, step_app_drag,
};

impl RuntimeCore {
    /// Arms a pending in-app drag on primary press-down over an `app_drag` source element.
    #[doc(hidden)] pub fn arm_app_drag(&mut self, path: NodePath, origin: (f32, f32), threshold: f32) {
        let armed_rect = self.live_index(&path).and_then(|i| self.source_drag_rect(i));
        self.pointer.app_drag.preview.note_armed_rect(armed_rect);
        let effects = step_app_drag(
            &mut self.pointer.app_drag.phase,
            AppDragEvent::Arm { path, origin, threshold },
        );
        for effect in effects {
            if let AppDragEffect::Finish { id, source_path, outcome } = effect {
                super::global::clear_global_if_owner(self.pointer.app_drag.window_id, id);
                self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::End {
                    path: String::from(source_path),
                    outcome,
                })));
            }
        }
    }

    /// Advances a `Pending` in-app drag on pointer movement. Returns `true` if the drag crossed
    /// `drag_threshold` and started (claiming the press).
    #[doc(hidden)] pub fn step_pending_app_drag(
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

    #[doc(hidden)] pub fn try_start_app_drag(&mut self, app: &dyn ViewDriver, path: &str, at: (f32, f32)) -> bool {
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
        let (id, source_window) = (super::global::alloc_drag_id(), self.pointer.app_drag.window_id);
        super::global::publish_global(ActiveAppDrag {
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
                    path: String::from(source_path),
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
    #[doc(hidden)] pub fn app_drag_pointer_move(&mut self, x: f32, y: f32) {
        self.pointer.app_drag.preview.set_pointer_left(false);
        let Some(active) = super::global::peek_global() else { return };
        self.queue_app_drag_hover_move(active.id, active.payload, (x, y));
    }

    #[doc(hidden)] pub fn queue_app_drag_hover_move(&mut self, id: AppDragId, payload: DragPayload, at: (f32, f32)) {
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
    #[doc(hidden)] pub fn app_drag_pointer_leave(&mut self) {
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
    #[doc(hidden)] pub fn finish_app_drag_on_up(&mut self, x: f32, y: f32) -> bool {
        if self.pointer.app_drag.is_pending() {
            let _ = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Release);
            return false;
        }
        self.stop_drag_edge_scroll();
        let outside = !self.in_viewport(x, y);
        let screen = outside.then(|| self.screen_at(x, y)).flatten();
        if let AppDragPhase::Dragging { id, .. } = &self.pointer.app_drag.phase {
            let id = *id;
            if super::global::take_global_if_id(id).is_some() {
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
                            source_path: String::from(source_path),
                        })));
                    }
                }
            }
            return true;
        }
        if let Some(active) = super::global::take_global() {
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
    #[doc(hidden)] pub fn cancel_app_drag_with(&mut self, escaped: bool) -> bool {
        if self.pointer.app_drag.is_pending() {
            if !escaped {
                let _ = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Cancel);
            }
            return false;
        }
        if let AppDragPhase::Dragging { id, .. } = &self.pointer.app_drag.phase {
            let id = *id;
            let cleared = super::global::clear_global_if_owner(self.pointer.app_drag.window_id, id);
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
                        path: String::from(source_path),
                        outcome,
                    })));
                }
            }
            return true;
        }
        if escaped && let Some(active) = super::global::take_global() {
            self.app_drag_pointer_leave();
            super::global::push_pending_end(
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
}
