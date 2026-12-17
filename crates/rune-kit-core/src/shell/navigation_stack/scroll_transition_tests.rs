use rune::{Cx, Direction, El, Env, Runtime, ScrollSpec, TouchPhase, col, el, text};

use super::{
    NavigationPage, NavigationPhase, NavigationStack, NavigationStackState, page_offsets,
};
use crate::{Button, Kit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Home,
    Detail(u32),
}

struct ScrollApp {
    nav: NavigationStackState<Route>,
    direction: Direction,
    pointer_edge_swipe: bool,
}

impl ScrollApp {
    fn new(direction: Direction) -> Self {
        Self { nav: NavigationStackState::new(Route::Home), direction, pointer_edge_swipe: false }
    }
}

fn scrollable_list(vp_key: &str, count: usize, row_h: f32) -> El {
    let rows = col().w_full().children((0..count).map(|i| {
        el().key(format!("{vp_key}-row-{i}")).w_full().h(row_h).child(text(format!("Row {i}")))
    }));
    col()
        .key(vp_key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(rows)
}

fn scroll_view(s: &ScrollApp, cx: &mut Cx<ScrollApp>) -> El {
    let k = Kit::neutral(true);
    NavigationStack::new("nav", &s.nav)
        .with_cx(cx)
        .direction(s.direction)
        .pointer_edge_swipe(s.pointer_edge_swipe)
        .page(|r| match r {
            Route::Home => NavigationPage::new("home", "Home", scrollable_list("home-vp", 40, 40.0)),
            Route::Detail(n) => NavigationPage::new(
                format!("detail-{n}"),
                format!("Item {n}"),
                scrollable_list(&format!("detail-{n}-vp"), 40, 40.0),
            ),
        })
        .bind(|s: &mut ScrollApp| &mut s.nav)
        .build(&k)
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn scroll_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    rt.scroll_offset_f64(key).expect("scroll viewport offset").1
}

fn presented_x<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.presented(key).expect("presented element").0[0]
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn push_and_settled_pop_preserve_scroll_and_slide_smoothly_from_first_frame() {
    let mut rt = Runtime::new(ScrollApp::new(Direction::Ltr), scroll_view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.scroll_to_instant("home-vp", 0.0, 260.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "home-vp") - 260.0).abs() < 1.0);

    // Push Detail(1): frame 1 mounts at x = width while underlay glides toward parallax;
    // frame 2 releases the live-only spring inward with zero extra commits.
    rt.update(|s, tx| drop(s.nav.push_at(Route::Detail(1), tx.clock())));
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::Pushing { .. }));
    assert!(
        (scroll_y(&rt, "home-vp") - 260.0).abs() < 1.0,
        "home scroll offset must survive push: got {}",
        scroll_y(&rt, "home-vp")
    );
    let rest = page_offsets(0.0, 400.0, rt.state.nav.swipe_config(), false);
    let detail_push_x0 = presented_x(&rt, "nav-page-detail-1");
    let home_push_x1 = presented_x(&rt, "nav-page-home");
    assert!(
        (detail_push_x0 - 400.0).abs() < 1.0,
        "pushed page must mount snapped at incoming edge width (400), got {detail_push_x0}"
    );
    assert!(
        home_push_x1 < -0.5 && home_push_x1 > rest.underlay_x - 1.0,
        "underlay must glide toward parallax ({}) on frame 1, got {home_push_x1}",
        rest.underlay_x
    );

    let commits_after_push = rt.stats.commits;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_after_push, "push spring release must stay live_only");
    let detail_push_x1 = presented_x(&rt, "nav-page-detail-1");
    assert!(
        detail_push_x1 > 20.0 && detail_push_x1 < 399.0,
        "pushed page must spring inward from width on its Live track, got {detail_push_x1}"
    );

    // Settle push to Idle: covered Home stays hidden with scroll preserved and excluded from a11y.
    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.nav.phase().is_idle());
    assert!(
        (scroll_y(&rt, "home-vp") - 260.0).abs() < 1.0,
        "covered home scroll must survive in Idle: got {}",
        scroll_y(&rt, "home-vp")
    );
    let (hidden_home_rect, _) = rt.presented("nav-page-home").expect("covered home remains mounted");
    assert_eq!(hidden_home_rect, [0.0; 4], "covered home must be hidden with zero drawn rect");
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "nav-page-home").is_none(), "covered home must be excluded from a11y");

    // Scroll Detail(1), then trigger a settled pop.
    rt.update(|_, tx| tx.scroll_to_instant("detail-1-vp", 0.0, 180.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "detail-1-vp") - 180.0).abs() < 1.0);

    rt.update(|s, tx| drop(s.nav.pop_at(tx.clock())));
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::Popping { .. }));
    assert!((scroll_y(&rt, "home-vp") - 260.0).abs() < 1.0);
    assert!((scroll_y(&rt, "detail-1-vp") - 180.0).abs() < 1.0);

    let dep_x1 = presented_x(&rt, "nav-page-detail-1");
    let rev_x1 = presented_x(&rt, "nav-page-home");
    assert!(
        dep_x1 > 0.5 && dep_x1 < 360.0,
        "settled pop must slide departing page from 0 on frame 1 (no snap off-screen), got {dep_x1}"
    );
    assert!(
        rev_x1 > rest.underlay_x && rev_x1 < -1.0,
        "settled pop must glide revealed page from underlay parallax ({}) toward 0 on frame 1, got {rev_x1}",
        rest.underlay_x
    );

    rt.frame(0.05);
    let dep_x2 = presented_x(&rt, "nav-page-detail-1");
    let rev_x2 = presented_x(&rt, "nav-page-home");
    assert!(dep_x2 > dep_x1, "departing page continues sliding rightward: {dep_x1} -> {dep_x2}");
    assert!(rev_x2 > rev_x1, "revealed page continues gliding toward 0: {rev_x1} -> {rev_x2}");

    // Settle pop to Idle: departed page unmounts and Home lands at x = 0 with scroll intact.
    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.presented("nav-page-detail-1").is_none(), "departed page unmounts after pop settles");
    assert!(presented_x(&rt, "nav-page-home").abs() < 0.5);
    assert!((scroll_y(&rt, "home-vp") - 260.0).abs() < 1.0);
}

