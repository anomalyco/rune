//! Thread-local recycled `Vec<Paragraph>` pool bounded by cache-lease accounting.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::Paragraph;

const PARAGRAPH_POOL_SLOTS: usize = 4;
const PARAGRAPH_POOL_MIN_CAP: usize = 8;
pub(in crate::paragraphs) const PARAGRAPH_POOL_MAX_CAP: usize = 4096;
const PARAGRAPH_POOL_TRIM_CAP: usize = 1024;
const PARAGRAPH_IDLE_TRIM_FLOOR: usize = PARAGRAPH_POOL_MAX_CAP;
const PARAGRAPH_IDLE_TRIM_TRIGGER_MULT: usize = 4;
const PARAGRAPH_IDLE_TRIM_TARGET_MULT: usize = 2;

#[derive(Default)]
struct ParagraphVecPool {
    slots: [Vec<Paragraph>; PARAGRAPH_POOL_SLOTS],
    lease: crate::layout::cache::CacheLease,
}

impl ParagraphVecPool {
    fn sync_lease(&mut self) {
        let bytes: usize = self
            .slots
            .iter()
            .map(|v| v.capacity().saturating_mul(size_of::<Paragraph>()))
            .sum();
        self.lease.set(bytes);
    }
}

rune_core::tls::thread_local! {
    static PARAGRAPH_VEC_POOL: RefCell<ParagraphVecPool> =
        RefCell::new(ParagraphVecPool::default());
    static POOL_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[cold]
#[inline(never)]
fn register_pool_hooks() {
    register_thread_trim_hook(trim_paragraph_vec_pool);
    register_thread_rest_hook(clear_paragraph_vec_pool);
}

#[inline]
fn ensure_pool_hooks_registered() {
    if !POOL_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_pool_hooks();
    }
}

pub(crate) fn clear_paragraph_vec_pool() {
    let drained = PARAGRAPH_VEC_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return None;
            };
            let old = std::mem::take(&mut pool.slots);
            pool.lease.set(0);
            Some(old)
        })
        .ok()
        .flatten();
    drop(drained);
}

fn trim_paragraph_vec_pool() {
    let taken = PARAGRAPH_VEC_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return None;
            };
            let old = std::mem::take(&mut pool.slots);
            pool.lease.set(0);
            Some(old)
        })
        .ok()
        .flatten();
    let Some(mut slots) = taken else {
        return;
    };
    let best = slots
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() > 0)
        .max_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    let keep = best.map(|i| std::mem::take(&mut slots[i]));
    drop(slots);
    let Some(mut warm) = keep else {
        return;
    };
    warm.clear();
    if warm.capacity() > PARAGRAPH_POOL_TRIM_CAP {
        warm.shrink_to(PARAGRAPH_POOL_TRIM_CAP);
        if warm.capacity() > PARAGRAPH_POOL_TRIM_CAP {
            drop(warm);
            return;
        }
    }
    let mut incoming = Some(warm);
    let evicted = PARAGRAPH_VEC_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            if !pool.slots.iter().all(|s| s.capacity() == 0) {
                return None;
            }
            let old = std::mem::replace(&mut pool.slots[0], incoming.take()?);
            pool.sync_lease();
            Some(old)
        })
        .ok()
        .flatten();
    drop(evicted);
    drop(incoming);
}

pub(in crate::paragraphs) fn take_paragraph_vec(min_cap: usize) -> Vec<Paragraph> {
    if min_cap > PARAGRAPH_POOL_MAX_CAP {
        return Vec::with_capacity(min_cap);
    }
    let mut recycled = PARAGRAPH_VEC_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            let best = pool
                .slots
                .iter()
                .enumerate()
                .filter(|(_, v)| v.capacity() >= min_cap)
                .min_by_key(|(_, v)| v.capacity())
                .or_else(|| {
                    pool.slots
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| v.capacity() > 0)
                        .max_by_key(|(_, v)| v.capacity())
                })
                .map(|(i, _)| i);
            let taken = best.map(|i| std::mem::take(&mut pool.slots[i])).unwrap_or_default();
            pool.sync_lease();
            taken
        })
        .unwrap_or_default();
    if recycled.capacity() < min_cap {
        recycled.reserve(min_cap);
    }
    recycled
}

