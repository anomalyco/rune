//! Cross-target `FileHandle` drag/drop payload and routing (`El::on_drop_file_handles`,
//! `El::on_drop_rejected_file_handles`, and web opaque drag-over hover).
use std::path::PathBuf;
use std::rc::Rc;

use super::{DragMeta, DropContent, FileDrop, FileEvent, RuntimeCore, clear_tx_drag, set_tx_drag};
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::{DropFeedback, DropInfo, FileDragId};
use crate::runtime::{Action, AppDriver};
use crate::{FileHandle, Tx};

#[doc(hidden)] pub fn reported_hover_op(feedback: &DropFeedback, meta: DragMeta) -> Option<DragOperation> {
    let accepted = feedback.accepted_operations();
    if accepted.is_empty() { return None; }
    meta.selected
        .filter(|&op| accepted.contains(op))
        .or_else(|| feedback.resolved_operation(meta.mods))
}

/// Payload carried by an active external drag while hovering over a window.
#[derive(Clone)]
#[doc(hidden)] pub enum DragPayload {
    /// Desktop / path-backed drag with known filesystem paths.
    Paths(Rc<[PathBuf]>),
    /// Web / handle drag whose filenames are hidden by the browser until `drop`.
    /// `El::on_drop_file_handles` targets optimistically accept during hover and filter on drop.
    OpaqueHandles,
    /// Plain-text drag (`El::on_drop_text`); the text itself arrives on drop.
    Text,
    /// Desktop drag carrying both local filesystem paths and plain text. Files win whenever a
    /// target accepts (or claims to reject) them; otherwise an `El::on_drop_text` target takes
    /// the drag as text.
    PathsAndText(Rc<[PathBuf]>),
    /// External MIME-offer drag (`El::on_drop_offer`); advertised MIME types are known on hover
    /// and payload bytes are read only after drop via `Tx::read_drop_format`.
    Offer(Rc<[String]>),
}

impl DragPayload {
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        match self {
            Self::Paths(paths) => paths.is_empty(),
            Self::Offer(mimes) => mimes.is_empty(),
            Self::OpaqueHandles | Self::Text | Self::PathsAndText(_) => false,
        }
    }

    #[doc(hidden)] pub fn is_file_drag(&self) -> bool {
        match self {
            Self::Paths(paths) | Self::PathsAndText(paths) => !paths.is_empty(),
            Self::OpaqueHandles => true,
            Self::Text | Self::Offer(_) => false,
        }
    }

    #[doc(hidden)] pub fn paths_slice(&self) -> &[PathBuf] {
        match self {
            Self::Paths(paths) | Self::PathsAndText(paths) => paths,
            Self::OpaqueHandles | Self::Text | Self::Offer(_) => &[],
        }
    }

    #[doc(hidden)] pub fn mimes_slice(&self) -> &[String] {
        match self {
            Self::Offer(mimes) => mimes,
            Self::Paths(_) | Self::OpaqueHandles | Self::Text | Self::PathsAndText(_) => &[],
        }
    }

    #[doc(hidden)] pub fn tx_paths(&self) -> Option<Rc<[PathBuf]>> {
        match self {
            Self::Paths(paths) => Some(paths.clone()),
            Self::PathsAndText(paths) if !paths.is_empty() => Some(paths.clone()),
            Self::OpaqueHandles | Self::Text | Self::PathsAndText(_) | Self::Offer(_) => None,
        }
    }

    #[doc(hidden)] pub fn is_opaque(&self) -> bool {
        matches!(self, Self::OpaqueHandles | Self::Text | Self::Offer(_))
    }
}

/// Resolved target for a cross-target `FileHandle` drop.
#[doc(hidden)] pub struct HandleTarget {
    pub i: usize,
    pub files: Vec<FileHandle>,
    pub rejected: Vec<FileHandle>,
}

impl RuntimeCore {
    /// An opaque handle-based file drag (such as a browser `dragenter`/`dragover` where file
    /// names are hidden until `drop`) entered the window at `at`. The innermost
    /// [`El::on_drop_file_handles`] under `at` hears `on_drop_hover(true)` next frame.
    pub fn drag_file_handles(&mut self, at: Option<(f32, f32)>) {
        self.drag_file_handles_with(at, crate::Mods::default(), DragOperations::COPY);
    }

