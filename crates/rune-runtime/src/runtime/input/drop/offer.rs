//! External MIME-offer drag/drop routing (`El::on_drop_offer`) and bounded async payload reads
//! (`Tx::read_drop_format`, `Tx::cancel_drop_read`, `Tx::finish_drop`).

use std::rc::Rc;

use super::{
    DragMeta, DragPayload, DropContent, FileDrop, FileEvent, RuntimeCore, Target, clear_tx_drag,
    set_tx_drag,
};
use crate::Tx;
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::drop::{
    DropOffer, DropReadError, DropReadFn, DropReadRequest, MAX_DROP_FORMAT_BYTES, PendingDropReadOp,
};
use crate::el::FileDragId;
use crate::runtime::{Action, AppDriver};

/// Upper bound when falling back from an unclaimed MIME offer to a sibling `on_drop_text` or
/// editable text input.
const MAX_TEXT_FALLBACK_BYTES: usize = 1024 * 1024;

/// Picks the preferred UTF-8/plain-text MIME from an advertised offer list, if any.
pub(super) fn pick_plain_text_mime(mimes: &[String]) -> Option<&str> {
    const PREFERRED: &[&str] = &[
        "text/plain;charset=utf-8",
        "text/plain;charset=UTF-8",
        "UTF8_STRING",
        "text/plain",
    ];
    for &want in PREFERRED {
        if let Some(found) = mimes.iter().find(|m| m.as_str() == want) {
            return Some(found.as_str());
        }
    }
    mimes
        .iter()
        .find(|m| m.eq_ignore_ascii_case("text/plain;charset=utf-8"))
        .map(String::as_str)
}

struct OpenDropOffer {
    id: FileDragId,
    mimes: Rc<[String]>,
}

enum ActiveDropReadKind {
    Callback(DropReadFn),
    TextFallback {
        at: Option<(f32, f32)>,
        meta: DragMeta,
        operation: Option<DragOperation>,
        prev_override: Option<(String, Option<DragOperation>)>,
    },
}

struct ActiveDropRead {
    read_id: u64,
    drag_id: FileDragId,
    dispatched: bool,
    kind: ActiveDropReadKind,
}

/// Runtime state for the currently open external MIME-offer drop and its bounded read queue.
#[derive(Default)]
pub(super) struct DropOfferState {
    open: Option<OpenDropOffer>,
    next_read_id: u64,
    active_read: Option<ActiveDropRead>,
    pending_requests: Vec<DropReadRequest>,
    pending_cancels: Vec<FileDragId>,
}

impl DropOfferState {
    #[inline]
    pub(super) fn has_pending(&self) -> bool {
        self.open.is_some()
            || !self.pending_requests.is_empty()
            || !self.pending_cancels.is_empty()
    }

    #[inline]
    pub(super) fn is_open(&self, id: FileDragId) -> bool {
        self.open.as_ref().is_some_and(|o| o.id == id)
    }

    fn alloc_read_id(&mut self) -> u64 {
        self.next_read_id = self.next_read_id.wrapping_add(1).max(1);
        self.next_read_id
    }
}

impl RuntimeCore {
    /// An external MIME-offer drag entered the window at `at` advertising `mimes`, without reading
    /// any payload bytes during hover.
    pub fn drag_offer(&mut self, mimes: Vec<String>, at: Option<(f32, f32)>) {
        self.drag_offer_with(mimes, at, crate::Mods::default(), DragOperations::COPY);
    }

    /// [`Self::drag_offer`] with explicit drag modifier keys and source-allowed operations.
    pub fn drag_offer_with(
        &mut self,
        mimes: Vec<String>,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
    ) {
        self.drag_offer_with_selected(mimes, at, mods, allowed, None);
    }

    #[doc(hidden)]
    pub fn drag_offer_with_selected(
        &mut self,
        mimes: Vec<String>,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        selected: Option<DragOperation>,
    ) {
        self.drag_payload_with(DragPayload::Offer(mimes.into()), at, mods, allowed, selected);
    }

    /// An external MIME-offer drag advertising `mimes` dropped at `at`.
    pub fn drop_offer(&mut self, mimes: Vec<String>, at: Option<(f32, f32)>) {
        let meta = DragMeta::copy_default();
        self.drop_offer_with(mimes, at, meta.mods, meta.allowed, None);
    }

    /// [`Self::drop_offer`] with modifier keys, source-allowed operations, and an optional
    /// OS-selected [`DragOperation`].
    pub fn drop_offer_with(
        &mut self,
        mimes: Vec<String>,
        at: Option<(f32, f32)>,
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    ) {
        let (id, prev_override) = self.take_over_for_drop();
        self.frame.queue.push(Action::Files(FileEvent::Drop(Box::new(FileDrop {
            id,
            content: DropContent::Offer(mimes.into()),
            at,
            meta: DragMeta { mods, allowed, selected: operation },
            operation,
            prev_override,
        }))));
    }

    pub(super) fn offer_target_in_chain(&self, chain: &[usize]) -> Option<Target> {
        chain.iter().copied().find_map(|i| {
            let drop = self.tree.node(i).handlers.drop.as_ref()?;
            drop.takes_offer_drop()
                .then_some(Target { i, files: Vec::new(), rejected: Vec::new(), opaque: true })
        })
    }

