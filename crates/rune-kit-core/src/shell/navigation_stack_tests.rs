use rune::{
    Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col, text,
};

use super::{
    NAV_BAR_HEIGHT, NavigationPage, NavigationPhase, NavigationStack, NavigationStackState,
};
use crate::{Button, Kit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Home,
    Detail(u32),
    Settings,
}

pub(super) struct App {
    pub(super) nav: NavigationStackState<Page>,
    popped: Vec<Page>,
    direction: Direction,
    trailing_taps: usize,
    pub(super) reduced_override: bool,
    hide_bar: bool,
}

impl App {
    pub(super) fn new(root: Page) -> Self {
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

pub(super) fn view(s: &App, cx: &mut Cx<App>) -> El {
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

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

pub(super) fn settle(rt: &mut Runtime<App>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(rune::a11y::Live::Polite))
                .then(|| n.label().map(str::to_owned))
                .flatten()
        })
        .collect()
}

fn latest_announcement<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    polite_announcements(rt)
        .into_iter()
        .next()
        .map(|s| s.trim_end_matches('\u{200B}').to_owned())
}

fn focused_info<S: 'static>(rt: &Runtime<S>) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.focused)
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
    assert!(
        rt.presented("nav-page-home").is_some(),
        "interactive edge swipe keeps underlay mounted while dragging under reduced motion"
    );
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

