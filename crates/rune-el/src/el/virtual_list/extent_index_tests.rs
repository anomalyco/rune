//! Randomized property tests, boundary checks, and 10M-row precision stress tests for
//! [`RowExtentIndex`].

use super::RowExtentIndex;

/// Deterministic xorshift64 PRNG so randomized tests need zero external dependencies and remain
/// reproducible across platforms (including `wasm32`).
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    fn gen_bool(&mut self, num: u64, den: u64) -> bool {
        (self.next_u64() % den) < num
    }

    fn gen_extent(&mut self) -> f64 {
        match self.next_u64() % 10 {
            0 => 0.0,
            1 => 1.0,
            2 => 32.0,
            3 => 64.0,
            4 => 12.5,
            _ => ((self.next_u64() % 400) as f64) * 0.25,
        }
    }
}

/// Naive `Vec<Option<f64>>` oracle matching [`RowExtentIndex`] semantics exactly.
struct Oracle {
    default_extent: f64,
    gap: f64,
    rows: Vec<Option<f64>>,
}

impl Oracle {
    fn new(len: usize, default_extent: f64, gap: f64) -> Self {
        Self {
            default_extent: norm(default_extent),
            gap: norm(gap),
            rows: vec![None; len],
        }
    }

    fn resolved(&self, i: usize) -> f64 {
        self.rows[i].unwrap_or(self.default_extent)
    }

    fn default_count(&self) -> usize {
        self.rows.iter().filter(|r| r.is_none()).count()
    }

    fn sum_extents(&self, count: usize) -> f64 {
        let k = count.min(self.rows.len());
        (0..k).map(|i| self.resolved(i)).sum()
    }

    fn offset_of(&self, index: usize) -> f64 {
        let n = self.rows.len();
        let k = index.min(n);
        if k == 0 {
            0.0
        } else if k < n {
            self.sum_extents(k) + (k as f64) * self.gap
        } else {
            self.sum_extents(n) + ((n - 1) as f64) * self.gap
        }
    }

    fn row_end(&self, count: usize) -> f64 {
        let k = count.min(self.rows.len());
        if k == 0 {
            0.0
        } else {
            self.sum_extents(k) + ((k - 1) as f64) * self.gap
        }
    }

    fn total_extent(&self) -> f64 {
        self.offset_of(self.rows.len())
    }

    fn index_at_offset(&self, y: f64) -> (usize, f64) {
        let n = self.rows.len();
        if n == 0 || y.is_nan() || y == f64::NEG_INFINITY {
            return (0, 0.0);
        }
        if y == f64::INFINITY {
            return (n - 1, self.resolved(n - 1));
        }
        let mut r = 0usize;
        while r < n && self.sum_extents(r + 1) + ((r + 1) as f64) * self.gap <= y {
            r += 1;
        }
        let row = r.min(n - 1);
        (row, (y - self.offset_of(row)).max(0.0))
    }

    fn first_ending_after(&self, y: f64) -> usize {
        let n = self.rows.len();
        let mut r = 0usize;
        while r < n && self.row_end(r + 1) <= y {
            r += 1;
        }
        r
    }

    fn first_starting_at_or_after(&self, y: f64) -> usize {
        let n = self.rows.len();
        let mut r = 0usize;
        while r < n && self.offset_of(r) < y {
            r += 1;
        }
        r
    }
}

fn norm(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 { 0.0 } else { v }
}

fn assert_matches_oracle(idx: &RowExtentIndex, oracle: &Oracle, ctx: &str) {
    idx.assert_invariants();
    assert_eq!(idx.len(), oracle.rows.len(), "{ctx}: len");
    assert_eq!(idx.is_empty(), oracle.rows.is_empty(), "{ctx}: is_empty");
    assert_eq!(idx.default_count(), oracle.default_count(), "{ctx}: default_count");
    assert_eq!(
        idx.explicit_count(),
        oracle.rows.len() - oracle.default_count(),
        "{ctx}: explicit_count"
    );
    assert_eq!(idx.default_extent(), oracle.default_extent, "{ctx}: default_extent");
    assert_eq!(idx.gap(), oracle.gap, "{ctx}: gap");
    // All generated extents are exact dyadic multiples of 0.25, so sums match bit-for-bit.
    assert_eq!(idx.total_extent(), oracle.total_extent(), "{ctx}: total_extent");

    let n = oracle.rows.len();
    for i in 0..=n {
        assert_eq!(idx.offset_of(i), oracle.offset_of(i), "{ctx}: offset_of({i})");
        assert_eq!(idx.row_end(i), oracle.row_end(i), "{ctx}: row_end({i})");
    }
    assert_eq!(idx.offset_of(n + 5), oracle.total_extent(), "{ctx}: offset_of clamped");
    assert_eq!(idx.row_end(n + 5), oracle.total_extent(), "{ctx}: row_end clamped");
    assert_eq!(idx.extent_of(n), None, "{ctx}: extent_of OOB");
    assert!(!idx.is_explicit(n), "{ctx}: is_explicit OOB");
    for i in 0..n {
        assert_eq!(idx.extent_of(i), Some(oracle.resolved(i)), "{ctx}: extent_of({i})");
        assert_eq!(idx.is_explicit(i), oracle.rows[i].is_some(), "{ctx}: is_explicit({i})");
    }
}

