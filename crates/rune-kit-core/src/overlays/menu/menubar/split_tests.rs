use std::cell::Cell;
use std::rc::Rc;

use rune::{ChromeInsets, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

use crate::{ControlSize, Kit, Menu, MenuEntry, MenuItem, Menubar, MenubarMenu, WindowTitlebar, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn focused_visible<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.elements().into_iter().find(|e| e.focused).is_some_and(|e| e.focus_visible)
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element `{key}`"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt);
}

#[derive(Default)]
struct SplitApp {
    open: Option<String>,
    share_open: bool,
    non_blocking: bool,
    alt_activation: bool,
    selected: Vec<String>,
    canvas_clicks: usize,
    memo_builds: Rc<Cell<usize>>,
}

fn build_menubar(
    open: Option<&str>,
    share_open: bool,
    non_blocking: bool,
    alt_activation: bool,
) -> Menubar {
    let share_entries = vec![MenuEntry::item(
        MenuItem::new("Mail").key("share-mail").on_select(|s: &mut SplitApp| {
            s.selected.push("share-mail".into());
            s.open = None;
        }),
    )];
    let file = Menu::new("file")
        .item(MenuItem::new("New").key("file-new").on_select(|s: &mut SplitApp| {
            s.selected.push("file-new".into());
            s.open = None;
        }))
        .item(
            MenuItem::new("Share")
                .key("file-share")
                .submenu(share_entries, share_open)
                .on_submenu(|s: &mut SplitApp, open| s.share_open = open),
        )
        .item(MenuItem::new("Save").key("file-save").on_select(|s: &mut SplitApp| {
            s.selected.push("file-save".into());
            s.open = None;
        }));
    let edit = Menu::new("edit")
        .label("Edit commands")
        .item(MenuItem::new("Undo").key("edit-undo").on_select(|s: &mut SplitApp| {
            s.selected.push("edit-undo".into());
            s.open = None;
        }))
        .item(MenuItem::new("Redo").key("edit-redo").on_select(|s: &mut SplitApp| {
            s.selected.push("edit-redo".into());
            s.open = None;
        }));
    let view = Menu::new("view").item(MenuItem::new("Zoom In").key("view-zoom").on_select(
        |s: &mut SplitApp| {
            s.selected.push("view-zoom".into());
            s.open = None;
        },
    ));

    Menubar::new("titlebar-bar")
        .label("Application menu")
        .control_size(ControlSize::Regular)
        .open(open)
        .non_blocking_dismiss(non_blocking)
        .alt_activation(alt_activation)
        .on_open_change(|s: &mut SplitApp, open| s.open = open.map(str::to_owned))
        .menu(MenubarMenu::new("File", file).access_key('f'))
        .menu(MenubarMenu::new("Edit", edit).access_key('e'))
        .menu(MenubarMenu::placeholder("format", "Format").help("Formatting comes later"))
        .menu(MenubarMenu::new("View", view).access_key('v'))
}

fn clipped_titlebar_view(s: &SplitApp, _: &mut Cx<SplitApp>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let builds = s.memo_builds.clone();
    let open = s.open.clone();
    let non_blocking = s.non_blocking;
    let alt_activation = s.alt_activation;
    let km = k.clone();

    let titlebar = rune::memo(
        "clipped-titlebar",
        (open.clone(), non_blocking, alt_activation),
        move || {
            builds.set(builds.get() + 1);
            let triggers =
                build_menubar(open.as_deref(), false, non_blocking, alt_activation).build_triggers(&km);
            let bar = WindowTitlebar::from_insets(ChromeInsets::default())
                .height(36.0)
                .leading(triggers)
                .title("Document")
                .build(&km);
            col().w_full().h(36.0).clip_soft(0.0).child(bar)
        },
    );

    build_menubar(s.open.as_deref(), s.share_open, s.non_blocking, s.alt_activation)
        .build_overlay(&k, &mut layer);

    let canvas = el()
        .key("canvas")
        .w_full()
        .grow(1.0)
        .on_press(|s: &mut SplitApp| s.canvas_clicks += 1);

    root(col().w_full().h_full().child(titlebar).child(canvas), layer)
}

#[test]
fn split_build_triggers_and_overlay_in_clipped_titlebar_escape_clip_switch_and_dismiss() {
    // Closed, unknown, or disabled open keys push nothing into layer.
    let k = Kit::neutral(true);
    for open in [None, Some("missing"), Some("format")] {
        let mut closed_layer = Vec::new();
        build_menubar(open, false, false, false).build_overlay(&k, &mut closed_layer);
        assert!(closed_layer.is_empty(), "open={open:?} must push no overlay elements");
    }

    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        SplitApp { memo_builds: memo_builds.clone(), ..Default::default() },
        clipped_titlebar_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    assert_eq!(memo_builds.get(), 1);
    assert!(live_el(&rt, "file-menu").is_none());
    assert!(live_el(&rt, "titlebar-bar-scrim").is_none());

    // Clicking File inside the 36 pt clipped titlebar mounts an unclipped menu at the window root.
    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(live_el(&rt, "titlebar-bar-scrim").is_some());
    let file_trig = live_el(&rt, "file-trigger").expect("file-trigger");
    let file_menu = live_el(&rt, "file-menu").expect("file-menu");
    assert!(file_menu.rect[1] >= file_trig.rect[1] + file_trig.rect[3] - 0.5, "menu opens below trigger");
    assert!(file_menu.rect[1] + file_menu.rect[3] > 36.0, "menu extends past 36 pt clipped titlebar");
    assert!((file_menu.visible[2] - file_menu.rect[2]).abs() < 0.5, "root menu width must not clip");
    assert!((file_menu.visible[3] - file_menu.rect[3]).abs() < 0.5, "root menu height must not clip");

    // Hovering sibling triggers switches menus cleanly and skips disabled placeholders.
    let (ex, ey) = rt.find("edit-trigger").unwrap();
    let (fmt_x, fmt_y) = rt.find("format-trigger").unwrap();
    let (vx, vy) = rt.find("view-trigger").unwrap();

    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert!(live_el(&rt, "file-menu").is_none());
    let edit_menu = live_el(&rt, "edit-menu").expect("edit-menu");
    assert!((edit_menu.visible[3] - edit_menu.rect[3]).abs() < 0.5, "switched edit menu must not clip");

    rt.pointer_move(fmt_x, fmt_y);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"), "disabled placeholder must not steal open state");

    rt.pointer_move(vx, vy);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    let view_menu = live_el(&rt, "view-menu").expect("view-menu");
    assert!((view_menu.visible[3] - view_menu.rect[3]).abs() < 0.5, "switched view menu must not clip");

    // Arrow keys step across enabled menus (skipping disabled Format) and respect submenus.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-undo"));

    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    assert_eq!(focused_key(&rt).as_deref(), Some("view-zoom"));

    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    // Opening a controlled submenu inside the root overlay does not rebuild the memoized titlebar.
    let builds_before_sub = memo_builds.get();
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));
    press_key(&mut rt, Key::Right);
    assert!(rt.state.share_open);
    assert_eq!(memo_builds.get(), builds_before_sub);
    let sub_mail = live_el(&rt, "share-mail").expect("share-mail");
    assert!((sub_mail.visible[3] - sub_mail.rect[3]).abs() < 0.5, "submenu must not clip");

    // Escape closes submenu first, then closes File and returns focus to its trigger with a ring.
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));

    // Outside click dismisses and swallows by default; re-clicking active trigger toggles closed.
    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert!(live_el(&rt, "file-menu").is_none());
    assert!(live_el(&rt, "titlebar-bar-scrim").is_none());
    assert_eq!(rt.state.canvas_clicks, 0);

    click_key(&mut rt, "edit-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    click_key(&mut rt, "edit-trigger");
    assert_eq!(rt.state.open, None);

    // Selecting an item from the root-mounted menu fires its callback and closes cleanly.
    click_key(&mut rt, "file-trigger");
    click_key(&mut rt, "file-new");
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.selected, vec!["file-new"]);
}

