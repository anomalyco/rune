use std::cell::Cell;
use std::rc::Rc;

use rune::{
    ChromeInsets, Cx, El, Env, Key, KeyEvent, Modifier, Mods, Runtime, TextEdit, TextStyle, col,
    el, text_input,
};

use crate::{
    Button, ControlSize, Kit, Menu, MenuEntry, MenuItem, Menubar, MenubarMenu, WindowTitlebar,
    root,
};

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

#[test]
fn memoized_triggers_close_open_submenu_on_hover_and_keyboard_switch() {
    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        SplitApp { memo_builds: memo_builds.clone(), ..Default::default() },
        clipped_titlebar_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    let (fx, fy) = rt.find("file-trigger").unwrap();
    let (ex, ey) = rt.find("edit-trigger").unwrap();

    // Open File -> Share while build_triggers stays memoized (not invalidated by share_open).
    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    let builds_before_sub = memo_builds.get();
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));
    press_key(&mut rt, Key::Right);
    assert!(rt.state.share_open);
    assert!(live_el(&rt, "share-mail").is_some());
    assert_eq!(
        memo_builds.get(),
        builds_before_sub,
        "opening submenu must not invalidate memoized triggers",
    );

    // Hovering Edit via the memoized trigger must close Share so hovering back to File keeps it closed.
    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert!(!rt.state.share_open, "hovering Edit must close File's open submenu");
    assert!(live_el(&rt, "share-mail").is_none());

    rt.pointer_move(fx, fy);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(!rt.state.share_open, "hovering back to File must keep Share closed");
    assert!(live_el(&rt, "share-mail").is_none());

    // Keyboard stepping out of an open submenu also closes it cleanly.
    let builds_before_kbd_sub = memo_builds.get();
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Right);
    assert!(rt.state.share_open);
    assert_eq!(memo_builds.get(), builds_before_kbd_sub);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert!(!rt.state.share_open, "Right from submenu leaf must close Share on menu switch");
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(!rt.state.share_open);
    assert!(live_el(&rt, "share-mail").is_none());

    // Non-blocking dismiss trigger clicks and lone-Alt dismissal on memoized triggers also close Share.
    let nb_builds = Rc::new(Cell::new(0));
    let mut nb = Runtime::new(
        SplitApp {
            non_blocking: true,
            alt_activation: true,
            memo_builds: nb_builds.clone(),
            ..Default::default()
        },
        clipped_titlebar_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    nb.set_full_keyboard_access(true);
    settle(&mut nb);

    click_key(&mut nb, "file-trigger");
    let builds = nb_builds.get();
    press_key(&mut nb, Key::Down);
    press_key(&mut nb, Key::Down);
    press_key(&mut nb, Key::Right);
    assert!(nb.state.share_open);
    assert_eq!(nb_builds.get(), builds);

    // Re-clicking File trigger directly (no scrim) closes both Share and File.
    click_key(&mut nb, "file-trigger");
    assert_eq!(nb.state.open, None);
    assert!(!nb.state.share_open, "re-clicking memoized trigger must close open submenu");

    // Reopen File -> Share without rebuilding memoized triggers, then dismiss via lone Alt tap.
    click_key(&mut nb, "file-trigger");
    let builds = nb_builds.get();
    press_key(&mut nb, Key::Down);
    press_key(&mut nb, Key::Down);
    press_key(&mut nb, Key::Right);
    assert!(nb.state.share_open);
    assert_eq!(nb_builds.get(), builds);

    let alt = Mods { alt: true, ..Mods::default() };
    nb.key(KeyEvent { key: Key::Modifier { modifier: Modifier::AltLeft, pressed: true }, mods: alt });
    settle(&mut nb);
    nb.key(KeyEvent {
        key: Key::Modifier { modifier: Modifier::AltLeft, pressed: false },
        mods: Mods::default(),
    });
    settle(&mut nb);
    assert_eq!(nb.state.open, None);
    assert!(!nb.state.share_open, "lone Alt dismissal on memoized bar must close open submenu");

    click_key(&mut nb, "file-trigger");
    assert_eq!(nb.state.open.as_deref(), Some("file"));
    assert!(!nb.state.share_open);
    assert!(live_el(&nb, "share-mail").is_none());
}

