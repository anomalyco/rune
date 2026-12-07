use super::*;

#[test]
fn known_heights_drive_prefix_extent_visible_range_and_row_at_without_measuring() {
    let mut v = VirtualList { viewport: 300.0, pad_top: 10.0, pad_bottom: 20.0, ..Default::default() };
    v.set_estimate(50.0);
    v.set_gap(10.0);
    let heights = [80.0_f32, 200.0, 40.0, 150.0, 300.0, 60.0];
    v.set_keys((0..heights.len()).map(|i| format!("p{i}")).collect(), 0, None);

    assert!(v.set_known_heights(false, |i| Some(heights[i])));
    // Prefix sums with gap 10:
    // p0: [0, 80), gap [80, 90)
    // p1: [90, 290), gap [290, 300)
    // p2: [300, 340), gap [340, 350)
    // p3: [350, 500), gap [500, 510)
    // p4: [510, 810), gap [810, 820)
    // p5: [820, 880)
    assert_eq!(v.prefix(0), 0.0);
    assert_eq!(v.prefix(1), 90.0);
    assert_eq!(v.prefix(2), 300.0);
    assert_eq!(v.prefix(3), 350.0);
    assert_eq!(v.prefix(4), 510.0);
    assert_eq!(v.prefix(5), 820.0);
    assert_eq!(v.prefix(6), 880.0);
    assert_eq!(v.max_offset(), 10.0 + 880.0 + 20.0 - 300.0);
    for (i, &h) in heights.iter().enumerate() {
        assert_eq!(v.item_extent(i), h);
        assert_eq!(v.height(&format!("p{i}")), h);
    }
    assert_eq!(v.row_at(10.0), Some(0));
    assert_eq!(v.row_at(10.0 + 95.0), Some(1));
    assert_eq!(v.row_at(10.0 + 360.0), Some(3));
    assert_eq!(v.row_at(10.0 + 825.0), Some(5));
    // Viewport [0, 300) includes pad_top 10 + p0 [10, 90) + p1 [100, 300) -> rows 0..2.
    assert_eq!(v.visible_range(0.0, false), 0..2);
    // Viewport [350, 650) covers p2 [310, 350) (ends at 350 -> not visible), p3 [360, 510), p4 [520, 820) -> 3..5.
    assert_eq!(v.visible_range(350.0, false), 3..5);
}

#[test]
fn mixed_known_and_unknown_heights_respect_estimate_and_sanitization() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(50.0);
    v.set_keys((0..7).map(|i| format!("r{i}")).collect(), 0, None);

    let spec = [
        Some(120.0),
        None,
        Some(0.0),
        Some(-15.0),
        Some(f32::NAN),
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
    ];
    assert!(v.set_known_heights(false, |i| spec[i]));
    assert_eq!(v.item_extent(0), 120.0, "known height");
    assert_eq!(v.item_extent(1), 50.0, "None falls back to estimate");
    assert_eq!(v.item_extent(2), 0.0, "0.0 is valid");
    assert_eq!(v.item_extent(3), 0.0, "negative finite clamps to 0.0");
    assert_eq!(v.item_extent(4), 50.0, "NaN falls back to estimate");
    assert_eq!(v.item_extent(5), 50.0, "+inf falls back to estimate");
    assert_eq!(v.item_extent(6), 50.0, "-inf falls back to estimate");

    // Measure unknown row 1 at 65.0; then change uniform estimate to 80.0.
    v.set_height("r1", 65.0);
    v.set_estimate(80.0);
    assert_eq!(v.item_extent(0), 120.0, "known row keeps its known height on estimate change");
    assert_eq!(v.item_extent(1), 65.0, "measured row keeps its measured height on estimate change");
    assert_eq!(v.item_extent(2), 0.0, "known zero row keeps 0.0 on estimate change");
    assert_eq!(v.item_extent(3), 0.0, "clamped known row keeps 0.0 on estimate change");
    assert_eq!(v.item_extent(4), 80.0, "unknown unmeasured row updates with estimate");
    assert_eq!(v.item_extent(5), 80.0);
    assert_eq!(v.item_extent(6), 80.0);

    // Whole-row rounding matches estimate rounding.
    assert!(v.set_known_heights(true, |i| if i == 0 { Some(120.6) } else { spec[i] }));
    assert_eq!(v.item_extent(0), 121.0);
}

