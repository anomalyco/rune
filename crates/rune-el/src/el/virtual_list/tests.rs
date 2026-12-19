use super::*;
use crate::{col, el};

#[test]
fn gaps_surround_a_virtual_window_without_a_trailing_gap() {
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_gap(7.0);
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    v.viewport = 40.0;
    assert_eq!(v.prefix(100), 2693.0);
    assert_eq!(v.prefix(50), 1350.0);
    assert_eq!(v.row_end(50), 1343.0);
    // In a gap the next row is the first visible row, not the one above it.
    assert_eq!(v.first_visible(21.0, |_| true), Some(("r1".into(), 27.0)));
    v.select(1350.0, false, None);
    let n = v.range.len();
    let mounted = n as f32 * 20.0 + n.saturating_sub(1) as f32 * 7.0;
    assert_eq!(v.before + mounted + v.after, 2693.0);
    assert_eq!(v.before, v.range.start as f32 * 27.0);
    v.set_height("r0", 35.0);
    assert_eq!(v.prefix(50), 1365.0, "measured heights replace only the estimate, not the gap");
    v.set_gap(3.0);
    assert_eq!(v.prefix(100), 2312.0, "a changed gap invalidates prefix sums");
    v.set_keys(Vec::new(), 1, None);
    assert_eq!(v.prefix(0), 0.0);
}

#[test]
fn growth_gap_uses_the_vertical_axis_only() {
    assert_eq!(gap_y(&col().gaps(7.0, 19.0).style), 7.0);
    assert_eq!(gap_y(&crate::row().gaps(7.0, 19.0).style), 0.0);
}

#[test]
fn an_absolute_child_is_bounded_only_when_pinned_top_and_bottom() {
    let children = [
        el().pin(Some(0.0), Some(10.0), Some(0.0), Some(20.0)),
        el().absolute(0.0, 10.0),
        el().h(40.0),
        el(),
    ];
    let parent = col().h(100.0).pt(5.0);
    let bounds = child_bounds(&parent.style, false, 100.0, &children);
    assert_eq!(bounds.of(&children[0]), 70.0, "between its insets in the padding box");
    assert_eq!(bounds.of(&children[1]), f32::INFINITY, "free to grow past its parent");
    assert_eq!(bounds.of(&children[3]), 55.0, "in flow, what padding and the fixed sibling leave");
}

/// The unfilled count is the overscan's rows the window doesn't hold, wherever the window
/// sits: a window wholly above or below the overscan after a jump leaves exactly the
/// overscan to fill, not the rows between them, and no row counts twice.
#[test]
fn unfilled_counts_only_the_overscan_rows_the_window_lacks() {
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    v.viewport = 40.0;
    // At 1080 the 0.75 vp overscan runs from 1050 to 1150: rows 52 to 57.
    let (offset, wanted) = (1080.0, 52..58);
    for a in 0..=100 {
        for b in a..=100 {
            v.range = a..b;
            let missing = wanted.clone().filter(|i| !(a..b).contains(i)).count();
            assert_eq!(v.unfilled(offset, false), missing, "window {a}..{b}");
        }
    }
    v.range = 0..10;
    assert_eq!(v.unfilled(offset, false), 6, "a window above the overscan after a jump");
    v.range = 90..100;
    assert_eq!(v.unfilled(offset, false), 6, "a window below the overscan after a jump");
}

