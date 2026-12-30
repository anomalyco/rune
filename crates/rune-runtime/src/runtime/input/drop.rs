//! Files dragged onto a window from another app: `El::on_drop_files`, `El::accepts_files`,
//! `El::accepts_drag`, `El::drop_feedback`, `El::on_drop_hover`, `El::on_drop_move`,
//! `El::on_drop_rejected`, `El::on_drop_rejected_hover`, `El::on_drop_hover_within` and
//! `El::on_drop_move_within`.
use super::*;
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::drop::{DropFileHandlesFn, DropFilesFn};
use crate::el::{DropDescription, DropFeedback, DropHoverFn, FileDragId, PointerEvent};
use std::path::PathBuf;
use std::rc::Rc;

#[doc(hidden)] pub mod handles;
#[doc(hidden)] pub mod hold;
#[doc(hidden)] pub mod hover;
#[doc(hidden)] pub mod offer;
#[doc(hidden)] pub mod text;
use handles::DragPayload;
use hold::{FileHold, HoldEffect, HoldEvent, step_hold};

/// Modifier keys, source-allowed operations, and optional compositor-selected action
/// accompanying a file drag step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct DragMeta {
    pub mods: crate::Mods,
    pub allowed: DragOperations,
    pub selected: Option<DragOperation>,
}

impl DragMeta {
    fn copy_default() -> Self {
        Self { mods: crate::Mods::default(), allowed: DragOperations::COPY, selected: None }
    }
}

/// Boxed hover payload for [`FileEvent::Hover`].
#[doc(hidden)] pub struct FileHover {
    #[doc(hidden)] pub id: FileDragId,
    #[doc(hidden)] pub payload: DragPayload,
    #[doc(hidden)] pub at: Option<(f32, f32)>,
    #[doc(hidden)] pub meta: DragMeta,
}

/// Payload kind carried by [`FileDrop`].
#[doc(hidden)] pub enum DropContent {
    Paths(Rc<[PathBuf]>),
    Handles(Rc<[crate::FileHandle]>),
    Text(Rc<str>),
    FilesAndText { paths: Rc<[PathBuf]>, text: Rc<str> },
    Offer(Rc<[String]>),
}

/// Boxed drop payload for [`FileEvent::Drop`].
#[doc(hidden)] pub struct FileDrop {
    #[doc(hidden)] pub id: FileDragId,
    #[doc(hidden)] pub content: DropContent,
    #[doc(hidden)] pub at: Option<(f32, f32)>,
    #[doc(hidden)] pub meta: DragMeta,
    /// Operation already committed to the OS drop source (Windows OLE `*pdwEffect`), or
    /// `None` to compute it from the target during this drop.
    #[doc(hidden)] pub operation: Option<DragOperation>,
    /// Per-target `Tx::set_drop_operation` override captured while hovering before drop.
    #[doc(hidden)] pub prev_override: Option<(String, Option<DragOperation>)>,
}

/// One step of a file drag over the window, queued for the next frame.
#[doc(hidden)] pub enum FileEvent {
    /// The drag entered or moved. A position the platform can't give is `None`.
    Hover(Box<FileHover>),
    /// The drag moved (or its modifiers / allowed operations changed) over a target that follows
    /// it (`El::on_drop_move`), a passive observer (`El::on_drop_move_within`), or a hit chain
    /// with `El::accepts_drag` / `El::drop_feedback`; runs as a hover at the latest point.
    Move,
    Drop(Box<FileDrop>),
    Leave,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FileEvent>() <= 16);

