//! Batched iterative `El` child recycling backed by reusable thread-local scratch buffers so
//! steady-state multi-child `El::drop` (including pool-full rejection paths) performs zero heap
//! allocations while capping retained scratch capacity and accounting for it on `rune.el.pool`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::cold::SharedBox;
use crate::el::{El, ElColdSlotInner, TextSpec, TextStr};

use super::{
    EL_POOL, FULL_EXACT_STRS, FULL_TEXT_SPECS, MAX_EXACT_STR_BUF_LEN, children_cap_poolable,
    full_bits, register_rest_hooks_cold, sync_pool_gauge,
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

rune_core::tls::thread_local! {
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
fn take_exact_str_buf(content: TextStr) -> Option<(usize, Vec<u8>)> {
    match content {
        TextStr::Owned(b) if (1..=MAX_EXACT_STR_BUF_LEN).contains(&b.len()) => {
            let len = b.len();
            let mut buf = Vec::from(b.into_boxed_bytes());
            if buf.capacity() == len {
                buf.clear();
                Some((len, buf))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Strips a uniquely-owned, non-redacted, non-secure `Rc<TextSpec>` strictly outside any TLS
/// borrow, returning the reset `Rc<TextSpec>` (when `want_spec`) and any pool-eligible
/// exact-length `TextStr` buffer (when `want_str`).
#[inline]
fn harvest_text_spec_mode(
    mut rc: Rc<TextSpec>,
    want_spec: bool,
    want_str: bool,
) -> (Option<Rc<TextSpec>>, Option<(usize, Vec<u8>)>) {
    if !want_spec && !want_str {
        return (None, None);
    }
    if Rc::strong_count(&rc) != 1
        || Rc::weak_count(&rc) != 0
        || rc.redacted
        || rc
            .cold
            .get()
            .is_some_and(|c| c.secure_revealed || c.secure_concealed)
    {
        return (None, None);
    }
    let Some(spec) = Rc::get_mut(&mut rc) else {
        return (None, None);
    };
    if !want_spec {
        if !matches!(
            &spec.content,
            TextStr::Owned(b) if (1..=MAX_EXACT_STR_BUF_LEN).contains(&b.len())
        ) {
            return (None, None);
        }
        let old_content = std::mem::replace(&mut spec.content, TextStr::EMPTY);
        return (None, take_exact_str_buf(old_content));
    }
    let old_content = std::mem::replace(&mut spec.content, TextStr::EMPTY);
    spec.reset_for_pool_except_content();
    let str_buf = if want_str {
        take_exact_str_buf(old_content)
    } else {
        None
    };
    (Some(rc), str_buf)
}

/// Recycles a uniquely-owned, non-redacted `Rc<TextSpec>` dropped by `El` or `NodeColdSlot` under
/// a single `EL_POOL` borrow + `sync_gauge()`, clearing all payloads strictly outside the borrow.
#[doc(hidden)] pub fn recycle_text_spec_rc(rc: Rc<TextSpec>) {
    let bits = full_bits();
    let (want_spec, want_str) = (bits & FULL_TEXT_SPECS == 0, bits & FULL_EXACT_STRS == 0);
    if !want_spec && !want_str {
        return;
    }
    let (mut rc, mut str_buf) = harvest_text_spec_mode(rc, want_spec, want_str);
    if rc.is_none() && str_buf.is_none() {
        return;
    }
    let mut specs = [rc.take()];
    let mut strs = [str_buf.take()];
    let s_slice = if specs[0].is_some() { &mut specs[..1] } else { &mut specs[..0] };
    let b_slice = if strs[0].is_some() { &mut strs[..1] } else { &mut strs[..0] };
    park_leaf_batch(None, s_slice, b_slice);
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
    bits: &mut u8,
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
        *bits = full_bits();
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
    bits: &mut u8,
) {
    if scratch.bufs.len() == MAX_RETAINED_SCRATCH_CAP {
        flush_harvested(scratch, is_tls, synced_bytes, need_hooks, bits);
    }
    scratch.bufs.push(buf);
}

#[inline]
fn push_harvested_text(
    scratch: &mut RecycleScratch,
    spec: Option<Rc<TextSpec>>,
    str_buf: Option<(usize, Vec<u8>)>,
    is_tls: bool,
    synced_bytes: &mut usize,
    need_hooks: &mut bool,
    bits: &mut u8,
) {
    if let Some(r) = spec {
        if scratch.specs.len() == MAX_RETAINED_SCRATCH_CAP {
            flush_harvested(scratch, is_tls, synced_bytes, need_hooks, bits);
        }
        if *bits & FULL_TEXT_SPECS == 0 {
            scratch.specs.push(r);
        }
    }
    if let Some(sb) = str_buf {
        if scratch.strs.len() == MAX_RETAINED_SCRATCH_CAP {
            flush_harvested(scratch, is_tls, synced_bytes, need_hooks, bits);
        }
        if *bits & FULL_EXACT_STRS == 0 {
            scratch.strs.push(sb);
        }
    }
}

fn recycle_specs_with_scratch(
    iter: &mut impl Iterator<Item = Rc<TextSpec>>,
    scratch: &mut RecycleScratch,
    is_tls: bool,
    bits: &mut u8,
) -> bool {
    let mut synced_bytes = if is_tls { scratch_bytes() } else { 0 };
    let mut need_hooks = false;
    {
        let guard = ScratchClear { scratch, is_tls };
        for rc in iter {
            let (want_spec, want_str) =
                (*bits & FULL_TEXT_SPECS == 0, *bits & FULL_EXACT_STRS == 0);
            if !want_spec && !want_str {
                break;
            }
            let (spec, sb) = harvest_text_spec_mode(rc, want_spec, want_str);
            push_harvested_text(
                &mut *guard.scratch,
                spec,
                sb,
                is_tls,
                &mut synced_bytes,
                &mut need_hooks,
                bits,
            );
        }
        flush_harvested(
            &mut *guard.scratch,
            is_tls,
            &mut synced_bytes,
            &mut need_hooks,
            bits,
        );
    }
    if need_hooks {
        register_rest_hooks_cold();
    }
    is_tls && scratch_bytes() != synced_bytes
}

/// Recycles a batch of uniquely-owned, non-redacted, non-secure `Rc<TextSpec>` handles using
/// `RECYCLE_SCRATCH` in bounded `MAX_RETAINED_SCRATCH_CAP` chunks so bulk drops pay at most one
/// `EL_POOL` borrow per chunk, or zero borrows when both text pools are already full.
#[doc(hidden)] pub fn recycle_text_spec_batch(iter: impl IntoIterator<Item = Rc<TextSpec>>) {
    let mut iter = iter.into_iter();
    let mut bits = full_bits();
    if bits == FULL_TEXT_SPECS | FULL_EXACT_STRS {
        return;
    }
    let mut pending = Some(&mut iter);
    let mut sync_after = false;
    RECYCLE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut()
                && let Some(it) = pending.take()
            {
                sync_after = recycle_specs_with_scratch(it, &mut scratch, true, &mut bits);
            }
        })
        .ok();
    if sync_after {
        sync_pool_gauge();
    }
    if let Some(it) = pending {
        let mut local = RecycleScratch::new();
        let _ = recycle_specs_with_scratch(it, &mut local, false, &mut bits);
    }
}

/// Returns `true` if `RECYCLE_SCRATCH_BYTES` changed relative to the last `EL_POOL` gauge sync
/// and the caller should refresh `rune.el.pool` once `RECYCLE_SCRATCH` is released.
fn recycle_with_scratch(root: Vec<El>, scratch: &mut RecycleScratch, is_tls: bool) -> bool {
    let mut synced_bytes = if is_tls { scratch_bytes() } else { 0 };
    let mut need_hooks = false;
    let mut bits = full_bits();
    {
        let guard = ScratchClear { scratch, is_tls };
        let mut cur = root;
        loop {
            while let Some(mut el) = cur.pop() {
                discard_if_secure(&mut el);
                if let Some(t) = el.text.take() {
                    let (want_spec, want_str) =
                        (bits & FULL_TEXT_SPECS == 0, bits & FULL_EXACT_STRS == 0);
                    if want_spec || want_str {
                        let (rc, sb) = harvest_text_spec_mode(t.into_rc(), want_spec, want_str);
                        push_harvested_text(
                            &mut *guard.scratch,
                            rc,
                            sb,
                            is_tls,
                            &mut synced_bytes,
                            &mut need_hooks,
                            &mut bits,
                        );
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
                                &mut bits,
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
                            &mut bits,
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
                    &mut bits,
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
            &mut bits,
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

pub(super) fn drop_el(el: &mut El) {
    discard_if_secure(el);
    if let Some(text) = el.text.take() {
        recycle_text_spec_rc(text.into_rc());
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
        let bits = full_bits();
        let (want_spec, want_str) = (bits & FULL_TEXT_SPECS == 0, bits & FULL_EXACT_STRS == 0);
        for mut el in children.drain(..) {
            discard_if_secure(&mut el);
            if let Some(t) = el.text.take()
                && (want_spec || want_str)
            {
                let (rc, str_buf) = harvest_text_spec_mode(t.into_rc(), want_spec, want_str);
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

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use crate::color::Color;
    use crate::el::{TextSpec, TextStr};
    use crate::tok::TextStyle;

    use super::super::{
        FULL_EXACT_STRS, FULL_TEXT_SPECS, MAX_EXACT_STR_BUF_LEN, MAX_EXACT_STR_POOL_BYTES,
        MAX_TEXT_SPEC_POOL_LEN, TRIM_KEEP_TEXT_SPECS, alloc_exact_boxed_str, alloc_text_spec,
        clear_pool, exact_str_pool_len, full_bits, pool_bytes, pool_gauge_bytes, pool_stats,
        recomputed_pool_bytes, reset_pool_stats, text_spec_pool_len, trim_pool,
    };
    use super::{
        harvest_text_spec_mode, pool_park_borrows, recycle_text_spec_batch, recycle_text_spec_rc,
        reset_pool_park_borrows, scratch_heap_bytes,
    };

    #[test]
    fn text_spec_pool_full_bits_transitions_and_early_exit() {
        clear_pool();
        assert_eq!(full_bits(), 0);

        let initial: Vec<Rc<TextSpec>> = (0..MAX_TEXT_SPEC_POOL_LEN)
            .map(|_| Rc::new(TextSpec::new(TextStr::from_static("x"))))
            .collect();
        recycle_text_spec_batch(initial);
        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN);
        assert_eq!(full_bits(), FULL_TEXT_SPECS);

        // With only `text_specs` full, static/inline specs exit with 0 park borrows while
        // eligible owned strings are still harvested into `exact_str_bufs`.
        reset_pool_park_borrows();
        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::from_static("s"))));
        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::from("inline"))));
        assert_eq!(pool_park_borrows(), 0);
        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN);

        let mid = "a".repeat(32);
        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::owned_from_str(mid.as_str()))));
        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN);
        assert_eq!(exact_str_pool_len(), 1);
        assert_eq!(full_bits(), FULL_TEXT_SPECS);

        // Redacted specs never yield exact-string buffers even when `want_str` is true.
        let mut redacted = TextSpec::new(TextStr::owned_from_str(mid.as_str()));
        redacted.redacted = true;
        let (red_spec, red_str) = harvest_text_spec_mode(Rc::new(redacted), false, true);
        assert!(red_spec.is_none() && red_str.is_none());
        let (skip_spec, skip_str) = harvest_text_spec_mode(
            Rc::new(TextSpec::new(TextStr::owned_from_str(mid.as_str()))),
            false,
            false,
        );
        assert!(skip_spec.is_none() && skip_str.is_none());
        let (spec_out, str_out) = harvest_text_spec_mode(
            Rc::new(TextSpec::new(TextStr::owned_from_str(mid.as_str()))),
            false,
            true,
        );
        assert!(spec_out.is_none());
        assert_eq!(str_out.map(|(len, _)| len), Some(32));

        // Fill `exact_str_bufs` past its byte cap so both bits are set.
        let long = "x".repeat(MAX_EXACT_STR_BUF_LEN);
        let entry_bytes = MAX_EXACT_STR_BUF_LEN + std::mem::size_of::<Vec<u8>>();
        let fit_strs = MAX_EXACT_STR_POOL_BYTES / entry_bytes;
        recycle_text_spec_batch(
            (0..=fit_strs).map(|_| Rc::new(TextSpec::new(TextStr::owned_from_str(long.as_str())))),
        );
        assert_eq!(full_bits(), FULL_TEXT_SPECS | FULL_EXACT_STRS);

        // Once both pools are full, single and batch recycles early-exit with 0 park borrows.
        reset_pool_park_borrows();
        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::from_static("drop"))));
        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::owned_from_str(long.as_str()))));
        recycle_text_spec_batch(
            (0..32).map(|_| Rc::new(TextSpec::new(TextStr::owned_from_str(long.as_str())))),
        );
        assert_eq!(pool_park_borrows(), 0);
        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN);

        // Popping one `TextSpec` clears only `FULL_TEXT_SPECS`; returning it sets the bit again.
        let popped = alloc_text_spec(TextStr::EMPTY);
        assert_eq!(full_bits(), FULL_EXACT_STRS);
        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN - 1);
        recycle_text_spec_rc(popped.into_rc());
        assert_eq!(full_bits(), FULL_TEXT_SPECS | FULL_EXACT_STRS);
        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN);

        // Popping one exact string clears `FULL_EXACT_STRS`.
        let _ = alloc_exact_boxed_str(&long);
        assert_eq!(full_bits(), FULL_TEXT_SPECS);

        // `trim_pool` drains both pools below cap and clears both bits.
        recycle_text_spec_batch(
            (0..4).map(|_| Rc::new(TextSpec::new(TextStr::owned_from_str(long.as_str())))),
        );
        assert_eq!(full_bits(), FULL_TEXT_SPECS | FULL_EXACT_STRS);
        trim_pool();
        assert_eq!(full_bits(), 0);
        assert_eq!(text_spec_pool_len(), TRIM_KEEP_TEXT_SPECS);

        // `clear_pool` resets both bits, lengths, and gauges to zero.
        recycle_text_spec_batch(
            (0..MAX_TEXT_SPEC_POOL_LEN)
                .map(|_| Rc::new(TextSpec::new(TextStr::from_static("r")))),
        );
        assert_eq!(full_bits() & FULL_TEXT_SPECS, FULL_TEXT_SPECS);
        clear_pool();
        assert_eq!(full_bits(), 0);
        assert_eq!(text_spec_pool_len(), 0);
        assert_eq!(exact_str_pool_len(), 0);
        assert_eq!(pool_bytes(), 0);
        assert_eq!(pool_gauge_bytes(), 0);
        assert_eq!(scratch_heap_bytes(), 0);
    }

    #[test]
    fn recycle_text_spec_batch_chunks_reset_and_stats() {
        clear_pool();
        reset_pool_stats();
        reset_pool_park_borrows();

        // 1,024 specs park under 1 borrow; 1,025 flush in 2 chunks.
        let one_chunk: Vec<Rc<TextSpec>> = (0..1_024)
            .map(|_| Rc::new(TextSpec::new(TextStr::from_static("s"))))
            .collect();
        recycle_text_spec_batch(one_chunk);
        assert_eq!(pool_park_borrows(), 1);
        assert_eq!(text_spec_pool_len(), 1_024);

        let two_chunks: Vec<Rc<TextSpec>> = (0..1_025)
            .map(|_| Rc::new(TextSpec::new(TextStr::from_static("s"))))
            .collect();
        reset_pool_park_borrows();
        recycle_text_spec_batch(two_chunks);
        assert_eq!(pool_park_borrows(), 2);
        assert_eq!(text_spec_pool_len(), 2_049);

        // Shared and redacted specs are skipped.
        let shared = Rc::new(TextSpec::new(TextStr::from_static("shared")));
        let mut redacted = TextSpec::new(TextStr::from_static("secret"));
        redacted.redacted = true;
        recycle_text_spec_batch([Rc::clone(&shared), Rc::new(redacted)]);
        assert_eq!(text_spec_pool_len(), 2_049);
        drop(shared);

        // Mid-batch fill refreshes `EL_POOL_FULL_BITS` after the first chunk flush and skips a
        // second flush for trailing static specs.
        let mut remaining: Vec<Rc<TextSpec>> = (0..(MAX_TEXT_SPEC_POOL_LEN - 2_049 - 10))
            .map(|_| Rc::new(TextSpec::new(TextStr::from_static("fill"))))
            .collect();
        let mut dirty = TextSpec::new(TextStr::from_static("dirty"));
        dirty.color = Color::BLACK;
        dirty.wrap = true;
        dirty.max_lines = 7;
        dirty.reveal = 0.5;
        dirty.set_shape(Some((1.0f32.to_bits(), 99)));
        dirty.set_style(TextStyle::new(18.0, 700.0));
        remaining.push(Rc::new(dirty));
        recycle_text_spec_batch(remaining);
        let reused = alloc_text_spec(TextStr::from_static("fresh"));
        assert_eq!(reused.color, Color::WHITE);
        assert!(!reused.wrap);
        assert_eq!(reused.max_lines, 0);
        assert_eq!(reused.reveal.to_bits(), (-1.0f32).to_bits());
        assert_eq!(reused.shape(), None);
        assert!(reused.style_ref.is_none());
        assert_eq!(pool_stats().text_spec_hits, 1);

        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN - 10);
        let overflow: Vec<Rc<TextSpec>> = (0..2_048)
            .map(|_| Rc::new(TextSpec::new(TextStr::from_static("over"))))
            .collect();
        reset_pool_park_borrows();
        recycle_text_spec_batch(overflow);
        assert_eq!(text_spec_pool_len(), MAX_TEXT_SPEC_POOL_LEN);
        assert_eq!(full_bits() & FULL_TEXT_SPECS, FULL_TEXT_SPECS);
        assert_eq!(pool_park_borrows(), 1);
        assert_eq!(pool_bytes(), recomputed_pool_bytes());
        if procwatch::gauges_enabled() {
            assert_eq!(pool_gauge_bytes(), pool_bytes());
        }

        clear_pool();
        assert_eq!(pool_bytes(), 0);
        assert_eq!(pool_gauge_bytes(), 0);
        assert_eq!(scratch_heap_bytes(), 0);
    }
}