#[test]
fn unchanged_known_keeps_measured_and_changed_known_invalidates_stale_measured() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(50.0);
    v.set_keys((0..5).map(|i| format!("p{i}")).collect(), 0, None);

    assert!(v.set_known_heights(false, |i| Some((i + 1) as f32 * 100.0)));
    // Row 0 measures slightly taller (108.0) than its known 100.0; row 2 measures exact 300.0.
    v.set_height("p0", 108.0);
    v.set_height("p2", 300.0);

    // Re-applying identical known heights is a no-op and preserves measured heights.
    assert!(!v.set_known_heights(false, |i| Some((i + 1) as f32 * 100.0)));
    assert_eq!(v.item_extent(0), 108.0, "unchanged known preserves measured height");
    assert_eq!(v.item_extent(2), 300.0);

    // Zoom 2x changes every known height and invalidates stale measurements (including offscreen p0).
    assert!(v.set_known_heights(false, |i| Some((i + 1) as f32 * 200.0)));
    assert_eq!(v.item_extent(0), 200.0, "changed known invalidates stale measurement");
    assert_eq!(v.item_extent(1), 400.0);
    assert_eq!(v.item_extent(2), 600.0);
    assert_eq!(v.prefix(5), 200.0 + 400.0 + 600.0 + 800.0 + 1000.0);

    // Removing known heights keeps newly measured rows and reverts unmeasured rows to estimate.
    v.set_height("p2", 605.0);
    assert!(v.clear_known_heights());
    assert!(!v.clear_known_heights(), "second clear is a no-op");
    assert_eq!(v.item_extent(0), 50.0, "unmeasured row reverts to estimate");
    assert_eq!(v.item_extent(2), 605.0, "measured row keeps its measured height");
}

#[test]
fn rekey_prepend_and_append_preserve_known_and_measured_heights_and_anchor() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(50.0);
    v.set_gap(10.0);
    v.set_keys(vec!["a".into(), "b".into(), "c".into()], 0, None);
    v.set_known_heights(false, |i| Some([100.0, 200.0, 150.0][i]));
    v.set_height("b", 210.0); // "b" measured 10pt taller than known 200.0

    // Prepend "x" (known 300.0) and "y" (known 40.0) while viewing "b" (old top = 110.0).
    let anchor = v.set_keys(
        vec!["x".into(), "y".into(), "a".into(), "b".into(), "c".into()],
        1,
        Some(110.0),
    );
    assert_eq!(anchor, Some(("b".into(), 110.0)));
    assert!(v.set_known_heights(false, |i| Some([300.0, 40.0, 100.0, 200.0, 150.0][i])));
    v.anchor = anchor;
    // "b" kept its measured 210.0 because its known stayed 200.0; "x" + gap + "y" + gap = 360.0 above.
    assert_eq!(v.item_extent(3), 210.0);
    assert_eq!(v.anchor_delta(), 300.0 + 10.0 + 40.0 + 10.0);

    // Append "d" (known 90.0) via fast append_keys path.
    let app = v.append_keys(vec!["d".into()], 2, Some(470.0));
    assert!(app.is_some());
    assert!(v.set_known_heights(false, |i| Some([300.0, 40.0, 100.0, 200.0, 150.0, 90.0][i])));
    assert_eq!(v.item_extent(3), 210.0, "measured row preserved across append");
    assert_eq!(v.item_extent(5), 90.0, "appended row gets known height");
    assert_eq!(v.prefix(6), 300.0 + 40.0 + 100.0 + 210.0 + 150.0 + 90.0 + 5.0 * 10.0);
}

