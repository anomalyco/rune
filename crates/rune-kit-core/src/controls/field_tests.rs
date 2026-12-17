use rune::{Cx, El, Env, Runtime, TextEdit, col, row, text_input};
use rune::rune_json::Value;

use crate::{
    Button, Checkbox, Combobox, ComboboxOption, ComboboxState, Field, Kit, NumberField,
    NumberFieldState, Select, SelectOption, Switch, TextArea, TextInput,
};

fn find_under<'a>(
    els: &'a [rune::runtime::ElementInfo],
    root_key: &str,
    child_key: &str,
) -> Option<&'a rune::runtime::ElementInfo> {
    let root = els.iter().find(|e| e.key.as_deref() == Some(root_key))?;
    let prefix = format!("{}/", root.path);
    els.iter().find(|e| e.path.starts_with(&prefix) && e.key.as_deref() == Some(child_key))
}

fn by_key<'a>(
    els: &'a [rune::runtime::ElementInfo],
    key: &str,
) -> &'a rune::runtime::ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

#[test]
fn error_renders_in_danger_color_and_medium_weight_in_place_of_suffix_light_and_dark() {
    for (name, kit) in [
        ("neutral-light", Kit::neutral(false)),
        ("neutral-dark", Kit::neutral(true)),
        ("contrast-light", Kit::neutral(false).increased_contrast()),
        ("contrast-dark", Kit::neutral(true).increased_contrast()),
    ] {
        assert_ne!(
            kit.c.danger.fg, kit.c.text_muted,
            "{name}: danger.fg must differ from text_muted"
        );
        let dark = kit.dark;
        let expected_muted = kit.c.text_muted;
        let expected_danger = kit.c.danger.fg;
        let expected_help_style = kit.ty.small.lh(11.0);
        let expected_err_style = kit.ty.small_medium.lh(11.0);

        let mut rt = Runtime::new(
            kit,
            |k: &Kit, _: &mut Cx<Kit>| {
                let edit = TextEdit::default();
                col()
                    .w(360.0)
                    .gap(12.0)
                    .child(
                        Field::new()
                            .label("Token")
                            .prefix("From account settings")
                            .control(TextInput::new(&edit).label("Token").width(None).build(k))
                            .suffix("Stored in your system keychain.")
                            .build(k)
                            .key("help-field"),
                    )
                    .child(
                        Field::new()
                            .label("Password")
                            .prefix("At least 12 characters")
                            .control(
                                TextInput::new(&edit)
                                    .label("Password")
                                    .width(None)
                                    .invalid(true)
                                    .build(k),
                            )
                            .suffix("Stored in your system keychain.")
                            .error("Password is required")
                            .build(k)
                            .key("err-after-suffix"),
                    )
                    .child(
                        Field::new()
                            .label("Host")
                            .control(TextInput::new(&edit).label("Host").width(None).build(k))
                            .error("Host is unreachable")
                            .suffix("Hostname or IP")
                            .build(k)
                            .key("err-before-suffix"),
                    )
            },
            (480.0, 480.0),
            Env::new(dark, 1.0),
        );
        rt.frame(0.0);
        let els = rt.elements();

        let help_prefix = find_under(&els, "help-field", "prefix").expect("help prefix");
        let help_suffix = find_under(&els, "help-field", "suffix").expect("help suffix");
        assert!(find_under(&els, "help-field", "error").is_none());
        assert_eq!(help_prefix.text_color, Some(expected_muted), "{name}: prefix color");
        assert_eq!(help_suffix.text_color, Some(expected_muted), "{name}: suffix color");
        assert_eq!(
            help_suffix.text_style.as_ref().map(|s| (s.size, s.weight, s.line_height)),
            Some((expected_help_style.size, expected_help_style.weight, 11.0)),
            "{name}: suffix typography"
        );

        let err_prefix = find_under(&els, "err-after-suffix", "prefix").expect("err prefix kept");
        assert_eq!(err_prefix.text_color, Some(expected_muted), "{name}: prefix stays muted");
        assert!(
            find_under(&els, "err-after-suffix", "suffix").is_none(),
            "{name}: suffix must be replaced when error is set"
        );
        let err = find_under(&els, "err-after-suffix", "error").expect("error element");
        assert_eq!(err.text.as_deref(), Some("Password is required"));
        assert_eq!(err.text_color, Some(expected_danger), "{name}: error color");
        assert_ne!(err.text_color, help_suffix.text_color, "{name}: distinct error vs help color");
        assert_eq!(
            err.text_style.as_ref().map(|s| (s.size, s.weight, s.line_height)),
            Some((expected_err_style.size, expected_err_style.weight, 11.0)),
            "{name}: error typography uses small_medium at 11 pt line height"
        );
        assert!(
            expected_err_style.weight > expected_help_style.weight,
            "{name}: error weight exceeds help text weight"
        );
        assert!(err.wrap, "{name}: error wraps");
        assert!(
            (err.rect[3] - help_suffix.rect[3]).abs() < 0.5,
            "{name}: single-line error ({:?}) keeps suffix height ({:?}) with no layout shift",
            err.rect,
            help_suffix.rect
        );

        assert!(
            find_under(&els, "err-before-suffix", "suffix").is_none(),
            "{name}: error replaces suffix regardless of call order"
        );
        let err2 = find_under(&els, "err-before-suffix", "error").expect("err2");
        assert_eq!(err2.text.as_deref(), Some("Host is unreachable"));
        assert_eq!(err2.text_color, Some(expected_danger));
    }
}

