//! `TextArea::line_home_end(bool)` and `Shift+Insert` paste integration tests (including
//! wrapped lines, RTL text, disabled state, `on_input_paste`, and accessibility tree checks).

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col};
use rune_kit::{Kit, TextArea, TextInput};

struct CodeApp {
    code: TextEdit,
    native: TextEdit,
    disabled: TextEdit,
    single: TextEdit,
    line_home_end: bool,
    intercepted: Vec<String>,
}

fn view(s: &CodeApp, _: &mut Cx<CodeApp>) -> El {
    let k = Kit::neutral(true);
    col()
        .size(320.0, 360.0)
        .padding(8.0)
        .gap(8.0)
        .child(
            TextArea::new(&s.code)
                .label("Code editor")
                .description("Line-based Home and End")
                .width(Some(140.0))
                .rows(4)
                .line_home_end(s.line_home_end)
                .on_edit(|s: &mut CodeApp| &mut s.code)
                .build(&k)
                .key("code"),
        )
        .child(
            TextArea::new(&s.native)
                .label("Notes")
                .width(Some(140.0))
                .rows(3)
                .on_edit(|s: &mut CodeApp| &mut s.native)
                .build(&k)
                .key("native"),
        )
        .child(
            TextArea::new(&s.disabled)
                .label("Disabled editor")
                .width(Some(140.0))
                .rows(2)
                .line_home_end(true)
                .disabled(true)
                .on_edit(|s: &mut CodeApp| &mut s.disabled)
                .build(&k)
                .key("disabled"),
        )
        .child(
            TextInput::new(&s.single)
                .label("Filter")
                .width(Some(140.0))
                .on_edit(|s: &mut CodeApp| &mut s.single)
                .on_input_paste(|s: &mut CodeApp, c, _| {
                    s.intercepted.push(c.text().to_owned());
                    false
                })
                .build(&k)
                .key("single"),
        )
}

fn find_node<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"].as_str() == Some(key) {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_node(c, key))
}