#[test]
fn grid_known_heights_take_row_max_and_recompute_on_reflow() {
    let mut v = VirtualList { viewport: 300.0, grid_cols: 2, ..Default::default() };
    v.set_estimate(50.0);
    v.set_keys((0..5).map(|i| format!("t{i}")).collect(), 0, None);
    let tile_h = [60.0_f32, 120.0, 80.0, 40.0, 95.0];

    assert!(v.set_known_heights(false, |i| Some(tile_h[i])));
    // 2 cols -> rows: [max(60, 120)=120, max(80, 40)=80, max(95)=95]
    assert_eq!(v.row_count(), 3);
    assert_eq!(v.prefix(1), 120.0);
    assert_eq!(v.prefix(2), 200.0);
    assert_eq!(v.prefix(3), 295.0);

    // Reflow to 3 cols -> rows: [max(60, 120, 80)=120, max(40, 95)=95]
    assert!(v.set_grid_cols(3));
    assert!(v.set_known_heights(false, |i| Some(tile_h[i])));
    assert_eq!(v.row_count(), 2);
    assert_eq!(v.prefix(1), 120.0);
    assert_eq!(v.prefix(2), 215.0);
}

#[test]
fn anchor_at_prefers_measured_then_known_over_unmeasured_estimate() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(50.0);
    v.set_keys((0..4).map(|i| format!("r{i}")).collect(), 0, None);
    v.set_known_heights(false, |i| (i == 1).then_some(70.0));
    // Row 0 is unmeasured estimate; row 1 is known -> anchor_at prefers known row 1.
    v.select(0.0, false, None);
    assert_eq!(v.anchor, Some(("r1".into(), 50.0)));
    // Once row 2 is measured, anchor_at prefers measured row 2 over unmeasured known row 1.
    v.set_height("r2", 55.0);
    v.select(0.0, false, None);
    assert_eq!(v.anchor, Some(("r2".into(), 120.0)));
}

#[test]
fn large_list_50k_mixed_known_heights_exact_prefix_and_lookup() {
    let n = 50_000usize;
    let mut v = VirtualList { viewport: 600.0, ..Default::default() };
    v.set_estimate(40.0);
    v.set_gap(4.0);
    v.set_keys((0..n).map(|i| format!("r{i}")).collect(), 0, None);

    let height_of = |i: usize| match i % 4 {
        0 => 20.0_f32,
        1 => 60.0,
        2 => 100.0,
        _ => 40.0,
    };
    assert!(v.set_known_heights(false, |i| Some(height_of(i))));
    // Every group of 4 rows sums to (20+60+100+40) + 4*4 = 236.0.
    // 12,500 groups -> 12,500 * 236 - 4 = 2,949,996.0.
    assert_eq!(v.prefix(n), 12_500.0 * 236.0 - 4.0);
    // Row 40,000 starts at 10,000 * 236 = 2,360,000.0.
    let target_offset = 10_000.0 * 236.0;
    assert_eq!(v.prefix(40_000), target_offset);
    assert_eq!(v.row_at(target_offset + 1.0), Some(40_000));
    assert_eq!(v.visible_range(target_offset, false).start, 40_000);
}

