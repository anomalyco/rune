use super::*;

#[test]
fn defaults_match_existing_constants() {
    assert_eq!(OVERSCAN, 0.75);
    assert_eq!(INDEXED_EDGE, 0.35);
    assert_eq!(EAGER_EDGE, 0.25);
    assert_eq!(MAX_OVERSCAN, 8.0);
    let mut v = VirtualList::default();
    assert_eq!(v.overscan_vp(), OVERSCAN);
    assert_eq!(v.edge_vp(), EAGER_EDGE);
    v.indexed = true;
    assert_eq!(v.overscan_vp(), OVERSCAN);
    assert_eq!(v.edge_vp(), INDEXED_EDGE);
}

#[test]
fn clamp_virtual_overscan_handles_normal_zero_and_degenerate_inputs() {
    assert_eq!(clamp_virtual_overscan(2.0, 1.75), Some((2.0, 1.75)));
    assert_eq!(clamp_virtual_overscan(0.5, 0.25), Some((0.5, 0.25)));
    assert_eq!(clamp_virtual_overscan(0.0, 0.0), Some((0.0, 0.0)));
    assert_eq!(clamp_virtual_overscan(0.0, 1.5), Some((0.0, 0.0)));
    assert_eq!(clamp_virtual_overscan(-2.0, -1.0), Some((0.0, 0.0)));
    assert_eq!(clamp_virtual_overscan(-0.0, -0.0), Some((0.0, 0.0)));

    // Negative edge clamps to 0.0 while keeping overscan.
    assert_eq!(clamp_virtual_overscan(0.5, -1.0), Some((0.5, 0.0)));

    // Edge >= overscan clamps strictly below overscan.
    for (o, e) in [(0.5, 0.5), (0.5, 3.0), (0.1, 0.1), (0.02, 0.02), (1e-4, 1e-4), (20.0, 20.0)] {
        let (co, ce) = clamp_virtual_overscan(o, e).expect("finite");
        assert!(co > 0.0 && co <= MAX_OVERSCAN, "overscan {co} out of bounds for ({o}, {e})");
        assert!(ce >= 0.0 && ce < co, "edge {ce} must stay strictly below overscan {co} for ({o}, {e})");
    }

    // Upper cap at MAX_OVERSCAN (8.0).
    let (co, ce) = clamp_virtual_overscan(99.0, 99.0).expect("finite");
    assert_eq!(co, MAX_OVERSCAN);
    assert!(ce < MAX_OVERSCAN);

    // Non-finite values are ignored.
    for (o, e) in [
        (f32::NAN, 0.25),
        (0.5, f32::NAN),
        (f32::NAN, f32::NAN),
        (f32::INFINITY, 0.25),
        (0.5, f32::INFINITY),
        (f32::NEG_INFINITY, 0.0),
        (0.5, f32::NEG_INFINITY),
    ] {
        assert_eq!(clamp_virtual_overscan(o, e), None, "non-finite ({o}, {e}) must return None");
    }
}

#[test]
fn custom_overscan_controls_mounted_range_edge_and_budget() {
    let make = |override_vp: Option<(f32, f32)>| {
        let mut v = VirtualList { viewport: 200.0, indexed: true, ..Default::default() };
        v.set_estimate(20.0);
        v.set_keys((0..500).map(|i| format!("r{i}")).collect(), 0, None);
        v.set_overscan(override_vp);
        v
    };

    let offset = 200.0 * 20.0; // row 200 at top, 10 visible rows (200..210)

    // Default (0.75, 0.35): 0.75 viewport (150 pt) either side -> rows 192..218 (26 rows).
    let mut def = make(None);
    def.select(offset, false, None);
    assert_eq!(def.range, 192..218);
    assert!(!def.needs_window(offset, false));
    assert!(!def.needs_window(offset + 89.0, false));
    assert!(def.needs_window(offset + 91.0, false), "default triggers past 0.35 vp (70 pt) edge");
    assert!(!def.needs_window(offset - 89.0, false));
    assert!(def.needs_window(offset - 91.0, false));

    // Custom (0.5, 0.25): 0.5 viewport either side = 2 viewports = 20 rows (195..215).
    let mut tight = make(clamp_virtual_overscan(0.5, 0.25));
    tight.select(offset, false, None);
    assert_eq!(tight.range, 195..215);
    assert!(!tight.needs_window(offset, false));
    assert!(!tight.needs_window(offset + 49.0, false));
    assert!(tight.needs_window(offset + 51.0, false), "0.5/0.25 triggers after 0.25 vp (50 pt)");
    assert!(!tight.needs_window(offset - 49.0, false));
    assert!(tight.needs_window(offset - 51.0, false));

    // When the scroll budget does not throttle custom overscan (`cap >= overscan_vp`),
    // select the full overscan window directly without pixel-truncating 1 row short or
    // arming a spurious `OverscanFill::Deferred` pass.
    let empty = HashSet::default();
    let mut small = make(clamp_virtual_overscan(0.25, 0.1));
    small.select(offset, false, Some(&empty));
    // Viewport (10) + 0.25 vp above (2.5 -> 3) + 0.25 vp below (3) = 16 rows max.
    assert_eq!(small.range, 197..213, "unthrottled custom overscan mounts full target window");
    assert!(!small.has_deferred_overscan_fill());
    assert!(!small.needs_window(offset, false));

    // Viewport-only (0.0, 0.0): mounts exactly the 10 visible rows, never oscillates.
    let mut zero = make(clamp_virtual_overscan(0.0, 0.0));
    zero.select(offset, false, Some(&empty));
    assert_eq!(zero.range, 200..210);
    assert!(!zero.needs_window(offset, false));
    assert!(!zero.viewport_uncovered(offset, false));
    assert_eq!(zero.unfilled(offset, false), 0);
}

#[test]
fn zero_overscan_with_gap_never_oscillates_or_reports_uncovered() {
    let mut v = VirtualList { viewport: 200.0, indexed: true, ..Default::default() };
    v.set_estimate(20.0);
    v.set_gap(6.0);
    v.set_keys((0..200).map(|i| format!("r{i}")).collect(), 0, None);
    v.set_overscan(clamp_virtual_overscan(0.0, 0.0));

    // Probe offsets landing inside rows, on boundaries, and squarely inside gaps.
    for step in 0..80 {
        let offset = 1000.0 + step as f64 * 1.5;
        v.select(offset, false, None);
        assert!(!v.needs_window(offset, false), "must not re-trigger at offset {offset}");
        assert!(!v.viewport_uncovered(offset, false), "must not report uncovered at offset {offset}");
        assert_eq!(v.unfilled(offset, false), 0, "must have 0 unfilled at offset {offset}");
    }
}

