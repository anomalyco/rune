//! Headless tests for `Menu::modal(bool)`: default modal behavior vs opt-in non-modal dismiss
//! scrim with `hover_passes_below`, `anchored_backdrop`, surface shielding, `Escape` / focus
//! return, submenu dismissal, `modal_wheel_outside`, enclosing modal dialogs, and `El::inert`.

use rune::{
    Cx, El, Env, Key, KeyEvent, Mods, PointerButton, Runtime, TextEdit, TextStyle, col, el, row,
    text_input,
};

use crate::{Button, Dialog, Kit, Menu, MenuEntry, MenuItem, Placement, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn el_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    live_el(rt, key)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .target
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element `{key}`"));
    click_at(rt, x, y);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt);
}

#[derive(Default)]
struct NonModalApp {
    open: bool,
    /// `None` omits `.modal(...)` so the default (`true`) is exercised directly.
    modal: Option<bool>,
    /// When `true`, installs `.on_close(...)` before `.modal(...)` and `.modal_wheel_outside(...)`.
    close_first: bool,
    modal_wheel_outside: bool,
    sub_open: bool,
    inert_sibling: bool,
    sibling_hovered: bool,
    sibling_hover_events: Vec<bool>,
    sibling_clicks: usize,
    sibling_secondary: usize,
    sibling_middle: usize,
    inert_hovered: bool,
    bg_wheels: usize,
    closes: usize,
    picked: Vec<String>,
    return_to: Option<String>,
    editor: TextEdit,
}

fn non_modal_view(s: &NonModalApp, _: &mut Cx<NonModalApp>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let trigger_btn = Button::new("Actions")
        .on_press(|s: &mut NonModalApp| s.open = !s.open)
        .build(&k)
        .key("actions-btn");
    let sub = vec![
        MenuEntry::item(MenuItem::new("Export PDF").key("export-pdf").on_select(
            |s: &mut NonModalApp| {
                s.picked.push("pdf".into());
                s.open = false;
            },
        )),
        MenuEntry::item(MenuItem::new("Locked Sub").key("export-locked").disabled(true)),
    ];
    let mut menu = Menu::new("actions")
        .trigger(trigger_btn)
        .padding(8.0)
        .item(MenuItem::new("Copy").key("copy").on_select(|s: &mut NonModalApp| {
            s.picked.push("copy".into());
            s.open = false;
        }))
        .separator_keyed("actions-sep")
        .item(MenuItem::new("Locked").key("locked").disabled(true))
        .item(
            MenuItem::new("Export")
                .key("export")
                .submenu(sub, s.sub_open)
                .on_submenu(|s: &mut NonModalApp, open| s.sub_open = open),
        )
        .open(s.open);
    if s.close_first {
        menu = menu.on_close(|s: &mut NonModalApp| {
            s.open = false;
            s.closes += 1;
        });
    }
    if let Some(modal) = s.modal {
        menu = menu.modal(modal);
    }
    if s.modal_wheel_outside {
        menu = menu.modal_wheel_outside(true);
    }
    if !s.close_first {
        menu = menu.on_close(|s: &mut NonModalApp| {
            s.open = false;
            s.closes += 1;
        });
    }
    if let Some(target) = &s.return_to {
        menu = menu.focus_return(target.as_str());
    }
    let trigger = menu.build(&k, &mut layer);

    let sibling = Button::new("Sibling")
        .on_press(|s: &mut NonModalApp| s.sibling_clicks += 1)
        .build(&k)
        .key("sibling-btn")
        .on_hover_change(|s: &mut NonModalApp, inside, _| {
            s.sibling_hovered = inside;
            s.sibling_hover_events.push(inside);
        })
        .on_secondary_press(|s: &mut NonModalApp, _, _| s.sibling_secondary += 1)
        .on_middle_press(|s: &mut NonModalApp| s.sibling_middle += 1);

    let mut inert_box = col().key("inert-wrap").child(
        Button::new("Inert")
            .build(&k)
            .key("inert-btn")
            .on_hover_change(|s: &mut NonModalApp, inside, _| s.inert_hovered = inside),
    );
    if s.inert_sibling {
        inert_box = inert_box.inert();
    }

    let bg = el().key("bg-wheel").absolute(0.0, 0.0).w_full().h_full().on_wheel(
        |s: &mut NonModalApp, _, _| {
            s.bg_wheels += 1;
            true
        },
    );

    let toolbar = row().gap(180.0).child(trigger).child(sibling).child(inert_box);
    let editor = text_input(&s.editor, TextStyle::new(13.0, 400.0))
        .key("editor")
        .size(200.0, 28.0)
        .single_line()
        .on_edit(|s: &mut NonModalApp| &mut s.editor);
    let body = el().w_full().h_full().child(bg).child(
        col()
            .w_full()
            .h_full()
            .padding(16.0)
            .gap(220.0)
            .child(toolbar)
            .child(editor),
    );
    root(body, layer)
}