#[test]
fn row_estimates_respect_priority_order_and_never_clear_measured() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(80.0);
    v.set_keys((0..5).map(|i| format!("r{i}")).collect(), 0, None);

    // 1. Cold unmeasured rows use Some(est); None falls back to uniform default (80.0).
    let init = [Some(200.0), None, Some(150.0), Some(300.0), Some(120.0)];
    assert!(v.set_row_estimates(false, |i| init[i]));
    assert!(!v.has_known_heights(), "estimates alone must not mark has_known_heights");
    assert_eq!(v.item_extent(0), 200.0);
    assert_eq!(v.item_extent(1), 80.0);
    assert_eq!(v.item_extent(2), 150.0);
    assert_eq!(v.item_extent(3), 300.0);
    assert_eq!(v.item_extent(4), 120.0);

    // 2. Authoritative known heights override estimates on unmeasured rows.
    assert!(v.set_known_heights(false, |i| (i == 2).then_some(260.0)));
    assert_eq!(v.item_extent(2), 260.0, "known wins over estimate when unmeasured");
    assert_eq!(v.item_extent(0), 200.0, "other estimated rows unchanged");

    // Evicting known on an UNMEASURED row reverts cleanly to its stored estimate (150.0), not 80.0.
    assert!(v.set_known_heights(false, |_| None));
    assert_eq!(v.item_extent(2), 150.0, "unmeasured row drops from known to estimate");

    // 3. Measure rows 0 (had est 200) and 1 (had None).
    v.set_height("r0", 340.0);
    v.set_height("r1", 190.0);

    // None -> Some(est) and Some(est1) -> Some(est2) NEVER clear measured[r] or change row_heights[r],
    // and skip invoking the callback for already-measured rows.
    let mut called = Vec::new();
    let changed = v.set_row_estimates(false, |i| {
        called.push(i);
        match i {
            0 => Some(110.0), // Some(200) -> Some(110) on measured row
            1 => Some(130.0), // None -> Some(130) on measured row
            2 => Some(150.0), // unchanged
            3 => Some(300.0), // unchanged
            _ => Some(120.0), // unchanged
        }
    });
    assert!(!changed, "changing estimates on measured rows only reports no height change");
    assert!(!called.contains(&0) && !called.contains(&1), "measured rows skip estimate callback");
    assert_eq!(v.measured_height(0), Some(340.0));
    assert_eq!(v.measured_height(1), Some(190.0));
    assert_eq!(v.item_extent(0), 340.0);
    assert_eq!(v.item_extent(1), 190.0);

    // Some(est) -> None and clear_row_estimates NEVER clear measured[r].
    assert!(v.set_row_estimates(false, |_| None));
    assert_eq!(v.measured_height(0), Some(340.0));
    assert_eq!(v.measured_height(1), Some(190.0));
    assert_eq!(v.item_extent(0), 340.0);
    assert_eq!(v.item_extent(1), 190.0);
    assert_eq!(v.item_extent(2), 80.0, "unmeasured row reverts to uniform estimate");
    assert!(!v.clear_row_estimates(), "all-None scan already released estimates storage");
}

#[test]
fn row_estimates_preserve_measured_when_known_evicts() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(80.0);
    v.set_keys(vec!["a".into(), "b".into(), "c".into()], 0, None);

    assert!(v.set_known_heights(false, |i| (i == 0).then_some(350.0)));
    assert!(v.set_row_estimates(false, |i| Some([120.0, 220.0, 140.0][i])));
    assert_eq!(v.item_extent(0), 350.0, "known wins over estimate");
    assert_eq!(v.item_extent(1), 220.0);

    // Row 0 gets laid out and measured at exact 352.0.
    v.set_height("a", 352.0);
    // LRU cache evicts row 0 (Some(350) -> None) while estimates still returns Some(120).
    assert!(v.set_known_heights(false, |_| None));
    assert!(!v.set_row_estimates(false, |i| Some([120.0, 220.0, 140.0][i])));
    assert_eq!(v.measured_height(0), Some(352.0), "measured height preserved on known eviction");
    assert_eq!(v.item_extent(0), 352.0);
    assert_eq!(v.item_extent(1), 220.0);

    // Clear all known heights also preserves measured row 0 and falls unmeasured row 2 back to estimate.
    assert!(v.set_known_heights(false, |i| (i == 2).then_some(500.0)));
    assert_eq!(v.item_extent(2), 500.0);
    assert!(v.clear_known_heights());
    assert_eq!(v.item_extent(0), 352.0);
    assert_eq!(v.item_extent(2), 140.0);
}

