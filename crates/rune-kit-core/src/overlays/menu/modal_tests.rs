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

    // 2. Switching to `modal(false)` lets pointer hover reach underlying siblings immediately.
    rt.update(|s, _| {
        s.modal = Some(false);
        s.inert_sibling = true;
    });
    settle(&mut rt);
    assert!(rt.state.sibling_hovered, "modal(false) unblocks stationary pointer hover immediately");
    assert_eq!(rt.state.sibling_hover_events, [true]);
    rt.pointer_move(580.0, 360.0);
    settle(&mut rt);
    rt.pointer_move(sx, sy);
    settle(&mut rt);
    assert!(rt.state.sibling_hovered, "modal(false) must let hover reach underlying sibling");
    assert_eq!(rt.state.sibling_hover_events, [true, false, true]);

    rt.pointer_move(580.0, 360.0);
    settle(&mut rt);
    assert!(!rt.state.sibling_hovered);
    assert_eq!(rt.state.sibling_hover_events, [true, false, true, false]);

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

#[test]
fn non_modal_escape_restores_explicit_focus_return_while_focus_stayed_on_trigger() {
    let mut rt = make_rt(NonModalApp {
        open: false,
        modal: Some(false),
        return_to: Some("editor".into()),
        ..Default::default()
    });

    // Open by clicking the trigger: non-modal menu leaves focus on the trigger (not inside menu).
    click_key(&mut rt, "actions-btn");
    assert!(rt.state.open, "trigger click must open non-modal menu");
    assert_eq!(focused_key(&rt).as_deref(), Some("actions-btn"));

    // Pressing Escape WITHOUT focusing any menu item first still restores explicit `focus_return`.
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open && rt.state.closes == 1);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("editor"),
        "Escape must restore explicit focus_return even when focus remained on trigger",
    );
    assert!(rt.state.editor.focused);

    // An explicit `tx.focus(...)` inside `on_close_tx` takes precedence over `focus_return`.
    struct OverrideApp {
        open: bool,
        editor: TextEdit,
    }
    fn override_view(s: &OverrideApp, _: &mut Cx<OverrideApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Button::new("Open")
            .on_press(|s: &mut OverrideApp| s.open = !s.open)
            .build(&k)
            .key("open-btn");
        let menu = Menu::new("ov")
            .trigger(trigger)
            .open(s.open)
            .modal(false)
            .focus_return("editor")
            .on_close_tx(|s: &mut OverrideApp, tx| {
                s.open = false;
                tx.focus("other-btn", true);
            })
            .item(MenuItem::new("One").key("one"))
            .build(&k, &mut layer);
        let other = Button::new("Other").build(&k).key("other-btn");
        let editor = text_input(&s.editor, TextStyle::new(13.0, 400.0))
            .key("editor")
            .size(180.0, 28.0)
            .single_line()
            .on_edit(|s: &mut OverrideApp| &mut s.editor);
        root(col().padding(16.0).gap(12.0).child(row().gap(16.0).child(menu).child(other)).child(editor), layer)
    }
    let mut ov = Runtime::new(
        OverrideApp { open: false, editor: TextEdit::default() },
        override_view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    ov.set_full_keyboard_access(true);
    settle(&mut ov);
    click_key(&mut ov, "open-btn");
    assert!(ov.state.open);
    press_key(&mut ov, Key::Escape);
    assert!(!ov.state.open);
    assert_eq!(focused_key(&ov).as_deref(), Some("other-btn"));
}

