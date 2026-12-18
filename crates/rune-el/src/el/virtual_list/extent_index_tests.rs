//! Randomized property tests, boundary checks, and 10M-row precision stress tests for
//! [`RowExtentIndex`].

use super::RowExtentIndex;
use super::extent_index::ExtentBuilder;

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

#[test]
fn single_run_same_gen_edge_and_mid_splices_coalesce_and_split() {
    let mut idx = RowExtentIndex::with_gap(0, 24.0, 2.0);
    let mut oracle = Oracle::new(0, 24.0, 2.0);
    let g0 = idx.extents_gen();
    idx.append_default(0);
    idx.append_stale(0);
    idx.prepend_default(0);
    idx.splice_default(0..0, 0);
    idx.replace_range_fresh(0..0, std::iter::empty());
    assert_eq!(idx.extents_gen(), g0);
    assert!(idx.is_empty());
    assert_eq!(idx.run_count(), 0);
    assert_eq!(idx.heap_bytes(), 0);
    assert_matches_oracle(&idx, &oracle, "empty no-ops");

    // Uniform default edits coalesce into a single inline run with zero retained heap.
    idx.append_default(4);
    oracle.rows.extend(std::iter::repeat_n(None, 4));
    idx.prepend_default(3);
    oracle.rows.splice(0..0, std::iter::repeat_n(None, 3));
    idx.append_default(5);
    oracle.rows.extend(std::iter::repeat_n(None, 5));
    idx.splice_default(2..2, 6);
    oracle.rows.splice(2..2, std::iter::repeat_n(None, 6));
    idx.splice_default(3..8, 2);
    oracle.rows.splice(3..8, std::iter::repeat_n(None, 2));
    idx.splice_default(4..9, 0);
    oracle.rows.splice(4..9, std::iter::empty());
    idx.splice_default(0..2, 0);
    oracle.rows.splice(0..2, std::iter::empty());
    idx.splice_default(6..8, 0);
    oracle.rows.splice(6..8, std::iter::empty());
    assert_eq!(idx.len(), 6);
    assert_eq!(idx.run_count(), 1);
    assert_eq!(idx.heap_bytes(), 0);
    assert_matches_oracle(&idx, &oracle, "coalesced default single");

    let g1 = idx.extents_gen();
    idx.splice_default(3..3, 0);
    assert_eq!(idx.extents_gen(), g1);

    idx.splice_default(0..6, 0);
    assert!(idx.is_empty());
    assert_eq!(idx.run_count(), 0);
    assert_eq!(idx.heap_bytes(), 0);
    idx.assert_invariants();

    // At generation 0, append_stale tags rows with saturating gen 0 (not stale).
    idx.append_stale(4);
    assert_eq!(idx.len(), 4);
    assert!(!idx.has_stale());
    assert_eq!(idx.run_count(), 1);
    assert_eq!(idx.heap_bytes(), 0);
    idx.assert_invariants();

    // Prefix replace, prepend, and append of default rows onto an explicit single run split to 2.
    let mut prefix = RowExtentIndex::from_extents(24.0, 2.0, std::iter::repeat_n(Some(40.0), 10));
    let mut prefix_oracle = Oracle {
        default_extent: 24.0,
        gap: 2.0,
        rows: vec![Some(40.0); 10],
    };
    assert_eq!(prefix.run_count(), 1);
    assert_eq!(prefix.heap_bytes(), 0);
    prefix.splice_default(0..3, 2);
    prefix_oracle
        .rows
        .splice(0..3, std::iter::repeat_n(None, 2));
    assert_eq!(prefix.run_count(), 2);
    assert_matches_oracle(&prefix, &prefix_oracle, "explicit single prefix split");

    let mut pre = RowExtentIndex::from_extents(24.0, 2.0, std::iter::repeat_n(Some(40.0), 10));
    let mut pre_oracle = Oracle {
        default_extent: 24.0,
        gap: 2.0,
        rows: vec![Some(40.0); 10],
    };
    pre.prepend_default(4);
    pre_oracle.rows.splice(0..0, std::iter::repeat_n(None, 4));
    assert_eq!(pre.run_count(), 2);
    assert_matches_oracle(&pre, &pre_oracle, "explicit single prepend split");

    let mut app = RowExtentIndex::from_extents(24.0, 2.0, std::iter::repeat_n(Some(40.0), 10));
    let mut app_oracle = Oracle {
        default_extent: 24.0,
        gap: 2.0,
        rows: vec![Some(40.0); 10],
    };
    app.append_default(3);
    app_oracle.rows.extend(std::iter::repeat_n(None, 3));
    assert_eq!(app.run_count(), 2);
    assert_matches_oracle(&app, &app_oracle, "explicit single append split");

    // Mid-list default splice splits an explicit single run into 3; whole-list splices collapse.
    let mut mid = RowExtentIndex::from_extents(24.0, 2.0, std::iter::repeat_n(Some(40.0), 10));
    let mut mid_oracle = Oracle {
        default_extent: 24.0,
        gap: 2.0,
        rows: vec![Some(40.0); 10],
    };
    mid.splice_default(2..6, 5);
    mid_oracle.rows.splice(2..6, std::iter::repeat_n(None, 5));
    assert_eq!(mid.run_count(), 3);
    assert_matches_oracle(&mid, &mid_oracle, "explicit single mid split");

    mid.splice_default(0..11, 5);
    assert_eq!(mid.len(), 5);
    assert_eq!(mid.default_count(), 5);
    assert_eq!(mid.run_count(), 1);
    assert_eq!(mid.heap_bytes(), 0);
    mid.assert_invariants();

    mid.set_extent(2, 60.0);
    assert_eq!(mid.run_count(), 3);
    mid.splice_default(0..5, 0);
    assert!(mid.is_empty());
    assert_eq!(mid.run_count(), 0);
    assert_eq!(mid.heap_bytes(), 0);
    mid.assert_invariants();

    // Mid-list delete and same-extent replacement on an explicit single run stay at 1 inline run.
    let mut same = RowExtentIndex::from_extents(24.0, 2.0, std::iter::repeat_n(Some(40.0), 10));
    same.splice_default(2..6, 0);
    assert_eq!(same.len(), 6);
    assert_eq!(same.run_count(), 1);
    assert_eq!(same.heap_bytes(), 0);
    same.replace_range_fresh(1..4, std::iter::repeat_n(Some(40.0), 5));
    assert_eq!(same.len(), 8);
    assert_eq!(same.run_count(), 1);
    assert_eq!(same.heap_bytes(), 0);
    same.assert_invariants();

    // Multi-run same-gen replacement coalesces at both seams of a single-run root.
    let mut multi = RowExtentIndex::from_extents(24.0, 2.0, std::iter::repeat_n(Some(40.0), 10));
    let mut multi_oracle = Oracle {
        default_extent: 24.0,
        gap: 2.0,
        rows: vec![Some(40.0); 10],
    };
    let rep = [Some(40.0), Some(12.0), Some(12.0), Some(40.0)];
    multi.replace_range_fresh(3..6, rep);
    multi_oracle.rows.splice(3..6, rep);
    assert_eq!(multi.len(), 11);
    assert_eq!(multi.run_count(), 3);
    assert_matches_oracle(
        &multi,
        &multi_oracle,
        "explicit single multi-run seam coalesce",
    );
}

