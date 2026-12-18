//! Compact, `#![forbid(unsafe_code)]` slice-sorting helpers shared across the workspace.
//!
//! Routing integer and `(key, index)` sorts through the non-generic `#[inline(never)]` entry
//! points lets LLVM emit `core::slice::sort::unstable::ipnsort` once per element type instead of
//! once per caller closure, while [`small_sort_unstable_by`] and [`sort_by_u64_key_stable`] keep
//! custom-comparator and stable key sorts off `ipnsort`/`driftsort` with full `wasm32`
//! compatibility.

#![forbid(unsafe_code)]

use alloc::vec::Vec;

/// Sorts `(key, value)` pairs in ascending lexicographic order via one shared `ipnsort` copy.
#[inline(never)]
pub fn sort_u64_u32_pairs(slice: &mut [(u64, u32)]) {
    slice.sort_unstable();
}

/// Sorts `(key, value)` pairs in ascending lexicographic order via one shared `ipnsort` copy.
#[inline(never)]
pub fn sort_u32_pairs(slice: &mut [(u32, u32)]) {
    slice.sort_unstable();
}

/// Sorts `u64` values in ascending order via one shared `ipnsort` copy.
#[inline(never)]
pub fn sort_u64(slice: &mut [u64]) {
    slice.sort_unstable();
}

/// Sorts `u32` values in ascending order via one shared `ipnsort` copy.
#[inline(never)]
pub fn sort_u32(slice: &mut [u32]) {
    slice.sort_unstable();
}

/// Sorts `usize` values in ascending order via one shared `ipnsort` copy.
#[inline(never)]
pub fn sort_usize(slice: &mut [usize]) {
    slice.sort_unstable();
}

const INSERTION_THRESHOLD: usize = 20;
const INLINE_KEY_CAP: usize = 32;

/// Maps `v` to a `u32` whose ascending unsigned order matches [`f32::total_cmp`] exactly,
/// preserving `-NaN < -inf < -0.0 < +0.0 < +inf < +NaN` and NaN payload bits.
#[inline]
pub const fn f32_sort_key(v: f32) -> u32 {
    let bits = v.to_bits();
    let mask = if bits & (1u32 << 31) != 0 {
        u32::MAX
    } else {
        1u32 << 31
    };
    bits ^ mask
}

/// Sorts `slice` in place using `lt` without pulling in `core::slice::sort`'s `ipnsort` or
/// `driftsort` machinery (zero heap allocation, zero recursion, zero `unsafe`).
///
/// `lt` must define a strict weak ordering: `lt(a, b)` returns `true` iff `a` strictly precedes
/// `b`. Slices of length `<= 20` use insertion sort; longer slices use iterative in-place
/// heapsort (`O(n log n)` worst case), so this sort is **unstable** (equal elements may be
/// reordered for `len > 20`). Callers that need stability with a `u64`-packable key should use
/// [`sort_by_u64_key_stable`], or include the original index as a final tie-breaker in `lt`.
#[inline]
pub fn small_sort_unstable_by<T, F>(slice: &mut [T], lt: F)
where
    F: FnMut(&T, &T) -> bool,
{
    if core::mem::size_of::<T>() == 0 {
        return;
    }
    let len = slice.len();
    let mut sortable = SliceSort { slice, lt };
    small_sort_unstable_erased(len, &mut sortable);
}

/// Sorts `slice` stably in ascending order of the `u64` key returned by `key`, reusing the single
/// shared [`sort_u64_u32_pairs`] instantiation instead of monomorphizing `driftsort`.
///
/// Slices of length `<= 32` sort on the stack with zero heap allocation; longer slices check
/// whether the slice is already sorted before allocating a `(key, original_index)` buffer and
/// applying the resulting permutation in place.
///
/// # Panics
///
/// Panics if `slice.len() > u32::MAX as usize` (one sentinel value is reserved while applying
/// permutation cycles in place).
#[inline]
pub fn sort_by_u64_key_stable<T, F>(slice: &mut [T], mut key: F)
where
    F: FnMut(&T) -> u64,
{
    sort_by_u64_key_stable_inner(slice, &mut key);
}