/// A list pinned to its end counts the rows of its end window the mounted ones don't hold:
/// the overscan at the end, or the last 32 rows when that is fewer. A window left far above
/// it after many rows land counts that end window alone, and rows above the window count too.
#[test]
fn pinned_unfilled_counts_only_the_end_window_rows_the_window_lacks() {
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    // A 40 tall viewport ends at 2000, its 0.75 vp overscan from 1930: four rows, fewer than 32.
    // A 400 tall one's 0.75 vp overscan runs from 1300: rows 65 on (35 rows, above the 32 floor).
    for (viewport, wanted) in [(40.0, 68..100), (400.0, 65..100)] {
        v.viewport = viewport;
        for a in 0..=100 {
            for b in a..=100 {
                v.range = a..b;
                let missing = wanted.clone().filter(|i| !(a..b).contains(i)).count();
                // The offset passed is ignored: a pinned list sits at its end.
                assert_eq!(v.unfilled(0.0, true), missing, "viewport {viewport}, window {a}..{b}");
            }
        }
    }
    v.viewport = 40.0;
    v.range = 0..10;
    assert_eq!(v.unfilled(0.0, true), 32, "a window left at the top after rows landed below it");
}

#[test]
fn set_estimate_after_anchor_compensates_only_unmeasured_rows_above() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_keys((0..50).map(|i| format!("r{i}")).collect(), 0, None);
    v.set_estimate(100.0);
    // Measure rows 20..30 at 100 pt; rows 0..20 stay unmeasured.
    for i in 20..30 { v.set_height(&format!("r{i}"), 100.0); }
    // Anchor at r25 (offset 2500) before applying a smaller estimate.
    v.anchor = v.first_visible(2500.0, |_| true);
    v.set_estimate(95.0);
    // 20 unmeasured rows above r25 shrank by 5 pt each; the 5 measured rows kept 100 pt.
    assert_eq!(v.anchor_delta(), -100.0);
    // Removing r25 while changing estimate keeps surviving r26 anchored against old heights.
    let keys: Vec<_> = (0..50).filter(|&i| i != 25).map(|i| format!("r{i}")).collect();
    v.anchor = v.set_keys(keys, 1, Some(2400.0));
    v.set_estimate(105.0);
    // r26 was at 2500 (20*95 + 6*100); now at index 25 with 20*105 + 5*100 = 2600 -> delta +100.
    assert_eq!(v.anchor_delta(), 100.0);
}

#[test]
fn append_keys_matches_set_keys_prefix_sums_and_heights() {
    let mut fast = VirtualList::default();
    let mut full = VirtualList::default();
    for v in [&mut fast, &mut full] {
        v.viewport = 80.0;
        v.set_estimate(20.0);
        v.set_gap(5.0);
        v.set_keys((0..10).map(|i| format!("r{i}")).collect(), 0, None);
        v.set_height("r2", 35.0);
        v.set_height("r7", 12.0);
        let _ = v.prefix(10); // warm sums before appending
    }
    // Duplicate against existing or within new returns None and mutates nothing.
    assert_eq!(fast.append_keys(vec!["r2".into()], 1, Some(50.0)), None);
    assert_eq!(fast.append_keys(vec!["r10".into(), "r10".into()], 1, Some(50.0)), None);
    assert_eq!(fast.keys.len(), 10);

    let fast_anchor = fast.append_keys((10..15).map(|i| format!("r{i}")).collect(), 1, Some(50.0)).expect("unique");
    let full_anchor = full.set_keys((0..15).map(|i| format!("r{i}")).collect(), 1, Some(50.0));
    assert_eq!(fast_anchor, full_anchor);
    assert_eq!(fast.keys, full.keys);
    assert_eq!(fast.max_offset(), full.max_offset());
    for i in 0..=15 {
        assert_eq!(fast.prefix(i), full.prefix(i), "prefix({i})");
        assert_eq!(fast.row_end(i), full.row_end(i), "row_end({i})");
    }
    for i in 0..15 {
        let k = format!("r{i}");
        assert_eq!(fast.index_of(&k), Some(i));
        assert_eq!(fast.height(&k), full.height(&k));
    }
}

