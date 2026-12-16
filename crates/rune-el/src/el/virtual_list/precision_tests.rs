use std::rc::Rc;

use super::*;

#[test]
fn one_pt_rows_past_2_pow_24_keep_distinct_boundaries_and_visible_range() {
    // Exact #4690 repro: 524,288 rows * 32 pt = 16,777,216 pt (2^24), where f32 ULP is 2.0 pt
    // and `16_777_216.0_f32 + 1.0_f32 == 16_777_216.0_f32`.
    let base_rows = 524_288usize;
    let tail_rows = 64usize;
    let total_rows = base_rows + tail_rows;
    let mut v = VirtualList { viewport: 10.0, indexed: true, ..Default::default() };
    v.set_estimate(32.0);
    v.set_gap(0.0);
    v.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    v.set_keys((0..total_rows).map(|i| format!("{i}")).collect(), 0, None);
    for i in base_rows..total_rows {
        v.set_row_height(i, 1.0);
    }

    let base_top = 16_777_216.0_f64;
    assert_eq!(v.prefix(base_rows), base_top);
    assert_eq!(v.row_end(base_rows), base_top);
    assert_eq!(v.extent(), base_top + tail_rows as f64);
    assert_eq!(v.max_offset(), base_top + tail_rows as f64 - 10.0);

    // Every 1 pt row past 2^24 must have strictly distinct start and end boundaries.
    for k in 0..tail_rows {
        let r = base_rows + k;
        let start = v.prefix(r);
        let end = v.row_end(r + 1);
        assert_eq!(start, base_top + k as f64, "row {r} start");
        assert_eq!(end, base_top + (k + 1) as f64, "row {r} end");
        assert!(start < end, "row {r} collapsed: start={start}, end={end}");
        assert_eq!(v.row_at(start), Some(r), "row_at start of {r}");
        assert_eq!(v.row_at(start + 0.5), Some(r), "row_at mid of {r}");

        let (local_start, local_end) = v.row_local_span(r, base_top + k as f64);
        assert_eq!((local_start, local_end), (0.0_f32, 1.0_f32), "row {r} local span");
    }

    // Visible-range binary search advances by exactly one 1 pt row per 1 pt scroll step.
    for k in 0..=(tail_rows - 10) {
        let off = base_top + k as f64;
        assert_eq!(v.visible_range(off, false), (base_rows + k)..(base_rows + k + 10), "step {k}");
    }

    // Selecting at an odd offset past 2^24 keeps exact f64 before/after and rounding residual.
    let odd_off = base_top + 1.0;
    v.select(odd_off, false, None);
    assert_eq!(v.range, (base_rows + 1)..(base_rows + 11));
    assert_eq!(v.before_f64, odd_off);
    assert_eq!(v.after_f64, (tail_rows - 11) as f64);
    assert_eq!(v.before, 16_777_216.0_f32);
    assert_eq!(v.padding_rounding_residual(), 1.0_f64);
    assert!(!v.viewport_uncovered(odd_off, false));
    assert!(!v.needs_window(odd_off, false));
    assert_eq!(v.unfilled(odd_off, false), 0);
    assert!(v.viewport_uncovered(base_top, false), "scrolling up 1 pt exposes row {base_rows}");
    assert!(v.viewport_uncovered(odd_off + 1.0, false), "scrolling down 1 pt exposes next row");
}

#[test]
fn one_million_rows_of_24_pt_stay_strictly_monotonic_past_24m() {
    let base_rows = 1_000_000usize;
    let one_pt_rows = 16usize;
    let quarter_pt_rows = 8usize;
    let total_rows = base_rows + one_pt_rows + quarter_pt_rows;
    let mut v = VirtualList { viewport: 4.0, indexed: true, ..Default::default() };
    v.set_estimate(24.0);
    v.set_gap(0.0);
    v.set_keys((0..total_rows).map(|i| format!("{i}")).collect(), 0, None);
    for i in base_rows..base_rows + one_pt_rows {
        v.set_row_height(i, 1.0);
    }
    for i in base_rows + one_pt_rows..total_rows {
        v.set_row_height(i, 0.25);
    }

    let base_top = 24_000_000.0_f64;
    assert_eq!(v.prefix(base_rows), base_top);
    assert_eq!(v.extent(), base_top + one_pt_rows as f64 + quarter_pt_rows as f64 * 0.25);

    // Strictly monotonic prefix sums across the 24M pt boundary and sub-pixel tail rows.
    let mut prev = v.prefix(base_rows - 4);
    for r in (base_rows - 4)..total_rows {
        let start = v.prefix(r);
        let end = v.row_end(r + 1);
        assert_eq!(start, prev, "contiguous start at {r}");
        assert!(start < end, "strictly monotonic at {r}: {start}..{end}");
        prev = end;
    }

    // Sub-pixel 0.25 pt rows resolve cleanly via row_at, visible_range, row_local_span, and scroll_anchor.
    let sub_base = base_top + one_pt_rows as f64;
    for k in 0..quarter_pt_rows {
        let r = base_rows + one_pt_rows + k;
        let off = sub_base + k as f64 * 0.25;
        assert_eq!(v.row_at(off + 0.125), Some(r), "row_at sub-pixel row {r}");
        assert_eq!(v.row_local_span(r, off), (0.0_f32, 0.25_f32));
    }
    let anchor_off = base_top + 3.5;
    assert_eq!(v.scroll_anchor(anchor_off), Some((format!("{}", base_rows + 3), -0.5_f32)));
    assert_eq!(v.visible_range(anchor_off, false), (base_rows + 3)..(base_rows + 8));
}