#[test]
fn viewport_uncovered_handles_pinned_gaps_padding_and_empty_ranges() {
    // 1) Pinned list with top edge in a gap (60 rows * 20 + 59 * 10 = 1790; viewport 1015 ->
    //    max_offset 775 inside gap [770, 780) before row 26).
    let mut v = VirtualList { viewport: 1015.0, indexed: true, ..Default::default() };
    v.set_estimate(20.0);
    v.set_gap(10.0);
    v.set_keys((0..60).map(|i| format!("r{i}")).collect(), 0, None);
    v.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    v.select(0.0, true, None);
    assert_eq!(v.range, 26..60);
    assert!(!v.viewport_uncovered(0.0, true), "top edge in gap is covered when pinned");
    // When a mounted row shrinks past the gap, row 25 becomes visible and uncovered.
    v.set_height("r30", 10.0);
    assert!(v.viewport_uncovered(0.0, true), "shrinking a row past the gap must report uncovered");

    // 2) Pinned list with pad_bottom and zero overscan.
    let mut vp = VirtualList { viewport: 700.0, pad_bottom: 20.0, indexed: true, ..Default::default() };
    vp.set_estimate(20.0);
    vp.set_keys((0..50).map(|i| format!("r{i}")).collect(), 0, None);
    vp.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    vp.select(0.0, true, None);
    assert_eq!(vp.range, 16..50);
    assert!(!vp.viewport_uncovered(0.0, true), "pad_bottom fills the bottom without making top uncovered");
    vp.set_height("r20", 15.0);
    assert!(vp.viewport_uncovered(0.0, true), "shrinking a row in a padded pinned list reports uncovered");

    // 3) Empty mounted range inside a gap wider than the viewport, or inside pad_top / pad_bottom.
    let mut vg = VirtualList { viewport: 10.0, pad_top: 30.0, pad_bottom: 40.0, indexed: true, ..Default::default() };
    vg.set_estimate(20.0);
    vg.set_gap(30.0);
    vg.set_keys((0..5).map(|i| format!("r{i}")).collect(), 0, None);
    vg.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    // Wholly inside pad_top [0, 30): range 0..0.
    vg.select(5.0, false, None);
    assert_eq!(vg.range, 0..0);
    assert!(!vg.viewport_uncovered(5.0, false));
    assert!(vg.viewport_uncovered(25.0, false), "reaching past pad_top into row 0 is uncovered");
    // Wholly inside gap 0 [50, 80): range 1..1.
    vg.select(60.0, false, None);
    assert_eq!(vg.range, 1..1);
    assert!(!vg.viewport_uncovered(60.0, false));
    assert!(vg.viewport_uncovered(49.0, false), "crossing up into row 0 is uncovered");
    assert!(vg.viewport_uncovered(71.0, false), "crossing down into row 1 is uncovered");
    // Wholly inside pad_bottom (rows end at 30 + 5*20 + 4*30 = 250): range 5..5.
    vg.select(255.0, false, None);
    assert_eq!(vg.range, 5..5);
    assert!(!vg.viewport_uncovered(255.0, false));
    assert!(!vg.needs_window(255.0, false));
    // Scrolling back up into row 4 [230, 250) must immediately report uncovered (not off by gap!).
    assert!(vg.viewport_uncovered(248.0, false), "scrolling up from pad_bottom into last row is uncovered");
    assert!(vg.needs_window(248.0, false), "needs_window must trigger as soon as last row enters viewport");

    // 4) Fractional pad_top boundary consistency between overscan() and viewport_uncovered().
    let mut vf = VirtualList { viewport: 100.0, pad_top: 0.1, indexed: true, ..Default::default() };
    vf.set_estimate(20.0);
    vf.set_gap(8.0);
    vf.set_keys((0..20).map(|i| format!("r{i}")).collect(), 0, None);
    vf.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    for i in 1..10 {
        let edge = f64::from(vf.pad_top) + vf.row_end(i);
        for offset in [f64::from_bits(edge.to_bits() - 1), edge, f64::from_bits(edge.to_bits() + 1)] {
            vf.select(offset, false, None);
            assert!(!vf.viewport_uncovered(offset, false), "ULP boundary at row {i}, offset {offset}");
            assert!(!vf.needs_window(offset, false), "needs_window ULP boundary at row {i}, offset {offset}");
        }
    }
}

#[test]
fn pinned_virtual_overscan_drops_the_32_row_floor_while_default_keeps_it() {
    let make = |override_vp: Option<(f32, f32)>| {
        let mut v = VirtualList { viewport: 192.0, indexed: true, ..Default::default() };
        v.set_estimate(24.0);
        v.set_keys((0..500).map(|i| format!("r{i}")).collect(), 0, None);
        for i in 0..500 {
            let h = [20.0, 24.0, 28.0][i % 3];
            v.set_height(&format!("r{i}"), h);
        }
        v.set_overscan(override_vp);
        v
    };

    // Unset overscan preserves the legacy 32-row floor at the pinned end.
    let mut def = make(None);
    def.select(0.0, true, None);
    assert_eq!(def.range.len(), PINNED_ROWS);
    assert_eq!(def.unfilled(0.0, true), 0);
    def.range = 0..10;
    assert_eq!(def.unfilled(0.0, true), PINNED_ROWS);

    // Explicit (2.0, 1.75): viewport (192 pt) + 2.0 vp overscan (384 pt) = 576 pt = 24 rows.
    let mut wide = make(clamp_virtual_overscan(2.0, 1.75));
    wide.select(0.0, true, None);
    assert_eq!(wide.range.len(), 24, "explicit (2.0, 1.75) pinned range: {:?}", wide.range);
    assert_eq!(wide.unfilled(0.0, true), 0);
    wide.range = 0..10;
    assert_eq!(wide.unfilled(0.0, true), 24);

    // Explicit (0.5, 0.25): viewport (192 pt) + 0.5 vp overscan (96 pt) = 288 pt = 12 rows.
    let mut tight = make(clamp_virtual_overscan(0.5, 0.25));
    tight.select(0.0, true, None);
    assert_eq!(tight.range.len(), 12, "explicit (0.5, 0.25) pinned range: {:?}", tight.range);
    assert_eq!(tight.unfilled(0.0, true), 0);
    tight.range = 0..10;
    assert_eq!(tight.unfilled(0.0, true), 12);

    // Explicit (0.0, 0.0): viewport only (192 pt -> 8..=9 rows), never uncovered or oscillating.
    let mut zero = make(clamp_virtual_overscan(0.0, 0.0));
    zero.select(0.0, true, None);
    assert!((8..=9).contains(&zero.range.len()), "explicit (0.0, 0.0) pinned range: {:?}", zero.range);
    assert_eq!(zero.unfilled(0.0, true), 0);
    assert!(!zero.viewport_uncovered(0.0, true));
    assert!(!zero.needs_window(0.0, true));

    // Small pinned list (< 32 visible rows) with gap and zero overscan where max_offset lands in a gap:
    // 60 rows * 20 + 59 * 10 = 1790; viewport 205 -> max_offset 1585 in gap 52 [1580, 1590).
    let mut vg = VirtualList { viewport: 205.0, indexed: true, ..Default::default() };
    vg.set_estimate(20.0);
    vg.set_gap(10.0);
    vg.set_keys((0..60).map(|i| format!("r{i}")).collect(), 0, None);
    vg.set_overscan(clamp_virtual_overscan(0.0, 0.0));
    vg.select(0.0, true, None);
    assert_eq!(vg.range, 53..60, "small pinned list with gap mounts 7 visible rows, not 32");
    assert_eq!(vg.unfilled(0.0, true), 0);
    assert!(!vg.viewport_uncovered(0.0, true));
    assert!(!vg.needs_window(0.0, true));
    vg.set_height("r55", 10.0);
    assert!(vg.viewport_uncovered(0.0, true), "shrinking a row past the gap still reports uncovered");
}

