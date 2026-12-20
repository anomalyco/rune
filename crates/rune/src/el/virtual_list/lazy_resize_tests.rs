//! Exhaustive tests for viewport-first lazy resize invalidation and bounded incremental offscreen
//! reconciliation (`U3`):
//! - 50,000-row continuous mixed-width resize: `O(viewport + overscan)` rows visited per tick
//!   (`< 200` vs `50,000`), zero anchor drift, fresh pinned headers, and bottom-pinned tail mode.
//! - Stationary-width fling: zero spurious invalidation when clean, bounded work and zero idle
//!   wakes when pending.
//! - Restore-to-anchor then fling and large-list `invalidate_measured` / cross-width mismatch.
//! - Exact `scroll_into_view` / `scroll_key_to` / prefix resolution, prepend, row-key/selection
//!   preservation, held landing width, tiny lists (`0`, `1`, `3` rows), and grid/RTL fallbacks
//!   verified bit-for-bit against an eager full-rebuild oracle.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use super::reconcile::{LAZY_RECONCILE_THRESHOLD, OFFSCREEN_RECONCILE_BUDGET, StaleApprox};
use super::*;
use crate::el::virtual_rows::RowHeights;
use crate::states::StatesRef;
use crate::{Cx, Direction, El, Env, GrowthSpec, Runtime, ScrollSpec, Tracked, col, el};

fn make_key(width: f32, version: Option<u64>) -> KnownHeightsKey {
    let wb = norm_f32_bits(width);
    KnownHeightsKey {
        version,
        whole_rows: false,
        scale_bits: norm_f32_bits(1.0),
        zoom_bits: norm_f32_bits(1.0),
        text_scale_bits: norm_f32_bits(1.0),
        languages_gen: 0,
        icon_swap: 0,
        text_epoch: 0,
        bound_bits: (wb, wb, wb),
        committed_cross_bits: Some(wb),
    }
}

/// Width-dependent mixed row height function simulating wrapped variable-height transcript rows.
fn mixed_width_height(width: f32, row: usize) -> f32 {
    let lines = 1 + (row % 7);
    let wrap_factor = (800.0 / width.max(200.0)).clamp(0.5, 4.0);
    ((20.0 + (lines as f32) * 14.0) * wrap_factor).round()
}

fn build_large_list(n: usize, viewport: f32, overscan: (f32, f32)) -> VirtualList {
    let mut v = VirtualList {
        viewport,
        indexed: true,
        ..Default::default()
    };
    v.set_estimate(48.0);
    v.set_gap(4.0);
    v.set_overscan(Some(overscan));
    v.set_keys((0..n).map(|i| format!("r{i}")).collect(), 1, None);
    v
}

