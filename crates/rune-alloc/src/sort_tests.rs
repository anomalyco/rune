use alloc::format;
use alloc::string::String;
use alloc::vec;

use super::*;

fn assert_cases<T: Ord + Clone + core::fmt::Debug>(sort_fn: fn(&mut [T]), cases: [&mut [T]; 5]) {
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
