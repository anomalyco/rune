use super::*;
use crate::el::{Cursor, row, text, text_input};
use crate::{Pick, ScrollSpec};

fn cursor_at<S: 'static>(rt: &mut Runtime<S>, key: &str) -> Cursor {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
    rt.pointer_move(x, y);
    rt.cursor()
}

#[test]
fn disabled_cursor_off_by_default_explicit_cursor_works_and_presses_pass_through() {
    #[derive(Default)]
    struct State {
        disabled_cursor: bool,
        canvas_presses: u32,
        btn_presses: u32,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if s.disabled_cursor {
            cx.disabled_cursor(Cursor::NotAllowed);
        }
        row()
            .key("canvas")
            .size(360.0, 120.0)
            .gap(10.0)
            .padding(10.0)
            .cursor(Cursor::Crosshair)
            .on_press(|s: &mut State| s.canvas_presses += 1)
            .child(el().key("undo").role("button").size(80.0, 32.0).disabled(true))
            .child(
                el().key("redo")
                    .role("button")
                    .size(80.0, 32.0)
                    .disabled(true)
                    .cursor(Cursor::NotAllowed),
            )
            .child(
                el().key("ok")
                    .role("button")
                    .size(80.0, 32.0)
                    .on_press(|s: &mut State| s.btn_presses += 1),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Off by default: disabled button without explicit cursor keeps canvas Crosshair,
    // while explicit .cursor(Cursor::NotAllowed) on a handler-less disabled button still works.
    assert_eq!(cursor_at(&mut rt, "undo"), Cursor::Crosshair);
    assert_eq!(cursor_at(&mut rt, "redo"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "ok"), Cursor::Crosshair);

    // Enable Cx::disabled_cursor(Cursor::NotAllowed).
    rt.update(|s, _| s.disabled_cursor = true);
    rt.frame(0.0);
    assert_eq!(cursor_at(&mut rt, "undo"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "redo"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "ok"), Cursor::Crosshair);

    // Disabled button is NOT a press target, NOT focusable, NOT hover-active, and NOT interactive-picked:
    // clicking it passes through to the canvas beneath it.
    let (ux, uy) = rt.find("undo").unwrap();
    rt.pointer_move(ux, uy);
    let picked = rt.element_at_with(ux, uy, Pick::default().interactive(true));
    assert_eq!(picked.as_ref().and_then(|p| p.key()), Some("canvas"));
    assert!(rt.pointer.hovered.as_deref().is_some_and(|p| p.ends_with("canvas")));
    rt.pointer_down(ux, uy);
    rt.pointer_up(ux, uy);
    rt.frame(0.0);
    assert_eq!(rt.state.canvas_presses, 1, "press on disabled button passes through to canvas");
    assert_eq!(rt.state.btn_presses, 0);
    assert_eq!(rt.focused_key(), None);

    // Turning Cx::disabled_cursor off on a later commit reverts undo to Crosshair.
    rt.update(|s, _| s.disabled_cursor = false);
    rt.frame(0.0);
    assert_eq!(cursor_at(&mut rt, "undo"), Cursor::Crosshair);
    assert_eq!(cursor_at(&mut rt, "redo"), Cursor::NotAllowed);
}

#[test]
fn disabled_cursor_covers_control_roles_handlers_inputs_ancestors_and_skips_containers() {
    const CONTROL_ROLES: [&str; 17] = [
        "button",
        "link",
        "tab",
        "checkbox",
        "switch",
        "radio",
        "combobox",
        "option",
        "menuitem",
        "menuitemcheckbox",
        "menuitemradio",
        "slider",
        "spinbutton",
        "textbox",
        "searchbox",
        "treeitem",
        "gridcell",
    ];
    const CONTAINER_ROLES: [&str; 6] = ["group", "list", "listbox", "radiogroup", "toolbar", "menu"];

    struct State {
        edit: crate::edit::TextEdit,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.disabled_cursor(Cursor::NotAllowed);
        let mut roles_row = col().gap(2.0);
        for r in CONTROL_ROLES {
            roles_row = roles_row.child(el().key(format!("role-{r}")).role(r).size(40.0, 12.0).disabled(true));
        }
        let mut containers_col = col().gap(2.0);
        for r in CONTAINER_ROLES {
            containers_col = containers_col.child(
                col()
                    .key(format!("cont-{r}"))
                    .role(r)
                    .disabled(true)
                    .size(40.0, 14.0),
            );
        }
        let handlers_col = col()
            .gap(2.0)
            .child(el().key("aria-btn").role("button").size(40.0, 14.0).aria_disabled(true))
            .child(
                col()
                    .key("dis-anc")
                    .role("radiogroup")
                    .disabled(true)
                    .size(60.0, 44.0)
                    .padding(4.0)
                    .gap(10.0)
                    .child(el().key("anc-radio-1").role("radio").size(40.0, 12.0))
                    .child(el().key("anc-radio-2").role("radio").size(40.0, 12.0)),
            )
            .child(el().key("on-press").size(40.0, 14.0).disabled(true).on_press(|_: &mut State| {}))
            .child(el().key("on-double").size(40.0, 14.0).disabled(true).on_double_press(|_: &mut State| {}))
            .child(el().key("on-drag").size(40.0, 14.0).disabled(true).on_drag(|_: &mut State, _, _| {}))
            .child(
                text_input(&s.edit, crate::tok::TextStyle::new(12.0, 400.0))
                    .key("field")
                    .size(60.0, 16.0)
                    .disabled(true)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
            .child(el().key("plain-dis").size(40.0, 14.0).disabled(true));

        row()
            .key("canvas")
            .size(300.0, 320.0)
            .gap(10.0)
            .cursor(Cursor::Crosshair)
            .on_press(|_: &mut State| {})
            .child(roles_row)
            .child(containers_col)
            .child(handlers_col)
    }

    let mut rt = Runtime::new(
        State { edit: crate::edit::TextEdit::new("abc") },
        view,
        (300.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for r in CONTROL_ROLES {
        assert_eq!(cursor_at(&mut rt, &format!("role-{r}")), Cursor::NotAllowed, "control role {r}");
    }
    for r in CONTAINER_ROLES {
        assert_eq!(
            cursor_at(&mut rt, &format!("cont-{r}")),
            Cursor::Crosshair,
            "disabled container role {r} keeps enclosing cursor",
        );
    }
    assert_eq!(cursor_at(&mut rt, "aria-btn"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "anc-radio-1"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "anc-radio-2"), Cursor::NotAllowed);

    // Gap between the two radios inside the disabled radiogroup keeps the canvas's Crosshair.
    let (x1, y1) = rt.find("anc-radio-1").unwrap();
    let (_, y2) = rt.find("anc-radio-2").unwrap();
    rt.pointer_move(x1, (y1 + y2) * 0.5);
    assert_eq!(rt.cursor(), Cursor::Crosshair, "gap inside disabled radiogroup keeps canvas cursor");

    assert_eq!(cursor_at(&mut rt, "on-press"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "on-double"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "on-drag"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "field"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "plain-dis"), Cursor::Crosshair, "plain disabled box is not a control");
}

#[test]
fn disabled_cursor_precedence_opt_out_and_press_cursor_interaction() {
    struct State {
        field_custom: crate::edit::TextEdit,
        field_opt_out: crate::edit::TextEdit,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.press_cursor(Cursor::Pointer);
        cx.disabled_cursor(Cursor::NotAllowed);
        let st = crate::tok::TextStyle::new(14.0, 400.0);
        col()
            .size(320.0, 320.0)
            .gap(4.0)
            .child(
                row()
                    .key("press-row")
                    .size(300.0, 40.0)
                    .gap(6.0)
                    .on_press(|_: &mut State| {})
                    .child(el().key("row-dis-cb").role("checkbox").size(30.0, 30.0).disabled(true))
                    .child(
                        el().key("row-opt-out")
                            .role("checkbox")
                            .size(30.0, 30.0)
                            .disabled(true)
                            .no_disabled_cursor(),
                    )
                    .child(
                        el().key("row-opt-out-hit")
                            .role("button")
                            .size(30.0, 30.0)
                            .disabled(true)
                            .hit()
                            .no_disabled_cursor(),
                    )
                    .child(
                        el().key("row-opt-out-aria")
                            .role("button")
                            .size(30.0, 30.0)
                            .focusable(true)
                            .aria_disabled(true)
                            .no_disabled_cursor(),
                    )
                    .child(
                        el().key("row-custom")
                            .role("button")
                            .size(30.0, 30.0)
                            .disabled(true)
                            .cursor(Cursor::Help),
                    )
                    .child(
                        el().key("row-opt-out-custom")
                            .role("button")
                            .size(30.0, 30.0)
                            .disabled(true)
                            .no_disabled_cursor()
                            .cursor(Cursor::Help),
                    ),
            )
            // Standalone disabled button with its own on_press + no_disabled_cursor must NOT show Pointer.
            .child(
                el().key("standalone-opt-out")
                    .role("button")
                    .size(120.0, 30.0)
                    .disabled(true)
                    .no_disabled_cursor()
                    .on_press(|_: &mut State| {}),
            )
            // Disabled textbox wrapper with intermediate layout row and explicit .cursor(Help) on wrapper.
            .child(
                row()
                    .key("canvas-wrap")
                    .size(300.0, 40.0)
                    .cursor(Cursor::Crosshair)
                    .on_press(|_: &mut State| {})
                    .child(
                        row()
                            .key("custom-textbox")
                            .role("textbox")
                            .size(140.0, 32.0)
                            .cursor(Cursor::Help)
                            .child(
                                row().size(120.0, 28.0).child(
                                    text_input(&s.field_custom, st)
                                        .key("custom-inner")
                                        .size(100.0, 24.0)
                                        .disabled(true)
                                        .on_edit(|s: &mut State| &mut s.field_custom),
                                ),
                            ),
                    )
                    .child(
                        row()
                            .key("opt-out-textbox")
                            .role("textbox")
                            .size(140.0, 32.0)
                            .no_disabled_cursor()
                            .child(
                                row().size(120.0, 28.0).child(
                                    text_input(&s.field_opt_out, st)
                                        .key("opt-out-inner")
                                        .size(100.0, 24.0)
                                        .disabled(true)
                                        .on_edit(|s: &mut State| &mut s.field_opt_out),
                                ),
                            ),
                    ),
            )
            .child(el().key("enabled-btn").role("button").size(100.0, 30.0).on_press(|_: &mut State| {}))
    }

    let mut rt = Runtime::new(
        State {
            field_custom: crate::edit::TextEdit::new("a"),
            field_opt_out: crate::edit::TextEdit::new("b"),
        },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(cursor_at(&mut rt, "row-dis-cb"), Cursor::NotAllowed);
    assert_eq!(cursor_at(&mut rt, "row-opt-out"), Cursor::Pointer, "no_disabled_cursor lets row press_cursor through");
    assert_eq!(cursor_at(&mut rt, "row-opt-out-hit"), Cursor::Pointer, "hit+no_disabled_cursor lets row press_cursor through");
    assert_eq!(cursor_at(&mut rt, "row-opt-out-aria"), Cursor::Pointer, "aria_disabled+focusable+no_disabled_cursor lets row press_cursor through");
    assert_eq!(cursor_at(&mut rt, "row-custom"), Cursor::Help, "explicit cursor wins over disabled_cursor");
    assert_eq!(cursor_at(&mut rt, "row-opt-out-custom"), Cursor::Help, "explicit cursor still wins with no_disabled_cursor");
    assert_eq!(cursor_at(&mut rt, "standalone-opt-out"), Cursor::Default, "disabled button's own on_press never shows press_cursor");
    assert_eq!(cursor_at(&mut rt, "custom-inner"), Cursor::Help, "explicit cursor on disabled textbox wrapper wins over inner disabled text_input");
    assert_eq!(cursor_at(&mut rt, "opt-out-inner"), Cursor::Crosshair, "no_disabled_cursor on textbox wrapper lets canvas cursor through");
    assert_eq!(cursor_at(&mut rt, "enabled-btn"), Cursor::Pointer);
}

#[test]
fn disabled_cursor_respects_paint_order_modals_inert_clipping_opacity_and_capture() {
    #[derive(Default)]
    struct State {
        modal_open: bool,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.press_cursor(Cursor::Pointer);
        cx.disabled_cursor(Cursor::NotAllowed);
        let mut root = el()
            .size(320.0, 260.0)
            .child(
                // Base canvas with crosshair and drag.
                el().key("canvas")
                    .absolute(0.0, 0.0)
                    .size(320.0, 260.0)
                    .cursor(Cursor::Crosshair)
                    .on_drag(|_: &mut State, _, _| {}),
            )
            // Disabled button floating over canvas.
            .child(el().key("dis-base").role("button").absolute(10.0, 10.0).size(80.0, 30.0).disabled(true))
            // Enabled button overlapping the right half of dis-base (painted later -> must win).
            .child(
                el().key("enabled-top")
                    .role("button")
                    .absolute(50.0, 10.0)
                    .size(60.0, 30.0)
                    .on_press(|_: &mut State| {}),
            )
            // Inert disabled button must not show NotAllowed.
            .child(
                el().key("inert-dis")
                    .role("button")
                    .absolute(130.0, 10.0)
                    .size(70.0, 30.0)
                    .inert()
                    .disabled(true),
            )
            // Transparent (opacity 0) disabled button must not show NotAllowed.
            .child(
                el().key("hidden-dis")
                    .role("button")
                    .absolute(210.0, 10.0)
                    .size(70.0, 30.0)
                    .opacity(0.0)
                    .disabled(true),
            )
            // Scroll container clipping a disabled button below its viewport.
            .child(
                col()
                    .key("scroller")
                    .absolute(10.0, 60.0)
                    .size(120.0, 40.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(120.0, 60.0))
                    .child(el().key("clipped-dis").role("button").size(120.0, 30.0).disabled(true)),
            );

        if s.modal_open {
            root = root.child(
                col()
                    .key("modal")
                    .absolute(140.0, 60.0)
                    .size(160.0, 80.0)
                    .modal(true, |s: &mut State| s.modal_open = false)
                    .child(el().key("modal-dis").role("menuitem").size(120.0, 30.0).disabled(true))
                    .child(text("Inside modal")),
            );
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Exposed left side of dis-base shows NotAllowed; overlapped right side shows enabled-top's Pointer.
    rt.pointer_move(25.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "exposed disabled button over canvas");
    rt.pointer_move(65.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Pointer, "enabled button painted above disabled button wins");

    // Inert and opacity-0 disabled buttons do not show NotAllowed.
    assert_eq!(cursor_at(&mut rt, "inert-dis"), Cursor::Crosshair);
    assert_eq!(cursor_at(&mut rt, "hidden-dis"), Cursor::Crosshair);

    // Clipped disabled button below scroll viewport does not intercept cursor at (40, 130).
    rt.pointer_move(40.0, 130.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair, "clipped disabled button outside scroll viewport ignored");
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 60.0));
    rt.frame(0.0);
    rt.pointer_move(40.0, 75.0);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "disabled button scrolled into view shows NotAllowed");

    // Held drag on canvas keeps Crosshair across dis-base, and restores NotAllowed on release.
    rt.pointer_move(25.0, 200.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair);
    rt.pointer_down(25.0, 200.0);
    rt.pointer_move(25.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair, "held canvas drag keeps canvas cursor over disabled button");
    rt.pointer_up(25.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "after release, disabled button cursor returns");

    // Modal blocks disabled controls behind it, while disabled controls inside it show NotAllowed.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    rt.pointer_move(25.0, 25.0);
    assert_eq!(rt.cursor(), Cursor::Default, "disabled button behind active modal is blocked");
    assert_eq!(cursor_at(&mut rt, "modal-dis"), Cursor::NotAllowed, "disabled menuitem inside modal shows NotAllowed");
}