#[test]
fn no_anchor_rows_are_preserved_across_rekey_and_skipped_for_anchoring() {
    let mut v = VirtualList { viewport: 100.0, ..Default::default() };
    v.set_estimate(20.0);
    v.set_keys(vec!["loading".into(), "m0".into(), "m1".into(), "m2".into()], 0, None);
    v.set_no_anchor("loading", true);
    v.set_height("loading", 20.0);
    v.set_height("m0", 20.0);
    // Skipping "loading" anchors to "m0" at offset 0.
    assert_eq!(v.first_visible(0.0, |_| true), Some(("m0".into(), 20.0)));
    v.select(0.0, false, None);
    assert_eq!(v.anchor, Some(("m0".into(), 20.0)));
    // Prepending rows beneath "loading" anchors to "m0" and preserves "loading"'s opt-out.
    let anchor = v.set_keys(
        vec!["loading".into(), "old0".into(), "old1".into(), "m0".into(), "m1".into(), "m2".into()],
        1,
        Some(0.0),
    );
    assert_eq!(anchor, Some(("m0".into(), 20.0)));
    v.anchor = anchor;
    assert_eq!(v.anchor_delta(), 40.0);
    assert_eq!(v.first_visible(0.0, |_| true), Some(("old0".into(), 20.0)));
    // List-level no_anchor disables anchoring without falsely marking replaced_view.
    v.no_anchor = true;
    assert_eq!(v.first_visible(0.0, |_| true), None);
    let anchor = v.set_keys(
        vec!["new0".into(), "loading".into(), "old0".into(), "old1".into(), "m0".into(), "m1".into(), "m2".into()],
        2,
        Some(0.0),
    );
    assert_eq!(anchor, None);
    assert!(!v.replaced_view(), "visible rows survived even with list-level no_anchor");
}