#[test]
fn extent_index_generation_invariants_and_wraparound() {
    let mut idx = RowExtentIndex::with_gap(50_000, 40.0, 4.0);
    assert_eq!(idx.generation(), 0);
    assert!(!idx.has_stale());
    assert_eq!(idx.heap_bytes(), 0);

    // Populate a mixed-height tree at gen 0.
    for i in (0..50_000).step_by(50) {
        idx.set_extent(i, 64.0 + (i % 5) as f64 * 8.0);
    }
    idx.assert_invariants();
    assert!(!idx.has_stale());
    assert_eq!(idx.first_stale_in(0..50_000), None);

    // O(1) generation invalidation marks all rows stale without altering extents.
    let total_before = idx.total_extent();
    let gen1 = idx.invalidate_generation();
    assert_eq!(gen1, 1);
    assert!(idx.has_stale());
    assert_eq!(idx.total_extent(), total_before);
    assert_eq!(idx.first_stale_in(0..50_000), Some(0..1));
    assert_eq!(idx.last_stale_in(0..50_000), Some(49_951..50_000));
    idx.assert_invariants();

    // Reconcile only a mid-list window [25_000..25_120).
    let fresh: Vec<Option<f64>> = (25_000..25_120)
        .map(|i| Some(50.0 + (i % 3) as f64 * 10.0))
        .collect();
    idx.replace_range_fresh(25_000..25_120, fresh);
    idx.assert_invariants();
    assert!(!idx.has_stale_in(25_000..25_120));
    assert!(idx.is_row_stale(24_999));
    assert!(!idx.is_row_stale(25_000));
    assert!(!idx.is_row_stale(25_119));
    assert!(idx.is_row_stale(25_120));
    assert_eq!(idx.first_stale_in(25_000..25_120), None);
    assert_eq!(idx.last_stale_in(0..25_120).map(|r| r.end), Some(25_000));
    assert_eq!(
        idx.first_stale_in(25_000..50_000).map(|r| r.start),
        Some(25_120)
    );

    // Reconcile the entire index to uniform fresh extents: collapses back to zero heap bytes!
    idx.replace_range_fresh(0..50_000, std::iter::repeat_n(None, 50_000));
    idx.assert_invariants();
    assert!(!idx.has_stale());
    assert_eq!(idx.run_count(), 1);
    assert_eq!(idx.heap_bytes(), 0);

    // Exercise u32::MAX wraparound normalization on a multi-leaf tree.
    let mut wrap = RowExtentIndex::with_gap(10_000, 30.0, 0.0);
    for i in (0..10_000).step_by(3) {
        wrap.set_extent(i, 45.0);
    }
    for _ in 0..3 {
        wrap.invalidate_generation();
        wrap.set_extent(100, 60.0);
    }
    wrap.assert_invariants();
}