#[test]
fn single_run_cross_gen_splices_and_append_stale_preserve_generations() {
    let mut idx = RowExtentIndex::with_gap(10, 24.0, 2.0);
    assert_eq!(idx.invalidate_generation(), 1);

    // Deleting from a stale single run stays a single inline run at the original generation.
    idx.splice_default(2..6, 0);
    assert_eq!(idx.len(), 6);
    assert_eq!(idx.run_count(), 1);
    assert_eq!(idx.heap_bytes(), 0);
    assert!(idx.has_stale());
    assert_eq!(idx.first_stale_with_gen(0..6), Some((0..6, 0)));
    idx.assert_invariants();

    // append_stale matches gen 0 and coalesces into the stale single run without allocating.
    idx.append_stale(4);
    assert_eq!(idx.len(), 10);
    assert_eq!(idx.run_count(), 1);
    assert_eq!(idx.heap_bytes(), 0);
    assert_eq!(idx.first_stale_with_gen(0..10), Some((0..10, 0)));
    idx.assert_invariants();

    // append_default tags gen 1, splitting into [stale(10), fresh(3)].
    idx.append_default(3);
    assert_eq!(idx.len(), 13);
    assert_eq!(idx.run_count(), 2);
    assert_eq!(idx.first_stale_with_gen(0..13), Some((0..10, 0)));
    assert!(idx.is_row_stale(9));
    assert!(!idx.is_row_stale(10));
    assert!(!idx.is_row_stale(12));
    idx.assert_invariants();

    // append_stale after a fresh trailing run starts a stale tail run, then coalesces into it.
    idx.append_stale(2);
    assert_eq!(idx.len(), 15);
    assert_eq!(idx.run_count(), 3);
    assert!(!idx.is_row_stale(12));
    assert!(idx.is_row_stale(13));
    idx.append_stale(5);
    assert_eq!(idx.len(), 20);
    assert_eq!(idx.run_count(), 3);
    assert_eq!(idx.first_stale_with_gen(10..20), Some((13..20, 0)));
    idx.assert_invariants();

    // prepend_default on a stale single run yields [fresh(3), stale(8)].
    let mut pre = RowExtentIndex::new(8, 30.0);
    pre.invalidate_generation();
    pre.prepend_default(3);
    assert_eq!(pre.len(), 11);
    assert_eq!(pre.run_count(), 2);
    assert!(!pre.is_row_stale(2));
    assert!(pre.is_row_stale(3));
    assert_eq!(pre.first_stale_with_gen(0..11), Some((3..11, 0)));
    pre.assert_invariants();

    // Mid-list splice_default on a stale single run yields [stale(3), fresh(2), stale(3)].
    let mut mid = RowExtentIndex::new(10, 30.0);
    mid.invalidate_generation();
    mid.splice_default(3..7, 2);
    assert_eq!(mid.len(), 8);
    assert_eq!(mid.run_count(), 3);
    assert!(mid.is_row_stale(2));
    assert!(!mid.is_row_stale(3));
    assert!(!mid.is_row_stale(4));
    assert!(mid.is_row_stale(5));
    assert_eq!(mid.first_stale_with_gen(0..8), Some((0..3, 0)));
    assert_eq!(mid.first_stale_with_gen(3..8), Some((5..8, 0)));
    mid.assert_invariants();

    // Whole-list splice_default replaces a stale root with a fresh single inline run.
    let mut whole = RowExtentIndex::new(10, 30.0);
    whole.invalidate_generation();
    whole.splice_default(0..10, 4);
    assert_eq!(whole.len(), 4);
    assert!(!whole.has_stale());
    assert_eq!(whole.run_count(), 1);
    assert_eq!(whole.heap_bytes(), 0);
    whole.assert_invariants();

    // Cross-gen single-run split across the MAX_LEAF (64) boundary (left + k + right).
    for k in [62usize, 63, 64, 130] {
        let mut boundary = RowExtentIndex::with_gap(10, 20.0, 1.0);
        boundary.invalidate_generation();
        let rep: Vec<Option<f64>> = (0..k).map(|i| Some(10.0 + (i % 97) as f64)).collect();
        boundary.replace_range_fresh(4..6, rep.iter().copied());
        boundary.assert_invariants();
        assert_eq!(boundary.len(), 8 + k, "k={k}");
        assert_eq!(
            boundary.first_stale_with_gen(0..8 + k),
            Some((0..4, 0)),
            "k={k}"
        );
        assert_eq!(
            boundary.first_stale_with_gen(4..8 + k),
            Some((4 + k..8 + k, 0)),
            "k={k}"
        );
        assert_eq!(boundary.extent_of(3), Some(20.0), "k={k}");
        assert_eq!(boundary.extent_of(4), rep[0], "k={k}");
        assert_eq!(boundary.extent_of(4 + k - 1), rep[k - 1], "k={k}");
        assert_eq!(boundary.extent_of(4 + k), Some(20.0), "k={k}");
        if k == 62 {
            assert_eq!(boundary.tree_height(), 0, "k={k} fits in a single leaf");
        } else {
            assert!(boundary.tree_height() >= 1, "k={k} splits past MAX_LEAF");
        }
    }
}

