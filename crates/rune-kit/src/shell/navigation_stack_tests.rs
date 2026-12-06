use rune::{
    Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col, text,
};

use super::{
    NAV_BAR_HEIGHT, NavigationPage, NavigationPhase, NavigationStack, NavigationStackState,
};
use crate::{Button, Kit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Home,
    Detail(u32),
    Settings,
}

struct App {
    nav: NavigationStackState<Page>,
    popped: Vec<Page>,
    direction: Direction,
    trailing_taps: usize,
    reduced_override: bool,
    hide_bar: bool,
}

impl App {
    fn new(root: Page) -> Self {
        Self {
            nav: NavigationStackState::new(root),
            popped: Vec::new(),
            direction: Direction::Ltr,
            trailing_taps: 0,
            reduced_override: false,
            hide_bar: false,
        }
    }
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut stack = NavigationStack::new("nav", &s.nav)
        .with_cx(cx)
        .label("App navigation")
        .direction(s.direction)
        .page(|p| match p {
            Page::Home => NavigationPage::new(
                "home",
                "Home",
                col().key("home-content").child(text("Welcome home")),
            )
            .trailing(
                Button::new("Add")
                    .on_press(|s: &mut App| s.trailing_taps += 1)
                    .build(&k)
                    .key("home-add"),
            ),
            Page::Detail(n) => NavigationPage::new(
                format!("detail-{n}"),
                format!("Item {n}"),
                col().key(format!("detail-{n}-content")).child(text(format!("Detail body {n}"))),
            )
            .back_label("Home")
            .hide_bar(s.hide_bar),
            Page::Settings => NavigationPage::new(
                "settings",
                "Settings",
                col().key("settings-content").child(text("Preferences")),
            ),
        })
        .bind(|s: &mut App| &mut s.nav)
        .on_pop(|s: &mut App, removed, _| s.popped.push(*removed));
    if s.reduced_override {
        stack = stack.reduced_motion(true);
    }
    stack.build(&k)
}

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn settle(rt: &mut Runtime<App>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

#[test]
fn push_pop_back_button_a11y_and_safe_area() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (390.0, 844.0), Env::new(true, 1.0));
    rt.set_safe_area([59.0, 12.0, 34.0, 16.0]);
    settle(&mut rt);

    // At root: navigation landmark + toolbar + heading present, no back button.
    let tree = rt.accessibility_json();
    let root = find_a11y(&tree, "nav").expect("navigation landmark");
    assert_eq!(root["role"], "navigation");
    assert_eq!(root["name"], "App navigation");
    let title = find_a11y(&tree, "nav-title").expect("root title");
    assert_eq!(title["role"], "heading");
    assert_eq!(title["name"], "Home");
    assert!(find_a11y(&tree, "nav-back").is_none(), "no back button at root");
    assert!(find_a11y(&tree, "home-add").is_some(), "trailing action mounted");

    // Top bar height includes safe_area top inset (59pt + 44pt + hairline).
    let (bar_rect, _) = rt.presented("nav-bar").expect("nav-bar rect");
    assert!(bar_rect[3] >= 59.0 + NAV_BAR_HEIGHT - 0.5);

    // Push Detail(42): back button appears with custom label "Home", title updates.
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Detail(42), tx.clock()));
    });
    rt.frame(1.0 / 60.0);
    let tree2 = rt.accessibility_json();
    assert_eq!(find_a11y(&tree2, "nav-title").expect("detail title")["name"], "Item 42");
    let back = find_a11y(&tree2, "nav-back").expect("back button when depth > 1");
    assert_eq!(back["role"], "button");
    assert_eq!(back["name"], "Home");
    // Underlay is hidden from a11y even mid-push.
    assert!(find_a11y(&tree2, "nav-underlay-title").is_none());

    // Settle transition timer via poll.
    assert!(rt.state.nav.poll(10.0));
    assert!(rt.state.nav.phase().is_idle());
    rt.frame(1.0 / 60.0);

    // Click back button via pointer press/release at its visible centre.
    rt.click("nav-back");

    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert_eq!(rt.state.popped, vec![Page::Detail(42)]);
    let tree3 = rt.accessibility_json();
    assert_eq!(find_a11y(&tree3, "nav-title").expect("home title after pop")["name"], "Home");
    assert!(find_a11y(&tree3, "nav-back").is_none());
}