#[test]
fn split_build_triggers_and_overlay_match_monolithic_a11y_non_blocking_and_alt_keys() {
    struct Pair {
        open: Option<String>,
        split: bool,
    }
    fn pair_view(s: &Pair, _: &mut Cx<Pair>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let make = || {
            Menubar::new("pair-bar")
                .label("Application menu")
                .open(s.open.as_deref())
                .on_open_change(|s: &mut Pair, open| s.open = open.map(str::to_owned))
                .menu(MenubarMenu::new("File", Menu::new("file").item(MenuItem::new("New").key("f-new"))))
                .menu(MenubarMenu::new("Edit", Menu::new("edit").label("Edit commands").item(MenuItem::new("Undo").key("e-undo"))))
                .menu(MenubarMenu::placeholder("format", "Format"))
        };
        let bar = if s.split {
            let triggers = make().build_triggers(&k);
            make().build_overlay(&k, &mut layer);
            triggers
        } else {
            make().build(&k, &mut layer)
        };
        let titlebar = WindowTitlebar::from_insets(ChromeInsets::default())
            .height(36.0)
            .leading(bar)
            .title("Document")
            .build(&k);
        root(col().w_full().h_full().child(col().w_full().h(36.0).clip_soft(0.0).child(titlebar)), layer)
    }

    // Monolithic Menubar::build and split build_triggers + build_overlay emit identical a11y trees.
    for open in [None, Some("file")] {
        let mut mono = Runtime::new(
            Pair { open: open.map(str::to_owned), split: false },
            pair_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        let mut split = Runtime::new(
            Pair { open: open.map(str::to_owned), split: true },
            pair_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        settle(&mut mono);
        settle(&mut split);
        assert_eq!(
            mono.accessibility_json(),
            split.accessibility_json(),
            "open={open:?}: split build_triggers + build_overlay must match Menubar::build a11y tree"
        );
    }

    // Non-blocking dismiss passes outside clicks through and keeps sibling switching intact.
    let mut rt = Runtime::new(
        SplitApp { non_blocking: true, alt_activation: true, ..Default::default() },
        clipped_titlebar_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(live_el(&rt, "titlebar-bar-scrim").is_none());

    click_key(&mut rt, "edit-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("edit"));

    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_clicks, 1, "non-blocking dismiss must pass outside click to canvas");

    // Alt+<key> and F10 work across split trigger and overlay halves.
    let alt = Mods { alt: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: alt });
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    rt.key(KeyEvent { key: Key::Text("e".into()), mods: alt });
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-undo"));

    press_key(&mut rt, Key::Function(10));
    assert_eq!(rt.state.open, None);
}