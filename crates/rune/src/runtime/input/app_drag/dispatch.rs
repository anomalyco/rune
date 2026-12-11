//! Action dispatch: runs queued [`AppDragAction`]s against the source's and drop targets' handlers.

use crate::app_drag::{PayloadHover, PayloadHoverPhase};

use super::*;

impl RuntimeCore {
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
                            .and_then(|d| d.drop_handler_for(&payload))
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
