//! Batched iterative `El` child recycling backed by reusable thread-local scratch buffers so
//! steady-state multi-child `El::drop` (including pool-full rejection paths) performs zero heap
//! allocations while capping retained scratch capacity and accounting for it on `rune.el.pool`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::cold::SharedBox;
use crate::el::{El, ElColdSlotInner, TextSpec};

use super::{
    EL_POOL, children_cap_poolable, harvest_text_spec, register_rest_hooks_cold, sync_pool_gauge,
};

/// Upper capacity retained per TLS recycle scratch vector after a drop finishes so a transient
/// massive drop cannot pin unbounded MiBs until idle `rest()`, while normal steady-state drops
/// stay warm with zero allocations.
const MAX_RETAINED_SCRATCH_CAP: usize = 1_024;

struct RecycleScratch {
    work: Vec<Vec<El>>,
    bufs: Vec<Vec<El>>,
    specs: Vec<Rc<TextSpec>>,
    strs: Vec<(usize, Vec<u8>)>,
    rej_bufs: Vec<Vec<El>>,
    rej_specs: Vec<Rc<TextSpec>>,
    rej_strs: Vec<Vec<u8>>,
}

impl RecycleScratch {
    const fn new() -> Self {
        Self {
            work: Vec::new(),
            bufs: Vec::new(),
            specs: Vec::new(),
            strs: Vec::new(),
            rej_bufs: Vec::new(),
            rej_specs: Vec::new(),
            rej_strs: Vec::new(),
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.work.clear();
        self.bufs.clear();
        self.specs.clear();
        self.strs.clear();
        self.rej_bufs.clear();
        self.rej_specs.clear();
        self.rej_strs.clear();
    }

    #[inline]
    fn cap_capacities(&mut self) {
        fn cap_vec<T>(v: &mut Vec<T>) {
            if v.capacity() > MAX_RETAINED_SCRATCH_CAP {
                v.shrink_to(MAX_RETAINED_SCRATCH_CAP);
            }
        }
        cap_vec(&mut self.work);
        cap_vec(&mut self.bufs);
        cap_vec(&mut self.specs);
        cap_vec(&mut self.strs);
        cap_vec(&mut self.rej_bufs);
        cap_vec(&mut self.rej_specs);
        cap_vec(&mut self.rej_strs);
    }

    fn clear_and_shrink(&mut self) {
        self.clear();
        self.work.shrink_to(0);
        self.bufs.shrink_to(0);
        self.specs.shrink_to(0);
        self.strs.shrink_to(0);
        self.rej_bufs.shrink_to(0);
        self.rej_specs.shrink_to(0);
        self.rej_strs.shrink_to(0);
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        self.work
            .capacity()
            .saturating_mul(std::mem::size_of::<Vec<El>>())
            .saturating_add(
                self.bufs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<El>>()),
            )
            .saturating_add(
                self.specs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<TextSpec>>()),
            )
            .saturating_add(
                self.strs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(usize, Vec<u8>)>()),
            )
            .saturating_add(
                self.rej_bufs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<El>>()),
            )
            .saturating_add(
                self.rej_specs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<TextSpec>>()),
            )
            .saturating_add(
                self.rej_strs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<u8>>()),
            )
    }
}

/// Clears all scratch vectors on drop (including unwind inside a child's `Drop` impl), caps
/// oversized TLS scratch capacities to `MAX_RETAINED_SCRATCH_CAP`, and updates the cached TLS
/// scratch byte count so `EL_POOL`'s gauge stays exact.
struct ScratchClear<'a> {
    scratch: &'a mut RecycleScratch,
    is_tls: bool,
}

impl Drop for ScratchClear<'_> {
    #[inline]
    fn drop(&mut self) {
        self.scratch.clear();
        if self.is_tls {
            self.scratch.cap_capacities();
            set_scratch_bytes(self.scratch.heap_bytes());
        }
    }
}

thread_local! {
    static RECYCLE_SCRATCH: RefCell<RecycleScratch> = const { RefCell::new(RecycleScratch::new()) };
    static RECYCLE_SCRATCH_BYTES: Cell<usize> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static POOL_PARK_BORROWS: Cell<u64> = const { Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)] pub fn bump_park_borrows() {
    POOL_PARK_BORROWS.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
}