#[test]
fn replace_range_fresh_matches_extent_builder_and_deep_tree_default_splices() {
    for n in [0usize, 1, 2, 3, 63, 64, 65, 128, 129] {
        let extents: Vec<Option<f64>> = (0..n)
            .map(|i| {
                if i % 5 == 0 {
                    None
                } else {
                    Some(12.0 + (i % 89) as f64)
                }
            })
            .collect();
        let mut builder = ExtentBuilder::new();
        for &ext in &extents {
            builder.push(ext);
        }
        let via_builder = builder.finish(24.0, 2.0);

        let mut via_empty = RowExtentIndex::with_gap(0, 24.0, 2.0);
        via_empty.replace_range_fresh(0..0, extents.iter().copied());

        let mut via_replace = RowExtentIndex::with_gap(17, 24.0, 2.0);
        via_replace.invalidate_generation();
        via_replace.replace_range_fresh(0..17, extents.iter().copied());

        let oracle = Oracle {
            default_extent: 24.0,
            gap: 2.0,
            rows: extents,
        };
        let ctx = format!("n={n}");
        assert_matches_oracle(&via_builder, &oracle, &ctx);
        assert_matches_oracle(&via_empty, &oracle, &ctx);
        assert_matches_oracle(&via_replace, &oracle, &ctx);
        assert_eq!(via_builder.run_count(), n, "{ctx}: builder run_count");
        assert_eq!(via_empty.run_count(), n, "{ctx}: empty run_count");
        assert_eq!(via_replace.run_count(), n, "{ctx}: replace run_count");
        assert_eq!(
            via_empty.tree_height(),
            via_builder.tree_height(),
            "{ctx}: height"
        );
        assert_eq!(
            via_replace.tree_height(),
            via_builder.tree_height(),
            "{ctx}: height"
        );
        assert_eq!(via_replace.generation(), 1, "{ctx}: generation");
        assert!(
            !via_replace.has_stale(),
            "{ctx}: fresh after whole-list replace"
        );
        assert_eq!(via_builder.heap_bytes() == 0, n <= 1, "{ctx}: builder heap");
        assert_eq!(via_empty.heap_bytes() == 0, n <= 1, "{ctx}: empty heap");
        assert_eq!(via_replace.heap_bytes() == 0, n <= 1, "{ctx}: replace heap");
    }

    let mut reused = ExtentBuilder::new();
    reused.push(Some(42.0));
    reused.clear();
    for _ in 0..8 {
        reused.push(None);
    }
    let uniform = reused.finish(24.0, 2.0);
    assert_eq!(uniform.len(), 8);
    assert_eq!(uniform.run_count(), 1);
    assert_eq!(uniform.heap_bytes(), 0);
    uniform.assert_invariants();

    // Multi-level tree (height >= 2) edge extends, coalescing, mid splices, and append_stale.
    let initial: Vec<Option<f64>> = (0..3_000)
        .map(|i| Some(10.0 + ((i * 7) % 113) as f64))
        .collect();
    let mut deep = RowExtentIndex::from_extents(20.0, 4.0, initial.iter().copied());
    let mut oracle = Oracle {
        default_extent: 20.0,
        gap: 4.0,
        rows: initial,
    };
    assert!(deep.tree_height() >= 2);

    deep.prepend_default(50);
    oracle.rows.splice(0..0, std::iter::repeat_n(None, 50));
    let runs_after_pre = deep.run_count();
    deep.prepend_default(25);
    oracle.rows.splice(0..0, std::iter::repeat_n(None, 25));
    assert_eq!(deep.run_count(), runs_after_pre);

    deep.append_default(40);
    oracle.rows.extend(std::iter::repeat_n(None, 40));
    let runs_after_app = deep.run_count();
    deep.append_default(15);
    oracle.rows.extend(std::iter::repeat_n(None, 15));
    assert_eq!(deep.run_count(), runs_after_app);

    deep.splice_default(1_500..1_550, 30);
    oracle
        .rows
        .splice(1_500..1_550, std::iter::repeat_n(None, 30));
    deep.splice_default(500..600, 0);
    oracle.rows.splice(500..600, std::iter::empty());
    assert_eq!(deep.len(), 3_010);

    deep.invalidate_generation();
    let runs_before_stale = deep.run_count();
    deep.append_stale(20);
    oracle.rows.extend(std::iter::repeat_n(None, 20));
    assert_eq!(deep.run_count(), runs_before_stale);

    deep.append_default(10);
    oracle.rows.extend(std::iter::repeat_n(None, 10));
    let runs_after_fresh = deep.run_count();
    assert_eq!(runs_after_fresh, runs_before_stale + 1);
    deep.append_default(5);
    oracle.rows.extend(std::iter::repeat_n(None, 5));
    assert_eq!(deep.run_count(), runs_after_fresh);

    deep.append_stale(12);
    oracle.rows.extend(std::iter::repeat_n(None, 12));
    assert_eq!(deep.run_count(), runs_after_fresh + 1);

    deep.assert_invariants();
    assert_eq!(deep.len(), 3_057);
    assert_eq!(deep.len(), oracle.rows.len());
    assert_eq!(deep.default_count(), oracle.default_count());
    assert_eq!(deep.total_extent(), oracle.total_extent());
    for probe in [
        0, 74, 75, 500, 1_400, 2_954, 2_955, 3_029, 3_030, 3_044, 3_045, 3_056,
    ] {
        assert_eq!(
            deep.offset_of(probe),
            oracle.offset_of(probe),
            "offset({probe})"
        );
        assert_eq!(
            deep.extent_of(probe),
            Some(oracle.resolved(probe)),
            "extent({probe})"
        );
    }
    assert!(deep.is_row_stale(3_029));
    assert!(!deep.is_row_stale(3_030));
    assert!(!deep.is_row_stale(3_044));
    assert!(deep.is_row_stale(3_045));
    assert!(deep.is_row_stale(3_056));
    assert_eq!(
        deep.first_stale_with_gen(3_030..3_057),
        Some((3_045..3_057, 0))
    );
}
