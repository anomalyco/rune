//! Explicit heap-stack driver for [`super::flatten_with_buf`] and [`super::flatten_node`].
//!
//! Keeps flattening `O(1)` in OS call-stack depth with zero `unsafe` code and identical DFS
//! pre-order enter / post-order exit semantics. Entering a `BuiltRc` memo from an owned node uses
//! at most one nested `drive_with_stack` call so borrowed `&El` slices share the memo's lifetime in
//! `O(1)` per node; any deeper `on_path -> memo -> on_path -> memo` alternation switches to
//! index-addressed [`SharedEl`] handles inside the same loop.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use super::plain_reuse::{
    PlainContainerFrame, begin_plain_container_owned, begin_plain_container_ref,
    is_plain_container, is_plain_virtual_container, try_reuse_plain_same_slot_hint,
    try_reuse_plain_same_slot_owned_hint,
};

const MAX_RETAINED_STACK_CAP: usize = 32;
const MAX_RETAINED_SIDE_CAP: usize = 16;
const MAX_RETAINED_PLAIN_KIDS_CAP: usize = 64;

#[derive(Default)]
struct SideStacks {
    memo_records: Vec<MemoRecord>,
    retained_siblings: Vec<RetainedSiblingsState>,
    plain_kids: Vec<SlotId>,
    child_slots: Vec<types::NodeSlot>,
    borrowed_stack: Vec<FlattenFrame<'static>>,
    #[cfg(not(target_arch = "wasm32"))]
    saved_defer_patch: bool,
}

impl SideStacks {
    const fn new() -> Self {
        Self {
            memo_records: Vec::new(),
            retained_siblings: Vec::new(),
            plain_kids: Vec::new(),
            child_slots: Vec::new(),
            borrowed_stack: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            saved_defer_patch: false,
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.memo_records.clear();
        self.retained_siblings.clear();
        self.plain_kids.clear();
        self.child_slots.clear();
        self.borrowed_stack.clear();
        #[cfg(not(target_arch = "wasm32"))]
        { self.saved_defer_patch = false; }
    }

    fn trim(&mut self) {
        self.clear();
        if self.memo_records.capacity() > MAX_RETAINED_SIDE_CAP { self.memo_records.shrink_to(MAX_RETAINED_SIDE_CAP); }
        if self.retained_siblings.capacity() > MAX_RETAINED_SIDE_CAP { self.retained_siblings.shrink_to(MAX_RETAINED_SIDE_CAP); }
        if self.plain_kids.capacity() > MAX_RETAINED_PLAIN_KIDS_CAP { self.plain_kids.shrink_to(MAX_RETAINED_PLAIN_KIDS_CAP); }
        if self.child_slots.capacity() > MAX_RETAINED_PLAIN_KIDS_CAP { self.child_slots.shrink_to(MAX_RETAINED_PLAIN_KIDS_CAP); }
        if self.borrowed_stack.capacity() > MAX_RETAINED_STACK_CAP { self.borrowed_stack.shrink_to(MAX_RETAINED_STACK_CAP); }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        self.memo_records.capacity().saturating_mul(std::mem::size_of::<MemoRecord>())
            .saturating_add(self.retained_siblings.capacity().saturating_mul(std::mem::size_of::<RetainedSiblingsState>()))
            .saturating_add(self.plain_kids.capacity().saturating_mul(std::mem::size_of::<SlotId>()))
            .saturating_add(self.child_slots.capacity().saturating_mul(std::mem::size_of::<types::NodeSlot>()))
            .saturating_add(self.borrowed_stack.capacity().saturating_mul(std::mem::size_of::<FlattenFrame<'static>>()))
    }

    #[inline]
    fn has_capacity(&self) -> bool {
        self.memo_records.capacity() > 0
            || self.retained_siblings.capacity() > 0
            || self.plain_kids.capacity() > 0
            || self.child_slots.capacity() > 0
            || self.borrowed_stack.capacity() > 0
    }
}

struct FlattenScratch {
    stack: Vec<FlattenFrame<'static>>,
    side: SideStacks,
    lease: procwatch::Lease,
}

impl FlattenScratch {
    const fn new() -> Self {
        Self { stack: Vec::new(), side: SideStacks::new(), lease: procwatch::Lease::empty(&crate::runtime::types::tree_state::NODES_GAUGE) }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.stack.capacity().saturating_mul(std::mem::size_of::<FlattenFrame<'static>>()).saturating_add(self.side.heap_bytes());
            self.lease.set(bytes);
        }
    }
}

rune_core::tls::thread_local! {
    static FLATTEN_SCRATCH: RefCell<FlattenScratch> = const { RefCell::new(FlattenScratch::new()) };
    static REST_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static REST_GEN: Cell<u64> = const { Cell::new(0) };
    static TRIM_GEN: Cell<u64> = const { Cell::new(0) };
}

fn on_thread_rest_flatten_scratch() {
    REST_GEN.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
    FLATTEN_SCRATCH.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            slot.stack = Vec::new();
            slot.side = SideStacks::new();
            slot.sync_gauge();
        }
    }).ok();
}