#[test]
fn pinned_floor_caps_tall_rows_by_pixel_ceiling_while_keeping_compact_row_floor() {
    let make = |viewport: f32, row_h: f32, gap: f32| {
        let mut v = VirtualList { viewport, indexed: true, ..Default::default() };
        v.set_estimate(row_h);
        v.set_gap(gap);
        v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
        v
    };

    // 1) Tall 500 pt rows in an 800 pt viewport (default 0.75 vp overscan -> 1400 pt ceiling):
    //    overscan covers rows 97..100 (3 rows = 1500 pt), so the floor pulls 0 extra rows.
    let mut tall = make(800.0, 500.0, 0.0);
    tall.select(0.0, true, None);
    assert_eq!(tall.range, 97..100, "500 pt rows must not mount 32 rows");
    assert_eq!(tall.unfilled(0.0, true), 0);
    tall.range = 0..10;
    assert_eq!(tall.unfilled(0.0, true), 3, "unfilled matches pixel-capped pinned window");

    // 2) Very tall 2000 pt rows with 12 pt gap in an 800 pt viewport: overscan covers 99..100
    //    (1 row = 2000 pt > 1400 pt ceiling).
    let mut huge = make(800.0, 2000.0, 12.0);
    huge.select(0.0, true, None);
    assert_eq!(huge.range, 99..100, "2000 pt rows must not mount 32 rows");
    assert_eq!(huge.unfilled(0.0, true), 0);
    huge.range = 0..10;
    assert_eq!(huge.unfilled(0.0, true), 1);

    // 3) Medium 50 pt rows in a 200 pt viewport: overscan covers 12 rows (600 pt); pixel floor
    //    ceiling is max(600, 1200) = 1200 pt -> caps at 24 rows (76..100) rather than 32 (1600 pt).
    let mut med = make(200.0, 50.0, 0.0);
    med.select(0.0, true, None);
    assert_eq!(med.range, 76..100);
    assert_eq!(med.unfilled(0.0, true), 0);
    med.range = 0..10;
    assert_eq!(med.unfilled(0.0, true), 24);

    // 4) Compact rows (30 pt -> 960 pt, 37.5 pt -> 1200 pt) still keep the full 32-row floor.
    for row_h in [30.0_f32, 37.5_f32] {
        let mut compact = make(200.0, row_h, 0.0);
        compact.select(0.0, true, None);
        assert_eq!(compact.range, 68..100, "compact {row_h} pt rows keep the 32-row floor");
        assert_eq!(compact.unfilled(0.0, true), 0);
    }
}

#[test]
fn pinned_fill_advances_at_least_one_row_per_frame_even_when_rows_exceed_budget() {
    // Viewport 600 pt -> PinnedFill budget = 0.5 * 600 = 300 pt, smaller than each 400 pt row.
    // Explicit 2.0 vp overscan -> full_start = 95 (5 rows = 2000 pt > 1800 pt ceiling).
    let mut v = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    v.set_estimate(400.0);
    v.set_overscan(clamp_virtual_overscan(2.0, 1.75));
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);

    // Frame 1 (PinnedFirst): mounts visible (98..100) + 1 guard row (97) and marks Deferred.
    let empty = HashSet::default();
    v.select_with(0.0, true, SelectBudget::PinnedFirst(&empty), true);
    assert_eq!(v.range, 97..100);
    assert!(v.has_deferred_overscan_fill());
    assert!(v.needs_window(0.0, true));
    assert_eq!(v.unfilled(0.0, true), 2);
    v.commit_mounted();

    // A non-committing probe must not clear OverscanFill::Deferred.
    v.select_with(0.0, true, SelectBudget::None, false);
    assert!(v.has_deferred_overscan_fill());

    // Frame 2 (PinnedFill): 400 pt row > 300 pt budget, still advances strictly by 1 row (96..100).
    let shown = std::mem::take(&mut v.shown);
    v.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v.shown = shown;
    assert_eq!(v.range, 96..100);
    assert!(v.has_deferred_overscan_fill());
    assert!(v.needs_window(0.0, true));
    assert_eq!(v.unfilled(0.0, true), 1);
    v.commit_mounted();

    // Frame 3 (PinnedFill): advances to 95..100 and settles.
    let shown = std::mem::take(&mut v.shown);
    v.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v.shown = shown;
    assert_eq!(v.range, 95..100);
    assert!(!v.has_deferred_overscan_fill());
    assert!(!v.needs_window(0.0, true));
    assert_eq!(v.unfilled(0.0, true), 0);
}

