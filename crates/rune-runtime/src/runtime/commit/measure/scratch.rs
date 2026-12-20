//! Bounded, rest- and trim-aware thread-local scratch pools shared across `commit/`.
//!
//! All statics go through [`rune_core::tls::thread_local!`] (required by Android's single-key TLS
//! bank and compatible with `wasm32`), borrow via `try_with` + `try_borrow_mut` with fresh-buffer
//! fallback on re-entrancy or thread teardown, clear every buffer on both entry and exit (including
//! unwinds), cap per-commit capacity against single-frame spikes, shrink on
//! `register_thread_trim_hook`, drop to 0 B on `register_thread_rest_hook`, and report retained
//! capacity through a `procwatch::Lease` on `NODES_GAUGE`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crate::runtime::rest::{
    register_thread_rest_hook, register_thread_trim_hook, shrink_clear, shrink_map, shrink_set,
};
use crate::runtime::{HashMap, HashSet, layout_read};

rune_core::tls::thread_local! {
    static EMPTY_LAYOUT_RECTS: layout_read::LayoutRects = layout_read::LayoutRects::default();
}

/// Returns a shared empty `LayoutRects` without allocating fresh `Rc` boxes on every
/// `MeasureMode::Light` live-resize pass.
#[inline]
pub(super) fn empty_layout_rects() -> layout_read::LayoutRects {
    EMPTY_LAYOUT_RECTS.with(Clone::clone)
}

/// Maximum `Rc<Cell<bool>>` handles held in the per-thread `keyboard_inset_read` pool.
const KB_INSET_POOL_CAP: usize = 4;
/// Warm idle `Rc<Cell<bool>>` handles kept across active `trim_unused` passes (root + retained).
const KB_INSET_TRIM_KEEP: usize = 2;

struct KbInsetPool {
    slots: [Option<Rc<Cell<bool>>>; KB_INSET_POOL_CAP],
    registered: bool,
    lease: procwatch::Lease,
}

impl KbInsetPool {
    const fn new() -> Self {
        Self {
            slots: [const { None }; KB_INSET_POOL_CAP],
            registered: false,
            lease: procwatch::Lease::empty(&crate::runtime::types::tree_state::NODES_GAUGE),
        }
    }

    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            // `Rc<Cell<bool>>` holds `(strong: usize, weak: usize, value: Cell<bool>)` padded to
            // pointer alignment.
            let slot_bytes = 3usize.saturating_mul(size_of::<usize>());
            let count = self.slots.iter().filter(|s| s.is_some()).count();
            self.lease.set(count.saturating_mul(slot_bytes));
        }
    }
}

rune_core::tls::thread_local! {
    static KB_INSET_POOL: RefCell<KbInsetPool> = const { RefCell::new(KbInsetPool::new()) };
}

fn rest_kb_inset_pool() {
    KB_INSET_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut() {
                pool.slots = [const { None }; KB_INSET_POOL_CAP];
                pool.sync_gauge();
            }
        })
        .ok();
}

fn trim_kb_inset_pool() {
    KB_INSET_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut() {
                let mut kept = 0usize;
                for slot in &mut pool.slots {
                    let keep = slot.as_ref().is_some_and(|rc| {
                        Rc::strong_count(rc) == 1 && Rc::weak_count(rc) == 0 && kept < KB_INSET_TRIM_KEEP
                    });
                    if keep {
                        kept += 1;
                    } else {
                        *slot = None;
                    }
                }
                pool.sync_gauge();
            }
        })
        .ok();
}

