//! Batched iterative `El` child recycling backed by reusable thread-local scratch buffers so
//! steady-state multi-child `El::drop` (including pool-full rejection paths) performs zero heap
//! allocations while capping retained scratch capacity and accounting for it on `rune.el.pool`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::cold::SharedBox;
use crate::el::{El, ElColdSlotInner, TextSpec, TextStr};

use super::{
    EL_POOL, FULL_EXACT_STRS, FULL_TEXT_MASK, FULL_TEXT_SPECS, MAX_EXACT_STR_BUF_LEN,
    children_cap_wanted, register_rest_hooks_cold, state_bits, sync_pool_gauge,
};

/// Upper capacity retained per TLS recycle scratch vector after a drop finishes so a transient
/// massive drop cannot pin unbounded MiBs until idle `rest()`, while normal steady-state drops
/// stay warm with zero allocations.
const MAX_RETAINED_SCRATCH_CAP: usize = 1_024;

struct RecycleScratch {
    work: Vec<Vec<El>>,
    bufs: Vec<Vec<El>>,
    specs: Vec<Rc<TextSpec>>,
    strs: Vec<(usize, String)>,
    rej_bufs: Vec<Vec<El>>,
    rej_specs: Vec<Rc<TextSpec>>,
    rej_strs: Vec<String>,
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
                    .saturating_mul(std::mem::size_of::<(usize, String)>()),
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
                    .saturating_mul(std::mem::size_of::<String>()),
            )
    }
}

/// Clears all scratch vectors on drop (including unwind inside a child's `Drop` impl), caps
/// oversized TLS scratch capacities to `MAX_RETAINED_SCRATCH_CAP`, and updates the cached TLS
/// scratch byte count so `EL_POOL`'s gauge stays exact.
struct ScratchClear<'a> {
    scratch: &'a mut RecycleScratch,
    is_tls: bool,
    synced_bytes: usize,
}

impl Drop for ScratchClear<'_> {
    #[inline]
    fn drop(&mut self) {
        self.scratch.clear();
        if self.is_tls {
            self.scratch.cap_capacities();
            let bytes = self.scratch.heap_bytes();
            if bytes != self.synced_bytes {
                set_scratch_bytes(bytes);
            }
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
    strs: &mut [Option<(usize, String)>],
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
            pool.sync_state_bits();
            pool.sync_gauge();
        })
        .ok();
    drop(vec);
    if need_hooks {
        register_rest_hooks_cold();
    }
}