#[test]
fn shared_viewport_tail_unpins_sets_passed_and_unmounts_past_overscan() {
    let mut v = VirtualList {
        viewport: 100.0,
        indexed: true,
        sole_scroll_child: false,
        ..Default::default()
    };
    v.set_estimate(20.0);
    v.set_overscan(clamp_virtual_overscan(1.0, 0.5));
    v.set_keys((0..50).map(|i| format!("r{i}")).collect(), 0, None);
    assert_eq!(v.extent(), 1000.0);

    // Without trailing content, a non-sole list at the bottom stays pinned to its own end.
    v.tail = 0.0;
    assert_eq!(v.locate(0.0, true), (0.0, true));
    assert!(!v.passed());

    // Modest trailing content (< viewport) unpins at `extent + tail - viewport` without passing.
    v.tail = 60.0;
    assert_eq!(v.locate(0.0, true), (960.0, false));
    assert!(!v.passed());
    v.select(960.0, false, None);
    assert!(!v.range.is_empty());

    // Trailing content >= viewport marks the list passed; within overscan it still mounts tail rows.
    v.tail = 140.0;
    let (off_near, pin_near) = v.locate(0.0, true);
    assert_eq!((off_near, pin_near), (1040.0, false));
    assert!(v.passed());
    v.select(off_near, pin_near, None);
    assert!(!v.range.is_empty() && v.range.end == 50);
    assert!(!v.needs_window(off_near, pin_near), "still inside overscan: no eviction yet");
    assert!(!v.viewport_uncovered(off_near, pin_near));

    // Once trailing content pushes the viewport past overscan (1000 + 350 - 100 = 1250, lo = 1150 > 1000),
    // needs_window() requests eviction even before locate() flips `passed`, and select() unmounts all rows.
    v.tail = 350.0;
    let (off_pre, pin_pre) = v.at(0.0, true);
    assert_eq!((off_pre, pin_pre), (1250.0, false));
    assert!(
        v.needs_window(off_pre, pin_pre),
        "needs_window must request eviction while rows remain mounted past overscan"
    );
    let (off_far, pin_far) = v.locate(0.0, true);
    assert_eq!((off_far, pin_far), (1250.0, false));
    assert!(v.passed());
    assert!(v.needs_window(off_far, pin_far));
    v.select(off_far, pin_far, None);
    assert!(v.range.is_empty(), "scrolled past overscan must unmount all rows: {:?}", v.range);
    assert!(!v.needs_window(off_far, pin_far), "evicted empty window must not keep requesting remounts");
    assert!(!v.viewport_uncovered(off_far, pin_far));
    assert_eq!(v.unfilled(off_far, pin_far), 0);
    assert!(v.visible_rows_with_inset(0.0, true, 0.0, 0.0).overlapping.is_empty());

    // A sole scroll child ignores tail and stays pinned.
    v.sole_scroll_child = true;
    assert_eq!(v.locate(0.0, true), (0.0, true));
    assert!(!v.passed());
}
#[test]
fn non_sole_virtual_list_without_tail_never_passes_and_clamps_stale_offset() {
    let mut v = VirtualList {
        viewport: 200.0,
        indexed: true,
        sole_scroll_child: false,
        ..Default::default()
    };
    v.set_estimate(20.0);
    v.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    v.set_keys((0..200).map(|i| format!("r{i}")).collect(), 0, None);
    v.tail = 0.0;
    v.select(3800.0, true, None);
    assert_eq!(v.extent(), 4000.0);

    // Dramatic shrink (4000 -> 500) with stale pre-clamp unpinned scroll offset (3800).
    v.set_keys((0..25).map(|i| format!("r{i}")).collect(), 1, None);
    assert_eq!(v.extent(), 500.0);
    assert!(!v.passes_at(3800.0, false));
    assert!(!v.passes_at(3800.0, true));
    assert_eq!(v.locate(3800.0, false), (3800.0, false));
    assert!(!v.passed(), "non-nested list with tail == 0.0 cannot be scrolled past");
    v.select(3800.0, false, None);
    assert_eq!(v.range, 15..25, "stale offset must clamp to camera_max_offset (300..500)");
    assert!(!v.viewport_uncovered(3800.0, false));
    assert_eq!(v.unfilled(3800.0, false), 0);
    assert_eq!(v.spare(3800.0, false), 0.0);
    assert!(!v.needs_window(3800.0, false));
    v.hold(3800.0, false);
    assert_eq!(v.anchor_offset, Some(300.0));

    // With a small footer (tail = 50, camera_max_offset = 350), stale offset still clamps instead of blanking.
    v.tail = 50.0;
    assert!(v.passes_at(3800.0, false));
    v.locate(3800.0, false);
    v.select(3800.0, false, None);
    assert_eq!(v.range, 17..25);
    assert!(!v.viewport_uncovered(3800.0, false));
    assert_eq!(v.unfilled(3800.0, false), 0);

    // Nested lists remain allowed to pass beyond their own extent.
    v.nested = true;
    v.tail = 0.0;
    assert!(v.passes_at(3800.0, false));
    v.locate(3800.0, false);
    assert!(v.passed());
    v.select(3800.0, false, None);
    assert!(v.range.is_empty());
}