#[test]
fn committed_and_cancelled_edge_swipes_keep_scroll_and_x_continuity() {
    let mut rt = Runtime::new(ScrollApp::new(Direction::Ltr), scroll_view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.scroll_to_instant("home-vp", 0.0, 220.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        drop(s.nav.push_at(Route::Detail(1), tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant("detail-1-vp", 0.0, 140.0));
    rt.frame(0.0);

    // Partial drag below threshold -> cancelled swipe springs smoothly back without scroll loss.
    rt.touch(1, TouchPhase::Started, 6.0, 300.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 86.0, 300.0, 0.4);
    rt.frame(0.4);
    assert!(rt.state.nav.is_swiping());
    assert!((scroll_y(&rt, "home-vp") - 220.0).abs() < 1.0);
    assert!((scroll_y(&rt, "detail-1-vp") - 140.0).abs() < 1.0);
    let swipe_x = presented_x(&rt, "nav-page-detail-1");
    assert!(swipe_x > 50.0, "front page follows swipe drag: {swipe_x}");

    rt.touch(1, TouchPhase::Ended, 86.0, 300.0, 0.6);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::CancellingSwipe { .. }));
    let cancel_x1 = presented_x(&rt, "nav-page-detail-1");
    assert!(
        cancel_x1 > 1.0 && cancel_x1 < swipe_x + 1.0,
        "cancelled swipe must spring back from release x={swipe_x}, got {cancel_x1}"
    );
    assert!((scroll_y(&rt, "home-vp") - 220.0).abs() < 1.0);
    assert!((scroll_y(&rt, "detail-1-vp") - 140.0).abs() < 1.0);

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!((scroll_y(&rt, "home-vp") - 220.0).abs() < 1.0);
    assert!((scroll_y(&rt, "detail-1-vp") - 140.0).abs() < 1.0);

    // Drag past commit threshold -> committed pop continues smoothly from drag position.
    rt.touch(2, TouchPhase::Started, 5.0, 300.0, 2.0);
    rt.touch(2, TouchPhase::Moved, 205.0, 300.0, 2.4);
    rt.frame(0.4);
    let commit_top_x = presented_x(&rt, "nav-page-detail-1");
    let commit_home_x = presented_x(&rt, "nav-page-home");
    assert!(commit_top_x > 180.0 && commit_home_x < -10.0);

    rt.touch(2, TouchPhase::Ended, 205.0, 300.0, 2.5);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::Popping { .. }));
    let dep_x1 = presented_x(&rt, "nav-page-detail-1");
    let rev_x1 = presented_x(&rt, "nav-page-home");
    assert!(
        dep_x1 > commit_top_x - 1.0 && dep_x1 < 395.0,
        "committed swipe must continue smoothly from {commit_top_x}, got {dep_x1}"
    );
    assert!(
        rev_x1 > commit_home_x && rev_x1 < -1.0,
        "revealed page must glide smoothly from {commit_home_x} toward 0, got {rev_x1}"
    );
    assert!((scroll_y(&rt, "home-vp") - 220.0).abs() < 1.0);
    assert!((scroll_y(&rt, "detail-1-vp") - 140.0).abs() < 1.0);

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.presented("nav-page-detail-1").is_none());
    assert!((scroll_y(&rt, "home-vp") - 220.0).abs() < 1.0);
}

