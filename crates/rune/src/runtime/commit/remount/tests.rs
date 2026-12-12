//! Regression tests for per-list remount eligibility, direct `scroll_xy` `virtual_rows`,
//! debug-only fallback warnings, and `FrameStats` commit-kind counters (#3117).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::el::{GrowthSpec, col, row, text, text_input};
use crate::runtime::Runtime;
use crate::runtime::relayout::CommitKind;
use crate::{Cx, El, Env, ScrollSpec, TextEdit, TextStyle, Tx, VirtualItems, memo};

fn shown_elements<S>(rt: &Runtime<S>) -> Vec<(String, [i32; 4], Option<String>)> {
    let mut out: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.visible[2] > 0.0 && e.visible[3] > 0.0 && !e.virtual_extent)
        .map(|e| (e.path, e.rect.map(|x| (x * 100.0).round() as i32), e.text))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn scroll_x_of<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .map(|n| n.id)
        .expect("scroll viewport node");
    rt.scroll.scrolls.get(&id).map_or(0.0, |s| s.x.offset)
}

fn assert_stats_sum<S>(rt: &Runtime<S>) {
    assert_eq!(
        rt.stats.rebuilds + rt.stats.relayouts + rt.stats.remounts,
        rt.stats.commits,
        "rebuilds ({}) + relayouts ({}) + remounts ({}) must equal commits ({})",
        rt.stats.rebuilds,
        rt.stats.relayouts,
        rt.stats.remounts,
        rt.stats.commits,
    );
}

