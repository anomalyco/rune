//! Tests for opt-in web automation mode (`App::web_automation` / `globalThis.RUNE_AUTOMATION`),
//! real `<input>`/`<textarea>` mirror tags, and direct `a11y_value` replacement.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::{Value, json};

use crate::runtime::web_a11y::A11yMirror;
use crate::{App, AppSpec, Cx, El, Env, Runtime, TextEdit, col, el, text, text_input};

fn items_json<S: 'static>(rt: &Runtime<S>) -> Vec<Value> {
    rune_json::parse_owned(&rt.a11y_json()).expect("valid a11y json").into_array().expect("a11y json array")
}

fn find_key<'a>(items: &'a [Value], key: &str) -> &'a Value {
    let suffix = format!("/{key}");
    items
        .iter()
        .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
        .unwrap_or_else(|| panic!("missing item for key {key:?} in {items:?}"))
}

#[test]
fn app_web_automation_builder_defaults_off_and_sets_flag() {
    let default_app = App::new(AppSpec::new("Test", (320.0, 200.0), || (), |_, _| el()));
    assert!(!default_app.web_automation);

    let enabled = App::new(AppSpec::new("Test", (320.0, 200.0), || (), |_, _| el()))
        .web_automation(true);
    assert!(enabled.web_automation);

    let disabled = enabled.web_automation(false);
    assert!(!disabled.web_automation);
}