#[test]
fn bulk_load_boundary_sizes_satisfy_btree_invariants() {
    for len in [
        0, 1, 2, 15, 16, 17, 31, 32, 33, 47, 48, 63, 64, 65, 95, 96, 97, 128, 129, 512, 1_025,
        2_049, 2_500,
    ] {
        // Every row distinct so nothing coalesces and every leaf/internal boundary is exercised.
        let extents: Vec<Option<f64>> = (0..len).map(|i| Some(10.0 + (i % 97) as f64)).collect();
        let idx = RowExtentIndex::from_extents(24.0, 2.0, extents.iter().copied());
        idx.assert_invariants();
        assert_eq!(idx.len(), len);
        let mut expected = 0.0;
        for (i, ext) in extents.iter().enumerate() {
            assert_eq!(idx.offset_of(i), expected, "len={len}, i={i}");
            let h = ext.unwrap();
            assert_eq!(idx.row_end(i + 1), expected + h, "len={len}, row_end({})", i + 1);
            expected += h + 2.0;
        }
        let expected_total = if len == 0 { 0.0 } else { expected - 2.0 };
        assert_eq!(idx.total_extent(), expected_total, "len={len}: total");
    }
}

#[test]
fn randomized_operations_match_vec_oracle_small_and_deep_trees() {
    // Pass 1: small/medium list with exhaustive per-step verification.
    let mut rng = Rng(0xA11C_5EED_CAFE_BABE);
    let mut idx = RowExtentIndex::with_gap(0, 24.0, 3.0);
    let mut oracle = Oracle::new(0, 24.0, 3.0);

    for step in 0..450 {
        let n = oracle.rows.len();
        match rng.next_u64() % 10 {
            0..=1 if n > 0 => {
                // Point set_extent (including pinning a default row to default_extent).
                let i = rng.gen_range(n);
                let h = if rng.gen_bool(1, 5) { oracle.default_extent } else { rng.gen_extent() };
                let old = oracle.resolved(i);
                oracle.rows[i] = Some(h);
                let changed = idx.set_extent(i, h);
                assert_eq!(changed, old.to_bits() != h.to_bits(), "step {step}: set_extent({i}, {h})");
            }
            2 if n > 0 => {
                // Point clear_extent back to default.
                let i = rng.gen_range(n);
                let old = oracle.resolved(i);
                oracle.rows[i] = None;
                let changed = idx.clear_extent(i);
                assert_eq!(
                    changed,
                    old.to_bits() != oracle.default_extent.to_bits(),
                    "step {step}: clear_extent({i})"
                );
            }
            3 => {
                // Arbitrary mid-list splice with mixed default and explicit runs.
                let a = rng.gen_range(n + 1);
                let b = rng.gen_range(n + 1);
                let (start, end) = if a <= b { (a, b) } else { (b, a) };
                let ins_len = rng.gen_range(80);
                let rep: Vec<Option<f64>> = (0..ins_len)
                    .map(|_| if rng.gen_bool(2, 5) { None } else { Some(rng.gen_extent()) })
                    .collect();
                oracle.rows.splice(start..end, rep.iter().copied());
                idx.splice(start..end, rep);
            }
            4 => {
                // Splice compressed default run.
                let a = rng.gen_range(n + 1);
                let b = rng.gen_range(n + 1);
                let (start, end) = if a <= b { (a, b) } else { (b, a) };
                let ins_len = rng.gen_range(120);
                oracle.rows.splice(start..end, std::iter::repeat_n(None, ins_len));
                idx.splice_default(start..end, ins_len);
            }
            5 => {
                // Prepend mixed or default.
                let k = rng.gen_range(40);
                if rng.gen_bool(1, 2) {
                    oracle.rows.splice(0..0, std::iter::repeat_n(None, k));
                    idx.prepend_default(k);
                } else {
                    let rep: Vec<Option<f64>> = (0..k).map(|_| Some(rng.gen_extent())).collect();
                    oracle.rows.splice(0..0, rep.iter().copied());
                    idx.prepend(rep);
                }
            }
            6 => {
                // Append mixed or default.
                let k = rng.gen_range(40);
                if rng.gen_bool(1, 2) {
                    oracle.rows.extend(std::iter::repeat_n(None, k));
                    idx.append_default(k);
                } else {
                    let rep: Vec<Option<f64>> = (0..k).map(|_| Some(rng.gen_extent())).collect();
                    oracle.rows.extend(rep.iter().copied());
                    idx.append(rep);
                }
            }
            7 => {
                // O(1) default_extent update (explicit rows pinned!).
                let next = rng.gen_extent();
                let expect = next.to_bits() != oracle.default_extent.to_bits() && oracle.default_count() > 0;
                oracle.default_extent = next;
                assert_eq!(idx.set_default_extent(next), expect, "step {step}: set_default_extent");
            }
            8 => {
                // O(1) gap update.
                let next = if rng.gen_bool(1, 3) { 0.0 } else { (rng.next_u64() % 16) as f64 * 0.5 };
                let expect = next.to_bits() != oracle.gap.to_bits() && oracle.rows.len() > 1;
                oracle.gap = next;
                assert_eq!(idx.set_gap(next), expect, "step {step}: set_gap");
            }
            _ => {
                // Keep list size bounded for full O(N) oracle scan while still crossing MAX_LEAF.
                if n > 260 {
                    let start = rng.gen_range(n / 2);
                    let end = start + rng.gen_range(n - start);
                    oracle.rows.splice(start..end, std::iter::empty());
                    idx.splice_default(start..end, 0);
                } else if rng.gen_bool(1, 8) {
                    oracle.rows.fill(None);
                    idx.reset_all_to_default();
                    assert_eq!(idx.heap_bytes(), 0, "reset_all_to_default releases tree memory");
                }
            }
        }

        let ctx = format!("step {step} (len={})", oracle.rows.len());
        assert_matches_oracle(&idx, &oracle, &ctx);

        // Probe inverse lookup, ending-after, starting-at-or-after, and visible_range.
        let total = oracle.total_extent();
        let mut probes = vec![-10.0, -0.25, 0.0, 0.25, total - 0.25, total, total + 10.0];
        if !oracle.rows.is_empty() {
            for _ in 0..8 {
                let r = rng.gen_range(oracle.rows.len());
                let s = oracle.offset_of(r);
                let e = oracle.row_end(r + 1);
                probes.extend([s - 0.25, s, s + 0.25, e, e + 0.25]);
            }
        }
        for y in probes {
            assert_eq!(idx.index_at_offset(y), oracle.index_at_offset(y), "{ctx}: index_at_offset({y})");
            assert_eq!(idx.first_ending_after(y), oracle.first_ending_after(y), "{ctx}: first_ending_after({y})");
            assert_eq!(
                idx.first_starting_at_or_after(y),
                oracle.first_starting_at_or_after(y),
                "{ctx}: first_starting_at_or_after({y})"
            );
            let vp = 75.5;
            let got = idx.visible_range(y, vp);
            let exp_s = oracle.first_ending_after(y);
            let exp_e = oracle.first_starting_at_or_after(y + vp).max(exp_s);
            assert_eq!(got, exp_s..exp_e, "{ctx}: visible_range({y}, {vp})");
        }
    }

    // Pass 2: multi-level tree (`height >= 2`, exercising internal node split/join and
    // non-root leaf MIN_LEAF preservation when setting a run equal to both neighbors).
    let initial: Vec<Option<f64>> = (0..3_000).map(|i| Some(10.0 + ((i * 7) % 113) as f64)).collect();
    let mut deep = RowExtentIndex::from_extents(20.0, 4.0, initial.iter().copied());
    let mut deep_oracle = Oracle { default_extent: 20.0, gap: 4.0, rows: initial };
    assert!(deep.tree_height() >= 2, "expected height >= 2, got {}", deep.tree_height());

    // Flatten consecutive runs inside non-root leaves to force uncoalesced MIN_LEAF boundary,
    // then interleave splits & joins via splice to verify MIN_LEAF is never violated.
    for i in 0..200 {
        deep.set_extent(i, 32.0);
        deep_oracle.rows[i] = Some(32.0);
    }
    deep.assert_invariants();
    for step in 0..120 {
        let n = deep_oracle.rows.len();
        let a = rng.gen_range(n + 1);
        let b = (a + rng.gen_range(40)).min(n);
        let rep: Vec<Option<f64>> = (0..rng.gen_range(35))
            .map(|_| if rng.gen_bool(1, 3) { None } else { Some(rng.gen_extent()) })
            .collect();
        deep.splice(a..b, rep.iter().copied());
        deep_oracle.rows.splice(a..b, rep);
        deep.assert_invariants();
        assert_eq!(deep.len(), deep_oracle.rows.len(), "deep step {step}: len");
        assert_eq!(deep.total_extent(), deep_oracle.total_extent(), "deep step {step}: total");
        for _ in 0..6 {
            let probe_i = rng.gen_range(deep_oracle.rows.len() + 1);
            assert_eq!(deep.offset_of(probe_i), deep_oracle.offset_of(probe_i), "deep step {step}: offset({probe_i})");
        }
    }
}

