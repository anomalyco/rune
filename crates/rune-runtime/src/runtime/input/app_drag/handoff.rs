//! Dual in-app payload drag and OS `drag_out` session handoff.
//!
//! When an element carries both an in-app payload source ([`crate::El::on_drag_payload`] /
//! [`crate::El::drag_payload`] / [`crate::El::draggable`]) and [`crate::El::drag_out`], dragging
//! stays in-app (live preview, cross-window drop targets, edge auto-scroll) while the pointer
//! remains over any visible window of this Rune process. Moving outside every Rune window — or
//! calling [`crate::Tx::handoff_drag_out`] explicitly — cleanly ends the in-app drag with
//! [`crate::PayloadDragOutcome::HandedOff`], clears its ghost preview and hover highlights, and
//! starts an OS drag-out session preserving the grab offset under the pointer.

use std::collections::VecDeque;

use super::*;

/// Source metadata captured when an in-app payload drag begins so leaving app windows or calling
/// [`Tx::handoff_drag_out`] can hand off cleanly to an OS `drag_out` session even if the source
/// element later scrolls out or unmounts.
#[doc(hidden)] pub struct DualDragOut {
    #[doc(hidden)] pub drag_out: Option<crate::el::DragOutFn>,
    #[doc(hidden)] pub on_start: Option<crate::el::PressFn>,
    #[doc(hidden)] pub on_end: Option<crate::el::DragEndFn>,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub bounds: [f32; 4],
    #[doc(hidden)] pub press: (f32, f32),
    #[doc(hidden)] pub grab_offset: [f32; 2],
    #[doc(hidden)] pub outside_attempted: bool,
}

impl DualDragOut {
    #[inline]
    #[doc(hidden)] pub fn has_drag_out(&self) -> bool {
        self.drag_out.is_some()
    }
}

/// Fallback `on_drag_start` / `on_drag_end` handlers retained across a dual-drag handoff so both
/// callbacks still fire even when the source element unmounted while dragging in-app.
#[derive(Default)]
#[doc(hidden)] pub struct HandoffFallbacks {
    starts: VecDeque<(String, crate::el::PressFn)>,
    ends: VecDeque<(String, crate::el::DragEndFn)>,
}

impl HandoffFallbacks {
    #[doc(hidden)] pub fn push(&mut self, path: &str, on_start: Option<crate::el::PressFn>, on_end: Option<crate::el::DragEndFn>) {
        if let Some(f) = on_start {
            self.starts.push_back((path.to_owned(), f));
        }
        if let Some(f) = on_end {
            self.ends.push_back((path.to_owned(), f));
        }
    }

    #[doc(hidden)] pub fn take_start(&mut self, path: &str) -> Option<crate::el::PressFn> {
        let pos = self.starts.iter().position(|(p, _)| p == path)?;
        self.starts.remove(pos).map(|(_, f)| f)
    }

    #[doc(hidden)] pub fn take_end(&mut self, path: &str) -> Option<crate::el::DragEndFn> {
        let pos = self.ends.iter().position(|(p, _)| p == path)?;
        self.ends.remove(pos).map(|(_, f)| f)
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.starts.clear();
        self.ends.clear();
    }
}

impl AppDragState {
    #[inline]
    #[doc(hidden)] pub fn reset_outside_handoff(&mut self) {
        if let Some(d) = self.handoff.as_mut() {
            d.outside_attempted = false;
        }
    }

    #[inline]
    pub(crate) fn push_handoff_fallbacks(
        &mut self,
        path: &str,
        on_start: Option<crate::el::PressFn>,
        on_end: Option<crate::el::DragEndFn>,
    ) {
        self.fallbacks.push(path, on_start, on_end);
    }

    #[inline]
    #[doc(hidden)] pub fn take_handoff_drag_start(&mut self, path: &str) -> Option<crate::el::PressFn> {
        self.fallbacks.take_start(path)
    }

    #[inline]
    #[doc(hidden)] pub fn take_handoff_drag_end(&mut self, path: &str) -> Option<crate::el::DragEndFn> {
        self.fallbacks.take_end(path)
    }
}