#[test]
fn pinned_needs_mounted_window_triggers_on_empty_passed_or_underfilled_ranges() {
    let mut v = VirtualList { viewport: 200.0, indexed: true, ..Default::default() };
    v.set_estimate(20.0);
    v.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    v.set_keys((0..20).map(|i| format!("r{i}")).collect(), 0, None);
    let rows = v.row_count();
    assert_eq!(rows, 20);

    // Properly covered pinned window (10..20 = 200 pt for 200 pt viewport) stays settled.
    v.select(0.0, true, None);
    assert_eq!(v.range, 10..20);
    assert!(!v.passed());
    assert!(!v.viewport_uncovered(0.0, true));
    assert!(!v.needs_mounted_window(0.0, true));
    assert!(!v.needs_window(0.0, true));

    // Stale empty range (`rows..rows`) hiding mountable rows requests remount and converges.
    v.range = rows..rows;
    assert!(v.viewport_uncovered(0.0, true));
    assert!(v.needs_mounted_window(0.0, true));
    assert!(v.needs_window(0.0, true));
    v.select(0.0, true, None);
    assert_eq!(v.range, 10..20);
    assert!(!v.needs_mounted_window(0.0, true));
    assert!(!v.needs_window(0.0, true));

    // Stale `passed` flag (both on an empty tail range and on a covered range) requests remount
    // and converges once `locate` + `select` re-pin the list.
    for stale in [rows..rows, 10..20] {
        v.range = stale;
        v.passed = true;
        assert!(v.needs_mounted_window(0.0, true));
        assert!(v.needs_window(0.0, true));
        let (off, pin) = v.locate(0.0, true);
        assert!(pin);
        assert!(!v.passed());
        v.select(off, pin, None);
        assert_eq!(v.range, 10..20);
        assert!(!v.needs_mounted_window(off, pin));
        assert!(!v.needs_window(off, pin));
    }

    // Under-filled pinned range ending at `rows` (15..20 = 100 pt < 200 pt viewport) remounts.
    v.range = 15..rows;
    assert!(v.viewport_uncovered(0.0, true));
    assert!(v.needs_mounted_window(0.0, true));
    assert!(v.needs_window(0.0, true));
    v.select(0.0, true, None);
    assert_eq!(v.range, 10..20);
    assert!(!v.needs_mounted_window(0.0, true));

    // Shrinking a mounted row past the top of a previously exact pinned window also triggers.
    v.set_height("r19", 10.0);
    assert!(v.viewport_uncovered(0.0, true));
    assert!(v.needs_mounted_window(0.0, true));
    v.set_height("r19", 20.0);
    assert!(!v.needs_mounted_window(0.0, true));

    // Zero-height viewport with zero overscan yields a legitimate empty `rows..rows` window and
    // must converge to `false` (no repeated remounts).
    v.viewport = 0.0;
    v.select(0.0, true, None);
    assert_eq!(v.range, rows..rows);
    assert!(!v.viewport_uncovered(0.0, true));
    assert!(!v.needs_mounted_window(0.0, true));
    assert!(!v.needs_window(0.0, true));

    // Zero-height viewport with default overscan and `PinnedFirst` also leaves `rows..rows` and
    // must converge to `false` without spinning.
    let mut v_def = VirtualList { viewport: 0.0, indexed: true, ..Default::default() };
    v_def.set_estimate(20.0);
    v_def.set_keys((0..20).map(|i| format!("r{i}")).collect(), 0, None);
    let empty = HashSet::default();
    v_def.select_with(0.0, true, SelectBudget::PinnedFirst(&empty), true);
    assert_eq!(v_def.range, rows..rows);
    assert!(!v_def.needs_mounted_window(0.0, true));
    assert!(!v_def.needs_window(0.0, true));

    // Bottom padding filling the viewport (`pad_bottom >= viewport`) with zero overscan yields a
    // legitimate empty `rows..rows` window and converges to `false`; 1 pt of row exposure mounts.
    let mut v_pad = VirtualList { viewport: 200.0, pad_bottom: 250.0, indexed: true, ..Default::default() };
    v_pad.set_estimate(20.0);
    v_pad.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    v_pad.set_keys((0..20).map(|i| format!("r{i}")).collect(), 0, None);
    v_pad.select(0.0, true, None);
    assert_eq!(v_pad.range, rows..rows);
    assert!(!v_pad.viewport_uncovered(0.0, true));
    assert!(!v_pad.needs_mounted_window(0.0, true));
    assert!(!v_pad.needs_window(0.0, true));
    v_pad.pad_bottom = 200.0;
    v_pad.select(0.0, true, None);
    assert_eq!(v_pad.range, rows..rows);
    assert!(!v_pad.needs_mounted_window(0.0, true));
    v_pad.pad_bottom = 199.0;
    assert!(v_pad.needs_mounted_window(0.0, true));
    v_pad.select(0.0, true, None);
    assert_eq!(v_pad.range, 19..20);
    assert!(!v_pad.needs_mounted_window(0.0, true));

    // Once empty (`rows == 0`), pinned does not request a window.
    v.viewport = 200.0;
    v.set_keys(Vec::new(), 1, None);
    assert!(!v.needs_mounted_window(0.0, true));
}