/// Returns a uniquely observable `Rc<Cell<bool>>` initialized to `false` for
/// `CxCore::keyboard_inset_read`.
///
/// Reuses a pooled slot only when `Rc::strong_count == 1 && Rc::weak_count == 0` (owned solely by
/// the pool), so concurrent builds (`template_cx` + `sub_cx`, nested retained regions, re-entrant
/// commits) and any closure that retains a `Clone` or `Weak` clone never alias a future commit.
#[inline]
pub(crate) fn acquire_keyboard_inset_read() -> Rc<Cell<bool>> {
    let (picked, need_register) = KB_INSET_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return (None, false);
            };
            let reg = if pool.registered {
                false
            } else {
                pool.registered = true;
                true
            };
            for slot in &pool.slots {
                if let Some(rc) = slot.as_ref()
                    && Rc::strong_count(rc) == 1
                    && Rc::weak_count(rc) == 0
                {
                    rc.set(false);
                    return (Some(Rc::clone(rc)), reg);
                }
            }
            if let Some(empty) = pool.slots.iter_mut().find(|s| s.is_none()) {
                let rc = Rc::new(Cell::new(false));
                *empty = Some(Rc::clone(&rc));
                pool.sync_gauge();
                return (Some(rc), reg);
            }
            (None, reg)
        })
        .unwrap_or((None, false));
    if need_register {
        register_thread_rest_hook(rest_kb_inset_pool);
        register_thread_trim_hook(trim_kb_inset_pool);
    }
    picked.unwrap_or_else(|| Rc::new(Cell::new(false)))
}

/// Reusable scratch container managed by [`ScratchSlot`] and [`ScratchGuard`].
pub(crate) trait ScratchBuf: Default {
    /// Drops all elements so no stale values or `Rc`/`Arc`/`NodeId` handles leak between uses.
    fn clear(&mut self);
    /// Applies per-use upper-bound capacity caps before returning to TLS.
    fn cap(&mut self);
    /// Shrinks to warm floors when `register_thread_trim_hook` fires.
    fn trim(&mut self);
    /// Estimated heap capacity in bytes (must be `0` for `Self::default()`).
    fn retained_bytes(&self) -> usize;
}

/// Single-slot per-thread scratch storage with rest/trim generation tracking and a heap lease.
pub(crate) struct ScratchSlot<T> {
    buf: Option<T>,
    registered: bool,
    rest_gen: u64,
    trim_gen: u64,
    lease: procwatch::Lease,
}

impl<T> ScratchSlot<T> {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            buf: None,
            registered: false,
            rest_gen: 0,
            trim_gen: 0,
            lease: procwatch::Lease::empty(&crate::runtime::types::tree_state::NODES_GAUGE),
        }
    }
}

impl<T: ScratchBuf> ScratchSlot<T> {
    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.buf.as_ref().map_or(0, ScratchBuf::retained_bytes));
        }
    }
}

/// RAII handle holding a `ScratchBuf` checked out from a thread-local [`ScratchSlot`].
///
/// Clears the buffer on entry and drop, caps spike capacity, honors any intervening rest or trim
/// hook, and drops the buffer cleanly on re-entrancy or thread teardown.
pub(crate) struct ScratchGuard<T: ScratchBuf + 'static> {
    buf: T,
    rest_gen: u64,
    trim_gen: u64,
    pool: &'static rune_core::tls::LocalKey<RefCell<ScratchSlot<T>>>,
}

impl<T: ScratchBuf + 'static> Deref for ScratchGuard<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        &self.buf
    }
}

impl<T: ScratchBuf + 'static> DerefMut for ScratchGuard<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.buf
    }
}

impl<T: ScratchBuf + 'static> Drop for ScratchGuard<T> {
    #[inline]
    fn drop(&mut self) {
        self.buf.clear();
        if self.buf.retained_bytes() == 0 {
            return;
        }
        let mut buf = std::mem::take(&mut self.buf);
        buf.cap();
        if buf.retained_bytes() == 0 {
            return;
        }
        let rest_gen = self.rest_gen;
        let trim_gen = self.trim_gen;
        self.pool
            .try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    if slot.rest_gen != rest_gen {
                        return;
                    }
                    if slot.trim_gen != trim_gen {
                        buf.trim();
                    }
                    let new_bytes = buf.retained_bytes();
                    let cur_bytes = slot.buf.as_ref().map_or(0, ScratchBuf::retained_bytes);
                    if new_bytes > cur_bytes {
                        slot.buf = Some(buf);
                        slot.sync_gauge();
                    }
                }
            })
            .ok();
    }
}

