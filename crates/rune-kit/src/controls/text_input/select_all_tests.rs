use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, el};

use super::{TextArea, TextField, TextInput};
use crate::Kit;

fn rect_of_suffix<S: 'static>(rt: &Runtime<S>, suffix: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
        .rect
}

fn press_tab<S: 'static>(rt: &mut Runtime<S>, shift: bool) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
}

#[test]
fn text_input_select_all_on_focus_tab_vs_pointer_and_default_false() {
    struct App {
        plain: TextEdit,
        sel_a: TextEdit,
        sel_b: TextEdit,
        ro: TextEdit,
        utf8: TextEdit,
        empty: TextEdit,
        tick: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let width = 360.0 + (s.tick as f32) * 0.0;
        col().size(width, 320.0).gap(6.0)
            .child(
                TextInput::new(&s.plain)
                    .label("Plain")
                    .on_edit(|a: &mut App| &mut a.plain)
                    .build(&k)
                    .key("plain"),
            )
            .child(
                TextInput::new(&s.sel_a)
                    .label("SelA")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.sel_a)
                    .build(&k)
                    .key("sel_a"),
            )
            .child(
                TextInput::new(&s.sel_b)
                    .label("SelB")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.sel_b)
                    .build(&k)
                    .key("sel_b"),
            )
            .child(
                TextInput::new(&s.ro)
                    .label("ReadOnly")
                    .read_only(true)
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.ro)
                    .build(&k)
                    .key("ro"),
            )
            .child(
                TextInput::new(&s.utf8)
                    .label("Utf8")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.utf8)
                    .build(&k)
                    .key("utf8"),
            )
            .child(
                TextInput::new(&s.empty)
                    .label("Empty")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.empty)
                    .build(&k)
                    .key("empty"),
            )
    }

    let mut plain = TextEdit::new("hello world");
    plain.set_caret(3);
    let mut sel_a = TextEdit::new("hello world");
    sel_a.set_caret(3);
    let mut sel_b = TextEdit::new("second value");
    sel_b.set_caret(2);
    let mut ro = TextEdit::new("copy me");
    ro.set_caret(1);
    let utf8 = TextEdit::new("t\u{00fc}rk\u{00e7}e 12,5");
    let empty = TextEdit::new("");

    let mut rt = Runtime::new(
        App { plain, sel_a, sel_b, ro, utf8, empty, tick: 0 },
        view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Default (false): Tab keeps existing caret without selecting all.
    press_tab(&mut rt, false);
    assert!(rt.state.plain.focused);
    assert_eq!((rt.state.plain.anchor, rt.state.plain.focus), (3, 3));

    // select_all_on_focus(true): Tab selects all.
    press_tab(&mut rt, false);
    assert!(rt.state.sel_a.focused);
    assert_eq!((rt.state.sel_a.anchor, rt.state.sel_a.focus), (0, "hello world".len()));

    // View rebuild while already focused does NOT re-select after user moves caret.
    rt.update(|s, _| {
        s.sel_a.set_caret(4);
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.sel_a.anchor, rt.state.sel_a.focus), (4, 4));

    // Tab to next select_all_on_focus(true) field selects all; Shift+Tab back selects all again.
    press_tab(&mut rt, false);
    assert_eq!(rt.state.sel_b.selected(), "second value");
    press_tab(&mut rt, true);
    assert_eq!(rt.state.sel_a.selected(), "hello world");

    // Tab forward through read_only, multi-byte UTF-8, and empty.
    press_tab(&mut rt, false); // sel_b
    press_tab(&mut rt, false); // ro
    assert_eq!(rt.state.ro.selected(), "copy me");
    press_tab(&mut rt, false); // utf8
    assert_eq!(rt.state.utf8.selected(), "t\u{00fc}rk\u{00e7}e 12,5");
    press_tab(&mut rt, false); // empty
    assert_eq!((rt.state.empty.anchor, rt.state.empty.focus), (0, 0));

    // Pointer click into unfocused sel_a places caret normally (collapsed, NOT select-all!).
    let r = rect_of_suffix(&rt, "sel_a/value/input");
    let (cx, cy) = (r[0] + 2.0, r[1] + r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sel_a.focused);
    assert_eq!(rt.state.sel_a.anchor, rt.state.sel_a.focus);
    assert!(rt.state.sel_a.selected().is_empty());
}

