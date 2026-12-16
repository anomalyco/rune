//! Non-generic, `#[inline(never)]` unstable slice-sorting helpers shared across the workspace.
//!
//! Routing integer and `(key, index)` sorts through these concrete entry points lets LLVM emit
//! `core::slice::sort::unstable::ipnsort` once per element type instead of once per caller
//! closure, shrinking lean binaries with zero `unsafe` code and full `wasm32` compatibility.
//! Callers that need stable tie-breaking without pulling in `driftsort` can store the original
//! element index in the secondary `u32` of `(key, idx)`.

#![forbid(unsafe_code)]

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

#[cfg(test)]
mod tests {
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
}