#[test]
fn pinned_fill_prospective_budget_stops_before_giant_row_and_tiny_viewport_uses_min_budget() {
    // 1) Prospective budget check: viewport 600 pt -> budget 300 pt.
    //    Rows 95..100 are 280 pt, row 94 is 1500 pt. Frame 1 mounts visible (97..100) + guard (96).
    //    Frame 2 mounts row 95 (280 pt) and must stop before row 94 (280 + 1500 > 300) instead
    //    of mounting both in one frame; Frame 3 mounts row 94 (>= 1 row/frame guarantee).
    let mut v = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    v.set_estimate(280.0);
    v.set_overscan(clamp_virtual_overscan(2.0, 1.75));
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    v.set_height("r94", 1500.0);

    let empty = HashSet::default();
    v.select_with(0.0, true, SelectBudget::PinnedFirst(&empty), true);
    assert_eq!(v.range, 96..100);
    assert!(v.has_deferred_overscan_fill());
    v.commit_mounted();

    let shown = std::mem::take(&mut v.shown);
    v.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v.shown = shown;
    assert_eq!(v.range, 95..100, "280 pt row followed by 1500 pt row must stop before the 1500 pt row");
    assert!(v.has_deferred_overscan_fill());
    v.commit_mounted();

    let shown = std::mem::take(&mut v.shown);
    v.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v.shown = shown;
    assert_eq!(v.range, 94..100, "giant row still mounts solo on the next frame");
    v.commit_mounted();
    assert!(!v.has_deferred_overscan_fill());
    assert_eq!(v.unfilled(0.0, true), 0);

    // 2) Tiny viewport (40 pt) with 20 pt rows keeps the 32-row floor (68..100 = 640 pt) and
    //    uses PINNED_FILL_MIN_BUDGET_PX (150 pt -> 7 rows/frame) so all 29 deferred rows finish
    //    in 5 frames (well within FILL_FRAMES = 12).
    let mut tiny = VirtualList { viewport: 40.0, indexed: true, ..Default::default() };
    tiny.set_estimate(20.0);
    tiny.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    tiny.select_with(0.0, true, SelectBudget::PinnedFirst(&empty), true);
    assert_eq!(tiny.range, 97..100);
    tiny.commit_mounted();

    let mut frames = 0usize;
    while tiny.has_deferred_overscan_fill() {
        let shown = std::mem::take(&mut tiny.shown);
        tiny.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
        tiny.shown = shown;
        tiny.commit_mounted();
        frames += 1;
        assert!(frames <= 8, "tiny viewport must finish within 8 frames, stuck at {:?}", tiny.range);
    }
    assert_eq!(tiny.range, 68..100);
    assert_eq!(frames, 5, "29 deferred 20 pt rows fill at 7/frame (7+7+7+7+1) across 5 frames");
}

#[test]
fn pinned_fill_rearms_when_final_batch_measures_shorter_than_estimate() {
    // Viewport 300 pt, estimate 110 pt, default overscan (max_px = 1200 pt):
    // pre-layout target window is 90..100 (10 * 110 = 1100 pt; 11 * 110 = 1210 > 1200).
    let mut v = VirtualList { viewport: 300.0, indexed: true, ..Default::default() };
    v.set_estimate(110.0);
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);

    // Pretend earlier frames already mounted 91..100; this final batch mounts row 90.
    v.range = 91..100;
    v.commit_mounted();
    let shown = std::mem::take(&mut v.shown);
    v.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v.shown = shown;
    assert_eq!(v.range, 90..100);
    assert!(!v.has_deferred_overscan_fill(), "before layout, 90..100 fills the estimated window");

    // Layout measures row 90 shorter (80 pt instead of 110 pt): 90..100 is now 1070 pt, so row 89
    // (1070 + 110 = 1180 <= 1200 pt) now fits under pinned_window_start.
    v.set_height("r90", 80.0);
    assert_eq!(v.unfilled(0.0, true), 1);
    assert!(v.has_deferred_overscan_fill(), "Verifying state detects newly unfilled row immediately");
    assert!(v.needs_window(0.0, true));

    // commit_mounted() re-arms OverscanFill::Deferred so the next frame mounts row 89.
    v.commit_mounted();
    assert_eq!(v.overscan_fill(), OverscanFill::Deferred { pinned: true });
    assert!(v.has_deferred_overscan_fill());
    assert!(v.needs_window(0.0, true));

    let shown = std::mem::take(&mut v.shown);
    v.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v.shown = shown;
    assert_eq!(v.range, 89..100);
    v.set_height("r89", 110.0);
    v.commit_mounted();
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);
    assert!(!v.has_deferred_overscan_fill());
    assert!(!v.needs_window(0.0, true));
    assert_eq!(v.unfilled(0.0, true), 0);
}

#[test]
fn scroll_budget_paces_covered_overscan_refill_and_bursts_when_uncovered() {
    // 1) Covered proactive scroll refill driven strictly by production `needs_window`:
    //    600 pt viewport, 60 pt rows (10 visible rows/vp). Mounted 42..68 at offset 3000;
    //    scrolling down 360 pt (offset 3360, visible 56..66) leaves 120 pt (>= 105 pt buffer_floor)
    //    ahead while crossing INDEXED_EDGE (0.35 vp = 210 pt). Paced budget (0.15 * 600 = 90 pt)
    //    mounts 1 row/frame across 2 `needs_window` frames instead of bursting all 6 rows at once.
    let mut v = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    v.set_estimate(60.0);
    v.set_keys((0..200).map(|i| format!("r{i}")).collect(), 0, None);
    v.select(3000.0, false, None);
    assert_eq!(v.range, 42..68);
    v.commit_mounted();

    let offset = 3360.0;
    assert!(!v.viewport_uncovered(offset, false));
    let mut paced_ends = Vec::new();
    while v.needs_window(offset, false) {
        let shown = std::mem::take(&mut v.shown);
        v.select_with(offset, false, SelectBudget::Scroll(&shown), true);
        v.shown = shown;
        paced_ends.push(v.range.end);
        v.commit_mounted();
        assert!(paced_ends.len() <= 6, "covered refill must clear needs_window promptly");
    }
    assert_eq!(paced_ends, vec![69, 70], "covered refill paces 1 row/frame while needs_window holds");

    // 2) Uncovered jump: jumping to offset 7200 (visible 120..130) sets viewport_uncovered = true,
    //    so Scroll bursts to full INDEXED_BUDGET (0.5 vp = 300 pt = 5 rows shared) with zero blanking.
    let jump = 7200.0;
    assert!(v.viewport_uncovered(jump, false));
    let shown = std::mem::take(&mut v.shown);
    v.select_with(jump, false, SelectBudget::Scroll(&shown), true);
    v.shown = shown;
    assert_eq!(v.range, 115..130, "uncovered jump bursts visible + 0.5 vp shared");
    assert!(!v.viewport_uncovered(jump, false));

    // 3) Rekeyed/replaced list (range covers viewport, empty shown) also bursts full INDEXED_BUDGET.
    v.range = 100..150;
    let empty = HashSet::default();
    v.select_with(jump, false, SelectBudget::Scroll(&empty), true);
    assert_eq!(v.range, 115..130, "empty shown triggers full uncovered burst");

    // 4) Realistic row heights (30, 50, 60, 80 pt in a 600 pt viewport) after an uncovered jump
    //    burst up to a 1.0 vp buffer and then pace at 0.15 vp/frame, always clearing `needs_window`
    //    strictly within `FILL_FRAMES = 12` without stalling on a resume timer.
    for row_h in [30.0f32, 50.0, 60.0, 80.0] {
        let mut list = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
        list.set_estimate(row_h);
        list.set_keys((0..500).map(|i| format!("row-{i}")).collect(), 0, None);
        let jump_off = f64::from(row_h) * 200.0;
        let mut frames = 0usize;
        while frames == 0 || list.needs_window(jump_off, false) {
            let (prev_start, prev_end) = (list.range.start, list.range.end);
            let shown = std::mem::take(&mut list.shown);
            list.select_with(jump_off, false, SelectBudget::Scroll(&shown), true);
            list.shown = shown;
            list.commit_mounted();
            frames += 1;
            assert!(!list.viewport_uncovered(jump_off, false), "row_h={row_h} frame {frames}: zero blanking");
            if frames > 1 {
                assert!(list.range.start < prev_start || list.range.end > prev_end, "forward progress");
            }
            assert!(
                frames < 12,
                "row_h={row_h}: jump fill must clear needs_window within FILL_FRAMES (12), stuck at {:?}",
                list.range
            );
        }
        assert!(!list.needs_window(jump_off, false), "row_h={row_h} settled cleanly in {frames} frames");
    }
}