fn on_thread_trim_flatten_scratch() {
    TRIM_GEN.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
    FLATTEN_SCRATCH.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            slot.stack.clear();
            if slot.stack.capacity() > MAX_RETAINED_STACK_CAP { slot.stack.shrink_to(MAX_RETAINED_STACK_CAP); }
            slot.side.trim();
            slot.sync_gauge();
        }
    }).ok();
}

#[inline]
fn ensure_rest_hooks_registered() {
    let already = REST_HOOKS_REGISTERED.try_with(|c| c.replace(true)).unwrap_or(true);
    if !already {
        crate::runtime::rest::register_thread_rest_hook(on_thread_rest_flatten_scratch);
        crate::runtime::rest::register_thread_trim_hook(on_thread_trim_flatten_scratch);
    }
}

struct FlattenScratchGuard {
    stack: Vec<FlattenFrame<'static>>,
    side: SideStacks,
    rest_gen: u64,
    trim_gen: u64,
}

impl FlattenScratchGuard {
    #[inline]
    fn take() -> Self {
        ensure_rest_hooks_registered();
        let rest_gen = REST_GEN.try_with(Cell::get).unwrap_or(0);
        let trim_gen = TRIM_GEN.try_with(Cell::get).unwrap_or(0);
        let mut out = Self { stack: Vec::new(), side: SideStacks::new(), rest_gen, trim_gen };
        FLATTEN_SCRATCH.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                out.stack = std::mem::take(&mut slot.stack);
                out.side = std::mem::take(&mut slot.side);
                slot.sync_gauge();
            }
        }).ok();
        out.stack.clear();
        out.side.clear();
        out
    }
}

impl Drop for FlattenScratchGuard {
    #[inline]
    fn drop(&mut self) {
        self.stack.clear();
        self.side.clear();
        let mut stack = std::mem::take(&mut self.stack);
        let mut side = std::mem::take(&mut self.side);
        if stack.capacity() == 0 && !side.has_capacity() {
            return;
        }
        let rest_now = REST_GEN.try_with(Cell::get).unwrap_or(self.rest_gen.wrapping_add(1));
        if rest_now != self.rest_gen {
            return;
        }
        let trim_now = TRIM_GEN.try_with(Cell::get).unwrap_or(self.trim_gen.wrapping_add(1));
        if trim_now != self.trim_gen {
            if stack.capacity() > MAX_RETAINED_STACK_CAP { stack.shrink_to(MAX_RETAINED_STACK_CAP); }
            side.trim();
        }
        FLATTEN_SCRATCH.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if stack.capacity() > slot.stack.capacity() { slot.stack = stack; }
                if side.memo_records.capacity() > slot.side.memo_records.capacity() { slot.side.memo_records = side.memo_records; }
                if side.retained_siblings.capacity() > slot.side.retained_siblings.capacity() { slot.side.retained_siblings = side.retained_siblings; }
                if side.plain_kids.capacity() > slot.side.plain_kids.capacity() { slot.side.plain_kids = side.plain_kids; }
                if side.child_slots.capacity() > slot.side.child_slots.capacity() { slot.side.child_slots = side.child_slots; }
                if side.borrowed_stack.capacity() > slot.side.borrowed_stack.capacity() { slot.side.borrowed_stack = side.borrowed_stack; }
                slot.sync_gauge();
            }
        }).ok();
    }
}

#[inline(always)]
fn attach_memo_record(mut exit: NodeExit, memo_record: Option<MemoRecord>, side: &mut SideStacks) -> NodeExit {
    exit.child_slots_mark = side.child_slots.len();
    if let Some(rec) = memo_record {
        #[cfg(not(target_arch = "wasm32"))]
        if side.memo_records.is_empty() {
            side.saved_defer_patch = super::plain_reuse::DeferTextPatchGuard::suspend();
        }
        side.memo_records.push(rec);
        exit.has_memo_record = true;
    }
    exit
}

#[inline]
pub(super) fn advance_old_child_cursor(
    tree: &types::TreeState,
    cursor: &mut Option<types::NodeSlot>,
    parent: types::NodeSlot,
    kid: types::NodeSlot,
) {
    if *cursor == Some(kid)
        || (tree.parent_of(kid) == Some(parent)
            && tree.topo().get(kid).is_some_and(|tp| {
                tp.next_sibling != types::TOPO_NONE
                    || tp.prev_sibling != types::TOPO_NONE
                    || tree.topo().get(parent).is_some_and(|pt| pt.first_child == kid as u32)
            }))
    {
        *cursor = node_prep::next_present_sibling(tree, kid);
    }
}
use super::source::{ActiveSiblingMiss, DoneNode, RetainedSiblingsState, try_begin_retained_siblings};
use super::*;

/// Owned handle to a borrowed [`El`] inside an `Rc<Shared>` memo subtree.
///
/// Only constructed when `memo_depth >= 1` (an `on_path` callback inside a memo emits an owned
/// element that itself carries a memo), keeping the outer loop strictly `O(1)` in OS stack depth
/// without cloning [`El`] values.
#[doc(hidden)] pub struct SharedEl {
    shared: Rc<crate::memo::Shared>,
    path: Vec<usize>,
}

impl SharedEl {
    #[inline]
    fn root(shared: Rc<crate::memo::Shared>, idx: usize) -> Self {
        Self { shared, path: vec![idx] }
    }