#[test]
fn text_area_line_home_end_navigation_selection_and_accessibility() {
    let mut code = TextEdit::new("first\nsecond");
    code.set_caret(2);
    code.focused = true;
    let mut native = TextEdit::new("first\nsecond");
    native.set_caret(2);
    let disabled = TextEdit::new("locked\nline");
    let mut rt = Runtime::new(
        CodeApp {
            code,
            native,
            disabled,
            single: TextEdit::default(),
            line_home_end: true,
            intercepted: Vec::new(),
        },
        view,
        (320.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Accessibility tree keeps textbox role, multiline state, label, and description intact.
    let tree = rt.accessibility_json();
    let code_box = find_node(&tree, "code").expect("code TextArea in a11y tree");
    let code_input = find_node(code_box, "input").expect("inner textbox in a11y tree");
    assert_eq!(code_input["role"].as_str(), Some("multiline-text-input"));
    assert_eq!(code_input["name"].as_str(), Some("Code editor"));
    assert_eq!(code_input["description"].as_str(), Some("Line-based Home and End"));

    assert!(rt.state.code.line_home_end());
    assert!(!rt.state.native.line_home_end(), "default TextArea keeps line_home_end false");

    // Plain End on line 1 moves to end of "first", then typing '!' gives "first!\nsecond".
    rt.key(KeyEvent::from(Key::End));
    rt.key(KeyEvent::from(Key::Text("!".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.code.text, "first!\nsecond");

    // Shift+Home selects line 1 only.
    rt.key(KeyEvent { key: Key::Home, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
    assert_eq!(rt.state.code.selected(), "first!");

    // Cmd+Down / Cmd+Up (macOS) or Ctrl+End / Ctrl+Home still reach document ends.
    let doc_mods = if cfg!(target_os = "macos") {
        Mods { cmd: true, ..Mods::default() }
    } else {
        Mods { ctrl: true, cmd: true, ..Mods::default() }
    };
    rt.key(KeyEvent { key: Key::End, mods: doc_mods });
    rt.frame(0.0);
    assert_eq!(rt.state.code.focus, rt.state.code.text.len());
    rt.key(KeyEvent { key: Key::Home, mods: doc_mods });
    rt.frame(0.0);
    assert_eq!(rt.state.code.focus, 0);

    // Default TextArea without line_home_end preserves platform default.
    rt.update(|s, _| {
        s.code.focused = false;
        s.native.focused = true;
        s.native.set_caret(2);
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::End));
    rt.frame(0.0);
    if cfg!(target_os = "macos") {
        assert_eq!(rt.state.native.focus, rt.state.native.text.len());
    } else {
        assert_eq!(rt.state.native.focus, 5);
    }

    // Disabled TextArea with line_home_end(true) does not accept focus or edits.
    rt.update(|s, _| {
        s.native.focused = false;
        s.disabled.focused = true;
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::End));
    rt.key(KeyEvent::from(Key::Text("x".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.disabled.text, "locked\nline");
}

#[test]
fn shift_insert_pastes_into_kit_text_area_and_text_input_off_macos() {
    let mut code = TextEdit::new("hi ");
    code.focused = true;
    let m = rune::clipboard::memory();
    m.set_text("🎉");
    let mut rt = Runtime::new(
        CodeApp {
            code,
            native: TextEdit::default(),
            disabled: TextEdit::new("locked"),
            single: TextEdit::default(),
            line_home_end: true,
            intercepted: Vec::new(),
        },
        view,
        (320.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&m);
    rt.frame(0.0);

    let shift_ins = KeyEvent { key: Key::Insert, mods: Mods { shift: true, ..Mods::default() } };
    rt.key(shift_ins.clone());
    rt.frame(0.0);
    rt.frame(0.0);
    if cfg!(target_os = "macos") {
        assert_eq!(rt.state.code.text, "hi ");
    } else {
        assert_eq!(rt.state.code.text, "hi 🎉");
    }

    // Also works in TextInput and routes through on_input_paste.
    rt.update(|s, _| {
        s.code.focused = false;
        s.single.focused = true;
    });
    rt.frame(0.0);
    rt.key(shift_ins);
    rt.frame(0.0);
    rt.frame(0.0);
    if cfg!(target_os = "macos") {
        assert_eq!(rt.state.single.text, "");
        assert!(rt.state.intercepted.is_empty());
    } else {
        assert_eq!(rt.state.single.text, "🎉");
        assert_eq!(rt.state.intercepted, ["🎉"]);
    }
}

#[test]
fn disabled_kit_text_fields_refuse_focus_edits_and_text_cursor() {
    use rune::{Cursor, col};
    use rune_kit::TextField;

    struct App {
        enabled: TextEdit,
        ti: TextEdit,
        ta: TextEdit,
        tf: TextEdit,
        anc_ti: TextEdit,
        anc_ta: TextEdit,
        anc_tf: TextEdit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(TextInput::new(&s.enabled).label("Enabled").on_edit(|s: &mut App| &mut s.enabled).build(&k).key("enabled"))
            .child(TextInput::new(&s.ti).label("TI").disabled(true).on_edit(|s: &mut App| &mut s.ti).build(&k).key("ti"))
            .child(TextArea::new(&s.ta).label("TA").disabled(true).on_edit(|s: &mut App| &mut s.ta).build(&k).key("ta"))
            .child(TextField::new("TF", &s.tf).disabled(true).on_edit(|s: &mut App| &mut s.tf).build(&k).key("tf"))
            .child(
                col()
                    .disabled(true)
                    .gap(8.0)
                    .child(TextInput::new(&s.anc_ti).label("Anc TI").on_edit(|s: &mut App| &mut s.anc_ti).build(&k).key("anc-ti"))
                    .child(TextArea::new(&s.anc_ta).label("Anc TA").on_edit(|s: &mut App| &mut s.anc_ta).build(&k).key("anc-ta"))
                    .child(TextField::new("Anc TF", &s.anc_tf).on_edit(|s: &mut App| &mut s.anc_tf).build(&k).key("anc-tf")),
            )
    }

    let mut rt = Runtime::new(
        App {
            enabled: TextEdit::new("ok"),
            ti: TextEdit::new("ti"),
            ta: TextEdit::new("ta"),
            tf: TextEdit::new("tf"),
            anc_ti: TextEdit::new("ati"),
            anc_ta: TextEdit::new("ata"),
            anc_tf: TextEdit::new("atf"),
        },
        view,
        (320.0, 560.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rect_of = |rt: &Runtime<App>, suffix: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing {suffix}"))
            .rect
    };

    // Enabled TextInput keeps text cursor.
    let er = rect_of(&rt, "enabled/value/input");
    rt.pointer_move(er[0] + er[2] * 0.5, er[1] + er[3] * 0.5);
    assert_eq!(rt.cursor(), Cursor::Text);

    // Disabled and ancestor-disabled kit fields show Default cursor (both inner input and wrapper padding)
    // and refuse primary clicks, Tab, Tx::focus, typing, paste, and delete.
    for (box_key, inner_suffix) in [
        ("ti", "ti/value/input"),
        ("ta", "ta/input"),
        ("tf", "tf/wrapper/input"),
        ("anc-ti", "anc-ti/value/input"),
        ("anc-ta", "anc-ta/input"),
        ("anc-tf", "anc-tf/wrapper/input"),
    ] {
        let ir = rect_of(&rt, inner_suffix);
        let (ix, iy) = (ir[0] + ir[2] * 0.5, ir[1] + ir[3] * 0.5);
        rt.pointer_move(ix, iy);
        assert_eq!(rt.cursor(), Cursor::Default, "{inner_suffix} must show default cursor");

        let br = rect_of(&rt, box_key);
        let (bx, by) = (br[0] + br[2] - 3.0, br[1] + br[3] - 3.0);
        rt.pointer_move(bx, by);
        assert_eq!(rt.cursor(), Cursor::Default, "{box_key} wrapper padding must show default cursor");

        rt.pointer_down(ix, iy);
        rt.pointer_up(ix, iy);
        rt.frame(0.0);
        rt.key(KeyEvent::from(Key::Text("X".into())));
        rt.key(KeyEvent::from(Key::Backspace));
        rt.paste("NO");
        rt.frame(0.0);

        rt.update(move |_, tx| tx.focus(box_key, true));
        rt.frame(0.0);
        rt.key(KeyEvent::from(Key::Text("Y".into())));
        rt.frame(0.0);
    }

    // Tab only visits the single enabled field.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    assert!(rt.state.enabled.focused);
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    assert!(rt.state.enabled.focused, "Tab must skip all disabled and ancestor-disabled kit fields");

    assert!(!rt.state.ti.focused && !rt.state.ta.focused && !rt.state.tf.focused);
    assert!(!rt.state.anc_ti.focused && !rt.state.anc_ta.focused && !rt.state.anc_tf.focused);
    assert_eq!(rt.state.ti.text, "ti");
    assert_eq!(rt.state.ta.text, "ta");
    assert_eq!(rt.state.tf.text, "tf");
    assert_eq!(rt.state.anc_ti.text, "ati");
    assert_eq!(rt.state.anc_ta.text, "ata");
    assert_eq!(rt.state.anc_tf.text, "atf");
}

#[test]
fn text_area_on_key_preview_intercepts_before_on_key_and_editor_and_skips_when_disabled() {
    use rune_kit::Button;

    struct ComposerApp {
        draft: TextEdit,
        disabled_draft: TextEdit,
        popup_open: bool,
        events: Vec<&'static str>,
        sent: usize,
        disabled_previews: usize,
    }

    fn composer_view(s: &ComposerApp, _: &mut Cx<ComposerApp>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(360.0, 360.0)
            .padding(8.0)
            .gap(8.0)
            .child(
                TextArea::new(&s.draft)
                    .label("Composer")
                    .plain()
                    .width(None)
                    .auto_grow(1, 4)
                    .trailing(Button::new("Send").build(&k).key("send"))
                    .on_edit(|s: &mut ComposerApp| &mut s.draft)
                    .on_submit(|s: &mut ComposerApp, _| {
                        s.sent += 1;
                        s.events.push("submit");
                    })
                    .on_key(|s: &mut ComposerApp, _, _| {
                        s.events.push("input_key");
                        false
                    })
                    .on_key_preview(|s: &mut ComposerApp, ev, _| {
                        s.events.push("preview");
                        s.popup_open && matches!(ev.key, Key::Up | Key::Down | Key::Tab | Key::Enter)
                    })
                    .build(&k)
                    .key("composer"),
            )
            .child(Button::new("After").build(&k).key("after"))
            .child(
                TextArea::new(&s.disabled_draft)
                    .label("Disabled composer")
                    .width(None)
                    .disabled(true)
                    .trailing(Button::new("Locked send").build(&k).key("locked-send"))
                    .on_edit(|s: &mut ComposerApp| &mut s.disabled_draft)
                    .on_key_preview(|s: &mut ComposerApp, _, _| {
                        s.disabled_previews += 1;
                        true
                    })
                    .build(&k)
                    .key("disabled-composer"),
            )
    }

    let mut draft = TextEdit::new("first\nsecond");
    draft.set_caret(2);
    draft.focused = true;
    let mut rt = Runtime::new(
        ComposerApp {
            draft,
            disabled_draft: TextEdit::new("locked"),
            popup_open: true,
            events: Vec::new(),
            sent: 0,
            disabled_previews: 0,
        },
        composer_view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Outer box stays non-focusable.
    let outer = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("composer")).unwrap();
    assert!(!outer.focusable, "on_key_preview must not make TextArea outer box focusable");

    // With popup open, Up/Down/Tab/Enter are consumed before on_key, focus nav, submit, and editing.
    for k in [Key::Up, Key::Down, Key::Tab, Key::Enter] {
        rt.state.events.clear();
        rt.key(KeyEvent::from(k));
        rt.frame(0.0);
        assert_eq!(rt.state.events, ["preview"], "consumed key must not reach on_key or submit");
    }
    assert_eq!(rt.state.draft.text, "first\nsecond", "consumed keys must not edit text");
    assert_eq!(rt.state.draft.focus, 2, "consumed Up/Down must not move caret");
    assert_eq!(rt.state.sent, 0, "consumed Enter must not submit");
    assert!(rt.state.draft.focused, "consumed Tab must keep focus in the editor");

    // Non-intercepted key falls through outermost-first: preview -> on_key -> editor.
    rt.state.events.clear();
    rt.key(KeyEvent::from(Key::Text("!".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["preview", "input_key"]);
    assert_eq!(rt.state.draft.text, "fi!rst\nsecond");

    // With popup closed, Down moves caret, Enter submits, and Tab moves focus to the trailing button.
    rt.state.popup_open = false;
    rt.state.events.clear();
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["preview", "input_key"]);
    assert!(rt.state.draft.focus > 6, "Down moved caret to second line: {}", rt.state.draft.focus);

    rt.state.events.clear();
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["preview", "input_key", "submit"]);
    assert_eq!(rt.state.sent, 1);

    let focused_key = |rt: &Runtime<ComposerApp>| {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    };

    rt.state.events.clear();
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    assert!(!rt.state.draft.focused, "Tab moved focus out of inner editor");
    assert_eq!(focused_key(&rt).as_deref(), Some("send"), "Tab reached trailing accessory");

    // Outer preview also runs while focus is on the trailing accessory inside TextArea.
    rt.state.popup_open = true;
    rt.state.events.clear();
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["preview"], "outer preview runs when trailing accessory is focused");

    // Disabled TextArea skips on_key_preview even when its trailing button is focused.
    rt.update(|_, tx| tx.focus("locked-send", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("locked-send"));
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.disabled_previews, 0, "disabled TextArea must skip on_key_preview");
}

#[test]
fn text_area_indent_with_tab_false_moves_focus_and_default_indents() {
    use rune::Block;

    struct TabApp {
        prev: TextEdit,
        ed: TextEdit,
        next: TextEdit,
        indent_tab: Option<bool>,
    }

    fn tab_view(s: &TabApp, _: &mut Cx<TabApp>) -> El {
        let k = Kit::neutral(true);
        let mut area = TextArea::new(&s.ed)
            .label("Body")
            .rows(3)
            .on_edit(|s: &mut TabApp| &mut s.ed);
        if let Some(on) = s.indent_tab {
            area = area.indent_with_tab(on);
        }
        col()
            .size(320.0, 260.0)
            .child(TextInput::new(&s.prev).label("Prev").on_edit(|s: &mut TabApp| &mut s.prev).build(&k).key("prev"))
            .child(area.build(&k).key("ed"))
            .child(TextInput::new(&s.next).label("Next").on_edit(|s: &mut TabApp| &mut s.next).build(&k).key("next"))
    }

    let tab = || KeyEvent::from(Key::Tab);
    let shift_tab = || KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } };

    for (text, blocks) in [
        ("let x = 1;", vec![Block::Code]),
        ("item", vec![Block::Bullet(0)]),
        ("nested", vec![Block::Bullet(1)]),
        ("para", vec![Block::Paragraph]),
    ] {
        for shift in [false, true] {
            let mut ed = TextEdit::from_parts(text, vec![], blocks.clone()).rich();
            ed.set_caret(0);
            ed.focused = true;
            let mut rt = Runtime::new(
                TabApp { prev: TextEdit::new("p"), ed, next: TextEdit::new("n"), indent_tab: Some(false) },
                tab_view,
                (320.0, 260.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt.key(if shift { shift_tab() } else { tab() });
            rt.frame(0.0);
            assert!(!rt.state.ed.focused);
            assert_eq!(rt.state.prev.focused, shift);
            assert_eq!(rt.state.next.focused, !shift);
            assert_eq!(rt.state.ed.text, text);
            assert_eq!(rt.state.ed.blocks(), blocks.as_slice());
        }
    }

    let mut ed = TextEdit::from_parts("item", vec![], vec![Block::Bullet(0)]).rich();
    ed.set_caret(0);
    ed.focused = true;
    let mut rt = Runtime::new(
        TabApp { prev: TextEdit::new("p"), ed, next: TextEdit::new("n"), indent_tab: None },
        tab_view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(tab());
    rt.frame(0.0);
    assert!(rt.state.ed.focused && rt.state.ed.blocks() == [Block::Bullet(1)]);
}