#[test]
fn unpinned_first_settle_mounts_visible_plus_guard_and_scroll_fills_overscan() {
    let empty = HashSet::default();
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, false, false, true, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::UnpinnedFirst(_),
    ));
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, false, true, true, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::None,
    ));
    // Lazy allows UnpinnedFirst even with no_anchor (e.g. filterable lists); Eager always returns None.
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, false, true, true, true, false, true, false, VirtualFill::Lazy, &empty),
        SelectBudget::UnpinnedFirst(_),
    ));
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, false, false, true, true, false, true, false, VirtualFill::Eager, &empty),
        SelectBudget::None,
    ));
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, false, false, true, true, false, false, false, VirtualFill::Budgeted, &empty),
        SelectBudget::None,
    ));
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, false, false, true, true, false, false, true, VirtualFill::Budgeted, &empty),
        SelectBudget::Scroll(_),
    ));
    // Fresh unpinned Commit::Instant / Commit::Unprompted (!lands) also uses UnpinnedFirst.
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, false, false, false, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::UnpinnedFirst(_),
    ));
    // Early Pass::Retry on a fresh unpinned window stays viewport-first instead of falling back
    // to SelectBudget::None (full 2.0x overscan), while non-fresh retries and late retries widen.
    assert!(matches!(
        SelectBudget::for_window(true, false, true, false, false, false, false, false, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::UnpinnedFirst(_),
    ));
    assert!(matches!(
        SelectBudget::for_window(true, false, true, false, false, false, false, false, true, false, false, false, VirtualFill::Budgeted, &empty),
        SelectBudget::None,
    ));
    assert!(matches!(
        SelectBudget::for_window(true, false, false, false, false, false, false, false, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::None,
    ));
    // Fresh pinned windows use PinnedFirst even when !lands (including early fresh retries).
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, false, true, false, false, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::PinnedFirst(_),
    ));
    assert!(matches!(
        SelectBudget::for_window(true, false, true, false, false, true, false, false, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::PinnedFirst(_),
    ));
    assert!(matches!(
        SelectBudget::for_window(true, false, true, false, false, true, false, true, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::PinnedFirst(_),
    ));
    // Viewport-resize rebuilds on an already-mounted list mount the full window immediately
    // instead of pacing as Scroll, while fresh mounts during a resize stay viewport-first.
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, true, false, false, false, true, false, false, false, VirtualFill::Budgeted, &empty),
        SelectBudget::None,
    ));
    assert!(matches!(
        SelectBudget::for_window(true, true, false, false, true, false, false, false, true, false, true, false, VirtualFill::Budgeted, &empty),
        SelectBudget::UnpinnedFirst(_),
    ));

    // 100 rows * 30 pt = 3000 pt, viewport 300 pt, overscan 0.5 vp with edge 0.0 (proving
    // OverscanFill::Deferred still wakes Frame 1 even when edge == 0.0).
    let mut v = VirtualList { viewport: 300.0, indexed: true, ..Default::default() };
    v.set_estimate(30.0);
    v.set_overscan(Some((0.5, 0.0)));
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
    let offset = 1200.0;

    // Frame 0 (UnpinnedFirst): mounts 10 visible rows (40..50) + 1 shared guard row (39..50),
    // arming OverscanFill::Deferred.
    v.select_with(offset, false, SelectBudget::UnpinnedFirst(&empty), true);
    v.commit_mounted();
    assert_eq!(v.range, 39..50, "Frame 0 mounts visible + 1 shared guard row");
    assert_eq!(v.overscan_fill(), OverscanFill::Deferred { pinned: false });
    assert!(v.has_deferred_overscan_fill());
    assert!(!v.viewport_uncovered(offset, false), "100% of visible viewport covered on Frame 0");
    assert!(v.needs_window(offset, false), "deferred overscan wakes virtual_fill even with edge == 0.0");
    assert_eq!(v.unfilled(offset, false), 9, "4 rows above + 5 rows below remain unfilled");

    // Frame 1 (Scroll via Remount): hydrates ±0.5 vp overscan -> 35..55 and settles cleanly.
    let shown = std::mem::take(&mut v.shown);
    v.select_with(offset, false, SelectBudget::Scroll(&shown), true);
    v.shown = shown;
    v.commit_mounted();
    assert_eq!(v.range, 35..55, "Frame 1 hydrates full ±0.5 vp overscan");
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);
    assert!(!v.has_deferred_overscan_fill());
    assert!(!v.needs_window(offset, false), "list settles idle after Frame 1");
    assert_eq!(v.unfilled(offset, false), 0);
}

