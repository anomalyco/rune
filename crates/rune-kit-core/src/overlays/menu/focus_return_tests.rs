//! Deterministic headless tests for `Menu::focus_return`, `Menubar::focus_return`, and
//! focus preservation on `Menubar` trigger press (#6283).

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, el, row, text_input};

use crate::{Button, Kit, Menu, MenuEntry, MenuItem, Menubar, MenubarMenu, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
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
struct MenuFocusApp {
    open: bool,
    sub_open: bool,
    return_to: Option<String>,
    picked: Vec<String>,
    editor: TextEdit,
}

fn menu_focus_view(s: &MenuFocusApp, _: &mut Cx<MenuFocusApp>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let trigger_btn = Button::new("Actions")
        .on_press(|s: &mut MenuFocusApp| s.open = !s.open)
        .build(&k)
        .key("actions-btn");
    let sub = vec![MenuEntry::item(
        MenuItem::new("Export PDF").key("export-pdf").on_select(|s: &mut MenuFocusApp| {
            s.picked.push("pdf".into());
            s.open = false;
        }),
    )];
    let mut menu = Menu::new("actions")
        .trigger(trigger_btn)
        .open(s.open)
        .on_close(|s: &mut MenuFocusApp| s.open = false)
        .item(MenuItem::new("Copy").key("copy").on_select(|s: &mut MenuFocusApp| {
            s.picked.push("copy".into());
            s.open = false;
        }))
        .item(MenuItem::new("Paste").key("paste").on_select(|s: &mut MenuFocusApp| {
            s.picked.push("paste".into());
            s.open = false;
        }))
        .item(
            MenuItem::new("Export")
                .key("export")
                .submenu(sub, s.sub_open)
                .on_submenu(|s: &mut MenuFocusApp, open| s.sub_open = open),
        );
    if let Some(target) = &s.return_to {
        menu = menu.focus_return(target.as_str());
    }
    let trigger = menu.build(&k, &mut layer);
    let body = col()
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(12.0)
        .child(row().child(trigger))
        .child(
            text_input(&s.editor, TextStyle::new(13.0, 400.0))
                .key("editor")
                .size(200.0, 28.0)
                .single_line()
                .on_edit(|s: &mut MenuFocusApp| &mut s.editor),
        );
    root(body, layer)
}

#[test]
fn menu_focus_return_restores_explicit_target_and_falls_back_when_blank() {
    let mut rt = Runtime::new(
        MenuFocusApp { return_to: Some("editor".into()), ..MenuFocusApp::default() },
        menu_focus_view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    // Pointer trigger open + Escape returns focus to explicit focus_return target (`editor`).
    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    click_key(&mut rt, "actions-trigger");
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("copy"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Pointer trigger open + item click returns focus to `editor`.
    click_key(&mut rt, "actions-trigger");
    assert!(rt.state.open);
    click_key(&mut rt, "copy");
    assert!(!rt.state.open);
    assert_eq!(rt.state.picked, ["copy"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Keyboard open on trigger + Enter on item returns focus to `editor`.
    rt.update(|_, tx| tx.focus("actions-btn", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.open);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Blank focus_return clears override and falls back to the trigger anchor (`actions-btn`).
    rt.update(|s, _| s.return_to = Some("   ".into()));
    settle(&mut rt);
    click_key(&mut rt, "actions-trigger");
    assert!(rt.state.open);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("actions-btn"));
}

#[test]
fn menu_focus_return_restores_configured_target_when_closing_from_submenu() {
    let mut rt = Runtime::new(
        MenuFocusApp { return_to: Some("editor".into()), ..MenuFocusApp::default() },
        menu_focus_view,
        (640.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    // Open via keyboard from `actions-btn` (distinct from configured `editor` target), move into
    // the sibling submenu surface, and activate `export-pdf` via Enter.
    rt.update(|_, tx| tx.focus("actions-btn", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.open);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("export"));
    press_key(&mut rt, Key::Right);
    assert!(rt.state.sub_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("export-pdf"));
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.open);
    assert!(!rt.state.sub_open);
    assert_eq!(rt.state.picked, ["pdf"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Clicking the focused submenu item also returns focus to `editor`.
    rt.update(|_, tx| tx.focus("actions-btn", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("export-pdf"));
    click_key(&mut rt, "export-pdf");
    assert!(!rt.state.open);
    assert!(!rt.state.sub_open);
    assert_eq!(rt.state.picked, ["pdf", "pdf"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Outside click on scrim while a submenu item is focused closes menu + submenu and restores `editor`.
    rt.update(|_, tx| tx.focus("actions-btn", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("export-pdf"));
    rt.pointer_down(580.0, 350.0);
    rt.pointer_up(580.0, 350.0);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert!(!rt.state.sub_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Escape inside the controlled submenu still returns focus to `export`; a second Escape closes
    // the menu and restores `editor`.
    rt.update(|_, tx| tx.focus("actions-btn", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("export-pdf"));
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.open);
    assert!(!rt.state.sub_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("export"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);
}

#[derive(Default)]
struct BarFocusApp {
    open: Option<String>,
    bar_return: Option<String>,
    edit_return: Option<String>,
    captured_on_open: Option<String>,
    capture_from_tx: bool,
    keyboard_focus_only: bool,
    non_blocking: bool,
    picked: Vec<String>,
    editor: TextEdit,
}

fn bar_focus_view(s: &BarFocusApp, cx: &mut Cx<BarFocusApp>) -> El {
    if s.keyboard_focus_only {
        cx.keyboard_focus_only();
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();

    let file = Menu::new("file").item(MenuItem::new("New").key("file-new").on_select(|s: &mut BarFocusApp| {
        s.picked.push("file-new".into());
        s.open = None;
    }));

    let mut edit = Menu::new("edit")
        .item(MenuItem::new("Copy").key("edit-copy").on_select(|s: &mut BarFocusApp| {
            s.picked.push("edit-copy".into());
            s.open = None;
        }))
        .item(MenuItem::new("Paste").key("edit-paste").on_select(|s: &mut BarFocusApp| {
            s.picked.push("edit-paste".into());
            s.open = None;
        }));
    if let Some(target) = &s.edit_return {
        edit = edit.focus_return(target.as_str());
    }

    let mut bar = Menubar::new("edit-bar")
        .open(s.open.as_deref())
        .non_blocking_dismiss(s.non_blocking)
        .on_open_change_tx(|s: &mut BarFocusApp, open: Option<&str>, tx| {
            if s.open.is_none() && open.is_some() {
                s.captured_on_open = tx.focused().map(str::to_owned);
                if s.capture_from_tx {
                    s.bar_return = s.captured_on_open.clone();
                }
            }
            s.open = open.map(str::to_owned);
        })
        .menu(MenubarMenu::new("File", file))
        .menu(MenubarMenu::new("Edit", edit));
    if let Some(target) = &s.bar_return {
        bar = bar.focus_return(target.as_str());
    }
    let bar_el = bar.build(&k, &mut layer);

    let body = col()
        .w_full()
        .h_full()
        .padding(12.0)
        .gap(12.0)
        .child(row().h(32.0).child(bar_el))
        .child(
            text_input(&s.editor, TextStyle::new(13.0, 400.0))
                .key("editor")
                .size(200.0, 28.0)
                .single_line()
                .on_edit(|s: &mut BarFocusApp| &mut s.editor),
        )
        .child(Button::new("Other").build(&k).key("other-btn"))
        .child(el().key("canvas").w_full().grow(1.0));
    root(body, layer)
}

fn make_bar_rt(state: BarFocusApp) -> Runtime<BarFocusApp> {
    let mut rt = Runtime::new(state, bar_focus_view, (640.0, 400.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    rt
}

#[test]
fn menubar_trigger_press_preserves_editor_focus_and_restores_on_item_escape_and_toggle() {
    for keyboard_focus_only in [false, true] {
        let mut rt = make_bar_rt(BarFocusApp {
            capture_from_tx: true,
            keyboard_focus_only,
            ..BarFocusApp::default()
        });

        rt.update(|_, tx| tx.focus("editor", true));
        settle(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Clicking the Edit trigger must preserve `editor` focus until `on_open_change_tx` runs.
        click_key(&mut rt, "edit-trigger");
        assert_eq!(
            rt.state.captured_on_open.as_deref(),
            Some("editor"),
            "menubar trigger press must preserve focus for on_open_change_tx (kfo={keyboard_focus_only})"
        );
        assert_eq!(rt.state.open.as_deref(), Some("edit"));
        assert_eq!(focused_key(&rt).as_deref(), Some("edit-copy"));

        // Selecting an item by pointer returns focus to `editor`.
        click_key(&mut rt, "edit-copy");
        assert_eq!(rt.state.open, None);
        assert_eq!(rt.state.picked, ["edit-copy"]);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Re-opening via trigger press and dismissing with Escape returns focus to `editor`.
        click_key(&mut rt, "edit-trigger");
        assert_eq!(rt.state.captured_on_open.as_deref(), Some("editor"));
        press_key(&mut rt, Key::Escape);
        assert_eq!(rt.state.open, None);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Re-clicking active trigger (blocking scrim toggle) returns focus to `editor`.
        click_key(&mut rt, "edit-trigger");
        click_key(&mut rt, "edit-trigger");
        assert_eq!(rt.state.open, None);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Outside click on blocking scrim returns focus to explicit `editor` target.
        click_key(&mut rt, "edit-trigger");
        rt.pointer_down(500.0, 320.0);
        rt.pointer_up(500.0, 320.0);
        settle(&mut rt);
        assert_eq!(rt.state.open, None);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);

        // Non-blocking toggle re-click returns focus to `editor` as well.
        rt.update(|s, _| s.non_blocking = true);
        settle(&mut rt);
        click_key(&mut rt, "edit-trigger");
        click_key(&mut rt, "edit-trigger");
        assert_eq!(rt.state.open, None);
        assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
        assert!(rt.state.editor.focused);
    }
}

#[test]
fn menubar_per_menu_focus_return_overrides_bar_and_blank_falls_back_to_trigger() {
    let mut rt = make_bar_rt(BarFocusApp {
        bar_return: Some("editor".into()),
        edit_return: Some("other-btn".into()),
        ..BarFocusApp::default()
    });

    // Per-menu `Menu::focus_return` wins over `Menubar::focus_return`.
    click_key(&mut rt, "edit-trigger");
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    assert!(focused_visible(&rt));

    // Menu without its own `focus_return` inherits `Menubar::focus_return`.
    click_key(&mut rt, "file-trigger");
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Blank values clear overrides and fall back to the active trigger anchor.
    rt.update(|s, _| {
        s.bar_return = Some("  ".into());
        s.edit_return = Some(String::new());
    });
    settle(&mut rt);

    rt.update(|_, tx| tx.focus("file-trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));

    press_key(&mut rt, Key::Enter);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));
}