#[inline]
#[doc(hidden)] pub fn park_leaf_batch(
    mut vec: Option<Vec<El>>,
    specs: &mut [Option<Rc<TextSpec>>],
    strs: &mut [Option<(usize, Vec<u8>)>],
) {
    if vec.is_none() && specs.is_empty() && strs.is_empty() {
        return;
    }
    let mut need_hooks = false;
    EL_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return;
            };
            #[cfg(any(test, feature = "test-helpers"))]
            bump_park_borrows();
            need_hooks = pool.take_needs_hook_registration();
            if let Some(v) = vec.take() {
                vec = pool.park_any_children_no_sync(v);
            }
            for slot in specs.iter_mut() {
                if let Some(r) = slot.take() {
                    *slot = pool.park_text_spec_no_sync(r);
                }
            }
            for slot in strs.iter_mut() {
                if let Some((len, b)) = slot.take() {
                    *slot = pool.park_exact_str_buf_no_sync(len, b).map(|b| (len, b));
                }
            }
            pool.sync_gauge();
        })
        .ok();
    drop(vec);
    if need_hooks {
        register_rest_hooks_cold();
    }
}

#[inline]
fn set_scratch_bytes(bytes: usize) {
    RECYCLE_SCRATCH_BYTES.try_with(|c| c.set(bytes)).ok();
}

/// Returns the retained heap bytes currently held by this thread's batched-recycle scratch buffers
/// without borrowing `RECYCLE_SCRATCH` (safe to call from `ElPool::retained_bytes` during drop).
#[inline]
#[doc(hidden)] pub fn scratch_bytes() -> usize {
    RECYCLE_SCRATCH_BYTES.try_with(Cell::get).unwrap_or(0)
}

/// Parks all harvested `bufs`, `specs`, and `strs` into `EL_POOL` under a single `try_borrow_mut`
/// + `sync_gauge()`, dropping any rejected (or unborrowed) entries strictly outside the borrow.
fn flush_harvested(
    scratch: &mut RecycleScratch,
    is_tls: bool,
    synced_bytes: &mut usize,
    need_hooks: &mut bool,
) {
    if scratch.bufs.is_empty() && scratch.specs.is_empty() && scratch.strs.is_empty() {
        return;
    }
    let mut borrowed = false;
    EL_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return;
            };
            borrowed = true;
            #[cfg(any(test, feature = "test-helpers"))]
            bump_park_borrows();
            *need_hooks |= pool.take_needs_hook_registration();
            for v in scratch.bufs.drain(..) {
                if let Some(r) = pool.park_any_children_no_sync(v) {
                    scratch.rej_bufs.push(r);
                }
            }
            for r in scratch.specs.drain(..) {
                if let Some(rej) = pool.park_text_spec_no_sync(r) {
                    scratch.rej_specs.push(rej);
                }
            }
            for (len, b) in scratch.strs.drain(..) {
                if let Some(rej) = pool.park_exact_str_buf_no_sync(len, b) {
                    scratch.rej_strs.push(rej);
                }
            }
            if is_tls {
                let bytes = scratch.heap_bytes();
                set_scratch_bytes(bytes);
                *synced_bytes = bytes;
            }
            pool.sync_gauge();
        })
        .ok();
    if borrowed {
        scratch.rej_bufs.clear();
        scratch.rej_specs.clear();
        scratch.rej_strs.clear();
    } else {
        scratch.bufs.clear();
        scratch.specs.clear();
        scratch.strs.clear();
    }
}

#[inline]
fn push_harvested_buf(
    scratch: &mut RecycleScratch,
    buf: Vec<El>,
    is_tls: bool,
    synced_bytes: &mut usize,
    need_hooks: &mut bool,
) {
    if scratch.bufs.len() == MAX_RETAINED_SCRATCH_CAP {
        flush_harvested(scratch, is_tls, synced_bytes, need_hooks);
    }
    scratch.bufs.push(buf);
}