#[derive(Default)]
#[doc(hidden)] pub struct FileDrag {
    /// Monotonic counter for allocating `FileDragId` on window drag enter.
    next_id: u64,
    /// Whether `App::on_file_drag` is registered on this window.
    has_window_hook: bool,
    /// The drag over the window (set when its step is queued, before it runs).
    #[doc(hidden)] pub over: Option<Over>,
    /// Drag id for which `App::on_file_drag(true)` ran and `false` has not yet run.
    notified_id: Option<FileDragId>,
    /// The drop target notified with `on_drop_hover(true)` (or, rejecting the drag,
    /// `on_drop_rejected_hover(true)`), and that callback, which still hears `false` after the
    /// element unmounts or starts to exit.
    hovered: Option<(Aim, Option<DropHoverFn>)>,
    /// Ancestors notified with `on_drop_hover_within(true)` (innermost first), with each
    /// element's kept callback so it still hears `false` after it unmounts or starts to exit.
    within_hovered: Vec<(String, DropHoverFn)>,
    /// File steps waiting for this frame's build (`hold_files`), or back on the queue after
    /// waiting one.
    hold: FileHold,
    /// Whether the most recent file drop was claimed by a Rune drop target.
    last_drop_claimed: bool,
    /// Pending `Ask` drop awaiting `Tx::finish_drop(id, action)` on Wayland v3+.
    pending_ask_id: Option<FileDragId>,
    /// Resolved `(id, action)` pairs queued for the host to commit on `wl_data_offer`.
    pending_drop_finishes: Vec<(FileDragId, Option<DragOperation>)>,
    /// Open external MIME-offer drop and its bounded read queue.
    offer: offer::DropOfferState,
}

impl FileDrag {
    fn alloc_id(&mut self) -> FileDragId {
        self.next_id = self.next_id.checked_add(1).expect("file drag id exhausted");
        FileDragId::from_non_zero(std::num::NonZeroU64::new(self.next_id).unwrap())
    }
}

/// A file drag over the window.
struct Over {
    id: FileDragId,
    payload: DragPayload,
    #[doc(hidden)] pub at: Option<(f32, f32)>,
    meta: DragMeta,
    last_moved: Option<(Option<(f32, f32)>, DragMeta)>,
    aimed: Option<Option<Aim>>,
    within_aimed: Vec<String>,
    checked_commit: u64,
    move_queued: bool,
    tx_op_override: Option<Option<DragOperation>>,
    tx_desc_override: Option<Option<DropDescription>>,
    feedback: Option<DropFeedback>,
}

/// A drop target's path, and whether it takes any of the dragged files (else it stops the drag
/// to reject it).
type Aim = (String, bool);

/// Where a drag or drop lands: the target node, whether it accepts any item (else it stops a
/// non-empty path drag to reject it), and whether its payload is opaque (no path list).
#[derive(Clone, Copy)]
struct Target {
    #[doc(hidden)] pub i: usize,
    accepted: bool,
    opaque: bool,
}

impl Target {
    fn opaque(i: usize) -> Self { Self { i, accepted: true, opaque: true } }
    fn accepted(&self) -> bool { self.accepted }
}

fn set_tx_drag(tx: &mut Tx, id: Option<FileDragId>, point: Option<PointerEvent>, paths: Option<Rc<[PathBuf]>>, meta: DragMeta, op: Option<DragOperation>) {
    tx.drag_id = id;
    tx.drop_point = point.map(Box::new);
    tx.drag_paths = paths;
    tx.drag_mods = meta.mods;
    tx.drag_operations = meta.allowed;
    tx.drop_operation = op;
    if let Some(cold) = tx.cold.as_deref_mut() {
        cold.drop_op_set = None;
        cold.drop_desc_set = None;
    }
}

fn clear_tx_drag(tx: &mut Tx) { set_tx_drag(tx, None, None, None, DragMeta::default(), None); }

impl capture::PointerState {
    #[inline]
    #[doc(hidden)] pub fn dragging_files(&self) -> bool { self.file_drag.over.is_some() }