    #[inline]
    fn child(&self, idx: usize) -> Self {
        let mut path = Vec::with_capacity(self.path.len() + 1);
        path.extend_from_slice(&self.path);
        path.push(idx);
        Self { shared: Rc::clone(&self.shared), path }
    }

    #[inline]
    fn get(&self) -> &El {
        let mut cur = &self.shared.children[self.path[0]];
        for &i in &self.path[1..] {
            cur = &cur.children[i];
        }
        cur
    }
}

#[doc(hidden)] pub enum FlattenInput<'e> {
    Owned(El),
    Borrowed(&'e El),
    Shared(SharedEl),
}

enum PendingChildren<'e> {
    Owned {
        memo: Option<crate::memo::BuiltRc>,
        memo_idx: usize,
        children: VecDeque<El>,
        next_idx: usize,
    },
    RetainedSiblings,
    Borrowed {
        memo: &'e [El],
        memo_idx: usize,
        own: &'e [El],
        own_idx: usize,
    },
    Shared {
        own_memo: Option<Rc<crate::memo::Shared>>,
        memo_idx: usize,
        memo_len: usize,
        parent: SharedEl,
        own_len: usize,
        own_idx: usize,
    },
}

enum FlattenFrame<'e> {
    Node {
        exit: NodeExit,
        children: PendingChildren<'e>,
    },
    PlainContainer(PlainContainerFrame<'e>),
}

impl FlattenFrame<'_> {
    #[inline]
    fn finish(self, side: &mut SideStacks, t: &mut FlattenTarget<'_, '_>) -> DoneNode {
        match self {
            Self::Node { exit, children } => {
                if matches!(children, PendingChildren::RetainedSiblings) {
                    side.retained_siblings.pop();
                }
                let memo_record = exit.has_memo_record.then(|| {
                    let rec = side.memo_records.pop().expect("memo_records stays in LIFO lockstep with NodeExit");
                    #[cfg(not(target_arch = "wasm32"))]
                    if side.memo_records.is_empty() {
                        super::plain_reuse::DeferTextPatchGuard::resume(side.saved_defer_patch);
                    }
                    rec
                });
                let mark = exit.child_slots_mark;
                let res = finish_node(exit, memo_record, &side.child_slots[mark..], t);
                side.child_slots.truncate(mark);
                res
            }
            Self::PlainContainer(frame) => {
                let mark = frame.child_slots_mark;
                let res = frame.finish(t, &mut side.plain_kids, &side.child_slots[mark..]);
                side.child_slots.truncate(mark);
                res
            }
        }
    }
}

enum EnterStep<'e> {
    Done(DoneNode),
    Push(FlattenFrame<'e>),
}

/// Reuses an empty `FlattenFrame` allocation across lifetimes with zero `unsafe` via `alloc::vec`'s
/// in-place collect specialization (identical layout for all lifetimes of `FlattenFrame`).
#[inline]
fn recycle_frame_vec<'a, 'b>(mut v: Vec<FlattenFrame<'a>>) -> Vec<FlattenFrame<'b>> {
    debug_assert!(v.is_empty());
    v.clear();
    v.into_iter().filter_map(|_| None).collect()
}

#[inline]
#[doc(hidden)] pub fn flatten_owned(el: El, at: Place, t: &mut FlattenTarget<'_, '_>) -> (SlotId, bool) {
    let mut guard = FlattenScratchGuard::take();
    let hint = at.parent.is_none().then(|| t.tree.root_slot()).flatten();
    let done = drive_with_stack(FlattenInput::Owned(el), at, true, hint, &mut guard.stack, &mut guard.side, t, 0);
    if at.parent.is_none() {
        t.tree.set_root_slot(Some(done.slot.0 as usize));
    }
    (done.slot, done.dirty)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn drive_owned_node(
    exit: NodeExit,
    memo_record: Option<MemoRecord>,
    children: (Option<crate::memo::BuiltRc>, Vec<El>),
    retained: Option<crate::memo::BuiltRc>,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool) {
    let mut guard = FlattenScratchGuard::take();
    let pending = owned_children_pending(children, exit.env, t, retained, &mut guard.side.retained_siblings);
    let exit = attach_memo_record(exit, memo_record, &mut guard.side);
    guard.stack.push(FlattenFrame::Node { exit, children: pending });
    let done = run_loop(&mut guard.stack, &mut guard.side, t, 0);
    (done.slot, done.dirty)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn drive_ref_node(
    exit: NodeExit,
    memo_record: Option<MemoRecord>,
    child_el: &El,
    t: &mut FlattenTarget<'_, '_>,
) -> (SlotId, bool) {
    let mut guard = FlattenScratchGuard::take();
    let exit = attach_memo_record(exit, memo_record, &mut guard.side);
    let memo: &[El] = child_el.memo_children().map_or(&[], |m| &m.children[..]);
    let own = child_el.children.as_slice();
    let mut stack = recycle_frame_vec(std::mem::take(&mut guard.stack));
    stack.push(FlattenFrame::Node { exit, children: PendingChildren::Borrowed { memo, memo_idx: 0, own, own_idx: 0 } });
    let done = run_loop(&mut stack, &mut guard.side, t, 1);
    guard.stack = recycle_frame_vec(stack);
    (done.slot, done.dirty)
}

fn owned_children_pending(
    (memo, mut children): (Option<crate::memo::BuiltRc>, Vec<El>),
    env: ChildEnv,
    t: &FlattenTarget<'_, '_>,
    retained_siblings: Option<crate::memo::BuiltRc>,
    retained_stack: &mut Vec<RetainedSiblingsState>,
) -> PendingChildren<'static> {
    if retained::retained_region_active()
        && memo.is_none()
        && env.attach_taffy
        && env.sx.is_none()
        && let Some(built) = retained_siblings
    {
        match try_begin_retained_siblings(children, env, t, built) {
            Ok(state) => {
                retained_stack.push(state);
                return PendingChildren::RetainedSiblings;
            }
            Err(restored) => children = restored,
        }
    }
    let shared_len = memo.as_ref().map_or(0, |b| b.children.children.len());
    PendingChildren::Owned {
        memo,
        memo_idx: 0,
        children: VecDeque::from(children),
        next_idx: shared_len,
    }
}

#[inline(never)]
fn drive_borrowed_slice(
    slice: &[El],
    env: ChildEnv,
    next_old_child: &mut Option<types::NodeSlot>,
    side: &mut SideStacks,
    t: &mut FlattenTarget<'_, '_>,
) -> (bool, usize) {
    if slice.is_empty() {
        return (false, 0);
    }
    let (mut dirty, mut count) = (false, 0);
    let mut stack = recycle_frame_vec(std::mem::take(&mut side.borrowed_stack));
    for (i, child) in slice.iter().enumerate() {
        let done = drive_with_stack(FlattenInput::Borrowed(child), env.place(i), true, *next_old_child, &mut stack, side, t, 1);
        if env.attach_taffy {
            t.taffy.push_child(done.slot);
        }
        let kid_slot = done.slot.0 as usize;
        side.child_slots.push(kid_slot);
        advance_old_child_cursor(t.tree, next_old_child, env.me, kid_slot);
        dirty |= done.dirty;
        count += done.count;
    }
    side.borrowed_stack = recycle_frame_vec(stack);
    (dirty, count)
}

#[allow(clippy::too_many_arguments)]
fn drive_with_stack<'e>(
    root: FlattenInput<'e>,
    at: Place,
    try_plain: bool,
    hint: Option<types::NodeSlot>,
    stack: &mut Vec<FlattenFrame<'e>>,
    side: &mut SideStacks,
    t: &mut FlattenTarget<'_, '_>,
    memo_depth: u8,
) -> DoneNode {
    debug_assert!(stack.is_empty());
    match enter_step(root, at, try_plain, hint, side, t) {
        EnterStep::Done(res) => res,
        EnterStep::Push(frame) => {
            stack.push(frame);
            run_loop(stack, side, t, memo_depth)
        }
    }
}