#[test]
fn error_opt_and_blank_strings_fall_back_to_suffix_cleanly() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(false);
        let edit = TextEdit::default();
        col()
            .w(320.0)
            .gap(8.0)
            .child(
                Field::new()
                    .label("Empty")
                    .control(TextInput::new(&edit).label("Empty").width(None).build(&k))
                    .suffix("Help empty")
                    .error("")
                    .build(&k)
                    .key("empty"),
            )
            .child(
                Field::new()
                    .label("Spaces")
                    .control(TextInput::new(&edit).label("Spaces").width(None).build(&k))
                    .suffix("Help spaces")
                    .error("   \t  ")
                    .build(&k)
                    .key("spaces"),
            )
            .child(
                Field::new()
                    .label("Cleared")
                    .control(TextInput::new(&edit).label("Cleared").width(None).build(&k))
                    .suffix("Help cleared")
                    .error("Initial error")
                    .error_opt(None::<&str>)
                    .build(&k)
                    .key("cleared"),
            )
            .child(
                Field::new()
                    .label("SomeOpt")
                    .control(TextInput::new(&edit).label("SomeOpt").width(None).build(&k))
                    .suffix("Help opt")
                    .error_opt(Some("From option"))
                    .build(&k)
                    .key("some-opt"),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let tree = rt.accessibility_json();

    for (key, help) in [
        ("empty", "Help empty"),
        ("spaces", "Help spaces"),
        ("cleared", "Help cleared"),
    ] {
        let suffix = find_under(&els, key, "suffix").expect("suffix stays visible");
        assert_eq!(suffix.text.as_deref(), Some(help), "{key}");
        assert!(find_under(&els, key, "error").is_none(), "{key}: no error el");
        let grp = find_a11y(&tree, key).expect("group node");
        assert_eq!(grp["description"].as_str(), Some(help), "{key}: group desc");
        assert!(find_a11y(grp, "error").is_none(), "{key}: no assertive node");
        let input = find_a11y(grp, "input").expect("input node");
        assert!(input["description"].is_null(), "{key}: no description on input");
    }

    let some_opt = find_a11y(&tree, "some-opt").expect("some-opt group");
    assert!(find_under(&els, "some-opt", "suffix").is_none());
    let err_node = find_a11y(some_opt, "error").expect("live error node");
    assert_eq!(err_node["role"], "label");
    assert_eq!(err_node["name"], "From option");
    assert!(has_state(err_node, "live-assertive"));
    let input = find_a11y(some_opt, "input").expect("some-opt input");
    assert_eq!(input["description"].as_str(), Some("From option"));
}

