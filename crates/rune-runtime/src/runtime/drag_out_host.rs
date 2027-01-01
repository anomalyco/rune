//! The host's side of drag-outs: starting OS drag sessions and reporting how they ended.

use super::*;

impl RuntimeCore {
    /// A drag-out the pointer move just delivered asked for. The shell must start the OS
    /// session before returning from that move event.
    /// The drag to start, its rects and press in window points (the view's times its zoom).
    #[doc(hidden)] pub fn take_drag_out(&mut self) -> Option<crate::drag_out::DragOutStart> {
        let k = self.host.zoom();
        self.pointer.drag_out_request.take().map(|s| {
            let bounds = s.bounds.map(|v| v * k);
            self.pointer.active_drag_bounds = Some(bounds);
            crate::drag_out::DragOutStart {
                rect: s.rect.map(|v| v * k),
                bounds,
                press: (s.press.0 * k, s.press.1 * k),
                ..s
            }
        })
    }

    /// Where the host reports how a drag-out ended; delivered to `on_drag_end` next frame.
    #[doc(hidden)] pub fn drag_end_sink(&self) -> crate::drag_out::DragEnds { self.pointer.drag_ends.clone() }
    /// Where the host reports target-chosen drag action changes; delivered to `on_drag_action`.
    #[doc(hidden)] pub fn drag_action_sink(&self) -> crate::drag_out::DragActions { self.pointer.drag_actions.clone() }
    #[doc(hidden)] pub fn drag_ends_pending(&self) -> bool {
        !self.pointer.drag_ends.borrow().is_empty()
            || !self.pointer.drag_actions.borrow().is_empty()
            || self.has_app_drag_pending()
    }

    /// Takes a queued `Tx::set_drag_image` replacement along with the active session's source
    /// element bounds in window points. Returns `None` when no update is queued or no OS drag
    /// session is active.
    #[doc(hidden)] pub fn take_drag_image_request(&mut self) -> Option<(crate::DragImage, [f32; 4])> {
        let image = self.pointer.drag_image_request.take()?;
        if self.pointer.drags_open == 0 && self.pointer.active_drag_bounds.is_none() {
            return None;
        }
        Some((image, self.pointer.active_drag_bounds.unwrap_or([0.0; 4])))
    }

    /// Moves any queued `drag_actions` from the host sink into `self.frame.queue` so they run
    /// after any queued `DragStart` and before `order_drag_ends` appends `DragEnd`.
    #[doc(hidden)] pub fn enqueue_drag_actions(&mut self) {
        if self.pointer.drag_actions.borrow().is_empty() {
            return;
        }
        let actions: Vec<_> = self.pointer.drag_actions.borrow_mut().drain(..).collect();
        for (path, op) in actions {
            self.frame.queue.push(Action::DragAction(path.into(), op));
        }
    }

    /// Whether this host can start OS drags. Without, `drag_out` elements act as if they had
    /// none.
    #[doc(hidden)] pub fn set_os_drag(&mut self, supported: bool) { self.pointer.os_drag = supported; }

    /// Whether built-in text drag-and-drop for `text_input` fields is enabled in this runtime
    /// (default `true`; configured by `App::text_drag_and_drop` or `WindowOptions::text_drag_and_drop`).
    #[inline]
    pub fn text_drag_and_drop(&self) -> bool { self.pointer.text_drag_and_drop }

    /// Enables or disables built-in text drag-and-drop for `text_input` fields in this runtime
    /// (default `true`). When `false`, text fields neither start selection drags nor accept
    /// built-in plain-text drops and do not count toward `has_drop_targets()` or `has_drag_out()`.
    #[inline]
    pub fn set_text_drag_and_drop(&mut self, on: bool) { self.pointer.text_drag_and_drop = on; }

    #[doc(hidden)] pub fn drags_out(&self, n: &Node) -> bool { self.pointer.os_drag && n.handlers.get().is_some_and(|h| h.drag_out.is_some()) }

    /// Whether the live, allowed view tree currently mounts any `El::drag_out` element while the
    /// host supports OS drags. Matches `has_drop_targets`: exiting subtrees and elements behind an
    /// active modal do not count.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn has_drag_out(&self) -> bool {
        self.pointer.os_drag
            && self.tree.walk_nodes().any(|(i, n)| {
                !self.subtree_exiting(i)
                    && self.allowed(i)
                    && (n.handlers.get().is_some_and(|h| h.drag_out.is_some())
                        || self.can_drag_selection_out(i))
            })
    }

    /// Whether an outgoing OS drag session started from this runtime is still awaiting `on_drag_end`.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn has_active_drag_out(&self) -> bool {
        self.pointer.drags_open > 0 || self.pointer.drag_out_request.is_some()
    }

    /// Hit-tests a live, allowed `El::drag_out` element at logical view point `(x, y)` for an
    /// OS-driven drag initiator (iOS `UIDragInteractionDelegate`).
    ///
    /// Evaluates the element's `drag_out` closure, queues `Action::DragStart` so
    /// `El::on_drag_start` fires, drops any held press/hover, and returns the `DragOutStart`
    /// with geometry scaled to window points. Returns `None` when no draggable element matches or
    /// its closure yields `None` / an empty `DragItem`.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn begin_drag_out_at(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
    ) -> Option<crate::drag_out::DragOutStart> {
        if !self.in_viewport(x, y) || self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        let mut cursor = self.primary_target(x, y)?;
        let idx = loop {
            if self.subtree_exiting(cursor) || !self.allowed(cursor) {
                return None;
            }
            let n = self.tree.node(cursor);
            if n.handlers.drag_out.is_some() {
                break cursor;
            }
            if n.handlers.on_press.is_some()
                || n.handlers.on_drag.is_some()
                || n.input.is_some()
                || n.handlers.modal.is_some()
            {
                return None;
            }
            cursor = n.parent()?;
        };
        let f = self.tree.node(idx).handlers.drag_out.clone()?;
        let item = f(app.states_ref()).filter(|item| !item.is_empty())?;
        let n = self.tree.node(idx);
        let node_path = n.path.clone();
        let path = node_path.to_string();
        let r = self.offset_xywh_for_presented(
            idx,
            self.paint
                .drawn
                .get(idx)
                .copied()
                .unwrap_or_else(|| self.target_rect_in_window(idx)),
        );
        let clip = self.presented_clip_for(
            idx,
            self.screen_clip_of_parent(n.parent()).map(|v| v / self.env.scale),
            false,
        );
        let (x0, y0) = (r[0].max(clip[0]), r[1].max(clip[1]));
        let rect = [
            x0,
            y0,
            ((r[0] + r[2]).min(clip[2]) - x0).max(0.0),
            ((r[1] + r[3]).min(clip[3]) - y0).max(0.0),
        ];
        let k = self.host.zoom();
        log_event!(self, "drag-out {path}");
        self.drop_drag_out_request();
        self.frame.queue.push(Action::DragStart(node_path));
        self.drop_press();
        self.pointer_leave();
        Some(crate::drag_out::DragOutStart {
            path,
            item,
            rect: rect.map(|v| v * k),
            bounds: r.map(|v| v * k),
            press: (x * k, y * k),
        })
    }

    /// Reports completion of an outgoing OS drag session for `path` so `El::on_drag_end` runs on
    /// the next frame.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn finish_drag_out(&mut self, path: String, outcome: crate::DragOutcome) {
        self.pointer.drag_ends.borrow_mut().push((path, outcome));
    }
}
