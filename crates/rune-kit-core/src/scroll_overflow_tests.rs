use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Env, Runtime, col};

use super::*;

struct App {
    count: usize,
    kit: Kit,
    pressed: Vec<usize>,
}

impl App {
    fn new(count: usize, kit: Kit) -> Self {
        Self { count, kit, pressed: Vec::new() }
    }
}

fn view(s: &App, _: &mut rune::Cx<App>) -> El {
    let items = (0..s.count).map(|i| {
        el().key(format!("item{i}"))
            .w(100.0)
            .h(28.0)
            .on_press(move |a: &mut App| a.pressed.push(i))
    });
    let viewport = row().scroll_x().child(row().key("list").children(items));
    col()
        .size(300.0, 100.0)
        .child(ScrollOverflow::new("strip", viewport).build(&s.kit).w(300.0).h(28.0))
}

fn app(count: usize, reduced_motion: bool, kit: Kit) -> Runtime<App> {
    let mut rt = Runtime::new(App::new(count, kit), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(reduced_motion);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
}

fn rect(rt: &Runtime<App>, key: &str) -> [f32; 4] {
    rt.presented(key).unwrap_or_else(|| panic!("no {key}")).0
}

fn opacity(rt: &Runtime<App>, key: &str) -> f32 {
    rt.presented(key).unwrap_or_else(|| panic!("no {key}")).1
}

fn press(rt: &mut Runtime<App>, key: &str) {
    let r = rect(rt, key);
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn scrolled(rt: &Runtime<App>) -> f32 {
    rect(rt, "strip")[0] - rect(rt, "list")[0]
}

#[test]
fn no_overflow_hides_both_chevrons() {
    let rt = app(2, false, Kit::neutral(true));
    assert_eq!(opacity(&rt, "overflow-start"), 0.0, "start hidden when content fits");
    assert_eq!(opacity(&rt, "overflow-end"), 0.0, "end hidden when content fits");
}

#[test]
fn chevron_visibility_tracks_start_middle_and_end() {
    let mut rt = app(10, false, Kit::neutral(true));
    assert_eq!(opacity(&rt, "overflow-start"), 0.0, "nothing is past the start");
    assert!(opacity(&rt, "overflow-end") > 0.99, "the end has 700 points past it");

    press(&mut rt, "overflow-end");
    settle(&mut rt);
    assert!(opacity(&rt, "overflow-start") > 0.99, "scrolled mid shows start chevron");
    assert!(opacity(&rt, "overflow-end") > 0.99, "scrolled mid still shows end chevron");

    for _ in 0..2 {
        press(&mut rt, "overflow-end");
        settle(&mut rt);
    }
    assert_eq!(scrolled(&rt), 700.0, "three pages reach the end");
    assert!(opacity(&rt, "overflow-start") > 0.99, "at the end start chevron stays visible");
    assert_eq!(opacity(&rt, "overflow-end"), 0.0, "at the end nothing is past it");
}

#[test]
fn hidden_chevron_takes_no_presses() {
    let mut rt = app(10, false, Kit::neutral(true));
    press(&mut rt, "overflow-start");
    settle(&mut rt);
    assert_eq!(rt.state.pressed, [0], "the press reaches the item under the hidden chevron");
    assert_eq!(scrolled(&rt), 0.0, "and scrolls nothing");
}

#[test]
fn pressing_chevron_pages_and_blocks_click_through() {
    let mut rt = app(10, false, Kit::neutral(true));
    press(&mut rt, "overflow-end");
    let first = scrolled(&rt);
    settle(&mut rt);
    let page = 300.0 - 2.0 * WIDTH;
    assert!((scrolled(&rt) - page).abs() < 0.5, "one page is viewport less both chevrons: {}", scrolled(&rt));
    assert!(first < page, "the page glides: {first} on its first frame");
    assert!(rt.state.pressed.is_empty(), "the chevron press does not reach the item under it");

    press(&mut rt, "overflow-start");
    settle(&mut rt);
    assert_eq!(scrolled(&rt), 0.0, "and back to the start");
}

#[test]
fn rapid_double_press_pages_twice_and_clears_aim_after_settle() {
    let mut rt = app(10, false, Kit::neutral(true));
    let page = 300.0 - 2.0 * WIDTH;
    press(&mut rt, "overflow-end");
    press(&mut rt, "overflow-end");
    settle(&mut rt);
    assert!((scrolled(&rt) - 2.0 * page).abs() < 0.5, "two rapid presses advance two pages: {}", scrolled(&rt));

    // An external programmatic reset back to start must not leave a stale `aim`.
    rt.update(|_, tx| tx.scroll_to_instant("strip", 0.0, 0.0));
    settle(&mut rt);
    assert_eq!(scrolled(&rt), 0.0);

    press(&mut rt, "overflow-end");
    settle(&mut rt);
    assert!((scrolled(&rt) - page).abs() < 0.5, "next press advances one page from 0: {}", scrolled(&rt));
}

#[test]
fn under_reduced_motion_a_page_jumps() {
    let mut rt = app(10, true, Kit::neutral(true));
    press(&mut rt, "overflow-end");
    assert!((scrolled(&rt) - (300.0 - 2.0 * WIDTH)).abs() < 0.5, "landed on the first frame: {}", scrolled(&rt));
}

#[test]
fn paging_commits_zero_views() {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    fn counted(s: &App, cx: &mut rune::Cx<App>) -> El {
        RUNS.fetch_add(1, Ordering::Relaxed);
        view(s, cx)
    }

    RUNS.store(0, Ordering::Relaxed);
    let mut rt = Runtime::new(App::new(10, Kit::neutral(true)), counted, (300.0, 100.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    settle(&mut rt);
    let runs_before = RUNS.load(Ordering::Relaxed);

    press(&mut rt, "overflow-end");
    settle(&mut rt);
    press(&mut rt, "overflow-start");
    settle(&mut rt);

    assert_eq!(RUNS.load(Ordering::Relaxed), runs_before, "chevron clicks and scroll fade run with zero view commits");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
}

#[test]
fn increased_contrast_uses_solid_backing_and_strong_border() {
    let base = Kit::neutral(true);
    let hc = base.increased_contrast();
    let hc_scaled = hc.with_text_scale(1.5);
    assert!(!base.is_increased_contrast());
    assert!(hc.is_increased_contrast());
    assert!(hc_scaled.is_increased_contrast(), "text scale preserves increased_contrast");

    let base_look = Look::from_kit(&base, None);
    let hc_look = Look::from_kit(&hc, None);
    assert!(!base_look.solid);
    assert_eq!(base_look.ink, base.c.icon_base);
    assert!(hc_look.solid);
    assert_eq!(hc_look.ink, hc.c.text_strong);
    assert_eq!(hc_look.border, hc.c.border_strong);

    let mut forced = Kit::neutral(true);
    forced.forced = Some(forced.c.text_accent);
    assert!(Look::from_kit(&forced, None).solid);

    let rt_base = app(10, false, base);
    let rt_hc = app(10, false, hc);
    let end_rect = rect(&rt_hc, "overflow-end");
    let has_solid_end = rt_hc
        .instances
        .iter()
        .any(|i| (0..4).all(|k| (i.rect[k] - end_rect[k]).abs() < 0.5) && i.fill[3] > 0.99);
    assert!(has_solid_end, "Increase Contrast paints an opaque solid backing over overflow-end");
    assert_ne!(
        rt_hc.instances.iter().map(|i| (i.rect, i.fill, i.border)).collect::<Vec<_>>(),
        rt_base.instances.iter().map(|i| (i.rect, i.fill, i.border)).collect::<Vec<_>>(),
        "Increase Contrast chevron instances differ from default gradient backing"
    );
}

#[test]
fn chevrons_are_non_focusable_and_absent_from_accessibility_tree() {
    let rt = app(10, false, Kit::neutral(true));
    for key in ["overflow-start", "overflow-end"] {
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key);
        assert!(!info.focusable, "{key} must stay out of focus order");
    }
    fn has_key(v: &rune::rune_json::Value, key: &str) -> bool {
        if v["key"] == key {
            return true;
        }
        v["children"].as_array().is_some_and(|cs| cs.iter().any(|c| has_key(c, key)))
    }
    let tree = rt.accessibility_json();
    assert!(!has_key(&tree, "overflow-start"), "overflow-start leaked into a11y tree: {tree}");
    assert!(!has_key(&tree, "overflow-end"), "overflow-end leaked into a11y tree: {tree}");
}

#[test]
fn chevrons_stay_non_focusable_under_web_focus() {
    fn web_view(s: &App, cx: &mut rune::Cx<App>) -> El {
        cx.web_focus();
        view(s, cx)
    }
    for count in [2, 10] {
        let mut rt = Runtime::new(App::new(count, Kit::neutral(true)), web_view, (300.0, 100.0), Env::new(true, 1.0));
        settle(&mut rt);
        for key in ["overflow-start", "overflow-end"] {
            let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key);
            assert!(!info.focusable, "{key} must stay out of web_focus order (count={count})");
            rt.update(|_, tx| tx.focus(key, true));
            rt.frame(1.0 / 60.0);
            let after = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key);
            assert!(!after.focused, "{key} must not accept programmatic focus (count={count})");
        }
    }
}

fn scroll_pos(offset: [f32; 2], viewport_x: f32, max_x: f32, source: ScrollSource) -> ScrollPos {
    let mut pos = ScrollPos::default();
    pos.offset = offset;
    pos.viewport[0] = viewport_x;
    pos.max[0] = max_x;
    pos.source = source;
    pos
}

fn test_edges() -> Edges {
    Edges { pos: Cell::new(ScrollPos::default()), aim: Cell::new(None), shown: [Live::new(0.0), Live::new(0.0)] }
}

#[test]
fn non_finite_scroll_pos_and_chevron_inputs_are_sanitized() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(hidden_edges(scroll_pos([bad, bad], 300.0, 100.0, ScrollSource::None)), [0.0, 100.0]);
        assert_eq!(hidden_edges(scroll_pos([50.0, 0.0], 300.0, bad, ScrollSource::None)), [0.0, 0.0]);
    }
    assert_eq!(hidden_edges(scroll_pos([50.0, 0.0], 300.0, -25.0, ScrollSource::None)), [0.0, 0.0]);
    assert_eq!(hidden_edges(scroll_pos([-20.0, 0.0], 300.0, 100.0, ScrollSource::None)), [0.0, 100.0]);
    assert_eq!(hidden_edges(scroll_pos([140.0, 0.0], 300.0, 100.0, ScrollSource::None)), [100.0, 0.0]);

    let edges = test_edges();
    edges.aim.set(Some(f32::NAN));
    edges.follow(scroll_pos([f32::NAN, f32::INFINITY], f32::NAN, -10.0, ScrollSource::Programmatic));
    let stored = edges.pos.get();
    assert_eq!((stored.offset[0], stored.offset[1], stored.viewport[0], stored.max[0]), (0.0, 0.0, 0.0, 0.0));
    assert_eq!(edges.aim.get(), None);

    let mut tx = Tx::default();
    edges.pos.set(scroll_pos([0.0, f32::NAN], 200.0, 500.0, ScrollSource::None));
    for bad_chevron in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -12.0] {
        edges.aim.set(None);
        edges.page(true, bad_chevron, "strip", &mut tx);
        assert_eq!(edges.aim.get(), Some(200.0));
    }

    edges.aim.set(None);
    edges.page(true, f32::MAX, "strip", &mut tx);
    assert_eq!(edges.aim.get(), Some(100.0));

    edges.pos.set(scroll_pos([f32::NAN, f32::NEG_INFINITY], f32::INFINITY, 300.0, ScrollSource::None));
    edges.aim.set(Some(f32::NAN));
    edges.page(true, WIDTH, "strip", &mut tx);
    assert_eq!(edges.aim.get(), Some(0.0));

    edges.pos.set(scroll_pos([100.0, 0.0], 200.0, 300.0, ScrollSource::None));
    edges.aim.set(Some(999.0));
    edges.page(false, WIDTH, "strip", &mut tx);
    assert_eq!(edges.aim.get(), Some(300.0 - (200.0 - 2.0 * WIDTH)));
}

