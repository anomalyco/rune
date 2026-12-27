use rune::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, col, row, text};

use crate::{Button, Dialog, IconButton, IconButtonVariant, Kit, NumberField, NumberFieldState, root};

use super::{TextArea, TextField, TextInput};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element with key {key:?}"))
}

fn find_path<S: 'static>(rt: &Runtime<S>, suffix: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn kit_fields_max_len_limits_typing_paste_and_ime() {
    struct S {
        ti: TextEdit,
        ti_unbounded: TextEdit,
        ta: TextEdit,
        tf: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(8.0)
            .child(TextInput::new(&s.ti).label("TI").max_len(4).on_edit(|s: &mut S| &mut s.ti).build(&k).key("ti"))
            .child(
                TextInput::new(&s.ti_unbounded)
                    .label("Free")
                    .on_edit(|s: &mut S| &mut s.ti_unbounded)
                    .build(&k)
                    .key("ti-free"),
            )
            .child(
                TextArea::new(&s.ta).label("TA").max_len(4).rows(1).on_edit(|s: &mut S| &mut s.ta).build(&k).key("ta"),
            )
            .child(TextField::new("Code", &s.tf).max_len(4).on_edit(|s: &mut S| &mut s.tf).build(&k).key("tf"))
    }

    let make = || {
        let mut rt = Runtime::new(
            S {
                ti: TextEdit::default(),
                ti_unbounded: TextEdit::default(),
                ta: TextEdit::default(),
                tf: TextEdit::default(),
            },
            view,
            (360.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    // Typing stops at max_len on TextInput, TextArea, and TextField; unbounded keeps all characters.
    let mut rt = make();
    for key in ["ti", "ti-free", "ta", "tf"] {
        rt.update(move |_, tx| tx.focus(key, false));
        rt.frame(0.0);
        for c in "abcdef".chars() {
            rt.key(KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() });
            rt.frame(0.0);
        }
    }
    assert_eq!(rt.state.ti.text, "abcd");
    assert_eq!(rt.state.ti_unbounded.text, "abcdef");
    assert_eq!(rt.state.ta.text, "abcd");
    assert_eq!(rt.state.tf.text, "abcd");

    // Paste and IME commit are cut to max_len on TextInput.
    let mut rt = make();
    rt.update(|_, tx| tx.focus("ti", false));
    rt.frame(0.0);
    rt.paste("123456");
    rt.frame(0.0);
    assert_eq!(rt.state.ti.text, "1234");

    let mut rt = make();
    rt.update(|_, tx| tx.focus("ti", false));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Text("ab".into()), mods: Mods::default() });
    rt.frame(0.0);
    rt.ime(Ime::Preedit("かなかな".into(), None, Vec::new()));
    rt.frame(0.0);
    rt.ime(Ime::Commit("かなかな".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.ti.text, "abかな");
}