/// Checks out the cached buffer from `pool` (clearing on entry) or returns a fresh default buffer
/// if empty, currently checked out by an outer call, or accessed during thread teardown.
#[inline]
pub(crate) fn take_slot<T: ScratchBuf + 'static>(
    pool: &'static rune_core::tls::LocalKey<RefCell<ScratchSlot<T>>>,
    on_rest: fn(),
    on_trim: fn(),
) -> ScratchGuard<T> {
    let (mut buf, rest_gen, trim_gen, need_register) = pool
        .try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return (T::default(), 0, 0, false);
            };
            let reg = if slot.registered {
                false
            } else {
                slot.registered = true;
                true
            };
            let buf = slot.buf.take().unwrap_or_default();
            let rest_gen = slot.rest_gen;
            let trim_gen = slot.trim_gen;
            slot.sync_gauge();
            (buf, rest_gen, trim_gen, reg)
        })
        .unwrap_or_else(|_| (T::default(), 0, 0, false));
    if need_register {
        register_thread_rest_hook(on_rest);
        register_thread_trim_hook(on_trim);
    }
    buf.clear();
    ScratchGuard { buf, rest_gen, trim_gen, pool }
}

/// Releases any pooled buffer in `pool` and bumps `rest_gen` so in-flight guards drop theirs.
pub(crate) fn rest_slot<T: ScratchBuf>(
    pool: &'static rune_core::tls::LocalKey<RefCell<ScratchSlot<T>>>,
) {
    pool.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            slot.rest_gen = slot.rest_gen.wrapping_add(1);
            slot.buf = None;
            slot.sync_gauge();
        }
    })
    .ok();
}

/// Shrinks any pooled buffer in `pool` to its trim floor and bumps `trim_gen` for in-flight guards.
pub(crate) fn trim_slot<T: ScratchBuf>(
    pool: &'static rune_core::tls::LocalKey<RefCell<ScratchSlot<T>>>,
) {
    pool.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            slot.trim_gen = slot.trim_gen.wrapping_add(1);
            if let Some(buf) = slot.buf.as_mut() {
                buf.trim();
                if buf.retained_bytes() == 0 {
                    slot.buf = None;
                }
            }
            slot.sync_gauge();
        }
    })
    .ok();
}

#[inline]
pub(crate) fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

#[inline]
pub(crate) fn map_cap_bytes<K, V>(m: &HashMap<K, V>) -> usize {
    m.capacity().saturating_mul(size_of::<(K, V)>().saturating_add(1))
}

#[inline]
pub(crate) fn set_cap_bytes<T>(s: &HashSet<T>) -> usize {
    s.capacity().saturating_mul(size_of::<T>().saturating_add(1))
}

#[inline]
pub(crate) fn clear_shrink_map<K: Eq + std::hash::Hash, V>(m: &mut HashMap<K, V>, cap: usize) {
    m.clear();
    shrink_map(m, cap);
}

#[inline]
pub(crate) fn clear_shrink_set<T: Eq + std::hash::Hash>(s: &mut HashSet<T>, cap: usize) {
    s.clear();
    shrink_set(s, cap);
}

#[inline]
pub(crate) fn clear_shrink_string(s: &mut String, cap: usize) {
    s.clear();
    if s.capacity() > cap {
        s.shrink_to(cap);
    }
}

/// Appends `(idx, path)` at `ordered[*count]`, reusing an existing cleared `String` buffer when
/// present so repeated commits avoid per-list `String` heap allocations.
#[inline]
pub(crate) fn push_ordered_path(
    ordered: &mut Vec<(usize, String)>,
    count: &mut usize,
    idx: usize,
    path: &str,
) {
    if let Some(slot) = ordered.get_mut(*count) {
        slot.0 = idx;
        slot.1.clear();
        slot.1.push_str(path);
    } else {
        ordered.push((idx, path.to_owned()));
    }
    *count += 1;
}

#[inline]
pub(crate) fn clear_ordered_paths(ordered: &mut [(usize, String)]) {
    for (idx, s) in ordered.iter_mut() {
        *idx = 0;
        s.clear();
    }
}