#[test]
fn automation_mode_mirrors_inputs_as_form_controls_while_focused_and_keeps_passwords_empty() {
    struct Scene {
        search: TextEdit,
        bio: TextEdit,
        secret: TextEdit,
        combo: TextEdit,
        readonly: TextEdit,
        disabled: TextEdit,
        changes: Vec<String>,
    }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        col()
            .size(400.0, 360.0)
            .child(
                text_input(&s.search, crate::tok::type_::BODY)
                    .key("search")
                    .single_line()
                    .label("Search")
                    .role("searchbox")
                    .test_id("search-box")
                    .on_edit(|s: &mut Scene| &mut s.search)
                    .on_input_change(|s: &mut Scene, _| s.changes.push(format!("search:{}", s.search.text)))
                    .size(260.0, 32.0),
            )
            .child(
                text_input(&s.bio, crate::tok::type_::BODY)
                    .key("bio")
                    .label("Bio")
                    .on_edit(|s: &mut Scene| &mut s.bio)
                    .on_input_change(|s: &mut Scene, _| s.changes.push(format!("bio:{}", s.bio.text)))
                    .size(260.0, 64.0),
            )
            .child(
                text_input(&s.secret, crate::tok::type_::BODY)
                    .key("pw")
                    .single_line()
                    .label("Password")
                    .on_edit(|s: &mut Scene| &mut s.secret)
                    .on_input_change(|s: &mut Scene, _| s.changes.push(format!("pw_len:{}", s.secret.text.len())))
                    .size(260.0, 32.0),
            )
            .child(
                text_input(&s.combo, crate::tok::type_::BODY)
                    .key("combo")
                    .single_line()
                    .label("Country")
                    .role("combobox")
                    .on_edit(|s: &mut Scene| &mut s.combo)
                    .size(260.0, 32.0),
            )
            .child(
                text_input(&s.readonly, crate::tok::type_::BODY)
                    .key("ro")
                    .single_line()
                    .label("Token")
                    .read_only(true)
                    .on_edit(|s: &mut Scene| &mut s.readonly)
                    .size(260.0, 32.0),
            )
            .child(
                text_input(&s.disabled, crate::tok::type_::BODY)
                    .key("dis")
                    .single_line()
                    .label("Locked")
                    .disabled(true)
                    .on_edit(|s: &mut Scene| &mut s.disabled)
                    .size(260.0, 32.0),
            )
            .child(
                el().key("save")
                    .role("button")
                    .size(100.0, 32.0)
                    .child(text("Save")),
            )
    }

    let mut rt = Runtime::new(
        Scene {
            search: TextEdit::new("init"),
            bio: TextEdit::new("line 1"),
            secret: TextEdit::new("top-secret").secure(),
            combo: TextEdit::new("NZ"),
            readonly: TextEdit::new("fixed"),
            disabled: TextEdit::new("locked"),
            changes: Vec::new(),
        },
        view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().host.web_automation = true;
    rt.frame(0.0);

    // 1. Mirror emits real <input>/<textarea> tags, syncs non-secure values, and never leaks secrets.
    let raw = rt.a11y_json();
    assert!(!raw.contains("top-secret"), "secret must never appear in mirror JSON: {raw}");
    let items = items_json(&rt);
    let search = find_key(&items, "search");
    let bio = find_key(&items, "bio");
    let pw = find_key(&items, "pw");
    let combo = find_key(&items, "combo");
    let ro = find_key(&items, "ro");
    let dis = find_key(&items, "dis");

    assert_eq!(
        (&search["k"], &search["g"], &search["o"], &search["v"], &search["ti"]),
        (&json!("textbox"), &json!("input"), &json!("searchbox"), &json!("init"), &json!("search-box")),
    );
    assert_eq!(
        (&bio["k"], &bio["g"], &bio["o"], bio.get("ml"), &bio["v"]),
        (&json!("textbox"), &json!("textarea"), &json!("textbox"), Some(&json!(true)), &json!("line 1")),
    );
    assert_eq!(
        (&pw["k"], &pw["g"], &pw["o"], pw.get("sec"), pw.get("v")),
        (&json!("textbox"), &json!("input"), &json!("textbox"), Some(&json!(true)), None),
    );
    assert_eq!(
        (&combo["k"], &combo["g"], &combo["o"], &combo["v"]),
        (&json!("textbox"), &json!("input"), &json!("combobox"), &json!("NZ")),
    );

    // Incremental patch keys match the <input>/<textarea> tags so syncA11yPatch updates and orders them.
    let mut mirror = A11yMirror::default();
    let patch0: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("initial patch")).unwrap();
    let root_order = patch0["o"][""].as_array().expect("root order");
    assert!(root_order.contains(&json!(format!("input:{}", search["p"].as_str().unwrap()))));
    assert!(root_order.contains(&json!(format!("textarea:{}", bio["p"].as_str().unwrap()))));
    assert!(root_order.contains(&json!(format!("input:{}", pw["p"].as_str().unwrap()))));

    // 2. Direct a11y_value on an unfocused field focuses it, replaces TextEdit, fires on_input_change,
    //    and keeps the mirrored <input> mounted with the updated value while focused.
    let search_path = search["p"].as_str().unwrap().to_owned();
    assert!(rt.core_mut().web_a11y_action(&json!({ "kind": "a11y_value", "path": &search_path, "text": "hello world" })));
    rt.frame(0.0);
    assert!(rt.state.search.focused, "a11y_value must focus the target field");
    assert_eq!(rt.state.search.text, "hello world");
    assert_eq!(rt.state.changes, ["search:hello world"]);

    let after_fill = items_json(&rt);
    let search_focused = find_key(&after_fill, "search");
    assert_eq!(search_focused["v"], json!("hello world"), "focused textbox stays in mirror with synced value");
    assert_eq!(search_focused["g"], json!("input"));

    // Clearing to empty string also works via a11y_value.
    assert!(rt.core_mut().web_a11y_action(&json!({ "kind": "a11y_value", "path": search_path, "text": "" })));
    rt.frame(0.0);
    assert_eq!(rt.state.search.text, "");

    // 3. Multiline textarea fill preserves newlines.
    let bio_path = bio["p"].as_str().unwrap().to_owned();
    assert!(rt.core_mut().web_a11y_action(&json!({ "kind": "a11y_value", "path": bio_path, "text": "first\nsecond" })));
    rt.frame(0.0);
    assert!(rt.state.bio.focused);
    assert_eq!(rt.state.bio.text, "first\nsecond");
    assert_eq!(find_key(&items_json(&rt), "bio")["v"], json!("first\nsecond"));

    // 4. Password fill updates the model while keeping DOM mirror value empty.
    let pw_path = pw["p"].as_str().unwrap().to_owned();
    assert!(rt.core_mut().web_a11y_action(&json!({ "kind": "a11y_value", "path": pw_path, "text": "new-pass" })));
    rt.frame(0.0);
    assert!(rt.state.secret.focused);
    assert_eq!(rt.state.secret.text, "new-pass");
    let pw_raw = rt.a11y_json();
    assert!(!pw_raw.contains("new-pass"), "updated secret must not appear in mirror JSON: {pw_raw}");
    assert_eq!(find_key(&items_json(&rt), "pw").get("v"), None);

    // 5. Read-only and disabled fields reject a11y_value without mutating state.
    assert!(!rt.core_mut().web_a11y_action(&json!({ "kind": "a11y_value", "path": &ro["p"], "text": "hacked" })));
    assert!(!rt.core_mut().web_a11y_action(&json!({ "kind": "a11y_value", "path": &dis["p"], "text": "hacked" })));
    rt.frame(0.0);
    assert_eq!(rt.state.readonly.text, "fixed");
    assert_eq!(rt.state.disabled.text, "locked");
}