#[test]
fn append_keys_anchoring_mounted_and_sticky_preserve_f64_past_2_pow_25() {
    // 34 rows * 1,000,000 pt = 34,000,000 pt (> 2^25 = 33,554,432, where f32 ULP is 4.0 pt).
    let mut v = VirtualList { viewport: 8.0, indexed: true, ..Default::default() };
    v.set_estimate(1_000_000.0);
    v.set_gap(0.0);
    v.set_keys((0..34).map(|i| format!("b{i}")).collect(), 0, None);
    assert_eq!(v.prefix(34), 34_000_000.0_f64); // warm sums cache before append_keys

    // Mark leading rows measured so changing estimate to 1.0 keeps sums_stale == false.
    for i in 0..34 {
        v.set_row_height(i, 1_000_000.0);
    }
    assert_eq!(v.prefix(34), 34_000_000.0_f64);
    v.set_estimate(1.0);
    let appended = v
        .append_keys((0..16).map(|i| format!("t{i}")).collect(), 1, Some(34_000_000.0))
        .expect("unique keys");
    assert_eq!(appended, None, "no existing row starts inside [34_000_000, 34_000_008)");

    // Incremental sums fast path must match exact f64 boundaries.
    for k in 0..16 {
        assert_eq!(v.prefix(34 + k), 34_000_000.0 + k as f64);
        assert_eq!(v.row_end(34 + k + 1), 34_000_001.0 + k as f64);
    }

    // Sticky section bounds stay distinct for 1 pt sections past 2^25 pt.
    assert!(v.set_sticky_headers(Some(Rc::from([(34, 0), (35, 0), (37, 0)]))));
    assert_eq!(v.section_end(34), Some(34_000_001.0_f64));
    assert_eq!(v.section_end(35), Some(34_000_003.0_f64));
    assert_eq!(v.section_end(37), Some(34_000_016.0_f64));

    // Anchor delta resolves a +1.0 pt height change above a scrolled viewport at 34M pt.
    v.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    v.select(34_000_004.0, false, None);
    assert_eq!(v.anchor, Some(("t4".into(), 34_000_004.0_f64)));
    assert_eq!(v.before, 34_000_004.0_f32);
    let mounted_before = Mounted::of(&v);

    v.set_row_height(34, 2.0); // +1.0 pt above row t4
    assert_eq!(v.anchor_delta(), 1.0_f64);
    v.hold(34_000_005.0, false);
    assert_eq!(v.before, 34_000_004.0_f32, "f32 before collapses at 4 pt ULP");
    assert_eq!(v.before_f64, 34_000_005.0_f64, "f64 before stays exact");
    assert_ne!(Mounted::of(&v), mounted_before, "Mounted detects 1 pt shift even when before as f32 is unchanged");

    // Top-level and nested at()/locate() preserve 1 pt increments in f64.
    v.top = 12.0;
    assert_eq!(v.at(34_000_017.0, false), (34_000_005.0_f64, false));
    v.nested = true;
    v.tail = 3.0;
    assert_eq!(v.locate(0.0, true), (v.extent() + 3.0 - 8.0, false));
    assert!(!v.passed());
}

#[test]
fn ordinary_uniform_32_pt_rows_behave_as_before() {
    let mut v = VirtualList {
        viewport: 320.0,
        pad_top: 12.0,
        pad_bottom: 16.0,
        indexed: true,
        ..Default::default()
    };
    v.set_estimate(32.0);
    v.set_gap(4.0);
    v.set_keys((0..1_000).map(|i| format!("r{i}")).collect(), 0, None);

    assert_eq!(v.prefix(0), 0.0);
    assert_eq!(v.prefix(1), 36.0);
    assert_eq!(v.row_end(1), 32.0);
    assert_eq!(v.prefix(1_000), 1_000.0 * 32.0 + 999.0 * 4.0);
    assert_eq!(v.extent(), 12.0 + 35_996.0 + 16.0);
    assert_eq!(v.max_offset(), 36_024.0 - 320.0);
    assert_eq!(v.visible_range(12.0 + 360.0, false), 10..19);
    assert_eq!(v.row_at(12.0 + 360.0 + 1.0), Some(10));
    assert_eq!(v.row_local_span(10, 12.0 + 360.0), (0.0_f32, 32.0_f32));

    v.select(12.0 + 360.0, false, None);
    assert_eq!(v.before, v.before_f64 as f32);
    assert_eq!(v.after, v.after_f64 as f32);
    assert_eq!(v.padding_rounding_residual(), 0.0_f64);
}