#[derive(Default)]
struct SplitFocusApp {
    open: Option<String>,
    bar_return: Option<String>,
    edit_return: Option<String>,
    captured_on_open: Option<String>,
    capture_from_tx: bool,
    keyboard_focus_only: bool,
    non_blocking: bool,
    picked: Vec<String>,
    editor: TextEdit,
    memo_builds: Rc<Cell<usize>>,
}

fn build_focus_menubar(
    open: Option<&str>,
    bar_return: Option<&str>,
    edit_return: Option<&str>,
    non_blocking: bool,
    capture_from_tx: bool,
) -> Menubar {
    let file = Menu::new("file").item(MenuItem::new("New").key("file-new").on_select(
        |s: &mut SplitFocusApp| {
            s.picked.push("file-new".into());
            s.open = None;
        },
    ));
    let mut edit = Menu::new("edit")
        .item(MenuItem::new("Copy").key("edit-copy").on_select(|s: &mut SplitFocusApp| {
            s.picked.push("edit-copy".into());
            s.open = None;
        }))
        .item(MenuItem::new("Paste").key("edit-paste").on_select(|s: &mut SplitFocusApp| {
            s.picked.push("edit-paste".into());
            s.open = None;
        }));
    if let Some(target) = edit_return {
        edit = edit.focus_return(target);
    }
    let mut bar = Menubar::new("split-focus-bar")
        .open(open)
        .non_blocking_dismiss(non_blocking)
        .on_open_change_tx(move |s: &mut SplitFocusApp, open: Option<&str>, tx| {
            if s.open.is_none() && open.is_some() {
                s.captured_on_open = tx.focused().map(str::to_owned);
                if capture_from_tx {
                    s.bar_return = s.captured_on_open.clone();
                }
            }
            s.open = open.map(str::to_owned);
        })
        .menu(MenubarMenu::new("File", file))
        .menu(MenubarMenu::new("Edit", edit));
    if let Some(target) = bar_return {
        bar = bar.focus_return(target);
    }
    bar
}

