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
    fn has_key(v: &serde_json::Value, key: &str) -> bool {
        if v["key"] == key {
            return true;
        }
        v["children"].as_array().is_some_and(|cs| cs.iter().any(|c| has_key(c, key)))
    }
    let tree = rt.accessibility_json();
    assert!(!has_key(&tree, "overflow-start"), "overflow-start leaked into a11y tree: {tree}");
    assert!(!has_key(&tree, "overflow-end"), "overflow-end leaked into a11y tree: {tree}");
}
