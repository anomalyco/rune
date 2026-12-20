//! Tests for Frame-0 prefix bootstrap on fresh unpinned `offset == 0.0` virtual lists and grids.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use crate::el::virtual_rows::{FRAME0_PREFIX_THRESHOLD, frame0_prefix_cap};
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

#[test]
fn frame0_prefix_cap_covers_viewport_guard_and_grid_multiples() {
    assert_eq!(
        frame0_prefix_cap(FRAME0_PREFIX_THRESHOLD, 720.0, 2.0, 40.0, 0.0, 0),
        None
    );
    assert_eq!(frame0_prefix_cap(1000, 0.0, 2.0, 40.0, 0.0, 0), None);
    assert_eq!(frame0_prefix_cap(1000, 720.0, 2.0, 0.0, 0.0, 0), None);

    // 1D list: viewport 600 + 5% guard = 630; ceil(630 / 30) = 21; +2 guard rows = 23.
    assert_eq!(frame0_prefix_cap(1000, 600.0, 2.0, 30.0, 0.0, 0), Some(23));

    // 2D grid (shelf-bench Uniform geometry): 720 * 1.05 = 756; stride 262 -> 3 rows + 2 = 5 rows * 5 cols = 25.
    assert_eq!(
        frame0_prefix_cap(7300, 720.0, 2.0, 248.0, 14.0, 5),
        Some(25)
    );

    // Viewport taller than the whole list returns None (no truncation).
    assert_eq!(frame0_prefix_cap(300, 20_000.0, 2.0, 30.0, 0.0, 0), None);
}

