use std::cell::Cell;
use std::rc::Rc;

use rune::accesskit::Action;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col, row};
use serde_json::Value;

use crate::{Button, Kit, Menu, MenuEntry, MenuItem, root};

struct PressState {
    menu_open: bool,
    modal: bool,
    export_open: bool,
    share_open: bool,
    nested_open: bool,
    disabled_open: bool,
    dual_open: bool,
    dual_selected: usize,
    builds: Rc<Cell<usize>>,
}

impl PressState {
    fn open(modal: bool) -> Self {
        Self {
            menu_open: true,
            modal,
            export_open: false,
            share_open: false,
            nested_open: false,
            disabled_open: false,
            dual_open: false,
            dual_selected: 0,
            builds: Rc::new(Cell::new(0)),
        }
    }
}

fn menu_view(s: &PressState, _: &mut Cx<PressState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let nested_sub = vec![MenuEntry::item(MenuItem::new("SVG").key("svg"))];
    let export_sub = vec![
        MenuEntry::item(MenuItem::new("PDF").key("pdf")),
        MenuEntry::item(MenuItem::new("PNG").key("png")),
        MenuEntry::item(
            MenuItem::new("More")
                .key("nested")
                .submenu(nested_sub, s.nested_open)
                .on_submenu(|s: &mut PressState, open| s.nested_open = open),
        ),
    ];
    let share_sub = vec![MenuEntry::item(MenuItem::new("Mail").key("mail"))];
    let static_sub = vec![MenuEntry::item(MenuItem::new("Item").key("static-item"))];
    let locked_sub = vec![MenuEntry::item(MenuItem::new("Hidden").key("hidden"))];
    let dual_sub = vec![MenuEntry::item(MenuItem::new("Sub").key("dual-sub"))];
    let mut menu = Menu::new("file")
        .trigger(Button::new("File").build(&k))
        .item(MenuItem::new("New").key("new"))
        .item(
            MenuItem::new("Export")
                .key("export")
                .submenu(export_sub, s.export_open)
                .on_submenu(|s: &mut PressState, open| s.export_open = open),
        )
        .item(
            MenuItem::new("Share")
                .key("share")
                .submenu(share_sub, s.share_open)
                .on_submenu(|s: &mut PressState, open| s.share_open = open),
        )
        .item(MenuItem::new("Static").key("uncontrolled").submenu(static_sub, false))
        .item(
            MenuItem::new("Locked Sub")
                .key("disabled-sub")
                .disabled(true)
                .submenu(locked_sub, s.disabled_open)
                .on_submenu(|s: &mut PressState, open| s.disabled_open = open),
        )
        .item(
            MenuItem::new("Dual")
                .key("dual")
                .submenu(dual_sub, s.dual_open)
                .on_submenu(|s: &mut PressState, open| s.dual_open = open)
                .on_select(|s: &mut PressState| s.dual_selected += 1),
        )
        .open(s.menu_open);
    if s.modal {
        menu = menu.on_close(|s: &mut PressState| s.menu_open = false);
    }
    let trigger = menu.build(&k, &mut layer);
    root(col().w_full().h_full().padding(16.0).child(row().w_full().child(trigger)), layer)
}