fn split_focus_view(s: &SplitFocusApp, cx: &mut Cx<SplitFocusApp>) -> El {
    if s.keyboard_focus_only {
        cx.keyboard_focus_only();
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let builds = s.memo_builds.clone();
    let open = s.open.clone();
    let non_blocking = s.non_blocking;
    let capture_from_tx = s.capture_from_tx;
    let km = k.clone();

    let titlebar = rune::memo(
        "split-focus-titlebar",
        (open.clone(), non_blocking, capture_from_tx),
        move || {
            builds.set(builds.get() + 1);
            let triggers =
                build_focus_menubar(open.as_deref(), None, None, non_blocking, capture_from_tx)
                    .build_triggers(&km);
            let bar = WindowTitlebar::from_insets(ChromeInsets::default())
                .height(36.0)
                .leading(triggers)
                .title("Document")
                .build(&km);
            col().w_full().h(36.0).clip_soft(0.0).child(bar)
        },
    );

    build_focus_menubar(
        s.open.as_deref(),
        s.bar_return.as_deref(),
        s.edit_return.as_deref(),
        s.non_blocking,
        s.capture_from_tx,
    )
    .build_overlay(&k, &mut layer);

    let body = col().w_full().h_full().child(titlebar).child(
        col()
            .w_full()
            .grow(1.0)
            .padding(12.0)
            .gap(12.0)
            .child(
                text_input(&s.editor, TextStyle::new(13.0, 400.0))
                    .key("editor")
                    .size(200.0, 28.0)
                    .single_line()
                    .on_edit(|s: &mut SplitFocusApp| &mut s.editor),
            )
            .child(Button::new("Other").build(&k).key("other-btn")),
    );
    root(body, layer)
}

#[test]
fn split_build_triggers_and_overlay_preserve_trigger_focus_and_focus_return() {
    for keyboard_focus_only in [false, true] {
        let mut rt = Runtime::new(
            SplitFocusApp {
                capture_from_tx: true,
                keyboard_focus_only,
                ..SplitFocusApp::default()
            },
            split_focus_view,
            (640.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_full_keyboard_access(true);
        settle(&mut rt);

        rt.update(|_, tx| tx.focus("editor", true));
        settle(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Clicking trigger inside memoized build_triggers preserves editor focus for on_open_change_tx.
        click_key(&mut rt, "edit-trigger");
        assert_eq!(rt.state.captured_on_open.as_deref(), Some("editor"));
        assert_eq!(rt.state.open.as_deref(), Some("edit"));
        assert_eq!(focused_key(&rt).as_deref(), Some("edit-copy"));

        // Selecting an item returns focus to editor.
        click_key(&mut rt, "edit-copy");
        assert_eq!(rt.state.open, None);
        assert_eq!(rt.state.picked, ["edit-copy"]);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Escape and outside scrim click return focus to editor.
        click_key(&mut rt, "edit-trigger");
        press_key(&mut rt, Key::Escape);
        assert_eq!(rt.state.open, None);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        click_key(&mut rt, "edit-trigger");
        rt.pointer_down(500.0, 320.0);
        rt.pointer_up(500.0, 320.0);
        settle(&mut rt);
        assert_eq!(rt.state.open, None);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Non-blocking re-click on memoized trigger uses live focus_return from build_overlay.
        rt.update(|s, _| s.non_blocking = true);
        settle(&mut rt);
        click_key(&mut rt, "edit-trigger");
        click_key(&mut rt, "edit-trigger");
        assert_eq!(rt.state.open, None);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);
    }

    // Per-menu focus_return overrides menubar focus_return, even across memoized triggers,
    // and blank values fall back to the active trigger anchor.
    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        SplitFocusApp {
            bar_return: Some("editor".into()),
            edit_return: Some("other-btn".into()),
            non_blocking: true,
            memo_builds: memo_builds.clone(),
            ..SplitFocusApp::default()
        },
        split_focus_view,
        (640.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    click_key(&mut rt, "edit-trigger");
    let builds_while_open = memo_builds.get();
    rt.update(|s, _| s.edit_return = Some("other-btn".into()));
    settle(&mut rt);
    assert_eq!(memo_builds.get(), builds_while_open);
    click_key(&mut rt, "edit-trigger");
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));

    click_key(&mut rt, "file-trigger");
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    rt.update(|s, _| {
        s.bar_return = Some("  ".into());
        s.edit_return = Some(String::new());
    });
    settle(&mut rt);
    click_key(&mut rt, "file-trigger");
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));
}