#[test]
fn large_custom_overscan_covered_jump_burst_recovers_within_fill_budget() {
    // Viewport 200 pt, 20 pt rows (10 rows/vp), custom (8.0, 7.5) overscan (80 rows/side).
    let mut v = VirtualList { viewport: 200.0, indexed: true, ..Default::default() };
    v.set_estimate(20.0);
    v.set_overscan(clamp_virtual_overscan(8.0, 7.5));
    v.set_keys((0..1000).map(|i| format!("r{i}")).collect(), 0, None);
    v.select(0.0, false, None);
    v.commit_mounted();
    assert_eq!(v.range, 0..90);
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);

    // Covered 7.5-viewport jump: visible rows 75..85 stay inside 0..90 (`!viewport_uncovered`),
    // while trailing buffer falls to 0.5 vp < buffer_floor (1.0 vp). `low_buffer` must keep
    // burst recovery active in `scroll_fill` so full 8.0 vp overscan completes well inside
    // `FILL_FRAMES` (12).
    let jump = 7.5 * 200.0;
    assert!(!v.viewport_uncovered(jump, false));
    assert!(v.needs_window(jump, false));

    let mut passes = 0usize;
    while v.needs_window(jump, false) {
        let shown = std::mem::take(&mut v.shown);
        v.select_with(jump, false, SelectBudget::Scroll(&shown), true);
        v.shown = shown;
        v.commit_mounted();
        passes += 1;
        if passes == 1 {
            assert_eq!(
                v.overscan_fill(),
                OverscanFill::Deferred { pinned: false },
                "covered low-buffer jump under throttled (8.0, 7.5) overscan must arm Deferred",
            );
        }
        assert!(passes <= 12, "covered (8.0, 7.5) burst recovery must finish in <= 12 passes, stuck at {:?}", v.range);
    }
    assert!(passes <= 6, "covered 7.5-vp jump should converge in <= 6 passes, took {passes}");
    assert_eq!(v.range, 0..165);
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);
    assert!(!v.has_deferred_overscan_fill());
    assert!(!v.needs_window(jump, false));
}

#[test]
fn exact_stride_scroll_settles_small_overscan_in_one_pass_and_keeps_large_jumps_budgeted() {
    // Known-height indexed list (`virtual_row_heights`): 80 strips * 480 pt in a 720 pt viewport
    // with `(0.6, 0.25)` overscan -> 1 unmounted offscreen strip (480 pt <= 0.75 vp = 540 pt),
    // so `SelectBudget::Scroll` settles `OverscanFill::Settled` in one pass to unlock `PoseOnly`.
    let mut v = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    v.set_estimate(480.0);
    v.set_overscan(Some((0.6, 0.25)));
    v.set_keys((0..80).map(|i| format!("ms-{i}")).collect(), 0, None);
    v.set_known_heights(false, |_| Some(480.0));
    v.select(0.0, false, None);
    v.commit_mounted();
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);

    let step_offset = 600.0;
    assert!(v.fits_instant_pose_overscan(step_offset, false));
    assert!(!v.fits_instant_pose_overscan(step_offset, true), "pinned lists stay excluded");
    let shown = std::mem::take(&mut v.shown);
    v.select_with(step_offset, false, SelectBudget::Scroll(&shown), true);
    v.shown = shown;
    assert_eq!(v.overscan_fill(), OverscanFill::Settled, "exact known heights settle directly before layout");
    v.commit_mounted();
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);
    assert!(!v.has_deferred_overscan_fill());
    assert!(!v.needs_window(step_offset, false));

    // Unmeasured virtual grid (`grid_cols > 0`) enters `Verifying` pre-layout and settles in
    // `commit_mounted` when measured row heights match estimates (2 offscreen rows = 524 <= 540 pt).
    let mut grid = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    grid.set_estimate(262.0);
    grid.set_grid_cols(5);
    grid.set_overscan(Some((0.6, 0.25)));
    grid.set_keys((0..1_000).map(|i| format!("u-{i}")).collect(), 0, None);
    grid.select(0.0, false, None);
    grid.commit_mounted();
    let grid_step = 480.0;
    assert!(grid.fits_instant_pose_overscan(grid_step, false));
    let shown = std::mem::take(&mut grid.shown);
    grid.select_with(grid_step, false, SelectBudget::Scroll(&shown), true);
    grid.shown = shown;
    assert!(
        matches!(grid.overscan_fill(), OverscanFill::Verifying { pinned: false, .. }),
        "unmeasured grid rows must verify post-layout instead of settling early",
    );
    grid.commit_mounted();
    assert_eq!(grid.overscan_fill(), OverscanFill::Settled);
    assert!(!grid.has_deferred_overscan_fill());

    // Partially known heights: if a newly mounted estimated row shrinks during layout so another
    // row now fits in the target overscan, `Verifying` catches it and re-arms `Deferred`.
    let mut partial = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    partial.set_estimate(480.0);
    partial.set_overscan(Some((0.6, 0.25)));
    partial.set_keys((0..80).map(|i| format!("p-{i}")).collect(), 0, None);
    partial.set_known_heights(false, |i| (i < 2).then_some(480.0));
    partial.select(0.0, false, None);
    partial.commit_mounted();
    let shown = std::mem::take(&mut partial.shown);
    partial.select_with(step_offset, false, SelectBudget::Scroll(&shown), true);
    partial.shown = shown;
    assert!(matches!(partial.overscan_fill(), OverscanFill::Verifying { pinned: false, .. }));
    partial.set_height("p-3", 80.0);
    partial.commit_mounted();
    assert_eq!(
        partial.overscan_fill(),
        OverscanFill::Deferred { pinned: false },
        "post-layout shrink on partially known list must re-arm Deferred",
    );

    // Dense known-height jump requiring > MAX_INSTANT_POSE_ROWS (12) unmounted rows stays budgeted.
    let mut dense = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    dense.set_estimate(30.0);
    dense.set_overscan(Some((2.0, 0.5)));
    dense.set_keys((0..500).map(|i| format!("d-{i}")).collect(), 0, None);
    dense.set_known_heights(false, |_| Some(30.0));
    dense.select(0.0, false, None);
    dense.commit_mounted();
    let big_jump = 6_000.0;
    assert!(!dense.fits_instant_pose_overscan(big_jump, false));
    let shown = std::mem::take(&mut dense.shown);
    dense.select_with(big_jump, false, SelectBudget::Scroll(&shown), true);
    dense.shown = shown;
    dense.commit_mounted();
    assert_eq!(dense.overscan_fill(), OverscanFill::Deferred { pinned: false });
}