#[inline]
fn take_exact_str_buf(content: TextStr) -> Option<(usize, String)> {
    match content {
        TextStr::Owned(b) if (1..=MAX_EXACT_STR_BUF_LEN).contains(&b.len()) => {
            let len = b.len();
            let mut buf = String::from(b);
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
) -> (Option<Rc<TextSpec>>, Option<(usize, String)>) {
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
    let bits = state_bits();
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
            *bits = pool.sync_state_bits();
            if is_tls {
                let bytes = scratch.heap_bytes();
                if bytes != *synced_bytes {
                    set_scratch_bytes(bytes);
                    *synced_bytes = bytes;
                }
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
    bits: &mut u8,
) {
    if scratch.bufs.len() == MAX_RETAINED_SCRATCH_CAP {
        flush_harvested(scratch, is_tls, synced_bytes, need_hooks, bits);
    }
    if children_cap_wanted(buf.capacity(), *bits) {
        scratch.bufs.push(buf);
    }
}

#[inline]
fn push_harvested_text(
    scratch: &mut RecycleScratch,
    spec: Option<Rc<TextSpec>>,
    str_buf: Option<(usize, String)>,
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
    let mut need_hooks = false;
    let synced_bytes = {
        let mut guard = ScratchClear {
            scratch,
            is_tls,
            synced_bytes: if is_tls { scratch_bytes() } else { 0 },
        };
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
                &mut guard.synced_bytes,
                &mut need_hooks,
                bits,
            );
        }
        flush_harvested(
            &mut *guard.scratch,
            is_tls,
            &mut guard.synced_bytes,
            &mut need_hooks,
            bits,
        );
        guard.synced_bytes
    };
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
    let mut bits = state_bits();
    if bits & FULL_TEXT_MASK == FULL_TEXT_MASK {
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

#[inline(always)]
fn strip_el_text(
    el: &mut El,
    scratch: &mut RecycleScratch,
    is_tls: bool,
    synced_bytes: &mut usize,
    need_hooks: &mut bool,
    bits: &mut u8,
) {
    discard_if_secure(el);
    if let Some(t) = el.text.take() {
        let (want_spec, want_str) = (*bits & FULL_TEXT_SPECS == 0, *bits & FULL_EXACT_STRS == 0);
        if want_spec || want_str {
            let (rc, sb) = harvest_text_spec_mode(t.into_rc(), want_spec, want_str);
            push_harvested_text(scratch, rc, sb, is_tls, synced_bytes, need_hooks, bits);
        }
    }
}

#[inline(always)]
fn defer_or_harvest_vec(
    buf: Vec<El>,
    s: &mut RecycleScratch,
    is_tls: bool,
    sb: &mut usize,
    nh: &mut bool,
    b: &mut u8,
) {
    if !buf.is_empty() {
        s.work.push(buf);
    } else if children_cap_wanted(buf.capacity(), *b) {
        push_harvested_buf(s, buf, is_tls, sb, nh, b);
    }
}

/// Returns `true` if `RECYCLE_SCRATCH_BYTES` changed relative to the last `EL_POOL` gauge sync
/// and the caller should refresh `rune.el.pool` once `RECYCLE_SCRATCH` is released.
fn recycle_with_scratch(root: Vec<El>, scratch: &mut RecycleScratch, is_tls: bool) -> bool {
    let mut need_hooks = false;
    let mut bits = state_bits();
    let synced_bytes = {
        let mut guard = ScratchClear {
            scratch,
            is_tls,
            synced_bytes: if is_tls { scratch_bytes() } else { 0 },
        };
        let mut cur = root;
        'outer: loop {
            let (s, sb, nh, b) = (&mut *guard.scratch, &mut guard.synced_bytes, &mut need_hooks, &mut bits);
            let mut i = cur.len();
            while i > 0 {
                i -= 1;
                let nested = {
                    let el = &mut cur[i];
                    strip_el_text(el, s, is_tls, sb, nh, b);
                    (el.children.capacity() != 0).then(|| std::mem::take(&mut el.children))
                };
                if let Some(mut nested) = nested {
                    let mut j = nested.len();
                    while j > 0 {
                        j -= 1;
                        let gc = {
                            let child = &mut nested[j];
                            strip_el_text(child, s, is_tls, sb, nh, b);
                            (child.children.capacity() != 0).then(|| std::mem::take(&mut child.children))
                        };
                        if let Some(gc) = gc {
                            if !gc.is_empty() {
                                // `nested[j..]` and `cur[i..]` are already stripped; drop them and
                                // descend immediately so `work` stays bounded by `O(depth)`.
                                nested.truncate(j);
                                cur.truncate(i);
                                defer_or_harvest_vec(cur, s, is_tls, sb, nh, b);
                                defer_or_harvest_vec(nested, s, is_tls, sb, nh, b);
                                cur = gc;
                                continue 'outer;
                            }
                            if children_cap_wanted(gc.capacity(), *b) {
                                push_harvested_buf(s, gc, is_tls, sb, nh, b);
                            }
                        }
                    }
                    nested.clear();
                    if children_cap_wanted(nested.capacity(), *b) {
                        push_harvested_buf(s, nested, is_tls, sb, nh, b);
                    }
                }
            }
            cur.clear();
            if children_cap_wanted(cur.capacity(), *b) {
                push_harvested_buf(s, cur, is_tls, sb, nh, b);
            }
            let Some(next) = s.work.pop() else { break };
            cur = next;
        }
        flush_harvested(&mut *guard.scratch, is_tls, &mut guard.synced_bytes, &mut need_hooks, &mut bits);
        guard.synced_bytes
    };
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
                cold.discard_secure_tiers();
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

#[cold]
#[inline(never)]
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
        if children_cap_wanted(children.capacity(), state_bits()) {
            park_leaf_batch(Some(children), &mut [], &mut []);
        }
        return;
    }
    // Stack-inline zero-alloc single-borrow fast path for 1..=4 childless leaves (e.g. reused
    // list rows and grid cells).
    if children.len() <= 4 && children.iter().all(|c| c.children.capacity() == 0) {
        let mut specs: [Option<Rc<TextSpec>>; 4] = [const { None }; 4];
        let mut strs: [Option<(usize, String)>; 4] = [const { None }; 4];
        let mut spec_len = 0usize;
        let mut str_len = 0usize;
        let bits = state_bits();
        let (want_spec, want_str) = (bits & FULL_TEXT_SPECS == 0, bits & FULL_EXACT_STRS == 0);
        for el in &mut children {
            discard_if_secure(el);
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
        }
        children.clear();
        let vec = children_cap_wanted(children.capacity(), bits).then_some(children);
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
            + std::mem::size_of::<(usize, String)>()
            + std::mem::size_of::<String>())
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
    use crate::el::{El, TextSpec, TextStr, col, row, text};
    use crate::tok::TextStyle;

    use super::super::{
        EL_POOL, FULL_CHILDREN, FULL_EXACT_STRS, FULL_TEXT_SPECS, HAS_CHILDREN, HAS_EXACT_STRS,
        HAS_HANDLERS, HAS_LARGE_CHILDREN, HAS_TEXT_SPECS, MAX_CHILDREN_POOL_BYTES,
        MAX_EXACT_STR_BUF_LEN, MAX_EXACT_STR_POOL_BYTES, MAX_TEXT_SPEC_POOL_LEN,
        TRIM_KEEP_CHILDREN_PER_BUCKET, TRIM_KEEP_TEXT_SPECS, alloc_exact_boxed_str,
        alloc_handlers_rc, alloc_text_spec, bucket_for_cap, children_pool_len, clear_pool,
        exact_str_pool_len, full_bits, large_children_pool_len, pool_bytes, pool_gauge_bytes,
        pool_stats, push_child, recomputed_pool_bytes, recycle_handlers_rc, reset_pool_stats,
        state_bits, take_children, take_children_one, text_spec_pool_len, trim_pool,
    };
    use super::{
        RECYCLE_SCRATCH, harvest_text_spec_mode, pool_park_borrows, recycle_children,
        recycle_text_spec_batch, recycle_text_spec_rc, reset_pool_park_borrows,
        scratch_heap_bytes,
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
        let entry_bytes = MAX_EXACT_STR_BUF_LEN + std::mem::size_of::<String>();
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

        // Mid-batch fill refreshes `EL_POOL_STATE_BITS` after the first chunk flush and skips a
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

    #[test]
    fn exact_str_bufs_string_pool_roundtrips_utf8_and_ascii_with_state_bit() {
        assert_eq!(std::mem::size_of::<String>(), std::mem::size_of::<Vec<u8>>());
        clear_pool();
        reset_pool_stats();
        assert_eq!(state_bits() & HAS_EXACT_STRS, 0);

        let utf8_a = "héllo-wörld-🚀-exact-str-buf-pool-a!";
        let utf8_b = "càfé-naïve-✨-reused-str-buf-pool-b!";
        let ascii = "ascii-exact-str-buffer-pool-reuse-check!";
        assert_eq!(utf8_a.len(), 40);
        assert_eq!(utf8_b.len(), 40);
        assert_eq!(ascii.len(), 40);

        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::owned_from_str(utf8_a))));
        assert_eq!(exact_str_pool_len(), 1);
        assert_ne!(state_bits() & HAS_EXACT_STRS, 0);

        reset_pool_stats();
        let reused_utf8 = alloc_exact_boxed_str(utf8_b);
        assert_eq!(&*reused_utf8, utf8_b);
        assert_eq!(pool_stats().exact_str_hits, 1);
        assert_eq!(pool_stats().exact_str_misses, 0);
        assert_eq!(state_bits() & HAS_EXACT_STRS, 0);

        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::Owned(reused_utf8))));
        assert_ne!(state_bits() & HAS_EXACT_STRS, 0);
        let reused_ascii = alloc_exact_boxed_str(ascii);
        assert_eq!(&*reused_ascii, ascii);
        assert_eq!(pool_stats().exact_str_hits, 2);
        assert_eq!(state_bits() & HAS_EXACT_STRS, 0);
        clear_pool();
    }

    #[test]
    fn state_bits_invariants_hold_across_push_pop_flush_trim_and_clear() {
        clear_pool();
        reset_pool_stats();
        assert_eq!(state_bits(), 0);

        // Empty pops fast-exit without mutating bits while still recording misses.
        assert_eq!(take_children_one().capacity(), 0);
        assert_eq!(take_children(4).capacity(), 0);
        assert_eq!(take_children(512).capacity(), 0);
        let _ = alloc_text_spec(TextStr::EMPTY);
        let _ = alloc_exact_boxed_str(&"a".repeat(32));
        let handler = alloc_handlers_rc();
        let s = pool_stats();
        assert_eq!(s.children_misses, 2);
        assert_eq!(s.large_children_misses, 1);
        assert_eq!(s.text_spec_misses, 1);
        assert_eq!(s.exact_str_misses, 1);
        assert_eq!(s.handlers_misses, 1);
        assert_eq!(state_bits(), 0);

        // Handlers: park -> HAS_HANDLERS -> trim keeps warm -> pop clears.
        recycle_handlers_rc(handler);
        assert_eq!(state_bits(), HAS_HANDLERS);
        trim_pool();
        assert_eq!(state_bits(), HAS_HANDLERS);
        let _ = alloc_handlers_rc();
        assert_eq!(state_bits(), 0);

        // Large children: park -> HAS_LARGE_CHILDREN -> pop clears -> trim clears.
        recycle_children(Vec::with_capacity(512));
        assert_eq!(state_bits(), HAS_LARGE_CHILDREN);
        let popped_large = take_children(512);
        assert!(popped_large.capacity() >= 512);
        assert_eq!(state_bits(), 0);
        recycle_children(popped_large);
        trim_pool();
        assert_eq!(state_bits(), 0);

        // Children: single park/pop, then fill to MAX_CHILDREN_POOL_BYTES -> FULL_CHILDREN.
        recycle_children(Vec::with_capacity(4));
        assert_eq!(state_bits(), HAS_CHILDREN);
        let popped_one = take_children_one();
        assert_eq!(popped_one.capacity(), 4);
        assert_eq!(state_bits(), 0);
        drop(popped_one);
        clear_pool();

        // Pre-build a batched tree while empty so its `push_child` calls do not pop from the
        // filled pool and clear `FULL_CHILDREN` before the drop below.
        let batched_overflow = col().children((0..8).map(|_| row().child(row())));
        let el_bytes = std::mem::size_of::<El>();
        let fit_four = MAX_CHILDREN_POOL_BYTES / (4 * el_bytes);
        for _ in 0..fit_four {
            recycle_children(Vec::with_capacity(4));
        }
        let rem = MAX_CHILDREN_POOL_BYTES - fit_four * 4 * el_bytes;
        if rem >= el_bytes {
            recycle_children(Vec::with_capacity(rem / el_bytes));
        }
        assert_eq!(state_bits(), HAS_CHILDREN | FULL_CHILDREN);

        // Overflow child buffers skip EL_POOL with zero borrows (single and batched), while
        // large_children still parks.
        reset_pool_park_borrows();
        for _ in 0..16 {
            recycle_children(Vec::with_capacity(4));
        }
        drop(batched_overflow);
        assert_eq!(pool_park_borrows(), 0);
        recycle_children(Vec::with_capacity(512));
        assert_eq!(large_children_pool_len(), 1);
        assert_eq!(state_bits(), HAS_CHILDREN | FULL_CHILDREN | HAS_LARGE_CHILDREN);

        // Popping one child clears FULL_CHILDREN; trim drops large_children and keeps children warm.
        let one = take_children_one();
        assert_eq!(state_bits(), HAS_CHILDREN | HAS_LARGE_CHILDREN);
        drop(one);
        trim_pool();
        assert_eq!(state_bits(), HAS_CHILDREN);
        assert_eq!(large_children_pool_len(), 0);
        assert_eq!(pool_bytes(), recomputed_pool_bytes());

        // Single text spec + exact string transition HAS_TEXT_SPECS | HAS_EXACT_STRS -> 0 on pop.
        clear_pool();
        let long = "b".repeat(32);
        recycle_text_spec_rc(Rc::new(TextSpec::new(TextStr::owned_from_str(&long))));
        assert_eq!(state_bits(), HAS_TEXT_SPECS | HAS_EXACT_STRS);
        let _ = alloc_text_spec(TextStr::EMPTY);
        assert_eq!(state_bits(), HAS_EXACT_STRS);
        let _ = alloc_exact_boxed_str(&long);
        assert_eq!(state_bits(), 0);
        assert_eq!(pool_bytes(), recomputed_pool_bytes());
        clear_pool();
    }

    #[test]
    fn recycle_with_scratch_drains_one_level_inline_and_handles_depth_two_and_secure() {
        clear_pool();
        let long = "c".repeat(36);
        let two_level = col().children((0..8).map(|_| row().child(text(long.as_str())).child(text("s"))));
        drop(two_level);
        assert_eq!(children_pool_len(), 9);
        assert_eq!(text_spec_pool_len(), 16);
        assert_eq!(exact_str_pool_len(), 8);
        assert_eq!(RECYCLE_SCRATCH.try_with(|c| c.borrow().work.capacity()), Ok(0));

        // Depth >= 2 pushes grandchildren onto work stack and still pools empty pre-sized buffers.
        clear_pool();
        let make_branch = || {
            let mut empty_cap = row();
            empty_cap.children = Vec::with_capacity(4);
            row().child(col().child(text("gc"))).child(empty_cap)
        };
        drop(col().child(make_branch()).child(make_branch()));
        assert_eq!(children_pool_len(), 7);
        assert_eq!(text_spec_pool_len(), 2);
        assert_eq!(RECYCLE_SCRATCH.try_with(|c| c.borrow().work.len()), Ok(0));
        assert_eq!(pool_bytes(), recomputed_pool_bytes());

        // Secure 1-level child is never pooled while plain sibling still recycles.
        clear_pool();
        let mixed = col()
            .child(row().secure().child(text(long.as_str())))
            .child(row().child(text(long.as_str())));
        drop(mixed);
        assert_eq!(text_spec_pool_len(), 1);
        assert_eq!(exact_str_pool_len(), 1);
        clear_pool();
    }

    #[test]
    fn recycle_with_scratch_keeps_work_stack_o_depth_on_wide_depth_three_tree() {
        const WIDTH: usize = 2_048;

        // 1 wrapper per row: `nested` empties on truncation and is harvested immediately.
        clear_pool();
        let one_wrap = col().children((0..WIDTH).map(|_| row().child(col().child(text("leaf")))));
        drop(one_wrap);
        assert_eq!(children_pool_len(), WIDTH * 2);
        assert_eq!(large_children_pool_len(), 1);
        assert_eq!(text_spec_pool_len(), WIDTH);
        let cap_one = RECYCLE_SCRATCH.try_with(|c| c.borrow().work.capacity()).unwrap();
        assert!(cap_one <= 16, "work capacity {cap_one} must stay O(depth)");
        assert_eq!(RECYCLE_SCRATCH.try_with(|c| c.borrow().work.len()), Ok(0));
        assert_eq!(pool_bytes(), recomputed_pool_bytes());

        // 2 wrappers per row: both `cur` and non-empty `nested` tail defer to `work` (depth <= 2).
        clear_pool();
        let two_wrap = col().children(
            (0..WIDTH).map(|_| row().child(col().child(text("a"))).child(col().child(text("b")))),
        );
        drop(two_wrap);
        assert_eq!(children_pool_len(), WIDTH * 3);
        assert_eq!(large_children_pool_len(), 1);
        assert_eq!(text_spec_pool_len(), WIDTH * 2);
        let cap_two = RECYCLE_SCRATCH.try_with(|c| c.borrow().work.capacity()).unwrap();
        assert!(cap_two <= 16, "work capacity {cap_two} must stay O(depth)");
        assert_eq!(RECYCLE_SCRATCH.try_with(|c| c.borrow().work.len()), Ok(0));
        assert_eq!(pool_bytes(), recomputed_pool_bytes());
        clear_pool();
    }

    #[test]
    fn cap2_bucket_bins_promotes_falls_through_and_fits_grid_13k() {
        assert_eq!(bucket_for_cap(0), None);
        assert_eq!(bucket_for_cap(1), Some(0));
        assert_eq!(bucket_for_cap(2), Some(0));
        assert_eq!(bucket_for_cap(3), Some(1));
        assert_eq!(bucket_for_cap(4), Some(1));
        assert_eq!(bucket_for_cap(5), Some(2));

        let bucket_lens = || {
            EL_POOL
                .try_with(|c| c.borrow().children.each_ref().map(Vec::len))
                .unwrap()
        };

        clear_pool();
        let cap2: Vec<El> = Vec::with_capacity(2);
        let cap4: Vec<El> = Vec::with_capacity(4);
        let ptr2 = cap2.as_ptr().addr();
        let ptr4 = cap4.as_ptr().addr();
        recycle_children(cap2);
        recycle_children(cap4);
        assert_eq!(bucket_lens(), [1, 1, 0, 0, 0, 0]);
        assert_eq!(pool_bytes(), recomputed_pool_bytes());

        // `push_child` takes bucket 0 (`cap = 2`), then promotes `2 -> 4` inside the single
        // `grow_children_pooled` borrow (0 recycle park borrows) and parks `cap = 2` back.
        reset_pool_park_borrows();
        let mut buf: Vec<El> = Vec::new();
        push_child(&mut buf, row());
        assert_eq!((buf.as_ptr().addr(), buf.capacity()), (ptr2, 2));
        push_child(&mut buf, row());
        assert_eq!((buf.as_ptr().addr(), buf.capacity()), (ptr2, 2));
        push_child(&mut buf, row());
        assert_eq!((buf.len(), buf.as_ptr().addr(), buf.capacity()), (3, ptr4, 4));
        assert_eq!(pool_park_borrows(), 0);
        assert_eq!(bucket_lens(), [1, 0, 0, 0, 0, 0]);
        let back2 = take_children_one();
        assert_eq!((back2.as_ptr().addr(), back2.capacity()), (ptr2, 2));
        assert_eq!(bucket_lens(), [0, 0, 0, 0, 0, 0]);

        // Empty bucket 0 falls through to bucket 1 (`cap = 4`), but never steals bucket 2 (`8`).
        recycle_children(Vec::with_capacity(8));
        assert_eq!(take_children_one().capacity(), 0);
        let fb4: Vec<El> = Vec::with_capacity(4);
        let fb4_ptr = fb4.as_ptr().addr();
        recycle_children(fb4);
        let got4 = take_children_one();
        assert_eq!((got4.as_ptr().addr(), got4.capacity()), (fb4_ptr, 4));
        assert_eq!(bucket_lens(), [0, 0, 1, 0, 0, 0]);
        drop((buf, back2, got4));

        // 13,002 1-child (`cap = 2`) + 260 50-child containers fit inside 8 MiB on 64-bit.
        #[cfg(target_pointer_width = "64")]
        {
            clear_pool();
            let tree = col().children(
                (0..260).map(|_| col().children((0..50).map(|_| row().child(row())))),
            );
            drop(col().child(col().child(tree)));
            assert_eq!(bucket_lens(), [13_002, 0, 0, 0, 260, 0]);
            assert_eq!(large_children_pool_len(), 1);
            assert_eq!(pool_bytes(), recomputed_pool_bytes());
        }

        // `trim_pool` clamps bucket 0 to `TRIM_KEEP_CHILDREN_PER_BUCKET`; `clear_pool` drains to 0.
        clear_pool();
        for _ in 0..(TRIM_KEEP_CHILDREN_PER_BUCKET + 16) {
            recycle_children(Vec::with_capacity(2));
        }
        assert_eq!(bucket_lens()[0], TRIM_KEEP_CHILDREN_PER_BUCKET + 16);
        trim_pool();
        assert_eq!(bucket_lens()[0], TRIM_KEEP_CHILDREN_PER_BUCKET);
        assert_eq!(pool_bytes(), recomputed_pool_bytes());
        clear_pool();
        assert_eq!(bucket_lens(), [0, 0, 0, 0, 0, 0]);
        assert_eq!(pool_bytes(), 0);
        assert_eq!(pool_gauge_bytes(), 0);
    }
}