#[test]
fn direct_scroll_xy_and_sibling_pane_both_remount_with_exact_parity() {
    struct App {
        views: Cell<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        // Pane A: folder tree sitting straight in a scroll_xy() viewport (no intermediate wrapper).
        // Rows 30..55 are much wider than the viewport to exercise max-content growth and shrink.
        let tree = col()
            .key("tree_rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                2_000,
                28.0,
                |_: &App, i| Cow::Owned(format!("t{i}")),
                |_: &App, i| {
                    let w = if (30..55).contains(&i) { 720.0 } else { 180.0 };
                    row().w(w).h(28.0).child(text(format!("Tree {i}")).key("lbl"))
                },
            );
        let pane_a = col().key("tree_vp").w(260.0).h_full().scroll_xy().child(tree);

        // Pane B: details pane in a vertical scroll viewport.
        let details = col()
            .key("detail_rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                2_000,
                28.0,
                |_: &App, i| Cow::Owned(format!("d{i}")),
                |_: &App, i| row().w_full().h(28.0).child(text(format!("Detail {i}")).key("lbl")),
            );
        let pane_b = col()
            .key("detail_vp")
            .grow(1.0)
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(details);

        row().w_full().h_full().children([pane_a, pane_b])
    }

    let mut rt = Runtime::new(App { views: Cell::new(0) }, view, (700.0, 320.0), Env::new(true, 1.0));
    let mut full = Runtime::new(App { views: Cell::new(0) }, view, (700.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    full.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    while full.frame(1.0 / 120.0) {}
    assert_stats_sum(&rt);

    // 1. Scroll Pane B (details) while Pane A sits straight in scroll_xy().
    let views0 = rt.state.views.get();
    let rebuilds0 = rt.stats.rebuilds;
    let remounts0 = rt.stats.remounts;
    for step in 0..30 {
        rt.wheel(500.0, 160.0, -110.0);
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.wheel(500.0, 160.0, -110.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown_elements(&rt), shown_elements(&full), "pane B step {step}");
    }
    assert_eq!(rt.state.views.get(), views0, "scrolling pane B must not run view");
    assert_eq!(rt.stats.rebuilds, rebuilds0, "scrolling pane B must record zero rebuilds");
    assert!(rt.stats.remounts > remounts0, "scrolling pane B must record remount commits");
    assert_stats_sum(&rt);

    // 2. Scroll Pane A (straight in scroll_xy()) into the wide rows 30..55, scroll horizontally,
    // then scroll further down past the wide rows so max-content narrows and clamps scroll.x.
    let views1 = rt.state.views.get();
    let rebuilds1 = rt.stats.rebuilds;
    let remounts1 = rt.stats.remounts;
    for step in 0..25 {
        rt.wheel_xy(120.0, 160.0, 0.0, -60.0);
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.wheel_xy(120.0, 160.0, 0.0, -60.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown_elements(&rt), shown_elements(&full), "pane A down step {step}");
    }
    for _ in 0..40 {
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.frame(1.0 / 120.0);
    }
    // Scroll horizontally inside Pane A while wide rows are mounted.
    for _ in 0..15 {
        rt.wheel_xy(120.0, 160.0, -80.0, 0.0);
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.wheel_xy(120.0, 160.0, -80.0, 0.0);
        full.frame(1.0 / 120.0);
    }
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.frame(1.0 / 120.0);
    }
    let rt_x = scroll_x_of(&rt, "tree_vp");
    let full_x = scroll_x_of(&full, "tree_vp");
    assert!(rt_x > 10.0, "wide rows entering via remount must allow horizontal scroll (got {rt_x})");
    assert!((rt_x - full_x).abs() < 0.5, "horizontal scroll offset parity: rt={rt_x}, full={full_x}");

    // Scroll far past row 55 so wide rows unmount and scroll.x clamps back to 0.
    for step in 0..60 {
        rt.wheel_xy(120.0, 160.0, 0.0, -120.0);
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.wheel_xy(120.0, 160.0, 0.0, -120.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown_elements(&rt), shown_elements(&full), "pane A past-wide step {step}");
    }
    for _ in 0..40 {
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.frame(1.0 / 120.0);
    }
    assert!(scroll_x_of(&rt, "tree_vp") < 1.0, "scroll.x must clamp back once wide rows unmount");
    let rt_x_after = scroll_x_of(&rt, "tree_vp");
    let full_x_after = scroll_x_of(&full, "tree_vp");
    assert!((rt_x_after - full_x_after).abs() < 0.5, "horizontal clamp parity: rt={rt_x_after}, full={full_x_after}");
    assert_eq!(rt.state.views.get(), views1, "scrolling direct scroll_xy virtual_rows must run 0 views");
    assert_eq!(rt.stats.rebuilds, rebuilds1, "scrolling direct scroll_xy virtual_rows must record 0 rebuilds");
    assert!(rt.stats.remounts > remounts1, "scrolling direct scroll_xy virtual_rows must record remounts");
    assert_stats_sum(&rt);
}

#[test]
fn multi_child_scroll_xy_direct_virtual_rows_remounts_with_exact_parity() {
    struct App {
        views: Cell<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let header = row().key("hdr").w(300.0).h(32.0).child(text("Header"));
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                28.0,
                |_: &App, i| Cow::Owned(format!("r{i}")),
                |_: &App, i| {
                    let w = if i > 30 { 640.0 } else { 240.0 };
                    row().w(w).h(28.0).child(text(format!("Row {i}")))
                },
            );
        col().size(320.0, 240.0).child(
            col().key("vp").w_full().h(240.0).scroll_xy().children([header, rows]),
        )
    }

    let mut rt = Runtime::new(App { views: Cell::new(0) }, view, (320.0, 240.0), Env::new(true, 1.0));
    let mut full = Runtime::new(App { views: Cell::new(0) }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    full.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    while full.frame(1.0 / 120.0) {}

    let views0 = rt.state.views.get();
    let remounts0 = rt.stats.remounts;
    for step in 0..30 {
        rt.wheel_xy(160.0, 120.0, 0.0, -100.0);
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.wheel_xy(160.0, 120.0, 0.0, -100.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown_elements(&rt), shown_elements(&full), "multi-child step {step}");
    }
    assert_eq!(rt.state.views.get(), views0, "multi-child scroll_xy virtual_rows must not rebuild view");
    assert!(rt.stats.remounts > remounts0);
    assert_stats_sum(&rt);
}

#[test]
fn ineligible_untouched_list_does_not_force_sibling_list_to_rebuild() {
    struct App {
        views: Cell<u32>,
        memo_builds: Cell<u32>,
        field: TextEdit,
        tick: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        // Pane A: an eager .virtualize(..) list (ineligible for remount) with a memo and a focused input.
        let eager = col()
            .key("eager_rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtualize(32.0)
            .children((0..40).map(|i| {
                if i == 0 {
                    row().key("e0").w_full().h(32.0).child(
                        text_input(&s.field, TextStyle::new(14.0, 400.0))
                            .key("eager_input")
                            .single_line()
                            .w(180.0)
                            .h(28.0)
                            .on_edit(|a: &mut App| &mut a.field),
                    )
                } else {
                    memo(format!("eager-row-{i}"), i as u64, || {
                        s.memo_builds.set(s.memo_builds.get() + 1);
                        row().w_full().h(32.0).child(text(format!("Eager {i}")))
                    })
                    .key(format!("e{i}"))
                }
            }));
        let pane_a = col()
            .key("eager_vp")
            .w(240.0)
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(eager);

        // Pane B: eligible virtual_rows list.
        let indexed = col()
            .key("indexed_rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                500,
                28.0,
                |_: &App, i| Cow::Owned(format!("b{i}")),
                |a: &App, i| row().w_full().h(28.0).child(text(format!("Row {i} ({})", a.tick))),
            );
        let pane_b = col()
            .key("indexed_vp")
            .grow(1.0)
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(indexed);

        row().w_full().h_full().children([pane_a, pane_b])
    }

    let make = || App {
        views: Cell::new(0),
        memo_builds: Cell::new(0),
        field: TextEdit::new("hi"),
        tick: 0,
    };
    let mut rt = Runtime::new(make(), view, (640.0, 260.0), Env::new(true, 1.0));
    let mut full = Runtime::new(make(), view, (640.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    full.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    while full.frame(1.0 / 120.0) {}

    // Focus the input in row 0 of Pane A and scroll Pane A down so row 0 lives in virtual_inputs.
    rt.update(|_, tx| tx.focus("eager_input", true));
    full.update(|_, tx| tx.focus("eager_input", true));
    rt.frame(1.0 / 120.0);
    full.frame(1.0 / 120.0);
    rt.update(|_, tx| tx.scroll_to_instant("eager_vp", 0.0, 700.0));
    full.update(|_, tx| tx.scroll_to_instant("eager_vp", 0.0, 700.0));
    for _ in 0..10 {
        rt.frame(1.0 / 120.0);
        full.frame(1.0 / 120.0);
    }
    assert!(
        rt.core().commit.virtual_inputs.keys().any(|p| p.ends_with("/eager_input")),
        "Pane A focused input should live in virtual_inputs while offscreen"
    );

    // Now scroll Pane B: Pane A is untouched, so Pane B MUST take CommitKind::Remount!
    let views0 = rt.state.views.get();
    let rebuilds0 = rt.stats.rebuilds;
    let remounts0 = rt.stats.remounts;
    let memos0 = rt.state.memo_builds.get();
    for step in 0..30 {
        rt.wheel(440.0, 130.0, -100.0);
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.wheel(440.0, 130.0, -100.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown_elements(&rt), shown_elements(&full), "isolated pane B step {step}");
    }
    assert_eq!(rt.state.views.get(), views0, "untouched ineligible Pane A must not force Pane B to run view");
    assert_eq!(rt.stats.rebuilds, rebuilds0, "untouched ineligible Pane A must not force rebuilds");
    assert!(rt.stats.remounts > remounts0, "Pane B scroll must record remount commits");
    assert!(
        rt.core().commit.virtual_inputs.keys().any(|p| p.ends_with("/eager_input")),
        "remounting Pane B must preserve Pane A's offscreen virtual_inputs"
    );

    // Trigger a rebuild after remounting Pane B: Pane A's memos must still be cached (0 rebuilds).
    rt.update(|a, _| a.tick += 1);
    rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.state.memo_builds.get(),
        memos0,
        "Pane A's memos must survive Pane B's remount commits without eviction"
    );
    assert_stats_sum(&rt);
}

#[test]
fn ineligible_virtual_items_on_scroll_xy_does_not_poison_sibling_virtual_rows() {
    struct StaticItems {
        keys: RefCell<Vec<String>>,
        version: Cell<u64>,
    }
    impl VirtualItems for StaticItems {
        fn version(&self) -> u64 { self.version.get() }
        fn keys(&self) -> Vec<String> { self.keys.borrow().clone() }
        fn build(&self, key: &str) -> El {
            row().w(400.0).h(30.0).child(text(key.to_owned()))
        }
    }
    struct App {
        views: Cell<u32>,
        items: Rc<StaticItems>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        // Pane A: virtual_items directly on scroll_xy (ineligible for remount).
        let pane_a = col()
            .key("items_xy")
            .w(240.0)
            .h_full()
            .scroll_xy()
            .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>);
        // Pane B: eligible virtual_rows.
        let pane_b = col()
            .key("list_vp")
            .grow(1.0)
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                    400,
                    28.0,
                    |_: &App, i| Cow::Owned(format!("r{i}")),
                    |_: &App, i| row().w_full().h(28.0).child(text(format!("Row {i}"))),
                ),
            );
        row().w_full().h_full().children([pane_a, pane_b])
    }

    let items = Rc::new(StaticItems {
        keys: RefCell::new((0..6).map(|i| format!("it{i}")).collect()),
        version: Cell::new(1),
    });
    let mut rt = Runtime::new(
        App { views: Cell::new(0), items: Rc::clone(&items) },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Scrolling Pane B remounts with 0 view runs even though Pane A is an ineligible virtual_items on scroll_xy.
    let views0 = rt.state.views.get();
    let remounts0 = rt.stats.remounts;
    for _ in 0..25 {
        rt.wheel(420.0, 120.0, -100.0);
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.state.views.get(), views0, "untouched virtual_items on scroll_xy must not block Pane B remount");
    assert!(rt.stats.remounts > remounts0);

    // Now Pane A itself changes its window: it falls back to Rebuild and warns once in debug builds.
    #[cfg(debug_assertions)]
    crate::tooling::perf_warn::take_log();
    let rebuilds_before = rt.stats.rebuilds;
    items.keys.borrow_mut().push("it6".into());
    items.version.set(2);
    rt.frame(1.0 / 120.0);
    assert!(rt.stats.rebuilds > rebuilds_before, "ineligible virtual_items window shift must fall back to Rebuild");
    #[cfg(debug_assertions)]
    {
        let log = crate::tooling::perf_warn::take_log();
        let fallback_warns: Vec<_> = log.iter().filter(|m| m.contains("forced a full view rebuild")).collect();
        assert_eq!(fallback_warns.len(), 1, "expected one debug warning naming items_xy, got {log:?}");
        assert!(fallback_warns[0].contains("items_xy"), "{}", fallback_warns[0]);
        // Repeating a window shift on the same container must not spam stderr.
        items.keys.borrow_mut().push("it7".into());
        items.version.set(3);
        rt.frame(1.0 / 120.0);
        let log2 = crate::tooling::perf_warn::take_log();
        assert!(
            log2.iter().all(|m| !m.contains("forced a full view rebuild")),
            "fallback warning must be one-shot per list, got {log2:?}"
        );
    }
    assert_stats_sum(&rt);
}

#[cfg(debug_assertions)]
#[test]
fn direct_in_growth_virtual_rows_warns_once_on_scroll_fallback_and_small_virtualize_stays_quiet() {
    // 1. Direct-in-growth nested virtual_rows warns once when its own window shifts on scroll.
    fn direct_growth_view(_: &(), _: &mut Cx<()>) -> El {
        let outer = col()
            .key("outer_list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                2,
                40.0,
                |_: &(), i| Cow::Owned(format!("o{i}")),
                |_: &(), i| {
                    if i == 0 {
                        col().key("inner_direct").w_full().growth(GrowthSpec::default()).virtual_rows(
                            200,
                            24.0,
                            |_: &(), j| Cow::Owned(format!("s{j}")),
                            |_: &(), j| row().w_full().h(24.0).child(text(format!("Step {j}"))),
                        )
                    } else {
                        row().w_full().h(40.0).child(text("Tail"))
                    }
                },
            );
        col().size(400.0, 200.0).child(
            col().key("vp").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(outer),
        )
    }

    crate::tooling::perf_warn::take_log();
    let mut rt = Runtime::new((), direct_growth_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..20 {
        rt.wheel(200.0, 100.0, -100.0);
        rt.frame(1.0 / 60.0);
    }
    let log = crate::tooling::perf_warn::take_log();
    let warns: Vec<_> = log.iter().filter(|m| m.contains("forced a full view rebuild")).collect();
    assert_eq!(warns.len(), 1, "expected exactly one fallback warning, got {log:?}");
    assert!(warns[0].contains("outer_list/o0") && warns[0].contains("growth"), "{}", warns[0]);

    // 2. Small eager .virtualize(..) list scrolling stays quiet (no remount-fallback warning).
    fn small_eager_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            col().key("vp").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("small_eager").w_full().growth(GrowthSpec::default()).virtualize(24.0)
                    .children((0..50).map(|i| row().key(format!("r{i}")).w_full().h(24.0).child(text(format!("R {i}"))))),
            ),
        )
    }
    let mut eager = Runtime::new((), small_eager_view, (300.0, 200.0), Env::new(true, 1.0));
    eager.frame(0.0);
    crate::tooling::perf_warn::take_log();
    for _ in 0..15 {
        eager.wheel(150.0, 100.0, -80.0);
        eager.frame(1.0 / 60.0);
    }
    let eager_log = crate::tooling::perf_warn::take_log();
    assert!(
        eager_log.iter().all(|m| !m.contains("forced a full view rebuild")),
        "small eager .virtualize(..) must not emit remount-fallback warning: {eager_log:?}"
    );
}