fn make_rt(state: NonModalApp) -> Runtime<NonModalApp> {
    let mut rt = Runtime::new(state, non_modal_view, (640.0, 420.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    rt
}

#[test]
fn default_modal_blocks_hover_while_modal_false_reaches_siblings_and_respects_inert() {
    // 1. Default (omitting `.modal(...)`) stays modal and blocks hover on underlying siblings.
    let mut rt = make_rt(NonModalApp { open: true, modal: None, ..Default::default() });
    let (sx, sy) = rt.find("sibling-btn").unwrap();
    rt.pointer_move(sx, sy);
    settle(&mut rt);
    assert!(!rt.state.sibling_hovered, "default modal menu must block underlying hover");
    assert!(rt.state.sibling_hover_events.is_empty());

    // Explicit `modal(true)` matches default modal isolation.
    rt.update(|s, _| s.modal = Some(true));
    settle(&mut rt);
    rt.pointer_move(580.0, 360.0);
    settle(&mut rt);
    rt.pointer_move(sx, sy);
    settle(&mut rt);
    assert!(!rt.state.sibling_hovered, "explicit modal(true) must block underlying hover");

    // 2. Switching to `modal(false)` lets pointer hover reach underlying siblings.
    rt.update(|s, _| {
        s.modal = Some(false);
        s.inert_sibling = true;
    });
    settle(&mut rt);
    rt.pointer_move(580.0, 360.0);
    settle(&mut rt);
    rt.pointer_move(sx, sy);
    settle(&mut rt);
    assert!(rt.state.sibling_hovered, "modal(false) must let hover reach underlying sibling");
    assert_eq!(rt.state.sibling_hover_events, [true]);

    rt.pointer_move(580.0, 360.0);
    settle(&mut rt);
    assert!(!rt.state.sibling_hovered);
    assert_eq!(rt.state.sibling_hover_events, [true, false]);

    // 3. Underlying siblings inside an `El::inert` subtree remain unhoverable.
    let (ix, iy) = rt.find("inert-btn").unwrap();
    rt.pointer_move(ix, iy);
    settle(&mut rt);
    assert!(!rt.state.inert_hovered, "inert sibling must stay blocked even with modal(false)");

    rt.update(|s, _| s.inert_sibling = false);
    settle(&mut rt);
    rt.pointer_move(580.0, 360.0);
    settle(&mut rt);
    rt.pointer_move(ix, iy);
    settle(&mut rt);
    assert!(rt.state.inert_hovered, "removing inert restores hover through non-modal scrim");
}

#[test]
fn non_modal_outside_clicks_dismiss_and_consume_while_inside_surface_is_shielded() {
    let mut rt = make_rt(NonModalApp {
        open: true,
        modal: Some(false),
        sub_open: true,
        ..Default::default()
    });

    assert_eq!(el_rect(&rt, "actions-scrim"), [0.0, 0.0, 640.0, 420.0]);

    // Clicking separator, menu padding, disabled item, or submenu disabled item does NOT dismiss.
    click_key(&mut rt, "actions-sep");
    assert!(rt.state.open && rt.state.sub_open && rt.state.closes == 0);

    let (sep_x, sep_y) = rt.find("actions-sep").unwrap();
    rt.secondary_down(sep_x, sep_y);
    rt.secondary_up(sep_x, sep_y);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0, "secondary press on separator must not dismiss");

    rt.button_down(sep_x, sep_y, PointerButton::Middle);
    rt.button_up(sep_x, sep_y, PointerButton::Middle);
    settle(&mut rt);
    assert!(rt.state.open && rt.state.closes == 0, "middle press on separator must not dismiss");

    let menu_rect = el_rect(&rt, "actions-menu");
    click_at(&mut rt, menu_rect[0] + 4.0, menu_rect[1] + 2.0);
    assert!(rt.state.open && rt.state.closes == 0, "clicking menu padding must not dismiss");

    click_key(&mut rt, "locked");
    assert!(rt.state.open && rt.state.closes == 0, "clicking disabled item must not dismiss");

    click_key(&mut rt, "export-locked");
    assert!(
        rt.state.open && rt.state.sub_open && rt.state.closes == 0,
        "clicking disabled item in submenu must not dismiss",
    );

    // Primary click outside dismisses menu + controlled submenu and consumes the click.
    let (sx, sy) = rt.find("sibling-btn").unwrap();
    click_at(&mut rt, sx, sy);
    assert!(!rt.state.open, "outside primary click must dismiss non-modal menu");
    assert!(!rt.state.sub_open, "outside primary click must close controlled submenu");
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.sibling_clicks, 0, "non-modal scrim must consume outside click");

    // Once closed, clicking the sibling button activates it normally.
    click_at(&mut rt, sx, sy);
    assert_eq!(rt.state.sibling_clicks, 1);

    // Secondary click outside dismisses and consumes.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    rt.secondary_down(sx, sy);
    rt.secondary_up(sx, sy);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2 && rt.state.sibling_secondary == 0);

    // Middle click outside dismisses and consumes.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    rt.button_down(sx, sy, PointerButton::Middle);
    rt.button_up(sx, sy, PointerButton::Middle);
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 3 && rt.state.sibling_middle == 0);

    // Clicking an enabled menu item still selects it cleanly.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    click_key(&mut rt, "copy");
    assert!(!rt.state.open && rt.state.picked == ["copy"]);
}