#[test]
fn rekey_lazily_allocates_sparse_side_vectors_and_handles_empty_and_edges() {
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_keys(vec!["a".into(), "b".into(), "c".into()], 0, None);
    v.set_keys(vec!["b".into(), "c".into(), "d".into()], 1, None);
    assert!(v.known.is_empty() && v.known.capacity() == 0);
    assert!(v.estimates.is_empty() && v.estimates.capacity() == 0);
    assert!(v.row_no_anchor.is_empty() && v.row_no_anchor.capacity() == 0);

    // Dropping the only populated row leaves all three side vectors unallocated.
    assert!(v.set_row_estimates(false, |i| (i == 0).then_some(55.0)));
    assert!(v.set_known_heights(false, |i| (i == 0).then_some(44.0)));
    v.set_no_anchor("b", true);
    v.set_keys(vec!["c".into(), "d".into(), "e".into()], 2, None);
    assert!(v.known.is_empty() && v.known.capacity() == 0);
    assert!(v.estimates.is_empty() && v.estimates.capacity() == 0);
    assert!(v.row_no_anchor.is_empty() && v.row_no_anchor.capacity() == 0);

    // A non-empty all-false row_no_anchor buffer collapses without allocating on rekey.
    v.set_no_anchor("c", true);
    v.set_no_anchor("c", false);
    assert!(!v.row_no_anchor.is_empty());
    v.set_keys(vec!["c".into(), "d".into(), "e".into()], 3, None);
    assert!(v.row_no_anchor.is_empty() && v.row_no_anchor.capacity() == 0);

    // Single sparse entry at index 0 stays aligned with exact capacity.
    assert!(v.set_row_estimates(false, |i| (i == 0).then_some(51.0)));
    assert!(v.set_known_heights(false, |i| (i == 0).then_some(41.0)));
    v.set_no_anchor("c", true);
    v.set_keys(
        vec!["c".into(), "x1".into(), "x2".into(), "x3".into(), "x4".into()],
        4,
        None,
    );
    assert_eq!((v.known.len(), v.known.capacity()), (5, 5));
    assert_eq!((v.estimates.len(), v.estimates.capacity()), (5, 5));
    assert_eq!((v.row_no_anchor.len(), v.row_no_anchor.capacity()), (5, 5));
    for i in 0..5 {
        assert_eq!(v.known_height(i), (i == 0).then_some(41.0));
        assert_eq!(v.row_estimate(i), (i == 0).then_some(51.0));
        assert_eq!(v.is_row_no_anchor(i), i == 0);
    }
    v.extents.assert_invariants();

    // Moving that single entry to index n - 1 keeps leading entries empty and capacity exact.
    v.set_keys(
        vec!["y0".into(), "y1".into(), "y2".into(), "y3".into(), "y4".into(), "c".into()],
        5,
        None,
    );
    assert_eq!((v.known.len(), v.known.capacity()), (6, 6));
    assert_eq!((v.estimates.len(), v.estimates.capacity()), (6, 6));
    assert_eq!((v.row_no_anchor.len(), v.row_no_anchor.capacity()), (6, 6));
    for i in 0..6 {
        assert_eq!(v.known_height(i), (i == 5).then_some(41.0));
        assert_eq!(v.row_estimate(i), (i == 5).then_some(51.0));
        assert_eq!(v.is_row_no_anchor(i), i == 5);
    }
    v.extents.assert_invariants();

    v.set_keys(Vec::new(), 6, None);
    assert!(v.known.is_empty() && v.known.capacity() == 0);
    assert!(v.estimates.is_empty() && v.estimates.capacity() == 0);
    assert!(v.row_no_anchor.is_empty() && v.row_no_anchor.capacity() == 0);
}

