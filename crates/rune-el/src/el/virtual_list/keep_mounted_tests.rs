use super::*;

fn make_list(count: usize, cap: u32, overscan: Option<(f32, f32)>) -> VirtualList {
    let mut v = VirtualList {
        viewport: 800.0,
        indexed: true,
        fill_mode: VirtualFill::Lazy,
        ..Default::default()
    };
    v.set_estimate(80.0);
    v.set_keys((0..count).map(|i| format!("r{i}")).collect(), 0, None);
    v.set_overscan(overscan);
    v.set_keep_mounted_up_to(cap);
    v
}

#[test]
fn keep_mounted_up_to_zero_preserves_default_overscan_behavior() {
    let mut v_zero = make_list(200, 0, clamp_virtual_overscan(0.0, 0.0));
    assert!(!v_zero.keeps_all_mounted());
    v_zero.select_with(0.0, false, SelectBudget::None, true);
    assert_eq!(v_zero.range, 0..10);
    assert_eq!(v_zero.visible_range(0.0, false), 0..10);

    // Default (0.75, 0.35) overscan on 800 px viewport with 80 px rows mounts 0..18 at offset 0.
    let mut v_def = make_list(200, 0, None);
    assert!(!v_def.keeps_all_mounted());
    v_def.select_with(0.0, false, SelectBudget::None, true);
    assert_eq!(v_def.range, 0..18);
    assert_eq!(v_def.visible_range(0.0, false), 0..10);
}

#[test]
fn keep_mounted_up_to_mounts_all_within_cap_while_visible_range_stays_viewport_only() {
    let shown = HashSet::default();
    let budgets = [
        SelectBudget::None,
        SelectBudget::UnpinnedFirst(&shown),
        SelectBudget::PinnedFirst(&shown),
        SelectBudget::Scroll(&shown),
        SelectBudget::LazyStationary(&shown),
        SelectBudget::PinnedFill(&shown),
        SelectBudget::InstantPose(&shown),
    ];
    for pinned in [false, true] {
        for budget in budgets {
            let mut v = make_list(200, 200, clamp_virtual_overscan(0.0, 0.0));
            assert!(v.keeps_all_mounted());
            assert!(v.needs_window(0.0, pinned));
            v.select_with(0.0, pinned, budget, true);
            assert_eq!(v.range, 0..200, "all 200 rows must mount (pinned={pinned})");
            assert_eq!(v.overscan_fill(), OverscanFill::Settled);
            assert!(!v.has_deferred_overscan_fill());
            assert!(!v.needs_window(0.0, pinned));
            assert!(!v.needs_window(4000.0, false));
            assert_eq!(v.unfilled(0.0, pinned), 0);
            assert_eq!(v.spare(4000.0, false), 0.0);
            assert_eq!(v.before, 0.0);
            assert_eq!(v.after, 0.0);
            assert_eq!(v.visible_range(0.0, false), 0..10);
            assert_eq!(v.visible_range(4000.0, false), 50..60);
            assert_eq!(v.visible_range(0.0, true), 190..200);
            assert_eq!(
                v.visible_rows_with_inset(0.0, false, 0.0, 0.0).overlapping,
                0..10
            );
            assert_eq!(
                v.visible_rows_with_inset(4000.0, false, 0.0, 0.0)
                    .overlapping,
                50..60
            );
        }
    }
}

#[test]
fn keep_mounted_up_to_falls_back_above_cap_and_updates_on_cap_toggle() {
    let mut v = make_list(201, 200, clamp_virtual_overscan(0.0, 0.0));
    assert!(!v.keeps_all_mounted());
    v.select_with(0.0, false, SelectBudget::None, true);
    assert_eq!(v.range, 0..10, "201 > 200 must revert to normal overscan");

    let mut v_def = make_list(201, 200, None);
    assert!(!v_def.keeps_all_mounted());
    v_def.select_with(0.0, false, SelectBudget::None, true);
    assert_eq!(
        v_def.range,
        0..18,
        "201 > 200 must revert to default 0.75x overscan"
    );

    // Raising cap from 200 to 201 bumps layout_gen, marks needs_window (even when pinned at tail),
    // and mounts all rows on the next selection.
    v.select_with(0.0, true, SelectBudget::None, true);
    assert_eq!(v.range, 191..201);
    let gen0 = v.layout_gen();
    assert!(!v.set_keep_mounted_up_to(200));
    assert_eq!(v.layout_gen(), gen0);
    assert!(v.set_keep_mounted_up_to(201));
    assert_ne!(v.layout_gen(), gen0);
    assert!(v.needs_mounted_window(0.0, true));
    v.select_with(0.0, true, SelectBudget::None, true);
    assert_eq!(v.range, 0..201);
    assert_eq!(v.visible_range(0.0, true), 191..201);

    // Disabling cap reverts cleanly back to overscan.
    assert!(v.set_keep_mounted_up_to(0));
    v.select_with(4000.0, false, SelectBudget::None, true);
    assert_eq!(v.range, 50..60);

    // Appending one row past cap transitions smoothly back to overscan.
    let mut g = make_list(200, 200, clamp_virtual_overscan(0.0, 0.0));
    g.select_with(0.0, false, SelectBudget::None, true);
    assert_eq!(g.range, 0..200);
    g.set_keys((0..201).map(|i| format!("r{i}")).collect(), 0, None);
    assert!(!g.keeps_all_mounted());
    g.select_with(0.0, false, SelectBudget::None, true);
    assert_eq!(g.range, 0..10);

    // Empty list within cap stays empty and settled.
    let mut empty = make_list(0, 200, clamp_virtual_overscan(0.0, 0.0));
    assert!(empty.keeps_all_mounted());
    empty.select_with(0.0, false, SelectBudget::None, true);
    assert_eq!(empty.range, 0..0);
    assert_eq!(empty.overscan_fill(), OverscanFill::Settled);
}

#[test]
fn keep_mounted_up_to_uses_logical_count_during_prefix_bootstrap_and_clamps_u32() {
    let mut v = make_list(12, 200, clamp_virtual_overscan(0.0, 0.0));
    v.prefix_bootstrap = Some(PrefixBootstrap {
        total_items: 300,
        tail_extent: 0.0,
        append_probes: None,
    });
    assert_eq!(v.logical_item_count(), 300);
    assert!(!v.keeps_all_mounted());
    let shown = HashSet::default();
    v.select_with(0.0, false, SelectBudget::UnpinnedFirst(&shown), true);
    assert_eq!(
        v.range,
        0..10,
        "prefix-bootstrapped 12/300 list above cap 200 must mount only the 10 visible rows"
    );
    assert!(!v.needs_mounted_window(0.0, false));

    let clamped = crate::el::col().virtual_keep_mounted_up_to(usize::MAX);
    assert_eq!(clamped.cold.virtual_keep_mounted_up_to, u32::MAX);
}
