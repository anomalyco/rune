//! Deterministic unit and headless `Runtime` tests for #4062:
//! - Public read-only `StateRef<'a>` (`rune::StateRef` and `rune::el::StateRef`)
//! - `El::virtual_rows_erased`, `El::virtual_cols_erased`, `El::virtual_grid_erased`,
//!   and `El::virtual_row_heights_erased`
//! - `RowSource::new_erased` and `RowHeights::new_erased`

use std::borrow::Cow;
use std::cell::Cell;
use std::mem::size_of;
use std::rc::Rc;

use super::{RowHeights, RowSource};
use crate::states::{StateRef, StatesRef};
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Tracked, Tx, col, el, region, row, text};

type ErasedKeyFn = Rc<dyn for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str>>;
type ErasedBuildFn = Rc<dyn Fn(StateRef<'_>, usize) -> El>;
type ErasedHeightFn = Rc<dyn Fn(StateRef<'_>, usize) -> Option<f32>>;

fn pin_key<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static>(f: F) -> ErasedKeyFn {
    Rc::new(f)
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn scroll_max_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).expect("scroll node");
    rt.core().semantic_view().scroll_state(n.id).map_or(0.0, |s| s.max)
}

fn scroll_max_x<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).expect("scroll node");
    rt.core().semantic_view().scroll_state(n.id).map_or(0.0, |s| s.x.max)
}

/// Non-generic vertical virtual list builder used across unrelated runtime state types.
fn build_erased_list(
    count: usize,
    estimate: f32,
    version: u64,
    append_only: bool,
    key: ErasedKeyFn,
    build: ErasedBuildFn,
    heights: Option<ErasedHeightFn>,
) -> El {
    let mut stack = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_erased(
            count,
            estimate,
            move |s, i| key(s, i),
            move |s, i| build(s, i),
        )
        .virtual_rows_version(version);
    if append_only {
        stack = stack.virtual_rows_append_only();
    }
    if let Some(h) = heights {
        stack = stack.virtual_row_heights_erased(move |s, i| h(s, i));
    }
    col().key("scroll").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(stack)
}

/// Non-generic horizontal virtual strip builder (intentionally starts from `col()` to test
/// automatic column-to-row flex-direction normalization).
fn build_erased_strip(
    count: usize,
    estimate: f32,
    gap: f32,
    key: ErasedKeyFn,
    build: ErasedBuildFn,
) -> El {
    row().key("strip").size(400.0, 100.0).scroll_x().child(
        col()
            .key("cols")
            .h_full()
            .gap(gap)
            .virtual_cols_erased(
                count,
                estimate,
                move |s, i| key(s, i),
                move |s, i| build(s, i),
            ),
    )
}

/// Non-generic 2D wrapped grid builder.
fn build_erased_grid(
    count: usize,
    cell_size: (f32, f32),
    gap: f32,
    cols_before: Option<usize>,
    key: ErasedKeyFn,
    build: ErasedBuildFn,
) -> El {
    let mut grid = col().key("grid").w_full().gap(gap);
    if let Some(c) = cols_before {
        grid = grid.virtual_grid_cols(c);
    }
    grid = grid.virtual_grid_erased(
        count,
        cell_size,
        move |s, i| key(s, i),
        move |s, i| build(s, i),
    );
    col().key("scroll").size(320.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(grid)
}

#[test]
fn sizes_and_reexports_are_unchanged() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);
    assert_eq!(size_of::<StateRef<'_>>(), size_of::<StatesRef<'_>>());

    // `rune::StateRef` and `rune::el::StateRef` are the exact same public type.
    fn roundtrip<'a>(r: crate::el::StateRef<'a>) -> crate::StateRef<'a> {
        r
    }
    let unit = ();
    let r = StateRef::new(StatesRef::one(&unit));
    assert!(roundtrip(r).cast::<()>().is_some());
}