fn run_loop(
    stack: &mut Vec<FlattenFrame<'_>>,
    side: &mut SideStacks,
    t: &mut FlattenTarget<'_, '_>,
    memo_depth: u8,
) -> DoneNode {
    let mut completed: Option<DoneNode> = None;
    loop {
        if let Some(res) = completed.take() {
            let Some(top) = stack.last_mut() else {
                return res;
            };
            record_frame_child(top, res, side, t);
        }
        let Some(top) = stack.last_mut() else {
            unreachable!("completed is populated whenever the final frame is popped");
        };
        if let Some((input, place, plain, hint)) = advance_frame(top, side, t, memo_depth) {
            match enter_step(input, place, plain, hint, side, t) {
                EnterStep::Done(res) => completed = Some(res),
                EnterStep::Push(frame) => stack.push(frame),
            }
        } else {
            let frame = stack.pop().expect("checked non-empty above");
            completed = Some(frame.finish(side, t));
        }
    }
}

#[inline]
fn record_frame_child(
    frame: &mut FlattenFrame<'_>,
    res: DoneNode,
    side: &mut SideStacks,
    t: &mut FlattenTarget<'_, '_>,
) {
    match frame {
        FlattenFrame::Node { exit, .. } => {
            if exit.env.attach_taffy {
                t.taffy.push_child(res.slot);
            }
            let kid_slot = res.slot.0 as usize;
            side.child_slots.push(kid_slot);
            exit.node_count += res.count;
            exit.children_dirty |= res.dirty;
            advance_old_child_cursor(t.tree, &mut exit.next_old_child, exit.me, kid_slot);
        }
        FlattenFrame::PlainContainer(plain) => plain.record_child(res, t, &mut side.plain_kids, &mut side.child_slots),
    }
}