#[test]
fn frame0_prefix_bootstrap_preserves_total_extent_and_hydrates_on_virtual_fill() {
    const COUNT: usize = 1000;
    const VIEW_H: f32 = 300.0;
    const ROW_H: f32 = 30.0;
    const GAP: f32 = 4.0;
    const EXPECTED_CONTENT_H: f64 = COUNT as f64 * ROW_H as f64 + (COUNT - 1) as f64 * GAP as f64;
    const EXPECTED_MAX: f64 = EXPECTED_CONTENT_H - VIEW_H as f64;

    struct ListApp {
        key_calls: Rc<Cell<usize>>,
    }

    fn view_1d(s: &ListApp, _: &mut Cx<ListApp>) -> El {
        let key_calls = Rc::clone(&s.key_calls);
        let list = col()
            .key("rows")
            .w_full()
            .gap(GAP)
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                move |_: &ListApp, i| {
                    key_calls.set(key_calls.get() + 1);
                    Cow::Owned(format!("r-{i}"))
                },
                |_: &ListApp, _| el().w_full().h(ROW_H).fill(Color::WHITE),
            );
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let key_calls = Rc::new(Cell::new(0usize));
    let mut rt = Runtime::new(
        ListApp {
            key_calls: Rc::clone(&key_calls),
        },
        view_1d,
        (320.0, VIEW_H),
        Env::new(true, 1.0),
    );
    let anim_f0 = rt.frame(0.0);
    let path = "vp/rows";
    let scroll_id = rt.core().tree.id_of_path("vp").expect("vp id");
    let max_f0 = rt.core().scroll.scrolls[&scroll_id].max;
    let extent_f0 = rt.core().commit.virtuals[path].extent();
    let keys_f0 = rt.core().commit.virtuals[path].keys.len();
    let logical_f0 = rt.core().commit.virtuals[path].logical_item_count();
    let deferred_f0 = rt.core().commit.virtuals[path].has_deferred_overscan_fill();

    assert_eq!(
        logical_f0, COUNT,
        "Frame 0 logical_item_count must preserve full count"
    );
    assert_eq!(
        extent_f0.to_bits(),
        EXPECTED_CONTENT_H.to_bits(),
        "Frame 0 VirtualList::extent() must match full 1000-row extent bit-for-bit",
    );

    assert!(
        keys_f0 < 64 && key_calls.get() < 64,
        "Frame 0 must collect only prefix keys, got keys={keys_f0} calls={}",
        key_calls.get(),
    );
    assert!(
        deferred_f0 && anim_f0,
        "Frame 0 must arm OverscanFill::Deferred and wake virtual_fill"
    );
    assert!(
        (max_f0 - EXPECTED_MAX).abs() < 1.0,
        "Frame 0 scroll max must match full 1000-row extent: got {max_f0}, expected {EXPECTED_MAX}",
    );

    let mut fill_frames = 0;
    while rt.frame(1.0 / 120.0) || rt.wake_deadline().is_some() {
        fill_frames += 1;
        assert!(fill_frames <= 30, "virtual_fill must settle promptly");
    }
    let max_settled = rt.core().scroll.scrolls[&scroll_id].max;
    assert_eq!(
        rt.core().commit.virtuals[path].extent().to_bits(),
        extent_f0.to_bits(),
        "settled VirtualList::extent() must match Frame 0 extent bit-for-bit",
    );
    let v_settled = &rt.core().commit.virtuals[path];
    assert!(
        v_settled.has_unhydrated_prefix() && v_settled.keys.len() < 64,
        "virtual_fill must keep unrequested tail keys unhydrated, got {}",
        v_settled.keys.len(),
    );
    assert_eq!(v_settled.logical_item_count(), COUNT);
    assert!(!v_settled.has_deferred_overscan_fill());
    assert!(
        (max_settled - max_f0).abs() < 1.0,
        "scrollbar proportion must stay stable across hydration: Frame 0={max_f0} settled={max_settled}",
    );

    // Also verify 2D `virtual_grid` (matching shelf-bench Uniform layout).
    const GRID_COUNT: usize = 1000;
    const GRID_COLS: usize = 5;
    const CARD_W: f32 = 100.0;
    const CARD_H: f32 = 100.0;
    const GRID_GAP: f32 = 10.0;
    const GRID_ROWS: usize = GRID_COUNT / GRID_COLS;
    const EXPECTED_GRID_MAX: f64 = (GRID_ROWS as f64 * CARD_H as f64
        + (GRID_ROWS - 1) as f64 * GRID_GAP as f64)
        - VIEW_H as f64;

    fn view_grid(s: &ListApp, _: &mut Cx<ListApp>) -> El {
        let key_calls = Rc::clone(&s.key_calls);
        let grid = col()
            .key("grid")
            .w_full()
            .gap(GRID_GAP)
            .virtual_grid(
                GRID_COUNT,
                (CARD_W, CARD_H),
                move |_: &ListApp, i| {
                    key_calls.set(key_calls.get() + 1);
                    Cow::Owned(format!("g-{i}"))
                },
                |_: &ListApp, _| el().size(CARD_W, CARD_H).fill(Color::WHITE),
            )
            .virtual_grid_cols(GRID_COLS)
            .virtual_rows_version(1u64);
        col()
            .key("vp")
            .size(600.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(grid)
    }

    let grid_calls = Rc::new(Cell::new(0usize));
    let mut rt_grid = Runtime::new(
        ListApp {
            key_calls: Rc::clone(&grid_calls),
        },
        view_grid,
        (600.0, VIEW_H),
        Env::new(true, 1.0),
    );
    let anim_g0 = rt_grid.frame(0.0);
    let g_path = "vp/grid";
    let g_scroll_id = rt_grid.core().tree.id_of_path("vp").expect("grid vp id");
    let g_max_f0 = rt_grid.core().scroll.scrolls[&g_scroll_id].max;
    let g_keys_f0 = rt_grid.core().commit.virtuals[g_path].keys.len();

    assert!(
        g_keys_f0 < 64 && grid_calls.get() < 64,
        "Frame 0 grid must collect only prefix keys, got keys={g_keys_f0} calls={}",
        grid_calls.get(),
    );
    assert!(
        !anim_g0 && !rt_grid.core().commit.virtuals[g_path].has_deferred_overscan_fill(),
        "Frame 0 grid already covers its overscan and must settle without a full-table wake",
    );
    assert!(
        (g_max_f0 - EXPECTED_GRID_MAX).abs() < 1.0,
        "Frame 0 grid scroll max must match full 1000-item extent: got {g_max_f0}, expected {EXPECTED_GRID_MAX}",
    );

    let mut g_frames = 0;
    while rt_grid.frame(1.0 / 120.0) || rt_grid.wake_deadline().is_some() {
        g_frames += 1;
        assert!(g_frames <= 30, "grid virtual_fill must settle promptly");
    }
    let vg_settled = &rt_grid.core().commit.virtuals[g_path];
    assert!(vg_settled.has_unhydrated_prefix() && vg_settled.keys.len() < 64);
    assert_eq!(vg_settled.logical_item_count(), GRID_COUNT);
    assert!((rt_grid.core().scroll.scrolls[&g_scroll_id].max - g_max_f0).abs() < 1.0);
}

#[test]
fn frame0_prefix_bootstrap_hydrates_immediately_on_programmatic_scroll_to() {
    const COUNT: usize = 1000;
    const VIEW_H: f32 = 300.0;
    const ROW_H: f32 = 30.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), _| el().w_full().h(ROW_H).fill(Color::WHITE),
            );
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let path = "vp/rows";

    // Part A: Programmatic scroll on Frame 0 bypasses prefix bootstrap and hydrates all keys immediately.
    let mut rt_init_scroll = Runtime::new((), view, (320.0, VIEW_H), Env::new(true, 1.0));
    rt_init_scroll.update_if(|_, tx| {
        tx.scroll_to_instant("vp", 0.0, 15_000.0);
        false
    });
    rt_init_scroll.frame(0.0);
    assert_eq!(
        rt_init_scroll.core().commit.virtuals[path].keys.len(),
        COUNT,
        "Frame-0 programmatic scroll_to must bypass prefix bootstrap and hydrate all keys",
    );
    assert!(
        rt_init_scroll.core().commit.virtuals[path]
            .range
            .contains(&500),
        "target row 500 must be mounted: {:?}",
        rt_init_scroll.core().commit.virtuals[path].range,
    );

    // Part B: Frame 0 bootstraps at offset 0.0, then programmatic scroll_to on Frame 1 hydrates immediately.
    let mut rt = Runtime::new((), view, (320.0, VIEW_H), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().commit.virtuals[path].keys.len() < 64);

    rt.update_if(|_, tx| {
        tx.scroll_to_instant("vp", 0.0, 15_000.0);
        false
    });
    rt.frame(1.0 / 120.0);
    let v_jump = &rt.core().commit.virtuals[path];
    assert!(
        v_jump.has_unhydrated_prefix() && v_jump.keys.len() > 500 && v_jump.keys.len() < COUNT,
        "post-Frame-0 programmatic scroll_to must hydrate only through the target window, got {}",
        v_jump.keys.len(),
    );
    assert!(
        rt.core().commit.virtuals[path].range.contains(&500),
        "target row 500 must be mounted after jump: {:?}",
        rt.core().commit.virtuals[path].range,
    );
}

