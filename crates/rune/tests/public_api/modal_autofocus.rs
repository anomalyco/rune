//! Tests for `El::autofocus` placed directly on an `El::modal` container (#11927).

use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, el, text_input};

fn button(key: &str) -> El {
    el().key(key).size(120.0, 28.0).role("button").label(key).focusable(true)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[derive(Default)]
struct SheetState {
    open: bool,
    web_focus: bool,
    child_autofocus: bool,
    show_row: bool,
    search: TextEdit,
}

fn sheet_view(s: &SheetState, cx: &mut Cx<SheetState>) -> El {
    if s.web_focus {
        cx.web_focus();
    }
    cx.no_focus_rescue();
    let mut root = col().key("root").size(400.0, 300.0).child(button("opener"));
    if s.open {
        let mut ok = button("ok");
        if s.child_autofocus {
            ok = ok.autofocus();
        }
        let mut sheet = col()
            .key("sheet")
            .size(280.0, 200.0)
            .role("dialog")
            .label("Search")
            .autofocus()
            .modal(true, |s: &mut SheetState| s.open = false)
            .child(
                text_input(&s.search, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("search")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut SheetState| &mut s.search),
            )
            .child(ok);
        if s.show_row {
            sheet = sheet.child(button("row"));
        }
        root = root.child(sheet);
    }
    root
}

#[test]
fn modal_marked_autofocus_focuses_itself_unless_a_descendant_is_autofocus() {
    for web_focus in [false, true] {
        let mut rt = Runtime::new(
            SheetState { web_focus, ..SheetState::default() },
            sheet_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, _| s.open = true);
        rt.frame(0.0);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("sheet"),
            "web_focus={web_focus}: modal marked autofocus should focus itself, not its first field",
        );
    }

    let mut rt = Runtime::new(
        SheetState { child_autofocus: true, ..SheetState::default() },
        sheet_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("ok"),
        "an autofocus descendant should still take precedence over the modal's own autofocus",
    );
}

#[test]
fn modal_marked_autofocus_takes_lost_focus_instead_of_first_field() {
    let mut rt = Runtime::new(
        SheetState { open: true, show_row: true, ..SheetState::default() },
        sheet_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("sheet"));

    // Focus a row inside the sheet, then remove it: focus returns to the sheet, not `search`.
    rt.update(|_, tx| tx.focus("row", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("row"));

    rt.update(|s, tx| {
        tx.instant();
        s.show_row = false;
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("sheet"),
        "removing the focused control inside an autofocus modal should return focus to the modal",
    );

    // Focus `ok`, then click empty space inside the sheet: focus returns to the sheet.
    rt.update(|_, tx| tx.focus("ok", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("ok"));

    rt.pointer_down(240.0, 180.0);
    rt.pointer_up(240.0, 180.0);
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("sheet"),
        "blurring inside an autofocus modal should return focus to the modal",
    );
}