#[test]
fn automation_combobox_keeps_html_placeholder_without_aria_textbox_attributes() {
    use crate::Color;

    struct Scene {
        search: TextEdit,
        combo: TextEdit,
    }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let ph = Color::WHITE;
        col().size(360.0, 160.0)
            .child(
                text_input(&s.search, crate::tok::type_::BODY)
                    .key("search").single_line().role("searchbox").label("Search")
                    .placeholder("Find...", ph).on_edit(|s: &mut Scene| &mut s.search).size(240.0, 32.0),
            )
            .child(
                text_input(&s.combo, crate::tok::type_::BODY)
                    .key("combo").role("combobox").label("Country")
                    .placeholder("Pick country", ph).on_edit(|s: &mut Scene| &mut s.combo).size(240.0, 48.0),
            )
    }

    let mut rt = Runtime::new(
        Scene { search: TextEdit::new(""), combo: TextEdit::new("NZ") },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().host.web_automation = true;
    rt.frame(0.0);
    let items = items_json(&rt);
    let search = find_key(&items, "search");
    let combo = find_key(&items, "combo");
    assert_eq!((&search["g"], &search["o"], search.get("ph"), search.get("iph")),
        (&json!("input"), &json!("searchbox"), Some(&json!("Find...")), None));
    assert_eq!((&combo["g"], &combo["o"], combo.get("ml"), combo.get("ph"), combo.get("iph")),
        (&json!("input"), &json!("combobox"), None, None, Some(&json!("Pick country"))));
}

#[test]
fn combobox_input_omits_textbox_only_aria_attributes() {
    use crate::{Color, TextEdit, text_input};

    struct State {
        bio: TextEdit,
        search: TextEdit,
        combo: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ph = Color::WHITE;
        crate::col().size(400.0, 260.0)
            .child(
                text_input(&s.bio, crate::tok::type_::BODY)
                    .key("bio").label("Bio").placeholder("Write bio", ph).size(240.0, 64.0)
                    .on_edit(|s: &mut State| &mut s.bio),
            )
            .child(
                text_input(&s.search, crate::tok::type_::BODY)
                    .key("search").single_line().role("searchbox").label("Search")
                    .placeholder("Find", ph).size(240.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.search),
            )
            .child(
                text_input(&s.combo, crate::tok::type_::BODY)
                    .key("combo").role("combobox").label("Country")
                    .placeholder("Pick", ph).size(240.0, 48.0)
                    .on_edit(|s: &mut State| &mut s.combo),
            )
    }

    let state = State { bio: TextEdit::default(), search: TextEdit::default(), combo: TextEdit::default() };
    let mut rt = Runtime::new(state, view, (400.0, 260.0), Env::default());
    rt.frame(0.0);
    let items = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let bio = items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/bio"))).expect("bio");
    let search = items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/search"))).expect("search");
    let combo = items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/combo"))).expect("combo");

    assert_eq!((&bio["o"], bio.get("ml"), bio.get("ph")), (&json!("textbox"), Some(&json!(true)), Some(&json!("Write bio"))));
    assert_eq!((&search["o"], search.get("ml"), search.get("ph")), (&json!("searchbox"), None, Some(&json!("Find"))));
    assert_eq!((&combo["o"], combo.get("ml"), combo.get("ph"), combo.get("iph")), (&json!("combobox"), None, None, None));

    let mut mirror = A11yMirror::default();
    let _ = rt.core().web_a11y_patch(&mut mirror);
    let combo_path = combo["p"].as_str().expect("combo path");
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": combo_path})));
    rt.frame(0.0);
    let combo_focus: rune_json::Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("combobox focus proxy")).unwrap();
    assert_eq!(
        (&combo_focus["o"], combo_focus.get("ml"), combo_focus.get("ph"), combo_focus.get("iph")),
        (&json!("combobox"), None, None, None),
    );

    let search_path = search["p"].as_str().expect("search path");
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": search_path})));
    rt.frame(0.0);
    let search_focus: rune_json::Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("searchbox focus proxy")).unwrap();
    assert_eq!((&search_focus["o"], search_focus.get("ml"), search_focus.get("ph")), (&json!("textbox"), None, Some(&json!("Find"))));
}