#[test]
fn escape_and_browser_back_keys_pop_and_noop_at_root() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (360.0, 640.0), Env::new(true, 1.0));
    rt.state.nav.set_reduced_motion(true);
    settle(&mut rt);

    // At root, Escape is a no-op.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.depth(), 1);
    assert!(rt.state.popped.is_empty());

    // Push two pages, pop top via Escape, next via BrowserBack.
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Detail(1), tx.clock()));
        drop(s.nav.push_at(Page::Settings, tx.clock()));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.depth(), 3);

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.entries(), &[Page::Home, Page::Detail(1)]);
    assert_eq!(rt.state.popped, vec![Page::Settings]);

    rt.update(|_, tx| tx.focus("nav-back", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::BrowserBack, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert_eq!(rt.state.popped, vec![Page::Settings, Page::Detail(1)]);
}

#[test]
fn edge_swipe_partial_cancel_uses_live_only_and_keeps_page() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (400.0, 700.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Detail(9), tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);

    // Start touch in left-edge zone and move slowly past slop to 80pt (20% < 35%).
    rt.touch(1, TouchPhase::Started, 6.0, 300.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 30.0, 300.0, 0.2);
    rt.frame(0.2);
    assert!(rt.state.nav.is_swiping(), "edge drag entered Swiping phase");
    let commits_after_down = rt.stats.commits;

    rt.touch(1, TouchPhase::Moved, 56.0, 300.0, 0.4);
    rt.frame(0.2);
    rt.touch(1, TouchPhase::Moved, 86.0, 300.0, 0.6);
    rt.frame(0.2);
    assert_eq!(
        rt.stats.commits, commits_after_down,
        "Phase::Move during edge swipe must stay live_only without view rebuilds"
    );
    assert!((rt.state.nav.swipe_progress() - 0.20).abs() < 0.02);
    let (front_rect, _) = rt.presented("nav-page-detail-9").expect("sliding front page");
    assert!((front_rect[0] - 80.0).abs() < 1.0, "front page shifted by live offset: {front_rect:?}");
    assert!(rt.live_only_warnings().is_empty(), "no live_only warnings: {:?}", rt.live_only_warnings());

    // Release slowly below threshold -> cancels back to Detail(9).
    rt.touch(1, TouchPhase::Ended, 86.0, 300.0, 0.8);
    rt.frame(0.2);
    assert_eq!(rt.state.nav.entries(), &[Page::Home, Page::Detail(9)]);
    assert!(rt.state.popped.is_empty());
    assert!(matches!(rt.state.nav.phase(), NavigationPhase::CancellingSwipe { .. }));

    // Settle snap-back.
    assert!(rt.state.nav.poll(10.0));
    assert!(rt.state.nav.phase().is_idle());
}

#[test]
fn edge_swipe_past_threshold_commits_pop_and_updates_tree() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (400.0, 700.0), Env::new(true, 1.0));
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Detail(5), tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);

    // Drag slowly across 50% of width (200pt / 400pt >= 35%).
    rt.touch(1, TouchPhase::Started, 5.0, 320.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 105.0, 320.0, 0.4);
    rt.frame(0.4);
    rt.touch(1, TouchPhase::Moved, 205.0, 320.0, 0.8);
    rt.frame(0.4);
    rt.touch(1, TouchPhase::Ended, 205.0, 320.0, 1.0);
    rt.frame(0.2);

    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert_eq!(rt.state.popped, vec![Page::Detail(5)]);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "nav-title").expect("revealed home title")["name"], "Home");
    assert!(find_a11y(&tree, "nav-departing-title").is_none());
}

