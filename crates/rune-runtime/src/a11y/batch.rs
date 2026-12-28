//! `Send`able accessibility commit batches and deferred `Role::TextRun` payloads shared between
//! `rune-runtime-a11y` (UI-thread extraction, lock-free against [`SharedA11yTree`]) and
//! `rune-host::a11y_host::worker` (off-thread `rune-a11y` worker commit) as well as synchronous
//! headless/mobile targets.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]

use std::cell::Cell;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_a11y::{
    A11yTree as CanonicalTree, BridgeChangeHandler, DetachMode, Node as AkNode,
    NodeId as AkId, Rect as AkRect, Role, SharedA11yTree, TextDirection, TextSelection, TreeId,
    TreeInfo, TreeTx, UpdateKind,
};
use rune_motion::NodeId;

use crate::a11y::tree::{Walk, round};
use crate::runtime::semantic::hooks::{
    ANNOUNCER, Changes, Line, ROOT, SemanticRevision, TOOLTIP, split_id,
};
use crate::runtime::semantic::host_bridge::TreeCommitTarget;

mod recycle;
mod scroll;

#[doc(hidden)]
pub use recycle::{BatchGeomPatch, MAX_RECYCLED_BATCH_CAP, RecycledBatchBufs};
use scroll::apply_scroll_batch;
#[doc(hidden)]
pub use scroll::{ScrollBatch, ScrollLongField, ScrollScroller, ScrollSticky};

const SUB: u32 = 16;
const LINK_BASE: u64 = 0x8000;

/// Sentinel `BatchNode::deferred_idx` meaning the node carries no deferred `Role::TextRun`s.
#[doc(hidden)]
pub const NO_DEFERRED_TEXT: u32 = u32::MAX;

#[inline]
#[doc(hidden)]
pub fn line_id(id: NodeId, line: usize) -> AkId {
    AkId((id.0 << SUB) | (1 + line as u64).min(LINK_BASE - 2))
}

#[inline]
#[doc(hidden)]
pub fn lines_box_id(id: NodeId) -> AkId {
    AkId((id.0 << SUB) | (LINK_BASE - 1))
}

#[inline]
#[doc(hidden)]
pub const fn is_top_sent_id(id: u64) -> bool {
    (id & ((1 << SUB) - 1)) == 0 || id == ROOT.0 || id == TOOLTIP.0 || id == ANNOUNCER.0
}

#[inline]
fn is_owned_sub_id(id: AkId) -> bool {
    split_id(id).1 != 0 && !is_top_sent_id(id.0)
}

#[inline]
fn push_owned_sub_ids(stack: &mut Vec<u64>, node: &AkNode) {
    stack.extend(
        node.children()
            .iter()
            .copied()
            .filter(|&c| is_owned_sub_id(c))
            .map(|c| c.0),
    );
}

fn drain_sub_stack(
    tx: &mut TreeTx<'_>,
    stack: &mut Vec<u64>,
    pass: u32,
    structure: &mut bool,
) {
    while let Some(k) = stack.pop() {
        let kid = AkId(k);
        if let Some(entry) = tx.entry(kid)
            && entry.pass != pass
        {
            push_owned_sub_ids(stack, &entry.node);
            if tx.remove_known(kid) {
                *structure = true;
            }
        }
    }
}

/// Local laid-out lines returned by text extraction: either an owned `Vec<Line>` or a zero-copy
/// `Arc<[Line]>` hit from `A11yTree::line_cache`.
#[doc(hidden)]
pub enum LocalLines {
    Owned(Vec<Line>),
    Cached(Arc<[Line]>),
}

impl Deref for LocalLines {
    type Target = [Line];

    #[inline]
    fn deref(&self) -> &[Line] {
        match self {
            Self::Owned(v) => v,
            Self::Cached(a) => a,
        }
    }
}

/// Deferred plain `Role::TextRun` payload expanded on the `rune-a11y` worker thread (or
/// synchronously inside `HeadlessCommitTarget`) so the UI thread allocates zero `TextRun` `AkNode`s.
#[doc(hidden)]
pub struct DeferredTextPayload {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub print: u64,
    #[doc(hidden)] pub content: Arc<str>,
    #[doc(hidden)] pub lines: LocalLines,
    #[doc(hidden)] pub base: [f64; 2],
    #[doc(hidden)] pub walk: Walk,
    #[doc(hidden)] pub sel: Option<TextSelection>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<LocalLines>();
    assert_send_sync::<DeferredTextPayload>();
};