#[test]
fn rtl_push_and_settled_pop_preserve_scroll_and_mirrored_slide_direction() {
    let mut rt = Runtime::new(ScrollApp::new(Direction::Rtl), scroll_view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.scroll_to_instant("home-vp", 0.0, 200.0));
    rt.frame(0.0);

    rt.update(|s, tx| drop(s.nav.push_at(Route::Detail(2), tx.clock())));
    rt.frame(1.0 / 60.0);
    let rest = page_offsets(0.0, 400.0, rt.state.nav.swipe_config(), true);
    let detail_x0 = presented_x(&rt, "nav-page-detail-2");
    let home_x1 = presented_x(&rt, "nav-page-home");
    assert!(
        (detail_x0 + 400.0).abs() < 1.0,
        "RTL pushed page starts snapped at -width (-400), got {detail_x0}"
    );
    assert!(
        home_x1 > 0.5 && home_x1 < rest.underlay_x + 1.0,
        "RTL underlay glides toward positive parallax ({}), got {home_x1}",
        rest.underlay_x
    );
    assert!((scroll_y(&rt, "home-vp") - 200.0).abs() < 1.0);

    rt.frame(1.0 / 60.0);
    let detail_x1 = presented_x(&rt, "nav-page-detail-2");
    assert!(
        detail_x1 < -20.0 && detail_x1 > -399.0,
        "RTL pushed page springs inward from -width toward 0, got {detail_x1}"
    );

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.scroll_to_instant("detail-2-vp", 0.0, 150.0));
    rt.frame(0.0);

    rt.update(|s, tx| drop(s.nav.pop_at(tx.clock())));
    rt.frame(1.0 / 60.0);
    let dep_x1 = presented_x(&rt, "nav-page-detail-2");
    let rev_x1 = presented_x(&rt, "nav-page-home");
    assert!(
        dep_x1 < -0.5 && dep_x1 > -380.0,
        "RTL departing page slides leftward from 0 on frame 1, got {dep_x1}"
    );
    assert!(
        rev_x1 > 1.0 && rev_x1 < rest.underlay_x,
        "RTL revealed page glides from positive parallax ({}) toward 0 on frame 1, got {rev_x1}",
        rest.underlay_x
    );
    assert!((scroll_y(&rt, "home-vp") - 200.0).abs() < 1.0);
    assert!((scroll_y(&rt, "detail-2-vp") - 150.0).abs() < 1.0);

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(presented_x(&rt, "nav-page-home").abs() < 0.5);
    assert!((scroll_y(&rt, "home-vp") - 200.0).abs() < 1.0);
}