#[test]
fn state_ref_copy_debug_single_and_two_slot_lookup() {
    struct App {
        id: u32,
    }
    struct Stage {
        label: String,
    }
    struct Unrelated;

    let app = App { id: 7 };
    let stage = Stage { label: "playground-stage".to_owned() };

    // Single-slot lookup: match succeeds, mismatch returns None.
    let single = StateRef::new(StatesRef::one(&app));
    assert!(format!("{single:?}").contains("StateRef"));
    fn assert_clone_copy<T: Clone + Copy>(v: T) -> T {
        v
    }
    let copied = assert_clone_copy(single);
    assert_eq!(copied.cast::<App>().map(|a| a.id), Some(7));
    assert_eq!(single.downcast::<App>().id, 7);
    assert!(single.cast::<Stage>().is_none());
    assert!(single.cast::<Unrelated>().is_none());

    // Two-slot playground lookup: both slots reachable from one Copy handle without reborrowing.
    let borrowed: &str = {
        let two = StateRef::new(StatesRef::two(&app, &stage));
        assert_eq!(two.cast::<App>().map(|a| a.id), Some(7));
        assert_eq!(two.downcast::<App>().id, 7);
        assert!(two.cast::<Unrelated>().is_none());
        // Returned borrow keeps the full `'a` lifetime after `two` goes out of scope.
        two.downcast::<Stage>().label.as_str()
    };
    assert_eq!(borrowed, "playground-stage");

    // When both slots hold the same type, the primary `app` slot takes precedence.
    let app_b = App { id: 99 };
    let same_type = StateRef::new(StatesRef::two(&app, &app_b));
    assert_eq!(same_type.cast::<App>().map(|a| a.id), Some(7));
    assert_eq!(same_type.downcast::<App>().id, 7);
}

#[test]
#[should_panic(expected = "handler registered for a different state type than the app's")]
fn state_ref_downcast_panics_with_standard_message_on_mismatch() {
    struct App;
    struct Other;
    let app = App;
    let state = StateRef::new(StatesRef::one(&app));
    let _other: &Other = state.downcast::<Other>();
}

#[test]
#[should_panic(expected = "virtual rows registered for a different state type than the window's")]
fn generic_row_source_keeps_existing_mismatch_message() {
    struct App;
    struct Other;
    let source = RowSource::new::<App>(1, |_, _| Cow::Borrowed("k"), |_, _| el());
    let other = Other;
    let _row = source.build_row(StatesRef::one(&other), 0);
}

#[test]
#[should_panic(expected = "virtual rows registered for a different state type than the window's")]
fn generic_row_heights_keeps_existing_mismatch_message() {
    struct App;
    struct Other;
    let heights = RowHeights::new::<App, _>(|_, _| 24.0f32);
    let other = Other;
    let _h = heights.get(StatesRef::one(&other), 0);
}