/// Returns `true` if `RECYCLE_SCRATCH_BYTES` changed relative to the last `EL_POOL` gauge sync
/// and the caller should refresh `rune.el.pool` once `RECYCLE_SCRATCH` is released.
fn recycle_with_scratch(root: Vec<El>, scratch: &mut RecycleScratch, is_tls: bool) -> bool {
    let mut synced_bytes = if is_tls { scratch_bytes() } else { 0 };
    let mut need_hooks = false;
    {
        let guard = ScratchClear { scratch, is_tls };
        let mut cur = root;
        loop {
            while let Some(mut el) = cur.pop() {
                discard_if_secure(&mut el);
                if let Some(t) = el.text.take() {
                    let (rc, sb) = harvest_text_spec(t.into_rc());
                    if let Some(r) = rc {
                        if guard.scratch.specs.len() == MAX_RETAINED_SCRATCH_CAP {
                            flush_harvested(
                                &mut *guard.scratch,
                                is_tls,
                                &mut synced_bytes,
                                &mut need_hooks,
                            );
                        }
                        guard.scratch.specs.push(r);
                    }
                    if let Some(str_buf) = sb {
                        if guard.scratch.strs.len() == MAX_RETAINED_SCRATCH_CAP {
                            flush_harvested(
                                &mut *guard.scratch,
                                is_tls,
                                &mut synced_bytes,
                                &mut need_hooks,
                            );
                        }
                        guard.scratch.strs.push(str_buf);
                    }
                }
                let nested = (el.children.capacity() != 0)
                    .then(|| std::mem::take(&mut el.children));
                drop(el);
                if let Some(nested) = nested {
                    if !nested.is_empty() {
                        if !cur.is_empty() {
                            guard.scratch.work.push(cur);
                        } else if children_cap_poolable(cur.capacity()) {
                            push_harvested_buf(
                                &mut *guard.scratch,
                                cur,
                                is_tls,
                                &mut synced_bytes,
                                &mut need_hooks,
                            );
                        }
                        cur = nested;
                    } else if children_cap_poolable(nested.capacity()) {
                        push_harvested_buf(
                            &mut *guard.scratch,
                            nested,
                            is_tls,
                            &mut synced_bytes,
                            &mut need_hooks,
                        );
                    }
                }
            }
            if children_cap_poolable(cur.capacity()) {
                push_harvested_buf(
                    &mut *guard.scratch,
                    cur,
                    is_tls,
                    &mut synced_bytes,
                    &mut need_hooks,
                );
            }
            let Some(next) = guard.scratch.work.pop() else {
                break;
            };
            cur = next;
        }
        flush_harvested(
            &mut *guard.scratch,
            is_tls,
            &mut synced_bytes,
            &mut need_hooks,
        );
    }
    if need_hooks {
        register_rest_hooks_cold();
    }
    is_tls && scratch_bytes() != synced_bytes
}

#[inline]
fn text_is_secure(spec: &TextSpec) -> bool {
    spec.redacted || spec.cold.get().is_some_and(|c| c.secure_revealed || c.secure_concealed)
}

#[inline]
fn discard_secure_text(text: &mut Option<SharedBox<TextSpec>>) {
    let Some(sb) = text.take() else {
        return;
    };
    let mut rc = sb.into_rc();
    // Prefer in-place `Rc::get_mut` when `weak_count == 0` so `TextStr::Inline` bytes are wiped
    // inside the `Rc` allocation itself before freeing; fall back to `Rc::try_unwrap` when only
    // weak references remain, and leave shared (`strong_count > 1`) specs untouched.
    if let Some(spec) = Rc::get_mut(&mut rc) {
        spec.redacted = true;
    } else if let Ok(mut spec) = Rc::try_unwrap(rc) {
        spec.redacted = true;
    }
}

#[inline]
fn drain_cold_slot_inner(
    rc: Rc<ElColdSlotInner>,
    chunks: &mut Vec<Vec<El>>,
    singles: &mut Vec<El>,
    memos: &mut Vec<Rc<ElColdSlotInner>>,
) {
    if let Ok(inner) = Rc::try_unwrap(rc) {
        match inner {
            ElColdSlotInner::Cold(mut cold) => {
                if let Some(memo) = cold.memo.take() {
                    memos.push(memo.0);
                }
                if let Some(rare) = cold.rare.get_mut_unique() {
                    if let Some(portal) = rare.portal.as_deref_mut() {
                        singles.extend(portal.portals.drain(..).map(|e| e.content));
                    }
                    if let Some(memo) = rare.expanded_memo.take() {
                        memos.push(memo.0);
                    }
                }
            }
            ElColdSlotInner::Memo(built) => {
                singles.push(built.root);
                if let Ok(shared) = Rc::try_unwrap(built.children) {
                    let kids = shared.children.into_vec();
                    if !kids.is_empty() {
                        chunks.push(kids);
                    }
                }
            }
        }
    }
}

#[inline]
fn strip_secure_el(
    el: &mut El,
    chunks: &mut Vec<Vec<El>>,
    singles: &mut Vec<El>,
    memos: &mut Vec<Rc<ElColdSlotInner>>,
) {
    discard_secure_text(&mut el.text);
    if el.children.capacity() != 0 {
        let kids = std::mem::take(&mut el.children);
        if !kids.is_empty() {
            chunks.push(kids);
        }
    }
    if let Some(rc) = el.cold.0.take() {
        drain_cold_slot_inner(rc, chunks, singles, memos);
    }
}

