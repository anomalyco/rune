//! `DiffView::on_file_toggle`: user-triggered file header expand and collapse across inline
//! and sticky headers, pointer clicks, touch taps, keyboard activation, and assistive actions,
//! without firing on programmatic `DiffState::set_collapsed` or `DiffState::scroll_to_line`.

use rune::accesskit::Action;
use rune::runtime::{ElementInfo, TouchPhase};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune_kit::Kit;
use rune_kit::diff::{DiffState, DiffView, FileDiff, LineRef, Side};

use crate::support::tick;

struct App {
    diff: DiffState,
    toggles: Vec<(usize, bool, bool)>, // (file, expanded_arg, state_collapsed_in_cb)
    hook: bool,
    web_focus: bool,
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    if s.web_focus {
        cx.web_focus();
    }
    let k = Kit::neutral(true);
    let mut diff = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff);
    if s.hook {
        diff = diff.on_file_toggle(|s: &mut App, file, expanded, _| {
            let collapsed = s.diff.collapsed(file);
            s.toggles.push((file, expanded, collapsed));
        });
    }
    col().w_full().h_full().child(diff.build(s, &k))
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..40 {
        tick(rt);
    }
}

fn mount(app: App, size: (f32, f32)) -> Runtime<App> {
    let mut rt = Runtime::new(app, view, size, Env::new(true, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn find(rt: &Runtime<App>, end: &str) -> ElementInfo {
    let suffix = format!("/{end}");
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&suffix) && !e.exiting)
        .unwrap_or_else(|| panic!("no {end}"))
}

fn find_opt(rt: &Runtime<App>, end: &str) -> Option<ElementInfo> {
    let suffix = format!("/{end}");
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&suffix) && !e.exiting)
}