#[inline]
pub(crate) fn shrink_ordered_paths(
    ordered: &mut Vec<(usize, String)>,
    max_len: usize,
    max_str_cap: usize,
) {
    if ordered.len() > max_len {
        ordered.truncate(max_len);
    }
    for (idx, s) in ordered.iter_mut() {
        *idx = 0;
        clear_shrink_string(s, max_str_cap);
    }
    if ordered.capacity() > max_len {
        ordered.shrink_to(max_len);
    }
}

#[inline]
pub(crate) fn ordered_paths_bytes(ordered: &Vec<(usize, String)>) -> usize {
    ordered.iter().fold(vec_cap_bytes(ordered), |acc, (_, s)| acc.saturating_add(s.capacity()))
}

const SHADER_READS_CAP: usize = 64;
const SHADER_READS_TRIM: usize = 16;

impl ScratchBuf for Vec<u64> {
    #[inline]
    fn clear(&mut self) {
        Vec::clear(self);
    }
    fn cap(&mut self) {
        shrink_clear(self, SHADER_READS_CAP);
    }
    fn trim(&mut self) {
        shrink_clear(self, SHADER_READS_TRIM);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(self)
    }
}

rune_core::tls::thread_local! {
    static SHADER_READS_SCRATCH: RefCell<ScratchSlot<Vec<u64>>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_shader_reads_scratch() {
    rest_slot(&SHADER_READS_SCRATCH);
}

fn trim_shader_reads_scratch() {
    trim_slot(&SHADER_READS_SCRATCH);
}

/// Opaque `(rest, trim)` generation token captured when a `shader_status_reads` buffer is
/// checked out or cloned, so [`recycle_shader_status_reads`] honors intervening rest and trim
/// hooks identically to [`ScratchGuard::drop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScratchEpoch {
    rest: u64,
    trim: u64,
}

/// Returns the current `(rest, trim)` epoch for `SHADER_READS_SCRATCH`, registering its rest and
/// trim hooks on first access so subsequent hooks advance the epoch.
#[inline]
pub(crate) fn shader_status_reads_epoch() -> Option<ScratchEpoch> {
    let (epoch, need_register) = SHADER_READS_SCRATCH
        .try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return (None, false);
            };
            let reg = if slot.registered {
                false
            } else {
                slot.registered = true;
                true
            };
            (Some(ScratchEpoch { rest: slot.rest_gen, trim: slot.trim_gen }), reg)
        })
        .unwrap_or((None, false));
    if need_register {
        register_thread_rest_hook(rest_shader_reads_scratch);
        register_thread_trim_hook(trim_shader_reads_scratch);
    }
    epoch
}

/// Takes a cleared `Vec<u64>` and its checkout epoch from TLS for `CxCore::shader_status_reads`.
#[inline]
pub(super) fn take_shader_status_reads() -> (Vec<u64>, Option<ScratchEpoch>) {
    let mut guard = take_slot(
        &SHADER_READS_SCRATCH,
        rest_shader_reads_scratch,
        trim_shader_reads_scratch,
    );
    let registered = SHADER_READS_SCRATCH
        .try_with(|cell| cell.try_borrow().is_ok_and(|s| s.registered))
        .unwrap_or(false);
    let epoch = registered.then_some(ScratchEpoch { rest: guard.rest_gen, trim: guard.trim_gen });
    (std::mem::take(&mut guard.buf), epoch)
}

/// Returns a `shader_status_reads` buffer to TLS if `epoch`'s rest generation still matches,
/// shrinking to `SHADER_READS_TRIM` when the trim generation advanced or capping to
/// `SHADER_READS_CAP` otherwise.
#[inline]
pub(crate) fn recycle_shader_status_reads(reads: Vec<u64>, epoch: ScratchEpoch) {
    if reads.capacity() == 0 {
        return;
    }
    drop(ScratchGuard {
        buf: reads,
        rest_gen: epoch.rest,
        trim_gen: epoch.trim,
        pool: &SHADER_READS_SCRATCH,
    });
}

#[cfg(test)]
#[path = "scratch_tests.rs"]
mod scratch_tests;