    /// [`Self::drag_file_handles`] with explicit drag modifier keys and source-allowed operations.
    pub fn drag_file_handles_with(
        &mut self,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
    ) {
        self.drag_payload_with(DragPayload::OpaqueHandles, at, mods, allowed, None);
    }

    /// Cross-target `handles` dropped at `at` (points, or `None` when the platform doesn't say).
    pub fn drop_file_handles(&mut self, handles: Vec<FileHandle>, at: Option<(f32, f32)>) {
        let meta = DragMeta::copy_default();
        self.drop_file_handles_with(handles, at, meta.mods, meta.allowed, None);
    }

    /// [`Self::drop_file_handles`] with modifier keys, source-allowed operations, and an optional
    /// host-committed [`DragOperation`].
    pub fn drop_file_handles_with(
        &mut self,
        handles: Vec<FileHandle>,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    ) {
        let prev = self.pointer.file_drag.over.take();
        let id = prev.as_ref().map(|o| o.id).unwrap_or_else(|| self.pointer.file_drag.alloc_id());
        let prev_override = prev.and_then(|o| {
            let aim = o.aimed.flatten()?;
            o.tx_op_override.map(|op| (aim.0, op))
        });
        self.frame.queue.push(Action::Files(FileEvent::Drop(Box::new(FileDrop {
            id,
            content: DropContent::Handles(handles.into()),
            at,
            meta: DragMeta { mods, allowed, selected: operation },
            operation,
            prev_override,
        }))));
    }