#[test]
fn memoized_triggers_stay_synced_past_64_live_menubars() {
    #[derive(Default)]
    struct ManyBarsApp {
        open: Option<String>,
        share_open: bool,
        extra_bars: usize,
        memo_builds: Rc<Cell<usize>>,
    }

    fn make_primary(open: Option<&str>, share_open: bool) -> Menubar {
        let share_entries = vec![MenuEntry::item(
            MenuItem::new("Mail").key("many-share-mail").on_select(|s: &mut ManyBarsApp| {
                s.open = None;
            }),
        )];
        let file = Menu::new("many-file")
            .item(MenuItem::new("New").key("many-file-new").on_select(|s: &mut ManyBarsApp| {
                s.open = None;
            }))
            .item(
                MenuItem::new("Share")
                    .key("many-file-share")
                    .submenu(share_entries, share_open)
                    .on_submenu(|s: &mut ManyBarsApp, open| s.share_open = open),
            );
        let edit = Menu::new("many-edit")
            .item(MenuItem::new("Undo").key("many-edit-undo").on_select(|s: &mut ManyBarsApp| {
                s.open = None;
            }));
        Menubar::new("many-primary-bar")
            .open(open)
            .on_open_change(|s: &mut ManyBarsApp, open| s.open = open.map(str::to_owned))
            .menu(MenubarMenu::new("File", file))
            .menu(MenubarMenu::new("Edit", edit))
    }

    fn many_bars_view(s: &ManyBarsApp, _: &mut Cx<ManyBarsApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let builds = s.memo_builds.clone();
        let open = s.open.clone();
        let km = k.clone();

        let titlebar = rune::memo("many-primary-titlebar", open.clone(), move || {
            builds.set(builds.get() + 1);
            let triggers = make_primary(open.as_deref(), false).build_triggers(&km);
            col().w_full().h(36.0).clip_soft(0.0).child(triggers)
        });

        make_primary(s.open.as_deref(), s.share_open).build_overlay(&k, &mut layer);

        let mut extras = col().w_full().h(1.0).clip_soft(0.0);
        for i in 0..s.extra_bars {
            let bar_key = format!("many-extra-bar-{i}");
            let menu_key = format!("many-extra-menu-{i}");
            let triggers = Menubar::new(bar_key)
                .on_open_change(|_: &mut ManyBarsApp, _| {})
                .menu(MenubarMenu::new("Item", Menu::new(menu_key)))
                .build_triggers(&k);
            extras = extras.child(triggers);
        }

        root(col().w_full().h_full().child(titlebar).child(extras), layer)
    }

    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        ManyBarsApp { memo_builds: memo_builds.clone(), ..Default::default() },
        many_bars_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    // Open File on the primary bar, then mount >64 additional live menubars without invalidating
    // the primary bar's memoized triggers.
    click_key(&mut rt, "many-file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("many-file"));
    let builds_while_open = memo_builds.get();

    rt.update(|s, _| s.extra_bars = super::MAX_TRACKED_MENUBARS + 4);
    settle(&mut rt);
    assert_eq!(
        memo_builds.get(),
        builds_while_open,
        "mounting sibling menubars must not rebuild primary memoized triggers",
    );

    // Open File -> Share via the overlay while the memoized triggers stay untouched, then hover
    // Edit on the memoized trigger: the primary bar must still share state with its overlay.
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("many-file-share"));
    press_key(&mut rt, Key::Right);
    assert!(rt.state.share_open);
    assert!(live_el(&rt, "many-share-mail").is_some());
    assert_eq!(memo_builds.get(), builds_while_open);

    let (ex, ey) = rt.find("many-edit-trigger").unwrap();
    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("many-edit"));
    assert!(
        !rt.state.share_open,
        "memoized trigger must stay synced with overlay even with >64 live menubars",
    );
    assert!(live_el(&rt, "many-share-mail").is_none());

    // Direct store check: dead entries are swept on insert and rest while >64 live entries stay.
    let live_count = super::MAX_TRACKED_MENUBARS + 8;
    let live: Vec<(String, Rc<super::MenubarShared>)> = (0..live_count)
        .map(|i| {
            let key = format!("registry-live-bar-{i}");
            let shared = super::menubar_shared(&key);
            (key, shared)
        })
        .collect();
    for (key, shared) in &live {
        assert!(
            Rc::ptr_eq(&super::menubar_shared(key), shared),
            "live entry `{key}` must not be evicted past MAX_TRACKED_MENUBARS",
        );
    }

    let dead_count = live_count * 4;
    for i in 0..dead_count {
        drop(super::menubar_shared(&format!("registry-dead-bar-{i}")));
    }
    for (key, shared) in &live {
        assert!(
            Rc::ptr_eq(&super::menubar_shared(key), shared),
            "live entry `{key}` must survive dead-entry sweeps",
        );
    }
    {
        let store = super::menubar_store();
        let guard = store.borrow();
        assert!(
            !guard.bars.contains_key("registry-dead-bar-0"),
            "earlier dead entries must be swept once insertion exceeds prune threshold",
        );
        let dead_remaining = guard
            .bars
            .keys()
            .filter(|key| key.starts_with("registry-dead-bar-"))
            .count();
        assert!(
            dead_remaining < dead_count,
            "dead entries must be pruned rather than growing unboundedly",
        );
    }

    drop(live);
    {
        let store = super::menubar_store();
        super::rest_menubar_store(&mut store.borrow_mut(), 0);
        let guard = store.borrow();
        assert!(
            !guard.bars.keys().any(|key| {
                key.starts_with("registry-live-bar-") || key.starts_with("registry-dead-bar-")
            }),
            "rest sweep must reclaim all dead menubar entries",
        );
    }
}

