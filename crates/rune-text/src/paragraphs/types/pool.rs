//! Thread-local recycled `Vec<Paragraph>` pool bounded by cache-lease accounting.

use super::Paragraph;

const PARAGRAPH_POOL_SLOTS: usize = 4;
const PARAGRAPH_POOL_MIN_CAP: usize = 8;
pub(in crate::paragraphs) const PARAGRAPH_POOL_MAX_CAP: usize = 4096;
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
    static PARAGRAPH_VEC_POOL: std::cell::RefCell<ParagraphVecPool> =
        std::cell::RefCell::new(ParagraphVecPool::default());
}

#[cfg(test)]
pub(crate) fn clear_paragraph_vec_pool() {
    PARAGRAPH_VEC_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut() {
                pool.slots = Default::default();
                pool.lease.set(0);
            }
        })
        .ok();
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
    PARAGRAPH_VEC_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = pool.slots.iter_mut().find(|s| s.capacity() == 0) {
                *slot = v;
                pool.sync_lease();
                return;
            }
            if let Some(smallest) = pool.slots.iter_mut().min_by_key(|s| s.capacity())
                && smallest.capacity() < cap
            {
                *smallest = v;
                pool.sync_lease();
            }
        })
        .ok();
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