/// Reserves room for `additional` new records in a `Vec<Paragraph>` before an in-place `splice`.
/// Small vectors (`len <= PARAGRAPH_POOL_MAX_CAP`) use standard geometric growth; larger vectors
/// cap spare headroom to `max(additional, len / 8)` rounded up to a 4 KiB page boundary so one
/// newline or lazy run split never doubles a multi-megabyte paragraph table.
#[inline]
pub(in crate::paragraphs) fn reserve_paragraph_growth(v: &mut Vec<Paragraph>, additional: usize) {
    if additional == 0 || v.capacity().saturating_sub(v.len()) >= additional {
        return;
    }
    if v.len() <= PARAGRAPH_POOL_MAX_CAP {
        v.reserve(additional);
    } else {
        reserve_paragraph_growth_large(v, additional);
    }
}

const PAGE_BYTES: usize = 4096;

const fn gcd_usize(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

const fn page_align_records(elem_size: usize) -> usize {
    PAGE_BYTES / gcd_usize(PAGE_BYTES, elem_size)
}

const PAGE_ALIGN_RECORDS: usize = page_align_records(size_of::<Paragraph>());
const _: () = assert!((PAGE_ALIGN_RECORDS * size_of::<Paragraph>()) % PAGE_BYTES == 0);

#[inline]
fn large_paragraph_growth_target(len: usize, additional: usize, elem_size: usize) -> Option<usize> {
    let growth = additional.max(len / 8);
    let base = len.checked_add(growth)?;
    let align_records = page_align_records(elem_size);
    Some(base.checked_next_multiple_of(align_records).unwrap_or(base))
}

#[cold]
#[inline(never)]
fn reserve_paragraph_growth_large(v: &mut Vec<Paragraph>, additional: usize) {
    let len = v.len();
    let Some(target) = large_paragraph_growth_target(len, additional, size_of::<Paragraph>()) else {
        v.reserve_exact(additional);
        return;
    };
    if v.try_reserve_exact(target - len).is_err() {
        v.reserve_exact(additional);
    }
}

pub(in crate::paragraphs) fn recycle_paragraph_vec(mut v: Vec<Paragraph>) {
    v.clear();
    let cap = v.capacity();
    if !(PARAGRAPH_POOL_MIN_CAP..=PARAGRAPH_POOL_MAX_CAP).contains(&cap) {
        return;
    }
    let mut incoming = Some(v);
    let (stored, evicted) = PARAGRAPH_VEC_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return (false, None);
            };
            if let Some(slot) = pool.slots.iter_mut().find(|s| s.capacity() == 0)
                && let Some(buf) = incoming.take()
            {
                let old = std::mem::replace(slot, buf);
                pool.sync_lease();
                return (true, Some(old));
            }
            if let Some(smallest) = pool.slots.iter_mut().min_by_key(|s| s.capacity())
                && smallest.capacity() < cap
                && let Some(buf) = incoming.take()
            {
                let old = std::mem::replace(smallest, buf);
                pool.sync_lease();
                return (true, Some(old));
            }
            (false, None)
        })
        .unwrap_or((false, None));
    drop(evicted);
    drop(incoming);
    if stored {
        ensure_pool_hooks_registered();
    }
}

/// Target `Vec<Paragraph>` capacity when idle-trimming an oversized paragraph table, or `None`
/// when `cap` is already within the `4x` hysteresis band above `len.max(4_096)`.
#[inline]
pub(in crate::paragraphs) fn idle_paragraph_trim_target(len: usize, cap: usize) -> Option<usize> {
    let trigger = len
        .max(PARAGRAPH_IDLE_TRIM_FLOOR)
        .saturating_mul(PARAGRAPH_IDLE_TRIM_TRIGGER_MULT);
    if cap <= trigger {
        return None;
    }
    let target = len
        .saturating_mul(PARAGRAPH_IDLE_TRIM_TARGET_MULT)
        .max(PARAGRAPH_IDLE_TRIM_FLOOR);
    (target < cap).then_some(target)
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pool_fast_tests.rs"]
mod fast_tests;