#[test]
fn non_generic_virtual_rows_erased_serves_two_unrelated_state_types_and_remounts() {
    struct AlphaState {
        keys: Vec<String>,
        version: u64,
        views: Cell<u32>,
        key_calls: Cell<usize>,
    }
    struct BetaState {
        prefix: &'static str,
        count: usize,
        views: Cell<u32>,
    }

    fn view_alpha(s: &AlphaState, _: &mut Cx<AlphaState>) -> El {
        s.views.set(s.views.get() + 1);
        build_erased_list(
            s.keys.len(),
            25.0,
            s.version,
            true,
            pin_key(|state, i| {
                let a = state.downcast::<AlphaState>();
                a.key_calls.set(a.key_calls.get() + 1);
                Cow::Borrowed(a.keys[i].as_str())
            }),
            Rc::new(|state, i| {
                let a = state.downcast::<AlphaState>();
                el().w_full().h(25.0).child(text(&a.keys[i]))
            }),
            None,
        )
    }

    fn view_beta(s: &BetaState, _: &mut Cx<BetaState>) -> El {
        s.views.set(s.views.get() + 1);
        build_erased_list(
            s.count,
            30.0,
            0,
            false,
            pin_key(|state, i| {
                let prefix = state.cast::<BetaState>().map_or("missing", |b| b.prefix);
                Cow::Owned(format!("{prefix}-{i}"))
            }),
            Rc::new(|state, i| {
                let label = state
                    .cast::<BetaState>()
                    .map_or_else(|| "missing".to_owned(), |b| format!("{}:{i}", b.prefix));
                el().w_full().h(30.0).child(text(label))
            }),
            None,
        )
    }

    // 1. AlphaState: borrowed Cow keys, windowing, version skip, append-only suffix scan, remount.
    let alpha = AlphaState {
        keys: (0..400).map(|i| format!("a{i}")).collect(),
        version: 1,
        views: Cell::new(0),
        key_calls: Cell::new(0),
    };
    let mut rt_a = Runtime::new(alpha, view_alpha, (400.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt_a);

    let mounted_a = rt_a
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with('a')))
        .count();
    assert!(mounted_a >= 8 && mounted_a < 100, "expected windowed rows, mounted {mounted_a}");
    assert!((scroll_max_y(&rt_a, "scroll") - (400.0 * 25.0 - 200.0)).abs() < 1.0);

    // Steady commit with same version skips scanning all 400 keys.
    rt_a.state.key_calls.set(0);
    rt_a.update(|_, _| {});
    rt_a.frame(1.0 / 60.0);
    assert_eq!(rt_a.state.key_calls.get(), 0, "virtual_rows_version must skip full key scan");

    // First append hydrates the demand-driven prefix-bootstrap tail once (#10230);
    // subsequent append-only growth scans far fewer than the full list.
    rt_a.update(|s, _| s.keys.push("a400".to_owned()));
    rt_a.frame(1.0 / 60.0);
    rt_a.state.key_calls.set(0);
    rt_a.update(|s, _| {
        s.keys.push("a401".to_owned());
        s.keys.push("a402".to_owned());
    });
    rt_a.frame(1.0 / 60.0);
    assert!(
        rt_a.state.key_calls.get() < 50,
        "virtual_rows_append_only must not rescan full list, got {} calls",
        rt_a.state.key_calls.get(),
    );

    // Wheel scroll triggers CommitKind::Remount with zero view runs or rebuilds.
    let views0 = rt_a.state.views.get();
    let rebuilds0 = rt_a.stats.rebuilds;
    let remounts0 = rt_a.stats.remounts;
    for _ in 0..20 {
        rt_a.wheel(200.0, 100.0, -240.0);
        rt_a.frame(1.0 / 60.0);
    }
    for _ in 0..20 {
        rt_a.frame(1.0 / 60.0);
    }
    assert_eq!(rt_a.state.views.get(), views0, "scrolling virtual_rows_erased must run 0 views");
    assert_eq!(rt_a.stats.rebuilds, rebuilds0, "scrolling virtual_rows_erased must do 0 rebuilds");
    assert!(rt_a.stats.remounts > remounts0, "scrolling virtual_rows_erased must record remounts");
    assert!(rt_a.find("a0").is_none(), "a0 should unmount after scrolling far down");

    // 2. BetaState: unrelated type reusing the exact same non-generic builder.
    let beta = BetaState { prefix: "beta", count: 250, views: Cell::new(0) };
    let mut rt_b = Runtime::new(beta, view_beta, (400.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt_b);
    assert!(rt_b.find("beta-0").is_some());
    assert!(rt_b.find("beta-249").is_none());
    assert!((scroll_max_x(&rt_b, "scroll") - 0.0).abs() < 0.1);
    assert!((scroll_max_y(&rt_b, "scroll") - (250.0 * 30.0 - 200.0)).abs() < 1.0);
}