#[test]
fn non_modal_escape_and_submenu_dismissal_restore_focus() {
    let mut rt = make_rt(NonModalApp {
        open: true,
        modal: Some(false),
        return_to: Some("editor".into()),
        ..Default::default()
    });

    // Escape from a focused item dismisses and restores explicit `focus_return` target.
    rt.update(|_, tx| tx.focus("copy", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("copy"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open && rt.state.closes == 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(rt.state.editor.focused);

    // Without explicit `focus_return`, Escape inside an open controlled submenu closes only the
    // submenu and returns focus to its trigger row; a second Escape closes the menu and restores
    // focus to `{key}-trigger` (`actions-btn`).
    rt.update(|s, _| {
        s.return_to = None;
        s.open = true;
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("export", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert!(rt.state.sub_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("export-pdf"));

    press_key(&mut rt, Key::Escape);
    assert!(rt.state.open && !rt.state.sub_open && rt.state.closes == 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("export"));

    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open && rt.state.closes == 2);
    assert_eq!(focused_key(&rt).as_deref(), Some("actions-btn"));

    // Escape from parent menu while a submenu is open closes both menu and submenu.
    rt.update(|s, _| {
        s.open = true;
        s.sub_open = true;
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("copy", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open && !rt.state.sub_open && rt.state.closes == 3);
    assert_eq!(focused_key(&rt).as_deref(), Some("actions-btn"));

    // Picking an item inside a submenu closes both and restores focus via inherited `focus_return`.
    rt.update(|s, _| {
        s.open = true;
        s.sub_open = true;
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("export-pdf", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.open && !rt.state.sub_open);
    assert_eq!(rt.state.picked, ["pdf"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("actions-btn"));
}

#[test]
fn non_modal_wheel_outside_forwards_in_any_builder_order() {
    for close_first in [false, true] {
        let mut rt = make_rt(NonModalApp {
            open: true,
            modal: Some(false),
            close_first,
            modal_wheel_outside: false,
            ..Default::default()
        });

        // Default `modal_wheel_outside(false)` swallows outside wheel.
        rt.wheel(580.0, 360.0, -40.0);
        settle(&mut rt);
        assert!(
            rt.state.open && rt.state.closes == 0 && rt.state.bg_wheels == 0,
            "close_first={close_first}: wheel_outside=false must swallow",
        );

        // `modal_wheel_outside(true)` dismisses on outside wheel and forwards beneath.
        rt.update(|s, _| s.modal_wheel_outside = true);
        settle(&mut rt);
        rt.wheel(580.0, 360.0, -40.0);
        settle(&mut rt);
        assert!(
            !rt.state.open && rt.state.closes == 1 && rt.state.bg_wheels == 1,
            "close_first={close_first}: wheel_outside=true must dismiss and forward",
        );
    }
}

#[test]
fn non_modal_menu_inside_modal_dialog_respects_enclosing_modal_in_both_mount_orders() {
    struct DlgApp {
        shared_layer: bool,
        dialog_open: bool,
        menu_open: bool,
        dialog_closes: usize,
        menu_closes: usize,
        dlg_sibling_hovered: bool,
        dlg_sibling_clicks: usize,
        page_outside_hovered: bool,
        page_outside_clicks: usize,
    }

    fn view(s: &DlgApp, _: &mut Cx<DlgApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut menu_layer = Vec::new();
        let target = if s.shared_layer { &mut layer } else { &mut menu_layer };

        let trigger = Button::new("Menu")
            .on_press(|s: &mut DlgApp| s.menu_open = !s.menu_open)
            .build(&k)
            .key("dlg-menu-btn");
        let menu = Menu::new("dlg-menu")
            .trigger(trigger)
            .placement(Placement::BottomStart)
            .open(s.menu_open)
            .modal(false)
            .on_close(|s: &mut DlgApp| {
                s.menu_open = false;
                s.menu_closes += 1;
            })
            .item(MenuItem::new("Rename").key("dlg-rename"))
            .build(&k, target);

        let dlg_sibling = Button::new("Sibling")
            .on_press(|s: &mut DlgApp| s.dlg_sibling_clicks += 1)
            .build(&k)
            .key("dlg-sibling")
            .on_hover_change(|s: &mut DlgApp, inside, _| s.dlg_sibling_hovered = inside);

        Dialog::new("dlg", "Settings")
            .open(s.dialog_open)
            .width(420.0)
            .height(300.0)
            .click_outside(true)
            .on_close(|s: &mut DlgApp| {
                s.dialog_open = false;
                s.dialog_closes += 1;
            })
            .child(
                col()
                    .w_full()
                    .h_full()
                    .padding(16.0)
                    .child(row().gap(180.0).child(menu).child(dlg_sibling)),
            )
            .build(&k, &mut layer);

        if !s.shared_layer {
            layer.extend(menu_layer);
        }

        let page_outside = Button::new("Outside")
            .on_press(|s: &mut DlgApp| s.page_outside_clicks += 1)
            .build(&k)
            .key("page-outside")
            .on_hover_change(|s: &mut DlgApp, inside, _| s.page_outside_hovered = inside);
        let page = el()
            .w_full()
            .h_full()
            .child(el().absolute(16.0, 16.0).child(page_outside));
        root(page, layer)
    }

    for shared_layer in [false, true] {
        let mut rt = Runtime::new(
            DlgApp {
                shared_layer,
                dialog_open: true,
                menu_open: true,
                dialog_closes: 0,
                menu_closes: 0,
                dlg_sibling_hovered: false,
                dlg_sibling_clicks: 0,
                page_outside_hovered: false,
                page_outside_clicks: 0,
            },
            view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.set_full_keyboard_access(true);
        settle(&mut rt);

        // Hover reaches siblings INSIDE the enclosing modal dialog, but NOT controls outside it.
        let (dx, dy) = rt.find("dlg-sibling").unwrap();
        rt.pointer_move(dx, dy);
        settle(&mut rt);
        assert!(rt.state.dlg_sibling_hovered, "shared={shared_layer}: sibling inside dialog must hover");

        let (ox, oy) = rt.find("page-outside").unwrap();
        rt.pointer_move(ox, oy);
        settle(&mut rt);
        assert!(!rt.state.page_outside_hovered, "shared={shared_layer}: control outside modal dialog must stay blocked");

        // Clicking sibling inside dialog closes ONLY the menu and consumes the click.
        click_at(&mut rt, dx, dy);
        assert!(!rt.state.menu_open && rt.state.dialog_open, "shared={shared_layer}: dialog stays open");
        assert_eq!(rt.state.menu_closes, 1);
        assert_eq!(rt.state.dlg_sibling_clicks, 0);

        // Clicking outside BOTH closes menu first; second click closes dialog.
        rt.update(|s, _| s.menu_open = true);
        settle(&mut rt);
        click_at(&mut rt, ox, oy);
        assert!(!rt.state.menu_open && rt.state.dialog_open, "shared={shared_layer}: first outside click closes menu only");
        assert_eq!(rt.state.menu_closes, 2);
        assert_eq!(rt.state.page_outside_clicks, 0);

        click_at(&mut rt, ox, oy);
        assert!(!rt.state.dialog_open && rt.state.dialog_closes == 1, "shared={shared_layer}: second outside click closes dialog");
        assert_eq!(rt.state.page_outside_clicks, 0);

        // Escape closes menu first and restores focus to its trigger; second Escape closes dialog.
        rt.update(|s, _| {
            s.dialog_open = true;
            s.menu_open = true;
        });
        settle(&mut rt);
        rt.update(|_, tx| tx.focus("dlg-rename", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Escape);
        assert!(!rt.state.menu_open && rt.state.dialog_open, "shared={shared_layer}: first Escape closes menu only");
        assert_eq!(focused_key(&rt).as_deref(), Some("dlg-menu-btn"));
        press_key(&mut rt, Key::Escape);
        assert!(!rt.state.dialog_open && rt.state.dialog_closes == 2, "shared={shared_layer}: second Escape closes dialog");
    }
}