fn mount(state: PressState) -> Runtime<PressState> {
    let mut rt = Runtime::new(state, menu_view, (800.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn center<S>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .target;
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn has_live<S>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn focused<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn tick<S>(rt: &mut Runtime<S>, frames: usize) {
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(n: &Value, state: &str) -> bool {
    n["states"].as_array().is_some_and(|a| a.iter().any(|s| s == state))
}

fn has_action(n: &Value, action: &str) -> bool {
    n["actions"].as_array().is_some_and(|a| a.iter().any(|s| s == action))
}

#[test]
fn pointer_click_opens_submenu_in_same_frame_and_keeps_focus_on_row() {
    let mut rt = mount(PressState::open(true));
    let (ex, ey) = center(&rt, "export");

    // Click without advancing the clock past SUBMENU_HOVER_DELAY.
    rt.pointer_move(ex, ey);
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    rt.frame(0.0);
    assert!(rt.state.export_open, "click must open submenu in the same frame");
    assert!(has_live(&rt, "export-sub-menu"), "submenu surface must mount in the same frame");
    assert_eq!(focused(&rt).as_deref(), Some("export"), "pointer click must leave focus on the row");

    // Settle entrance motion, then verify clicking an already-open submenu row keeps it open
    // without rebuilding the view.
    rt.settle_all();
    rt.check_live_only(false);
    rt.frame(0.0);
    rt.frame(0.0);
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    rt.frame(0.0);
    assert!(rt.state.export_open, "re-clicking open submenu row must keep it open");
    assert_eq!(rt.state.builds.get(), builds, "no-op submenu re-click must not rebuild view");
    assert!(rt.live_only_events() > skips, "no-op submenu re-click must call tx.live_only()");
    rt.check_live_only(true);

    // Clicking a sibling submenu row switches immediately in the same frame.
    let (sx, sy) = center(&rt, "share");
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    assert!(!rt.state.export_open, "clicking sibling submenu row must close prior submenu");
    assert!(rt.state.share_open, "clicking sibling submenu row must open its submenu immediately");
    assert!(has_live(&rt, "share-sub-menu"));
    assert_eq!(focused(&rt).as_deref(), Some("share"));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn touch_tap_opens_submenu_without_hover_and_switches_siblings() {
    let mut rt = mount(PressState::open(true));
    let (ex, ey) = center(&rt, "export");

    rt.touch(1, TouchPhase::Started, ex, ey, 0.0);
    rt.touch(1, TouchPhase::Ended, ex, ey, 0.04);
    rt.frame(0.04);
    assert!(rt.state.export_open, "touch tap must open submenu without hover delay");
    assert!(has_live(&rt, "export-sub-menu"));

    // Tapping the open row again keeps its submenu open.
    rt.touch(2, TouchPhase::Started, ex, ey, 0.20);
    rt.touch(2, TouchPhase::Ended, ex, ey, 0.24);
    rt.frame(0.04);
    assert!(rt.state.export_open, "second touch tap must keep submenu open");

    // Tapping a sibling closes the first submenu and opens the sibling immediately.
    let (sx, sy) = center(&rt, "share");
    rt.touch(3, TouchPhase::Started, sx, sy, 0.40);
    rt.touch(3, TouchPhase::Ended, sx, sy, 0.44);
    rt.frame(0.04);
    assert!(!rt.state.export_open, "tapping sibling must close prior submenu");
    assert!(rt.state.share_open, "tapping sibling must open its submenu");
    assert!(has_live(&rt, "share-sub-menu"));
}

#[test]
fn assistive_press_expand_and_collapse_manage_submenu_and_focus() {
    let mut rt = mount(PressState::open(true));
    let tree = rt.accessibility_json();
    let export = find_a11y(&tree, "export").expect("export row in a11y tree");
    assert!(has_state(export, "collapsed"));
    assert!(has_action(export, "click"), "controlled submenu row must advertise Click");
    assert!(has_action(export, "expand"), "closed submenu row must advertise Expand");
    assert!(!has_action(export, "collapse"), "closed submenu row must not advertise Collapse");
    assert!(!rt.accessibility_action("export", Action::Collapse, None));

    // Default action (AXPress / Click) opens the submenu and focuses its first item.
    assert!(rt.accessibility_action("export", Action::Click, None));
    rt.frame(0.0);
    assert!(rt.state.export_open, "AXPress must open submenu immediately");
    tick(&mut rt, 3);
    assert_eq!(focused(&rt).as_deref(), Some("pdf"), "AXPress must move focus to submenu's first item");

    let open_tree = rt.accessibility_json();
    let open_export = find_a11y(&open_tree, "export").expect("open export row");
    assert!(has_state(open_export, "expanded"));
    assert!(has_action(open_export, "click"));
    assert!(has_action(open_export, "collapse"), "open submenu row must advertise Collapse");
    assert!(!has_action(open_export, "expand"), "open submenu row must not advertise Expand");
    assert!(!rt.accessibility_action("export", Action::Expand, None));

    // Nested submenu opens and collapses via assistive actions without closing the parent submenu.
    assert!(rt.accessibility_action("nested", Action::Click, None));
    rt.frame(0.0);
    assert!(rt.state.nested_open && rt.state.export_open);
    tick(&mut rt, 3);
    assert_eq!(focused(&rt).as_deref(), Some("svg"));
    assert!(rt.accessibility_action("nested", Action::Collapse, None));
    rt.frame(0.0);
    assert!(!rt.state.nested_open && rt.state.export_open);
    assert_eq!(focused(&rt).as_deref(), Some("nested"));

    // Collapsing the parent submenu closes it and returns focus to its row.
    assert!(rt.accessibility_action("export", Action::Collapse, None));
    rt.frame(0.0);
    assert!(!rt.state.export_open, "Collapse must close submenu immediately");
    assert_eq!(focused(&rt).as_deref(), Some("export"), "Collapse must return focus to submenu row");
    assert!(rt.state.menu_open, "parent menu must stay open");
    rt.settle_all();
    rt.frame(0.0);

    // Expand opens the submenu and focuses its first item.
    assert!(rt.accessibility_action("export", Action::Expand, None));
    rt.frame(0.0);
    assert!(rt.state.export_open, "Expand must open submenu immediately");
    tick(&mut rt, 3);
    assert_eq!(focused(&rt).as_deref(), Some("pdf"), "Expand must move focus to submenu's first item");

    // Expanding a sibling closes the open submenu and focuses the sibling's first item.
    assert!(rt.accessibility_action("share", Action::Expand, None));
    rt.frame(0.0);
    assert!(!rt.state.export_open && rt.state.share_open);
    tick(&mut rt, 3);
    assert_eq!(focused(&rt).as_deref(), Some("mail"));

    // Re-activating an open submenu row with assistive Click toggles it closed and restores focus.
    assert!(rt.accessibility_action("share", Action::Click, None));
    rt.frame(0.0);
    assert!(!rt.state.share_open);
    assert_eq!(focused(&rt).as_deref(), Some("share"));
}

#[test]
fn disabled_uncontrolled_and_on_select_submenu_rows_keep_their_contracts() {
    let mut rt = mount(PressState::open(false));
    let tree = rt.accessibility_json();

    let uncontrolled = find_a11y(&tree, "uncontrolled").expect("uncontrolled submenu row");
    assert!(has_state(uncontrolled, "collapsed"));
    assert!(!has_action(uncontrolled, "click"));
    assert!(!has_action(uncontrolled, "expand"));
    assert!(!has_action(uncontrolled, "collapse"));
    assert!(!rt.accessibility_action("uncontrolled", Action::Click, None));
    assert!(!rt.accessibility_action("uncontrolled", Action::Expand, None));

    let disabled = find_a11y(&tree, "disabled-sub").expect("disabled submenu row");
    assert!(has_state(disabled, "disabled"));
    assert!(!has_action(disabled, "click"));
    assert!(!has_action(disabled, "expand"));
    assert!(!has_action(disabled, "collapse"));
    assert!(!rt.accessibility_action("disabled-sub", Action::Click, None));
    assert!(!rt.accessibility_action("disabled-sub", Action::Expand, None));
    let (dx, dy) = center(&rt, "disabled-sub");
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    assert!(!rt.state.disabled_open, "disabled submenu row must not open on click");

    // A submenu row that also installs on_select keeps its explicit select handler on press.
    let (bx, by) = center(&rt, "dual");
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.dual_selected, 1, "explicit on_select must keep running on press");
    assert!(!rt.state.dual_open);
}

#[test]
fn keyboard_open_closes_sibling_and_reenters_already_open_submenu() {
    let mut state = PressState::open(false);
    state.export_open = true;
    let mut rt = mount(state);

    rt.update(|_, tx| tx.focus("share", true));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("share"));

    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    tick(&mut rt, 3);
    assert!(!rt.state.export_open, "keyboard open on sibling must close open submenu");
    assert!(rt.state.share_open);
    assert_eq!(focused(&rt).as_deref(), Some("mail"));

    // Keyboard Enter on an already-open submenu row stays handled by on_key (re-enters instead of collapsing).
    rt.update(|_, tx| tx.focus("share", true));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("share"));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    tick(&mut rt, 3);
    assert!(rt.state.share_open, "Enter on an open submenu row must keep it open");
    assert_eq!(focused(&rt).as_deref(), Some("mail"));
}
