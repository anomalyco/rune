use rune::accesskit::{Action, ActionData};
use rune::{AutoComplete, Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, text};

use super::*;

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn style() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(16.0)
}

#[test]
fn join_description_handles_punctuation_and_empty_inputs() {
    assert_eq!(join_description(None, None), None);
    assert_eq!(join_description(Some(""), Some("")), None);
    assert_eq!(join_description(Some("Letters only"), None).as_deref(), Some("Letters only"));
    assert_eq!(join_description(None, Some("Required")).as_deref(), Some("Required"));
    assert_eq!(
        join_description(Some("Letters only"), Some("Required")).as_deref(),
        Some("Letters only. Required")
    );
    assert_eq!(
        join_description(Some("Letters only."), Some("Required")).as_deref(),
        Some("Letters only. Required")
    );
    assert_eq!(
        join_description(Some("Careful!"), Some("Too short")).as_deref(),
        Some("Careful! Too short")
    );
    assert_eq!(
        join_description(Some("Ready?"), Some("Fill in")).as_deref(),
        Some("Ready? Fill in")
    );
}

#[test]
fn headless_text_field_aria_roles_states_and_handlers() {
    struct App {
        search: TextEdit,
        notes: TextEdit,
        err_field: TextEdit,
        ro_field: TextEdit,
        off_field: TextEdit,
        changes: usize,
        submits: usize,
        off_changes: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let search = TextField::input(&s.search, style())
            .key("search")
            .placeholder("Search files", Color::WHITE)
            .auto_complete(AutoComplete::List)
            .active_descendant(Some("opt-0"))
            .invalid(true)
            .on_edit(|s: &mut App| &mut s.search)
            .on_change(|s: &mut App, _| s.changes += 1)
            .on_submit(|s: &mut App, _| s.submits += 1)
            .build()
            .size(200.0, 24.0);

        let notes = TextField::area(&s.notes, style())
            .key("notes")
            .label("Notes")
            .description("Markdown supported")
            .on_edit(|s: &mut App| &mut s.notes)
            .build()
            .size(200.0, 60.0);

        // Error without explicit `.invalid(true)` populates description only (matches rune-kit::TextField).
        let err_input = TextField::input(&s.err_field, style())
            .key("err-input")
            .label("Username")
            .description("Lowercase only")
            .error("Name is taken")
            .on_edit(|s: &mut App| &mut s.err_field)
            .build()
            .size(200.0, 24.0);
        let err_msg = TextField::error_live_region(text("Name is taken").key("err-msg"));

        let ro = TextField::input(&s.ro_field, style())
            .key("ro")
            .label("Endpoint")
            .read_only(true)
            .on_edit(|s: &mut App| &mut s.ro_field)
            .build()
            .size(200.0, 24.0);

        let mut off_edits = EditActs::new();
        off_edits.visual(|e| e.max_len(4));
        off_edits.edit(|s: &mut App| &mut s.off_field);
        off_edits.change(|s: &mut App, _| s.off_changes += 1);
        let off = TextField::input(&s.off_field, style())
            .key("off")
            .label("Disabled field")
            .disabled(true)
            .with_edits(off_edits)
            .build()
            .size(200.0, 24.0);

        let grouped = FieldGroup::new(col().key("group").child(ro))
            .label("API settings")
            .description("Read from environment")
            .description("Contact admin to change")
            .build();

        col()
            .size(300.0, 300.0)
            .child(TextField::textbox_container(col().key("search-box").child(search)))
            .child(notes)
            .child(err_input)
            .child(err_msg)
            .child(grouped)
            .child(off)
    }

    let mut rt = Runtime::new(
        App {
            search: TextEdit::default(),
            notes: TextEdit::default(),
            err_field: TextEdit::default(),
            ro_field: TextEdit::new("https://api.example.com"),
            off_field: TextEdit::new("lock"),
            changes: 0,
            submits: 0,
            off_changes: 0,
        },
        view,
        (300.0, 300.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let search = find_a11y(&tree, "search").unwrap();
    assert_eq!(search["role"], "text-input");
    assert_eq!(search["name"], "Search files");
    assert_eq!(search["placeholder"], "Search files");
    assert!(has_state(search, "invalid"));

    let notes = find_a11y(&tree, "notes").unwrap();
    assert_eq!(notes["role"], "multiline-text-input");
    assert_eq!(notes["name"], "Notes");
    assert_eq!(notes["description"], "Markdown supported");

    let err_input = find_a11y(&tree, "err-input").unwrap();
    assert_eq!(err_input["name"], "Username");
    assert_eq!(err_input["description"], "Lowercase only. Name is taken");
    assert!(!has_state(err_input, "invalid"));
    assert!(has_state(find_a11y(&tree, "err-msg").unwrap(), "live-assertive"));

    let group = find_a11y(&tree, "group").unwrap();
    assert_eq!(group["role"], "group");
    assert_eq!(group["name"], "API settings");
    assert_eq!(group["description"], "Read from environment. Contact admin to change");

    let ro = find_a11y(&tree, "ro").unwrap();
    assert!(has_state(ro, "read-only"));

    let off = find_a11y(&tree, "off").unwrap();
    assert!(has_state(off, "disabled"));

    // Interactive SetValue + Enter submit on enabled input.
    assert!(rt.accessibility_action("search", Action::SetValue, Some(ActionData::Value("hello".into()))));
    rt.frame(0.0);
    assert_eq!(rt.state.search.text, "hello");
    assert!(rt.state.changes >= 1);

    assert!(rt.accessibility_action("search", Action::Focus, None));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.submits, 1);

    // Read-only accepts focus but refuses typing.
    assert!(rt.accessibility_action("ro", Action::Focus, None));
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.ro_field.text, "https://api.example.com");

    // Disabled drops handlers and rejects SetValue.
    assert!(!rt.accessibility_action("off", Action::SetValue, Some(ActionData::Value("nope".into()))));
    rt.frame(0.0);
    assert_eq!(rt.state.off_field.text, "lock");
    assert_eq!(rt.state.off_changes, 0);
}