#[test]
fn frame0_prefix_bootstrap_scroll_key_to_beyond_prefix_hydrates_and_lands() {
    const COUNT: usize = 1000;
    const VIEW_H: f32 = 300.0;
    const ROW_H: f32 = 30.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), _| el().w_full().h(ROW_H).fill(Color::WHITE),
            );
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let path = "vp/rows";
    let mut rt = Runtime::new((), view, (320.0, VIEW_H), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().commit.virtuals[path].has_unhydrated_prefix());
    assert!(rt.core().commit.virtuals[path].keys.len() < 64);

    // Issue a state-unchanged keyed scroll to row 500 (well beyond the Frame-0 prefix).
    rt.update_if(|_, tx| {
        tx.scroll_key_to("r-500", 30.0);
        false
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.core().commit.virtuals[path].keys.len(),
        COUNT,
        "scroll_key_to beyond prefix must hydrate all keys instead of silently dropping",
    );
    assert!(!rt.core().commit.virtuals[path].has_unhydrated_prefix());
    assert!(
        rt.core().commit.virtuals[path].range.contains(&500),
        "scroll_key_to target row 500 must be mounted: {:?}",
        rt.core().commit.virtuals[path].range,
    );
    let r500 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("r-500"))
        .expect("row 500 element");
    assert!(
        (r500.rect[1] - 30.0).abs() < 1.0,
        "row 500 must land at y=30 pt, got {:?}",
        r500.rect,
    );
}