    #[inline]
    #[doc(hidden)] pub fn file_drag_pos(&self) -> Option<(f32, f32)> {
        self.file_drag.over.as_ref().and_then(|o| o.at)
    }

    #[inline]
    #[doc(hidden)] pub fn files_held(&self) -> bool { matches!(self.file_drag.hold, FileHold::Released) }

    /// Drops the drag's target and the hover callback it would hear `false` on, unheard: their
    /// elements went with the state they were built for.
    #[inline]
    #[doc(hidden)] pub fn forget_drop_targets(&mut self) {
        if let Some(over) = &mut self.file_drag.over {
            over.aimed = None;
            over.within_aimed.clear();
            over.last_moved = None;
            over.tx_op_override = None;
            over.tx_desc_override = None;
            over.feedback = None;
        }
        self.file_drag.hovered = None;
        self.file_drag.within_hovered.clear();
    }

    #[doc(hidden)] pub fn drop_hover_key<'a>(&self, node: impl Fn(&str) -> Option<&'a Node>, accepted: bool) -> Option<String> {
        let ((path, _), _) = self.file_drag.hovered.as_ref().filter(|((_, a), _)| *a == accepted)?;
        Some(node(path).and_then(|n| n.key.as_deref()).unwrap_or(path.as_str()).to_owned())
    }

    /// Holds file steps for this frame's build when the tree changed since its last build.
    #[doc(hidden)] pub fn hold_files(&mut self, queue: ActionQueue, stale: bool) -> ActionQueue {
        let mut run = ActionQueue::default();
        for effect in step_hold(&mut self.file_drag.hold, HoldEvent::Frame { queue, stale }) {
            match effect {
                HoldEffect::Run(queue) => run = queue,
                HoldEffect::Prepend(_) => unreachable!("a frame only runs a queue"),
            }
        }
        run
    }

    #[inline]
    #[doc(hidden)] pub fn take_held_files(&mut self) -> Option<Vec<Queued>> {
        step_hold(&mut self.file_drag.hold, HoldEvent::Built).into_iter().find_map(|effect| match effect {
            HoldEffect::Prepend(files) => Some(files),
            HoldEffect::Run(_) => None,
        })
    }
}

impl RuntimeCore {
    /// A file drag from another app entered the window or moved over it, carrying `paths`; `at`
    /// is its position in points, or `None` when the platform doesn't say. The innermost
    /// [`El::on_drop_files`] under it that accepts the files hears `on_drop_hover(true)` next
    /// frame.
    pub fn drag_files(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>) {
        self.drag_files_with(paths, at, crate::Mods::default(), DragOperations::COPY);
    }

    /// [`Self::drag_files`] with explicit drag modifier keys and source-allowed operations.
    pub fn drag_files_with(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: DragOperations) {
        self.drag_files_with_selected(paths, at, mods, allowed, None);
    }

