//! Plain-text and dual file+text drag/drop routing (`El::on_drop_text`).
use std::path::PathBuf;
use std::rc::Rc;

use super::{DragMeta, DragPayload, DropContent, FileDrop, FileEvent, RuntimeCore, Target, clear_tx_drag, set_tx_drag};
use crate::Tx;
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::FileDragId;
use crate::runtime::{Action, AppDriver};

impl RuntimeCore {
    /// A plain-text drag from another app entered the window at `at`. The innermost
    /// [`El::on_drop_text`](crate::El::on_drop_text) under `at` hears `on_drop_hover(true)` next
    /// frame.
    pub fn drag_text(&mut self, at: Option<(f32, f32)>) {
        self.drag_text_with(at, crate::Mods::default(), DragOperations::COPY);
    }

    /// [`Self::drag_text`] with explicit drag modifier keys and source-allowed operations.
    pub fn drag_text_with(
        &mut self,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
    ) {
        self.drag_text_with_selected(at, mods, allowed, None);
    }

    #[doc(hidden)] pub fn drag_text_with_selected(
        &mut self,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        selected: Option<DragOperation>,
    ) {
        self.drag_payload_with(DragPayload::Text, at, mods, allowed, selected);
    }

    /// A drag carrying both local filesystem `paths` and plain text entered the window at `at`.
    /// Files win for any target that accepts (or claims to reject) them; otherwise the innermost
    /// [`El::on_drop_text`](crate::El::on_drop_text) takes the drag as text.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "ios", target_os = "windows")), allow(dead_code))]
    #[doc(hidden)] pub fn drag_files_and_text_with_selected(
        &mut self,
        paths: Vec<PathBuf>,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        selected: Option<DragOperation>,
    ) {
        self.drag_payload_with(DragPayload::PathsAndText(paths.into()), at, mods, allowed, selected);
    }

    /// Plain `text` dropped at `at` (points, or `None` when the platform doesn't say).
    pub fn drop_text(&mut self, text: impl Into<String>, at: Option<(f32, f32)>) {
        let meta = DragMeta::copy_default();
        self.drop_text_with(text, at, meta.mods, meta.allowed, None);
    }

    /// [`Self::drop_text`] with modifier keys, source-allowed operations, and an optional
    /// OS-committed [`DragOperation`].
    pub fn drop_text_with(
        &mut self,
        text: impl Into<String>,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    ) {
        let text: String = text.into();
        self.queue_drop(DropContent::Text(Rc::from(text)), at, mods, allowed, operation);
    }

    /// Dual drop carrying both local `paths` and plain `text`. Files win whenever any element in
    /// the hit chain accepts or claims to reject them; otherwise `text` is delivered to the
    /// innermost [`El::on_drop_text`](crate::El::on_drop_text) target.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "ios", target_os = "windows")), allow(dead_code))]
    #[doc(hidden)] pub fn drop_files_and_text_with(
        &mut self,
        paths: Vec<PathBuf>,
        text: impl Into<String>,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    ) {
        let text: String = text.into();
        let content = DropContent::FilesAndText { paths: paths.into(), text: Rc::from(text) };
        self.queue_drop(content, at, mods, allowed, operation);
    }

    /// Non-generic body of [`Self::drop_text_with`] and [`Self::drop_files_and_text_with`].
    fn queue_drop(
        &mut self,
        content: DropContent,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    ) {
        let (id, prev_override) = self.take_over_for_drop();
        self.frame.queue.push(Action::Files(FileEvent::Drop(Box::new(FileDrop {
            id,
            content,
            at,
            meta: DragMeta { mods, allowed, selected: operation },
            operation,
            prev_override,
        }))));
    }

    /// Whether the active hovering external drag is a pure plain-text drag.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn dragging_text(&self) -> bool {
        self.pointer.file_drag.over.as_ref().is_some_and(|o| matches!(o.payload, DragPayload::Text))
    }

    #[doc(hidden)] pub fn take_over_for_drop(&mut self) -> (FileDragId, Option<(String, Option<DragOperation>)>) {
        self.cancel_pending_uri_preview_read();
        let prev = self.pointer.file_drag.over.take();
        if prev.is_some() {
            self.stop_file_drag_edge_scroll();
        }
        let id = prev.as_ref().map(|o| o.id).unwrap_or_else(|| self.pointer.file_drag.alloc_id());
        let prev_override = prev.and_then(|o| {
            let aim = o.aimed.flatten()?;
            o.tx_op_override.map(|op| (aim.0, op))
        });
        (id, prev_override)
    }

    #[doc(hidden)] pub fn text_target_in_chain(&self, chain: &[usize]) -> Option<Target> {
        chain.iter().copied().find_map(|i| {
            let drop = self.tree.node(i).handlers.drop.as_ref()?;
            drop.takes_text_drop().then_some(Target { i, files: Vec::new(), rejected: Vec::new(), opaque: true })
        })
    }

    /// Whether an explicit `El::on_drop_text` target sits under window point `(x, y)`.
    #[cfg_attr(not(any(feature = "text-selection", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_explicit_text_drop_at(&self, x: f32, y: f32) -> bool {
        let chain = self.drop_hit_chain(Some((x, y)));
        self.text_target_in_chain(&chain).is_some()
    }

    /// Innermost editable `text_input` in `chain` that takes built-in plain-text drops, yielding
    /// to any explicit `El::on_drop_text` target at or inside it.
    #[doc(hidden)] pub fn input_text_drop_target_in_chain(&self, chain: &[usize]) -> Option<usize> {
        for &i in chain {
            if self.tree.node(i).handlers.drop.as_ref().is_some_and(|d| d.takes_text_drop()) {
                return None;
            }
            if let Some(ji) = self.textbox_input(i) && self.can_drop_text_into_input(ji) {
                return Some(ji);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn run_drop_text(
        &mut self,
        app: &mut dyn AppDriver,
        id: FileDragId,
        text: Rc<str>,
        at: Option<(f32, f32)>,
        meta: DragMeta,
        operation: Option<DragOperation>,
        prev_override: Option<(String, Option<DragOperation>)>,
        tx: &mut Tx,
    ) -> bool {
        self.cancel_pending_ask();
        self.edit.text_drag.set_external_caret(None);
        let chain = self.drop_hit_chain(at);
        if let Some(ji) = self.input_text_drop_target_in_chain(&chain) {
            let (mut ran, _, _) = self.set_drop_hover(app, None, None, tx);
            ran |= self.set_drop_hover_within(app, Vec::new(), None, tx);
            let inserted = self.run_external_text_drop_into_input(app, ji, &text, at, tx);
            if operation == Some(DragOperation::Ask) {
                self.pointer.file_drag.pending_ask_id = None;
                self.pointer.file_drag.pending_drop_finishes.push((id, None));
            }
            self.pointer.file_drag.last_drop_claimed = inserted;
            ran |= inserted;
            ran |= self.notify_file_drag_leave(app, tx);
            return ran;
        }
        let target = self.text_target_in_chain(&chain);
        let base_feedback = self.evaluate_target_feedback(app.states_ref(), target.as_ref(), id, &[], at, meta);
        let (mut ran, _, _) = self.set_drop_hover(app, None, None, tx);
        ran |= self.set_drop_hover_within(app, Vec::new(), None, tx);
        let mut claimed = false;
        let mut ask_armed = false;
        if let Some(Target { i, .. }) = target
            && let Some(drop) = self.tree.node(i).handlers.drop.as_deref().cloned()
        {
            let path = self.tree.node(i).path.clone();
            let mut resolved_op = operation.or_else(|| base_feedback.resolved_operation(meta.mods));
            let mut had_override = drop.feedback.is_some();
            if operation.is_none()
                && let Some((over_path, over_op)) = prev_override
                && over_path == path
            {
                resolved_op = over_op.filter(|&o| meta.allowed.contains(o));
                had_override = true;
            }
            let refused_by_feedback = operation.is_none() && had_override && resolved_op.is_none();
            if resolved_op == Some(DragOperation::Ask) && !refused_by_feedback && drop.on_drop_text.is_some() {
                self.pointer.file_drag.pending_ask_id = Some(id);
                ask_armed = true;
            }
            set_tx_drag(tx, Some(id), self.drop_point(&path, at), None, meta, resolved_op);
            if !refused_by_feedback && let Some(f) = &drop.on_drop_text {
                self.trace_event(format_args!("drop-text:{}:{path}", text.len()));
                f(app.states(), &text, tx);
                ran = true;
                claimed = true;
            }
            clear_tx_drag(tx);
        }
        if (!claimed || !ask_armed) && operation == Some(DragOperation::Ask) {
            self.pointer.file_drag.pending_ask_id = None;
            self.pointer.file_drag.pending_drop_finishes.push((id, None));
        }
        self.pointer.file_drag.last_drop_claimed = claimed;
        ran |= self.notify_file_drag_leave(app, tx);
        ran
    }
}