#[test]
fn frame_stats_counts_rebuilds_relayouts_and_remounts_exactly() {
    struct App {
        tick: u32,
        read_row0: bool,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        if s.read_row0 {
            let _ = cx.layout("r0");
        }
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                28.0,
                |_: &App, i| Cow::Owned(format!("r{i}")),
                |a: &App, i| row().w_full().h(28.0).child(text(format!("Row {i} ({})", a.tick))),
            );
        col().w_full().h_full().child(
            col().key("vp").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(rows),
        )
    }

    let mut rt = Runtime::new(App { tick: 0, read_row0: false }, view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.stats.commits, 1);
    assert_eq!(rt.stats.rebuilds, 1);
    assert_eq!(rt.stats.relayouts, 0);
    assert_eq!(rt.stats.remounts, 0);

    // Let initial overscan fill settle (takes Remount commits).
    while rt.frame(1.0 / 120.0) {}
    assert_stats_sum(&rt);

    // 1. Window width resize (height unchanged so virtual window stays put) -> pure Relayout.
    let (rb0, rl0, rm0) = (rt.stats.rebuilds, rt.stats.relayouts, rt.stats.remounts);
    rt.set_viewport((460.0, 240.0), 1.0);
    rt.commit.set_state_unchanged(true);
    assert_eq!(rt.commit_kind(&Tx::default()), CommitKind::Relayout);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.rebuilds, rb0, "width resize must not rebuild");
    assert_eq!(rt.stats.relayouts, rl0 + 1, "width resize must increment relayouts");
    assert_eq!(rt.stats.remounts, rm0, "width resize must not count as remount");
    assert_stats_sum(&rt);

    // 2. Virtual scroll -> pure Remount.
    let (rb1, rl1, rm1) = (rt.stats.rebuilds, rt.stats.relayouts, rt.stats.remounts);
    for _ in 0..25 {
        rt.wheel(200.0, 120.0, -100.0);
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.stats.rebuilds, rb1, "virtual scroll must not rebuild");
    assert_eq!(rt.stats.relayouts, rl1, "virtual scroll must not relayout");
    assert!(rt.stats.remounts > rm1, "virtual scroll must increment remounts");
    assert_stats_sum(&rt);

    // 3. State mutation -> Rebuild.
    let (rb2, rl2, rm2) = (rt.stats.rebuilds, rt.stats.relayouts, rt.stats.remounts);
    rt.update(|a, _| {
        a.tick += 1;
        a.read_row0 = true;
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.rebuilds, rb2 + 1, "state update must increment rebuilds");
    assert_eq!(rt.stats.relayouts, rl2);
    assert_eq!(rt.stats.remounts, rm2);
    assert_stats_sum(&rt);

    // 4. Scroll back to top so r0 re-mounts and its layout read flips from None -> Some:
    // settle_layout_reads discards the remount and runs a full Rebuild -> counted as rebuild, not remount.
    while rt.frame(1.0 / 120.0) {}
    let rb3 = rt.stats.rebuilds;
    for _ in 0..30 {
        rt.wheel(200.0, 120.0, 200.0);
        rt.frame(1.0 / 120.0);
    }
    assert!(rt.stats.rebuilds > rb3, "layout read flip during scroll must count as rebuild");
    assert_stats_sum(&rt);
}