    #[doc(hidden)] pub fn drag_files_with_selected(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: DragOperations, selected: Option<DragOperation>) {
        self.drag_payload_with(DragPayload::Paths(paths.into()), at, mods, allowed, selected);
    }

    /// Drops any pending positioned `FileEvent::Hover` for `id` superseded by an `at: None`
    /// update before a frame could run it, preventing stale coordinates from painting a drop caret.
    fn drop_superseded_hovers(&mut self, id: FileDragId) -> bool {
        let before = self.frame.queue.len();
        self.frame.queue.retain(|a| {
            !matches!(a, Action::Files(FileEvent::Hover(h)) if h.id == id && h.at.is_some())
        });
        self.frame.queue.len() != before
    }

    fn drag_payload_with(&mut self, payload: DragPayload, at: Option<(f32, f32)>, mods: crate::Mods, allowed: DragOperations, selected: Option<DragOperation>) {
        self.cancel_pending_ask();
        let meta = DragMeta { mods, allowed, selected };
        let chain = self.drop_hit_chain(at);
        let aimed = (!self.chain_is_stateful(&chain, &payload))
            .then(|| self.drop_target_in_chain(&chain, None, &payload).map(|t| self.target_aim(&t)));
        let within_aimed = self.chain_within_hover_paths(&chain, &payload);
        let id = self.pointer.file_drag.over.as_ref().map(|o| o.id).unwrap_or_else(|| self.pointer.file_drag.alloc_id());
        if at.is_none() {
            self.edit.text_drag.set_external_caret(None);
            self.drop_superseded_hovers(id);
        }
        self.pointer.file_drag.over = Some(Over {
            id, payload: payload.clone(), at, meta, last_moved: None, aimed, within_aimed,
            checked_commit: self.commit.commits, move_queued: false, tx_op_override: None, tx_desc_override: None, feedback: None,
        });
        self.sync_file_drag_edge_scroll(at);
        self.frame.queue.push(Action::Files(FileEvent::Hover(Box::new(FileHover { id, payload, at, meta }))));
    }

    /// Arms, updates, or stops viewport edge auto-scroll for the active external drag.
    /// Returns `true` when edge auto-scroll just started running (or stopped with a pending
    /// scroll snap) so the host schedules a frame.
    fn sync_file_drag_edge_scroll(&mut self, at: Option<(f32, f32)>) -> bool {
        let was_running = self.scroll.drag_edge.running();
        let was_active = self.scroll.drag_edge.active();
        match at {
            Some((x, y)) => self.drag_edge_scroll_moved(x, y),
            None => self.stop_file_drag_edge_scroll(),
        }
        (!was_running && self.scroll.drag_edge.running())
            || (was_active && !self.scroll.drag_edge.active() && self.has_due_scroll_snap())
    }

    fn stop_file_drag_edge_scroll(&mut self) {
        if !crate::app_drag::is_globally_active() && self.pointer.press.held().is_none() {
            self.stop_drag_edge_scroll();
        }
    }

    /// The file drag is at `at`, with the files it entered with. Queues a step, and returns
    /// true, only when that changes the drop target or `on_drop_hover_within` set, moves over a
    /// target or ancestor that follows it (`El::on_drop_move` / `El::on_drop_move_within`, once
    /// a frame), moves/commits over a hit chain with `El::accepts_drag` / `El::drop_feedback`, or
    /// starts viewport edge auto-scroll (or leaves it with a due scroll snap).
    pub fn drag_files_to(&mut self, at: Option<(f32, f32)>) -> bool {
        let Some(meta) = self.pointer.file_drag.over.as_ref().map(|o| o.meta) else { return false };
        self.drag_files_to_with(at, meta.mods, meta.allowed)
    }

    /// [`Self::drag_files_to`] with updated modifier keys and source-allowed operations.
    pub fn drag_files_to_with(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: DragOperations) -> bool {
        let selected = self.pointer.file_drag.over.as_ref().and_then(|o| o.meta.selected);
        self.drag_files_to_with_selected(at, mods, allowed, selected)
    }

    #[doc(hidden)] pub fn drag_files_to_with_selected(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: DragOperations, selected: Option<DragOperation>) -> bool {
        self.drag_files_to_inner(at, mods, allowed, selected, false)
    }

    /// Re-evaluates external drop-target hover at the stationary drag position after a scroll
    /// (wheel, trackpad, momentum, or programmatic) shifted the content underneath.
    #[doc(hidden)] pub fn refresh_file_drag_hover_after_scroll(&mut self) -> bool {
        let Some((at, meta)) = self.pointer.file_drag.over.as_ref().and_then(|o| {
            let at = o.at.filter(|&(x, y)| self.in_viewport(x, y))?;
            Some((at, o.meta))
        }) else {
            return false;
        };
        self.drag_files_to_inner(Some(at), meta.mods, meta.allowed, meta.selected, true)
    }

    fn drag_files_to_inner(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: DragOperations, selected: Option<DragOperation>, content_moved: bool) -> bool {
        let Some(over) = &self.pointer.file_drag.over else { return false };
        let (id, meta) = (over.id, DragMeta { mods, allowed, selected });
        let (moved, meta_changed, payload) = (content_moved || over.at != at, over.meta != meta, over.payload.clone());
        let chain = self.drop_hit_chain(at);
        let within = self.chain_within_hover_paths(&chain, &payload);
        let within_same = within == over.within_aimed;
        let over_input_text = match &payload {
            DragPayload::Text | DragPayload::PathsAndText(_) => true,
            DragPayload::Offer(mimes) => {
                self.offer_target_in_chain(&chain).is_none()
                    && offer::pick_plain_text_mime(mimes).is_some()
            }
            _ => false,
        } && self.input_text_drop_target_in_chain(&chain).is_some();
        let had_external_caret = self.edit.text_drag.drop_caret().is_some();
        let (next_aimed, need_hover, want_move) = if self.chain_is_stateful(&chain, &payload) {
            (None, !within_same, moved || meta_changed || self.commit.commits != over.checked_commit)
        } else {
            let target = self.drop_target_in_chain(&chain, None, &payload).map(|t| self.target_aim(&t));
            let same = over.aimed.as_ref() == Some(&target) && within_same;
            let follows = same && at.is_some()
                && (over_input_text
                    || had_external_caret
                    || target.as_ref().is_some_and(|aim| self.drop_move_fn(aim).is_some())
                    || self.chain_has_move_within(&chain, &payload));
            (Some(target), !same, meta_changed || (moved && follows))
        };
        let dropped_hover = if at.is_none() {
            self.edit.text_drag.set_external_caret(None);
            self.drop_superseded_hovers(id)
        } else {
            false
        };
        let Some(over) = &mut self.pointer.file_drag.over else { return false };
        over.at = at;
        over.meta = meta;
        if content_moved && (need_hover || want_move) {
            over.last_moved = None;
        }
        let queued = if need_hover || (at.is_none() && (had_external_caret || dropped_hover)) {
            if let Some(target) = next_aimed { over.aimed = Some(target); }
            over.within_aimed = within;
            self.frame.queue.push(Action::Files(FileEvent::Hover(Box::new(FileHover { id, payload, at, meta }))));
            true
        } else if want_move && !std::mem::replace(&mut over.move_queued, true) {
            self.frame.queue.push(Action::Files(FileEvent::Move));
            true
        } else {
            false
        };
        let edge_woke = !content_moved
            && (moved || !self.scroll.drag_edge.active())
            && self.sync_file_drag_edge_scroll(at);
        queued || edge_woke
    }

    /// The file drag left the window, was cancelled, or the window hid.
    pub fn drag_files_leave(&mut self) {
        self.edit.text_drag.set_external_caret(None);
        if self.pointer.file_drag.over.take().is_none() { return; }
        self.cancel_drop_uri_preview();
        self.stop_file_drag_edge_scroll();
        self.frame.queue.push(Action::Files(FileEvent::Leave));
    }

    /// `paths` dropped at `at` (points, or `None` when the platform doesn't say).
    pub fn drop_files(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>) {
        let meta = DragMeta::copy_default();
        self.drop_files_with(paths, at, meta.mods, meta.allowed, None);
    }

    /// [`Self::drop_files`] with modifier keys, source-allowed operations, and an optional
    /// OS-committed [`DragOperation`].
    pub fn drop_files_with(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: DragOperations, operation: Option<DragOperation>) {
        let (id, prev_override) = self.take_over_for_drop();
        self.frame.queue.push(Action::Files(FileEvent::Drop(Box::new(FileDrop {
            id,
            content: DropContent::Paths(paths.into()),
            at,
            meta: DragMeta { mods, allowed, selected: operation },
            operation,
            prev_override,
        }))));
    }

    #[inline]
    pub fn dragging_files(&self) -> bool { self.pointer.dragging_files() }

    pub fn drop_hovered(&self) -> Option<String> { self.pointer.drop_hover_key(|p| self.node(p), true) }

    pub fn drop_rejected_hovered(&self) -> Option<String> { self.pointer.drop_hover_key(|p| self.node(p), false) }

    /// The resolved [`DropFeedback`] (chosen operation and optional Windows drop description) for
    /// the active file drag after its latest frame evaluation, or `None` when no drag is over
    /// the window or its first hover has not yet been evaluated.
    pub fn drop_feedback(&self) -> Option<&DropFeedback> {
        self.pointer.file_drag.over.as_ref().and_then(|o| o.feedback.as_ref())
    }

    /// Synchronously evaluates the accepted [`DragOperation`] for the currently active hovering
    /// external drag without waiting for the next frame tick (used by iOS
    /// `UIDropInteractionDelegate::dropInteraction:sessionDidUpdate:`).
    ///
    /// Reuses the cached frame `feedback` (including any `Tx::set_drop_operation` override) when
    /// it matches the current position, metadata, and commit; otherwise evaluates the hit chain
    /// and `El::drop_feedback` immediately.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn evaluate_drop_operation(&self, app: &dyn ViewDriver) -> Option<DragOperation> {
        let over = self.pointer.file_drag.over.as_ref()?;
        if let Some(fb) = &over.feedback
            && over.checked_commit == self.commit.commits
            && over.last_moved == Some((over.at, over.meta))
        {
            return fb.resolved_operation(over.meta.mods);
        }
        let chain = self.drop_hit_chain(over.at);
        let target = self.drop_target_in_chain(&chain, Some(app.states_ref()), &over.payload);
        let fb = self.evaluate_target_feedback_with_mimes(
            app.states_ref(),
            target.as_ref(),
            over.id,
            over.payload.paths_slice(),
            over.payload.mimes_slice(),
            over.at,
            over.meta,
        );
        fb.resolved_operation(over.meta.mods)
    }

    #[inline]
    #[doc(hidden)] pub fn hold_files(&mut self, mut queue: ActionQueue, stale: bool) -> ActionQueue {
        if stale && queue.iter().any(|a| matches!(a, Action::Files(_))) {
            queue.snapshot_modifiers(self.kbd.held_mods, self.kbd.key_modifier_state);
        }
        self.pointer.hold_files(queue, stale)
    }

    #[doc(hidden)] pub fn release_files(&mut self) {
        if let Some(held) = self.pointer.take_held_files() { self.frame.queue.prepend(held); }
    }

    #[inline]
    #[doc(hidden)] pub fn files_held(&self) -> bool { self.pointer.files_held() }

    #[inline]
    #[doc(hidden)] pub fn clear_drop_hits(&mut self) { self.hit.clear_drop_hits(); }

    #[inline]
    #[doc(hidden)] pub fn set_has_on_file_drag(&mut self, on: bool) { self.pointer.file_drag.has_window_hook = on; }

    /// Returns `(has_file_targets, has_text_targets, has_mime_offer_targets)` for the live,
    /// allowed view tree.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "ios", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn drop_target_kinds_all(&self) -> (bool, bool, bool) {
        let mut files = self.pointer.file_drag.has_window_hook;
        let mut text = false;
        let mut mimes = false;
        for i in self.tree.walk_present() {
            if self.subtree_exiting(i) || !self.allowed(i) {
                continue;
            }
            if let Some(d) = self.drop_spec(i) {
                files |= d.takes_drop() || d.claims_rejects() || d.observes_within();
                text |= d.takes_text_drop();
                mimes |= d.takes_offer_drop();
            }
            text |= self.can_drop_text_into_input(i);
            if files && text && mimes {
                break;
            }
        }
        (files, text, mimes)
    }

    /// Returns `(has_file_targets, has_text_targets)` for the live, allowed view tree.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "ios", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn drop_target_kinds(&self) -> (bool, bool) {
        let (files, text, _) = self.drop_target_kinds_all();
        (files, text)
    }

    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "ios", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn has_drop_targets(&self) -> bool {
        let (files, text, mimes) = self.drop_target_kinds_all();
        files || text || mimes
    }

    #[doc(hidden)] pub fn run_files(&mut self, app: &mut dyn AppDriver, event: FileEvent, tx: &mut Tx) -> bool {
        match event {
            FileEvent::Hover(hover) => {
                let FileHover { id, payload, at, meta } = *hover;
                if !self.scroll.drag_edge.active()
                    && let Some((x, y)) = self.pointer.file_drag_pos()
                {
                    self.drag_edge_scroll_moved(x, y);
                }
                self.hover_files(app, id, &payload, at, meta, true, tx)
            }
            FileEvent::Move => {
                let Some(over) = &mut self.pointer.file_drag.over else { return false };
                over.move_queued = false;
                let (id, payload, at, meta) = (over.id, over.payload.clone(), over.at, over.meta);
                self.hover_files(app, id, &payload, at, meta, false, tx)
            }
            FileEvent::Leave => {
                self.edit.text_drag.set_external_caret(None);
                let ran = self.clear_drop_hover(app, tx);
                ran | self.notify_file_drag_leave(app, tx)
            }
            FileEvent::Drop(drop) => {
                let FileDrop { id, content, at, meta, operation, prev_override } = *drop;
                match content {
                    DropContent::Paths(paths) => {
                        self.run_drop_paths(app, id, paths, at, meta, operation, prev_override, tx)
                    }
                    DropContent::Handles(handles) => {
                        self.run_drop_handles(app, id, handles, at, meta, operation, prev_override, tx)
                    }
                    DropContent::Text(text) => {
                        self.run_drop_text(app, id, text, at, meta, operation, prev_override, tx)
                    }
                    DropContent::Offer(mimes) => {
                        self.run_drop_offer(app, id, mimes, at, meta, operation, prev_override, tx)
                    }
                    DropContent::FilesAndText { paths, text } => {
                        let chain = self.drop_hit_chain(at);
                        if self.drop_target_in_chain(&chain, Some(app.states_ref()), &DragPayload::Paths(paths.clone())).is_some() {
                            self.run_drop_paths(app, id, paths, at, meta, operation, prev_override, tx)
                        } else {
                            self.run_drop_text(app, id, text, at, meta, operation, prev_override, tx)
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_drop_paths(&mut self, app: &mut dyn AppDriver, path: &str, list: &[PathBuf], on_paths: Option<&DropFilesFn>, on_handles: Option<&DropFileHandlesFn>, paths_tag: &str, handles_tag: &str, tx: &mut Tx) -> bool {
        let mut delivered = false;
        if let Some(f) = on_paths {
            self.trace_event(format_args!("{paths_tag}:{}:{path}", list.len()));
            f(app.states(), list, tx);
            delivered = true;
        }
        if let Some(f) = on_handles {
            let handles: Vec<crate::FileHandle> = list.iter().map(crate::FileHandle::from_path).collect();
            self.trace_event(format_args!("{handles_tag}:{}:{path}", handles.len()));
            f(app.states(), &handles, tx);
            delivered = true;
        }
        delivered
    }

    #[allow(clippy::too_many_arguments)]
    fn run_drop_paths(&mut self, app: &mut dyn AppDriver, id: FileDragId, paths: Rc<[PathBuf]>, at: Option<(f32, f32)>, meta: DragMeta, operation: Option<DragOperation>, prev_override: Option<(String, Option<DragOperation>)>, tx: &mut Tx) -> bool {
        self.cancel_pending_ask();
        let chain = self.drop_hit_chain(at);
        let payload = DragPayload::Paths(paths.clone());
        let target = self.drop_target_in_chain(&chain, Some(app.states_ref()), &payload);
        let base_feedback = self.evaluate_target_feedback(app.states_ref(), target.as_ref(), id, &paths, at, meta);
        // Partition only on drop and before `clear_drop_hover` can mutate app state; reuse the
        // `accepts_drag` verdict from target selection and borrow `paths` when unfiltered.
        let split = target.and_then(|t| {
            let drop = self.drop_spec(t.i)?;
            (t.accepted && drop.accepts.is_some()).then(|| drop.split(None, &paths))
        });
        let mut ran = self.clear_drop_hover(app, tx);
        let (mut claimed, mut ask_armed) = (false, false);
        if let Some(Target { i, accepted, .. }) = target
            && let Some(drop) = self.tree.node(i).handlers.drop.as_deref().cloned()
        {
            let (files, rejected): (&[PathBuf], &[PathBuf]) = match &split {
                Some((files, rejected)) => (files, rejected),
                None if accepted => (&paths, &[]),
                None => (&[], &paths),
            };
            let path = self.tree.node(i).path.clone();
            let mut resolved_op = operation.or_else(|| base_feedback.resolved_operation(meta.mods));
            let mut had_override = drop.feedback.is_some();
            if operation.is_none() && let Some((over_path, over_op)) = prev_override && over_path == path {
                resolved_op = over_op.filter(|&o| meta.allowed.contains(o));
                had_override = true;
            }
            let refused_by_feedback = operation.is_none() && had_override && resolved_op.is_none();
            if resolved_op == Some(DragOperation::Ask) && !files.is_empty() && !refused_by_feedback {
                self.pointer.file_drag.pending_ask_id = Some(id);
                ask_armed = true;
            }
            set_tx_drag(tx, Some(id), self.drop_point(&path, at), Some(paths.clone()), meta, resolved_op);
            if !files.is_empty() && !refused_by_feedback
                && self.deliver_drop_paths(app, &path, files, drop.on_drop.as_ref(), drop.on_drop_handles.as_ref(), "drop-files", "drop-file-handles", tx)
            {
                ran = true;
                claimed = true;
            }
            if !rejected.is_empty() {
                if self.deliver_drop_paths(app, &path, rejected, drop.on_reject.as_ref(), drop.on_reject_handles.as_ref(), "drop-rejected", "drop-rejected-file-handles", tx) {
                    ran = true;
                    claimed = true;
                }
                if drop.claims_rejects() && !refused_by_feedback { claimed = true; }
            }
            clear_tx_drag(tx);
        }
        if (!claimed || !ask_armed) && operation == Some(DragOperation::Ask) {
            self.pointer.file_drag.pending_ask_id = None;
            self.pointer.file_drag.pending_drop_finishes.push((id, None));
        }
        self.pointer.file_drag.last_drop_claimed = claimed;
        ran | self.notify_file_drag_leave(app, tx)
    }
}