#[test]
fn unpinned_first_settles_small_exact_height_and_grid_lists_on_frame0() {
    let empty = HashSet::default();

    // 1) Small exact-height list (3 strips * 480 pt in a 720 pt viewport with (0.6, 0.25) overscan:
    //    1 offscreen strip = 480 <= 540 pt) settles directly on Frame 0 without VIRTUAL_FILL.
    let mut exact = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    exact.set_estimate(480.0);
    exact.set_overscan(Some((0.6, 0.25)));
    exact.set_keys((0..80).map(|i| format!("ms-{i}")).collect(), 0, None);
    exact.set_known_heights(false, |_| Some(480.0));
    exact.select_with(0.0, false, SelectBudget::UnpinnedFirst(&empty), true);
    assert_eq!(exact.range, 0..3);
    assert_eq!(exact.overscan_fill(), OverscanFill::Settled);
    exact.commit_mounted();
    assert_eq!(exact.overscan_fill(), OverscanFill::Settled);
    assert!(!exact.has_deferred_overscan_fill());
    assert!(!exact.needs_window(0.0, false));

    // 2) Small fixed-column virtual grid (5 rows, 2 offscreen = 524 <= 540 pt) verifies on Frame 0
    //    and settles in commit_mounted when measured heights match estimates.
    let mut grid = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    grid.set_estimate(248.0);
    grid.set_gap(14.0);
    grid.set_grid_cols(5);
    grid.set_overscan(Some((0.6, 0.25)));
    grid.set_keys((0..500).map(|i| format!("u-{i}")).collect(), 0, None);
    grid.select_with(0.0, false, SelectBudget::UnpinnedFirst(&empty), true);
    assert_eq!(grid.mounted_row_range(), 0..5);
    assert_eq!(grid.range, 0..25);
    assert!(matches!(grid.overscan_fill(), OverscanFill::Verifying { pinned: false, .. }));
    grid.commit_mounted();
    assert_eq!(grid.overscan_fill(), OverscanFill::Settled);
    assert!(!grid.has_deferred_overscan_fill());
    assert!(!grid.needs_window(0.0, false));

    // 3) Lazy fill mode, unmeasured non-grid lists, and large (> MAX_INSTANT_POSE_ROWS) exact
    //    windows stay budgeted on Frame 0.
    let mut lazy = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    lazy.set_estimate(480.0);
    lazy.set_overscan(Some((2.0, 0.5)));
    lazy.fill_mode = VirtualFill::Lazy;
    lazy.set_keys((0..80).map(|i| format!("lz-{i}")).collect(), 0, None);
    lazy.set_known_heights(false, |_| Some(480.0));
    lazy.select_with(0.0, false, SelectBudget::UnpinnedFirst(&empty), true);
    assert_eq!(lazy.overscan_fill(), OverscanFill::Deferred { pinned: false });

    let mut unmeasured = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    unmeasured.set_estimate(480.0);
    unmeasured.set_overscan(Some((2.0, 0.5)));
    unmeasured.set_keys((0..80).map(|i| format!("um-{i}")).collect(), 0, None);
    unmeasured.select_with(0.0, false, SelectBudget::UnpinnedFirst(&empty), true);
    assert_eq!(unmeasured.overscan_fill(), OverscanFill::Deferred { pinned: false });

    let mut dense = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    dense.set_estimate(30.0);
    dense.set_overscan(Some((2.0, 0.5)));
    dense.set_keys((0..500).map(|i| format!("dn-{i}")).collect(), 0, None);
    dense.set_known_heights(false, |_| Some(30.0));
    dense.select_with(0.0, false, SelectBudget::UnpinnedFirst(&empty), true);
    assert_eq!(dense.overscan_fill(), OverscanFill::Deferred { pinned: false });
}

#[test]
fn lazy_overscan_promotion_on_stationary_commit_keeps_mounted_bounded_without_idle_fill() {
    let empty = HashSet::default();
    assert!(matches!(
        SelectBudget::for_window(
            true, true, false, false, false, false, false, true, true, false, false, false,
            VirtualFill::Lazy, &empty
        ),
        SelectBudget::LazyStationary(_)
    ));
    // Fresh/replacement commits (fresh_window = true) still return UnpinnedFirst (preserving guard).
    assert!(matches!(
        SelectBudget::for_window(
            true, true, false, false, false, false, false, true, true, false, true, false,
            VirtualFill::Lazy, &empty
        ),
        SelectBudget::UnpinnedFirst(_)
    ));
    assert!(matches!(
        SelectBudget::for_window(
            true, true, false, false, false, false, false, true, true, false, false, true,
            VirtualFill::Lazy, &empty
        ),
        SelectBudget::Scroll(_)
    ));

    // Stationary Lazy promotion with already-visible rows keeps budget at 0 px (no extra offscreen mount).
    let mut lazy = VirtualList { viewport: 720.0, indexed: true, fill_mode: VirtualFill::Lazy, ..Default::default() };
    lazy.set_estimate(248.0);
    lazy.set_overscan(Some((2.0, 0.5)));
    lazy.set_keys((0..80).map(|i| format!("lz-{i}")).collect(), 0, None);
    lazy.set_known_heights(false, |_| Some(248.0));
    let mut shown: HashSet<RowKey> = HashSet::default();
    for i in 0..3 { shown.insert(RowKey::from(format!("lz-{i}"))); }
    lazy.select_with(0.0, false, SelectBudget::LazyStationary(&shown), true);
    assert_eq!(lazy.range, 0..3, "stationary Lazy promotion must not mount offscreen guard rows");
    lazy.select_with(0.0, false, SelectBudget::UnpinnedFirst(&shown), true);
    assert!(lazy.range.end >= 4, "fresh/replacement Lazy UnpinnedFirst must keep guard row");

    // Rebase omissions decouple giant trailing spacers from leading layout_origin.
    let mut tall = VirtualList {
        sole_scroll_child: true,
        before_f64: 0.0,
        after_f64: 200_000.0,
        ..Default::default()
    };
    tall.set_estimate(480.0);
    tall.set_keys((0..500).map(|i| format!("t-{i}")).collect(), 0, None);
    assert_eq!(tall.rebase_omissions(), (0.0, 200_000.0));
    tall.before_f64 = 150_000.0;
    assert_eq!(tall.rebase_omissions(), (150_000.0, 200_000.0));
}