fn press(rt: &mut Runtime<App>, end: &str) {
    let e = find(rt, end);
    let (x, y) = (e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    rt.pointer_move(x, y);
    tick(rt);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn long_file(path: &str) -> FileDiff {
    let old: String = (1..=35).map(|i| format!("let line_{i} = {i};\n")).collect();
    let new = old
        .replace("let line_2 = 2;", "let line_2 = 200;")
        .replace("let line_30 = 30;", "let line_30 = 300;");
    FileDiff::from_texts(path, &old, &new)
}

#[test]
fn inline_and_sticky_toggles_fire_on_file_toggle_and_keep_sticky_scroll() {
    let mut diff = DiffState::new(vec![long_file("src/first.rs"), FileDiff::from_texts("src/second.rs", "a\n", "b\n")]);
    diff.set_collapsed(1, true);
    let mut rt = mount(
        App { diff, toggles: Vec::new(), hook: true, web_focus: false },
        (600.0, 320.0),
    );

    // Programmatic collapse before mount never fired on_file_toggle.
    assert!(rt.state.toggles.is_empty());

    // Inline toggle on file 0: collapse then expand via pointer click.
    press(&mut rt, "df0/inner/toggle");
    assert!(rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles, vec![(0, false, true)]);

    press(&mut rt, "df0/inner/toggle");
    assert!(!rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles, vec![(0, false, true), (0, true, false)]);

    // Touch tap on collapsed file 1 inline toggle expands it and notifies the app.
    // First collapse file 0 so file 1 is clearly in view.
    rt.update(|s, _| s.diff.set_collapsed(0, true));
    settle(&mut rt);
    assert_eq!(rt.state.toggles.len(), 2, "programmatic set_collapsed must not fire on_file_toggle");

    let t1 = find(&rt, "df1/inner/toggle");
    let (x, y) = (t1.rect[0] + t1.rect[2] / 2.0, t1.rect[1] + t1.rect[3] / 2.0);
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    tick(&mut rt);
    rt.touch(1, TouchPhase::Ended, x, y, 0.05);
    settle(&mut rt);
    assert!(!rt.state.diff.collapsed(1));
    assert_eq!(rt.state.toggles.last(), Some(&(1, true, false)));

    // Expand file 0 programmatically (must not fire), scroll down so sticky header appears,
    // then click the sticky header toggle: it fires on_file_toggle(0, false) and scrolls back to file 0.
    rt.update(|s, _| s.diff.set_collapsed(0, false));
    settle(&mut rt);
    assert_eq!(rt.state.toggles.len(), 3);

    for _ in 0..8 {
        rt.wheel_xy(300.0, 160.0, 0.0, -80.0);
        settle(&mut rt);
    }
    assert!(find_opt(&rt, "sticky/inner/toggle").is_some(), "sticky header should be visible after scrolling into file 0");

    press(&mut rt, "sticky/inner/toggle");
    assert!(rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles.last(), Some(&(0, false, true)));
    assert!(find_opt(&rt, "sticky/inner/toggle").is_none(), "sticky header hides once collapsed and scrolled to header");
    let header = find(&rt, "df0");
    assert!(header.rect[1].abs() < 4.0, "sticky toggle keeps scroll-to-header behavior: {:?}", header.rect);
}

#[test]
fn keyboard_and_a11y_actions_fire_on_file_toggle_while_programmatic_methods_stay_silent() {
    let mut diff = DiffState::new(vec![FileDiff::from_texts("src/a.rs", "old\n", "new\n")]);
    diff.set_collapsed(0, true);
    let mut rt = mount(
        App { diff, toggles: Vec::new(), hook: true, web_focus: true },
        (600.0, 320.0),
    );

    // Keyboard activation (Tab to focus, then Space and Enter) under web_focus.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    settle(&mut rt);

    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles, vec![(0, true, false)]);

    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    settle(&mut rt);
    assert!(rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles, vec![(0, true, false), (0, false, true)]);

    // Assistive actions: Click, Collapse, Expand, and redundant no-op Expand/Collapse.
    assert!(rt.accessibility_action("toggle", Action::Click, None));
    settle(&mut rt);
    assert!(!rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles.last(), Some(&(0, true, false)));

    // Redundant Expand on already-expanded file must not fire.
    assert!(!rt.accessibility_action("toggle", Action::Expand, None));
    settle(&mut rt);
    assert_eq!(rt.state.toggles.len(), 3);

    assert!(rt.accessibility_action("toggle", Action::Collapse, None));
    settle(&mut rt);
    assert!(rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles.last(), Some(&(0, false, true)));

    // Redundant Collapse on already-collapsed file must not fire.
    assert!(!rt.accessibility_action("toggle", Action::Collapse, None));
    settle(&mut rt);
    assert_eq!(rt.state.toggles.len(), 4);

    assert!(rt.accessibility_action("toggle", Action::Expand, None));
    settle(&mut rt);
    assert!(!rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles.last(), Some(&(0, true, false)));

    // Programmatic set_collapsed and scroll_to_line never fire on_file_toggle.
    let count = rt.state.toggles.len();
    rt.update(|s, _| s.diff.set_collapsed(0, true));
    settle(&mut rt);
    assert!(rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles.len(), count);

    rt.update(|s, tx| s.diff.scroll_to_line(0, LineRef::new(Side::New, 1), tx));
    settle(&mut rt);
    assert!(!rt.state.diff.collapsed(0));
    assert_eq!(rt.state.toggles.len(), count, "scroll_to_line expanding a file programmatically must not fire on_file_toggle");
}

#[test]
fn unset_on_file_toggle_preserves_default_toggle_behavior() {
    let diff = DiffState::new(vec![long_file("src/default.rs")]);
    let mut rt = mount(
        App { diff, toggles: Vec::new(), hook: false, web_focus: false },
        (600.0, 320.0),
    );

    press(&mut rt, "df0/inner/toggle");
    assert!(rt.state.diff.collapsed(0));
    press(&mut rt, "df0/inner/toggle");
    assert!(!rt.state.diff.collapsed(0));
    assert!(rt.state.toggles.is_empty());
}