#[test]
fn scroll_remount_reuses_spine_and_old_to_new_scratch_and_rest_shrinks_them() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                1_000,
                28.0,
                |_: &(), i| Cow::Owned(format!("r{i}")),
                |_: &(), i| row().w_full().h(28.0).child(text(format!("Row {i}")).key("lbl")),
            );
        col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let mut rt = Runtime::new((), view, (320.0, 224.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Warm up scratch capacity across initial scroll steps so mounted row count stabilizes.
    for _ in 0..4 {
        rt.wheel(160.0, 112.0, -84.0);
        rt.frame(1.0 / 120.0);
    }
    let spine_buf0 = (
        rt.commit.memo.remount_spine.as_ptr(),
        rt.commit.memo.remount_spine.capacity(),
    );
    let map_buf0 = (
        rt.commit.memo.remount_old_to_new.as_ptr(),
        rt.commit.memo.remount_old_to_new.capacity(),
    );
    assert!(spine_buf0.1 >= rt.tree.nodes.len());
    assert!(map_buf0.1 >= rt.tree.nodes.len());
    assert!(rt.commit.memo.remount_spine.is_empty());
    assert!(rt.commit.memo.remount_old_to_new.is_empty());

    let remounts_before = rt.stats.remounts;
    for _ in 0..12 {
        rt.wheel(160.0, 112.0, -56.0);
        rt.frame(1.0 / 120.0);
        assert_eq!(
            (
                rt.commit.memo.remount_spine.as_ptr(),
                rt.commit.memo.remount_spine.capacity(),
            ),
            spine_buf0,
            "remount_spine must reuse its heap buffer without reallocating across scroll frames"
        );
        assert_eq!(
            (
                rt.commit.memo.remount_old_to_new.as_ptr(),
                rt.commit.memo.remount_old_to_new.capacity(),
            ),
            map_buf0,
            "remount_old_to_new must reuse its heap buffer without reallocating across scroll frames"
        );
    }
    assert!(rt.stats.remounts > remounts_before);

    // Rest shrinks oversized scratch buffers back to their resting floor.
    rt.commit.memo.remount_spine.reserve(4096);
    rt.commit.memo.remount_old_to_new.reserve(4096);
    assert!(rt.commit.memo.remount_spine.capacity() >= 4096);
    assert!(rt.commit.memo.remount_old_to_new.capacity() >= 4096);
    rt.core_mut().rest();
    assert!(rt.commit.memo.remount_spine.capacity() <= 64);
    assert!(rt.commit.memo.remount_old_to_new.capacity() <= 64);
}

#[test]
fn retained_region_in_staying_virtual_row_remounts_and_leaving_or_entering_falls_back() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::RetainedRegion;
    use crate::el::el;

    struct State {
        row8: RetainedRegion,
        row45: RetainedRegion,
        tick: u32,
        views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        col().size(300.0, 200.0).child(
            col()
                .key("vp")
                .size(300.0, 200.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w(300.0).growth(GrowthSpec::default()).virtual_overscan(1.0, 0.5).virtual_rows(
                    60,
                    40.0,
                    |_: &State, i| Cow::Owned(format!("r{i}")),
                    |s: &State, i| match i {
                        8 => col().size(300.0, 40.0).child(
                            s.row8
                                .view("vr-8", |s: &State, _| {
                                    text(format!("r8:{}", s.tick)).key("vr8-txt").size(300.0, 40.0)
                                })
                                .size(300.0, 40.0),
                        ),
                        45 => col().size(300.0, 40.0).child(
                            s.row45
                                .view("vr-45", |s: &State, _| {
                                    text(format!("r45:{}", s.tick)).key("vr45-txt").size(300.0, 40.0)
                                })
                                .size(300.0, 40.0),
                        ),
                        _ => el().size(300.0, 40.0).child(text(format!("plain-{i}"))),
                    },
                )),
        )
    }

    let views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        State {
            row8: RetainedRegion::new(),
            row45: RetainedRegion::new(),
            tick: 0,
            views: Arc::clone(&views),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Let Frame 0's deferred unpinned overscan fill settle so offscreen overscan row 8 mounts.
    while rt.frame(1.0 / 120.0) {}
    assert!(rt.state.row8.is_mounted(), "row 8 retained region must mount initially");
    assert!(!rt.state.row45.is_mounted());

    let r8_unmounts = Arc::new(AtomicUsize::new(0));
    let unmount_flag = Arc::clone(&r8_unmounts);
    let _ = rt.state.row8.on_unmount(move || {
        unmount_flag.fetch_add(1, Ordering::Relaxed);
    });

    // 1. Scroll to offset 320: rows 0..3 leave above (shifting row 8's child position) while row 8
    //    stays mounted and only plain rows enter below -> must stay on CommitKind::Remount.
    let (rb0, rm0, v0) = (rt.stats.rebuilds, rt.stats.remounts, views.load(Ordering::Relaxed));
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 320.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.rebuilds, rb0, "staying RetainedRegion row must stay on CommitKind::Remount");
    assert_eq!(views.load(Ordering::Relaxed), v0, "root view must not re-run when RetainedRegion row stays");
    assert!(rt.stats.remounts > rm0, "scroll with staying RetainedRegion row must count as remount");
    assert!(rt.state.row8.is_mounted(), "staying RetainedRegion row must remain mounted");
    assert_eq!(r8_unmounts.load(Ordering::Relaxed), 0);

    // Subsequent isolated RetainedRegion splice on the staying row must still resolve its path cleanly.
    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.row8.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.rebuilds, rb0, "isolated splice on staying row must not rebuild");
    assert_eq!(rt.retained_stats().splices, 1, "staying row RetainedRegion must splice cleanly after Remount");
    let vr8_text = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vr8-txt") && !e.exiting)
        .and_then(|e| e.text);
    assert_eq!(vr8_text.as_deref(), Some("r8:1"));

    // 2. Scroll to offset 960 so row 8 leaves (and only plain rows enter; row 45 stays unmounted):
    //    must fall back to full Rebuild so row 8 disconnects and fires `on_unmount`.
    let rb1 = rt.stats.rebuilds;
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 960.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.stats.rebuilds > rb1, "leaving RetainedRegion row must fall back to full Rebuild");
    assert!(!rt.state.row8.is_mounted(), "leaving RetainedRegion row must disconnect");
    assert!(!rt.state.row45.is_mounted(), "row 45 must still be outside the mounted window");
    assert_eq!(r8_unmounts.load(Ordering::Relaxed), 1, "leaving RetainedRegion must fire on_unmount");

    // 3. Scroll to offset 1760 so row 45 enters (with no mounted RetainedRegion leaving):
    //    must fall back via `replayed.retained_seen` so row 45 expands and mounts.
    let rb2 = rt.stats.rebuilds;
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 1760.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.stats.rebuilds > rb2, "entering RetainedRegion row must fall back to full Rebuild");
    assert!(rt.state.row45.is_mounted(), "entering RetainedRegion row must mount");
}