#[test]
fn push_moves_focus_off_inert_underlay_announces_title_and_steady_frames_keep_focus() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(polite_announcements(&rt).is_empty(), "initial root mount must not announce");

    // Focus a control on Home before pushing Detail(42).
    rt.update(|_, tx| tx.focus("home-add", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("home-add"));

    // App-driven push_at moves focus off the inert underlay onto Detail(42) and announces its title.
    rt.update(|s, tx| {
        drop(s.nav.push_at(Page::Detail(42), tx.clock()));
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.presented_focus_key(), Some("nav-title"));
    let focused = focused_info(&rt).expect("pushed page must receive focus");
    assert!(!focused.inert, "focus must not remain on inert underlay");
    assert!(
        focused.path.contains("nav-page-detail-42"),
        "focus must land inside active pushed page, got {}",
        focused.path
    );
    assert!(focused.focus_visible, "keyboard focus modality preserved across push");
    let after_push_raw = polite_announcements(&rt);
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Item 42"));

    // Moving focus manually and stepping steady frames (including settling timer) must not re-steal
    // focus or re-announce the page title.
    rt.update(|_, tx| tx.focus("nav-back", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("nav-back"));
    assert!(rt.state.nav.poll(10.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.presented_focus_key(), Some("nav-back"), "steady frames must not steal focus");
    assert_eq!(polite_announcements(&rt), after_push_raw, "steady frames must not re-announce");

    // Back-button click pops Detail(42), moves focus onto Home, and announces Home.
    rt.click("nav-back");
    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert_eq!(rt.presented_focus_key(), Some("nav-title"));
    let home_focus = focused_info(&rt).expect("revealed page must receive focus");
    assert!(!home_focus.inert);
    assert!(
        home_focus.path.contains("nav-page-home"),
        "focus must move onto revealed page, got {}",
        home_focus.path
    );
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Home"));
}

#[test]
fn escape_browser_back_and_edge_swipe_pop_restore_focus_and_announce() {
    let mut rt = Runtime::new(App::new(Page::Home), view, (400.0, 700.0), Env::new(true, 1.0));
    rt.state.nav.set_reduced_motion(true);
    settle(&mut rt);

    // Push via NavigationStack::push helper.
    rt.update(|s, tx| {
        NavigationStack::push(&mut s.nav, Page::Detail(1), tx);
        NavigationStack::push(&mut s.nav, Page::Settings, tx);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("nav-title"));
    assert!(
        focused_info(&rt).expect("settings focused").path.contains("nav-page-settings")
    );
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Settings"));

    // Escape pops Settings -> Detail(1), moving focus onto Detail(1) with keyboard ring and announcing.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.entries(), &[Page::Home, Page::Detail(1)]);
    let detail_focus = focused_info(&rt).expect("detail focused after Escape");
    assert!(!detail_focus.inert);
    assert!(detail_focus.path.contains("nav-page-detail-1"));
    assert!(detail_focus.focus_visible, "Escape pop preserves keyboard focus ring");
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Item 1"));

    // BrowserBack works immediately without manually focusing nav-back because focus is inside the stack.
    rt.key(KeyEvent { key: Key::BrowserBack, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert!(focused_info(&rt).expect("home focused after BrowserBack").path.contains("nav-page-home"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Home"));

    // Edge swipe cancel preserves manual focus and does not re-announce; committed swipe focuses + announces.
    rt.update(|s, tx| NavigationStack::push(&mut s.nav, Page::Detail(7), tx));
    rt.frame(1.0 / 60.0);
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Item 7"));
    rt.update(|_, tx| tx.focus("nav-back", true));
    rt.frame(1.0 / 60.0);
    let raw_before_cancel = polite_announcements(&rt);

    rt.touch(1, TouchPhase::Started, 5.0, 320.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 60.0, 320.0, 0.3);
    rt.frame(0.3);
    rt.touch(1, TouchPhase::Ended, 60.0, 320.0, 0.5);
    rt.frame(0.2);
    assert_eq!(rt.state.nav.entries(), &[Page::Home, Page::Detail(7)]);
    assert_ne!(rt.presented_focus_key(), Some("nav-title"), "cancelled swipe must not trigger FocusTop");
    assert_eq!(polite_announcements(&rt), raw_before_cancel, "cancelled swipe must not re-announce");

    rt.touch(2, TouchPhase::Started, 5.0, 320.0, 1.0);
    rt.touch(2, TouchPhase::Moved, 210.0, 320.0, 1.4);
    rt.frame(0.4);
    rt.touch(2, TouchPhase::Ended, 210.0, 320.0, 1.6);
    rt.frame(0.2);
    assert_eq!(rt.state.nav.entries(), &[Page::Home]);
    assert!(focused_info(&rt).expect("home focused after swipe commit").path.contains("nav-page-home"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Home"));
}

#[test]
fn initial_focus_focus_return_hidden_bar_and_on_pop_override() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Step { Root, Form, Hidden }

    struct Flow {
        nav: NavigationStackState<Step>,
        override_pop_focus: bool,
    }

    fn flow_view(s: &Flow, cx: &mut Cx<Flow>) -> El {
        let k = Kit::neutral(true);
        let override_pop = s.override_pop_focus;
        NavigationStack::new("flow", &s.nav)
            .with_cx(cx)
            .reduced_motion(true)
            .page(|step| match step {
                Step::Root => NavigationPage::new(
                    "root",
                    "Root",
                    col().key("root-body")
                        .child(Button::new("Open").on_press(|s: &mut Flow, tx: &mut rune::Tx| {
                            NavigationStack::push(&mut s.nav, Step::Form, tx);
                        }).build(&k).key("open-form"))
                        .child(Button::new("Alt").on_press(|_: &mut Flow| {}).build(&k).key("root-alt")),
                ),
                Step::Form => NavigationPage::new(
                    "form",
                    "Form",
                    col().key("form-body")
                        .child(Button::new("Submit").on_press(|_: &mut Flow| {}).build(&k).key("form-submit")),
                )
                .initial_focus("form-submit")
                .focus_return("open-form"),
                Step::Hidden => NavigationPage::new(
                    "hidden",
                    "Full Screen",
                    col().key("hidden-body").child(text("Immersive view")),
                )
                .hide_bar(true),
            })
            .bind(|s: &mut Flow| &mut s.nav)
            .on_pop(move |_: &mut Flow, _, tx| {
                if override_pop { tx.focus("root-alt", true); }
            })
            .build(&k)
    }

    let mut rt = Runtime::new(
        Flow { nav: NavigationStackState::new(Step::Root), override_pop_focus: false },
        flow_view,
        (360.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Clicking "open-form" pushes Form -> focuses initial_focus("form-submit") and announces "Form".
    rt.click("open-form");
    assert_eq!(rt.state.nav.entries(), &[Step::Root, Step::Form]);
    assert_eq!(rt.presented_focus_key(), Some("form-submit"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Form"));

    // Escape pops Form -> restores focus to focus_return("open-form") even under reduced motion.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.entries(), &[Step::Root]);
    assert_eq!(rt.presented_focus_key(), Some("open-form"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Root"));

    // Hidden-bar page focuses the active page container and still announces its title.
    rt.update(|s, tx| NavigationStack::push(&mut s.nav, Step::Hidden, tx));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("flow-page-hidden"));
    assert!(!focused_info(&rt).expect("hidden page container focused").inert);
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Full Screen"));

    // NavigationStack::pop helper pops Hidden back to Root and announces "Root".
    rt.update(|s, tx| {
        assert_eq!(NavigationStack::pop(&mut s.nav, tx), Some(Step::Hidden));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("flow-title"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Root"));

    // Explicit tx.focus inside on_pop is preserved rather than clobbered by FocusTop.
    rt.state.override_pop_focus = true;
    rt.update(|s, tx| NavigationStack::push(&mut s.nav, Step::Form, tx));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("form-submit"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("root-alt"));
    let override_focus = focused_info(&rt).expect("on_pop explicit focus target must stay focused");
    assert!(!override_focus.inert && override_focus.path.contains("flow-page-root") && override_focus.focus_visible);
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Root"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("root-alt"), "subsequent frame must keep on_pop focus override");
}

#[test]
fn double_pop_before_frame_restores_landed_page_return_and_falls_back_cleanly() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Route { Root, Mid, Top }

    struct Multi {
        nav: NavigationStackState<Route>,
        mid_return: Option<&'static str>,
        root_initial: Option<&'static str>,
        disable_open_mid: bool,
        show_root_init: bool,
        hide_root_bar: bool,
    }

    fn multi_view(s: &Multi, cx: &mut Cx<Multi>) -> El {
        let k = Kit::neutral(true);
        NavigationStack::new("mp", &s.nav)
            .with_cx(cx)
            .reduced_motion(true)
            .page(|route| match route {
                Route::Root => {
                    let mut body = col().key("root-body").child(
                        Button::new("Open mid")
                            .disabled(s.disable_open_mid)
                            .on_press(|_: &mut Multi| {})
                            .build(&k)
                            .key("open-mid"),
                    );
                    if s.show_root_init {
                        body = body.child(
                            Button::new("Root primary")
                                .on_press(|_: &mut Multi| {})
                                .build(&k)
                                .key("root-init"),
                        );
                    }
                    let mut page = NavigationPage::new("root", "Root", body).hide_bar(s.hide_root_bar);
                    if let Some(init) = s.root_initial {
                        page = page.initial_focus(init);
                    }
                    page
                }
                Route::Mid => {
                    let mut page = NavigationPage::new(
                        "mid",
                        "Middle",
                        col().key("mid-body").child(
                            Button::new("Open top")
                                .on_press(|_: &mut Multi| {})
                                .build(&k)
                                .key("open-top"),
                        ),
                    );
                    if let Some(ret) = s.mid_return {
                        page = page.focus_return(ret);
                    }
                    page
                }
                Route::Top => NavigationPage::new(
                    "top",
                    "Top",
                    col().key("top-body").child(
                        Button::new("Top action")
                            .on_press(|_: &mut Multi| {})
                            .build(&k)
                            .key("top-btn"),
                    ),
                )
                .focus_return("open-top"),
            })
            .bind(|s: &mut Multi| &mut s.nav)
            .build(&k)
    }

    let mut rt = Runtime::new(
        Multi {
            nav: NavigationStackState::new(Route::Root),
            mid_return: Some("open-mid"),
            root_initial: Some("root-init"),
            disable_open_mid: false,
            show_root_init: true,
            hide_root_bar: false,
        },
        multi_view,
        (360.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // 1. Double pop_at before a frame picks the first popped page's return key ("open-mid" on Root),
    //    NOT the top page's return key ("open-top" on the removed Mid page).
    rt.update(|s, tx| drop(s.nav.push_at(Route::Mid, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| drop(s.nav.push_at(Route::Top, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        drop(s.nav.pop_at(tx.clock()));
        drop(s.nav.pop_at(tx.clock()));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav.entries(), &[Route::Root]);
    assert_eq!(rt.presented_focus_key(), Some("open-mid"));
    let f1 = focused_info(&rt).expect("focus restored onto landed Root trigger");
    assert!(!f1.inert && f1.path.contains("mp-page-root"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Root"));

    // 2. When Mid has no focus_return (while Top still targets "open-top"), double pop_at falls
    //    back cleanly to Root's initial_focus ("root-init").
    rt.state.mid_return = None;
    rt.update(|s, tx| drop(s.nav.push_at(Route::Mid, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| drop(s.nav.push_at(Route::Top, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        drop(s.nav.pop_at(tx.clock()));
        drop(s.nav.pop_at(tx.clock()));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("root-init"));
    let f2 = focused_info(&rt).expect("focus fell back to Root initial_focus");
    assert!(!f2.inert && f2.path.contains("mp-page-root"));

    // 3. When both popped focus_return ("open-mid", disabled) and Root initial_focus ("root-init",
    //    unmounted) are unavailable, double pop_at falls back to the active title heading and
    //    preserves keyboard focus visibility across fallback steps.
    rt.state.mid_return = Some("open-mid");
    rt.update(|s, tx| drop(s.nav.push_at(Route::Mid, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| drop(s.nav.push_at(Route::Top, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus("top-btn", true));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        s.disable_open_mid = true;
        s.show_root_init = false;
        drop(s.nav.pop_at(tx.clock()));
        drop(s.nav.pop_at(tx.clock()));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("mp-title"));
    let f3 = focused_info(&rt).expect("focus fell back to active title heading");
    assert!(!f3.inert && f3.path.contains("mp-page-root"));
    assert!(f3.focus_visible, "keyboard focus ring preserved across fallback rounds");
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Root"));

    // 4. With the bar hidden on Root too, fallback lands on the active page container ("mp-page-root").
    rt.update(|s, tx| drop(s.nav.push_at(Route::Mid, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| drop(s.nav.push_at(Route::Top, tx.clock())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        s.hide_root_bar = true;
        drop(s.nav.pop_at(tx.clock()));
        drop(s.nav.pop_at(tx.clock()));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("mp-page-root"));
    let f4 = focused_info(&rt).expect("focus fell back to active page container");
    assert!(!f4.inert && f4.path.contains("mp-page-root"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Root"));
}

#[test]
fn push_and_pop_helpers_preserve_caller_tx_focus_and_container_initial_focus() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Step { Root, Form, Container }

    struct HelperApp {
        nav: NavigationStackState<Step>,
    }

    fn helper_view(s: &HelperApp, cx: &mut Cx<HelperApp>) -> El {
        let k = Kit::neutral(true);
        NavigationStack::new("helper", &s.nav)
            .with_cx(cx)
            .reduced_motion(true)
            .page(|step| match step {
                Step::Root => NavigationPage::new(
                    "root",
                    "Root",
                    col().key("root-body")
                        .child(Button::new("Open").on_press(|_: &mut HelperApp| {}).build(&k).key("root-open"))
                        .child(Button::new("Alt").on_press(|_: &mut HelperApp| {}).build(&k).key("root-alt")),
                ),
                Step::Form => NavigationPage::new(
                    "form",
                    "Form",
                    col().key("form-body")
                        .child(Button::new("Primary").on_press(|_: &mut HelperApp| {}).build(&k).key("form-primary"))
                        .child(Button::new("Secondary").on_press(|_: &mut HelperApp| {}).build(&k).key("form-secondary")),
                )
                .initial_focus("form-primary")
                .focus_return("root-open"),
                Step::Container => NavigationPage::new(
                    "container",
                    "Container",
                    col().key("container-group")
                        .child(Button::new("First").on_press(|_: &mut HelperApp| {}).build(&k).key("container-first")),
                )
                .initial_focus("container-group"),
            })
            .bind(|s: &mut HelperApp| &mut s.nav)
            .build(&k)
    }

    let mut rt = Runtime::new(
        HelperApp { nav: NavigationStackState::new(Step::Root) },
        helper_view,
        (360.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // 1. NavigationStack::push + explicit caller tx.focus(...) keeps caller focus over initial_focus.
    rt.update(|s, tx| {
        NavigationStack::push(&mut s.nav, Step::Form, tx);
        tx.focus("form-secondary", true);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("form-secondary"));
    let f_push = focused_info(&rt).expect("caller push focus must stay active");
    assert!(!f_push.inert && f_push.path.contains("helper-page-form") && f_push.focus_visible);
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Form"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("form-secondary"));

    // 2. NavigationStack::pop + explicit caller tx.focus(...) keeps caller focus over focus_return.
    rt.update(|s, tx| {
        assert_eq!(NavigationStack::pop(&mut s.nav, tx), Some(Step::Form));
        tx.focus("root-alt", true);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("root-alt"));
    let f_pop = focused_info(&rt).expect("caller pop focus must stay active");
    assert!(!f_pop.inert && f_pop.path.contains("helper-page-root") && f_pop.focus_visible);
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Root"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("root-alt"));

    // 3. Non-focusable container initial_focus lands on its first focusable descendant without
    //    step > 0 advancing fallback to the page title heading.
    rt.update(|s, tx| drop(s.nav.push_at(Step::Container, tx.clock())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("container-first"));
    let f_container = focused_info(&rt).expect("container initial_focus descendant must stay active");
    assert!(!f_container.inert && f_container.path.contains("helper-page-container"));
    assert_eq!(latest_announcement(&rt).as_deref(), Some("Container"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("container-first"));
}

#[test]
fn moving_state_between_navigation_and_render_preserves_tx_focus_override() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Step { Root, Form }

    struct MoveApp {
        use_secondary: bool,
        primary: Option<NavigationStackState<Step>>,
        secondary: Option<NavigationStackState<Step>>,
    }

    fn move_view(s: &MoveApp, cx: &mut Cx<MoveApp>) -> El {
        let k = Kit::neutral(true);
        let state = if s.use_secondary {
            s.secondary.as_ref().expect("secondary stack")
        } else {
            s.primary.as_ref().expect("primary stack")
        };
        NavigationStack::new("moved", state)
            .with_cx(cx)
            .reduced_motion(true)
            .page(|step| match step {
                Step::Root => NavigationPage::new(
                    "root",
                    "Root",
                    col().key("root-body")
                        .child(Button::new("Open").on_press(|_: &mut MoveApp| {}).build(&k).key("root-open"))
                        .child(Button::new("Alt").on_press(|_: &mut MoveApp| {}).build(&k).key("root-alt")),
                ),
                Step::Form => NavigationPage::new(
                    "form",
                    "Form",
                    col().key("form-body")
                        .child(Button::new("Primary").on_press(|_: &mut MoveApp| {}).build(&k).key("form-primary"))
                        .child(Button::new("Secondary").on_press(|_: &mut MoveApp| {}).build(&k).key("form-secondary")),
                )
                .initial_focus("form-primary")
                .focus_return("root-open"),
            })
            .build(&k)
    }

    let mut rt = Runtime::new(
        MoveApp {
            use_secondary: false,
            primary: Some(NavigationStackState::new(Step::Root)),
            secondary: None,
        },
        move_view,
        (360.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Push + explicit tx.focus, then move NavigationStackState to a distinct field before render.
    rt.update(|s, tx| {
        let nav = s.primary.as_mut().expect("primary stack");
        let before = nav as *const _ as usize;
        NavigationStack::push(nav, Step::Form, tx);
        tx.focus("form-secondary", true);
        s.secondary = s.primary.take();
        s.use_secondary = true;
        let after = s.secondary.as_ref().expect("secondary stack") as *const _ as usize;
        assert_ne!(before, after, "state must move to a distinct address before render");
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("form-secondary"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("form-secondary"));

    // Pop + explicit tx.focus, then move NavigationStackState back before render.
    rt.update(|s, tx| {
        let nav = s.secondary.as_mut().expect("secondary stack");
        let before = nav as *const _ as usize;
        assert_eq!(NavigationStack::pop(nav, tx), Some(Step::Form));
        tx.focus("root-alt", true);
        s.primary = s.secondary.take();
        s.use_secondary = false;
        let after = s.primary.as_ref().expect("primary stack") as *const _ as usize;
        assert_ne!(before, after, "state must move back to a distinct address before render");
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("root-alt"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("root-alt"));
}