#[test]
fn virtual_cols_erased_normalizes_flex_direction_windows_and_remounts() {
    struct StripA {
        count: usize,
        views: Cell<u32>,
    }
    struct StripB {
        tag: &'static str,
        count: usize,
    }

    const W: f32 = 80.0;
    const GAP: f32 = 10.0;

    fn view_a(s: &StripA, _: &mut Cx<StripA>) -> El {
        s.views.set(s.views.get() + 1);
        build_erased_strip(
            s.count,
            W,
            GAP,
            pin_key(|state, i| {
                assert!(i < state.downcast::<StripA>().count);
                Cow::Owned(format!("ca{i}"))
            }),
            Rc::new(|_, _| el().size(W, 80.0)),
        )
    }

    fn view_b(s: &StripB, _: &mut Cx<StripB>) -> El {
        build_erased_strip(
            s.count,
            W,
            GAP,
            pin_key(|state, i| {
                let tag = state.downcast::<StripB>().tag;
                Cow::Owned(format!("{tag}{i}"))
            }),
            Rc::new(|_, _| el().size(W, 80.0)),
        )
    }

    let probe = col().virtual_cols_erased(10, W, |_, i| Cow::Owned(format!("c{i}")), |_, _| el());
    assert_eq!(probe.style.flex_direction(), rune_layout::prelude::FlexDirection::Row);

    let mut rt_a = Runtime::new(StripA { count: 300, views: Cell::new(0) }, view_a, (400.0, 100.0), Env::new(true, 1.0));
    settle(&mut rt_a);

    let tiles: Vec<_> = rt_a
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("ca")))
        .collect();
    assert!(tiles.len() >= 5 && tiles.len() < 80, "expected windowed cols, got {}", tiles.len());
    for e in &tiles {
        let i: usize = e.key.as_deref().unwrap()[2..].parse().unwrap();
        let want_x = i as f32 * (W + GAP);
        assert!((e.rect[0] - want_x).abs() < 0.1, "ca{i} x={}, expected {want_x}", e.rect[0]);
        assert!((e.rect[1] - 0.0).abs() < 0.1, "ca{i} stacked diagonally at y={}", e.rect[1]);
    }
    let expected_max = 300.0 * W as f64 + 299.0 * GAP as f64 - 400.0;
    assert!((scroll_max_x(&rt_a, "strip") - expected_max).abs() < 1.0);

    // Jump to an unmounted column via Tx::scroll_into_view and confirm it mounts.
    rt_a.update(|_, tx| tx.scroll_into_view("ca200"));
    settle(&mut rt_a);
    assert!(rt_a.find("ca200").is_some(), "ca200 must mount after scroll_into_view");
    assert!(rt_a.find("ca0").is_none(), "ca0 must unmount after jumping to ca200");

    // Second unrelated runtime state type sharing the same non-generic builder.
    let mut rt_b = Runtime::new(StripB { tag: "cb", count: 50 }, view_b, (400.0, 100.0), Env::new(true, 1.0));
    settle(&mut rt_b);
    assert!(rt_b.find("cb0").is_some());
    assert!(rt_b.find("cb49").is_none());
}

#[test]
fn virtual_grid_erased_preserves_cols_clamps_cell_size_and_remounts() {
    // Non-finite and sub-1.0 cell dimensions clamp to 1.0, and prior virtual_grid_cols is kept.
    let clamped = col()
        .virtual_grid_cols(3)
        .virtual_grid_erased(4, (f32::NAN, -10.0), |_, i| Cow::Owned(format!("g{i}")), |_, _| el());
    let spec = clamped.cold.virtual_grid.expect("grid spec");
    assert_eq!(spec.cell_w, 1.0);
    assert_eq!(spec.cols, Some(3));
    assert_eq!(clamped.cold.virtual_estimate, Some(1.0));

    let clamped_inf = col()
        .virtual_grid_erased(4, (f32::INFINITY, 0.0), |_, i| Cow::Owned(format!("g{i}")), |_, _| el())
        .virtual_grid_cols(4);
    let spec_inf = clamped_inf.cold.virtual_grid.expect("grid spec");
    assert_eq!(spec_inf.cell_w, 1.0);
    assert_eq!(spec_inf.cols, Some(4));
    assert_eq!(clamped_inf.cold.virtual_estimate, Some(1.0));

    struct GridA {
        heights: Vec<f32>,
        views: Cell<u32>,
    }
    struct GridB {
        count: usize,
    }

    const CELL: f32 = 100.0;
    const GAP: f32 = 10.0;

    fn view_a(s: &GridA, _: &mut Cx<GridA>) -> El {
        s.views.set(s.views.get() + 1);
        build_erased_grid(
            s.heights.len(),
            (CELL, CELL),
            GAP,
            Some(3),
            pin_key(|state, i| {
                assert!(i < state.downcast::<GridA>().heights.len());
                Cow::Owned(format!("ga{i}"))
            }),
            Rc::new(|state, i| el().size(CELL, state.downcast::<GridA>().heights[i])),
        )
    }

    fn view_b(s: &GridB, _: &mut Cx<GridB>) -> El {
        col().key("scroll").size(240.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col()
                .key("grid")
                .w_full()
                .gap(GAP)
                .virtual_grid_erased(
                    s.count,
                    (100.0, 50.0),
                    |_, i| Cow::Owned(format!("gb{i}")),
                    |_, i| el().size(100.0, if i % 2 == 0 { 60.0 } else { 120.0 }),
                )
                .virtual_grid_cols(2)
                .virtual_row_heights_erased(|state, i| {
                    assert!(i < state.downcast::<GridB>().count);
                    if i % 2 == 0 { 60.0f32 } else { 120.0f32 }
                }),
        )
    }

    let mut rt_a = Runtime::new(
        GridA { heights: vec![CELL; 300], views: Cell::new(0) },
        view_a,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_a);

    let tiles: Vec<_> = rt_a
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("ga")))
        .collect();
    assert!(tiles.len() >= 6 && tiles.len() < 120, "expected windowed grid, got {}", tiles.len());
    for e in &tiles {
        let i: usize = e.key.as_deref().unwrap()[2..].parse().unwrap();
        let (c, r) = (i % 3, i / 3);
        assert!((e.rect[0] - c as f32 * (CELL + GAP)).abs() < 0.1);
        assert!((e.rect[1] - r as f32 * (CELL + GAP)).abs() < 0.1);
    }

    let views0 = rt_a.state.views.get();
    let remounts0 = rt_a.stats.remounts;
    for _ in 0..20 {
        rt_a.wheel(160.0, 100.0, -240.0);
        rt_a.frame(1.0 / 60.0);
    }
    for _ in 0..20 {
        rt_a.frame(1.0 / 60.0);
    }
    assert_eq!(rt_a.state.views.get(), views0, "scrolling virtual_grid_erased must run 0 views");
    assert!(rt_a.stats.remounts > remounts0, "scrolling virtual_grid_erased must record remounts");
    assert!(rt_a.find("ga0").is_none());

    // 10 tiles in 2 cols -> 5 rows each of max height 120 + 4 gaps of 10 = 640; max = 440.
    let mut rt_b = Runtime::new(GridB { count: 10 }, view_b, (240.0, 200.0), Env::new(true, 1.0));
    rt_b.frame(0.0);
    assert!((scroll_max_y(&rt_b, "scroll") - 440.0).abs() < 0.5);
}