#[test]
fn non_finite_negative_and_zero_cancellation_drift() {
    let mut idx = RowExtentIndex::with_gap(4, -5.0, f64::NAN);
    assert_eq!(idx.default_extent(), 0.0);
    assert_eq!(idx.gap(), 0.0);

    idx.set_default_extent(16.0);
    idx.set_extent(0, f64::NAN);
    idx.set_extent(1, f64::INFINITY);
    idx.set_extent(2, -12.0);
    assert_eq!(idx.extent_of(0), Some(0.0));
    assert_eq!(idx.extent_of(1), Some(0.0));
    assert_eq!(idx.extent_of(2), Some(0.0));
    assert_eq!(idx.extent_of(3), Some(16.0));
    assert_eq!(idx.index_at_offset(f64::NAN), (0, 0.0));
    assert_eq!(idx.index_at_offset(f64::NEG_INFINITY), (0, 0.0));
    assert_eq!(idx.index_at_offset(f64::INFINITY), (3, 16.0));
    // At y = 0.0 with leading zero-height rows, advances to first positive-end row.
    assert_eq!(idx.index_at_offset(0.0), (3, 0.0));

    // Zero floating-point subtraction drift: set row 0 to 1e12 then back to 1.0.
    idx.set_extent(1, 1.0);
    idx.set_extent(0, 1.0e12);
    assert_eq!(idx.offset_of(2), 1.0e12 + 1.0);
    idx.set_extent(0, 1.0);
    assert_eq!(idx.offset_of(1), 1.0);
    assert_eq!(idx.offset_of(2), 2.0);
    assert_eq!(idx.total_extent(), 18.0);

    // Reverting a single modified row in a uniform tree collapses back to zero heap bytes.
    let mut single = RowExtentIndex::new(500_000, 32.0);
    assert_eq!(single.heap_bytes(), 0);
    single.set_extent(123_456, 80.0);
    assert_eq!(single.run_count(), 3);
    single.clear_extent(123_456);
    assert_eq!(single.run_count(), 1);
    assert_eq!(single.heap_bytes(), 0);
}