#[inline]
fn enter_step<'e>(
    input: FlattenInput<'e>,
    at: Place,
    try_plain: bool,
    hint: Option<types::NodeSlot>,
    side: &mut SideStacks,
    t: &mut FlattenTarget<'_, '_>,
) -> EnterStep<'e> {
    match input {
        FlattenInput::Owned(mut el) => {
            let el = if try_plain && at.parent.is_some() && at.parent_sx.is_none() && t.memo_ctx.committing && !el.cold.has_memo() {
                let is_plain = el.cold.plain_instant_motion().is_some();
                let is_container = is_plain_container(&el);
                let is_virtual = !is_plain && is_container && is_plain_virtual_container(&el);
                if (is_plain || is_virtual) && is_container {
                    match begin_plain_container_owned(el, at, is_virtual, side.plain_kids.len(), side.child_slots.len(), hint, t) {
                        Ok(frame) => return EnterStep::Push(FlattenFrame::PlainContainer(frame)),
                        Err(el) => el,
                    }
                } else if is_plain && let Some(reused) = try_reuse_plain_same_slot_owned_hint(&mut el, at, hint, t) {
                    return EnterStep::Done(reused);
                } else {
                    el
                }
            } else {
                el
            };
            match enter_node(el, at, hint, t) {
                NodeOutcome::Done(res) => EnterStep::Done(res),
                NodeOutcome::Continue(exit, memo_record, children, retained) => {
                    let pending = owned_children_pending(children, exit.env, t, retained, &mut side.retained_siblings);
                    let exit = attach_memo_record(exit, memo_record, side);
                    EnterStep::Push(FlattenFrame::Node { exit, children: pending })
                }
            }
        }
        FlattenInput::Borrowed(el) => {
            if try_plain && at.parent.is_some() && at.parent_sx.is_none() && t.memo_ctx.committing && el.cold.plain_instant_motion().is_some() && !el.cold.has_memo() {
                if is_plain_container(el) {
                    if let Some(frame) = begin_plain_container_ref(el, at, side.plain_kids.len(), side.child_slots.len(), hint, t) {
                        return EnterStep::Push(FlattenFrame::PlainContainer(frame));
                    }
                } else if let Some(reused) = try_reuse_plain_same_slot_hint(el, at, hint, t) {
                    return EnterStep::Done(reused);
                }
            }
            match enter_node(el, at, hint, t) {
                NodeOutcome::Done(res) => EnterStep::Done(res),
                NodeOutcome::Continue(exit, memo_record, child_el, _) => {
                    let memo: &'e [El] = child_el.memo_children().map_or(&[], |m| &m.children[..]);
                    let own = child_el.children.as_slice();
                    let exit = attach_memo_record(exit, memo_record, side);
                    EnterStep::Push(FlattenFrame::Node { exit, children: PendingChildren::Borrowed { memo, memo_idx: 0, own, own_idx: 0 } })
                }
            }
        }
        FlattenInput::Shared(handle) => {
            if try_plain && at.parent.is_some() && at.parent_sx.is_none() && t.memo_ctx.committing {
                let el_ref = handle.get();
                if el_ref.cold.plain_instant_motion().is_some()
                    && !el_ref.cold.has_memo()
                    && let Some(reused) = try_reuse_plain_same_slot_hint(el_ref, at, hint, t)
                {
                    return EnterStep::Done(reused);
                }
            }
            let (exit, memo_record, own_memo, own_len) = {
                let el_ref = handle.get();
                match enter_node(el_ref, at, hint, t) {
                    NodeOutcome::Done(res) => return EnterStep::Done(res),
                    NodeOutcome::Continue(exit, memo_record, child_el, _) => (
                        exit,
                        memo_record,
                        child_el.memo_children().map(Rc::clone),
                        child_el.children.len(),
                    ),
                }
            };
            let memo_len = own_memo.as_ref().map_or(0, |m| m.children.len());
            let exit = attach_memo_record(exit, memo_record, side);
            EnterStep::Push(FlattenFrame::Node {
                exit,
                children: PendingChildren::Shared {
                    own_memo,
                    memo_idx: 0,
                    memo_len,
                    parent: handle,
                    own_len,
                    own_idx: 0,
                },
            })
        }
    }
}

fn advance_frame<'e>(
    frame: &mut FlattenFrame<'e>,
    side: &mut SideStacks,
    t: &mut FlattenTarget<'_, '_>,
    memo_depth: u8,
) -> Option<(FlattenInput<'e>, Place, bool, Option<types::NodeSlot>)> {
    match frame {
        FlattenFrame::Node { exit, children } => advance_node(exit, children, side, t, memo_depth),
        FlattenFrame::PlainContainer(plain) => plain.next_child(t, &mut side.plain_kids, &mut side.child_slots),
    }
}