#[test]
fn return_inserts_newline_survives_with_edits_and_preserves_model_default() {
    struct App {
        ordered: TextEdit,
        model_default: TextEdit,
        model_override_off: TextEdit,
        submits: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut e_ordered = EditActs::new();
        e_ordered.edit(|s: &mut App| &mut s.ordered);
        e_ordered.submit(|s: &mut App, _| s.submits.push("ordered"));

        let mut e_model = EditActs::new();
        e_model.edit(|s: &mut App| &mut s.model_default);
        e_model.submit(|s: &mut App, _| s.submits.push("model"));

        let mut e_off = EditActs::new();
        e_off.edit(|s: &mut App| &mut s.model_override_off);
        e_off.submit(|s: &mut App, _| s.submits.push("off"));

        col()
            .size(300.0, 200.0)
            .child(
                TextField::area(&s.ordered, TextStyle::new(14.0, 400.0))
                    .key("ordered")
                    .return_inserts_newline(true)
                    .with_edits(e_ordered)
                    .build(),
            )
            .child(
                TextField::area(&s.model_default, TextStyle::new(14.0, 400.0))
                    .key("model")
                    .with_edits(e_model)
                    .build(),
            )
            .child(
                TextField::area(&s.model_override_off, TextStyle::new(14.0, 400.0))
                    .key("off")
                    .return_inserts_newline(false)
                    .with_edits(e_off)
                    .build(),
            )
    }

    let mut rt = Runtime::new(
        App {
            ordered: TextEdit::new("a"),
            model_default: TextEdit::new("b").with_return_inserts_newline(true),
            model_override_off: TextEdit::new("c").with_return_inserts_newline(true),
            submits: Vec::new(),
        },
        view,
        (300.0, 200.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.frame(0.0);

    // 1. `.return_inserts_newline(true).with_edits(edits)` inserts newline on plain Return and
    // submits on primary+Return (Cmd+Return on macOS/iOS, Ctrl+Return elsewhere).
    assert!(rt.accessibility_action("ordered", Action::Focus, None));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.ordered.text.contains('\n'), "expected newline, got {:?}", rt.state.ordered.text);
    assert!(rt.state.submits.is_empty());
    let primary = Mods {
        cmd: cfg!(any(target_os = "macos", target_os = "ios")),
        ctrl: !cfg!(any(target_os = "macos", target_os = "ios")),
        ..Mods::default()
    };
    rt.key(KeyEvent { key: Key::Enter, mods: primary });
    rt.frame(0.0);
    assert_eq!(rt.state.submits, ["ordered"]);
    rt.state.submits.clear();

    // 2. Omitting `.return_inserts_newline(...)` preserves model-level `true`.
    assert!(rt.accessibility_action("model", Action::Focus, None));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.model_default.text.contains('\n'), "expected newline, got {:?}", rt.state.model_default.text);
    assert!(rt.state.submits.is_empty());

    // 3. Explicit `.return_inserts_newline(false).with_edits(edits)` overrides model-level `true`.
    assert!(rt.accessibility_action("off", Action::Focus, None));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.model_override_off.text.contains('\n'));
    assert_eq!(rt.state.submits, ["off"]);
}

#[test]
fn edit_acts_input_press_handler_fires_when_enabled_and_skips_when_disabled() {
    struct App {
        enabled: TextEdit,
        disabled: TextEdit,
        hits: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut on_edits = EditActs::new();
        on_edits.edit_lens(rune::EditLens::new(|s: &mut App| &mut s.enabled));
        on_edits.input_press_handler(rune::InputPressHandler::new(|s: &mut App, _, _| {
            s.hits.push("enabled");
            true
        }));

        let mut off_edits = EditActs::new();
        off_edits.edit_lens(rune::EditLens::new(|s: &mut App| &mut s.disabled));
        off_edits.input_press_handler(rune::InputPressHandler::new(|s: &mut App, _, _| {
            s.hits.push("disabled");
            true
        }));

        col()
            .size(260.0, 120.0)
            .child(
                TextField::input(&s.enabled, TextStyle::new(14.0, 400.0))
                    .key("enabled")
                    .with_edits(on_edits)
                    .build()
                    .size(200.0, 32.0),
            )
            .child(
                TextField::input(&s.disabled, TextStyle::new(14.0, 400.0))
                    .key("disabled")
                    .disabled(true)
                    .with_edits(off_edits)
                    .build()
                    .size(200.0, 32.0),
            )
    }

    let mut rt = Runtime::new(
        App { enabled: TextEdit::new("hello"), disabled: TextEdit::new("locked"), hits: Vec::new() },
        view,
        (260.0, 120.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.frame(0.0);

    let r_on = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("enabled")).unwrap().rect;
    rt.pointer_down(r_on[0] + 16.0, r_on[1] + r_on[3] * 0.5);
    rt.pointer_up(r_on[0] + 16.0, r_on[1] + r_on[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.hits, ["enabled"]);
    assert!(!rt.state.enabled.focused, "claimed input_press_handler prevents focus move");

    let r_off = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("disabled")).unwrap().rect;
    rt.pointer_down(r_off[0] + 16.0, r_off[1] + r_off[3] * 0.5);
    rt.pointer_up(r_off[0] + 16.0, r_off[1] + r_off[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.hits, ["enabled"], "disabled TextField drops input_press_handler");
}