#[test]
fn rekey_deduping_inline_and_spilled_preserves_lazy_side_vectors() {
    // Inline duplicate count (3 <= 8).
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_keys(vec!["a".into(), "b".into(), "c".into()], 0, None);
    assert!(v.set_known_heights(false, |i| (i == 0).then_some(33.0)));
    assert!(v.set_row_estimates(false, |i| (i == 1).then_some(44.0)));
    v.set_no_anchor("c", true);
    let (_, renamed) = v.set_keys_deduping(
        ["a", "a", "a", "a", "b", "c"].into_iter().map(RowKey::from).collect(),
        1,
        None,
        false,
    );
    assert_eq!(renamed, vec![(1, "a".into()), (2, "a".into()), (3, "a".into())]);
    assert_eq!(v.known_height(0), Some(33.0));
    assert_eq!(v.row_estimate(4), Some(44.0));
    assert!(v.is_row_no_anchor(5));
    for i in 0..6 {
        assert_eq!(v.known_height(i).is_some(), i == 0);
        assert_eq!(v.row_estimate(i).is_some(), i == 4);
        assert_eq!(v.is_row_no_anchor(i), i == 5);
    }

    // Spilled duplicate count (11 > 8) with a surviving known entry before and flag after dups.
    let mut keys = Vec::with_capacity(14);
    keys.push(RowKey::from("a"));
    for _ in 0..12 {
        keys.push(RowKey::from("x"));
    }
    keys.push(RowKey::from("c"));
    let (_, renamed) = v.set_keys_deduping(keys, 2, None, false);
    assert_eq!(renamed.len(), 11);
    assert!(renamed.iter().enumerate().all(|(k, (idx, orig))| *idx == k + 2 && orig == "x"));
    assert_eq!(v.keys[1].as_str(), "x");
    assert_eq!(v.keys[2].as_str(), "x#dup1");
    assert_eq!(v.keys[12].as_str(), "x#dup11");
    assert_eq!((v.known.len(), v.known.capacity()), (14, 14));
    assert_eq!(v.known_height(0), Some(33.0));
    assert!((1..14).all(|i| v.known_height(i).is_none()));
    assert!(v.estimates.is_empty() && v.estimates.capacity() == 0);
    assert_eq!((v.row_no_anchor.len(), v.row_no_anchor.capacity()), (14, 14));
    assert!(v.is_row_no_anchor(13) && (0..13).all(|i| !v.is_row_no_anchor(i)));

    // Surviving sparse entry appearing only after the first duplicate (populated on retry pass).
    let mut after = VirtualList::default();
    after.set_keys(vec!["a".into(), "b".into()], 0, None);
    assert!(after.set_known_heights(false, |i| (i == 1).then_some(77.0)));
    let (_, renamed) = after.set_keys_deduping(
        ["dup", "dup", "b"].into_iter().map(RowKey::from).collect(),
        1,
        None,
        false,
    );
    assert_eq!(renamed, vec![(1, "dup".into())]);
    assert_eq!(after.known.len(), 3);
    assert_eq!(after.known_height(0), None);
    assert_eq!(after.known_height(1), None);
    assert_eq!(after.known_height(2), Some(77.0));
}