#[test]
fn virtual_row_heights_erased_supports_option_versioning_and_tracked_region_invalidation() {
    // Unique NonZeroU64 IDs and Rc ptr_eq semantics match RowHeights::new.
    let h1 = RowHeights::new_erased(|_, _| Some(42.0f32));
    let h1_clone = h1.clone();
    let h2 = RowHeights::new_erased(|_, _| 42.0f32);
    assert!(h1.ptr_eq(&h1_clone));
    assert_eq!(h1.id(), h1_clone.id());
    assert!(!h1.ptr_eq(&h2));
    assert_ne!(h1.id(), h2.id());

    struct Doc {
        /// `None` entries fall back to uniform estimate (50.0).
        heights: Vec<Option<f32>>,
        height_version: Tracked<u64>,
        zoom: Tracked<f32>,
        unrelated: u32,
        height_calls: Cell<usize>,
        row_builds: Cell<usize>,
    }

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col().w_full().h_full().children([
            el().key("tick").h(10.0).opacity(if s.unrelated.is_multiple_of(2) { 1.0 } else { 0.8 }),
            col().key("scroll").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                region("erased-doc", || {
                    col()
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows_erased(
                            s.heights.len(),
                            50.0,
                            |_, i| Cow::Owned(format!("p{i}")),
                            |state, i| {
                                let d = state.downcast::<Doc>();
                                d.row_builds.set(d.row_builds.get() + 1);
                                let z = *d.zoom;
                                let base = d.heights[i].unwrap_or(50.0);
                                el().w_full().h(base * z)
                            },
                        )
                        .virtual_rows_version(0u32)
                        .virtual_row_heights_erased(|state, i| {
                            let d = state.downcast::<Doc>();
                            d.height_calls.set(d.height_calls.get() + 1);
                            let z = *d.zoom;
                            d.heights[i].map(|h| h * z)
                        })
                        .virtual_row_heights_version(*s.height_version)
                }),
            ),
        ])
    }

    // 30 items: repeating [Some(40), None (-> 50 estimate), Some(110)] -> 10 * 200 = 2000 total.
    let heights: Vec<Option<f32>> = (0..30)
        .map(|i| match i % 3 {
            0 => Some(40.0),
            1 => None,
            _ => Some(110.0),
        })
        .collect();
    let doc = Doc {
        heights,
        height_version: Tracked::new(1),
        zoom: Tracked::new(1.0),
        unrelated: 0,
        height_calls: Cell::new(0),
        row_builds: Cell::new(0),
    };
    let mut rt = Runtime::new(doc, view, (400.0, 210.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!((scroll_max_y(&rt, "scroll") - (2000.0 - 200.0)).abs() < 0.5);

    // Warm up flattened slice reuse in region.
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);

    // Unrelated commit with unchanged version & tracked zoom skips both height scan and row builds.
    rt.state.height_calls.set(0);
    rt.state.row_builds.set(0);
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.height_calls.get(), 0, "virtual_row_heights_version must skip rescan");
    assert_eq!(rt.state.row_builds.get(), 0, "unchanged Tracked value inside region must keep rows");

    // Mutating Tracked zoom without bumping height_version still invalidates the region & heights!
    rt.update(|s, _| *s.zoom = 2.0);
    settle(&mut rt);
    assert!(rt.state.row_builds.get() > 0, "Tracked read inside virtual_rows_erased must invalidate region");
    assert!(rt.state.height_calls.get() > 0, "Tracked read inside virtual_row_heights_erased must rescan");
    // Unmounted `None` entries fall back to uniform estimate (50.0); known entries scale 2x.
    // Verify total extent grew significantly past 2000 - 200.
    assert!(scroll_max_y(&rt, "scroll") > 3000.0, "got {}", scroll_max_y(&rt, "scroll"));

    // Explicit version bump rescans even when Tracked zoom does not change.
    rt.state.height_calls.set(0);
    rt.update(|s, _| {
        s.heights[29] = Some(250.0);
        *s.height_version = 2;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.height_calls.get() > 0, "bumping virtual_row_heights_version must rescan");
}