fn advance_node<'e>(
    exit: &mut NodeExit,
    children: &mut PendingChildren<'e>,
    side: &mut SideStacks,
    t: &mut FlattenTarget<'_, '_>,
    memo_depth: u8,
) -> Option<(FlattenInput<'e>, Place, bool, Option<types::NodeSlot>)> {
    match children {
        PendingChildren::Owned { memo, memo_idx, children, next_idx } => {
            if memo_depth == 0 {
                if let Some(built) = memo.take() {
                    let (dirty, count) = drive_borrowed_slice(&built.children.children, exit.env, &mut exit.next_old_child, side, t);
                    exit.children_dirty |= dirty;
                    exit.node_count += count;
                }
            } else if let Some(built) = memo.as_ref() {
                if *memo_idx < built.children.children.len() {
                    let i = *memo_idx;
                    *memo_idx += 1;
                    return Some((FlattenInput::Shared(SharedEl::root(Rc::clone(&built.children), i)), exit.env.place(i), true, exit.next_old_child));
                }
                *memo = None;
            }
            if let Some(c) = children.pop_front() {
                let j = *next_idx;
                *next_idx += 1;
                return Some((FlattenInput::Owned(c), exit.env.place(j), true, exit.next_old_child));
            }
            if children.capacity() > 0 {
                children.clear();
                crate::el::pool::recycle_children(Vec::from(std::mem::take(children)));
            }
        }
        PendingChildren::RetainedSiblings => {
            if retained::retained_region_active()
                && let Some(st) = side.retained_siblings.last_mut()
                && let Some(next) = advance_retained_siblings(st, exit, &mut side.child_slots, t)
            {
                return Some(next);
            }
        }
        PendingChildren::Borrowed { memo, memo_idx, own, own_idx } => {
            let memo_slice = *memo;
            if *memo_idx < memo_slice.len() {
                let i = *memo_idx;
                *memo_idx += 1;
                return Some((FlattenInput::Borrowed(&memo_slice[i]), exit.env.place(i), true, exit.next_old_child));
            }
            let own_slice = *own;
            if *own_idx < own_slice.len() {
                let j = *own_idx;
                *own_idx += 1;
                return Some((FlattenInput::Borrowed(&own_slice[j]), exit.env.place(memo_slice.len() + j), true, exit.next_old_child));
            }
        }
        PendingChildren::Shared { own_memo, memo_idx, memo_len, parent, own_len, own_idx } => {
            if let Some(shared) = own_memo.as_ref() {
                if *memo_idx < *memo_len {
                    let i = *memo_idx;
                    *memo_idx += 1;
                    return Some((FlattenInput::Shared(SharedEl::root(Rc::clone(shared), i)), exit.env.place(i), true, exit.next_old_child));
                }
                *own_memo = None;
            }
            if *own_idx < *own_len {
                let j = *own_idx;
                *own_idx += 1;
                return Some((FlattenInput::Shared(parent.child(j)), exit.env.place(*memo_len + j), true, exit.next_old_child));
            }
        }
    }
    if let Some(extra) = exit.extra_children.pop() {
        let idx = exit.child_count;
        exit.child_count += 1;
        return Some((FlattenInput::Owned(extra), exit.env.place(idx), true, exit.next_old_child));
    }
    None
}