#[test]
fn error_announces_assertively_and_attaches_to_control_across_transitions() {
    struct State {
        edit: TextEdit,
        error: Option<String>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        Field::new()
            .label("Password")
            .prefix("At least 12 characters")
            .control(
                TextInput::new(&s.edit)
                    .label("Password")
                    .width(None)
                    .secure()
                    .invalid(s.error.is_some())
                    .build(&k)
                    .key("ctrl-box"),
            )
            .suffix("Stored in your system keychain.")
            .error_opt(s.error.as_deref())
            .build(&k)
            .key("pw-field")
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::default(), error: None },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. No error: suffix on group, no live region, no input description.
    let tree = rt.accessibility_json();
    let grp = find_a11y(&tree, "pw-field").expect("group");
    assert_eq!(
        grp["description"].as_str(),
        Some("At least 12 characters. Stored in your system keychain.")
    );
    assert!(find_a11y(grp, "error").is_none());
    let input = find_a11y(grp, "input").expect("input");
    assert!(input["description"].is_null());
    assert!(!has_state(input, "invalid"));

    // 2. Error appears: assertive live region, attached to inner input (not wrapper), suffix hidden.
    rt.update(|s, _| s.error = Some("Password is required".into()));
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let grp = find_a11y(&tree, "pw-field").expect("group");
    assert_eq!(
        grp["description"].as_str(),
        Some("At least 12 characters"),
        "group keeps prefix, drops hidden suffix, and does not duplicate control error"
    );
    let wrapper = find_a11y(grp, "ctrl-box").expect("textbox wrapper");
    assert!(wrapper["description"].is_null(), "description must not land on textbox wrapper");
    let input = find_a11y(grp, "input").expect("input");
    assert_eq!(input["description"].as_str(), Some("Password is required"));
    assert!(has_state(input, "invalid"));
    let err = find_a11y(grp, "error").expect("error live region");
    assert_eq!(err["role"], "label");
    assert_eq!(err["name"], "Password is required");
    assert!(has_state(err, "live-assertive"));

    // Web accessibility mirror carries the description on the inner textbox and the live error.
    let mirror: Vec<Value> = rune::rune_json::parse_owned(&rt.a11y_json()).expect("valid web mirror json").into_array().expect("json array");
    assert!(
        mirror.iter().any(|n| n["t"] == "Password" && n["d"] == "Password is required"),
        "web mirror attaches error description to password textbox: {mirror:?}"
    );

    // 3. Error clears: suffix and group description restored, live region and input desc removed.
    rt.update(|s, _| s.error = None);
    rt.frame(2.0 / 60.0);
    let tree = rt.accessibility_json();
    let grp = find_a11y(&tree, "pw-field").expect("group");
    assert_eq!(
        grp["description"].as_str(),
        Some("At least 12 characters. Stored in your system keychain.")
    );
    assert!(find_a11y(grp, "error").is_none());
    let input = find_a11y(grp, "input").expect("input");
    assert!(input["description"].is_null());
    assert!(!has_state(input, "invalid"));
}