#[test]
fn extent_index_single_root_splice_coalesces_and_splits_across_inline_cap() {
    // Splicing matching runs into a uniform root stays a zero-heap single run.
    let mut uniform = RowExtentIndex::new(10, 20.0);
    uniform.splice(3..7, [None, None]);
    assert_eq!((uniform.len(), uniform.run_count(), uniform.heap_bytes()), (8, 1, 0));
    assert_eq!(uniform.total_extent(), 160.0);
    uniform.assert_invariants();

    // Multi-run splice whose outer edges coalesce into the surrounding single run.
    let mut edged = RowExtentIndex::new(10, 20.0);
    edged.splice(3..6, [None, Some(40.0), None]);
    assert_eq!((edged.len(), edged.run_count(), edged.tree_height()), (10, 3, 0));
    assert_eq!(edged.extent_of(3), Some(20.0));
    assert_eq!(edged.extent_of(4), Some(40.0));
    assert_eq!(edged.extent_of(5), Some(20.0));
    assert_eq!(edged.total_extent(), 220.0);
    edged.assert_invariants();

    // Inline boundary (16 new runs -> 18 runs total) and spill boundary (17 -> 19 runs total).
    for count in [16usize, 17usize] {
        let mut idx = RowExtentIndex::new(6, 20.0);
        idx.splice(2..4, (0..count).map(|i| Some(30.0 + i as f64)));
        assert_eq!(idx.len(), 4 + count);
        assert_eq!(idx.run_count(), count + 2);
        assert_eq!(idx.tree_height(), 0);
        assert_eq!(idx.extent_of(1), Some(20.0));
        for i in 0..count {
            assert_eq!(idx.extent_of(2 + i), Some(30.0 + i as f64));
        }
        assert_eq!(idx.extent_of(2 + count), Some(20.0));
        idx.assert_invariants();
    }

    // Point edits on a single root (edges -> 2 runs, middle -> 3 runs, and mixed generation).
    for pos in [0usize, 2, 4] {
        let mut idx = RowExtentIndex::new(5, 20.0);
        assert!(idx.set_extent(pos, 50.0));
        assert_eq!(idx.run_count(), if pos == 2 { 3 } else { 2 });
        assert_eq!(idx.extent_of(pos), Some(50.0));
        idx.assert_invariants();
    }
    let mut mixed = RowExtentIndex::new(4, 20.0);
    mixed.invalidate_generation();
    assert!(!mixed.set_extent(0, 20.0));
    assert_eq!(mixed.run_count(), 2);
    assert!(!mixed.is_row_stale(0) && mixed.is_row_stale(1));
    mixed.assert_invariants();
}

#[test]
fn plan_effect_backdrop_batches_inline_and_spill_parity() {
    let mk = |at: u32, target: Option<usize>, x0: f32, coalesce: bool| {
        rune_paint::EffectBackdropInput {
            at,
            target,
            region_px: [x0, 0.0, x0 + 10.0, 10.0],
            coalesce,
        }
    };
    assert!(rune_paint::plan_effect_backdrop_batches(&[], &[], &[], |_| None).is_empty());
    assert_eq!(
        rune_paint::plan_effect_backdrop_batches(&[mk(0, None, 0.0, true)], &[], &[], |_| None),
        vec![vec![0]],
    );

    // 6 distinct targets spill the 4-slot by_target buffer while preserving per-target batching,
    // surface barriers, singleton passes, and first-member `at` ordering.
    let multi_target = [
        mk(10, Some(4), 0.0, true),
        mk(1, Some(0), 0.0, true),
        mk(2, Some(0), 20.0, true),
        mk(3, Some(1), 0.0, true),
        mk(4, Some(1), 20.0, true),
        mk(5, Some(2), 0.0, true),
        mk(6, Some(3), 0.0, true),
        mk(7, None, 0.0, true),
        mk(11, Some(4), 20.0, true),
    ];
    assert_eq!(
        rune_paint::plan_effect_backdrop_batches(&multi_target, &[], &[4], |_| None),
        vec![vec![1, 2], vec![3], vec![4], vec![5], vec![6], vec![7], vec![0, 8]],
    );

    // Exceeding MAX_EFFECT_BACKDROP_BATCH spills both the inner index list and gap scratch,
    // splits at the batch cap, and reuses the cleared gap scratch on the following target.
    let cap = rune_paint::MAX_EFFECT_BACKDROP_BATCH;
    let total = cap + 4;
    let mut spill: Vec<_> = (0..total).map(|k| mk(k as u32, None, (k * 20) as f32, true)).collect();
    spill.push(mk(total as u32, Some(0), 0.0, true));
    spill.push(mk((total + 1) as u32, Some(0), 5.0, true));
    assert_eq!(
        rune_paint::plan_effect_backdrop_batches(&spill, &[], &[], |_| None),
        vec![(0..cap).collect(), (cap..total).collect(), vec![total], vec![total + 1]],
    );
}