/// 10,000,000-row stress test verifying:
/// - Zero heap allocation for uniform default-height runs and < 4 KiB with sparse measurements.
/// - Exact `f64` boundary separation of 1-pt rows past `2^24` pt (`rune#4690`, row 524,288) and
///   near row 9,999,999 (`~320,000,000` pt, where `f32` ULP is 32 pt!).
/// - Exact 1-pt camera delta distinction and distinct adjacent row local `f32` bounds after
///   subtracting the wide camera origin in `f64`.
/// - `O(log N)` million-row prepend, mid-list splice, and delete preserving sparse memory.
#[test]
fn ten_million_row_precision_and_sparse_memory() {
    const N: usize = 10_000_000;
    let mut idx = RowExtentIndex::new(N, 32.0);
    assert_eq!(idx.len(), N);
    assert_eq!(idx.run_count(), 1);
    assert_eq!(idx.heap_bytes(), 0);
    assert_eq!(idx.total_extent(), 320_000_000.0);

    // Exact 2^24 pt boundary (524,288 * 32 = 16,777,216): where `f32` `top + 1.0 == top`.
    let boundary = 524_288usize;
    assert_eq!(idx.offset_of(boundary), 16_777_216.0);
    idx.set_extent(boundary, 1.0);
    idx.set_extent(boundary + 1, 1.0);
    assert_eq!(idx.offset_of(boundary), 16_777_216.0);
    assert_eq!(idx.offset_of(boundary + 1), 16_777_217.0);
    assert_eq!(idx.offset_of(boundary + 2), 16_777_218.0);
    assert_eq!(idx.index_at_offset(16_777_216.0), (boundary, 0.0));
    assert_eq!(idx.index_at_offset(16_777_217.0), (boundary + 1, 0.0));

    // Near row 9,999,999 (~320,000,000 pt, where `f32` ULP is 32.0 pt).
    let r_a = N - 3; // 9,999,997
    let r_b = N - 2; // 9,999,998
    let r_c = N - 1; // 9,999,999
    idx.set_extent(r_a, 1.0);
    idx.set_extent(r_b, 1.0);
    idx.set_extent(r_c, 32.0);
    idx.assert_invariants();
    assert!(
        idx.heap_bytes() < 4_096,
        "10M sparsely measured rows must stay tiny, got {} bytes",
        idx.heap_bytes()
    );

    let y_a = idx.offset_of(r_a);
    let y_b = idx.offset_of(r_b);
    let y_c = idx.offset_of(r_c);
    assert!(y_a > 319_000_000.0);
    assert_eq!(y_b - y_a, 1.0);
    assert_eq!(y_c - y_b, 1.0);
    assert_eq!(idx.total_extent() - y_c, 32.0);
    // Sanity check that naive f32 would have collapsed all three rows together.
    assert_eq!(y_a as f32, y_b as f32);
    assert_eq!(y_b as f32, y_c as f32);

    // Exact 1-pt inverse lookup near row 9,999,999.
    assert_eq!(idx.index_at_offset(y_a), (r_a, 0.0));
    assert_eq!(idx.index_at_offset(y_a + 0.25), (r_a, 0.25));
    assert_eq!(idx.index_at_offset(y_b), (r_b, 0.0));
    assert_eq!(idx.index_at_offset(y_c), (r_c, 0.0));
    assert_eq!(idx.index_at_offset(y_c + 1.0), (r_c, 1.0));

    // Subtract camera origin in f64 first: adjacent 1-pt rows have distinct local f32 bounds,
    // and a 1-pt scroll delta shifts every row by exact -1.0_f32.
    let cam0 = y_a - 10.0;
    let cam1 = cam0 + 1.0;
    let b0_a = idx.local_bounds(r_a, cam0).unwrap();
    let b0_b = idx.local_bounds(r_b, cam0).unwrap();
    let b0_c = idx.local_bounds(r_c, cam0).unwrap();
    assert_eq!(b0_a, (10.0, 11.0));
    assert_eq!(b0_b, (11.0, 12.0));
    assert_eq!(b0_c, (12.0, 44.0));

    let b1_a = idx.local_bounds(r_a, cam1).unwrap();
    let b1_b = idx.local_bounds(r_b, cam1).unwrap();
    let b1_c = idx.local_bounds(r_c, cam1).unwrap();
    assert_eq!(b1_a, (9.0, 10.0));
    assert_eq!(b1_b, (10.0, 11.0));
    assert_eq!(b1_c, (11.0, 43.0));

    // O(log N) default-run prepend, mid-list splice, and delete at 10M+ scale.
    idx.prepend_default(1_000_000);
    assert_eq!(idx.len(), N + 1_000_000);
    assert_eq!(idx.offset_of(r_a + 1_000_000), y_a + 32_000_000.0);
    idx.splice_default(5_000_000..5_000_000, 500_000);
    assert_eq!(idx.len(), N + 1_500_000);
    assert_eq!(idx.offset_of(r_a + 1_500_000), y_a + 48_000_000.0);
    idx.splice_default(0..1_500_000, 0);
    assert_eq!(idx.len(), N);
    assert!(idx.heap_bytes() < 4_096);
    idx.assert_invariants();

    // O(1) default_extent update keeps explicit 1-pt rows pinned while shifting all default rows.
    idx.set_default_extent(40.0);
    assert_eq!(idx.extent_of(r_a), Some(1.0));
    assert_eq!(idx.extent_of(r_b), Some(1.0));
    assert_eq!(idx.extent_of(r_c), Some(32.0));
    assert_eq!(idx.extent_of(0), Some(40.0));
}

#[test]
#[should_panic(expected = "overflow")]
fn row_extent_index_append_overflow_panics_instead_of_wrapping() {
    let mut idx = RowExtentIndex::new(usize::MAX - 4, 32.0);
    idx.append_default(8);
}