impl DeferredTextPayload {
    /// Expands `self.lines` into `(AkId, AkNode)` `Role::TextRun` entries appended to `out`,
    /// preserving exact `for_each_run` geometry, clipping, BiDi direction, links, and metadata.
    pub fn expand(self, out: &mut Vec<(AkId, AkNode)>) {
        let Self {
            node_id,
            content,
            lines,
            base,
            walk,
            ..
        } = self;
        out.reserve(lines.len());
        let build = |k: usize,
                     next_continues: bool,
                     l_rect: [f32; 4],
                     l_rtl: bool,
                     l_continues: bool,
                     l_spelling: bool,
                     l_highlighted: bool,
                     l_lang: Option<crate::text::Language>,
                     val: &str,
                     mut positions: Vec<f32>,
                     lengths: Vec<u8>,
                     widths: Vec<f32>,
                     word_starts: Vec<u8>| {
            let id = line_id(node_id, k);
            let bounds = AkRect {
                x0: round(f64::from(l_rect[0]) + base[0]),
                y0: round(f64::from(l_rect[1]) + base[1]),
                x1: round(f64::from(l_rect[0] + l_rect[2]) + base[0]),
                y1: round(f64::from(l_rect[1] + l_rect[3]) + base[1]),
            };
            let mut run = AkNode::new(Role::TextRun);
            run.set_value(val);
            run.set_text_direction(if l_rtl {
                TextDirection::RightToLeft
            } else {
                TextDirection::LeftToRight
            });
            if l_continues && k > 0 {
                run.set_previous_on_line(line_id(node_id, k - 1));
            }
            if next_continues {
                run.set_next_on_line(line_id(node_id, k + 1));
            }
            walk.set_run_bounds(&mut run, bounds, &mut positions, l_rtl);
            run.set_character_lengths(lengths);
            run.set_character_positions(positions);
            run.set_character_widths(widths);
            run.set_word_starts(word_starts);
            if l_spelling {
                run.set_is_spelling_error();
            }
            if l_highlighted {
                run.set_is_highlighted();
            }
            if let Some(lang) = l_lang {
                run.set_language(lang.as_str());
            }
            (id, run)
        };
        match lines {
            LocalLines::Owned(vec) => {
                let mut iter = vec.into_iter().enumerate().peekable();
                while let Some((k, l)) = iter.next() {
                    let next_continues = iter.peek().is_some_and(|(_, next)| next.continues_line);
                    let Line {
                        range,
                        text,
                        rect,
                        lengths,
                        positions,
                        widths,
                        word_starts,
                        rtl,
                        continues_line,
                        spelling_error,
                        highlighted,
                        lang,
                        ..
                    } = l;
                    let val = text
                        .as_deref()
                        .unwrap_or_else(|| content.get(range).unwrap_or_default());
                    out.push(build(
                        k,
                        next_continues,
                        rect,
                        rtl,
                        continues_line,
                        spelling_error,
                        highlighted,
                        lang,
                        val,
                        positions,
                        lengths,
                        widths,
                        word_starts,
                    ));
                }
            }
            LocalLines::Cached(arc) => {
                for (k, l) in arc.iter().enumerate() {
                    let next_continues = arc.get(k + 1).is_some_and(|next| next.continues_line);
                    let val = l
                        .text
                        .as_deref()
                        .unwrap_or_else(|| content.get(l.range.clone()).unwrap_or_default());
                    out.push(build(
                        k,
                        next_continues,
                        l.rect,
                        l.rtl,
                        l.continues_line,
                        l.spelling_error,
                        l.highlighted,
                        l.lang,
                        val,
                        l.positions.clone(),
                        l.lengths.clone(),
                        l.widths.clone(),
                        l.word_starts.clone(),
                    ));
                }
            }
        }
    }
}

/// Lock-free-checked mailbox returning `defer_if_bounds_only` node IDs that were actually
/// committed (because non-geometry attributes differed or prior bounds were collapsed) from an
/// async worker back to the UI thread's `A11yTree` so `sent_prints` never retains a stale print.
#[derive(Default)]
#[doc(hidden)]
pub struct DeferredReconcile {
    has_pending: AtomicBool,
    ids: Mutex<Vec<AkId>>,
}