#[test]
fn frame0_prefix_bootstrap_skips_heterogeneous_heights_and_hydrates_lazy_lists_and_a11y() {
    const COUNT: usize = 500;
    const VIEW_H: f32 = 300.0;
    const ESTIMATE: f32 = 40.0;

    // 1. Heterogeneous `virtual_row_heights` (including a shorter final row) must bypass prefix
    //    bootstrap (keeping lazy extent reconciliation until `ExactNeed::All` settles it).
    fn view_known(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ESTIMATE,
                |_: &(), i| Cow::Owned(format!("k-{i}")),
                |_: &(), i| {
                    let h = if i == COUNT - 1 {
                        12.0
                    } else {
                        20.0 + (i % 5) as f32 * 10.0
                    };
                    el().w_full().h(h).fill(Color::WHITE)
                },
            )
            .virtual_row_heights(|_: &(), i| {
                if i == COUNT - 1 {
                    12.0
                } else {
                    20.0 + (i % 5) as f32 * 10.0
                }
            });
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let expected_known: f64 = (0..COUNT)
        .map(|i| {
            if i == COUNT - 1 {
                12.0
            } else {
                20.0 + (i % 5) as f64 * 10.0
            }
        })
        .sum();
    let mut rt_known = Runtime::new((), view_known, (320.0, VIEW_H), Env::new(true, 1.0));
    rt_known.frame(0.0);
    let v_known = &rt_known.core().commit.virtuals["vp/rows"];
    assert_eq!(
        v_known.keys.len(),
        COUNT,
        "heterogeneous virtual_row_heights must bypass prefix"
    );
    assert!(v_known.has_stale_extents());
    rt_known.update(|_, tx| tx.scroll_to_y("vp", 0.0));
    rt_known.frame(1.0 / 60.0);
    assert!((rt_known.core().commit.virtuals["vp/rows"].extent() - expected_known).abs() < 1e-3);

    // 2. Heterogeneous `virtual_row_estimates` must also bypass prefix bootstrap.
    fn view_est(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ESTIMATE,
                |_: &(), i| Cow::Owned(format!("e-{i}")),
                |_: &(), i| {
                    let h = if i % 2 == 0 { 24.0 } else { 64.0 };
                    el().w_full().h(h).fill(Color::WHITE)
                },
            )
            .virtual_row_estimates(|_: &(), i| if i % 2 == 0 { 24.0 } else { 64.0 });
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let expected_est: f64 = (0..COUNT)
        .map(|i| if i % 2 == 0 { 24.0 } else { 64.0 })
        .sum();
    let mut rt_est = Runtime::new((), view_est, (320.0, VIEW_H), Env::new(true, 1.0));
    rt_est.frame(0.0);
    let v_est = &rt_est.core().commit.virtuals["vp/rows"];
    assert_eq!(
        v_est.keys.len(),
        COUNT,
        "heterogeneous virtual_row_estimates must bypass prefix"
    );
    assert!(v_est.has_stale_extents());
    rt_est.update(|_, tx| tx.scroll_to_y("vp", 0.0));
    rt_est.frame(1.0 / 60.0);
    assert!((rt_est.core().commit.virtuals["vp/rows"].extent() - expected_est).abs() < 1e-3);

    // 3. `VirtualFill::Lazy` uniform list bootstraps Frame-0 prefix, reports true logical count
    //    for a11y on Frame 0, wakes Frame 1 to hydrate all keys, and then settles idle without
    //    further offscreen overscan fills.
    fn view_lazy(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .role("listbox")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_fill(crate::VirtualFill::Lazy)
            .virtual_rows(
                COUNT,
                30.0,
                |_: &(), i| Cow::Owned(format!("l-{i}")),
                |_: &(), _| el().role("option").w_full().h(30.0).fill(Color::WHITE),
            );
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let mut rt_lazy = Runtime::new((), view_lazy, (320.0, VIEW_H), Env::new(true, 1.0));
    let anim_f0 = rt_lazy.frame(0.0);
    assert!(rt_lazy.core().commit.virtuals["vp/rows"].has_unhydrated_prefix());
    assert!(rt_lazy.core().commit.virtuals["vp/rows"].keys.len() < 64);
    assert_eq!(
        rt_lazy.core().commit.virtuals["vp/rows"].logical_item_count(),
        COUNT
    );
    rt_lazy.a11y_activate("test");
    let a11y_update = rt_lazy.a11y_update().expect("initial a11y update");
    let listbox_size = a11y_update
        .nodes
        .iter()
        .find_map(|(_, node)| (node.role() == rune_a11y::Role::ListBox).then(|| node.size_of_set()))
        .flatten();
    assert_eq!(
        listbox_size,
        Some(COUNT),
        "a11y tree must report full item count on Frame 0 before hydration",
    );
    assert!(
        !anim_f0,
        "VirtualFill::Lazy must not wake an idle fill frame just to hydrate prefix keys"
    );

    let anim_f1 = rt_lazy.frame(1.0 / 120.0);
    let v_lazy = &rt_lazy.core().commit.virtuals["vp/rows"];
    assert!(v_lazy.has_unhydrated_prefix() && v_lazy.keys.len() < 64);
    assert_eq!(v_lazy.logical_item_count(), COUNT);
    assert!(
        !anim_f1,
        "VirtualFill::Lazy must stay idle while its viewport is covered"
    );
}

#[test]
fn frame0_prefix_bootstrap_scroll_into_view_and_center_hydrate_beyond_prefix_only() {
    const COUNT: usize = 1000;
    const VIEW_H: f32 = 300.0;
    const ROW_H: f32 = 30.0;
    let path = "vp/rows";

    #[derive(Clone, Copy)]
    enum MountReveal {
        IntoView(&'static str),
        Center(&'static str),
    }

    fn mount_view(mode: &MountReveal, _: &mut Cx<MountReveal>) -> El {
        let mode = *mode;
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &MountReveal, i| Cow::Owned(format!("r-{i}")),
                |_: &MountReveal, _| el().w_full().h(ROW_H).fill(Color::WHITE),
            );
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .on_mount(move |_: &mut MountReveal, tx| {
                match mode {
                    MountReveal::IntoView(key) => tx.scroll_into_view(key),
                    MountReveal::Center(key) => tx.scroll_center(key),
                }
                tx.live_only();
            })
            .child(list)
    }

    // 1. Frame-0 `on_mount` `live_only` + `scroll_into_view("r-500")` hydrates and mounts row 500.
    let mut rt_view = Runtime::new(
        MountReveal::IntoView("r-500"),
        mount_view,
        (320.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt_view.frame(0.0);
    let v = &rt_view.core().commit.virtuals[path];
    assert_eq!(v.keys.len(), COUNT, "scroll_into_view beyond prefix must hydrate all keys");
    assert!(!v.has_unhydrated_prefix());
    assert!(v.range.contains(&500), "row 500 must be mounted: {:?}", v.range);
    let r500 = rt_view
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("r-500"))
        .expect("r-500 mounted");
    assert!(r500.rect[1] >= -0.5 && r500.rect[3] <= VIEW_H + 0.5, "r-500 visible: {:?}", r500.rect);

    // 2. Frame-0 `on_mount` `live_only` + `scroll_center("r-500")` hydrates and centers row 500.
    let mut rt_center = Runtime::new(
        MountReveal::Center("r-500"),
        mount_view,
        (320.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt_center.frame(0.0);
    assert_eq!(
        rt_center.core().commit.virtuals[path].keys.len(),
        COUNT,
        "scroll_center beyond prefix must hydrate all keys on Frame 0",
    );
    assert!(!rt_center.core().commit.virtuals[path].has_unhydrated_prefix());
    while rt_center.frame(1.0 / 120.0) {}
    let v_c = &rt_center.core().commit.virtuals[path];
    assert!(v_c.range.contains(&500), "row 500 must be mounted: {:?}", v_c.range);
    let r500_c = rt_center
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("r-500"))
        .expect("r-500 centered");
    let expected_top = (VIEW_H - ROW_H) * 0.5;
    assert!(
        (r500_c.rect[1] - expected_top).abs() < 1.0,
        "r-500 must be centered at y={expected_top}, got {:?}",
        r500_c.rect,
    );

    // 3. In-prefix reveals (both stationary "r-0" and scrolling "r-10" starting below the 300 pt
    //    viewport yet mounted inside the Frame-0 prefix guard) keep the prefix unhydrated.
    for (target, want_offset) in [("r-0", 0.0_f64), ("r-10", 30.0_f64)] {
        let mut rt_prefix = Runtime::new(
            MountReveal::IntoView(target),
            mount_view,
            (320.0, VIEW_H),
            Env::new(true, 1.0),
        );
        rt_prefix.frame(0.0);
        let v_p = &rt_prefix.core().commit.virtuals[path];
        assert!(v_p.has_unhydrated_prefix(), "in-prefix reveal {target} must keep Frame-0 prefix unhydrated");
        assert!(v_p.keys.len() < 64, "prefix key count for {target} must stay small, got {}", v_p.keys.len());
        let vp_id = rt_prefix.core().tree.path_ids["vp"];
        let off = rt_prefix.core().scroll.scrolls[&vp_id].offset;
        assert!((off - want_offset).abs() < 0.5, "in-prefix reveal {target} expected offset {want_offset}, got {off}");
        let elem = rt_prefix
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(target))
            .expect("in-prefix target mounted");
        assert!(elem.rect[1] >= -0.5 && elem.rect[3] <= VIEW_H + 0.5, "{target} visible: {:?}", elem.rect);
    }

    // 4. `.virtual_rows_version(1)` + pre-route `update_if(..., false)` hydrates on both reveal and keyed offset.
    fn versioned_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), _| el().w_full().h(ROW_H).fill(Color::WHITE),
            )
            .virtual_rows_version(1);
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    for use_key_offset in [false, true] {
        let mut rt_ver = Runtime::new((), versioned_view, (320.0, VIEW_H), Env::new(true, 1.0));
        rt_ver.frame(0.0);
        assert!(rt_ver.core().commit.virtuals[path].has_unhydrated_prefix());
        rt_ver.update_if(|_, tx| {
            if use_key_offset {
                tx.scroll_key_to("r-500", 30.0);
            } else {
                tx.scroll_into_view("r-500");
            }
            false
        });
        rt_ver.frame(1.0 / 120.0);
        let vv = &rt_ver.core().commit.virtuals[path];
        assert_eq!(vv.keys.len(), COUNT, "versioned list (key_offset={use_key_offset}) must hydrate");
        assert!(!vv.has_unhydrated_prefix());
        assert!(vv.range.contains(&500), "versioned row 500 must be mounted: {:?}", vv.range);
    }
}

#[test]
fn sibling_resize_preserves_relayout_hysteresis_and_deferred_overscan_budgets() {
    fn settle<S: 'static>(rt: &mut Runtime<S>) {
        rt.frame(0.0);
        for _ in 0..120 {
            if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
                break;
            }
        }
    }

    fn pinned_relayout_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                100,
                20.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), _| el().w_full().h(20.0),
            )
            .virtual_overscan(0.5, 0.25);
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("vp")
                    .grow(1.0)
                    .min_h(0.0)
                    .shrink()
                    .scroll(ScrollSpec::stick_bottom())
                    .child(rows),
            )
            .child(el().w_full().h(40.0))
    }

    let mut pinned = Runtime::new((), pinned_relayout_view, (300.0, 440.0), Env::new(true, 1.0));
    settle(&mut pinned);
    let (rebuilds0, relayouts0) = (pinned.stats.rebuilds, pinned.stats.relayouts);
    pinned.set_viewport((300.0, 360.0), 1.0);
    pinned.frame(1.0 / 60.0);
    assert_eq!(pinned.stats.rebuilds, rebuilds0, "pure viewport shrink must stay on Relayout");
    assert_eq!(pinned.stats.relayouts, relayouts0 + 1);
    let vp = pinned.core().commit.virtuals.values().next().expect("pinned list");
    assert!((vp.viewport - 320.0).abs() < 0.5);
    assert_eq!(vp.range, 70..100, "Relayout hysteresis keeps the existing overscan range");

    fn unpinned_relayout_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                20.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), _| el().w_full().h(20.0),
            )
            .virtual_overscan(1.0, 0.5);
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("vp")
                    .grow(1.0)
                    .min_h(0.0)
                    .shrink()
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(rows),
            )
            .child(el().w_full().h(40.0))
    }

    let mut unpinned = Runtime::new((), unpinned_relayout_view, (300.0, 440.0), Env::new(true, 1.0));
    unpinned.frame(0.0);
    unpinned.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 1000.0));
    settle(&mut unpinned);
    let (rebuilds0, relayouts0) = (unpinned.stats.rebuilds, unpinned.stats.relayouts);
    unpinned.set_viewport((300.0, 360.0), 1.0);
    unpinned.frame(1.0 / 60.0);
    assert_eq!(unpinned.stats.rebuilds, rebuilds0, "unpinned Relayout must stay within hysteresis");
    assert_eq!(unpinned.stats.relayouts, relayouts0 + 1);
    let vu = unpinned.core().commit.virtuals.values().next().expect("unpinned list");
    assert_eq!(vu.range, 30..90);

    struct Deferred {
        tab: u8,
        footer: f32,
    }

    fn deferred_view(s: &Deferred, _: &mut Cx<Deferred>) -> El {
        if s.tab == 0 {
            return col().key("empty").w_full().h_full();
        }
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                20.0,
                |_: &Deferred, i| Cow::Owned(format!("r-{i}")),
                |_: &Deferred, _| el().w_full().h(20.0),
            )
            .virtual_overscan(2.0, 1.75);
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("vp")
                    .grow(1.0)
                    .min_h(0.0)
                    .shrink()
                    .scroll(ScrollSpec::stick_bottom())
                    .child(rows),
            )
            .child(el().w_full().h(s.footer))
    }

    let mut deferred = Runtime::new(
        Deferred { tab: 0, footer: 0.0 },
        deferred_view,
        (300.0, 400.0),
        Env::new(true, 1.0),
    );
    deferred.frame(0.0);
    deferred.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    let anim1 = deferred.frame(1.0 / 120.0);
    let v1 = deferred.core().commit.virtuals.values().next().expect("deferred list");
    assert!(anim1 && v1.has_deferred_overscan_fill(), "fresh pinned tab must defer overscan");
    assert!(v1.range.len() <= 24, "expected viewport-first mount, got {:?}", v1.range);

    deferred.update(|s, _| s.footer = 80.0);
    let anim2 = deferred.frame(1.0 / 120.0);
    let v2 = deferred.core().commit.virtuals.values().next().expect("deferred list after resize");
    assert!((v2.viewport - 320.0).abs() < 0.5);
    assert!(anim2 && v2.has_deferred_overscan_fill(), "sibling resize must keep deferred fill active");
    assert!(
        v2.range.len() < 40,
        "sibling resize must stay within PinnedFill budget (full target is 48 rows), got {:?}",
        v2.range,
    );

    for _ in 0..30 {
        if !deferred.frame(1.0 / 120.0) && deferred.wake_deadline().is_none() {
            break;
        }
    }
    let v3 = deferred.core().commit.virtuals.values().next().expect("settled list");
    assert!(!v3.has_deferred_overscan_fill());
    assert_eq!(v3.range, 152..200);
}