#[test]
fn memoized_triggers_without_open_dep_toggle_close_reopen_and_rest_cleanly() {
    #[derive(Default)]
    struct StaticMemoApp {
        open: Option<String>,
        builds: Rc<Cell<usize>>,
    }

    fn make_bar(open: Option<&str>, non_blocking: bool) -> Menubar {
        let file = Menu::new("sm-file")
            .item(MenuItem::new("New").key("sm-file-new").on_select(|s: &mut StaticMemoApp| s.open = None));
        let edit = Menu::new("sm-edit")
            .item(MenuItem::new("Undo").key("sm-edit-undo").on_select(|s: &mut StaticMemoApp| s.open = None));
        Menubar::new("sm-bar")
            .open(open)
            .non_blocking_dismiss(non_blocking)
            .on_open_change(|s: &mut StaticMemoApp, next| s.open = next.map(str::to_owned))
            .menu(MenubarMenu::new("File", file))
            .menu(MenubarMenu::new("Edit", edit))
    }

    fn view(s: &StaticMemoApp, _: &mut Cx<StaticMemoApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let builds = s.builds.clone();
        let km = k.clone();
        let triggers = rune::memo("static-menubar-triggers", (), move || {
            builds.set(builds.get() + 1);
            make_bar(None, false).build_triggers(&km)
        });
        make_bar(s.open.as_deref(), true).build_overlay(&k, &mut layer);
        root(col().w_full().h_full().child(triggers), layer)
    }

    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        StaticMemoApp { open: None, builds: builds.clone() },
        view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    assert_eq!(builds.get(), 1);

    click_key(&mut rt, "sm-file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("sm-file"));
    assert_eq!(builds.get(), 1);

    click_key(&mut rt, "sm-file-trigger");
    assert_eq!(rt.state.open, None, "memoized trigger must toggle close without rebuilding");
    assert_eq!(builds.get(), 1);

    click_key(&mut rt, "sm-file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("sm-file"), "memoized trigger must reopen without rebuilding");
    assert_eq!(builds.get(), 1);

    rt.pointer_down(600.0, 400.0);
    rt.pointer_up(600.0, 400.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    let store = super::menubar_store();
    super::rest_menubar_store(&mut store.borrow_mut(), 0);
    let keep = super::menubar_shared("sm-shrink-keep");
    let dead: Vec<_> = (0..80).map(|i| super::menubar_shared(&format!("sm-shrink-dead-{i}"))).collect();
    let peak_cap = store.borrow().bars.capacity();
    drop(dead);
    assert!(peak_cap > crate::budget::hash_usable_cap(8));
    super::rest_menubar_store(&mut store.borrow_mut(), 0);
    let kept_cap = store.borrow().bars.capacity();
    assert!(kept_cap < peak_cap, "rest must shrink excess menubar capacity: {kept_cap} vs {peak_cap}");
    assert!(store.borrow().bars.contains_key("sm-shrink-keep"));
    drop(keep);
    super::rest_menubar_store(&mut store.borrow_mut(), 0);
    assert!(store.borrow().bars.is_empty());
    assert_eq!(store.borrow().bars.capacity(), 0);
}

#[test]
fn non_blocking_same_frame_hover_enter_and_press_keeps_sibling_open() {
    let mut rt = Runtime::new(
        SplitApp { non_blocking: true, ..Default::default() },
        clipped_titlebar_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    let (ex, ey) = rt.find("edit-trigger").unwrap();
    rt.pointer_move(ex, ey);
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    settle(&mut rt);
    assert_eq!(
        rt.state.open.as_deref(),
        Some("edit"),
        "same-frame hover-enter then press on a non-blocking sibling must keep it open",
    );
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // A later-frame click on the hover-opened sibling still toggles it closed.
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open, None, "next-frame click on hover-opened sibling must close it");
}