impl DeferredReconcile {
    /// Returns `true` when no committed deferred node IDs are waiting to be reconciled.
    #[inline]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        !self.has_pending.load(Ordering::Acquire)
    }

    /// Records `committed` deferred `(id, print)` entries and marks the mailbox non-empty.
    #[doc(hidden)]
    pub fn push_committed(&self, committed: &[(AkId, u64)]) -> bool {
        if committed.is_empty() {
            return false;
        }
        let mut ids = self.ids.lock().unwrap_or_else(|e| e.into_inner());
        ids.extend(committed.iter().map(|&(id, _)| id));
        self.has_pending.store(true, Ordering::Release);
        true
    }

    /// Drains all recorded node IDs on the UI thread with a single acquire load when empty.
    #[doc(hidden)]
    pub fn drain(&self) -> Vec<AkId> {
        if !self.has_pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut ids = self.ids.lock().unwrap_or_else(|e| e.into_inner());
        self.has_pending.store(false, Ordering::Release);
        core::mem::take(&mut *ids)
    }
}

/// Returns `true` when `bounds` is present and collapsed to zero or negative width/height.
#[inline]
#[doc(hidden)]
pub fn is_collapsed_bounds(bounds: Option<AkRect>) -> bool {
    bounds.is_some_and(|r| r.x1 <= r.x0 || r.y1 <= r.y0)
}

/// One node queued inside an [`A11yCommitBatch`].
#[doc(hidden)]
pub struct BatchNode {
    #[doc(hidden)] pub id: AkId,
    #[doc(hidden)] pub node: AkNode,
    #[doc(hidden)] pub print: u64,
    #[doc(hidden)] pub reused_subs: bool,
    #[doc(hidden)] pub inherit_text_selection: bool,
    #[doc(hidden)] pub defer_if_bounds_only: bool,
    #[doc(hidden)] pub deferred_idx: u32,
}

impl BatchNode {
    #[inline]
    #[doc(hidden)]
    pub fn plain(id: AkId, node: AkNode, print: u64) -> Self {
        Self {
            id,
            node,
            print,
            reused_subs: false,
            inherit_text_selection: false,
            defer_if_bounds_only: false,
            deferred_idx: NO_DEFERRED_TEXT,
        }
    }
}

/// Self-contained `Send`able batch emitted by UI-thread accessibility extraction and committed on
/// either the lazy `rune-a11y` worker thread or a synchronous [`TreeCommitTarget`].
#[doc(hidden)]
pub enum A11yCommitBatch {
    Full {
        info: TreeInfo,
        focus: AkId,
        pass: u32,
        nodes: Vec<BatchNode>,
        deferred_texts: Vec<Option<DeferredTextPayload>>,
        heap_bytes: Option<Arc<AtomicUsize>>,
    },
    Delta {
        focus: AkId,
        pass: u32,
        nodes: Vec<BatchNode>,
        geom_patches: Vec<BatchGeomPatch>,
        deferred_texts: Vec<Option<DeferredTextPayload>>,
        kept_boxes: Vec<AkId>,
        removed_top_ids: Vec<AkId>,
        shrink_if_oversized: bool,
        heap_bytes: Option<Arc<AtomicUsize>>,
        deferred_reconcile: Option<Arc<DeferredReconcile>>,
    },
    ScrolledOnly(ScrollBatch),
    FocusOnly {
        focus: AkId,
    },
    AnnounceOnly {
        focus: AkId,
        pass: u32,
        print: u64,
        announcer: AkNode,
    },
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<BatchNode>();
    assert_send::<BatchGeomPatch>();
    assert_send::<RecycledBatchBufs>();
    assert_send::<ScrollBatch>();
    assert_send::<A11yCommitBatch>();
};

/// Result of committing an [`A11yCommitBatch`] into a canonical [`CanonicalTree`].
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct CommitOutcome {
    #[doc(hidden)] pub changes: Changes,
    #[doc(hidden)] pub suppressed_bounds: bool,
    /// Nodes marked `defer_if_bounds_only` that were nevertheless committed because non-geometry
    /// attributes differed; used by synchronous callers to advance `sent_prints`.
    #[doc(hidden)] pub committed_deferred_ids: Vec<(AkId, u64)>,
}