#[test]
fn cloned_entering_retained_region_row_falls_back_from_remount() {
    use crate::RetainedRegion;
    use crate::el::el;

    struct State {
        header: RetainedRegion,
        row45: RetainedRegion,
        cached_row45: El,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 240.0)
            .child(
                s.header
                    .view("hdr", |s: &State, _| text(format!("hdr:{}", s.tick)).key("hdr-txt").size(300.0, 40.0))
                    .size(300.0, 40.0),
            )
            .child(
                col()
                    .key("vp")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec::default())
                    .child(col().key("list").w(300.0).growth(GrowthSpec::default()).virtual_overscan(1.0, 0.5).virtual_rows(
                        60,
                        40.0,
                        |_: &State, i| Cow::Owned(format!("r{i}")),
                        |s: &State, i| {
                            if i == 45 {
                                // Cloned pre-built El bypasses `RetainedRegion::view` during `build_rows`,
                                // so `replayed.retained_seen` stays false; `may_have_retained_in` must catch it.
                                s.cached_row45.clone()
                            } else {
                                el().size(300.0, 40.0).child(text(format!("plain-{i}")))
                            }
                        },
                    )),
            )
    }

    let row45 = RetainedRegion::new();
    let cached_row45 = col().size(300.0, 40.0).child(
        row45
            .view("vr-45", |s: &State, _| text(format!("r45:{}", s.tick)).key("vr45-txt").size(300.0, 40.0))
            .size(300.0, 40.0),
    );
    let mut rt = Runtime::new(
        State { header: RetainedRegion::new(), row45, cached_row45, tick: 0 },
        view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.header.is_mounted());
    assert!(!rt.state.row45.is_mounted());

    let rb0 = rt.stats.rebuilds;
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 1760.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.stats.rebuilds > rb0, "cloned entering RetainedRegion row must fall back to full Rebuild");
    assert!(rt.state.row45.is_mounted(), "cloned entering RetainedRegion row must expand and mount");
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("vr45-txt") && !e.exiting),
        "cloned entering RetainedRegion child must mount"
    );

    // Let any deferred overscan fill finish, then verify isolated splice and unmount/remount cycle.
    while rt.frame(1.0 / 120.0) {}
    let rb1 = rt.stats.rebuilds;
    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        let _ = s.row45.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.rebuilds, rb1, "isolated splice on cloned row45 must not rebuild");
    assert_eq!(rt.retained_stats().splices, 1, "cloned row45 must splice cleanly");
    let vr45_text = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vr45-txt") && !e.exiting)
        .and_then(|e| e.text);
    assert_eq!(vr45_text.as_deref(), Some("r45:1"));

    // Scroll back to top so cloned row 45 unmounts, then return and verify clean remount.
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 0.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.row45.is_mounted(), "cloned row45 must unmount when scrolled out");

    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 1760.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.row45.is_mounted(), "cloned row45 must remount when scrolled back in");
    let live_vr45: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref() == Some("vr45-txt") && !e.exiting)
        .collect();
    assert_eq!(live_vr45.len(), 1, "cloned row45 must mount exactly one child");
    assert_eq!(live_vr45[0].text.as_deref(), Some("r45:1"));
}

