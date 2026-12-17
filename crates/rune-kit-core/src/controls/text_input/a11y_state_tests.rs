use rune::{AutoComplete, Cx, El, Env, Ime, Runtime, TextEdit, col, row, text};

use crate::{Button, Kit};

use super::{TextArea, TextInput};

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn editor_node<'a>(tree: &'a rune::rune_json::Value, box_key: &str) -> &'a rune::rune_json::Value {
    let outer = find_a11y(tree, box_key)
        .unwrap_or_else(|| panic!("no accessibility node with key {box_key:?}"));
    find_a11y(outer, "input")
        .unwrap_or_else(|| panic!("no inner `input` accessibility node under {box_key:?}"))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

#[test]
fn text_input_and_text_area_forward_required_to_inner_editor_and_stay_orthogonal() {
    struct App {
        ti_default: TextEdit,
        ti_req: TextEdit,
        ti_false: TextEdit,
        ti_inv: TextEdit,
        ti_ro: TextEdit,
        ti_dis: TextEdit,
        ta_default: TextEdit,
        ta_rows: TextEdit,
        ta_grow: TextEdit,
        ta_max_trail: TextEdit,
        ta_ortho: TextEdit,
        req: bool,
        inv: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(400.0, 600.0)
            .gap(6.0)
            .child(
                TextInput::new(&s.ti_default)
                    .label("Optional Input")
                    .build(&k)
                    .key("ti-default"),
            )
            .child(
                TextInput::new(&s.ti_req)
                    .label("Required Input")
                    .required(s.req)
                    .build(&k)
                    .key("ti-req"),
            )
            .child(
                TextInput::new(&s.ti_false)
                    .label("False Input")
                    .required(false)
                    .build(&k)
                    .key("ti-false"),
            )
            .child(
                TextInput::new(&s.ti_inv)
                    .label("Invalid Required")
                    .required(s.req)
                    .invalid(s.inv)
                    .build(&k)
                    .key("ti-inv"),
            )
            .child(
                TextInput::new(&s.ti_ro)
                    .label("ReadOnly Required")
                    .required(true)
                    .read_only(true)
                    .build(&k)
                    .key("ti-ro"),
            )
            .child(
                TextInput::new(&s.ti_dis)
                    .label("Disabled Required")
                    .required(true)
                    .disabled(true)
                    .build(&k)
                    .key("ti-dis"),
            )
            .child(
                TextArea::new(&s.ta_default)
                    .label("Optional Area")
                    .rows(2)
                    .build(&k)
                    .key("ta-default"),
            )
            .child(
                TextArea::new(&s.ta_rows)
                    .label("Rows Area")
                    .rows(3)
                    .required(s.req)
                    .build(&k)
                    .key("ta-rows"),
            )
            .child(
                TextArea::new(&s.ta_grow)
                    .label("Grow Area")
                    .auto_grow(2, 5)
                    .required(true)
                    .build(&k)
                    .key("ta-grow"),
            )
            .child(
                TextArea::new(&s.ta_max_trail)
                    .label("Max Trail Area")
                    .max_height(100.0)
                    .trailing(Button::new("Send").build(&k))
                    .required(true)
                    .build(&k)
                    .key("ta-max-trail"),
            )
            .child(
                TextArea::new(&s.ta_ortho)
                    .label("Ortho Area")
                    .rows(2)
                    .required(s.req)
                    .invalid(s.inv)
                    .read_only(true)
                    .disabled(true)
                    .build(&k)
                    .key("ta-ortho"),
            )
    }

    let mut rt = Runtime::new(
        App {
            ti_default: TextEdit::default(),
            ti_req: TextEdit::default(),
            ti_false: TextEdit::default(),
            ti_inv: TextEdit::default(),
            ti_ro: TextEdit::default(),
            ti_dis: TextEdit::default(),
            ta_default: TextEdit::default(),
            ta_rows: TextEdit::default(),
            ta_grow: TextEdit::default(),
            ta_max_trail: TextEdit::default(),
            ta_ortho: TextEdit::default(),
            req: true,
            inv: true,
        },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();

    // Unset and `required(false)` omit `"required"`.
    let ti_def = editor_node(&tree, "ti-default");
    assert_eq!(ti_def["role"], "text-input");
    assert!(!has_state(ti_def, "required"));
    assert!(!has_state(editor_node(&tree, "ti-false"), "required"));

    let ta_def = editor_node(&tree, "ta-default");
    assert_eq!(ta_def["role"], "multiline-text-input");
    assert!(!has_state(ta_def, "required"));

    // `required(true)` lands on the inner `key("input")` node, never on the outer textbox wrapper.
    for (box_key, role) in [
        ("ti-req", "text-input"),
        ("ta-rows", "multiline-text-input"),
        ("ta-grow", "multiline-text-input"),
        ("ta-max-trail", "multiline-text-input"),
    ] {
        let outer = find_a11y(&tree, box_key).unwrap();
        assert!(!has_state(outer, "required"), "outer wrapper {box_key} must not carry required");
        let inner = editor_node(&tree, box_key);
        assert_eq!(inner["role"], role);
        assert!(has_state(inner, "required"), "inner editor of {box_key} must expose required");
    }

    // Orthogonality with `invalid`, `read-only`, and `disabled`.
    let ti_inv = editor_node(&tree, "ti-inv");
    assert!(has_state(ti_inv, "required"));
    assert!(has_state(ti_inv, "invalid"));

    let ti_ro = editor_node(&tree, "ti-ro");
    assert!(has_state(ti_ro, "required"));
    assert!(has_state(ti_ro, "read-only"));

    let ti_dis = editor_node(&tree, "ti-dis");
    assert!(has_state(ti_dis, "required"));
    assert!(has_state(ti_dis, "disabled"));

    let ta_ortho = editor_node(&tree, "ta-ortho");
    assert!(has_state(ta_ortho, "required"));
    assert!(has_state(ta_ortho, "invalid"));
    assert!(has_state(ta_ortho, "read-only"));
    assert!(has_state(ta_ortho, "disabled"));

    // Toggling `required(false)` keeps `invalid`, `read-only`, and `disabled` intact.
    rt.update(|s, _| s.req = false);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(!has_state(editor_node(&tree, "ti-req"), "required"));
    assert!(!has_state(editor_node(&tree, "ta-rows"), "required"));
    let ti_inv = editor_node(&tree, "ti-inv");
    assert!(!has_state(ti_inv, "required"));
    assert!(has_state(ti_inv, "invalid"));
    let ta_ortho = editor_node(&tree, "ta-ortho");
    assert!(!has_state(ta_ortho, "required"));
    assert!(has_state(ta_ortho, "invalid"));
    assert!(has_state(ta_ortho, "read-only"));
    assert!(has_state(ta_ortho, "disabled"));

    // Clearing `invalid(false)` while re-enabling `required(true)` preserves `required`.
    rt.update(|s, _| {
        s.req = true;
        s.inv = false;
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let ti_inv = editor_node(&tree, "ti-inv");
    assert!(has_state(ti_inv, "required"));
    assert!(!has_state(ti_inv, "invalid"));
}

#[test]
fn text_area_active_descendant_and_auto_complete_across_modes_and_clearing() {
    struct App {
        plain_rows: TextEdit,
        auto_grow: TextEdit,
        max_trail: TextEdit,
        unset: TextEdit,
        active: Option<String>,
        show_options: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut root = col()
            .size(400.0, 480.0)
            .gap(6.0)
            .child(
                TextArea::new(&s.plain_rows)
                    .label("Rows")
                    .rows(3)
                    .auto_complete(AutoComplete::List)
                    .active_descendant(s.active.as_deref())
                    .build(&k)
                    .key("ta-rows"),
            )
            .child(
                TextArea::new(&s.auto_grow)
                    .label("AutoGrow")
                    .auto_grow(2, 5)
                    .auto_complete(AutoComplete::Inline)
                    .active_descendant(s.active.as_deref())
                    .build(&k)
                    .key("ta-grow"),
            )
            .child(
                TextArea::new(&s.max_trail)
                    .label("MaxTrail")
                    .max_height(100.0)
                    .trailing(Button::new("Send").build(&k))
                    .auto_complete(AutoComplete::Both)
                    .active_descendant(s.active.as_deref())
                    .build(&k)
                    .key("ta-max-trail"),
            )
            .child(
                TextArea::new(&s.unset)
                    .label("Unset")
                    .rows(2)
                    .build(&k)
                    .key("ta-unset"),
            );
        if s.show_options {
            root = root.child(
                col()
                    .key("suggestions")
                    .role("listbox")
                    .label("Suggestions")
                    .child(row().key("opt-1").role("option").label("Alpha").child(text("Alpha")))
                    .child(row().key("opt-2").role("option").label("Beta").child(text("Beta"))),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        App {
            plain_rows: TextEdit::default(),
            auto_grow: TextEdit::default(),
            max_trail: TextEdit::default(),
            unset: TextEdit::default(),
            active: Some("opt-1".to_owned()),
            show_options: true,
        },
        view,
        (400.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let expected_ac = [("ta-rows", "list"), ("ta-grow", "inline"), ("ta-max-trail", "both")];
    for (box_key, ac) in expected_ac {
        let outer = find_a11y(&tree, box_key).unwrap();
        assert!(outer["activeDescendant"].is_null());
        let inner = editor_node(&tree, box_key);
        assert_eq!(inner["role"], "multiline-text-input");
        assert_eq!(inner["autoComplete"], ac);
        assert_eq!(inner["activeDescendant"], "opt-1");
    }
    let unset = editor_node(&tree, "ta-unset");
    assert!(unset["autoComplete"].is_null());
    assert!(unset["activeDescendant"].is_null());

    // Moving highlight to `opt-2` updates all three modes.
    rt.update(|s, _| s.active = Some("opt-2".to_owned()));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    for (box_key, _) in expected_ac {
        assert_eq!(editor_node(&tree, box_key)["activeDescendant"], "opt-2");
    }

    // Clearing with `None` removes `activeDescendant`.
    rt.update(|s, _| s.active = None);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    for (box_key, _) in expected_ac {
        assert!(editor_node(&tree, box_key)["activeDescendant"].is_null());
    }

    // Re-activating then passing `Some("")` clears `activeDescendant`.
    rt.update(|s, _| s.active = Some("opt-1".to_owned()));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(editor_node(&tree, "ta-grow")["activeDescendant"], "opt-1");

    rt.update(|s, _| s.active = Some(String::new()));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    for (box_key, _) in expected_ac {
        assert!(editor_node(&tree, box_key)["activeDescendant"].is_null());
    }

    // Unmounting the referenced option clears `activeDescendant` even while the key is still set.
    rt.update(|s, _| s.active = Some("opt-1".to_owned()));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(editor_node(&tree, "ta-max-trail")["activeDescendant"], "opt-1");

    rt.update(|s, _| s.show_options = false);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    for (box_key, _) in expected_ac {
        assert!(editor_node(&tree, box_key)["activeDescendant"].is_null());
    }
}

#[test]
fn text_area_active_descendant_updates_preserve_selection_caret_and_ime_preedit() {
    struct App {
        draft: TextEdit,
        active: Option<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(360.0, 260.0)
            .gap(6.0)
            .child(
                TextArea::new(&s.draft)
                    .label("Composer")
                    .auto_grow(2, 5)
                    .return_inserts_newline(true)
                    .auto_complete(AutoComplete::List)
                    .active_descendant(s.active.as_deref())
                    .on_edit(|s: &mut App| &mut s.draft)
                    .build(&k)
                    .key("composer"),
            )
            .child(
                col()
                    .key("popup")
                    .role("listbox")
                    .label("Mentions")
                    .child(row().key("opt-1").role("option").label("@alice").child(text("@alice")))
                    .child(row().key("opt-2").role("option").label("@bob").child(text("@bob"))),
            )
    }

    let mut rt = Runtime::new(
        App {
            draft: TextEdit::new("hello world"),
            active: None,
        },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Focus editor and set a non-empty selection.
    rt.update(|s, tx| {
        s.draft.set_selection(2, 7);
        tx.focus("composer", false);
    });
    rt.frame(0.0);
    assert!(rt.state.draft.focused);
    assert_eq!((rt.state.draft.anchor, rt.state.draft.focus), (2, 7));

    // Cycling `active_descendant` must not disturb focus, selection, or text.
    for next in [Some("opt-1"), Some("opt-2"), Some(""), None] {
        rt.update(|s, _| s.active = next.map(str::to_owned));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let inner = editor_node(&tree, "composer");
        match next {
            Some(k) if !k.is_empty() => assert_eq!(inner["activeDescendant"], k),
            _ => assert!(inner["activeDescendant"].is_null()),
        }
        assert!(rt.state.draft.focused);
        assert_eq!((rt.state.draft.anchor, rt.state.draft.focus), (2, 7));
        assert_eq!(rt.state.draft.text, "hello world");
    }

    // Move caret to byte 5 and start an IME preedit composition.
    rt.update(|s, _| s.draft.set_caret(5));
    rt.frame(0.0);
    rt.ime(Ime::Preedit("かん".into(), Some((0, 6)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.focused_preedit(), Some(("かん", Some((0, 6)))));
    assert_eq!(rt.state.draft.preedit(), Some(("かん", Some((0, 6)))));
    assert_eq!((rt.state.draft.anchor, rt.state.draft.focus), (5, 5));

    // Updating `active_descendant` while composing preserves preedit, caret, and focus.
    for next in [Some("opt-1"), Some("opt-2"), None] {
        rt.update(|s, _| s.active = next.map(str::to_owned));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let inner = editor_node(&tree, "composer");
        match next {
            Some(k) => assert_eq!(inner["activeDescendant"], k),
            None => assert!(inner["activeDescendant"].is_null()),
        }
        assert!(rt.state.draft.focused);
        assert_eq!((rt.state.draft.anchor, rt.state.draft.focus), (5, 5));
        assert_eq!(rt.focused_preedit(), Some(("かん", Some((0, 6)))));
        assert_eq!(rt.state.draft.preedit(), Some(("かん", Some((0, 6)))));
    }

    // Committing the IME composition inserts cleanly at the preserved caret.
    rt.ime(Ime::Commit("漢".into()));
    rt.frame(0.0);
    assert!(rt.focused_preedit().is_none());
    assert_eq!(rt.state.draft.text, "hello漢 world");
}