/// Prepared batch paired with its monotonic [`SemanticRevision`] and UI-thread metadata.
#[doc(hidden)]
pub struct PreparedBatch {
    #[doc(hidden)] pub batch: A11yCommitBatch,
    #[doc(hidden)] pub revision: SemanticRevision,
    #[doc(hidden)] pub focus: AkId,
    #[doc(hidden)] pub full: bool,
    #[doc(hidden)] pub kind: UpdateKind,
    #[doc(hidden)] pub shared: SharedA11yTree,
    #[doc(hidden)] pub drawn_gen: u64,
    #[doc(hidden)] pub had_defer_candidates: bool,
    #[doc(hidden)] pub suppressed_bounds: bool,
    #[doc(hidden)] pub check_shrink: bool,
}

fn expand_nodes(
    nodes: Vec<BatchNode>,
    deferred_texts: &mut [Option<DeferredTextPayload>],
) -> Vec<BatchNode> {
    if deferred_texts.is_empty() {
        return nodes;
    }
    let extra: usize = deferred_texts
        .iter()
        .filter_map(Option::as_ref)
        .map(|p| p.lines.len())
        .sum();
    let mut expanded = Vec::with_capacity(nodes.len() + extra);
    let mut runs = Vec::new();
    for mut b in nodes {
        if b.deferred_idx != NO_DEFERRED_TEXT
            && let Some(slot) = deferred_texts.get_mut(b.deferred_idx as usize)
            && let Some(payload) = slot.take()
        {
            let run_print = payload.print;
            let sel = payload.sel;
            runs.clear();
            payload.expand(&mut runs);
            if !runs.is_empty() {
                let existing = b.node.children();
                if existing.is_empty() {
                    b.node.set_children(runs.iter().map(|(id, _)| *id).collect::<Vec<_>>());
                } else {
                    let mut kids = Vec::with_capacity(runs.len() + existing.len());
                    kids.extend(runs.iter().map(|(id, _)| *id));
                    kids.extend_from_slice(existing);
                    b.node.set_children(kids);
                }
            }
            if let Some(sel) = sel {
                b.node.set_text_selection(sel);
            }
            b.deferred_idx = NO_DEFERRED_TEXT;
            expanded.push(b);
            for (run_id, run_node) in runs.drain(..) {
                expanded.push(BatchNode::plain(run_id, run_node, run_print));
            }
        } else {
            expanded.push(b);
        }
    }
    expanded
}

#[inline]
fn record_heap_bytes(tree: &CanonicalTree, slot: Option<&AtomicUsize>) {
    if let Some(slot) = slot {
        slot.store(tree.heap_bytes(), Ordering::Relaxed);
    }
}

fn shrink_tree_if_oversized(tree: &mut CanonicalTree) {
    let count = tree.node_count();
    if tree.nodes_capacity() > count.saturating_mul(2).max(512) {
        let target = count.saturating_add(count / 4).max(64);
        tree.shrink_nodes_to(target);
        tree.shrink_scratch_if_oversized();
    }
}

fn is_bounds_only_update(old_node: &AkNode, new_node: &AkNode) -> bool {
    if old_node.role() != new_node.role()
        || old_node.children() != new_node.children()
        || (old_node.bounds() == new_node.bounds() && old_node.transform() == new_node.transform())
    {
        return false;
    }
    if is_collapsed_bounds(old_node.bounds()) || is_collapsed_bounds(new_node.bounds()) {
        return false;
    }
    old_node.eq_ignoring_geometry(new_node)
}