#[test]
fn eager_virtualize_does_not_mount_offscreen_retained_region_and_unmounts_on_scroll_out() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::RetainedRegion;
    use crate::el::el;

    struct State {
        row0: RetainedRegion,
        row30: RetainedRegion,
        builds0: Arc<AtomicUsize>,
        builds30: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows: Vec<El> = (0..40)
            .map(|i| match i {
                0 => {
                    let b = Arc::clone(&s.builds0);
                    col().key("r0").size(300.0, 40.0).child(
                        s.row0
                            .view("ev-0", move |_: &State, _| {
                                b.fetch_add(1, Ordering::Relaxed);
                                text("ev0").key("ev0-txt").size(300.0, 40.0)
                            })
                            .size(300.0, 40.0),
                    )
                }
                30 => {
                    let b = Arc::clone(&s.builds30);
                    col().key("r30").size(300.0, 40.0).child(
                        s.row30
                            .view("ev-30", move |_: &State, _| {
                                b.fetch_add(1, Ordering::Relaxed);
                                text("ev30").key("ev30-txt").size(300.0, 40.0)
                            })
                            .size(300.0, 40.0),
                    )
                }
                _ => el().key(format!("r{i}")).size(300.0, 40.0).child(text(format!("p-{i}"))),
            })
            .collect();
        col().size(300.0, 200.0).child(
            col().key("vp").size(300.0, 200.0).scroll(ScrollSpec::default()).child(
                col().key("list").w(300.0).growth(GrowthSpec::default()).virtual_overscan(1.0, 0.5).virtualize(40.0).children(rows),
            ),
        )
    }

    let builds0 = Arc::new(AtomicUsize::new(0));
    let builds30 = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        State {
            row0: RetainedRegion::new(),
            row30: RetainedRegion::new(),
            builds0: Arc::clone(&builds0),
            builds30: Arc::clone(&builds30),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.row0.is_mounted(), "visible eager virtualize row0 must mount");
    assert_eq!(builds0.load(Ordering::Relaxed), 1);
    assert!(!rt.state.row30.is_mounted(), "offscreen eager virtualize row30 must stay unmounted");
    assert_eq!(builds30.load(Ordering::Relaxed), 0, "offscreen eager virtualize builder must not run");

    let unmounts0 = Arc::new(AtomicUsize::new(0));
    let u0 = Arc::clone(&unmounts0);
    let _ = rt.state.row0.on_unmount(move || { u0.fetch_add(1, Ordering::Relaxed); });

    rt.update_if(|_, tx| { tx.instant(); tx.scroll_to_y("vp", 1200.0); false });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.row0.is_mounted(), "scrolled-off eager virtualize row0 must unmount");
    assert_eq!(unmounts0.load(Ordering::Relaxed), 1, "scrolled-off eager virtualize row0 must fire on_unmount");
    assert!(rt.state.row30.is_mounted(), "scrolled-in eager virtualize row30 must mount");
    assert_eq!(builds30.load(Ordering::Relaxed), 1);
}