#[test]
fn non_modal_context_menu_and_at_inside_modal_dialog_receive_input_in_both_mount_orders() {
    use rune::PointerPress;

    use crate::context_menu;

    struct CtxDlgApp {
        shared_layer: bool,
        split_build: bool,
        dialog_open: bool,
        point: Option<PointerPress>,
        dialog_closes: usize,
        menu_closes: usize,
        picked: Vec<String>,
        dlg_sibling_hovered: bool,
        dlg_sibling_clicks: usize,
        page_outside_hovered: bool,
    }

    fn view(s: &CtxDlgApp, _: &mut Cx<CtxDlgApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut menu_layer = Vec::new();
        let target = if s.shared_layer { &mut layer } else { &mut menu_layer };

        let area = el()
            .key("dlg-ctx-area")
            .size(140.0, 80.0)
            .hit()
            .on_secondary_press(|s: &mut CtxDlgApp, p, _| s.point = Some(p));

        let ctx_el = if s.split_build {
            let trig = context_menu("dlg-ctx", area, s.point).build_trigger(&k);
            context_menu("dlg-ctx", el(), s.point)
                .modal(false)
                .on_close(|s: &mut CtxDlgApp| {
                    s.point = None;
                    s.menu_closes += 1;
                })
                .item(MenuItem::new("Copy").key("dlg-ctx-copy").on_select(|s: &mut CtxDlgApp| {
                    s.picked.push("copy".into());
                    s.point = None;
                }))
                .build_overlay(&k, target);
            trig
        } else {
            context_menu("dlg-ctx", area, s.point)
                .modal(false)
                .on_close(|s: &mut CtxDlgApp| {
                    s.point = None;
                    s.menu_closes += 1;
                })
                .item(MenuItem::new("Copy").key("dlg-ctx-copy").on_select(|s: &mut CtxDlgApp| {
                    s.picked.push("copy".into());
                    s.point = None;
                }))
                .build(&k, target)
        };

        let dlg_sibling = Button::new("Sibling")
            .on_press(|s: &mut CtxDlgApp| s.dlg_sibling_clicks += 1)
            .build(&k)
            .key("dlg-ctx-sibling")
            .on_hover_change(|s: &mut CtxDlgApp, inside, _| s.dlg_sibling_hovered = inside);

        Dialog::new("dlg", "Canvas")
            .open(s.dialog_open)
            .width(420.0)
            .height(300.0)
            .click_outside(true)
            .on_close(|s: &mut CtxDlgApp| {
                s.dialog_open = false;
                s.dialog_closes += 1;
            })
            .child(
                col()
                    .w_full()
                    .h_full()
                    .padding(16.0)
                    .child(row().gap(100.0).child(ctx_el).child(dlg_sibling)),
            )
            .build(&k, &mut layer);

        if !s.shared_layer {
            layer.extend(menu_layer);
        }

        let page_outside = Button::new("Outside")
            .build(&k)
            .key("page-outside")
            .on_hover_change(|s: &mut CtxDlgApp, inside, _| s.page_outside_hovered = inside);
        root(el().w_full().h_full().child(el().absolute(16.0, 16.0).child(page_outside)), layer)
    }

    for shared_layer in [false, true] {
        for split_build in [false, true] {
            let mut rt = Runtime::new(
                CtxDlgApp {
                    shared_layer,
                    split_build,
                    dialog_open: true,
                    point: None,
                    dialog_closes: 0,
                    menu_closes: 0,
                    picked: Vec::new(),
                    dlg_sibling_hovered: false,
                    dlg_sibling_clicks: 0,
                    page_outside_hovered: false,
                },
                view,
                (800.0, 600.0),
                Env::new(true, 1.0),
            );
            rt.set_full_keyboard_access(true);
            settle(&mut rt);

            // Right-click inside the dialog opens the non-modal context menu.
            let area = el_rect(&rt, "dlg-ctx-area");
            let (ax, ay) = (area[0] + 10.0, area[1] + 10.0);
            rt.secondary_down(ax, ay);
            rt.secondary_up(ax, ay);
            settle(&mut rt);
            assert!(rt.state.point.is_some(), "shared={shared_layer} split={split_build}: context menu opened");

            // Hover passes through to sibling inside dialog, while outside-dialog control stays blocked.
            let (sx, sy) = rt.find("dlg-ctx-sibling").unwrap();
            rt.pointer_move(sx, sy);
            settle(&mut rt);
            assert!(rt.state.dlg_sibling_hovered, "shared={shared_layer} split={split_build}: dialog sibling hovers");

            let (ox, oy) = rt.find("page-outside").unwrap();
            rt.pointer_move(ox, oy);
            settle(&mut rt);
            assert!(!rt.state.page_outside_hovered, "shared={shared_layer} split={split_build}: page control blocked");

            // Clicking the menu item inside the dialog fires `on_select` without closing the dialog.
            click_key(&mut rt, "dlg-ctx-copy");
            assert!(rt.state.point.is_none() && rt.state.dialog_open);
            assert_eq!(rt.state.picked, ["copy"], "shared={shared_layer} split={split_build}");

            // Re-open: clicking sibling inside dialog dismisses only the context menu (consumes click).
            rt.secondary_down(ax, ay);
            rt.secondary_up(ax, ay);
            settle(&mut rt);
            assert!(rt.state.point.is_some());
            click_at(&mut rt, sx, sy);
            assert!(
                rt.state.point.is_none() && rt.state.dialog_open && rt.state.menu_closes == 1 && rt.state.dlg_sibling_clicks == 0,
                "shared={shared_layer} split={split_build}: sibling click dismisses menu only",
            );

            // Re-open: Escape closes context menu first, second Escape closes dialog.
            rt.secondary_down(ax, ay);
            rt.secondary_up(ax, ay);
            settle(&mut rt);
            assert!(rt.state.point.is_some());
            press_key(&mut rt, Key::Escape);
            assert!(rt.state.point.is_none() && rt.state.dialog_open && rt.state.menu_closes == 2);
            press_key(&mut rt, Key::Escape);
            assert!(!rt.state.dialog_open && rt.state.dialog_closes == 1);
        }
    }
}