impl A11yCommitBatch {
    /// Returns `true` when this batch replaces the entire tree (`Full`).
    #[inline]
    #[doc(hidden)]
    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full { .. })
    }

    /// Returns `true` for urgent `FocusOnly` and `AnnounceOnly` batches.
    #[inline]
    #[doc(hidden)]
    pub const fn is_urgent(&self) -> bool {
        matches!(self, Self::FocusOnly { .. } | Self::AnnounceOnly { .. })
    }

    /// Expands all [`DeferredTextPayload`] entries in place. Idempotent; callers on the worker
    /// thread call this BEFORE acquiring any [`SharedA11yTree`] or adapter lock.
    #[doc(hidden)]
    pub fn expand_deferred(&mut self) {
        match self {
            Self::Full {
                nodes,
                deferred_texts,
                ..
            }
            | Self::Delta {
                nodes,
                deferred_texts,
                ..
            } => {
                if deferred_texts.is_empty() {
                    return;
                }
                let taken = core::mem::take(nodes);
                *nodes = expand_nodes(taken, deferred_texts);
                deferred_texts.clear();
            }
            Self::ScrolledOnly(_) | Self::FocusOnly { .. } | Self::AnnounceOnly { .. } => {}
        }
    }

    /// Expands any deferred payloads and commits `self` through `target`, optionally recording
    /// emitted `(AkId, AkNode)` pairs into `out_delta` for headless `TreeUpdate` callers.
    #[doc(hidden)]
    pub fn commit_to_target(
        self,
        shared: &mut SharedA11yTree,
        target: &mut dyn TreeCommitTarget,
        out_delta: Option<&mut Vec<(AkId, AkNode)>>,
    ) -> CommitOutcome {
        self.commit_to_target_recycling(shared, target, out_delta, None)
    }

    /// Like [`Self::commit_to_target`], returning drained `Vec<BatchNode>` and
    /// `Vec<BatchGeomPatch>` allocations (capped at [`MAX_RECYCLED_BATCH_CAP`]) into `recycle`.
    #[doc(hidden)]
    pub fn commit_to_target_recycling(
        mut self,
        shared: &mut SharedA11yTree,
        target: &mut dyn TreeCommitTarget,
        mut out_delta: Option<&mut Vec<(AkId, AkNode)>>,
        recycle: Option<&mut RecycledBatchBufs>,
    ) -> CommitOutcome {
        self.expand_deferred();
        let mut outcome = CommitOutcome::default();
        match self {
            Self::Full {
                info,
                focus,
                pass,
                nodes,
                heap_bytes,
                ..
            } => {
                if let Some(out) = out_delta.as_deref_mut() {
                    out.reserve(nodes.len());
                    for b in &nodes {
                        out.push((b.id, b.node.clone()));
                    }
                }
                outcome.changes.structure = true;
                let nodes_cell = Cell::new(nodes);
                target.commit_full(
                    shared,
                    &mut |a11y_tree| {
                        let mut built = nodes_cell.take();
                        a11y_tree.reset_full_with_prints(
                            info,
                            TreeId::ROOT,
                            focus,
                            pass,
                            built.drain(..).map(|b| (b.id, b.node, b.print)),
                        );
                        nodes_cell.set(built);
                        record_heap_bytes(a11y_tree, heap_bytes.as_deref());
                    },
                    &mut |a11y_tree, handler| {
                        let mut built = nodes_cell.take();
                        a11y_tree.apply_full_with_prints(
                            info,
                            TreeId::ROOT,
                            focus,
                            pass,
                            built.drain(..).map(|b| (b.id, b.node, b.print)),
                            handler,
                        );
                        nodes_cell.set(built);
                        record_heap_bytes(a11y_tree, heap_bytes.as_deref());
                    },
                );
                if let Some(slot) = recycle {
                    slot.push(nodes_cell.into_inner(), Vec::new());
                }
            }
            other => {
                let mut batch_opt = Some(other);
                let mut recycle = recycle;
                target.commit_delta(shared, &mut |a11y_tree, handler| {
                    if let Some(batch) = batch_opt.take() {
                        outcome = batch.apply_non_full(
                            a11y_tree,
                            handler,
                            out_delta.as_deref_mut(),
                            recycle.as_deref_mut(),
                        );
                    }
                });
            }
        }
        outcome
    }

    fn apply_non_full(
        self,
        a11y_tree: &mut CanonicalTree,
        handler: &mut dyn BridgeChangeHandler,
        mut out_delta: Option<&mut Vec<(AkId, AkNode)>>,
        recycle: Option<&mut RecycledBatchBufs>,
    ) -> CommitOutcome {
        match self {
            Self::Delta {
                focus,
                pass,
                mut nodes,
                mut geom_patches,
                kept_boxes,
                removed_top_ids,
                shrink_if_oversized,
                heap_bytes,
                deferred_reconcile,
                ..
            } => {
                let mut outcome = CommitOutcome::default();
                let mut sub_stack = Vec::new();
                a11y_tree.transact(
                    UpdateKind::Incremental,
                    DetachMode::Explicit,
                    focus,
                    |tx| {
                        for mut b in nodes.drain(..) {
                            if b.reused_subs
                                && let Some(old) = tx.entry(b.id)
                            {
                                if b.inherit_text_selection
                                    && b.node.text_selection().is_none()
                                    && let Some(&sel) = old.node.text_selection()
                                {
                                    b.node.set_text_selection(sel);
                                }
                                let lbox = lines_box_id(split_id(b.id).0);
                                if old
                                    .node
                                    .children()
                                    .iter()
                                    .any(|&c| split_id(c).1 != 0 && c != lbox)
                                {
                                    let mut kids: Vec<AkId> = old
                                        .node
                                        .children()
                                        .iter()
                                        .copied()
                                        .filter(|&c| split_id(c).1 != 0 && c != lbox)
                                        .collect();
                                    kids.extend_from_slice(b.node.children());
                                    b.node.set_children(kids);
                                }
                            }
                            if b.defer_if_bounds_only {
                                if tx
                                    .entry(b.id)
                                    .is_some_and(|old| is_bounds_only_update(&old.node, &b.node))
                                {
                                    tx.mark_pass(b.id, pass);
                                    outcome.suppressed_bounds = true;
                                    continue;
                                }
                                outcome.committed_deferred_ids.push((b.id, b.print));
                            }
                            if b.id != ROOT
                                && !b.reused_subs
                                && let Some(old) = tx.entry(b.id)
                                && old.node.children() != b.node.children()
                            {
                                push_owned_sub_ids(&mut sub_stack, &old.node);
                            }
                            if let Some(out) = out_delta.as_deref_mut() {
                                out.push((b.id, b.node.clone()));
                            }
                            let up = tx.upsert(b.id, b.node, b.print, pass, false);
                            outcome.changes.structure |= up.structure_changed;
                            outcome.changes.moved |= up.moved;
                        }
                        for p in geom_patches.drain(..) {
                            if let Some(moved) =
                                tx.patch_geometry(p.id, p.bounds, p.transform, p.print, pass)
                            {
                                outcome.changes.moved |= moved;
                                if let Some(out) = out_delta.as_deref_mut()
                                    && let Some(entry) = tx.entry(p.id)
                                {
                                    out.push((p.id, entry.node.clone()));
                                }
                            }
                        }
                        for &box_id in &kept_boxes {
                            tx.mark_pass(box_id, pass);
                        }
                        drain_sub_stack(tx, &mut sub_stack, pass, &mut outcome.changes.structure);
                        for &rem_id in &removed_top_ids {
                            if let Some(entry) = tx.entry(rem_id)
                                && entry.pass != pass
                            {
                                push_owned_sub_ids(&mut sub_stack, &entry.node);
                                if tx.remove_known(rem_id) {
                                    outcome.changes.structure = true;
                                    drain_sub_stack(
                                        tx,
                                        &mut sub_stack,
                                        pass,
                                        &mut outcome.changes.structure,
                                    );
                                }
                            }
                        }
                    },
                    handler,
                );
                if shrink_if_oversized {
                    shrink_tree_if_oversized(a11y_tree);
                }
                record_heap_bytes(a11y_tree, heap_bytes.as_deref());
                if let Some(slot) = deferred_reconcile {
                    let _ = slot.push_committed(&outcome.committed_deferred_ids);
                }
                if let Some(slot) = recycle {
                    slot.push(nodes, geom_patches);
                }
                outcome
            }
            Self::ScrolledOnly(scroll) => apply_scroll_batch(scroll, a11y_tree, handler, out_delta),
            Self::FocusOnly { focus } => {
                a11y_tree.apply_focus_only(focus, handler);
                CommitOutcome::default()
            }
            Self::AnnounceOnly {
                focus,
                pass,
                print,
                announcer,
            } => {
                let mut outcome = CommitOutcome::default();
                a11y_tree.transact(
                    UpdateKind::Incremental,
                    DetachMode::Explicit,
                    focus,
                    |tx| {
                        if let Some(out) = out_delta.as_deref_mut() {
                            out.push((ANNOUNCER, announcer.clone()));
                        }
                        let up = tx.upsert(ANNOUNCER, announcer, print, pass, false);
                        outcome.changes.structure |= up.structure_changed;
                        outcome.changes.moved |= up.moved;
                    },
                    handler,
                );
                outcome
            }
            Self::Full { .. } => CommitOutcome::default(),
        }
    }
}