#[test]
fn erased_row_source_and_heights_handle_two_slot_playground_and_dropped_stage() {
    struct PlaygroundShell {
        scale: f32,
    }
    struct Stage {
        keys: Vec<String>,
        heights: Vec<f32>,
    }

    let source = RowSource::new_erased(
        2,
        |state, i| match state.cast::<Stage>() {
            Some(stage) => Cow::Borrowed(stage.keys[i].as_str()),
            None => Cow::Borrowed("dropped"),
        },
        |state, i| match (state.cast::<PlaygroundShell>(), state.cast::<Stage>()) {
            (Some(shell), Some(stage)) => el().key(&stage.keys[i]).h(stage.heights[i] * shell.scale),
            _ => el().key("fallback"),
        },
    );
    let heights = RowHeights::new_erased(|state, i| {
        let shell = state.cast::<PlaygroundShell>()?;
        let stage = state.cast::<Stage>()?;
        Some(stage.heights[i] * shell.scale)
    });

    let shell = PlaygroundShell { scale: 1.5 };
    let stage = Stage { keys: vec!["s0".to_owned(), "s1".to_owned()], heights: vec![20.0, 40.0] };

    // Both slots live: reads shell and stage together without reborrowing.
    let two = StatesRef::two(&shell, &stage);
    assert_eq!(source.cow_key(two, 1).as_ref(), "s1");
    assert!(matches!(source.cow_key(two, 1), Cow::Borrowed("s1")));
    let built = source.build_row(two, 1);
    assert_eq!(built.key.as_deref(), Some("s1"));
    assert_eq!(heights.get(two, 1), Some(60.0));

    // Stage dropped: checked `StateRef::cast` degrades cleanly instead of panicking.
    let one = StatesRef::one(&shell);
    assert_eq!(source.cow_key(one, 1).as_ref(), "dropped");
    let fallback = source.build_row(one, 1);
    assert_eq!(fallback.key.as_deref(), Some("fallback"));
    assert_eq!(heights.get(one, 1), None);
}

#[cfg(debug_assertions)]
#[test]
fn erased_virtual_setters_preserve_track_caller() {
    let r = col().virtual_rows_erased(1, 20.0, |_, _| Cow::Borrowed("r"), |_, _| el());
    let c = row().virtual_cols_erased(1, 20.0, |_, _| Cow::Borrowed("c"), |_, _| el());
    let g = col().virtual_grid_erased(1, (20.0, 20.0), |_, _| Cow::Borrowed("g"), |_, _| el());

    for (name, elem) in [("rows", r), ("cols", c), ("grid", g)] {
        let loc = elem.cold.virtual_source.expect("debug virtual_source recorded");
        assert!(
            loc.file().ends_with("erased_virtual_tests.rs"),
            "virtual_{name}_erased recorded caller {}, expected erased_virtual_tests.rs",
            loc.file(),
        );
    }
}