trait Sortable {
    fn lt(&mut self, a: usize, b: usize) -> bool;
    fn swap(&mut self, a: usize, b: usize);
}

struct SliceSort<'a, T, F> {
    slice: &'a mut [T],
    lt: F,
}

impl<T, F: FnMut(&T, &T) -> bool> Sortable for SliceSort<'_, T, F> {
    fn lt(&mut self, a: usize, b: usize) -> bool {
        (self.lt)(&self.slice[a], &self.slice[b])
    }

    fn swap(&mut self, a: usize, b: usize) {
        self.slice.swap(a, b);
    }
}

#[inline(never)]
fn small_sort_unstable_erased(len: usize, items: &mut dyn Sortable) {
    if len < 2 {
        return;
    }
    if len <= INSERTION_THRESHOLD {
        insertion_sort_erased(len, items);
        return;
    }
    let mut start = len / 2;
    while start > 0 {
        start -= 1;
        sift_down_erased(start, len, items);
    }
    let mut end = len;
    while end > 1 {
        end -= 1;
        items.swap(0, end);
        sift_down_erased(0, end, items);
    }
}

fn insertion_sort_erased(len: usize, items: &mut dyn Sortable) {
    let mut i = 1;
    while i < len {
        let mut j = i;
        while j > 0 && items.lt(j, j - 1) {
            items.swap(j - 1, j);
            j -= 1;
        }
        i += 1;
    }
}

fn sift_down_erased(mut root: usize, end: usize, items: &mut dyn Sortable) {
    loop {
        let left = root * 2 + 1;
        if left >= end {
            break;
        }
        let mut largest = left;
        let right = left + 1;
        if right < end && items.lt(left, right) {
            largest = right;
        }
        if !items.lt(root, largest) {
            break;
        }
        items.swap(root, largest);
        root = largest;
    }
}

#[inline(never)]
fn sort_by_u64_key_stable_inner<T>(slice: &mut [T], key: &mut dyn FnMut(&T) -> u64) {
    let len = slice.len();
    if core::mem::size_of::<T>() == 0 || len < 2 {
        return;
    }
    if len <= INLINE_KEY_CAP {
        let mut buf = [(0u64, 0u32); INLINE_KEY_CAP];
        let mut sorted = true;
        let mut prev = 0u64;
        for (i, item) in slice.iter().enumerate() {
            let k = key(item);
            if i > 0 && k < prev {
                sorted = false;
            }
            prev = k;
            buf[i] = (k, i as u32);
        }
        if !sorted {
            apply_u64_key_permutation(slice, &mut buf[..len]);
        }
        return;
    }
    assert!(
        len <= u32::MAX as usize,
        "sort_by_u64_key_stable requires slice.len() <= u32::MAX",
    );
    let mut prev = key(&slice[0]);
    let mut sorted = true;
    for item in &slice[1..] {
        let k = key(item);
        if k < prev {
            sorted = false;
            break;
        }
        prev = k;
    }
    if sorted {
        return;
    }
    let mut pairs: Vec<(u64, u32)> = slice
        .iter()
        .enumerate()
        .map(|(i, item)| (key(item), i as u32))
        .collect();
    apply_u64_key_permutation(slice, &mut pairs);
}

#[inline]
fn apply_u64_key_permutation<T>(slice: &mut [T], keys: &mut [(u64, u32)]) {
    debug_assert_eq!(slice.len(), keys.len());
    apply_u64_key_permutation_erased(keys, &mut |a, b| slice.swap(a, b));
}

#[inline(never)]
fn apply_u64_key_permutation_erased(keys: &mut [(u64, u32)], swap: &mut dyn FnMut(usize, usize)) {
    sort_u64_u32_pairs(keys);
    for start in 0..keys.len() {
        if keys[start].1 == u32::MAX {
            continue;
        }
        let mut cur = start;
        loop {
            let src = keys[cur].1 as usize;
            keys[cur].1 = u32::MAX;
            if src == start {
                break;
            }
            swap(cur, src);
            cur = src;
        }
    }
}

#[cfg(test)]
#[path = "sort_tests.rs"]
mod tests;
