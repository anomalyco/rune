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
mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;

    use super::*;

    fn assert_cases<T: Ord + Clone + core::fmt::Debug>(
        sort_fn: fn(&mut [T]),
        cases: [&mut [T]; 5],
    ) {
        for case in cases {
            let mut expected = case.to_vec();
            expected.sort();
            sort_fn(case);
            assert_eq!(&*case, expected.as_slice());
        }
    }

    #[test]
    fn sorts_u32_u64_and_usize_slices() {
        let mut e32: [u32; 0] = [];
        let mut s32 = [42u32];
        let mut a32 = [1, 2, 3, 4];
        let mut r32 = [9, 7, 5, 3, 1];
        let mut d32 = [3, 1, 2, 3, 1, 0, u32::MAX, 2];
        assert_cases(sort_u32, [&mut e32, &mut s32, &mut a32, &mut r32, &mut d32]);

        let mut e64: [u64; 0] = [];
        let mut s64 = [u64::MAX];
        let mut a64 = [0, 1, 2, u64::MAX];
        let mut r64 = [u64::MAX, 100, 10, 1, 0];
        let mut d64 = [5, 0, 5, 1, 0, 5, 2];
        assert_cases(sort_u64, [&mut e64, &mut s64, &mut a64, &mut r64, &mut d64]);

        let mut eu: [usize; 0] = [];
        let mut su = [7usize];
        let mut au = [0, 1, 2, 3];
        let mut ru = [4, 3, 2, 1, 0];
        let mut du = [2, 2, 1, 3, 1, 0];
        assert_cases(sort_usize, [&mut eu, &mut su, &mut au, &mut ru, &mut du]);
    }

    #[test]
    fn sorts_pairs_and_preserves_index_stability() {
        let mut e32: [(u32, u32); 0] = [];
        let mut s32 = [(9u32, 0u32)];
        let mut a32 = [(0, 0), (1, 1), (2, 2)];
        let mut r32 = [(3, 0), (2, 1), (1, 2)];
        let mut d32 = [(2, 0), (1, 1), (2, 2), (1, 3), (0, 4)];
        assert_cases(
            sort_u32_pairs,
            [&mut e32, &mut s32, &mut a32, &mut r32, &mut d32],
        );
        assert_eq!(d32, [(0, 4), (1, 1), (1, 3), (2, 0), (2, 2)]);

        let mut e64: [(u64, u32); 0] = [];
        let mut s64 = [(u64::MAX, 0u32)];
        let mut a64 = [(0, 0), (5, 1), (u64::MAX, 2)];
        let mut r64 = [(u64::MAX, 0), (5, 1), (0, 2)];
        let mut d64 = [(10, 0), (5, 1), (10, 2), (0, 3), (5, 4)];
        assert_cases(
            sort_u64_u32_pairs,
            [&mut e64, &mut s64, &mut a64, &mut r64, &mut d64],
        );
        assert_eq!(d64, [(0, 3), (5, 1), (5, 4), (10, 0), (10, 2)]);
    }

    const TEST_LENS: &[usize] = &[0, 1, 2, 19, 20, 21, 32, 33, 100, 500];

    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn small_sort_unstable_by_covers_threshold_and_shapes() {
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        for &len in TEST_LENS {
            let cases: [Vec<i64>; 5] = [
                (0..len as i64).collect(),
                (0..len as i64).rev().collect(),
                vec![42; len],
                (0..len).map(|i| ((i * 37) % 5) as i64).collect(),
                (0..len).map(|_| next_u64(&mut rng) as i64).collect(),
            ];
            for mut data in cases {
                let mut expected = data.clone();
                expected.sort();
                small_sort_unstable_by(&mut data, |a, b| a < b);
                assert_eq!(data, expected, "ascending mismatch for len={len}");

                expected.reverse();
                small_sort_unstable_by(&mut data, |a, b| b < a);
                assert_eq!(data, expected, "descending mismatch for len={len}");
            }
        }
        let mut zst = [(); 40];
        small_sort_unstable_by(&mut zst, |_, _| false);
    }

    #[test]
    fn sort_by_u64_key_stable_preserves_order_and_handles_non_copy() {
        let mut rng = 0xD1B5_4A32_D192_ED03u64;
        for &len in TEST_LENS {
            let key_sets: [Vec<u64>; 5] = [
                (0..len).map(|i| (i / 3) as u64).collect(),
                (0..len).map(|i| ((len - i) / 3) as u64).collect(),
                vec![7; len],
                (0..len).map(|_| next_u64(&mut rng) % 7).collect(),
                (0..len).map(|_| next_u64(&mut rng)).collect(),
            ];
            for keys in key_sets {
                let mut data: Vec<(u64, usize, String)> = keys
                    .into_iter()
                    .enumerate()
                    .map(|(i, k)| (k, i, format!("v{i}")))
                    .collect();
                let mut expected = data.clone();
                expected.sort_by_key(|item| item.0);
                sort_by_u64_key_stable(&mut data, |item| item.0);
                assert_eq!(data, expected, "stable mismatch for len={len}");
            }
        }
        let mut zst = [(); 40];
        sort_by_u64_key_stable(&mut zst, |_| 0);
    }

    #[test]
    fn f32_sort_key_matches_total_cmp() {
        let samples: &[f32] = &[
            f32::from_bits(u32::MAX),
            f32::from_bits(0xFFC0_0000),
            f32::from_bits(0xFF80_0001),
            f32::NEG_INFINITY,
            f32::MIN,
            -1.5,
            -f32::MIN_POSITIVE,
            f32::from_bits(0x8000_0001),
            -0.0,
            0.0,
            f32::from_bits(0x0000_0001),
            f32::MIN_POSITIVE,
            1.5,
            f32::MAX,
            f32::INFINITY,
            f32::from_bits(0x7F80_0001),
            f32::from_bits(0x7FC0_0000),
            f32::from_bits(0x7FFF_FFFF),
        ];
        for &a in samples {
            for &b in samples {
                assert_eq!(f32_sort_key(a).cmp(&f32_sort_key(b)), a.total_cmp(&b));
                assert_eq!((!f32_sort_key(a)).cmp(&!f32_sort_key(b)), b.total_cmp(&a));
            }
        }
    }

    #[test]
    fn small_sort_erased_never_self_compares_and_matches_std() {
        struct Checked<'a> {
            data: &'a mut [i64],
            comparisons: usize,
        }

        impl Sortable for Checked<'_> {
            fn lt(&mut self, a: usize, b: usize) -> bool {
                assert_ne!(a, b, "must never compare index {a} with itself");
                self.comparisons += 1;
                self.data[a] < self.data[b]
            }

            fn swap(&mut self, a: usize, b: usize) {
                self.data.swap(a, b);
            }
        }

        let mut rng = 0x243F_6A88_85A3_08D3u64;
        for len in 0..=128usize {
            let cases: [Vec<i64>; 4] = [
                (0..len as i64).collect(),
                (0..len as i64).rev().collect(),
                vec![-7; len],
                (0..len).map(|_| next_u64(&mut rng) as i64).collect(),
            ];
            for original in cases {
                let mut expected = original.clone();
                expected.sort_unstable();

                let mut erased = original.clone();
                let mut checked = Checked {
                    data: &mut erased,
                    comparisons: 0,
                };
                small_sort_unstable_erased(len, &mut checked);
                if len < 2 {
                    assert_eq!(checked.comparisons, 0);
                }
                assert_eq!(erased, expected, "erased mismatch for len={len}");

                let mut public = original;
                small_sort_unstable_by(&mut public, |a, b| {
                    assert!(!core::ptr::eq(a, b), "self-comparison at len={len}");
                    a < b
                });
                assert_eq!(public, expected, "public mismatch for len={len}");
            }
        }
    }

    #[test]
    fn apply_u64_key_permutation_matches_sort_by_key() {
        let mut rng = 0x1319_8A2E_0370_7344u64;
        for len in 0..=128usize {
            let key_sets: [Vec<u64>; 4] = [
                (0..len as u64).collect(),
                (0..len as u64).rev().collect(),
                vec![99; len],
                (0..len).map(|_| next_u64(&mut rng) % 11).collect(),
            ];
            for keys in key_sets {
                let mut data: Vec<(u64, usize, String)> = keys
                    .iter()
                    .enumerate()
                    .map(|(i, &k)| (k, i, format!("item-{i}")))
                    .collect();
                let mut expected = data.clone();
                expected.sort_by_key(|item| item.0);

                let mut pairs: Vec<(u64, u32)> = keys
                    .iter()
                    .enumerate()
                    .map(|(i, &k)| (k, i as u32))
                    .collect();
                apply_u64_key_permutation(&mut data, &mut pairs);
                assert_eq!(data, expected, "permutation mismatch for len={len}");
                assert!(pairs.iter().all(|&(_, idx)| idx == u32::MAX));
            }
        }
    }
}