#[test]
fn follow_clears_aim_on_reversal_and_clamps_aim_when_max_shrinks() {
    let edges = test_edges();
    let mut tx = Tx::default();
    edges.follow(scroll_pos([0.0, 0.0], 300.0, 700.0, ScrollSource::None));
    edges.page(true, WIDTH, "strip", &mut tx);
    assert_eq!(edges.aim.get(), Some(244.0));

    // Moving toward `aim` or drifting within 1.0 pt preserves the active aim.
    edges.follow(scroll_pos([80.0, 0.0], 300.0, 700.0, ScrollSource::Programmatic));
    assert_eq!(edges.aim.get(), Some(244.0));
    edges.follow(scroll_pos([79.5, 0.0], 300.0, 700.0, ScrollSource::Programmatic));
    assert_eq!(edges.aim.get(), Some(244.0));

    // A programmatic jump farther from `aim` by > 1.0 pt clears `aim`.
    edges.follow(scroll_pos([10.0, 0.0], 300.0, 700.0, ScrollSource::Programmatic));
    assert_eq!(edges.aim.get(), None);

    // Non-programmatic updates always clear `aim`.
    for source in [ScrollSource::None, ScrollSource::Direct, ScrollSource::Momentum, ScrollSource::EdgeReturn] {
        edges.aim.set(Some(244.0));
        edges.follow(scroll_pos([120.0, 0.0], 300.0, 700.0, source));
        assert_eq!(edges.aim.get(), None);
    }

    // Shrinking `max_x` clamps `aim` to `Some(max_x)` while gliding, and clears within 0.5 pt.
    edges.aim.set(Some(500.0));
    edges.follow(scroll_pos([150.0, 0.0], 300.0, 300.0, ScrollSource::Programmatic));
    assert_eq!(edges.aim.get(), Some(300.0));
    edges.follow(scroll_pos([299.6, 0.0], 300.0, 300.0, ScrollSource::Programmatic));
    assert_eq!(edges.aim.get(), None);

    // Non-finite `aim` is cleared even on programmatic updates.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        edges.aim.set(Some(bad));
        edges.follow(scroll_pos([200.0, 0.0], 300.0, 700.0, ScrollSource::Programmatic));
        assert_eq!(edges.aim.get(), None);
    }
}