fn advance_retained_siblings(
    st: &mut RetainedSiblingsState,
    exit: &mut NodeExit,
    child_slots: &mut Vec<types::NodeSlot>,
    t: &mut FlattenTarget<'_, '_>,
) -> Option<(FlattenInput<'static>, Place, bool, Option<types::NodeSlot>)> {
    if let Some(miss) = st.active_miss {
        if st.idx < miss.end_idx {
            let i = st.idx;
            st.idx += 1;
            let c = st.children.pop_front().expect("retained sibling idx < total");
            return Some((FlattenInput::Owned(c), exit.env.place(i), true, exit.next_old_child));
        }
        st.active_miss = None;
        let roots = &child_slots[miss.child_slots_start..];
        let span_count = exit.node_count - miss.node_count_start;
        if t.memo_ctx.frozen_applied == miss.frozen_before
            && !roots.is_empty()
            && roots.iter().all(|&r| t.tree.walk_present_from(r).all(|s| { let n = t.tree.node(s); node_is_reusable(n) && n.input.is_none() }))
        {
            let mut sibling_roots = rune_core::SmallVec::<types::NodeSlot, 4>::new();
            sibling_roots.extend_from_slice(roots);
            t.memo_ctx.pending.push(memo_reuse::PendingFlat {
                target: memo_reuse::FlatTarget::Sibling(miss.key),
                root_slot: roots[0],
                sibling_roots,
                node_count: span_count,
                inherited: st.child_inherited,
                hover_within: st.child_hover_within,
            });
        }
    }
    while st.idx < st.total {
        let range_opt = st.built.retained_siblings.as_deref().and_then(|p| p.ranges().get(st.next_range).copied());
        if let Some(range) = range_opt && st.idx == range.start as usize {
            let count = (range.end - range.start) as usize;
            let key = memo_reuse::SiblingSpanKey { built_id: st.built.id, range_idx: st.next_range as u8 };
            st.next_range += 1;
            let reuse = if st.can_reuse_live || st.can_reuse_parked {
                let (front, back) = st.children.as_slices();
                debug_assert!(back.is_empty());
                let _ = back;
                memo_reuse::try_reuse_sibling_range(
                    key, &front[..count], st.idx, exit.env.me, t.path_buf, st.child_inherited,
                    st.child_hover_within, st.can_reuse_live, t.taffy, t.tree, t.delta, t.undo, t.memo_ctx,
                )
            } else {
                memo_reuse::SiblingReuse::Miss
            };
            if reuse != memo_reuse::SiblingReuse::Miss {
                let mut last = None;
                if reuse == memo_reuse::SiblingReuse::Live {
                    if let Some(flat) = t.memo_ctx.committed_siblings.and_then(|m| m.get(&key)) {
                        child_slots.extend_from_slice(&flat.roots);
                        exit.node_count += flat.node_count;
                        last = flat.roots.last().copied();
                    }
                } else {
                    exit.children_dirty = true;
                    if let Some((deck, _)) = t.memo_ctx.parked
                        && let Some(parked) = deck.get(memo_reuse::ParkedKey::Sibling(key))
                    {
                        for (pnode, &slot) in parked.core.nodes.iter().zip(parked.slots.iter()) {
                            if pnode.parent().is_none() {
                                let s = slot.0 as usize;
                                child_slots.push(s);
                                last = Some(s);
                            }
                        }
                        exit.node_count += parked.core.nodes.len();
                    }
                }
                if let Some(s) = last {
                    advance_old_child_cursor(t.tree, &mut exit.next_old_child, exit.me, s);
                }
                st.children.drain(..count);
                st.idx += count;
                continue;
            }
            if count == 0 {
                continue;
            }
            st.active_miss = Some(ActiveSiblingMiss {
                key, end_idx: st.idx + count, child_slots_start: child_slots.len(),
                node_count_start: exit.node_count, frozen_before: t.memo_ctx.frozen_applied,
            });
            let i = st.idx;
            st.idx += 1;
            let c = st.children.pop_front().expect("retained sibling idx < total");
            return Some((FlattenInput::Owned(c), exit.env.place(i), true, exit.next_old_child));
        }
        let i = st.idx;
        st.idx += 1;
        let c = st.children.pop_front().expect("retained sibling idx < total");
        return Some((FlattenInput::Owned(c), exit.env.place(i), true, exit.next_old_child));
    }
    if st.children.capacity() > 0 {
        st.children.clear();
        crate::el::pool::recycle_children(Vec::from(std::mem::take(&mut st.children)));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::el::{col, el};
    use crate::memo::Built;

    fn nested_chain(prefix: &str, depth: usize) -> El {
        let mut cur = el().key(format!("{prefix}-leaf"));
        for d in (0..depth).rev() {
            cur = col().key(format!("{prefix}-{d}")).child(cur);
        }
        cur
    }

    fn memo_placeholder(tree: El) -> El {
        let (built, key) = Built::new(tree, 1.0, false, None);
        built.placeholder(key)
    }

    fn flatten_with<R>(f: impl FnOnce(&mut FlattenTarget<'_, '_>) -> R) -> Vec<(String, Option<usize>)> {
        let mut taffy = LayoutEngine::with_capacity(32);
        taffy.begin_commit();
        let mut tree = types::TreeState::new();
        let mut delta = types::CommitDelta::default();
        let mut undo = types::CommitUndo::default();
        let mut path_buf = String::new();
        let committed = HashMap::default();
        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            committing: true,
            committed: &committed,
            committed_lists: &committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: Vec::new(),
            foreground: None,
            live_clock: None,
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: None,
            frozen_applied: 0,
            reused_count: 0,
            scope_parent: None,
        };
        let mut target = FlattenTarget {
            path_buf: &mut path_buf,
            taffy: &mut taffy,
            tree: &mut tree,
            delta: &mut delta,
            undo: &mut undo,
            scale: 1.0,
            memo_ctx: &mut memo_ctx,
        };
        let _ = f(&mut target);
        taffy.finish_flatten();
        tree.walk_present().map(|s| { let n = tree.node(s); (n.path.as_str().to_owned(), n.parent()) }).collect()
    }

    fn scratch_snapshot() -> (usize, usize, usize, usize, usize, bool) {
        FLATTEN_SCRATCH.with(|cell| {
            let slot = cell.borrow();
            assert!(slot.stack.is_empty());
            assert!(slot.side.borrowed_stack.is_empty());
            (
                slot.stack.capacity(),
                slot.stack.as_ptr().addr(),
                slot.side.borrowed_stack.capacity(),
                slot.side.borrowed_stack.as_ptr().addr(),
                slot.side.heap_bytes(),
                slot.side.has_capacity(),
            )
        })
    }

    #[test]
    fn recycle_frame_vec_preserves_allocation_across_lifetimes() {
        let empty: Vec<FlattenFrame<'static>> = recycle_frame_vec(Vec::new());
        assert_eq!(empty.capacity(), 0);

        let initial: Vec<FlattenFrame<'static>> = Vec::with_capacity(8);
        let cap = initial.capacity();
        let ptr = initial.as_ptr().addr();
        assert!(cap >= 8);

        fn tie<'a>(_: &'a El, v: Vec<FlattenFrame<'a>>) -> Vec<FlattenFrame<'a>> {
            v
        }
        let back: Vec<FlattenFrame<'static>> = {
            let local = el();
            let borrowed = tie(&local, recycle_frame_vec(initial));
            assert!(borrowed.is_empty());
            assert_eq!(borrowed.capacity(), cap);
            assert_eq!(borrowed.as_ptr().addr(), ptr);
            recycle_frame_vec(borrowed)
        };
        assert!(back.is_empty());
        assert_eq!(back.capacity(), cap);
        assert_eq!(back.as_ptr().addr(), ptr);
    }

    #[test]
    fn borrowed_slice_and_ref_node_reuse_scratch_and_match_owned_order() {
        std::thread::spawn(|| {
            let build_plain = |tag: &str| {
                col().key("root").child(
                    col()
                        .key("outer")
                        .child(
                            col()
                                .key("wrap")
                                .child(nested_chain(&format!("{tag}-a"), 6))
                                .child(col().key("inner").child(nested_chain(&format!("{tag}-b"), 3))),
                        )
                        .child(el().key("tail")),
                )
            };
            let build_memo = |tag: &str| {
                let inner = memo_placeholder(
                    col().key("inner").child(nested_chain(&format!("{tag}-b"), 3)),
                );
                let outer = memo_placeholder(
                    col().key("outer").child(
                        col()
                            .key("wrap")
                            .child(nested_chain(&format!("{tag}-a"), 6))
                            .child(inner),
                    ),
                )
                .child(el().key("tail"));
                col().key("root").child(outer)
            };

            // Warm `guard.stack` directly from `drive_ref_node` on a cold thread and verify reuse.
            let plain_one = build_plain("one");
            let plain_two = build_plain("two");
            let ref_one = flatten_with(|t| flatten_node(&plain_one, Place::root(), t));
            let (ref_cap1, ref_ptr1, ref_bor1, _, _, _) = scratch_snapshot();
            assert!(ref_cap1 > 0);
            assert_eq!(ref_bor1, 0);

            let ref_two = flatten_with(|t| flatten_node(&plain_two, Place::root(), t));
            let (ref_cap2, ref_ptr2, _, _, _, _) = scratch_snapshot();
            assert_eq!((ref_cap2, ref_ptr2), (ref_cap1, ref_ptr1));

            let expected_one = flatten_with(|t| flatten_owned(plain_one, Place::root(), t));
            let expected_two = flatten_with(|t| flatten_owned(plain_two, Place::root(), t));
            assert_eq!(ref_one, expected_one);
            assert_eq!(ref_two, expected_two);

            // Nested memoized traversal warms `side.borrowed_stack` and matches owned DFS order.
            let memo_one = flatten_with(|t| flatten_owned(build_memo("one"), Place::root(), t));
            assert_eq!(memo_one, expected_one);
            let (_, _, bor_cap1, bor_ptr1, heap1, has_cap1) = scratch_snapshot();
            assert!(bor_cap1 > 0);
            assert!(heap1 >= bor_cap1 * std::mem::size_of::<FlattenFrame<'static>>());
            assert!(has_cap1);

            let memo_two = flatten_with(|t| flatten_owned(build_memo("two"), Place::root(), t));
            assert_eq!(memo_two, expected_two);
            let (_, _, bor_cap2, bor_ptr2, _, _) = scratch_snapshot();
            assert_eq!((bor_cap2, bor_ptr2), (bor_cap1, bor_ptr1));

            // Empty memo slice with an owned tail returns early without disturbing scratch.
            let empty_memo = col().key("root").child(
                memo_placeholder(col().key("empty")).child(el().key("tail")),
            );
            let empty_plain = col().key("root").child(col().key("empty").child(el().key("tail")));
            let empty_paths = flatten_with(|t| flatten_owned(empty_memo, Place::root(), t));
            let empty_expected = flatten_with(|t| flatten_owned(empty_plain, Place::root(), t));
            assert_eq!(empty_paths, empty_expected);
            let (_, _, bor_cap3, bor_ptr3, _, _) = scratch_snapshot();
            assert_eq!((bor_cap3, bor_ptr3), (bor_cap1, bor_ptr1));

            // Deep borrowed subtree grows past the soft cap; trim bounds it and rest releases it.
            let deep_depth = MAX_RETAINED_STACK_CAP + 16;
            let deep_memo = col().key("root").child(memo_placeholder(
                col().key("deep").child(nested_chain("d", deep_depth)),
            ));
            let deep_paths = flatten_with(|t| flatten_owned(deep_memo, Place::root(), t));
            assert_eq!(deep_paths.len(), deep_depth + 3);

            let (_, _, deep_cap, _, _, _) = scratch_snapshot();
            assert!(deep_cap > MAX_RETAINED_STACK_CAP);

            on_thread_trim_flatten_scratch();
            let (trim_stack_cap, _, trim_bor_cap, _, _, trim_has_cap) = scratch_snapshot();
            assert!(trim_stack_cap <= MAX_RETAINED_STACK_CAP);
            assert!(trim_bor_cap > 0 && trim_bor_cap <= MAX_RETAINED_STACK_CAP);
            assert!(trim_has_cap);

            on_thread_rest_flatten_scratch();
            let (rest_stack_cap, _, rest_bor_cap, _, rest_heap, rest_has_cap) = scratch_snapshot();
            assert_eq!((rest_stack_cap, rest_bor_cap, rest_heap, rest_has_cap), (0, 0, 0, false));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn borrowed_stack_honors_trim_and_rest_while_guard_is_live() {
        std::thread::spawn(|| {
            let mut guard = FlattenScratchGuard::take();
            guard.side.borrowed_stack = Vec::with_capacity(MAX_RETAINED_STACK_CAP + 8);
            on_thread_trim_flatten_scratch();
            drop(guard);

            let (stack_cap, _, bor_cap, _, heap, has_cap) = scratch_snapshot();
            assert_eq!(stack_cap, 0);
            assert!(bor_cap > 0 && bor_cap <= MAX_RETAINED_STACK_CAP);
            assert_eq!(heap, bor_cap * std::mem::size_of::<FlattenFrame<'static>>());
            assert!(has_cap);

            let guard = FlattenScratchGuard::take();
            assert_eq!(guard.side.borrowed_stack.capacity(), bor_cap);
            on_thread_rest_flatten_scratch();
            drop(guard);

            let (stack_cap, _, bor_cap, _, heap, has_cap) = scratch_snapshot();
            assert_eq!((stack_cap, bor_cap, heap, has_cap), (0, 0, 0, false));
        })
        .join()
        .unwrap();
    }
}