    /// Cancels any active read for `drag_id`, queueing `Err(DropReadError::Cancelled)` when the
    /// read belongs to an app callback and forwarding a cancel to the host if already dispatched.
    pub(super) fn cancel_active_drop_read(&mut self, drag_id: FileDragId) {
        let matches = self
            .pointer
            .file_drag
            .offer
            .active_read
            .as_ref()
            .is_some_and(|r| r.drag_id == drag_id);
        if !matches {
            return;
        }
        let Some(active) = self.pointer.file_drag.offer.active_read.take() else {
            return;
        };
        if active.dispatched {
            if !self.pointer.file_drag.offer.pending_cancels.contains(&drag_id) {
                self.pointer.file_drag.offer.pending_cancels.push(drag_id);
            }
        } else {
            self.pointer
                .file_drag
                .offer
                .pending_requests
                .retain(|req| req.read_id != active.read_id);
        }
        if let ActiveDropReadKind::Callback(cb) = active.kind {
            self.frame.queue.push(Action::DropFormatRead(cb, Err(DropReadError::Cancelled)));
        }
    }

    /// Closes any currently open MIME-offer drop without committing (called when a new drag enters
    /// or another drop supersedes it).
    pub(super) fn cancel_open_drop_offer(&mut self) {
        if let Some(open) = self.pointer.file_drag.offer.open.take() {
            self.cancel_active_drop_read(open.id);
            self.pointer.file_drag.pending_drop_finishes.push((open.id, None));
        }
    }

    /// Closes an open MIME-offer drop matching `id` with `action`. Returns `true` if `id` matched.
    pub(super) fn finish_open_drop_offer(
        &mut self,
        id: FileDragId,
        action: Option<DragOperation>,
    ) -> bool {
        if !self.pointer.file_drag.offer.is_open(id) {
            return false;
        }
        self.pointer.file_drag.offer.open = None;
        self.cancel_active_drop_read(id);
        self.pointer.file_drag.pending_drop_finishes.push((id, action));
        true
    }

    /// Latches `Tx::read_drop_format` and `Tx::cancel_drop_read` requests in exact call order.
    pub(super) fn latch_drop_read_ops(&mut self, tx: &mut Tx) {
        let ops = tx.take_cold(|cold| &mut cold.drop_read_ops);
        for op in ops {
            match op {
                PendingDropReadOp::Cancel(drag_id) => {
                    self.cancel_active_drop_read(drag_id);
                }
                PendingDropReadOp::Read { drag_id, mime, max_bytes, cb } => {
                    let Some(cb) = cb.take() else { continue };
                    let offered = !mime.is_empty()
                        && self
                            .pointer
                            .file_drag
                            .offer
                            .open
                            .as_ref()
                            .is_some_and(|o| o.id == drag_id && o.mimes.iter().any(|m| m == &mime));
                    if !offered {
                        self.frame
                            .queue
                            .push(Action::DropFormatRead(cb, Err(DropReadError::Unavailable)));
                        continue;
                    }
                    self.cancel_active_drop_read(drag_id);
                    let read_id = self.pointer.file_drag.offer.alloc_read_id();
                    let max_bytes = max_bytes.min(MAX_DROP_FORMAT_BYTES);
                    self.pointer.file_drag.offer.active_read = Some(ActiveDropRead {
                        read_id,
                        drag_id,
                        dispatched: false,
                        kind: ActiveDropReadKind::Callback(cb),
                    });
                    self.pointer.file_drag.offer.pending_requests.push(
                        DropReadRequest::from_parts(read_id, drag_id, mime, max_bytes),
                    );
                }
            }
        }
    }

    /// Drains pending `Tx::cancel_drop_read` notifications for already-dispatched drop reads.
    /// Hosts should process these before [`Self::take_drop_read_requests`].
    pub fn take_drop_read_cancels(&mut self) -> Vec<FileDragId> {
        std::mem::take(&mut self.pointer.file_drag.offer.pending_cancels)
    }

    /// Drains outbound [`DropReadRequest`]s queued by [`Tx::read_drop_format`] in FIFO order.
    pub fn take_drop_read_requests(&mut self) -> Vec<DropReadRequest> {
        let reqs = std::mem::take(&mut self.pointer.file_drag.offer.pending_requests);
        if !reqs.is_empty()
            && let Some(active) = &mut self.pointer.file_drag.offer.active_read
            && reqs.iter().any(|r| r.read_id == active.read_id)
        {
            active.dispatched = true;
        }
        reqs
    }