#[test]
fn kit_fields_autofocus_targets_inner_editor_in_modal() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Which {
        None,
        Input,
        Area,
        Field,
        Number,
        DisabledInput,
    }

    struct S {
        which: Which,
        ti: TextEdit,
        ta: TextEdit,
        tf: TextEdit,
        nf: NumberFieldState,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        if s.which != Which::None {
            let mut body =
                col().gap(8.0).child(Button::new("First").on_press(|_: &mut S| {}).build(&k).key("first-btn"));
            body = match s.which {
                Which::None => body,
                Which::Input => body.child(
                    TextInput::new(&s.ti).label("Name").autofocus().on_edit(|s: &mut S| &mut s.ti).build(&k).key("ti"),
                ),
                Which::Area => body.child(
                    TextArea::new(&s.ta)
                        .label("Notes")
                        .rows(1)
                        .autofocus()
                        .on_edit(|s: &mut S| &mut s.ta)
                        .build(&k)
                        .key("ta"),
                ),
                Which::Field => body.child(
                    TextField::new("Title", &s.tf).autofocus().on_edit(|s: &mut S| &mut s.tf).build(&k).key("tf"),
                ),
                Which::Number => body.child(
                    NumberField::new(&s.nf)
                        .label("Scale")
                        .autofocus()
                        .on_edit(|s: &mut S| &mut s.nf)
                        .build(&k)
                        .key("nf"),
                ),
                Which::DisabledInput => body.child(
                    TextInput::new(&s.ti)
                        .label("Locked")
                        .autofocus()
                        .disabled(true)
                        .on_edit(|s: &mut S| &mut s.ti)
                        .build(&k)
                        .key("ti-dis"),
                ),
            };
            Dialog::new("dlg", "Edit")
                .open(true)
                .close_button(false)
                .on_close(|s: &mut S| s.which = Which::None)
                .child(body)
                .build(&k, &mut layer);
        }
        root(col().size(480.0, 360.0), layer)
    }

    for (which, expected_suffix) in [
        (Which::Input, "/ti/value/input"),
        (Which::Area, "/ta/input"),
        (Which::Field, "/tf/wrapper/input"),
        (Which::Number, "/nf/value/input"),
        (Which::DisabledInput, "/first-btn"),
    ] {
        let mut rt = Runtime::new(
            S {
                which: Which::None,
                ti: TextEdit::default(),
                ta: TextEdit::default(),
                tf: TextEdit::default(),
                nf: NumberFieldState::new(Some(10.0)),
            },
            view,
            (480.0, 360.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(move |s, tx| {
            s.which = which;
            tx.instant();
        });
        rt.frame(0.0);
        let focused = rt.elements().into_iter().find(|e| e.focused).map(|e| e.path);
        assert!(
            focused.as_deref().is_some_and(|p| p.ends_with(expected_suffix)),
            "expected modal focus ending with {expected_suffix:?}, got {focused:?}"
        );
    }
}

#[test]
fn text_input_leading_element_layout_a11y_and_press_routing() {
    struct S {
        plain: TextEdit,
        scale: TextEdit,
        interactive: TextEdit,
        override_el: TextEdit,
        override_icon: TextEdit,
        icon_only: TextEdit,
        button_presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(12.0)
            .gap(8.0)
            .child(TextInput::new(&s.plain).label("Plain").on_edit(|s: &mut S| &mut s.plain).build(&k).key("plain"))
            .child(
                row().key("drag-bar").w_full().window_drag().child(
                    TextInput::new(&s.scale)
                        .label("Scale")
                        .leading(text("1:").font(k.ty.ui_compact).color(k.c.text_muted).key("scale-prefix"))
                        .on_edit(|s: &mut S| &mut s.scale)
                        .build(&k)
                        .key("scale"),
                ),
            )
            .child(
                TextInput::new(&s.interactive)
                    .label("Mode value")
                    .leading(
                        IconButton::new(k.glyph.search)
                            .variant(IconButtonVariant::Ghost)
                            .label("Mode")
                            .on_press(|s: &mut S| s.button_presses += 1)
                            .build(&k)
                            .key("lead-btn"),
                    )
                    .on_edit(|s: &mut S| &mut s.interactive)
                    .build(&k)
                    .key("interactive"),
            )
            .child(
                TextInput::new(&s.override_el)
                    .leading_icon(k.glyph.search)
                    .leading(text("#").key("hash-prefix"))
                    .build(&k)
                    .key("override-el"),
            )
            .child(
                TextInput::new(&s.override_icon)
                    .leading(text("#").key("dropped-prefix"))
                    .leading_icon(k.glyph.search)
                    .build(&k)
                    .key("override-icon"),
            )
            .child(TextInput::new(&s.icon_only).leading_icon(k.glyph.search).build(&k).key("icon-only"))
    }

    let mut interactive = TextEdit::new("hello");
    interactive.set_caret(3);
    let mut rt = Runtime::new(
        S {
            plain: TextEdit::new("a"),
            scale: TextEdit::new("500"),
            interactive,
            override_el: TextEdit::default(),
            override_icon: TextEdit::default(),
            icon_only: TextEdit::default(),
            button_presses: 0,
        },
        view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let pad = k.field_metrics().padding_x;

    // Default TextInput without leading still starts text at padding_x.
    let plain_box = find(&rt, "plain").rect;
    let plain_in = find_path(&rt, "plain/value/input").rect;
    assert!((plain_in[0] - (plain_box[0] + pad)).abs() < 0.5, "default TextInput keeps padding_x inset");

    // Custom leading element sits at padding_x before the editor with a 6pt gap.
    let scale_box = find(&rt, "scale").rect;
    let prefix = find(&rt, "scale-prefix").rect;
    let scale_in = find_path(&rt, "scale/value/input").rect;
    assert!((prefix[0] - (scale_box[0] + pad)).abs() < 0.5, "leading element starts at padding_x");
    assert!((scale_in[0] - (prefix[0] + prefix[2] + 6.0)).abs() < 0.5, "6pt gap between leading element and editor");

    // Accessibility tree includes custom leading content, while leading_icon stays a11y_hidden.
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "scale-prefix").is_some(), "custom leading element stays in a11y tree");
    assert!(find_a11y(&tree, "lead-btn").is_some(), "interactive leading button stays in a11y tree");
    let icon_only_node = find_a11y(&tree, "icon-only").unwrap();
    assert!(find_a11y(icon_only_node, "leading").is_none(), "leading_icon wrapper stays a11y_hidden");

    // Last-wins precedence between leading_icon and leading.
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("hash-prefix")));
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("dropped-prefix")));

    // Clicking non-interactive leading text focuses the editor at start and does not drag the window.
    rt.pointer_down(prefix[0] + prefix[2] * 0.5, prefix[1] + prefix[3] * 0.5);
    rt.pointer_up(prefix[0] + prefix[2] * 0.5, prefix[1] + prefix[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_titlebar_action().is_none(), "clicking leading prefix in titlebar never drags window");
    assert!(rt.state.scale.focused, "clicking leading prefix focuses inner editor");
    assert_eq!(rt.state.scale.range(), (0, 0), "clicking leading prefix places caret at start");

    // Clicking an interactive button inside leading triggers its own press without moving the editor caret.
    rt.update(|_, tx| tx.focus("interactive", false));
    rt.frame(0.0);
    let btn = find(&rt, "lead-btn").rect;
    rt.pointer_down(btn[0] + btn[2] * 0.5, btn[1] + btn[3] * 0.5);
    rt.pointer_up(btn[0] + btn[2] * 0.5, btn[1] + btn[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.button_presses, 1, "interactive leading button takes its own press");
    assert_eq!(rt.state.interactive.range(), (3, 3), "interactive leading button does not move caret");
}

#[test]
fn text_input_clear_button_label_and_tooltip() {
    struct S {
        default_clear: TextEdit,
        custom_clear: TextEdit,
        blank_clear: TextEdit,
        label_without_clear: TextEdit,
        copy_only: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(12.0)
            .gap(8.0)
            .child(
                TextInput::new(&s.default_clear)
                    .label("Default")
                    .clear_button()
                    .on_edit(|s: &mut S| &mut s.default_clear)
                    .build(&k)
                    .key("def"),
            )
            .child(
                TextInput::new(&s.custom_clear)
                    .label("Custom")
                    .clear_button()
                    .clear_button_label("Clear layer filter")
                    .on_edit(|s: &mut S| &mut s.custom_clear)
                    .build(&k)
                    .key("custom"),
            )
            .child(
                TextInput::new(&s.blank_clear)
                    .label("Blank")
                    .clear_button()
                    .clear_button_label("   ")
                    .on_edit(|s: &mut S| &mut s.blank_clear)
                    .build(&k)
                    .key("blank"),
            )
            .child(
                TextInput::new(&s.label_without_clear)
                    .label("No clear")
                    .clear_button_label("Clear layer filter")
                    .on_edit(|s: &mut S| &mut s.label_without_clear)
                    .build(&k)
                    .key("no-clear"),
            )
            .child(
                TextInput::new(&s.copy_only)
                    .label("Copy only")
                    .copy_button()
                    .clear_button_label("Clear layer filter")
                    .on_edit(|s: &mut S| &mut s.copy_only)
                    .build(&k)
                    .key("copy-only"),
            )
    }

    let mut rt = Runtime::new(
        S {
            default_clear: TextEdit::new("a"),
            custom_clear: TextEdit::new("b"),
            blank_clear: TextEdit::new("c"),
            label_without_clear: TextEdit::new("d"),
            copy_only: TextEdit::new("e"),
        },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let def = find_path(&rt, "def/action");
    assert_eq!(def.label.as_deref(), Some("Clear"));
    assert_eq!(def.help, None, "default clear_button keeps no hover tooltip");

    let custom = find_path(&rt, "custom/action");
    assert_eq!(custom.label.as_deref(), Some("Clear layer filter"));
    assert_eq!(custom.help.as_deref(), Some("Clear layer filter"));

    let blank = find_path(&rt, "blank/action");
    assert_eq!(blank.label.as_deref(), Some("Clear"), "blank clear_button_label falls back to default");
    assert_eq!(blank.help, None, "blank clear_button_label keeps no hover tooltip");

    assert!(
        !rt.elements().iter().any(|e| e.path.ends_with("no-clear/action")),
        "clear_button_label alone must not mount a clear button"
    );

    let copy = find_path(&rt, "copy-only/action");
    assert_eq!(copy.label.as_deref(), Some("Copy"), "clear_button_label does not affect copy_button");
    assert_eq!(copy.help, None);

    // Clearing the field's text hides its clear button; non-empty text brings it back.
    rt.update(|s, tx| { s.default_clear.replace_text(""); tx.instant(); });
    rt.frame(0.0);
    assert!(!rt.elements().iter().any(|e| e.path.ends_with("def/action")), "empty field hides clear button");
    rt.update(|s, tx| { s.default_clear.replace_text("a"); tx.instant(); });
    rt.frame(0.0);
    assert!(rt.elements().iter().any(|e| e.path.ends_with("def/action")), "non-empty field shows clear button");

    // Accessibility tree names the custom button without duplicating help as description.
    let tree = rt.accessibility_json();
    let custom_node = find_a11y(find_a11y(&tree, "custom").unwrap(), "action").unwrap();
    assert_eq!(custom_node["name"], "Clear layer filter");
    assert!(custom_node["description"].is_null(), "matching help must not duplicate description: {custom_node}");

    // Hovering the custom clear button surfaces its tooltip after the hover delay.
    let r = custom.rect;
    rt.pointer_move(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(0.0);
    rt.frame(1.0);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Clear layer filter"));
}

#[test]
fn kit_fields_without_field_menu_suppresses_context_menu_and_keeps_focus() {
    struct S {
        ti: TextEdit,
        ta: TextEdit,
        tf: TextEdit,
        #[cfg(feature = "code-editor")]
        ce: TextEdit,
        normal: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let root = col()
            .padding(8.0)
            .gap(8.0)
            .child(
                TextInput::new(&s.ti)
                    .label("TI")
                    .without_field_menu()
                    .on_edit(|s: &mut S| &mut s.ti)
                    .build(&k)
                    .key("ti"),
            )
            .child(
                TextArea::new(&s.ta)
                    .label("TA")
                    .rows(1)
                    .without_field_menu()
                    .on_edit(|s: &mut S| &mut s.ta)
                    .build(&k)
                    .key("ta"),
            )
            .child(TextField::new("TF", &s.tf).without_field_menu().on_edit(|s: &mut S| &mut s.tf).build(&k).key("tf"));
        #[cfg(feature = "code-editor")]
        let root = root.child(
            crate::CodeEditor::new(&s.ce)
                .label("CE")
                .rows(1)
                .without_field_menu()
                .on_edit(|s: &mut S| &mut s.ce)
                .build(&k)
                .key("ce"),
        );
        root.child(TextInput::new(&s.normal).label("Normal").on_edit(|s: &mut S| &mut s.normal).build(&k).key("normal"))
    }

    let mut rt = Runtime::new(
        S {
            ti: TextEdit::new("one"),
            ta: TextEdit::new("two"),
            tf: TextEdit::new("three"),
            #[cfg(feature = "code-editor")]
            ce: TextEdit::new("four"),
            normal: TextEdit::new("five"),
        },
        view,
        (360.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let keys: &[&str] = &[
        "ti",
        "ta",
        "tf",
        #[cfg(feature = "code-editor")]
        "ce",
    ];
    for &key in keys {
        let r = find(&rt, key).rect;
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] - 10.0);
        rt.pointer_move(x, y);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(1.0 / 60.0);
        let is_focused = match key {
            "ti" => rt.state.ti.focused,
            "ta" => rt.state.ta.focused,
            "tf" => rt.state.tf.focused,
            #[cfg(feature = "code-editor")]
            "ce" => rt.state.ce.focused,
            _ => unreachable!(),
        };
        assert!(is_focused, "{key}: secondary click must focus inner editor");
        assert!(rt.popup_menu().is_none(), "{key}: secondary click must not open field menu");
        rt.key(KeyEvent::from(Key::ContextMenu));
        rt.frame(1.0 / 60.0);
        assert!(rt.popup_menu().is_none(), "{key}: Menu key must not open field menu");
    }

    // Sibling TextInput without `without_field_menu` still opens its context menu.
    let nr = find(&rt, "normal").rect;
    let (nx, ny) = (nr[0] + nr[2] * 0.5, nr[1] + nr[3] * 0.5);
    rt.pointer_move(nx, ny);
    rt.secondary_down(nx, ny);
    rt.secondary_up(nx, ny);
    rt.frame(1.0 / 60.0);
    assert!(rt.popup_menu().is_some(), "normal sibling TextInput still opens its menu");
}

#[test]
fn text_input_and_text_area_forward_line_layouts() {
    let k = Kit::neutral(true);
    let edit = TextEdit::new("line0\nline1");
    let layouts = vec![
        rune::LineLayout { first_line_x: -16.0, wrap_x: 0.0, nowrap: false },
        rune::LineLayout { first_line_x: 0.0, wrap_x: 24.0, nowrap: true },
    ];
    let _ti = TextInput::new(&edit).line_layouts(layouts.clone()).build(&k);
    let _ta = TextArea::new(&edit).line_layouts(layouts).build(&k);
}

#[test]
fn on_input_press_forwards_across_kit_text_fields_and_skips_disabled_and_inert() {
    struct State {
        ti: TextEdit,
        ta: TextEdit,
        tf: TextEdit,
        #[cfg(feature = "code-editor")]
        ce: TextEdit,
        dis_ti: TextEdit,
        dis_ta: TextEdit,
        dis_tf: TextEdit,
        #[cfg(feature = "code-editor")]
        dis_ce: TextEdit,
        inert_ti: TextEdit,
        claim: bool,
        hits: Vec<(&'static str, Option<usize>)>,
    }

    fn seed() -> TextEdit {
        let mut e = TextEdit::new("hello world");
        e.set_selection(6, 11); // "world"
        e
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let claim = s.claim;
        let root = col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(6.0)
            .child(
                TextInput::new(&s.ti)
                    .width(Some(240.0))
                    .on_edit(|s: &mut State| &mut s.ti)
                    .on_input_press(move |s: &mut State, p, _| {
                        s.hits.push(("ti", p.offset()));
                        claim
                    })
                    .build(&k)
                    .key("ti"),
            )
            .child(
                TextArea::new(&s.ta)
                    .width(Some(240.0))
                    .rows(2)
                    .on_edit(|s: &mut State| &mut s.ta)
                    .on_input_press(move |s: &mut State, p, _| {
                        s.hits.push(("ta", p.offset()));
                        claim
                    })
                    .build(&k)
                    .key("ta"),
            )
            .child(
                TextField::new("Name", &s.tf)
                    .hide_label()
                    .on_edit(|s: &mut State| &mut s.tf)
                    .on_input_press(move |s: &mut State, p, _| {
                        s.hits.push(("tf", p.offset()));
                        claim
                    })
                    .build(&k)
                    .key("tf"),
            );
        #[cfg(feature = "code-editor")]
        let root = root.child(
            crate::CodeEditor::new(&s.ce)
                .width(Some(240.0))
                .rows(2)
                .line_numbers(false)
                .on_edit(|s: &mut State| &mut s.ce)
                .on_input_press(move |s: &mut State, p, _| {
                    s.hits.push(("ce", p.offset()));
                    claim
                })
                .build(&k)
                .key("ce"),
        );
        let root = root
            .child(
                TextInput::new(&s.dis_ti)
                    .width(Some(240.0))
                    .disabled(true)
                    .on_edit(|s: &mut State| &mut s.dis_ti)
                    .on_input_press(|s: &mut State, p, _| {
                        s.hits.push(("dis_ti", p.offset()));
                        true
                    })
                    .build(&k)
                    .key("dis_ti"),
            )
            .child(
                TextArea::new(&s.dis_ta)
                    .width(Some(240.0))
                    .rows(1)
                    .disabled(true)
                    .on_edit(|s: &mut State| &mut s.dis_ta)
                    .on_input_press(|s: &mut State, p, _| {
                        s.hits.push(("dis_ta", p.offset()));
                        true
                    })
                    .build(&k)
                    .key("dis_ta"),
            )
            .child(
                TextField::new("Dis", &s.dis_tf)
                    .hide_label()
                    .disabled(true)
                    .on_edit(|s: &mut State| &mut s.dis_tf)
                    .on_input_press(|s: &mut State, p, _| {
                        s.hits.push(("dis_tf", p.offset()));
                        true
                    })
                    .build(&k)
                    .key("dis_tf"),
            );
        #[cfg(feature = "code-editor")]
        let root = root.child(
            crate::CodeEditor::new(&s.dis_ce)
                .width(Some(240.0))
                .rows(1)
                .line_numbers(false)
                .disabled(true)
                .on_edit(|s: &mut State| &mut s.dis_ce)
                .on_input_press(|s: &mut State, p, _| {
                    s.hits.push(("dis_ce", p.offset()));
                    true
                })
                .build(&k)
                .key("dis_ce"),
        );
        root.child(
            col().inert().child(
                TextInput::new(&s.inert_ti)
                    .width(Some(240.0))
                    .on_edit(|s: &mut State| &mut s.inert_ti)
                    .on_input_press(|s: &mut State, p, _| {
                        s.hits.push(("inert_ti", p.offset()));
                        true
                    })
                    .build(&k)
                    .key("inert_ti"),
            ),
        )
    }

    let mut rt = Runtime::new(
        State {
            ti: seed(),
            ta: seed(),
            tf: seed(),
            #[cfg(feature = "code-editor")]
            ce: seed(),
            dis_ti: seed(),
            dis_ta: seed(),
            dis_tf: seed(),
            #[cfg(feature = "code-editor")]
            dis_ce: seed(),
            inert_ti: seed(),
            claim: true,
            hits: Vec::new(),
        },
        view,
        (320.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let input_rect = |rt: &Runtime<State>, suffix: &str| -> [f32; 4] {
        let r = find_path(rt, suffix).rect;
        assert!(r[2] > 0.0 && r[3] > 0.0, "{suffix}: empty rect {r:?}");
        r
    };

    // 1. Returning true fires on_input_press with Some(offset) and preserves selection on all controls.
    let active_targets: &[(&str, &str)] = &[
        ("ti", "/ti/value/input"),
        ("ta", "/ta/input"),
        ("tf", "/tf/wrapper/input"),
        #[cfg(feature = "code-editor")]
        ("ce", "/ce/body/scroll-x/code-pane/input"),
    ];
    for &(tag, suffix) in active_targets {
        let r = input_rect(&rt, suffix);
        let (x, y) = (r[0] + 10.0, r[1] + r[3] * 0.5);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        let last = rt.state.hits.last().copied();
        assert!(matches!(last, Some((t, Some(_))) if t == tag), "{tag}: unexpected hit {last:?}");
    }
    assert_eq!(rt.state.ti.range(), (6, 11));
    assert_eq!(rt.state.ta.range(), (6, 11));
    assert_eq!(rt.state.tf.range(), (6, 11));
    #[cfg(feature = "code-editor")]
    assert_eq!(rt.state.ce.range(), (6, 11));

    // 2. Disabled and inert fields never fire on_input_press.
    rt.state.hits.clear();
    let disabled_targets: &[&str] = &[
        "/dis_ti/value/input",
        "/dis_ta/input",
        "/dis_tf/wrapper/input",
        #[cfg(feature = "code-editor")]
        "/dis_ce/body/scroll-x/code-pane/input",
        "/inert_ti/value/input",
    ];
    for &suffix in disabled_targets {
        let r = input_rect(&rt, suffix);
        let (x, y) = (r[0] + 10.0, r[1] + r[3] * 0.5);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.hits.is_empty(), "disabled/inert must not fire: {:?}", rt.state.hits);

    // 3. Returning false falls through to normal caret placement on TextInput.
    rt.update(|s, _| s.claim = false);
    rt.frame(1.0 / 60.0);
    let r = input_rect(&rt, "/ti/value/input");
    let (x, y) = (r[0] + 18.0, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(
        matches!(rt.state.hits.as_slice(), [("ti", Some(_))]),
        "declined press must still invoke hook: {:?}",
        rt.state.hits
    );
    assert!(rt.state.ti.focused);
    assert_eq!(rt.state.ti.anchor, rt.state.ti.focus, "declined press moves caret");
}

#[test]
fn text_input_and_text_area_forward_multi_caret_click_and_default_off() {
    struct Doc {
        ti: TextEdit,
        ta: TextEdit,
        enabled: bool,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let k = Kit::neutral(true);
        let mut ti = TextInput::new(&s.ti).on_edit(|s: &mut Doc| &mut s.ti);
        let mut ta = TextArea::new(&s.ta).rows(3).on_edit(|s: &mut Doc| &mut s.ta);
        if s.enabled {
            ti = ti.multi_caret_click(true);
            ta = ta.multi_caret_click(rune::MultiCaretClick::Primary);
        }
        col()
            .size(340.0, 200.0)
            .gap(8.0)
            .child(ti.build(&k).key("ti"))
            .child(ta.build(&k).key("ta"))
    }

    let mut rt = Runtime::new(
        Doc {
            ti: TextEdit::new("alpha beta gamma"),
            ta: TextEdit::new("line one\nline two\nline three"),
            enabled: false,
        },
        view,
        (340.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(rune::KeyPlatform::Linux);
    rt.frame(0.0);

    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };
    let click_at = |rt: &mut Runtime<Doc>, suffix: &str, dx: f32, dy: f32, mods: Mods| {
        let r = find_path(rt, suffix).rect;
        let (x, y) = (r[0] + dx, r[1] + dy);
        rt.physical_input(rune::PhysicalInput::Modifiers(mods));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.physical_input(rune::PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0);
    };

    // Default Off on both TextInput and TextArea.
    click_at(&mut rt, "/ti/value/input", 2.0, 10.0, Mods::default());
    click_at(&mut rt, "/ti/value/input", 70.0, 10.0, ctrl);
    assert_eq!(rt.state.ti.carets().len(), 1);
    click_at(&mut rt, "/ta/input", 4.0, 6.0, Mods::default());
    click_at(&mut rt, "/ta/input", 48.0, 42.0, ctrl);
    assert_eq!(rt.state.ta.carets().len(), 1);

    // Enabled via `.multi_caret_click(...)` on both.
    rt.update(|s, _| {
        s.enabled = true;
        s.ti.set_caret(0);
        s.ta.set_caret(0);
    });
    rt.frame(1.0);
    click_at(&mut rt, "/ti/value/input", 70.0, 10.0, ctrl);
    assert_eq!(rt.state.ti.carets().len(), 2);
    click_at(&mut rt, "/ta/input", 48.0, 42.0, ctrl);
    assert_eq!(rt.state.ta.carets().len(), 2);
}

#[test]
fn text_input_on_key_preview_intercepts_before_editor_and_skips_when_disabled() {
    struct PreviewApp {
        active: TextEdit,
        disabled: TextEdit,
        intercepted: Vec<&'static str>,
        submitted: usize,
        bubbled_keys: usize,
    }

    fn view(s: &PreviewApp, _: &mut Cx<PreviewApp>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(320.0, 120.0)
            .gap(8.0)
            .child(
                TextInput::new(&s.active)
                    .label("Active")
                    .on_edit(|s: &mut PreviewApp| &mut s.active)
                    .on_key_preview(|s: &mut PreviewApp, ev, _| match ev.key {
                        Key::Tab => {
                            s.intercepted.push("tab");
                            true
                        }
                        Key::Enter => {
                            s.intercepted.push("enter");
                            true
                        }
                        Key::Escape => {
                            s.intercepted.push("escape");
                            true
                        }
                        _ => false,
                    })
                    .on_key(|s: &mut PreviewApp, _, _| {
                        s.bubbled_keys += 1;
                        false
                    })
                    .on_submit(|s: &mut PreviewApp, _| s.submitted += 1)
                    .build(&k)
                    .key("active"),
            )
            .child(
                TextInput::new(&s.disabled)
                    .label("Disabled")
                    .disabled(true)
                    .on_edit(|s: &mut PreviewApp| &mut s.disabled)
                    .on_key_preview(|s: &mut PreviewApp, _, _| {
                        s.intercepted.push("disabled");
                        true
                    })
                    .build(&k)
                    .key("disabled"),
            )
    }

    let mut active = TextEdit::new("cell");
    active.focused = true;
    let mut rt = Runtime::new(
        PreviewApp {
            active,
            disabled: TextEdit::new("locked"),
            intercepted: Vec::new(),
            submitted: 0,
            bubbled_keys: 0,
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Tab, Enter, and Escape are consumed before focus traversal, on_submit, on_key, and editing.
    rt.key(KeyEvent::from(Key::Tab));
    rt.key(KeyEvent::from(Key::Enter));
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.intercepted, vec!["tab", "enter", "escape"]);
    assert_eq!(rt.state.submitted, 0, "preview-consumed Enter must not fire on_submit");
    assert_eq!(rt.state.bubbled_keys, 0, "preview-consumed keys must not reach on_key");
    assert!(rt.state.active.focused, "preview-consumed Tab must keep focus in the editor");

    // Non-consumed printable text falls through to the inner editor normally.
    rt.key(KeyEvent::from(Key::Text("!".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.active.text, "cell!");

    // Disabled TextInput skips its key_preview handler even if focused state is toggled in model.
    rt.update(|s, _| {
        s.active.focused = false;
        s.disabled.focused = true;
    });
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert!(!rt.state.intercepted.contains(&"disabled"));
}

#[test]
fn text_input_clear_button_follows_icon_button_metrics_and_field_height() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let def = Kit::neutral(false);
        let mut small = Kit::neutral(false);
        let sm = crate::IconButtonMetrics { size: 20.0, radius: 4.0, icon: 12.0 };
        small.metrics.icon_button = Some(crate::BySize { mini: sm, small: sm, regular: sm, large: sm, extra_large: sm });
        let mut big = Kit::neutral(false);
        let lg = crate::IconButtonMetrics { size: 32.0, radius: 6.0, icon: 16.0 };
        big.metrics.icon_button = Some(crate::BySize { mini: lg, small: lg, regular: lg, large: lg, extra_large: lg });
        col()
            .child(TextInput::new(edit).clear_button().build(&def).key("def"))
            .child(TextInput::new(edit).height(24.0).clear_button().build(&def).key("short"))
            .child(TextInput::new(edit).height(24.0).clear_button().build(&small).key("themed"))
            .child(TextInput::new(edit).height(24.0).clear_button().build(&big).key("clamped"))
    }
    let mut rt = Runtime::new(TextEdit::new("cart"), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for (path, expected) in [
        ("def/action", 28.0),
        ("short/action", 24.0),
        ("themed/action", 20.0),
        ("clamped/action", 24.0),
    ] {
        let r = find_path(&rt, path).rect;
        assert_eq!((r[2], r[3]), (expected, expected), "{path}");
    }
}
