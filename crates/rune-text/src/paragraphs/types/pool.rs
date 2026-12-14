//! Thread-local recycled `Vec<Paragraph>` pool bounded by cache-lease accounting.

use super::Paragraph;

const PARAGRAPH_POOL_SLOTS: usize = 4;
const PARAGRAPH_POOL_MIN_CAP: usize = 8;
const PARAGRAPH_POOL_MAX_CAP: usize = 4096;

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

thread_local! {
    static PARAGRAPH_VEC_POOL: std::cell::RefCell<ParagraphVecPool> =
        std::cell::RefCell::new(ParagraphVecPool::default());
}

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
