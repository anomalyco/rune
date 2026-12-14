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
    let keys_f0 = rt.core().commit.virtuals[path].keys.len();
    let deferred_f0 = rt.core().commit.virtuals[path].has_deferred_overscan_fill();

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
    while rt.frame(1.0 / 120.0) {
        fill_frames += 1;
        assert!(fill_frames <= 12, "virtual_fill must settle promptly");
    }
    let max_settled = rt.core().scroll.scrolls[&scroll_id].max;
    assert_eq!(
        rt.core().commit.virtuals[path].keys.len(),
        COUNT,
        "virtual_fill must hydrate all keys"
    );
    assert!(!rt.core().commit.virtuals[path].has_deferred_overscan_fill());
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
        anim_g0 && rt_grid.core().commit.virtuals[g_path].has_deferred_overscan_fill(),
        "Frame 0 grid must arm OverscanFill::Deferred and wake virtual_fill",
    );
    assert!(
        (g_max_f0 - EXPECTED_GRID_MAX).abs() < 1.0,
        "Frame 0 grid scroll max must match full 1000-item extent: got {g_max_f0}, expected {EXPECTED_GRID_MAX}",
    );

    let mut g_frames = 0;
    while rt_grid.frame(1.0 / 120.0) {
        g_frames += 1;
        assert!(g_frames <= 12, "grid virtual_fill must settle promptly");
    }
    assert_eq!(
        rt_grid.core().commit.virtuals[g_path].keys.len(),
        GRID_COUNT
    );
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
    assert_eq!(
        rt.core().commit.virtuals[path].keys.len(),
        COUNT,
        "post-Frame-0 programmatic scroll_to must hydrate all keys immediately",
    );
    assert!(
        rt.core().commit.virtuals[path].range.contains(&500),
        "target row 500 must be mounted after jump: {:?}",
        rt.core().commit.virtuals[path].range,
    );
}