#[test]
fn edge_swipe_fast_flick_commits_pop_below_progress_threshold() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (400.0, 700.0), Env::new(true, 1.0));
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Settings, tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);

    // Fast flick: 80pt (20% < 35%) in ~0.048s (> 1000 pt/s >= 300 pt/s).
    rt.touch(1, TouchPhase::Started, 4.0, 350.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 24.0, 350.0, 0.016);
    rt.frame(0.016);
    rt.touch(1, TouchPhase::Moved, 84.0, 350.0, 0.032);
    rt.frame(0.016);
    rt.touch(1, TouchPhase::Ended, 84.0, 350.0, 0.048);
    rt.frame(0.016);

    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert_eq!(rt.state.popped, vec![Page::Settings]);
}

#[test]
fn edge_swipe_at_root_is_noop() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (400.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.touch(1, TouchPhase::Started, 4.0, 350.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 220.0, 350.0, 0.05);
    rt.frame(0.05);
    assert!(!rt.state.nav.is_swiping());
    rt.touch(1, TouchPhase::Ended, 220.0, 350.0, 0.1);
    rt.frame(0.05);
    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert!(rt.state.popped.is_empty());
}

#[test]
fn rtl_right_edge_swipe_and_reduced_motion_settle_immediately() {
    let mut app = App::new(Page::Home);
    app.direction = Direction::Rtl;
    let mut rt = Runtime::new(app, view, (400.0, 700.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Detail(3), tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);

    // Swipe inward from the right edge in RTL.
    rt.touch(1, TouchPhase::Started, 395.0, 300.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 300.0, 300.0, 0.2);
    rt.frame(0.2);
    assert!(rt.state.nav.is_swiping());
    rt.touch(1, TouchPhase::Moved, 180.0, 300.0, 0.4);
    rt.frame(0.2);
    rt.touch(1, TouchPhase::Ended, 180.0, 300.0, 0.5);
    rt.frame(0.1);

    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert!(
        rt.state.nav.phase().is_idle(),
        "reduced_motion settles committed swipe immediately without Popping phase"
    );
}

#[test]
fn manual_on_back_without_bind_handles_button_and_edge_swipe() {
    struct Manual {
        stack: NavigationStackState<&'static str>,
        backs: usize,
    }
    fn manual_view(s: &Manual, cx: &mut Cx<Manual>) -> El {
        let k = Kit::neutral(true);
        NavigationStack::new("mnav", &s.stack)
            .with_cx(cx)
            .page(|id| NavigationPage::new(*id, *id, text(*id)))
            .on_back(|s: &mut Manual, _| {
                s.backs += 1;
                assert!(s.stack.pop().is_some());
                s.stack.settle();
            })
            .build(&k)
    }

    let mut stack = NavigationStackState::new("Root");
    drop(stack.push("Child"));
    stack.settle();
    let mut rt = Runtime::new(Manual { stack, backs: 0 }, manual_view, (320.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    rt.touch(1, TouchPhase::Started, 4.0, 200.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 180.0, 200.0, 0.3);
    rt.frame(0.3);
    rt.touch(1, TouchPhase::Ended, 180.0, 200.0, 0.4);
    rt.frame(0.1);
    assert_eq!(rt.state.backs, 1);
    assert_eq!(rt.state.stack.top(), &"Root");
}

#[test]
fn hidden_bar_page_omits_toolbar_and_still_supports_edge_swipe() {
    let mut app = App::new(Page::Home);
    app.hide_bar = true;
    app.reduced_override = true;
    let mut rt = Runtime::new(app, view, (360.0, 640.0), Env::new(true, 1.0));
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Detail(8), tx.clock()));
        s.nav.settle();
    });
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "nav-bar").is_none());
    assert!(find_a11y(&tree, "nav-back").is_none());

    rt.touch(1, TouchPhase::Started, 4.0, 300.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 200.0, 300.0, 0.3);
    rt.frame(0.3);
    rt.touch(1, TouchPhase::Ended, 200.0, 300.0, 0.4);
    rt.frame(0.1);
    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
}