    /// Settles an outbound [`DropReadRequest`] by `read_id`, queueing its callback (or fallback
    /// plain-text drop) for the next frame. Unknown, stale, or already-cancelled IDs return
    /// `false`.
    pub fn complete_drop_read(
        &mut self,
        read_id: u64,
        result: Result<Vec<u8>, DropReadError>,
    ) -> bool {
        let matches = self
            .pointer
            .file_drag
            .offer
            .active_read
            .as_ref()
            .is_some_and(|r| r.read_id == read_id);
        if !matches {
            return false;
        }
        let Some(active) = self.pointer.file_drag.offer.active_read.take() else {
            return false;
        };
        if !active.dispatched {
            self.pointer
                .file_drag
                .offer
                .pending_requests
                .retain(|r| r.read_id != read_id);
        }
        match active.kind {
            ActiveDropReadKind::Callback(cb) => {
                self.frame.queue.push(Action::DropFormatRead(cb, result));
                true
            }
            ActiveDropReadKind::TextFallback { at, meta, operation, prev_override } => {
                let drag_id = active.drag_id;
                if self.pointer.file_drag.offer.is_open(drag_id) {
                    self.pointer.file_drag.offer.open = None;
                }
                let text = result.ok().and_then(|bytes| String::from_utf8(bytes).ok());
                if let Some(text) = text {
                    if operation != Some(DragOperation::Ask) {
                        let finish_op = operation.or_else(|| {
                            meta.allowed.contains(DragOperation::Copy).then_some(DragOperation::Copy)
                        });
                        self.pointer.file_drag.pending_drop_finishes.push((drag_id, finish_op));
                    }
                    self.frame.queue.push(Action::Files(FileEvent::Drop(Box::new(FileDrop {
                        id: drag_id,
                        content: DropContent::Text(Rc::from(text)),
                        at,
                        meta,
                        operation,
                        prev_override,
                    }))));
                    true
                } else {
                    self.pointer.file_drag.pending_drop_finishes.push((drag_id, None));
                    false
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_drop_offer(
        &mut self,
        app: &mut dyn AppDriver,
        id: FileDragId,
        mimes: Rc<[String]>,
        at: Option<(f32, f32)>,
        meta: DragMeta,
        operation: Option<DragOperation>,
        prev_override: Option<(String, Option<DragOperation>)>,
        tx: &mut Tx,
    ) -> bool {
        self.cancel_pending_ask();
        self.edit.text_drag.set_external_caret(None);
        let chain = self.drop_hit_chain(at);
        let target = self.offer_target_in_chain(&chain);
        if target.is_none()
            && let Some(text_mime) = pick_plain_text_mime(&mimes)
            && (self.input_text_drop_target_in_chain(&chain).is_some()
                || self.text_target_in_chain(&chain).is_some())
        {
            let ran = self.clear_drop_hover(app, tx);
            let mime = text_mime.to_owned();
            self.pointer.file_drag.offer.open = Some(OpenDropOffer { id, mimes });
            let read_id = self.pointer.file_drag.offer.alloc_read_id();
            self.pointer.file_drag.offer.active_read = Some(ActiveDropRead {
                read_id,
                drag_id: id,
                dispatched: false,
                kind: ActiveDropReadKind::TextFallback { at, meta, operation, prev_override },
            });
            self.pointer.file_drag.offer.pending_requests.push(DropReadRequest::from_parts(
                read_id,
                id,
                mime,
                MAX_TEXT_FALLBACK_BYTES,
            ));
            self.pointer.file_drag.last_drop_claimed = true;
            return ran | self.notify_file_drag_leave(app, tx);
        }
        let base_feedback = self.evaluate_target_feedback_with_mimes(
            app.states_ref(),
            target.as_ref(),
            id,
            &[],
            &mimes,
            at,
            meta,
        );
        let mut ran = self.clear_drop_hover(app, tx);
        let mut claimed = false;
        if let Some(Target { i, .. }) = target
            && let Some(drop) = self.tree.node(i).handlers.drop.as_deref().cloned()
        {
            let path = self.tree.node(i).path.clone();
            let mut resolved_op = operation.or_else(|| base_feedback.resolved_operation(meta.mods));
            let mut had_override = drop.feedback.is_some();
            let mut override_refused =
                drop.feedback.is_some() && base_feedback.accepted_operations().is_empty();
            if let Some((over_path, over_op)) = prev_override
                && over_path == path
            {
                let constrained = over_op.filter(|&o| meta.allowed.contains(o));
                override_refused = constrained.is_none();
                if operation.is_none() {
                    resolved_op = constrained;
                }
                had_override = true;
            }
            let refused_by_feedback =
                override_refused || (operation.is_none() && had_override && resolved_op.is_none());
            if !refused_by_feedback && let Some(f) = &drop.on_drop_offer {
                self.pointer.file_drag.offer.open =
                    Some(OpenDropOffer { id, mimes: mimes.clone() });
                let offer = DropOffer::new(id, &mimes, meta.allowed, resolved_op);
                set_tx_drag(tx, Some(id), self.drop_point(&path, at), None, meta, resolved_op);
                self.trace_event(format_args!("drop-offer:{}:{path}", mimes.len()));
                f(app.states(), &offer, tx);
                clear_tx_drag(tx);
                ran = true;
                claimed = true;
            }
        }
        if !claimed {
            self.pointer.file_drag.pending_drop_finishes.push((id, None));
        }
        self.pointer.file_drag.last_drop_claimed = claimed;
        ran | self.notify_file_drag_leave(app, tx)
    }
}