/// Iteratively wipes and drops uniquely-owned `TextSpec` payloads (skipping `EL_POOL` text-spec
/// and exact-string pools) and discards `ElColdSlot` allocations and `Vec<El>` child buffers
/// without pooling across `root` and every reachable uniquely-owned descendant (`children`, queued
/// `El::portal` content, and `Built` memo subtrees). Shared (`strong_count > 1`) cold, portal,
/// memo, and text `Rc`s are left untouched and follow normal `Rc` lifetime. Runs without borrowing
/// any recycle pool.
#[cold]
#[inline(never)]
fn discard_secure_subtree(root: &mut El) {
    let mut chunks: Vec<Vec<El>> = Vec::new();
    let mut singles: Vec<El> = Vec::new();
    let mut memos: Vec<Rc<ElColdSlotInner>> = Vec::new();
    strip_secure_el(root, &mut chunks, &mut singles, &mut memos);
    loop {
        while let Some(rc) = memos.pop() {
            drain_cold_slot_inner(rc, &mut chunks, &mut singles, &mut memos);
        }
        if let Some(mut cur) = singles.pop() {
            strip_secure_el(&mut cur, &mut chunks, &mut singles, &mut memos);
            continue;
        }
        let Some(mut chunk) = chunks.pop() else {
            break;
        };
        while let Some(mut cur) = chunk.pop() {
            strip_secure_el(&mut cur, &mut chunks, &mut singles, &mut memos);
        }
    }
}

#[inline]
fn discard_if_secure(el: &mut El) {
    if el.cold.is_secure_cold() || el.text.as_deref().is_some_and(text_is_secure) {
        discard_secure_subtree(el);
    }
}

#[inline]
pub(super) fn drop_el(el: &mut El) {
    discard_if_secure(el);
    if let Some(text) = el.text.take() {
        super::recycle_text_spec_rc(text.into_rc());
    }
    if el.children.capacity() != 0 {
        let children = std::mem::take(&mut el.children);
        recycle_children(children);
    }
}

/// Clears `children` strictly outside any TLS borrow, recursively harvesting uniquely-owned
/// `Rc<TextSpec>`, exact-length `TextStr` buffers, and nested `Vec<El>` buffers before parking in
/// bounded chunks of up to `MAX_RETAINED_SCRATCH_CAP` entries per scratch vector (a single
/// `EL_POOL` `try_borrow_mut` + `sync_gauge()` when all harvested vectors fit in one chunk).
#[inline]
#[doc(hidden)] pub fn recycle_children(mut children: Vec<El>) {
    if children.is_empty() {
        if children_cap_poolable(children.capacity()) {
            park_leaf_batch(Some(children), &mut [], &mut []);
        }
        return;
    }
    // Stack-inline zero-alloc single-borrow fast path for 1..=4 childless leaves (e.g. reused
    // list rows and grid cells).
    if children.len() <= 4 && children.iter().all(|c| c.children.capacity() == 0) {
        let mut specs: [Option<Rc<TextSpec>>; 4] = [const { None }; 4];
        let mut strs: [Option<(usize, Vec<u8>)>; 4] = [const { None }; 4];
        let mut spec_len = 0usize;
        let mut str_len = 0usize;
        for mut el in children.drain(..) {
            discard_if_secure(&mut el);
            if let Some(t) = el.text.take() {
                let (rc, str_buf) = harvest_text_spec(t.into_rc());
                if let Some(r) = rc {
                    specs[spec_len] = Some(r);
                    spec_len += 1;
                }
                if let Some(s) = str_buf {
                    strs[str_len] = Some(s);
                    str_len += 1;
                }
            }
            drop(el);
        }
        let vec = children_cap_poolable(children.capacity()).then_some(children);
        park_leaf_batch(vec, &mut specs[..spec_len], &mut strs[..str_len]);
        return;
    }
    recycle_children_batched(children);
}

#[inline(never)]
fn recycle_children_batched(root: Vec<El>) {
    let mut pending = Some(root);
    let mut sync_after = false;
    RECYCLE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut()
                && let Some(r) = pending.take()
            {
                sync_after = recycle_with_scratch(r, &mut scratch, true);
            }
        })
        .ok();
    if sync_after {
        sync_pool_gauge();
    }
    if let Some(r) = pending {
        let mut local = RecycleScratch::new();
        recycle_with_scratch(r, &mut local, false);
    }
}

/// Clears and shrinks the thread-local batched-recycle scratch buffers to `0` capacity.
#[doc(hidden)] pub fn clear_scratch() {
    RECYCLE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.clear_and_shrink();
                set_scratch_bytes(0);
            }
        })
        .ok();
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub const fn max_retained_scratch_bytes() -> usize {
    MAX_RETAINED_SCRATCH_CAP
        * (std::mem::size_of::<Vec<El>>() * 3
            + std::mem::size_of::<Rc<TextSpec>>() * 2
            + std::mem::size_of::<(usize, Vec<u8>)>()
            + std::mem::size_of::<Vec<u8>>())
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn scratch_heap_bytes() -> usize {
    RECYCLE_SCRATCH
        .try_with(|cell| cell.try_borrow().map_or(0, |s| s.heap_bytes()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn pool_park_borrows() -> u64 {
    POOL_PARK_BORROWS.try_with(Cell::get).unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_pool_park_borrows() {
    POOL_PARK_BORROWS.try_with(|c| c.set(0)).ok();
}