    /// Whether the most recent file drop was claimed by a Rune drop target (and clears the flag).
    /// Used by the web host to fall back to focused text-field file paste only when no drop
    /// target claimed the drop.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_arch = "wasm32")), allow(dead_code))]
    #[doc(hidden)] pub fn take_last_drop_claimed(&mut self) -> bool {
        std::mem::take(&mut self.pointer.file_drag.last_drop_claimed)
    }

    #[doc(hidden)] pub fn notify_file_drag_enter(
        &mut self,
        app: &mut dyn AppDriver,
        id: FileDragId,
        payload: &DragPayload,
        meta: DragMeta,
        tx: &mut Tx,
    ) -> bool {
        if !payload.is_file_drag() {
            return self.notify_file_drag_leave(app, tx);
        }
        if self.pointer.file_drag.notified_id == Some(id) { return false; }
        let mut ran = false;
        if self.pointer.file_drag.notified_id.replace(id).is_some() && app.has_on_file_drag() {
            self.trace_event("file-drag:false");
            clear_tx_drag(tx);
            app.on_file_drag(false, tx);
            clear_tx_drag(tx);
            ran = true;
        }
        if app.has_on_file_drag() {
            self.trace_event("file-drag:true");
            set_tx_drag(tx, Some(id), None, payload.tx_paths(), meta, None);
            app.on_file_drag(true, tx);
            clear_tx_drag(tx);
            ran = true;
        }
        ran
    }

    #[doc(hidden)] pub fn notify_file_drag_leave(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        if self.pointer.file_drag.notified_id.take().is_none() || !app.has_on_file_drag() { return false; }
        self.trace_event("file-drag:false");
        clear_tx_drag(tx);
        app.on_file_drag(false, tx);
        clear_tx_drag(tx);
        true
    }

    #[doc(hidden)] pub fn cancel_pending_ask(&mut self) {
        if let Some(old_ask) = self.pointer.file_drag.pending_ask_id.take() {
            self.pointer.file_drag.pending_drop_finishes.push((old_ask, None));
        }
        self.cancel_open_drop_offer();
    }

    /// Updates modifier keys on an active hovering file drag (used on Wayland when
    /// `WindowEvent::ModifiersChanged` fires mid-drag).
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn update_drag_mods(&mut self, mods: crate::Mods) -> bool {
        let Some((at, allowed, selected, prev_mods)) = self.pointer.file_drag.over.as_ref().map(|o| (o.at, o.meta.allowed, o.meta.selected, o.meta.mods)) else {
            return false;
        };
        if prev_mods == mods { return false; }
        self.drag_files_to_with_selected(at, mods, allowed, selected)
    }

    /// Latches `Tx::finish_drop(id, operation)` requests against any pending `Ask` drop.
    #[doc(hidden)] pub fn latch_drop_finishes(&mut self, tx: &mut Tx) {
        self.latch_drop_read_ops(tx);
        let finishes = tx.take_cold(|cold| &mut cold.drop_finishes);
        for (id, action) in finishes {
            if self.pointer.file_drag.pending_ask_id == Some(id) {
                self.pointer.file_drag.pending_ask_id = None;
                self.pointer.file_drag.pending_drop_finishes.push((id, action));
            } else {
                let _ = self.finish_open_drop_offer(id, action);
            }
        }
    }

    /// Whether an `Ask` or MIME-offer drop is waiting for `Tx::finish_drop` or has a resolved
    /// finish / read request ready for the host to forward to the OS offer.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn has_pending_drop_finish(&self) -> bool {
        self.pointer.file_drag.pending_ask_id.is_some()
            || !self.pointer.file_drag.pending_drop_finishes.is_empty()
            || self.pointer.file_drag.offer.has_pending()
    }

    /// Drains resolved `Tx::finish_drop` requests for the host to forward to Wayland `wl_data_offer`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_drop_finishes(&mut self) -> Vec<(FileDragId, Option<DragOperation>)> {
        std::mem::take(&mut self.pointer.file_drag.pending_drop_finishes)
    }

    fn drop_handle_target_in_chain(
        &self,
        chain: &[usize],
        handles: &[FileHandle],
    ) -> Option<HandleTarget> {
        chain.iter().copied().find_map(|i| {
            let drop = self.tree.node(i).handlers.drop.as_ref()?;
            if !drop.takes_handle_drop() && !drop.claims_rejects_handles() {
                return None;
            }
            let (files, rejected) = drop.split_handles(handles);
            (!files.is_empty() || (!rejected.is_empty() && drop.claims_rejects_handles()))
                .then_some(HandleTarget { i, files, rejected })
        })
    }

    fn evaluate_handle_feedback(
        &self,
        states: crate::states::StatesRef<'_>,
        target: Option<&HandleTarget>,
        id: FileDragId,
        at: Option<(f32, f32)>,
        meta: DragMeta,
    ) -> DropFeedback {
        let Some(t) = target else { return DropFeedback::none() };
        let Some(drop) = self.tree.node(t.i).handlers.drop.as_deref() else { return DropFeedback::none() };
        if let Some(f) = &drop.feedback {
            let point = self.drop_point(&self.tree.node(t.i).path, at);
            let info = DropInfo { id, paths: &[], point, mods: meta.mods, allowed: meta.allowed, mimes: &[] };
            return f(states, &info).constrain(meta.allowed);
        }
        let accepts_drop = !t.files.is_empty() || (!t.rejected.is_empty() && drop.on_reject_handles.is_some());
        let op = (accepts_drop && meta.allowed.contains(DragOperation::Copy)).then_some(DragOperation::Copy);
        DropFeedback::new(op)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn run_drop_handles(
        &mut self,
        app: &mut dyn AppDriver,
        id: FileDragId,
        handles: Rc<[FileHandle]>,
        at: Option<(f32, f32)>,
        meta: DragMeta,
        operation: Option<DragOperation>,
        prev_override: Option<(String, Option<DragOperation>)>,
        tx: &mut Tx,
    ) -> bool {
        self.cancel_pending_ask();
        let chain = self.drop_hit_chain(at);
        let target = self.drop_handle_target_in_chain(&chain, &handles);
        let base_feedback = self.evaluate_handle_feedback(app.states_ref(), target.as_ref(), id, at, meta);
        let (mut ran, _, _) = self.set_drop_hover(app, None, None, tx);
        ran |= self.set_drop_hover_within(app, Vec::new(), None, tx);
        let mut claimed = false;
        if let Some(HandleTarget { i, files, rejected }) = target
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
            set_tx_drag(tx, Some(id), self.drop_point(&path, at), None, meta, resolved_op);
            if !files.is_empty() && !refused_by_feedback && let Some(f) = &drop.on_drop_handles {
                self.trace_event(format_args!("drop-file-handles:{}:{path}", files.len()));
                f(app.states(), &files, tx);
                ran = true;
                claimed = true;
            }
            if !rejected.is_empty() {
                if let Some(f) = &drop.on_reject_handles {
                    self.trace_event(format_args!("drop-rejected-file-handles:{}:{path}", rejected.len()));
                    f(app.states(), &rejected, tx);
                    ran = true;
                    claimed = true;
                } else if drop.claims_rejects_handles() && !refused_by_feedback {
                    claimed = true;
                }
            }
            clear_tx_drag(tx);
        }
        self.pointer.file_drag.last_drop_claimed = claimed;
        ran |= self.notify_file_drag_leave(app, tx);
        ran
    }
}