#[test]
fn error_attaches_and_joins_descriptions_across_control_types() {
    struct State {
        edit: TextEdit,
        num: NumberFieldState,
        combo: ComboboxState,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(false);
        let mut layer = Vec::new();
        let sel_opts = [SelectOption::new("us", "US"), SelectOption::new("eu", "EU")];
        let combo_opts = [ComboboxOption::new("fast", "Fast")];
        col()
            .w(360.0)
            .gap(8.0)
            // Existing description without terminal punctuation -> ". "
            .child(
                Field::new()
                    .label("Slug")
                    .control(
                        TextInput::new(&s.edit)
                            .label("Slug")
                            .description("Lowercase letters only")
                            .clear_button()
                            .width(None)
                            .build(&k)
                            .key("slug-box"),
                    )
                    .error("Already in use")
                    .build(&k)
                    .key("f-slug"),
            )
            // Existing description ending in period -> " "
            .child(
                Field::new()
                    .label("Path")
                    .control(
                        TextInput::new(&s.edit)
                            .label("Path")
                            .description("Must be relative.")
                            .width(None)
                            .build(&k),
                    )
                    .error("Starts with /")
                    .build(&k)
                    .key("f-path"),
            )
            // Identical description -> not doubled
            .child(
                Field::new()
                    .label("Dup")
                    .control(
                        TextInput::new(&s.edit)
                            .label("Dup")
                            .description("Required")
                            .width(None)
                            .build(&k),
                    )
                    .error("Required")
                    .build(&k)
                    .key("f-dup"),
            )
            // Disabled TextInput still receives error description and does not gain implicit invalid
            .child(
                Field::new()
                    .label("Disabled")
                    .control(
                        TextInput::new(&s.edit)
                            .label("Disabled")
                            .disabled(true)
                            .width(None)
                            .build(&k),
                    )
                    .error("Locked value")
                    .build(&k)
                    .key("f-disabled"),
            )
            // TextArea with auto_grow, scroll_bar, and trailing button
            .child(
                Field::new()
                    .label("Notes")
                    .control(
                        TextArea::new(&s.edit)
                            .label("Notes")
                            .description("Markdown supported")
                            .auto_grow(1, 3)
                            .scroll_bar(true)
                            .trailing(Button::new("Send").build(&k).key("send"))
                            .width(None)
                            .build(&k)
                            .key("notes-box"),
                    )
                    .error("Too long")
                    .build(&k)
                    .key("f-notes"),
            )
            // NumberField
            .child(
                Field::new()
                    .label("Port")
                    .control(
                        NumberField::new(&s.num)
                            .label("Port")
                            .width(None)
                            .build(&k)
                            .key("port-box"),
                    )
                    .error("Must be 1-65535")
                    .build(&k)
                    .key("f-port"),
            )
            // Select (direct combobox root)
            .child(
                Field::new()
                    .label("Region")
                    .control(
                        Select::options("region", &sel_opts)
                            .label("Region")
                            .build(&k, &mut layer),
                    )
                    .error("Pick a region")
                    .build(&k)
                    .key("f-select"),
            )
            // Combobox (anchor row wrapping combobox trigger)
            .child(
                Field::new()
                    .label("Model")
                    .control(
                        Combobox::new("model", &s.combo, &combo_opts, |s: &mut State| &mut s.combo)
                            .label("Model")
                            .build(&k, &mut layer),
                    )
                    .error("Choose a model")
                    .build(&k)
                    .key("f-combo"),
            )
            // Switch and Checkbox with existing descriptions
            .child(
                Field::new()
                    .label("Alerts")
                    .control(
                        Switch::new(false)
                            .label("Alerts")
                            .description("Email notifications")
                            .build(&k)
                            .key("sw"),
                    )
                    .error("Enable to continue")
                    .build(&k)
                    .key("f-switch"),
            )
            .child(
                Field::new()
                    .label("Terms")
                    .control(
                        Checkbox::new(false)
                            .label("Accept terms")
                            .description("Updated today!")
                            .build(&k)
                            .key("cb"),
                    )
                    .error("Must accept")
                    .build(&k)
                    .key("f-check"),
            )
            // Raw text_input directly without wrapper
            .child(
                Field::new()
                    .label("Raw")
                    .control(text_input(&s.edit, k.ty.ui_compact).key("raw-in").label("Raw"))
                    .error("Raw error")
                    .build(&k)
                    .key("f-raw"),
            )
            // Field with no control falls back to group description
            .child(
                Field::new()
                    .label("Summary")
                    .prefix("Review inputs")
                    .error("Fix highlighted fields")
                    .build(&k)
                    .key("f-empty"),
            )
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::default(),
            num: NumberFieldState::new(Some(80.0)),
            combo: ComboboxState::default(),
        },
        view,
        (480.0, 1400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();

    let slug = find_a11y(&tree, "f-slug").expect("f-slug");
    assert!(find_a11y(slug, "slug-box").expect("slug-box")["description"].is_null());
    assert_eq!(
        find_a11y(slug, "input").expect("slug input")["description"].as_str(),
        Some("Lowercase letters only. Already in use")
    );
    assert!(!has_state(find_a11y(slug, "input").expect("slug input"), "invalid"));

    assert_eq!(
        find_a11y(find_a11y(&tree, "f-path").expect("f-path"), "input").expect("path input")
            ["description"]
            .as_str(),
        Some("Must be relative. Starts with /")
    );

    assert_eq!(
        find_a11y(find_a11y(&tree, "f-dup").expect("f-dup"), "input").expect("dup input")
            ["description"]
            .as_str(),
        Some("Required")
    );

    let dis_in =
        find_a11y(find_a11y(&tree, "f-disabled").expect("f-disabled"), "input").expect("dis in");
    assert_eq!(dis_in["description"].as_str(), Some("Locked value"));
    assert!(has_state(dis_in, "disabled"));
    assert!(!has_state(dis_in, "invalid"));

    let notes = find_a11y(&tree, "f-notes").expect("f-notes");
    assert!(find_a11y(notes, "notes-box").expect("notes-box")["description"].is_null());
    assert_eq!(
        find_a11y(notes, "input").expect("notes input")["description"].as_str(),
        Some("Markdown supported. Too long")
    );
    assert!(find_a11y(notes, "send").expect("send btn")["description"].is_null());

    let port = find_a11y(&tree, "f-port").expect("f-port");
    assert!(find_a11y(port, "port-box").expect("port-box")["description"].is_null());
    assert_eq!(
        find_a11y(port, "input").expect("port input")["description"].as_str(),
        Some("Must be 1-65535")
    );

    let sel = find_a11y(&tree, "f-select").expect("f-select");
    assert_eq!(
        find_a11y(sel, "region-trigger").expect("region-trigger")["description"].as_str(),
        Some("Pick a region")
    );

    let combo = find_a11y(&tree, "f-combo").expect("f-combo");
    assert!(find_a11y(combo, "model-trigger").expect("model-trigger")["description"].is_null());
    assert_eq!(
        find_a11y(combo, "model-value-trigger").expect("model-value-trigger")["description"]
            .as_str(),
        Some("Choose a model")
    );

    assert_eq!(
        find_a11y(find_a11y(&tree, "f-switch").expect("f-switch"), "sw").expect("sw")["description"]
            .as_str(),
        Some("Email notifications. Enable to continue")
    );
    assert_eq!(
        find_a11y(find_a11y(&tree, "f-check").expect("f-check"), "cb").expect("cb")["description"]
            .as_str(),
        Some("Updated today! Must accept")
    );
    assert_eq!(
        find_a11y(find_a11y(&tree, "f-raw").expect("f-raw"), "raw-in").expect("raw-in")
            ["description"]
            .as_str(),
        Some("Raw error")
    );

    let empty = find_a11y(&tree, "f-empty").expect("f-empty");
    assert_eq!(empty["description"].as_str(), Some("Review inputs. Fix highlighted fields"));
    assert!(has_state(find_a11y(empty, "error").expect("empty err"), "live-assertive"));
}

#[test]
fn long_error_wraps_inside_narrow_container() {
    const SHORT: &str = "Required.";
    const LONG: &str = "This validation message explains how to fix the field value in enough detail that it must wrap across multiple lines inside a narrow column.";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let edit = TextEdit::default();
        let mk = |msg: &'static str, tag: &str| {
            col().key(format!("box-{tag}")).w(240.0).child(
                Field::new()
                    .label("Host")
                    .control(
                        TextInput::new(&edit)
                            .label("Host")
                            .width(None)
                            .invalid(true)
                            .build(&k)
                            .key("ctrl"),
                    )
                    .suffix("Hidden help text.")
                    .error(msg)
                    .build(&k)
                    .key(format!("field-{tag}")),
            )
        };
        row().gap(16.0).child(mk(SHORT, "short")).child(mk(LONG, "long"))
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();

    let box_long = by_key(&els, "box-long").rect;
    let sc = by_key(&els, "field-short").rect;
    let lc = by_key(&els, "field-long").rect;
    let se = find_under(&els, "field-short", "error").expect("short error").rect;
    let le = find_under(&els, "field-long", "error").expect("long error").rect;
    let ctrl = find_under(&els, "field-long", "ctrl").expect("long ctrl").rect;

    assert!((se[3] - 11.0).abs() < 0.5, "short error stays single-line: {se:?}");
    assert!(
        le[0] >= box_long[0] - 0.5 && le[0] + le[2] <= box_long[0] + box_long[2] + 0.5,
        "long error {le:?} overflows {box_long:?}"
    );
    assert!(le[3] >= se[3] * 2.0 - 0.5, "long error wraps onto multiple lines: {le:?}");
    assert!(ctrl[1] + ctrl[3] <= le[1] + 0.5, "control {ctrl:?} overlaps error {le:?}");
    assert!(le[1] + le[3] <= lc[1] + lc[3] + 0.5, "field {lc:?} encloses wrapped error {le:?}");
    assert!(lc[3] > sc[3] + se[3] - 0.5, "field grows for wrapped error: {lc:?} vs {sc:?}");
}