impl RuntimeCore {
    /// Re-arms window-exit `drag_out` handoff checks after an active in-app drag re-enters any
    /// visible window of this app.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn reset_app_drag_outside_handoff(&mut self) {
        self.pointer.app_drag.reset_outside_handoff();
    }

    /// Captures source geometry and fallback `drag_out` / `on_drag_start` / `on_drag_end` handlers
    /// when an in-app payload drag starts on `node_idx`.
    #[doc(hidden)] pub fn capture_app_drag_handoff(
        &self,
        node_idx: usize,
        origin: (f32, f32),
        grab_offset: [f32; 2],
    ) -> DualDragOut {
        let n = self.tree.node(node_idx);
        let bounds = self.offset_xywh_for_presented(node_idx, self.paint.drawn.get(node_idx).copied().unwrap_or_else(|| self.target_rect_in_window(node_idx)));
        let clip = self.presented_clip_for(node_idx, self.screen_clip_of_parent(n.parent()).map(|v| v / self.env.scale), false);
        let (x0, y0) = (bounds[0].max(clip[0]), bounds[1].max(clip[1]));
        let rect = [
            x0,
            y0,
            ((bounds[0] + bounds[2]).min(clip[2]) - x0).max(0.0),
            ((bounds[1] + bounds[3]).min(clip[3]) - y0).max(0.0),
        ];
        DualDragOut {
            drag_out: self.drags_out(n).then(|| n.handlers.drag_out.clone()).flatten(),
            on_start: n.handlers.on_drag_start.clone(),
            on_end: n.handlers.on_drag_end.clone(),
            rect,
            bounds,
            press: origin,
            grab_offset,
            outside_attempted: false,
        }
    }

    /// Evaluates the active in-app drag's dual `drag_out` closure without ending the in-app drag
    /// or queuing an OS `drag_out` request.
    ///
    /// Used on Wayland so the `wl_data_source` started at drag threshold can advertise external
    /// MIME offers alongside the private in-process token (keeping `PromisedFile`, portal, and
    /// streaming payloads lazy until an external client requests `wl_data_source.send`).
    #[doc(hidden)] pub fn peek_app_drag_out_item(
        &self,
        app: &dyn ViewDriver,
    ) -> Option<crate::DragItem> {
        if !self.pointer.os_drag || !self.owns_active_app_drag() {
            return None;
        }
        let AppDragPhase::Dragging { source_path, .. } = &self.pointer.app_drag.phase else {
            return None;
        };
        let dual = self.pointer.app_drag.handoff.as_ref()?;
        let drag_out_fn = match self.live_index(source_path) {
            Some(i) => self.tree.node(i).handlers.drag_out.clone(),
            None => dual.drag_out.clone(),
        }?;
        drag_out_fn(app.states_ref()).filter(|item| !item.is_empty())
    }

    /// Concludes an active in-app drag owned by this window after an external Wayland client
    /// finished accepting its dual `drag_out` MIME offer on the shared `wl_data_source`.
    ///
    /// Reports [`crate::PayloadDragOutcome::HandedOff`] to `on_payload_drag_end` and delivers
    /// `outcome` to `on_drag_end` (using the captured fallback if the source unmounted mid-drag).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn finish_app_drag_external_drop(
        &mut self,
        outcome: crate::DragOutcome,
    ) -> bool {
        if !self.owns_active_app_drag() {
            return false;
        }
        let (id, source_path) = match &self.pointer.app_drag.phase {
            AppDragPhase::Dragging { id, source_path, .. } => (*id, source_path.clone()),
            _ => return false,
        };
        if super::global::take_global_if_id(id).is_none() {
            return false;
        }
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        let dual = self.pointer.app_drag.handoff.take();
        self.stop_drag_edge_scroll();
        let effects = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Handoff);
        self.app_drag_pointer_leave();
        self.pointer.app_drag.preview.clear_session();
        self.pointer.note_button_up(crate::PointerButton::Primary);
        #[cfg(target_os = "linux")]
        self.primary_released();
        self.host.titlebar.release_primary();
        self.drop_press();
        for effect in effects {
            if let AppDragEffect::Finish { source_path: end_path, outcome: payload_outcome, .. } = effect {
                self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::End {
                    path: end_path,
                    outcome: payload_outcome,
                })));
            }
        }
        let live = self.live_index(&source_path);
        let on_end = match live {
            Some(i) => self
                .tree
                .node(i)
                .handlers
                .on_drag_end
                .clone()
                .or_else(|| dual.as_ref().and_then(|d| d.on_end.clone())),
            None => dual.and_then(|d| d.on_end),
        };
        self.pointer.app_drag.fallbacks.push(&source_path, None, on_end);
        let node_path = live.map_or_else(
            || source_path.clone(),
            |i| self.tree.node(i).path.clone(),
        );
        self.frame.queue.push(Action::DragEnd(node_path, outcome));
        self.leave_after_release(true);
        true
    }

    /// Attempts automatic handoff of the active in-app drag owned by this window to an OS
    /// `drag_out` session when the pointer moves outside app windows at view point `at`.
    ///
    /// Returns `true` when the source offered a non-empty [`crate::DragItem`] and handoff started;
    /// returns `false` when no dual `drag_out` is available, `drag_out` returned `None`/empty, or
    /// handoff was already declined during this outside excursion.
    #[doc(hidden)] pub fn try_handoff_app_drag_to_drag_out(
        &mut self,
        app: &dyn ViewDriver,
        at: (f32, f32),
    ) -> bool {
        if !self.pointer.os_drag || !self.owns_active_app_drag() {
            return false;
        }
        let AppDragPhase::Dragging { source_path, .. } = &self.pointer.app_drag.phase else {
            return false;
        };
        let source_path = source_path.clone();
        let Some(dual) = self.pointer.app_drag.handoff.as_ref() else {
            return false;
        };
        if dual.outside_attempted {
            return false;
        }
        let drag_out_fn = match self.live_index(&source_path) {
            Some(i) => self.tree.node(i).handlers.drag_out.clone(),
            None => dual.drag_out.clone(),
        };
        let Some(f) = drag_out_fn else {
            return false;
        };
        if let Some(dual) = self.pointer.app_drag.handoff.as_mut() {
            dual.outside_attempted = true;
        }
        let Some(item) = f(app.states_ref()).filter(|item| !item.is_empty()) else {
            return false;
        };
        self.complete_app_drag_handoff(item, at)
    }

    /// Explicitly hands off the active in-app drag owned by this window to an OS `drag_out`
    /// session carrying `item` (from [`crate::Tx::handoff_drag_out`]).
    #[doc(hidden)] pub fn handoff_active_app_drag_with_item(&mut self, item: crate::DragItem) -> bool {
        if !self.pointer.os_drag || item.is_empty() || !self.owns_active_app_drag() {
            return false;
        }
        let at = self
            .pointer
            .pos
            .or_else(|| self.pointer.app_drag.handoff.as_ref().map(|d| d.press))
            .unwrap_or((0.0, 0.0));
        self.complete_app_drag_handoff(item, at)
    }

    fn complete_app_drag_handoff(&mut self, item: crate::DragItem, at: (f32, f32)) -> bool {
        let (id, source_path) = match &self.pointer.app_drag.phase {
            AppDragPhase::Dragging { id, source_path, .. } => (*id, source_path.clone()),
            _ => return false,
        };
        if super::global::take_global_if_id(id).is_none() {
            return false;
        }
        let dual = self.pointer.app_drag.handoff.take();
        self.stop_drag_edge_scroll();
        let effects = step_app_drag(&mut self.pointer.app_drag.phase, AppDragEvent::Handoff);
        self.app_drag_pointer_leave();
        self.pointer.app_drag.preview.clear_session();
        self.pointer.note_button_up(crate::PointerButton::Primary);
        self.drop_press();
        self.pointer_leave();
        for effect in effects {
            if let AppDragEffect::Finish { source_path: end_path, outcome, .. } = effect {
                self.frame.queue.push(Action::AppDrag(Box::new(AppDragAction::End {
                    path: end_path,
                    outcome,
                })));
            }
        }

        let live = self.live_index(&source_path);
        let (rect, orig_bounds, grab_offset, on_start, on_end) = match live {
            Some(i) => {
                let n = self.tree.node(i);
                let bounds = self.offset_xywh_for_presented(i, self.paint.drawn.get(i).copied().unwrap_or_else(|| self.target_rect_in_window(i)));
                let clip = self.presented_clip_for(i, self.screen_clip_of_parent(n.parent()).map(|v| v / self.env.scale), false);
                let (x0, y0) = (bounds[0].max(clip[0]), bounds[1].max(clip[1]));
                let rect = [
                    x0,
                    y0,
                    ((bounds[0] + bounds[2]).min(clip[2]) - x0).max(0.0),
                    ((bounds[1] + bounds[3]).min(clip[3]) - y0).max(0.0),
                ];
                let grab = dual.as_ref().map_or([0.0, 0.0], |d| d.grab_offset);
                let on_start = n.handlers.on_drag_start.clone().or_else(|| dual.as_ref().and_then(|d| d.on_start.clone()));
                let on_end = n.handlers.on_drag_end.clone().or_else(|| dual.as_ref().and_then(|d| d.on_end.clone()));
                (rect, bounds, grab, on_start, on_end)
            }
            None => match dual {
                Some(d) => (d.rect, d.bounds, d.grab_offset, d.on_start, d.on_end),
                None => ([at.0, at.1, 0.0, 0.0], [at.0, at.1, 0.0, 0.0], [0.0, 0.0], None, None),
            },
        };
        let bounds = [
            at.0 - grab_offset[0],
            at.1 - grab_offset[1],
            orig_bounds[2],
            orig_bounds[3],
        ];
        self.pointer.app_drag.fallbacks.push(&source_path, on_start, on_end);

        log_event!(self, "drag-out {source_path}");
        let node_path = live.map_or_else(
            || source_path.clone(),
            |i| self.tree.node(i).path.clone(),
        );
        self.drop_drag_out_request();
        self.frame.queue.push(Action::DragStart(node_path));
        self.pointer.drag_out_request = Some(crate::drag_out::DragOutStart {
            path: String::from(source_path),
            item,
            rect,
            bounds,
            press: at,
        });
        true
    }

    /// Executes a pending [`crate::Tx::handoff_drag_out`] request immediately after the calling
    /// handler finishes: delivers in-app `HoverLeave` and `PayloadDragOutcome::HandedOff` in this
    /// frame so the ghost clears immediately, while leaving `Action::DragStart` queued for the
    /// next frame (after the host takes `drag_out_request`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn flush_handoff_drag_out(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
        handler_ran: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) {
        let Some(item) = tx.take_cold(|cold| &mut cold.handoff_drag_out) else { return };
        let start = self.frame.queue.len();
        if !self.handoff_active_app_drag_with_item(item) {
            return;
        }
        let queued = self.frame.queue.split_off(start);
        for q in queued {
            if !matches!(q.action, Action::AppDrag(_)) {
                self.frame.queue.push_queued(q);
                continue;
            }
            let _input = crate::input::time::scope(q.at);
            #[cfg(debug_assertions)]
            let checks = self.frame.live_checks();
            let res = self.run_action(app, q.action, q.press_activation, q.mods_snapshot, tx);
            #[cfg(debug_assertions)]
            let non_live = res.ran && checks == self.frame.live_checks();
            #[cfg(not(debug_assertions))]
            let non_live = res.ran;
            #[cfg(debug_assertions)]
            { *ran_other |= non_live; }
            *handler_ran |= non_live;
            *ran_shared |= res.shared;
            if res.ran {
                *ran = true;
                *why |= if q.input { CommitWhy::INPUT } else { CommitWhy::DIRTY };
            }
            self.run_pick_reads(app, tx);
        }
    }

    /// Executes a pending [`crate::Tx::start_drag_out`] request immediately after the calling
    /// handler finishes: delivers the cancelled `Phase::Up` to the owning `on_drag` handler in
    /// this frame while leaving `Action::DragStart` queued for the next frame (after the host
    /// takes `drag_out_request`). Returns `true` when a held `on_drag` was handed off so any
    /// remaining queued moves for that press are skipped.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn flush_start_drag_out(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
        handler_ran: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) -> bool {
        let Some(item) = tx.take_cold(|cold| &mut cold.start_drag_out) else { return false };
        let start = self.frame.queue.len();
        if !self.start_drag_out_from_held_drag(item) {
            return false;
        }
        let queued = self.frame.queue.split_off(start);
        for q in queued {
            if !matches!(q.action, Action::Drag(..)) {
                self.frame.queue.push_queued(q);
                continue;
            }
            let _input = crate::input::time::scope(q.at);
            #[cfg(debug_assertions)]
            let checks = self.frame.live_checks();
            let res = self.run_action(app, q.action, q.press_activation, q.mods_snapshot, tx);
            #[cfg(debug_assertions)]
            let non_live = res.ran && checks == self.frame.live_checks();
            #[cfg(not(debug_assertions))]
            let non_live = res.ran;
            #[cfg(debug_assertions)]
            { *ran_other |= non_live; }
            *handler_ran |= non_live;
            *ran_shared |= res.shared;
            if res.ran {
                *ran = true;
                *why |= if q.input { CommitWhy::INPUT } else { CommitWhy::DIRTY };
            }
            self.run_pick_reads(app, tx);
        }
        true
    }
}
