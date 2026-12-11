use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TouchPhase, col, el, row, text};

use super::*;
use crate::{Button, TextInput};

fn focused_info<S: 'static>(rt: &Runtime<S>) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.focused)
}

fn focused_path<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    focused_info(rt).map(|e| e.path)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    focused_info(rt).and_then(|e| e.key)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.presented(key)
        .unwrap_or_else(|| panic!("no presented element with key {key:?}"))
        .0
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn modal_dialog_empty_body_footer_and_header_presses_preserve_text_input_focus() {
    struct FormApp {
        open: bool,
        preserve: bool,
        header: bool,
        footer_fill: bool,
        first: TextEdit,
        second: TextEdit,
        blurs: usize,
        saves: usize,
        closes: usize,
    }

    fn view(s: &FormApp, _: &mut Cx<FormApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = col()
            .w_full()
            .padding(16.0)
            .gap(10.0)
            .child(text("Name").key("static-label"))
            .child(
                TextInput::new(&s.first)
                    .label("Name")
                    .on_edit(|s: &mut FormApp| &mut s.first)
                    .on_blur(|s: &mut FormApp, _| s.blurs += 1)
                    .build(&k)
                    .key("first"),
            )
            .child(
                TextInput::new(&s.second)
                    .label("Email")
                    .on_edit(|s: &mut FormApp| &mut s.second)
                    .build(&k)
                    .key("second"),
            )
            .child(el().key("empty-body").w_full().h(48.0));
        let footer = row()
            .gap(8.0)
            .items_center()
            .child(text("Draft").key("footer-label"))
            .child(
                Button::new("Save")
                    .on_press(|s: &mut FormApp| s.saves += 1)
                    .build(&k)
                    .key("save"),
            );
        let mut dlg = Dialog::new("profile", "Edit profile")
            .description("Update account details.")
            .open(s.open)
            .header(s.header)
            .width(420.0)
            .height(340.0)
            .click_outside(true)
            .on_close(|s: &mut FormApp| {
                s.closes += 1;
                s.open = false;
            })
            .child(body)
            .footer(footer);
        if s.footer_fill {
            dlg = dlg.footer_fill(k.c.layer_02);
        }
        if !s.preserve {
            dlg = dlg.preserve_focus_on_body_press(false);
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        FormApp {
            open: true,
            preserve: true,
            header: true,
            footer_fill: true,
            first: TextEdit::new("Ada"),
            second: TextEdit::new("ada@example.com"),
            blurs: 0,
            saves: 0,
            closes: 0,
        },
        view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Initial modal focus lands on the close button as before; surface shield stays hidden from a11y.
    assert_eq!(focused_key(&rt).as_deref(), Some("close"));
    assert!(!rt.accessibility_json().to_string().contains("surface-shield"));
    assert!(!rt.a11y_json().contains("surface-shield"));

    // Focus the first TextInput with the pointer.
    let (fx, fy) = rt.find("first").expect("first input");
    click(&mut rt, fx, fy);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.first.focused);
    assert!(focused_path(&rt).as_deref().is_some_and(|p| p.ends_with("/first/value/input")));
    let commits_before = rt.stats.commits;

    // Clicking empty body space keeps focus on the input without firing on_blur or committing.
    let (ex, ey) = rt.find("empty-body").expect("empty body");
    click(&mut rt, ex, ey);
    assert!(rt.state.first.focused, "empty body click must keep TextInput focused");
    assert_eq!(rt.state.blurs, 0);
    assert_eq!(rt.stats.commits, commits_before, "shield press uses live_only and skips commit");

    // Clicking a static label inside the body keeps focus on the input.
    let (lx, ly) = rt.find("static-label").expect("static label");
    click(&mut rt, lx, ly);
    assert!(rt.state.first.focused, "static label click must keep TextInput focused");
    assert_eq!(rt.state.blurs, 0);

    // Clicking empty space on the left of the footer band and static footer text keep focus.
    let [ftx, fty, _ftw, fth] = rect_of(&rt, "footer");
    click(&mut rt, ftx + 12.0, fty + fth * 0.5);
    assert!(rt.state.first.focused, "empty footer click must keep TextInput focused");
    let (flx, fly) = rt.find("footer-label").expect("footer label");
    click(&mut rt, flx, fly);
    assert!(rt.state.first.focused, "static footer label click must keep TextInput focused");
    assert_eq!(rt.state.blurs, 0);

    // Clicking static header area away from the close button keeps focus.
    let [hx, hy, _hw, hh] = rect_of(&rt, "header");
    click(&mut rt, hx + 24.0, hy + hh * 0.5);
    assert!(rt.state.first.focused, "static header click must keep TextInput focused");
    assert_eq!(rt.state.blurs, 0);

    // Touch tap on empty body space also preserves focus (keeps soft keyboard open).
    rt.touch(1, TouchPhase::Started, ex, ey, 0.0);
    rt.touch(1, TouchPhase::Ended, ex, ey, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.first.focused, "touch tap on empty body must keep TextInput focused");
    assert_eq!(rt.state.blurs, 0);

    // Typing still goes into the preserved TextInput.
    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.first.text, "Ada!");

    // Headerless modal dialog keeps focus on empty body click too.
    rt.update(|s, tx| {
        s.header = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let (ex, ey) = rt.find("empty-body").expect("headerless empty body");
    click(&mut rt, ex, ey);
    assert!(rt.state.first.focused, "headerless empty body click keeps focus");
    rt.update(|s, tx| {
        s.header = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    // Clicking a sibling TextInput still transfers focus and runs on_blur once.
    let (sx, sy) = rt.find("second").expect("second input");
    click(&mut rt, sx, sy);
    assert!(!rt.state.first.focused);
    assert!(rt.state.second.focused);
    assert_eq!(rt.state.blurs, 1);

    // Clicking a footer Button still transfers focus and invokes on_press.
    let (bx, by) = rt.find("save").expect("save button");
    click(&mut rt, bx, by);
    assert!(!rt.state.second.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("save"));
    assert_eq!(rt.state.saves, 1);

    // Opting out via preserve_focus_on_body_press(false) restores blur and modal rescue to close.
    rt.update(|s, tx| {
        s.preserve = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let (fx, fy) = rt.find("first").expect("first input");
    click(&mut rt, fx, fy);
    assert!(rt.state.first.focused);
    let (ex, ey) = rt.find("empty-body").expect("empty body");
    click(&mut rt, ex, ey);
    assert!(!rt.state.first.focused, "opt-out blurs focused input on empty body press");
    assert_eq!(focused_key(&rt).as_deref(), Some("close"), "modal rescues blurred focus to close");
    assert_eq!(rt.state.blurs, 2);

    // Clicking outside the modal still dismisses it.
    rt.update(|s, tx| {
        s.preserve = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    click(&mut rt, 8.0, 8.0);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
}

#[test]
fn shield_does_not_block_on_key_containers_web_focus_buttons_or_selectable_text() {
    struct InteractiveApp {
        field: TextEdit,
        row_clicks: usize,
        web_btn_clicks: usize,
        web_focus: bool,
    }

    fn view(s: &InteractiveApp, cx: &mut Cx<InteractiveApp>) -> El {
        if s.web_focus {
            cx.web_focus();
        }
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = col()
            .w_full()
            .padding(12.0)
            .gap(8.0)
            .child(
                TextInput::new(&s.field)
                    .label("Filter")
                    .on_edit(|s: &mut InteractiveApp| &mut s.field)
                    .build(&k)
                    .key("filter"),
            )
            .child(
                // Mimics Table/Tree: root owns focusable(true) + on_key, row itself is not focusable.
                col()
                    .key("grid")
                    .w_full()
                    .focusable(true)
                    .on_key(|_: &mut InteractiveApp, _: &KeyEvent, _: &mut Tx| false)
                    .child(
                        row()
                            .key("grid-row")
                            .role("row")
                            .w_full()
                            .h(28.0)
                            .on_press(|s: &mut InteractiveApp| s.row_clicks += 1)
                            .child(text("Row 1")),
                    ),
            )
            .child(
                // Button without explicit focusable(true): takes press focus under Cx::web_focus().
                el().key("web-btn")
                    .role("button")
                    .label("Apply")
                    .size(90.0, 28.0)
                    .on_press(|s: &mut InteractiveApp| s.web_btn_clicks += 1),
            )
            .child(text("Copyable note").key("copyable").selectable(true));

        Dialog::new("picker", "Pick item")
            .open(true)
            .width(380.0)
            .fit()
            .on_close(|_: &mut InteractiveApp| {})
            .child(body)
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        InteractiveApp {
            field: TextEdit::new("abc"),
            row_clicks: 0,
            web_btn_clicks: 0,
            web_focus: true,
        },
        view,
        (600.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let focus_filter = |rt: &mut Runtime<InteractiveApp>| {
        let (x, y) = rt.find("filter").expect("filter");
        click(rt, x, y);
        assert!(rt.state.field.focused);
    };

    // Clicking an unfocusable row inside an on_key container still focuses the container.
    focus_filter(&mut rt);
    let (rx, ry) = rt.find("grid-row").expect("grid-row");
    click(&mut rt, rx, ry);
    assert_eq!(rt.state.row_clicks, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("grid"), "on_key ancestor takes focus normally");

    // Under Cx::web_focus(), a role("button") without explicit focusable(true) still focuses.
    focus_filter(&mut rt);
    let (wx, wy) = rt.find("web-btn").expect("web-btn");
    click(&mut rt, wx, wy);
    assert_eq!(rt.state.web_btn_clicks, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("web-btn"), "web_focus button takes focus normally");

    // Tab never lands on the surface shield.
    for _ in 0..8 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_ne!(focused_key(&rt).as_deref(), Some("surface-shield"));
    }

    // Dragging selectable text blurs the TextInput so keyboard copy targets the text selection.
    rt.update(|s, tx| {
        s.web_focus = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    focus_filter(&mut rt);
    let [cx, cy, cw, ch] = rect_of(&rt, "copyable");
    rt.pointer_move(cx + 2.0, cy + ch * 0.5);
    rt.pointer_down(cx + 2.0, cy + ch * 0.5);
    rt.pointer_move(cx + cw - 2.0, cy + ch * 0.5);
    rt.pointer_up(cx + cw - 2.0, cy + ch * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.field.focused, "dragging selectable text blurs TextInput");
    assert!(rt.selected_text().is_some_and(|t| !t.is_empty()), "selectable text stays selectable");
}

#[test]
fn movable_header_resizable_grip_disabled_close_and_non_modal_respect_preserve_focus() {
    struct FloatForm {
        open: bool,
        modal: bool,
        preserve: bool,
        close_disabled: bool,
        at: [f32; 2],
        size: [f32; 2],
        field: TextEdit,
        bg_clicks: usize,
        outside_clicks: usize,
    }

    fn view(s: &FloatForm, _: &mut Cx<FloatForm>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("float", "Inspector")
            .open(s.open)
            .modal(s.modal)
            .close_disabled(s.close_disabled)
            .preserve_focus_on_body_press(s.preserve)
            .movable(s.at, |s: &mut FloatForm, at| s.at = at)
            .resizable(s.size, |s: &mut FloatForm, next| {
                s.size = [next[0].clamp(240.0, 600.0), next[1].clamp(180.0, 500.0)];
                s.size
            })
            .on_close(|s: &mut FloatForm| s.open = false)
            .child(
                col()
                    .w_full()
                    .padding(12.0)
                    .gap(8.0)
                    .child(
                        TextInput::new(&s.field)
                            .label("Title")
                            .on_edit(|s: &mut FloatForm| &mut s.field)
                            .build(&k)
                            .key("title"),
                    )
                    .child(el().key("blank").w_full().h(60.0)),
            )
            .build(&k, &mut layer);

        let bg = col()
            .w_full()
            .h_full()
            .child(
                el().key("bg-outside")
                    .role("button")
                    .label("Outside")
                    .absolute(8.0, 8.0)
                    .size(72.0, 28.0)
                    .focusable(true)
                    .on_press(|s: &mut FloatForm| s.outside_clicks += 1),
            )
            .child(
                el().key("bg-under")
                    .role("button")
                    .label("Under")
                    .absolute(200.0, 150.0)
                    .size(320.0, 220.0)
                    .on_press(|s: &mut FloatForm| s.bg_clicks += 1),
            );
        crate::root(bg, layer)
    }

    // Modal movable + resizable dialog: header drag, resize drag, and disabled close keep focus.
    let mut rt = Runtime::new(
        FloatForm {
            open: true,
            modal: true,
            preserve: true,
            close_disabled: true,
            at: [0.0, 0.0],
            size: [320.0, 240.0],
            field: TextEdit::new("Layer 1"),
            bg_clicks: 0,
            outside_clicks: 0,
        },
        view,
        (720.0, 520.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let (tx, ty) = rt.find("title").expect("title input");
    click(&mut rt, tx, ty);
    assert!(rt.state.field.focused);

    // Drag movable header.
    let [hx, hy, _hw, hh] = rect_of(&rt, "header");
    rt.pointer_down(hx + 24.0, hy + hh * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hx + 54.0, hy + hh * 0.5 + 10.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(hx + 54.0, hy + hh * 0.5 + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.at, [30.0, 10.0]);
    assert!(rt.state.field.focused, "dragging movable header preserves input focus");

    // Drag resize corner handle.
    let (gx, gy) = rt.find("resize").expect("resize handle");
    rt.pointer_down(gx, gy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(gx + 20.0, gy + 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(gx + 20.0, gy + 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.size, [340.0, 260.0]);
    assert!(rt.state.field.focused, "dragging resize handle preserves input focus");

    // Clicking disabled close button on movable dialog keeps focus and stays open.
    let (cx, cy) = rt.find("close").expect("disabled close");
    click(&mut rt, cx, cy);
    assert!(rt.state.open);
    assert!(rt.state.field.focused, "disabled close button preserves input focus");

    // Non-modal dialog: blank click preserves focus and stops click-through; outside click blurs.
    rt.update(|s, tx| {
        s.modal = false;
        s.close_disabled = false;
        s.at = [0.0, 0.0];
        s.size = [320.0, 240.0];
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let (tx, ty) = rt.find("title").expect("title input");
    click(&mut rt, tx, ty);
    assert!(rt.state.field.focused);

    let (bx, by) = rt.find("blank").expect("blank body");
    click(&mut rt, bx, by);
    assert!(rt.state.field.focused, "non-modal blank click preserves focus by default");
    assert_eq!(rt.state.bg_clicks, 0, "non-modal shield blocks clicks to buttons beneath");

    // Clicking outside a non-modal dialog activates the outside button and blurs the input.
    let (ox, oy) = rt.find("bg-outside").expect("outside button");
    click(&mut rt, ox, oy);
    assert_eq!(rt.state.outside_clicks, 1);
    assert!(!rt.state.field.focused);

    // Non-modal opt-out restores blur when clicking the movable header.
    rt.update(|s, tx| {
        s.preserve = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let (tx, ty) = rt.find("title").expect("title input");
    click(&mut rt, tx, ty);
    assert!(rt.state.field.focused);
    let [hx, hy, _hw, hh] = rect_of(&rt, "header");
    click(&mut rt, hx + 24.0, hy + hh * 0.5);
    assert!(!rt.state.field.focused, "opt-out blurs focused input on movable header click");

    // Enabled close button still closes the movable dialog when preserve_focus is re-enabled.
    rt.update(|s, tx| {
        s.preserve = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let (cx, cy) = rt.find("close").expect("close button");
    click(&mut rt, cx, cy);
    assert!(!rt.state.open);
}

#[test]
fn on_close_tx_runs_with_tx_for_escape_close_button_and_backdrop_press() {
    struct NotClone(&'static str);
    struct TxApp {
        open: bool,
        modal: bool,
        click_outside: bool,
        close_disabled: bool,
        closes: usize,
        bg_clicks: usize,
    }

    fn view(s: &TxApp, _: &mut Cx<TxApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let target = NotClone("after");
        // Register `on_close_tx` before `modal`, `click_outside`, and `close_disabled` to verify
        // call-order independence alongside non-Clone closure captures.
        Dialog::new("tx-dlg", "Inspect")
            .open(s.open)
            .width(280.0)
            .fit()
            .on_close_tx(move |s: &mut TxApp, tx: &mut Tx| {
                s.open = false;
                s.closes += 1;
                tx.focus(target.0, true);
                tx.announce("Dialog closed", rune::LiveRegion::Polite);
            })
            .modal(s.modal)
            .click_outside(s.click_outside)
            .close_disabled(s.close_disabled)
            .child(col().padding(12.0).child(Button::new("Inside").build(&k).key("inside")))
            .build(&k, &mut layer);
        let body = col()
            .w_full()
            .h_full()
            .padding(20.0)
            .gap(12.0)
            .child(
                Button::new("Open")
                    .on_press(|s: &mut TxApp| s.bg_clicks += 1)
                    .build(&k)
                    .key("opener"),
            )
            .child(Button::new("After").build(&k).key("after"));
        crate::root(body, layer)
    }

    let mut rt = Runtime::new(
        TxApp {
            open: false,
            modal: true,
            click_outside: true,
            close_disabled: false,
            closes: 0,
            bg_clicks: 0,
        },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let reopen = |rt: &mut Runtime<TxApp>| {
        rt.update(|s, tx| {
            s.open = false;
            tx.focus("opener", true);
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(rt).as_deref(), Some("opener"));
        rt.update(|s, _| s.open = true);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    };

    // 1. Escape closes modal dialog, focuses "after" in the same commit, and emits announcement.
    reopen(&mut rt);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"), "Escape on_close_tx focuses target");
    assert!(
        rt.accessibility_json().to_string().contains("Dialog closed"),
        "Escape on_close_tx announcement reaches accessibility tree"
    );

    // 2. Header close button invokes on_close_tx with live Tx.
    reopen(&mut rt);
    let (cx, cy) = rt.find("close").expect("close button mounted");
    click(&mut rt, cx, cy);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 2);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"), "close button on_close_tx focuses target");

    // 3. Primary backdrop press invokes on_close_tx with live Tx.
    reopen(&mut rt);
    click(&mut rt, 580.0, 380.0);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 3);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"), "primary backdrop press focuses target");

    // 4. Secondary backdrop press invokes on_close_tx with live Tx.
    reopen(&mut rt);
    rt.secondary_down(580.0, 380.0);
    rt.secondary_up(580.0, 380.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 4);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"), "secondary backdrop press focuses target");

    // 5. click_outside(false) blocks backdrop press while Escape still fires on_close_tx.
    rt.update(|s, _| s.click_outside = false);
    reopen(&mut rt);
    click(&mut rt, 580.0, 380.0);
    assert!(rt.state.open && rt.state.closes == 4);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open && rt.state.closes == 5);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // 6. close_disabled(true) blocks close button, Escape, and backdrop press.
    rt.update(|s, _| {
        s.click_outside = true;
        s.close_disabled = true;
    });
    reopen(&mut rt);
    let (cx, cy) = rt.find("close").expect("disabled close button stays mounted");
    click(&mut rt, cx, cy);
    click(&mut rt, 580.0, 380.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open && rt.state.closes == 5);

    // 7. Non-modal dialog: outside press leaves it open, Escape and close button invoke on_close_tx.
    rt.update(|s, _| {
        s.close_disabled = false;
        s.modal = false;
    });
    reopen(&mut rt);
    let (ox, oy) = rt.find("opener").expect("background button interactive behind non-modal");
    click(&mut rt, ox, oy);
    assert!(rt.state.open && rt.state.closes == 5 && rt.state.bg_clicks == 1);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open && rt.state.closes == 6);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"), "non-modal Escape focuses target");

    reopen(&mut rt);
    let (cx, cy) = rt.find("close").expect("non-modal close button mounted");
    click(&mut rt, cx, cy);
    assert!(!rt.state.open && rt.state.closes == 7);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"), "non-modal close button focuses target");
}