#[test]
fn row_estimates_sanitize_non_finite_and_non_positive_values() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(80.0);
    v.set_keys((0..12).map(|i| format!("r{i}")).collect(), 0, None);

    let spec = [
        Some(180.0),
        Some(0.0),
        Some(-0.0),
        Some(-5.0),
        Some(f32::NAN),
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
        Some(0.2),
        Some(1_000_000.0),
        Some(1_000_001.0),
        Some(1e9),
        Some(f32::MAX),
    ];
    assert!(v.set_row_estimates(false, |i| spec[i]));
    assert_eq!(v.item_extent(0), 180.0);
    assert_eq!(v.item_extent(1), 80.0, "0.0 falls back to uniform default");
    assert_eq!(v.item_extent(2), 80.0, "-0.0 falls back to uniform default");
    assert_eq!(v.item_extent(3), 80.0, "negative falls back to uniform default");
    assert_eq!(v.item_extent(4), 80.0, "NaN falls back to uniform default");
    assert_eq!(v.item_extent(5), 80.0, "+inf falls back to uniform default");
    assert_eq!(v.item_extent(6), 80.0, "-inf falls back to uniform default");
    assert_eq!(v.item_extent(7), 0.2, "small positive finite kept when not whole_rows");
    assert_eq!(v.item_extent(8), 1_000_000.0, "MAX_ROW_ESTIMATE boundary is accepted");
    assert_eq!(v.item_extent(9), 80.0, "above MAX_ROW_ESTIMATE falls back to uniform default");
    assert_eq!(v.item_extent(10), 80.0, "1e9 falls back to uniform default");
    assert_eq!(v.item_extent(11), 80.0, "f32::MAX falls back to uniform default");
    assert!(v.prefix(12).is_finite(), "prefix sums remain finite after extreme estimates");

    // Uniform estimate change only moves rows with neither measured, known, nor valid estimate.
    v.set_estimate(96.0);
    assert_eq!(v.item_extent(0), 180.0);
    assert_eq!(v.item_extent(1), 96.0);
    assert_eq!(v.item_extent(4), 96.0);
    assert_eq!(v.item_extent(7), 0.2);

    // Whole-row rounding rounds positive estimates and floors tiny values at 1.0 (never 0.0).
    assert!(v.set_row_estimates(true, |i| match i {
        0 => Some(120.6),
        7 => Some(0.2),
        _ => spec[i],
    }));
    assert_eq!(v.item_extent(0), 121.0);
    assert_eq!(v.item_extent(7), 1.0);
    assert_eq!(v.item_extent(1), 96.0);
}