#[test]
fn target_settled_row_range_matches_eager_undershoot_and_restores_state() {
    use crate::el::virtual_list::{SelectBudget, VirtualList};

    let mut v = VirtualList::default();
    v.indexed = true;
    v.sole_scroll_child = true;
    v.viewport = 100.0;
    v.set_estimate(100.0);
    v.set_overscan(Some((1.0, 0.5)));
    v.set_fill_mode(crate::VirtualFill::Eager);
    let _ = v.set_keys((0..50usize).map(|i| format!("r-{i}")).collect(), 1, None);
    v.select_with(0.0, false, SelectBudget::None, true);
    v.commit_mounted();
    v.set_height("r-0", 20.0);
    v.set_height("r-1", 20.0);
    v.viewport = 120.0;

    let raw = v.overscan(0.0);
    let snapshot = |v: &VirtualList| {
        (
            v.range.clone(),
            v.before_f64.to_bits(),
            v.after_f64.to_bits(),
            v.layout_gen(),
            v.anchor.as_ref().map(|(k, o)| (k.as_str().to_owned(), o.to_bits())),
            v.anchor_offset.map(f64::to_bits),
        )
    };
    let before = snapshot(&v);
    let probed = super::super::resize_proportion::target_settled_row_range(&mut v, 0.0, false);
    assert_eq!(snapshot(&v), before, "probe must restore mutated VirtualList fields");
    assert_eq!(probed, 0..13, "expected eager undershoot projection past {raw:?}");
    assert!(probed.end > raw.1, "expected eager undershoot expansion past {raw:?}, got {probed:?}");
    v.select_with(0.0, false, SelectBudget::None, false);
    assert_eq!(probed, v.mounted_row_range());
    assert_ne!(v.layout_gen(), before.3);
}