#[test]
fn fifty_thousand_row_continuous_mixed_width_resize_is_viewport_bounded_with_zero_anchor_drift() {
    const N: usize = 50_000;
    const VIEWPORT_H: f32 = 600.0;
    let width_cell = Rc::new(Cell::new(800.0f32));
    let calls = Rc::new(Cell::new(0usize));

    let w_cb = width_cell.clone();
    let c_cb = calls.clone();
    let heights = RowHeights::new(move |_: &(), i: usize| {
        c_cb.set(c_cb.get() + 1);
        Some(mixed_width_height(w_cb.get(), i))
    });
    let unit = ();
    let state = StatesRef::one(&unit);

    // Initial load at 800pt (forced eager populate to exercise Clean -> Pending resize).
    let mut v = build_large_list(N, VIEWPORT_H, (0.5, 0.25));
    let sticky: Rc<[(usize, u8)]> = Rc::from((0..N).step_by(500).map(|i| (i, 0)).collect::<Vec<_>>());
    v.set_sticky_headers(Some(sticky));
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(800.0, Some(1)),
        None,
        make_key(800.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: true,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert_eq!(
        calls.get(),
        N,
        "forced eager initial load populates all 50,000 rows once"
    );
    assert!(!v.has_stale_extents());

    // Position reader deep in the middle of the 50k transcript (row 25,123, 17.5pt into row).
    let target_row = 25_123usize;
    let mut offset = v.prefix(target_row) + 17.5;
    v.select(offset, false, None);
    let initial_anchor_key = format!("r{target_row}");
    let initial_rel = v.prefix(target_row) - offset;
    assert!((initial_rel + 17.5).abs() < 1e-6);

    // Continuous 20-tick mixed-width resize (narrowing then widening).
    let widths = [
        780.0, 760.0, 740.0, 720.0, 700.0, 660.0, 620.0, 580.0, 540.0, 500.0, 460.0, 420.0, 450.0,
        510.0, 570.0, 630.0, 690.0, 750.0, 810.0, 860.0,
    ];
    let mut max_visited = 0usize;
    for &w in &widths {
        width_cell.set(w);
        calls.set(0);
        let pre_anchor = v.first_visible(offset, |_| true).expect("visible anchor");
        assert_eq!(
            pre_anchor.0, initial_anchor_key,
            "anchor key stayed stable before width {w}"
        );
        let anchor_key = pre_anchor.0.clone();
        v.anchor = Some(pre_anchor);

        let _ = v.sync_extents_checked(
            Some(&heights),
            make_key(w, Some(1)),
            None,
            make_key(w, None),
            state,
            SyncContext {
                offset,
                pinned: false,
                anchor_key: Some(anchor_key.as_str()),
                same_keys: true,
                appended_from: None,
                prepended: 0,
                allow_unchanged_skip: false,
                force_eager: false,
                allow_offscreen_step: true,
                exact_need: ExactNeed::None,
            },
        );
        let visited = calls.get();
        max_visited = max_visited.max(visited);
        assert!(
            visited < 200,
            "50k resize tick at width={w} visited {visited} rows (must be O(viewport+overscan) < 200, not 50,000!)"
        );
        assert!(
            v.has_stale_extents(),
            "offscreen rows remain stale old-gen blocks during drag"
        );
        assert_eq!(v.stale_approx(), Some(StaleApprox::PriorExtent));
        assert_eq!(
            v.last_reconcile_stats().offscreen_visited,
            0,
            "no extra offscreen work during resize tick"
        );

        // Compensate scroll offset with anchor_delta, just as Measurement::window does.
        let delta = v.anchor_delta();
        offset = (offset + delta).max(0.0);
        v.select(offset, false, None);

        // Zero anchor drift!
        let rel = v.prefix(target_row) - offset;
        assert!(
            (rel - initial_rel).abs() < 1e-6,
            "zero anchor drift at width={w}: got rel={rel}, expected {initial_rel}"
        );
        // Mounted range + pinned header must be 100% fresh at the new width!
        assert!(!v.extent_index().has_stale_in(v.range.clone()));
        for r in v.range.clone() {
            assert_eq!(v.height(&format!("r{r}")), mixed_width_height(w, r));
        }
        let pinned_h = *v.pinned_headers.as_slice().first().expect("active sticky header at row 25,000");
        assert!(!v.extent_index().is_row_stale(pinned_h));
        assert_eq!(
            v.height(&format!("r{pinned_h}")),
            mixed_width_height(w, pinned_h)
        );
        v.extent_index().assert_invariants();
    }
    eprintln!("U3 50k-row continuous 20-tick resize: peak_visited={max_visited} / {N} rows");
    assert!(
        max_visited < 200,
        "peak visited across 20 resize ticks was {max_visited}"
    );

    // Bottom-pinned (chat transcript tail) 50,000-row resize must also visit < 200 rows.
    calls.set(0);
    width_cell.set(520.0);
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(520.0, Some(1)),
        None,
        make_key(520.0, None),
        state,
        SyncContext {
            offset: v.max_offset(),
            pinned: true,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: true,
            exact_need: ExactNeed::None,
        },
    );
    let tail_visited = calls.get();
    assert!(
        tail_visited < 200,
        "bottom-pinned 50k resize visited {tail_visited} rows"
    );
    v.select(v.max_offset(), true, None);
    assert_eq!(v.range.end, N);
    assert!(!v.extent_index().has_stale_in(v.range.clone()));
}