#[test]
fn row_estimates_rekey_prepend_insert_remove_and_grid_preserve_alignment() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(80.0);
    v.set_gap(10.0);
    v.set_keys(vec!["a".into(), "b".into(), "c".into()], 0, None);
    v.set_row_estimates(false, |i| Some([140.0, 200.0, 160.0][i]));
    v.set_height("b", 240.0); // "b" measured; "a" and "c" stay estimated.

    // Prepend "x" (300) and "y" (100) while anchored to "b" (old top = 140 + 10 = 150).
    let anchor = v.set_keys(
        vec!["x".into(), "y".into(), "a".into(), "b".into(), "c".into()],
        1,
        Some(150.0),
    );
    assert_eq!(anchor, Some(("b".into(), 150.0)));
    // Even before re-running set_row_estimates, surviving rows carry aligned estimates & measured.
    assert_eq!(v.item_extent(2), 140.0, "a carried its estimate");
    assert_eq!(v.item_extent(3), 240.0, "b carried its measured height");
    assert_eq!(v.item_extent(4), 160.0, "c carried its estimate");

    // Supply estimates for new prepended rows + different estimate for measured "b".
    assert!(v.set_row_estimates(false, |i| Some([300.0, 100.0, 140.0, 99.0, 160.0][i])));
    v.anchor = anchor;
    assert_eq!(v.measured_height(3), Some(240.0), "b kept measured 240 despite new estimate 99");
    assert_eq!(v.anchor_delta(), 300.0 + 10.0 + 100.0 + 10.0);

    // Insert "mid" between "a" and "b", remove "a".
    v.set_keys(
        vec!["x".into(), "y".into(), "mid".into(), "b".into(), "c".into()],
        2,
        None,
    );
    assert_eq!(v.item_extent(0), 300.0);
    assert_eq!(v.item_extent(1), 100.0);
    assert_eq!(v.item_extent(2), 80.0, "newly inserted row starts at uniform default");
    assert_eq!(v.measured_height(3), Some(240.0));
    assert_eq!(v.item_extent(4), 160.0);

    // Append "d" via fast append_keys path.
    assert!(v.append_keys(vec!["d".into()], 3, None).is_some());
    assert_eq!(v.item_extent(5), 80.0);
    assert_eq!(v.item_extent(4), 160.0);
    assert_eq!(v.measured_height(3), Some(240.0));

    // Anchor selection still prefers measured then known over per-row estimate.
    let mut va = VirtualList { viewport: 300.0, ..Default::default() };
    va.set_estimate(50.0);
    va.set_keys(vec!["e0".into(), "k1".into(), "m2".into()], 0, None);
    va.set_row_estimates(false, |i| (i == 0).then_some(90.0));
    va.set_known_heights(false, |i| (i == 1).then_some(70.0));
    va.select(0.0, false, None);
    assert_eq!(va.anchor, Some(("k1".into(), 90.0)), "known beats unmeasured estimate for anchor");
    va.set_height("m2", 60.0);
    va.select(0.0, false, None);
    assert_eq!(va.anchor, Some(("m2".into(), 160.0)), "measured beats known for anchor");

    // Grid takes row max of positive finite estimates and clears cleanly on reflow.
    let mut vg = VirtualList { viewport: 300.0, grid_cols: 2, ..Default::default() };
    vg.set_estimate(50.0);
    vg.set_keys((0..4).map(|i| format!("t{i}")).collect(), 0, None);
    let tile_est = [Some(60.0), Some(140.0), Some(-10.0), Some(90.0)];
    assert!(vg.set_row_estimates(false, |i| tile_est[i]));
    assert_eq!(vg.prefix(1), 140.0);
    assert_eq!(vg.prefix(2), 230.0);
    assert!(vg.set_grid_cols(4));
    assert_eq!(vg.prefix(1), 50.0, "grid reflow resets estimates to uniform default until resync");

    // Appending a tile into a partially filled last grid row invalidates only that row's measurement.
    let mut vp = VirtualList { viewport: 300.0, grid_cols: 3, ..Default::default() };
    vp.set_estimate(50.0);
    vp.set_keys((0..4).map(|i| format!("g{i}")).collect(), 0, None);
    vp.set_row_estimates(false, |i| Some([70.0, 80.0, 60.0, 95.0][i]));
    vp.set_row_height(0, 110.0); // complete row (3 tiles)
    vp.set_row_height(1, 105.0); // partial row (1 tile)
    let _ = vp.prefix(2); // warm prefix sums
    assert!(vp.append_keys(vec!["g4".into()], 1, None).is_some());
    assert_eq!(vp.measured_height(0), Some(110.0), "earlier complete grid row stays measured");
    assert_eq!(vp.measured_height(1), None, "partial last grid row measurement invalidated");
    assert_eq!(vp.prefix(1), 110.0);
    assert_eq!(vp.prefix(2), 110.0 + 95.0, "partial last grid row reverts to fallback_height");
    assert!(!vp.has_heights_stamp());
}