#[test]
fn frame0_prefix_bootstrap_above_keep_mounted_cap_mounts_only_visible_rows() {
    const COUNT: usize = 300;
    const CAP: usize = 200;
    const VIEW_H: f32 = 800.0;
    const ROW_H: f32 = 80.0;

    assert_eq!(
        frame0_prefix_cap(COUNT, VIEW_H, 0.0, ROW_H, 0.0, 0),
        Some(12)
    );

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                ROW_H,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), _| el().w_full().h(ROW_H).fill(Color::WHITE),
            )
            .virtual_overscan(0.0, 0.0)
            .virtual_keep_mounted_up_to(CAP);
        col()
            .key("vp")
            .size(320.0, VIEW_H)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    }

    let mut rt = Runtime::new((), view, (320.0, VIEW_H), Env::new(true, 1.0));
    let anim_f0 = rt.frame(0.0);
    assert!(
        !anim_f0,
        "Frame 0 zero-overscan prefix bootstrap already covers its viewport and must stay idle"
    );
    let v0 = &rt.core().commit.virtuals["vp/rows"];
    assert!(v0.has_unhydrated_prefix());
    assert_eq!(v0.keys.len(), 12);
    assert_eq!(v0.logical_item_count(), COUNT);
    assert_eq!(v0.keep_mounted_up_to, CAP as u32);
    assert!(!v0.keeps_all_mounted());
    assert_eq!(
        v0.range,
        0..10,
        "Frame 0 must mount only the 10 visible rows, not all 12 hydrated prefix rows"
    );

    let mut fill_frames = 0;
    while rt.frame(1.0 / 120.0) || rt.wake_deadline().is_some() {
        fill_frames += 1;
        assert!(fill_frames <= 30, "virtual_fill must settle promptly");
    }
    let v = &rt.core().commit.virtuals["vp/rows"];
    assert!(v.has_unhydrated_prefix());
    assert_eq!(v.keys.len(), 12);
    assert_eq!(v.logical_item_count(), COUNT);
    assert_eq!(v.range, 0..10);
}