#[test]
fn text_input_select_all_on_focus_programmatic_tx_and_model() {
    struct App {
        a: TextEdit,
        b: TextEdit,
        c: TextEdit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(320.0, 200.0).gap(6.0)
            .child(
                TextInput::new(&s.a)
                    .label("A")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.a)
                    .build(&k)
                    .key("a"),
            )
            .child(
                TextInput::new(&s.b)
                    .label("B")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.b)
                    .build(&k)
                    .key("b"),
            )
            .child(
                TextInput::new(&s.c)
                    .label("C")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.c)
                    .build(&k)
                    .key("c"),
            )
    }

    // Frame-0 model `focused = true` selects all on mount.
    let mut a = TextEdit::new("initial");
    a.set_caret(2);
    a.focused = true;
    let b = TextEdit::new("via tx focus");
    let c = TextEdit::new("via model flag");

    let mut rt = Runtime::new(App { a, b, c }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.a.focused);
    assert_eq!(rt.state.a.selected(), "initial");

    // Programmatic `Tx::focus` (ring = false) selects all.
    rt.update(|_, tx| tx.focus("b", false));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.b.focused);
    assert_eq!(rt.state.b.selected(), "via tx focus");

    // Programmatic `TextEdit::focused = true` later selects all.
    rt.update(|s, _| s.c.focused = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.c.focused);
    assert_eq!(rt.state.c.selected(), "via model flag");
}

#[test]
fn text_input_select_all_on_focus_modal_autofocus_opened_by_pointer_click() {
    struct App {
        open: bool,
        first: TextEdit,
        second: TextEdit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut root = col().size(360.0, 240.0).child(
            el().key("open_btn")
                .size(100.0, 32.0)
                .role("button")
                .label("Open")
                .focusable(true)
                .hit()
                .on_press(|a: &mut App| a.open = true),
        );
        if s.open {
            root = root.child(
                col().key("dialog")
                    .size(300.0, 140.0)
                    .gap(8.0)
                    .modal(true, |a: &mut App| a.open = false)
                    .child(
                        TextInput::new(&s.first)
                            .label("First")
                            .autofocus()
                            .select_all_on_focus(true)
                            .on_edit(|a: &mut App| &mut a.first)
                            .build(&k)
                            .key("first"),
                    )
                    .child(
                        TextInput::new(&s.second)
                            .label("Second")
                            .select_all_on_focus(true)
                            .on_edit(|a: &mut App| &mut a.second)
                            .build(&k)
                            .key("second"),
                    ),
            );
        }
        root
    }

    let mut first = TextEdit::new("autofocused");
    first.set_caret(0);
    let second = TextEdit::new("clicked later");
    let mut rt = Runtime::new(
        App { open: false, first, second },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Open modal via pointer click (keyboard focus ring is OFF).
    let btn = rect_of_suffix(&rt, "open_btn");
    rt.pointer_move(btn[0] + 20.0, btn[1] + 16.0);
    rt.pointer_down(btn[0] + 20.0, btn[1] + 16.0);
    rt.pointer_up(btn[0] + 20.0, btn[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.first.focused);
    assert_eq!(rt.state.first.selected(), "autofocused");

    // Pointer click into the second field inside the modal leaves caret collapsed (no select-all).
    let r2 = rect_of_suffix(&rt, "second/value/input");
    rt.pointer_move(r2[0] + 2.0, r2[1] + r2[3] * 0.5);
    rt.pointer_down(r2[0] + 2.0, r2[1] + r2[3] * 0.5);
    rt.pointer_up(r2[0] + 2.0, r2[1] + r2[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.second.focused);
    assert_eq!(rt.state.second.anchor, rt.state.second.focus);
}

#[test]
fn text_area_and_text_field_select_all_on_focus() {
    struct App {
        area: TextEdit,
        field: TextEdit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(360.0, 260.0).gap(8.0)
            .child(
                TextArea::new(&s.area)
                    .label("Notes")
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.area)
                    .build(&k)
                    .key("area"),
            )
            .child(
                TextField::new("Title", &s.field)
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.field)
                    .build(&k)
                    .key("field"),
            )
    }

    let mut rt = Runtime::new(
        App {
            area: TextEdit::new("line 1\nline 2"),
            field: TextEdit::new("legacy field"),
        },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    press_tab(&mut rt, false);
    assert!(rt.state.area.focused);
    assert_eq!(rt.state.area.selected(), "line 1\nline 2");

    press_tab(&mut rt, false);
    assert!(rt.state.field.focused);
    assert_eq!(rt.state.field.selected(), "legacy field");

    // Pointer click back into area places caret without selecting all.
    let ar = rect_of_suffix(&rt, "area/input");
    rt.pointer_move(ar[0] + 4.0, ar[1] + 8.0);
    rt.pointer_down(ar[0] + 4.0, ar[1] + 8.0);
    rt.pointer_up(ar[0] + 4.0, ar[1] + 8.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.area.focused);
    assert_eq!(rt.state.area.anchor, rt.state.area.focus);
}