#[test]
fn non_modal_modal_secondary_repost_retargets_outside_right_click_same_and_cross_frame() {
    use rune::PointerPress;

    use crate::context_menu;

    #[derive(Clone, Copy, Debug)]
    enum Mode {
        DefaultNone,
        RepostFalse,
        RepostTrueAfterClose,
        RepostTrueBeforeClose,
        RefuseClose,
        InertB,
    }

    struct RepostApp {
        mode: Mode,
        point: Option<PointerPress>,
        on: Option<&'static str>,
        closes: usize,
        b_hits: usize,
    }

    fn row_target(key: &'static str, y: f32, inert: bool) -> El {
        let e = el().key(key).absolute(0.0, y).size(400.0, 40.0).on_secondary_press(
            move |s: &mut RepostApp, p, _| {
                s.point = Some(p);
                s.on = Some(key);
                if key == "b" {
                    s.b_hits += 1;
                }
            },
        );
        if inert { e.inert() } else { e }
    }

    fn view(s: &RepostApp, _: &mut Cx<RepostApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = el()
            .w_full()
            .h_full()
            .child(row_target("a", 0.0, false))
            .child(row_target("b", 200.0, matches!(s.mode, Mode::InertB)));
        let base = context_menu("ctx", trigger, s.point)
            .modal(false)
            .item(MenuItem::new("Open").key("ctx-open"));
        let menu = match s.mode {
            Mode::DefaultNone => base.on_close(|s: &mut RepostApp| {
                s.point = None;
                s.closes += 1;
            }),
            Mode::RepostFalse => base
                .on_close(|s: &mut RepostApp| {
                    s.point = None;
                    s.closes += 1;
                })
                .modal_secondary_repost(false),
            Mode::RepostTrueAfterClose => base
                .on_close(|s: &mut RepostApp| {
                    s.point = None;
                    s.closes += 1;
                })
                .modal_secondary_repost(true),
            Mode::RepostTrueBeforeClose | Mode::InertB => base
                .modal_secondary_repost(true)
                .on_close(|s: &mut RepostApp| {
                    s.point = None;
                    s.closes += 1;
                }),
            Mode::RefuseClose => base
                .modal_secondary_repost(true)
                .on_close(|s: &mut RepostApp| {
                    s.closes += 1;
                }),
        };
        let body = col().w_full().h_full().child(menu.build(&k, &mut layer));
        root(body, layer)
    }

    for (mode, expect_repost) in [
        (Mode::DefaultNone, false),
        (Mode::RepostFalse, false),
        (Mode::RepostTrueAfterClose, true),
        (Mode::RepostTrueBeforeClose, true),
    ] {
        for cross_frame in [false, true] {
            let mut rt = Runtime::new(
                RepostApp { mode, point: None, on: None, closes: 0, b_hits: 0 },
                view,
                (400.0, 300.0),
                Env::new(true, 1.0),
            );
            settle(&mut rt);

            // Open on row A.
            rt.secondary_down(20.0, 20.0);
            rt.secondary_up(20.0, 20.0);
            settle(&mut rt);
            assert!(rt.state.point.is_some() && rt.state.on == Some("a"));

            // Right-click row B while the non-modal context menu is open.
            rt.secondary_down(20.0, 220.0);
            if cross_frame {
                rt.frame(1.0 / 60.0);
                if expect_repost {
                    assert!(rt.state.point.is_none() && rt.state.b_hits == 0, "repost waits for release");
                }
            }
            rt.secondary_up(20.0, 220.0);
            settle(&mut rt);
            assert_eq!(rt.state.closes, 1, "dismissed ({mode:?}, cross={cross_frame})");
            assert_eq!(rt.state.point.is_some(), expect_repost, "retargeted ({mode:?}, cross={cross_frame})");
            assert_eq!(rt.state.b_hits, usize::from(expect_repost), "b_hits ({mode:?}, cross={cross_frame})");
            assert_eq!(rt.state.on, Some(if expect_repost { "b" } else { "a" }));

            // Dragging off row B before release drops the repost.
            if expect_repost {
                rt.secondary_down(20.0, 20.0);
                if cross_frame {
                    rt.frame(1.0 / 60.0);
                }
                rt.secondary_up(20.0, 120.0);
                settle(&mut rt);
                assert!(rt.state.point.is_none(), "drag-off must drop repost");
                assert_eq!(rt.state.closes, 2);
            }
        }
    }

    // Guards: refused close and inert target drop the repost.
    for mode in [Mode::RefuseClose, Mode::InertB] {
        let mut rt = Runtime::new(
            RepostApp {
                mode,
                point: Some(PointerPress { x: 20.0, y: 20.0 }),
                on: Some("a"),
                closes: 0,
                b_hits: 0,
            },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        rt.secondary_down(20.0, 220.0);
        rt.secondary_up(20.0, 220.0);
        settle(&mut rt);
        assert_eq!(rt.state.closes, 1, "guard ({mode:?})");
        assert_eq!(rt.state.b_hits, 0, "guard must drop repost ({mode:?})");
    }
}