#[test]
fn adaptive_velocity_overscan_shifts_leading_and_never_oscillates_trailing() {
    let mut v = VirtualList { viewport: 200.0, indexed: true, ..Default::default() };
    v.set_estimate(20.0);
    v.set_keys((0..500).map(|i| format!("r{i}")).collect(), 0, None);
    let offset = 4_000.0;

    // Stationary and at-threshold velocities remain symmetric (0.75, 0.75).
    assert_eq!(v.overscan_bounds(offset), (offset - 150.0, offset + 350.0));
    let gen0 = v.layout_gen();
    v.set_scroll_vel(500.0);
    assert_eq!(v.overscan_bounds(offset), (offset - 150.0, offset + 350.0));
    assert_eq!(v.layout_gen(), gen0, "sub-threshold velocity does not bump layout_gen");

    // Fast forward (> 2.5 * vp/s): trailing 0.25 vp (50 pt), leading 1.0 vp (200 pt).
    v.set_scroll_vel(520.0);
    assert_eq!(v.overscan_bounds(offset), (offset - 50.0, offset + 400.0));
    assert_ne!(v.layout_gen(), gen0);
    v.select(offset, false, None);
    assert!(!v.needs_window(offset, false), "trailing edge must not immediately oscillate");

    // Fast backward (< -2.5 * vp/s): leading 1.0 vp above, trailing 0.25 vp below.
    v.set_scroll_vel(-520.0);
    assert_eq!(v.overscan_bounds(offset), (offset - 200.0, offset + 250.0));
    v.select(offset, false, None);
    assert!(!v.needs_window(offset, false));

    // Non-finite velocity and zero reset back to symmetric default overscan.
    v.set_scroll_vel(f32::NAN);
    assert_eq!(v.overscan_bounds(offset), (offset - 150.0, offset + 350.0));
    v.set_scroll_vel(0.0);

    // idle_overscan_covered reports true once visible + 0.5 vp (100 pt -> 195..215) is mounted.
    v.place(200..210);
    assert!(!v.idle_overscan_covered(offset, false));
    v.place(195..215);
    assert!(v.idle_overscan_covered(offset, false));
    assert!(!v.idle_overscan_covered(offset, true), "pinned lists bypass lazy idle tail");

    // Explicit overscan_override disables velocity shift; idle tail applies only when > 0.5 vp.
    v.set_overscan(clamp_virtual_overscan(0.5, 0.25));
    v.set_scroll_vel(2_000.0);
    assert_eq!(v.overscan_bounds(offset), (offset - 100.0, offset + 300.0));
    assert!(!v.idle_overscan_covered(offset, false));
    v.set_overscan(clamp_virtual_overscan(0.75, 0.25));
    assert!(v.idle_overscan_covered(offset, false));
    assert!(!v.idle_overscan_covered(offset, true));
    v.overscan_override = Some((f32::NAN, 0.0));
    assert!(!v.idle_overscan_covered(offset, false));
    v.place(200..210);
    v.set_overscan(clamp_virtual_overscan(0.75, 0.25));
    assert!(!v.idle_overscan_covered(offset, false));
}

#[test]
fn instant_pose_span_cap_defers_tall_rows_and_allows_small_rows() {
    let empty = HashSet::default();
    let mut tall = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    tall.set_estimate(400.0);
    tall.set_overscan(Some((2.0, 0.5)));
    tall.set_keys((0..30).map(|i| format!("t-{i}")).collect(), 0, None);
    tall.set_known_heights(false, |_| Some(400.0));
    tall.select_with(0.0, false, SelectBudget::UnpinnedFirst(&empty), true);
    assert_eq!(tall.range, 0..3);
    assert_eq!(tall.overscan_fill(), OverscanFill::Deferred { pinned: false });
    tall.commit_mounted();
    let jump = 4_000.0;
    assert!(!tall.fits_instant_pose_overscan(jump, false));
    let shown = std::mem::take(&mut tall.shown);
    tall.select_with(jump, false, SelectBudget::Scroll(&shown), true);
    assert_eq!((tall.range.clone(), tall.overscan_fill()), (9..12, OverscanFill::Deferred { pinned: false }));
    tall.select_with(jump, false, SelectBudget::InstantPose(&shown), true);
    assert_eq!((tall.range.clone(), tall.overscan_fill()), (9..12, OverscanFill::Deferred { pinned: false }));
    tall.shown = shown;

    let mut small = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    small.set_estimate(40.0);
    small.set_overscan(Some((0.75, 0.25)));
    small.set_keys((0..100).map(|i| format!("s-{i}")).collect(), 0, None);
    small.set_known_heights(false, |_| Some(40.0));
    small.select(0.0, false, None);
    small.commit_mounted();
    assert!(small.fits_instant_pose_overscan(200.0, false));
    let shown = std::mem::take(&mut small.shown);
    small.select_with(200.0, false, SelectBudget::Scroll(&shown), true);
    assert_eq!((small.range.clone(), small.overscan_fill()), (0..37, OverscanFill::Settled));
    small.place(0..32);
    small.select_with(200.0, false, SelectBudget::InstantPose(&shown), true);
    assert_eq!((small.range.clone(), small.overscan_fill()), (0..37, OverscanFill::Settled));
    small.shown = shown;

    let mut short = VirtualList { viewport: 300.0, indexed: true, ..Default::default() };
    short.set_estimate(40.0);
    short.set_overscan(Some((0.75, 0.25)));
    short.set_keys((0..10).map(|i| format!("k-{i}")).collect(), 0, None);
    short.set_known_heights(false, |_| Some(40.0));
    short.select_with(0.0, false, SelectBudget::UnpinnedFirst(&empty), true);
    assert_eq!((short.range.clone(), short.overscan_fill()), (0..10, OverscanFill::Settled));
}

#[test]
fn select_budgeted_shares_budget_across_sides_and_guarantees_progress() {
    let empty = HashSet::default();
    let mut v = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    v.set_estimate(60.0);
    v.set_keys((0..200).map(|i| format!("r{i}")).collect(), 0, None);
    let jump = 7_200.0;
    v.select_with(jump, false, SelectBudget::Scroll(&empty), true);
    assert_eq!(v.range, 115..130);
    v.last_scroll_vel = 200.0;
    v.select_with(jump, false, SelectBudget::Scroll(&empty), true);
    assert_eq!(v.range, 120..135);
    v.last_scroll_vel = 0.0;
    v.place(120..130);
    let shown: HashSet<RowKey> = (112..118).chain(120..130).map(|i| RowKey::from(format!("r{i}"))).collect();
    v.select_with(jump, false, SelectBudget::Scroll(&shown), true);
    assert_eq!(v.range, 112..133);

    let mut tall = VirtualList { viewport: 400.0, indexed: true, ..Default::default() };
    tall.set_estimate(300.0);
    tall.set_overscan(Some((1.0, 0.25)));
    tall.set_keys((0..30).map(|i| format!("t{i}")).collect(), 0, None);
    tall.select_with(3_000.0, false, SelectBudget::Scroll(&empty), true);
    assert_eq!(tall.range, 9..12);
    tall.set_scroll_vel(100.0);
    tall.select_with(3_000.0, false, SelectBudget::Scroll(&empty), true);
    assert_eq!(tall.range, 10..13);
    // NaN offset and unsanitized negative raw gap must fail closed.
    tall.nested = true;
    tall.passed = true;
    assert!(!tall.fits_instant_pose_overscan(f64::NAN, false));
    tall.gap = -290.0;
    assert!(!tall.fits_instant_pose_overscan(3_000.0, false));
}
