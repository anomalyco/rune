use rune::{Cursor, Cx, El, Env, Runtime, TextEdit, col, row};

use crate::{Button, Checkbox, IconButton, Kit, Link, RadioGroup, RadioItem, Select, Slider, Switch, TextInput};
#[cfg(feature = "menu")]
use crate::{Menu, MenuItem};

fn cursor_at<S: 'static>(rt: &mut Runtime<S>, key: &str) -> Cursor {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
    rt.pointer_move(x, y);
    rt.cursor()
}

#[test]
fn disabled_kit_controls_show_not_allowed_without_becoming_pressable() {
    struct State {
        disabled_cursor: bool,
        canvas_presses: u32,
        row_presses: u32,
        control_presses: u32,
        edit: TextEdit,
        slider: f32,
        #[cfg(feature = "menu")]
        menu_open: bool,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.press_cursor(Cursor::Pointer);
        if s.disabled_cursor {
            cx.disabled_cursor(Cursor::NotAllowed);
        }
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let select_opts = ["Alpha"];
        let select_el = Select::new("sel", &select_opts)
            .disabled(true)
            .build(&k, &mut layer)
            .key("select");
        #[cfg(feature = "menu")]
        let menu_el = Menu::new("ctx")
            .trigger(Button::new("Menu").build(&k).key("menu-trigger"))
            .open(s.menu_open)
            .on_close(|s: &mut State| s.menu_open = false)
            .item(
                MenuItem::new("Disabled Action")
                    .key("menu-dis")
                    .disabled(true)
                    .on_select(|s: &mut State| s.control_presses += 1),
            )
            .item(
                MenuItem::new("Enabled Action")
                    .key("menu-en")
                    .on_select(|s: &mut State| s.control_presses += 1),
            )
            .build(&k, &mut layer);

        let body = col()
            .key("canvas")
            .size(480.0, 420.0)
            .padding(12.0)
            .gap(8.0)
            .cursor(Cursor::Crosshair)
            .on_press(|s: &mut State| s.canvas_presses += 1)
            .child(
                row()
                    .gap(8.0)
                    .child(
                        Button::new("Undo")
                            .disabled(true)
                            .on_press(|s: &mut State| s.control_presses += 1)
                            .build(&k)
                            .key("undo"),
                    )
                    .child(
                        Button::new("Redo")
                            .disabled(true)
                            .build(&k)
                            .key("redo")
                            .cursor(Cursor::NotAllowed),
                    )
                    .child(
                        Button::new("Help")
                            .disabled(true)
                            .build(&k)
                            .key("help-btn")
                            .cursor(Cursor::Help),
                    )
                    .child(
                        IconButton::new(k.glyph.close)
                            .label("Delete")
                            .disabled(true)
                            .build(&k)
                            .key("trash"),
                    )
                    .child(
                        Link::new("Docs")
                            .disabled(true)
                            .on_press(|s: &mut State| s.control_presses += 1)
                            .build(&k)
                            .key("lnk"),
                    ),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(Checkbox::new(false).label("Check").disabled(true).build(&k).key("cb"))
                    .child(Switch::new(false).label("Toggle").disabled(true).build(&k).key("sw"))
                    .child(Slider::new("vol", s.slider).width(100.0).disabled(true).build(&k).key("sl"))
                    .child(select_el),
            )
            .child(TextInput::new(&s.edit).disabled(true).width(Some(180.0)).build(&k).key("ti"))
            .child(
                RadioGroup::new()
                    .item(RadioItem::new("One", true))
                    .item(RadioItem::new("Two", false))
                    .disabled(true)
                    .build(&k)
                    .key("rg"),
            )
            .child(
                row()
                    .key("press-row")
                    .size(220.0, 36.0)
                    .padding(4.0)
                    .on_press(|s: &mut State| s.row_presses += 1)
                    .child(
                        Checkbox::new(true)
                            .label("Opt out")
                            .disabled(true)
                            .build(&k)
                            .key("opt-out-cb")
                            .no_disabled_cursor(),
                    ),
            );
        #[cfg(feature = "menu")]
        let body = body.child(menu_el);

        col().w_full().h_full().child(body).children(layer)
    }

    let mut rt = Runtime::new(
        State {
            disabled_cursor: false,
            canvas_presses: 0,
            row_presses: 0,
            control_presses: 0,
            edit: TextEdit::new("hello"),
            slider: 0.5,
            #[cfg(feature = "menu")]
            menu_open: false,
        },
        view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Without Cx::disabled_cursor, Undo keeps the canvas Crosshair while Redo's explicit cursor works.
    assert_eq!(cursor_at(&mut rt, "undo"), Cursor::Crosshair);
    assert_eq!(cursor_at(&mut rt, "redo"), Cursor::NotAllowed);

    // With Cx::disabled_cursor(Cursor::NotAllowed): all disabled kit controls show NotAllowed.
    rt.update(|s, _| s.disabled_cursor = true);
    rt.frame(0.0);
    for key in ["undo", "redo", "trash", "lnk", "cb", "sw", "sl", "select", "ti"] {
        assert_eq!(cursor_at(&mut rt, key), Cursor::NotAllowed, "{key}");
    }
    assert_eq!(cursor_at(&mut rt, "help-btn"), Cursor::Help, "own El::cursor wins");

    // Disabled checkbox with no_disabled_cursor inside a pressable row lets row's press_cursor through.
    assert_eq!(cursor_at(&mut rt, "opt-out-cb"), Cursor::Pointer);

    // Disabled RadioGroup: radios show NotAllowed, gap between radios keeps canvas Crosshair.
    let (rx, ry0) = rt.find("item0").unwrap();
    let (_, ry1) = rt.find("item1").unwrap();
    rt.pointer_move(rx, ry0);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "disabled radio 0");
    rt.pointer_move(rx, ry1);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "disabled radio 1");
    rt.pointer_move(rx, (ry0 + ry1) * 0.5);
    assert_eq!(rt.cursor(), Cursor::Crosshair, "gap between disabled radios keeps canvas Crosshair");

    // Pressing disabled controls does not fire them and passes through to the canvas / row.
    let (ux, uy) = rt.find("undo").unwrap();
    rt.pointer_down(ux, uy);
    rt.pointer_up(ux, uy);
    rt.frame(0.0);
    assert_eq!(rt.state.canvas_presses, 1);
    assert_eq!(rt.state.control_presses, 0);

    let (cx, cy) = rt.find("opt-out-cb").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    assert_eq!(rt.state.row_presses, 1);
    assert_eq!(rt.state.control_presses, 0);

    // Open menu: disabled MenuItem shows NotAllowed, enabled MenuItem shows press_cursor (Pointer).
    #[cfg(feature = "menu")]
    {
        rt.update(|s, _| s.menu_open = true);
        rt.frame(0.0);
        assert_eq!(cursor_at(&mut rt, "menu-dis"), Cursor::NotAllowed, "disabled MenuItem");
        assert_eq!(cursor_at(&mut rt, "menu-en"), Cursor::Pointer, "enabled MenuItem");
    }
}