#[test]
fn stationary_width_fling_zero_spurious_invalidation_and_bounded_pending_work() {
    const N: usize = 50_000;
    let width_cell = Rc::new(Cell::new(800.0f32));
    let est_calls = Rc::new(Cell::new(0usize));

    let w_cb = width_cell.clone();
    let e_cb = est_calls.clone();
    let estimates = RowHeights::new(move |_: &(), i: usize| {
        e_cb.set(e_cb.get() + 1);
        Some(mixed_width_height(w_cb.get(), i))
    });
    let unit = ();
    let state = StatesRef::one(&unit);

    let mut v = build_large_list(N, 600.0, (0.5, 0.25));
    let _ = v.sync_extents_checked(
        None,
        make_key(800.0, None),
        Some(&estimates),
        make_key(800.0, Some(1)),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: true,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert!(!v.has_stale_extents());

    // Part A: Stationary-width fling while Clean -> ZERO callback calls across 25 fling steps!
    est_calls.set(0);
    let mut off = 0.0_f64;
    for step in 0..25 {
        off = (off + 45_000.0).min(v.max_offset());
        let (kc, ec) = v.sync_extents_checked(
            None,
            make_key(800.0, None),
            Some(&estimates),
            make_key(800.0, Some(1)),
            state,
            SyncContext {
                offset: off,
                pinned: false,
                anchor_key: None,
                same_keys: true,
                appended_from: None,
                prepended: 0,
                allow_unchanged_skip: true,
                force_eager: false,
                allow_offscreen_step: true,
                exact_need: ExactNeed::None,
            },
        );
        assert!(
            !kc && !ec,
            "clean stationary fling step {step} must report unchanged"
        );
        v.select(off, false, None);
    }
    assert_eq!(
        est_calls.get(),
        0,
        "stationary-width fling while Clean must visit 0 rows"
    );

    // Part B: Resize width 800 -> 500, then fling at stationary 500pt while Pending.
    width_cell.set(500.0);
    est_calls.set(0);
    let _ = v.sync_extents_checked(
        None,
        make_key(500.0, None),
        Some(&estimates),
        make_key(500.0, Some(1)),
        state,
        SyncContext {
            offset: off,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: true,
            exact_need: ExactNeed::None,
        },
    );
    assert!(est_calls.get() < 200);
    let gen_after_resize = v.extent_index().generation();

    for step in 0..10 {
        est_calls.set(0);
        off = (off + 60_000.0).min(v.max_offset());
        let _ = v.sync_extents_checked(
            None,
            make_key(500.0, None),
            Some(&estimates),
            make_key(500.0, Some(1)),
            state,
            SyncContext {
                offset: off,
                pinned: false,
                anchor_key: None,
                same_keys: true,
                appended_from: None,
                prepended: 0,
                allow_unchanged_skip: true,
                force_eager: false,
                allow_offscreen_step: true,
                exact_need: ExactNeed::None,
            },
        );
        assert_eq!(
            v.extent_index().generation(),
            gen_after_resize,
            "stationary fling while Pending must not bump generation on step {step}"
        );
        assert!(
            est_calls.get() <= 200 + OFFSCREEN_RECONCILE_BUDGET,
            "pending fling step {step} visited {} rows (unbounded!)",
            est_calls.get()
        );
        assert!(v.last_reconcile_stats().offscreen_visited <= OFFSCREEN_RECONCILE_BUDGET);
        v.select(off, false, None);
        assert!(!v.extent_index().has_stale_in(v.range.clone()));
    }
}

#[test]
fn restore_to_anchor_then_fling_and_large_list_measured_invalidation() {
    const N: usize = 50_000;
    let width_cell = Rc::new(Cell::new(800.0f32));
    let calls = Rc::new(Cell::new(0usize));
    let w_cb = width_cell.clone();
    let c_cb = calls.clone();
    let heights = RowHeights::new(move |_: &(), i: usize| {
        c_cb.set(c_cb.get() + 1);
        Some(mixed_width_height(w_cb.get(), i))
    });
    let unit = ();
    let state = StatesRef::one(&unit);

    let mut v = build_large_list(N, 600.0, (0.5, 0.25));
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(800.0, Some(1)),
        None,
        make_key(800.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );

    // Capture a wide ScrollAnchor at row 18,400 + 23.25pt, resize to 480pt, restore to anchor, then fling.
    let offset0 = v.prefix(18_400) + 23.25;
    v.select(offset0, false, None);
    let saved = v.capture_anchor(offset0).expect("anchor at 18_400");
    assert_eq!(saved.key(), "r18400");
    assert!((saved.local_offset() - 23.25).abs() < 1e-6);

    width_cell.set(480.0);
    calls.set(0);
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(480.0, Some(1)),
        None,
        make_key(480.0, None),
        state,
        SyncContext {
            offset: offset0,
            pinned: false,
            anchor_key: Some(saved.key()),
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: true,
            exact_need: ExactNeed::None,
        },
    );
    assert!(calls.get() < 200);
    let restored_off = v.resolve_anchor(&saved).expect("resolved anchor");
    v.select(restored_off, false, None);
    let after = v
        .capture_anchor(restored_off)
        .expect("anchor after restore");
    assert_eq!(after.key(), saved.key());
    assert!((after.local_offset() - saved.local_offset()).abs() < 1e-6);

    // Bounded offscreen reconciliation ticks keep anchor pinned at identical viewport offset!
    let mut cur_off = restored_off;
    for _ in 0..8 {
        let pre = v.first_visible(cur_off, |_| true);
        let anchor_k = pre.as_ref().map(|(k, _)| k.clone());
        v.anchor = pre;
        let _ = v.sync_extents_checked(
            Some(&heights),
            make_key(480.0, Some(1)),
            None,
            make_key(480.0, None),
            state,
            SyncContext {
                offset: cur_off,
                pinned: false,
                anchor_key: anchor_k.as_deref(),
                same_keys: true,
                appended_from: None,
                prepended: 0,
                allow_unchanged_skip: true,
                force_eager: false,
                allow_offscreen_step: true,
                exact_need: ExactNeed::None,
            },
        );
        cur_off = (cur_off + v.anchor_delta()).max(0.0);
        let check = v.capture_anchor(cur_off).expect("still anchored");
        assert_eq!(check.key(), "r18400");
        assert!((check.local_offset() - 23.25).abs() < 1e-6);
    }

    // Large-list invalidate_measured(false) on 50,000 rows uses lazy ClearOnReconcile (O(1) + O(viewport)).
    let mut vm = build_large_list(N, 500.0, (0.5, 0.25));
    vm.set_height("r10", 120.0);
    vm.set_height("r40000", 180.0);
    vm.select(0.0, false, None);
    vm.invalidate_measured(false);
    assert!(vm.has_stale_extents());
    // Mounted row r10 clears when priority window reconciles; offscreen r40000 clears when resolved.
    let _ = vm.sync_extents_checked(
        None,
        make_key(600.0, None),
        None,
        make_key(600.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert_eq!(vm.measured_height(10), None);
    assert_eq!(vm.height("r10"), 48.0);
    assert!(vm.resolve_prefix_through(40_000, state));
    assert_eq!(vm.measured_height(40_000), None);
    assert_eq!(vm.height("r40000"), 48.0);
}

#[test]
fn exact_scroll_into_view_and_prefix_resolution_match_eager_oracle() {
    const N: usize = 5_000;
    const TARGET: usize = 4_200;

    struct App {
        calls: Rc<Cell<usize>>,
        unrelated: u32,
    }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let w = cx.window_size().0;
        let calls = s.calls.clone();
        col().key("root").w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .gap(4.0)
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            N,
                            48.0,
                            |_: &App, i| Cow::Owned(format!("r{i}")),
                            move |_: &App, i| el().w_full().h(mixed_width_height(w, i)),
                        )
                        .virtual_rows_version(1u64)
                        .virtual_overscan(0.5, 0.25)
                        .virtual_row_heights(move |_: &App, i| {
                            calls.set(calls.get() + 1);
                            mixed_width_height(w, i)
                        })
                        .virtual_row_heights_version(1u64),
                ),
        )
    }

    let calls = Rc::new(Cell::new(0usize));
    let mut rt = Runtime::new(
        App {
            calls: calls.clone(),
            unrelated: 0,
        },
        view,
        (800.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let initial_visits = calls.get();
    assert!(
        initial_visits > 0 && initial_visits < 200,
        "initial mount visited {initial_visits} rows on {N}-row list"
    );
    assert!(rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());

    // Resize 800 -> 460: must visit O(viewport + overscan), NOT 5,000, and produce zero idle wakes!
    calls.set(0);
    rt.set_viewport((460.0, 500.0), 1.0);
    rt.frame(1.0 / 60.0);
    let resize_visits = calls.get();
    assert!(
        resize_visits < 200,
        "Runtime resize visited {resize_visits} rows on {N}-row list"
    );
    assert!(rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());
    // Settle any layout transition and confirm zero idle wakes (frame returns false).
    let mut idle_frames = 0;
    while rt.frame(1.0 / 60.0) {
        idle_frames += 1;
        assert!(
            idle_frames < 8,
            "lazy reconciliation must never cause continuous idle wakes"
        );
    }

    // Build an eager oracle at width 460.0 for bit-for-bit parity comparison.
    let mut oracle = build_large_list(N, 500.0, (0.5, 0.25));
    oracle.set_known_heights(false, |i| Some(mixed_width_height(460.0, i)));

    // Exact scroll_into_view to offscreen row r4200 must resolve 0..=4200 before landing!
    rt.update(|s, tx| {
        s.unrelated += 1;
        tx.instant();
        tx.scroll_key_to(format!("r{TARGET}"), 0.0);
    });
    rt.frame(1.0 / 60.0);

    let v = &rt.commit.virtuals()["root/scroll/rows"];
    assert!(
        v.is_prefix_exact(TARGET + 1),
        "prefix through target must be 100% resolved"
    );
    assert_eq!(
        v.prefix(TARGET),
        oracle.prefix(TARGET),
        "prefix(4200) bit-for-bit equal to eager oracle"
    );
    assert_eq!(
        v.height(&format!("r{TARGET}")),
        oracle.height(&format!("r{TARGET}")),
        "target height matches eager oracle"
    );
    let actual_scroll = rt.scroll_offset_f64("scroll").expect("scroll offset").1;
    assert!(
        (actual_scroll - oracle.prefix(TARGET)).abs() < 1.0,
        "scroll_key_to(r{TARGET}) landed at {actual_scroll}, expected {}",
        oracle.prefix(TARGET)
    );
    assert!(
        v.range.contains(&TARGET),
        "target row r{TARGET} mounted in {:?}",
        v.range
    );
}

#[test]
fn prepend_row_keys_selection_pins_held_landing_width_and_tracked_invalidation() {
    const N: usize = 1_000;
    let width_cell = Rc::new(Cell::new(800.0f32));
    let scale = Tracked::new(1.0f32);
    let w_cb = width_cell.clone();
    let heights = RowHeights::new(move |s: &Tracked<f32>, i: usize| {
        Some(mixed_width_height(w_cb.get(), i) * **s)
    });
    let state = StatesRef::one(&scale);

    let mut v = build_large_list(N, 400.0, (0.5, 0.25));
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(800.0, Some(1)),
        None,
        make_key(800.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    // Pin an offscreen focused row and selection row before resizing.
    v.focused_row = Some("r900".into());
    v.selection.pins = crate::runtime::selectable::virtual_selection::Pins::Pinned {
        rows: vec!["r950".into()],
        texts: Vec::new(),
        providers: Vec::new(),
        source: crate::runtime::selectable::virtual_selection::Source::Stored,
    };
    let off = v.prefix(500) + 12.0;
    v.select(off, false, None);

    // Resize 800 -> 500 with hold-style allow_offscreen_step = false: focused + selection pins must
    // reconcile immediately in the priority pass, with zero speculative offscreen work!
    width_cell.set(500.0);
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(500.0, Some(1)),
        None,
        make_key(500.0, None),
        state,
        SyncContext {
            offset: off,
            pinned: false,
            anchor_key: Some("r500"),
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert_eq!(v.last_reconcile_stats().offscreen_visited, 0);
    assert!(
        !v.extent_index().is_row_stale(900),
        "focused offscreen row reconciled in priority"
    );
    assert!(
        !v.extent_index().is_row_stale(950),
        "selection-pinned row reconciled in priority"
    );
    assert_eq!(v.height("r900"), mixed_width_height(500.0, 900));
    assert_eq!(v.height("r950"), mixed_width_height(500.0, 950));

    // Mutating Tracked value while Pending must bump generation and update priority rows!
    let gen_before = v.extent_index().generation();
    let mut scale_mut = scale;
    *scale_mut = 1.5;
    let state2 = StatesRef::one(&scale_mut);
    let (kc, _) = v.sync_extents_checked(
        Some(&heights),
        make_key(500.0, Some(1)),
        None,
        make_key(500.0, None),
        state2,
        SyncContext {
            offset: off,
            pinned: false,
            anchor_key: Some("r500"),
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: true,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert!(kc);
    assert!(v.extent_index().generation() > gen_before);
    assert_eq!(v.height("r500"), mixed_width_height(500.0, 500) * 1.5);

    // Resolve all and verify prepend offset parity against an eager oracle!
    v.resolve_all_stale(state2);
    assert!(!v.has_stale_extents());

    let mut oracle = build_large_list(N, 400.0, (0.5, 0.25));
    oracle.set_known_heights(false, |i| Some(mixed_width_height(500.0, i) * 1.5));
    assert_eq!(v.extent(), oracle.extent());

    let prep_keys: Vec<String> = (0..25).map(|i| format!("pre{i}")).collect();
    let prep_ext: Vec<Option<f64>> = (0..25).map(|i| Some(32.0 + (i % 4) as f64 * 8.0)).collect();
    let cam = v.prefix(500) + 9.0;
    let a_lazy = v
        .prepend_keys(prep_keys.clone(), Some(&prep_ext), 2, Some(cam))
        .unwrap()
        .unwrap();
    let a_eager = oracle
        .prepend_keys(prep_keys, Some(&prep_ext), 2, Some(cam))
        .unwrap()
        .unwrap();
    assert_eq!(a_lazy, a_eager);
    assert_eq!(v.resolve_anchor(&a_lazy), oracle.resolve_anchor(&a_eager));
    assert_eq!(v.extent(), oracle.extent());
}

#[test]
fn tiny_lists_grid_and_rtl_fallback_match_eager_oracle() {
    let unit = ();
    let state = StatesRef::one(&unit);

    // 1. Tiny lists (0, 1, 3 rows): eager exact parity, zero panics.
    for n in [0usize, 1, 3] {
        let mut lazy = build_large_list(n, 300.0, (0.5, 0.25));
        let mut eager = build_large_list(n, 300.0, (0.5, 0.25));
        let h800 = RowHeights::new(|_: &(), i| Some(mixed_width_height(800.0, i)));
        let h450 = RowHeights::new(|_: &(), i| Some(mixed_width_height(450.0, i)));
        for (w, h) in [(800.0, &h800), (450.0, &h450)] {
            let _ = lazy.sync_extents_checked(
                Some(h),
                make_key(w, Some(1)),
                None,
                make_key(w, None),
                state,
                SyncContext {
                    offset: 0.0,
                    pinned: false,
                    anchor_key: None,
                    same_keys: w != 800.0,
                    appended_from: None,
                    prepended: 0,
                    allow_unchanged_skip: false,
                    force_eager: false,
                    allow_offscreen_step: true,
                    exact_need: ExactNeed::None,
                },
            );
            eager.set_known_heights(false, |i| Some(mixed_width_height(w, i)));
            assert!(
                !lazy.has_stale_extents(),
                "tiny list n={n} must stay eagerly Clean"
            );
            assert_eq!(
                lazy.extent(),
                eager.extent(),
                "tiny list n={n} extent parity"
            );
        }
    }

    // 2. Grid fallback (grid_cols = 4, 2,000 items = 500 rows > LAZY_RECONCILE_THRESHOLD).
    let grid_n = (LAZY_RECONCILE_THRESHOLD + 244) * 4;
    let mut grid = VirtualList {
        viewport: 400.0,
        indexed: true,
        ..Default::default()
    };
    grid.set_estimate(40.0);
    grid.set_grid_cols(4);
    grid.set_keys((0..grid_n).map(|i| format!("g{i}")).collect(), 1, None);
    let mut grid_oracle = VirtualList {
        viewport: 400.0,
        indexed: true,
        ..Default::default()
    };
    grid_oracle.set_estimate(40.0);
    grid_oracle.set_grid_cols(4);
    grid_oracle.set_keys((0..grid_n).map(|i| format!("g{i}")).collect(), 1, None);
    let g_calls = Rc::new(Cell::new(0usize));
    let g_cb = g_calls.clone();
    let gh = RowHeights::new(move |_: &(), i| {
        g_cb.set(g_cb.get() + 1);
        Some(mixed_width_height(500.0, i))
    });
    let _ = grid.sync_extents_checked(
        Some(&gh),
        make_key(800.0, Some(1)),
        None,
        make_key(800.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: true,
            exact_need: ExactNeed::None,
        },
    );
    g_calls.set(0);
    let _ = grid.sync_extents_checked(
        Some(&gh),
        make_key(500.0, Some(1)),
        None,
        make_key(500.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: true,
            exact_need: ExactNeed::None,
        },
    );
    assert_eq!(g_calls.get(), grid_n, "grid list uses eager fallback");
    assert!(!grid.has_stale_extents());
    grid_oracle.set_known_heights(false, |i| Some(mixed_width_height(500.0, i)));
    assert_eq!(grid.extent(), grid_oracle.extent());

    // 3. RTL fallback inside full Runtime (1,000 rows > LAZY_RECONCILE_THRESHOLD with Direction::Rtl).
    let rtl_calls = Rc::new(Cell::new(0usize));
    let rtl_c = rtl_calls.clone();
    let mut rt_rtl = Runtime::new(
        rtl_c,
        |calls: &Rc<Cell<usize>>, cx: &mut Cx<Rc<Cell<usize>>>| {
            let w = cx.window_size().0;
            let c = calls.clone();
            col()
                .key("root")
                .w_full()
                .h_full()
                .dir(Direction::Rtl)
                .child(
                    col()
                        .key("scroll")
                        .w_full()
                        .h_full()
                        .dir(Direction::Rtl)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            col()
                                .key("rows")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    600,
                                    40.0,
                                    |_: &Rc<Cell<usize>>, i| Cow::Owned(format!("r{i}")),
                                    move |_: &Rc<Cell<usize>>, i| {
                                        el().w_full().h(mixed_width_height(w, i))
                                    },
                                )
                                .virtual_rows_version(1u64)
                                .virtual_row_heights(move |_: &Rc<Cell<usize>>, i| {
                                    c.set(c.get() + 1);
                                    mixed_width_height(w, i)
                                })
                                .virtual_row_heights_version(1u64),
                        ),
                )
        },
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    rt_rtl.frame(0.0);
    rtl_calls.set(0);
    rt_rtl.set_viewport((500.0, 400.0), 1.0);
    rt_rtl.frame(1.0 / 60.0);
    assert_eq!(
        rtl_calls.get(),
        600,
        "RTL virtual list falls back cleanly to eager full sync"
    );
    assert!(!rt_rtl.commit.virtuals()["root/scroll/rows"].has_stale_extents());
    let mut rtl_oracle = build_large_list(600, 400.0, (2.0, 1.75));
    rtl_oracle.set_gap(0.0);
    rtl_oracle.set_known_heights(false, |i| Some(mixed_width_height(500.0, i)));
    assert_eq!(
        rt_rtl.commit.virtuals()["root/scroll/rows"].extent(),
        rtl_oracle.extent()
    );
}