#[test]
fn fit_content_keeps_covered_scroll_and_contributes_zero_hidden_height() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Step {
        Short,
        Tall,
    }
    struct FitScrollApp {
        nav: NavigationStackState<Step>,
    }
    fn fit_scroll_view(s: &FitScrollApp, cx: &mut Cx<FitScrollApp>) -> El {
        let k = Kit::neutral(true);
        let list = |vp: &str, h: f32| {
            let rows = col().w_full().children((0..20).map(|i| {
                el().key(format!("{vp}-row-{i}")).w_full().h(40.0).child(text(format!("Row {i}")))
            }));
            col()
                .key(vp)
                .w_full()
                .h(h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(rows)
        };
        let stack = NavigationStack::new("fit-scroll", &s.nav)
            .with_cx(cx)
            .fit_content()
            .page(|step| match step {
                Step::Short => NavigationPage::new("short", "Short", list("short-vp", 100.0)),
                Step::Tall => NavigationPage::new("tall", "Tall", list("tall-vp", 240.0)),
            })
            .bind(|s: &mut FitScrollApp| &mut s.nav)
            .build(&k);
        col().w_full().h_full().child(col().key("card").w(360.0).child(stack))
    }

    let mut rt = Runtime::new(
        FitScrollApp { nav: NavigationStackState::new(Step::Short) },
        fit_scroll_view,
        (500.0, 700.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let (bar_rect, _) = rt.presented("fit-scroll-bar").expect("bar");
    let h_short = bar_rect[3] + 100.0;
    let h_tall = bar_rect[3] + 240.0;
    rt.update(|_, tx| tx.scroll_to_instant("short-vp", 0.0, 160.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "short-vp") - 160.0).abs() < 1.0);

    // Push taller step and settle: covered Short adds zero height and retains scroll offset.
    rt.update(|s, tx| drop(s.nav.push_at(Step::Tall, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (nav_tall, _) = rt.presented("fit-scroll").expect("nav at tall step");
    assert!(
        (nav_tall[3] - h_tall).abs() < 0.5,
        "hidden covered page must contribute zero FitContent height: expected {h_tall}, got {}",
        nav_tall[3]
    );
    assert!((scroll_y(&rt, "short-vp") - 160.0).abs() < 1.0);

    // Pop back: departing Tall slides out while Short glides back with its scroll offset intact.
    rt.update(|s, tx| drop(s.nav.pop_at(tx.clock())));
    rt.frame(1.0 / 60.0);
    let (card_rect, _) = rt.presented("card").expect("card rect");
    let dep_x1 = presented_x(&rt, "fit-scroll-page-tall");
    let rev_x1 = presented_x(&rt, "fit-scroll-page-short");
    assert!(
        dep_x1 > card_rect[0] + 0.5 && dep_x1 < card_rect[0] + 340.0,
        "FitContent departing page slides rightward on frame 1: {dep_x1} vs card_x={}",
        card_rect[0]
    );
    assert!(
        rev_x1 < card_rect[0] - 1.0,
        "FitContent revealed page glides from underlay parallax on frame 1: {rev_x1} vs card_x={}",
        card_rect[0]
    );
    assert!((scroll_y(&rt, "short-vp") - 160.0).abs() < 1.0);

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (nav_back, _) = rt.presented("fit-scroll").expect("nav back at short step");
    assert!((nav_back[3] - h_short).abs() < 0.5);
    assert!((scroll_y(&rt, "short-vp") - 160.0).abs() < 1.0);
}

#[test]
fn mid_push_pop_reversal_uses_single_live_track_with_zero_double_offset_jump() {
    let mut rt = Runtime::new(ScrollApp::new(Direction::Ltr), scroll_view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.scroll_to_instant("home-vp", 0.0, 240.0));
    rt.frame(0.0);

    // Push Detail(3): frame 1 mounts at 400; frame 2 springs partway inward on the single Live track.
    rt.update(|s, tx| drop(s.nav.push_at(Route::Detail(3), tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.frame(0.08);
    let detail_mid = presented_x(&rt, "nav-page-detail-3");
    let home_mid = presented_x(&rt, "nav-page-home");
    assert!(detail_mid > 20.0 && detail_mid < 380.0, "mid-push detail x: {detail_mid}");
    assert!(home_mid < -2.0 && home_mid > -118.0, "mid-push home x: {home_mid}");

    // Pop mid-push and inspect at dt = 0: zero double-offset jump on reversal commit.
    rt.update(|s, tx| drop(s.nav.pop_at(tx.clock())));
    rt.frame(0.0);
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::Popping { .. }));
    let detail_at_reversal = presented_x(&rt, "nav-page-detail-3");
    let home_at_reversal = presented_x(&rt, "nav-page-home");
    assert!(
        (detail_at_reversal - detail_mid).abs() < 0.5,
        "mid-push pop commit must preserve exact x={detail_mid} without double-offset jump, got {detail_at_reversal}"
    );
    assert!(
        (home_at_reversal - home_mid).abs() < 0.5,
        "mid-push pop commit must preserve exact home x={home_mid}, got {home_at_reversal}"
    );
    assert!((scroll_y(&rt, "home-vp") - 240.0).abs() < 1.0);

    // Stepping forward turns the single spring smoothly outward toward width and Home back toward 0.
    rt.frame(1.0 / 60.0);
    let detail_rev1 = presented_x(&rt, "nav-page-detail-3");
    let home_rev1 = presented_x(&rt, "nav-page-home");
    rt.frame(0.15);
    let detail_rev2 = presented_x(&rt, "nav-page-detail-3");
    let home_rev2 = presented_x(&rt, "nav-page-home");
    assert!(detail_rev2 > detail_rev1, "reversed departing page moves rightward: {detail_rev1} -> {detail_rev2}");
    assert!(home_rev2 > home_rev1, "reversed underlay glides back toward 0: {home_rev1} -> {home_rev2}");
    assert!((scroll_y(&rt, "home-vp") - 240.0).abs() < 1.0);

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.presented("nav-page-detail-3").is_none());
    assert!(presented_x(&rt, "nav-page-home").abs() < 0.5);
    assert!((scroll_y(&rt, "home-vp") - 240.0).abs() < 1.0);
}

#[test]
fn duplicate_keys_never_collide_with_authored_suffixes_or_renumber_on_multi_pop() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DupRoute {
        DetailFirst,
        DetailOne,
        DetailSecond,
    }
    struct DupApp {
        nav: NavigationStackState<DupRoute>,
    }
    fn dup_view(s: &DupApp, cx: &mut Cx<DupApp>) -> El {
        let k = Kit::neutral(true);
        NavigationStack::new("dup", &s.nav)
            .with_cx(cx)
            .page(|r| match r {
                DupRoute::DetailFirst => NavigationPage::new("detail", "First", scrollable_list("vp-first", 40, 40.0)),
                DupRoute::DetailOne => NavigationPage::new("detail-1", "One", scrollable_list("vp-one", 40, 40.0))
                    .trailing(Button::new("Act").on_press(|_: &mut DupApp| {}).build(&k).key("dup-act")),
                DupRoute::DetailSecond => NavigationPage::new("detail", "Second", scrollable_list("vp-second", 40, 40.0)),
            })
            .bind(|s: &mut DupApp| &mut s.nav)
            .build(&k)
    }

    let mut rt = Runtime::new(
        DupApp { nav: NavigationStackState::new(DupRoute::DetailFirst) },
        dup_view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // 1. Scroll first "detail", push authored "detail-1", scroll it, then push a second "detail".
    rt.update(|_, tx| tx.scroll_to_instant("vp-first", 0.0, 210.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        drop(s.nav.push_at(DupRoute::DetailOne, tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant("vp-one", 0.0, 140.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        drop(s.nav.push_at(DupRoute::DetailSecond, tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant("vp-second", 0.0, 95.0));
    rt.frame(0.0);

    // All three simultaneous slots have distinct keys (no collision between "detail" #2 and "detail-1").
    assert!(presented_x(&rt, "dup-page-dup#1-detail").abs() < 0.5);
    assert_eq!(rt.presented("dup-page-detail").map(|(r, _)| r), Some([0.0; 4]));
    assert_eq!(rt.presented("dup-page-detail-1").map(|(r, _)| r), Some([0.0; 4]));
    assert!((scroll_y(&rt, "vp-first") - 210.0).abs() < 1.0);
    assert!((scroll_y(&rt, "vp-one") - 140.0).abs() < 1.0);
    assert!((scroll_y(&rt, "vp-second") - 95.0).abs() < 1.0);

    // 2. Multi-page pop_to_root: departing second "detail" keeps its own `dup-page-dup#1-detail`
    //    slot key (never renumbered to `dup-page-detail`), slides out from 0, and first "detail"
    //    glides in from parallax with scroll intact.
    rt.update(|s, tx| drop(s.nav.pop_to_root_at(tx.clock())));
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::Popping { .. }));
    assert!(rt.presented("dup-page-detail-1").is_none(), "intermediate popped page unmounts");
    let dep_x1 = presented_x(&rt, "dup-page-dup#1-detail");
    let rev_x1 = presented_x(&rt, "dup-page-detail");
    assert!(dep_x1 > 0.5 && dep_x1 < 380.0, "departing duplicate slides out from 0: {dep_x1}");
    assert!(rev_x1 < -1.0, "first detail glides back from parallax: {rev_x1}");
    assert!((scroll_y(&rt, "vp-first") - 210.0).abs() < 1.0);
    assert!((scroll_y(&rt, "vp-second") - 95.0).abs() < 1.0);

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.presented("dup-page-dup#1-detail").is_none());
    assert!(presented_x(&rt, "dup-page-detail").abs() < 0.5);
    assert!((scroll_y(&rt, "vp-first") - 210.0).abs() < 1.0);
}

#[test]
fn pointer_edge_swipe_strip_uses_full_stack_width_not_24pt_strip() {
    let mut app = ScrollApp::new(Direction::Ltr);
    app.pointer_edge_swipe = true;
    let mut rt = Runtime::new(app, scroll_view, (390.0, 640.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.scroll_to_instant("home-vp", 0.0, 175.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        drop(s.nav.push_at(Route::Detail(1), tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);

    let (strip_rect, _) = rt.presented("nav-edge-strip").expect("24-pt pointer edge strip");
    assert!(strip_rect[0].abs() < 0.5 && strip_rect[1].abs() < 0.5, "LTR strip pins to top-left: {strip_rect:?}");
    assert!((strip_rect[2] - 24.0).abs() < 0.5, "strip width is 24 pt, got {}", strip_rect[2]);
    assert!((strip_rect[3] - 640.0).abs() < 0.5, "strip spans full 640 pt height, got {}", strip_rect[3]);

    // Begin dragging on the 24-pt strip and move 16 pt: progress must divide by 390 pt, not 24 pt.
    rt.pointer_down(10.0, 320.0);
    rt.frame(0.0);
    rt.pointer_move(26.0, 320.0);
    rt.frame(0.3);
    assert!(rt.state.nav.is_swiping(), "pointer edge strip drag entered Swiping phase");
    assert!(
        rt.state.nav.swipe_progress() < 0.10,
        "16 pt drag on 390 pt stack must have progress < 0.10 (not 16/24 = 0.67), got {}",
        rt.state.nav.swipe_progress()
    );

    // Drag across 200 pt (> 35% of 390 pt) and release to commit dismissal across the full 390 pt.
    rt.pointer_move(210.0, 320.0);
    rt.frame(0.3);
    let mid_drag_x = presented_x(&rt, "nav-page-detail-1");
    assert!(mid_drag_x > 180.0, "drag tracks full 200 pt travel (not clamped to 24 pt), got {mid_drag_x}");
    assert!(
        (rt.state.nav.swipe_progress() - (200.0 / 390.0)).abs() < 0.05,
        "progress tracks full 390 pt width: {}",
        rt.state.nav.swipe_progress()
    );

    rt.pointer_up(210.0, 320.0);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::Popping { .. }));

    // Let the departure spring settle while Popping stays mounted: it must approach 390 pt, not 24 pt.
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    let dismissed_x = presented_x(&rt, "nav-page-detail-1");
    assert!(
        dismissed_x > 350.0,
        "committed pointer edge swipe must dismiss across full 390 pt width (not 24 pt), got {dismissed_x}"
    );
    assert!((scroll_y(&rt, "home-vp") - 175.0).abs() < 1.0);

    // RTL edge strip pins to the full-height right edge (x = 390 - 24 = 366, y = 0, w = 24, h = 640).
    let mut rtl_app = ScrollApp::new(Direction::Rtl);
    rtl_app.pointer_edge_swipe = true;
    let mut rtl_rt = Runtime::new(rtl_app, scroll_view, (390.0, 640.0), Env::new(true, 1.0));
    settle(&mut rtl_rt);
    rtl_rt.update(|s, tx| {
        drop(s.nav.push_at(Route::Detail(1), tx.clock()));
        s.nav.settle();
    });
    settle(&mut rtl_rt);
    let (rtl_strip, _) = rtl_rt.presented("nav-edge-strip").expect("RTL pointer edge strip");
    assert!(
        (rtl_strip[0] - 366.0).abs() < 0.5 && rtl_strip[1].abs() < 0.5,
        "RTL strip pins to top-right: {rtl_strip:?}"
    );
    assert!((rtl_strip[2] - 24.0).abs() < 0.5, "RTL strip width is 24 pt, got {}", rtl_strip[2]);
    assert!((rtl_strip[3] - 640.0).abs() < 0.5, "RTL strip spans full 640 pt height, got {}", rtl_strip[3]);
}
