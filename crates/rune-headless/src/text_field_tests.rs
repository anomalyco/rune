use rune::a11y::{Action, ActionData};
use rune::{AutoComplete, Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, text};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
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

#[test]
fn edit_acts_and_text_field_paste_and_copy_handlers_respect_disabled() {
    use rune::{ClipboardContent, EditLens, InputCopyHandler, InputPasteHandler};

    struct App {
        via_acts: TextEdit,
        via_field: TextEdit,
        disabled: TextEdit,
        events: Vec<String>,
    }

    let make_edit = |s: &str| {
        let mut e = TextEdit::new(s);
        e.set_selection(0, s.len());
        e
    };

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let mut acts = EditActs::new();
        acts.edit_lens(EditLens::new(|s: &mut App| &mut s.via_acts));
        acts.paste_handler(InputPasteHandler::new(|s: &mut App, c, _| {
            s.events.push(format!("acts:paste:{}", c.text()));
            s.via_acts.paste("[acts]");
            true
        }));
        acts.copy_handler(InputCopyHandler::new(|s: &mut App, cut, _| {
            s.events.push(format!("acts:copy:{cut}"));
            Some(ClipboardContent::new("ACTS_COPY"))
        }));

        let mut off = EditActs::new();
        off.edit_lens(EditLens::new(|s: &mut App| &mut s.disabled));
        off.paste_handler(InputPasteHandler::new(|s: &mut App, _, _| {
            s.events.push("disabled:paste".to_owned());
            true
        }));
        off.copy_handler(InputCopyHandler::new(|s: &mut App, _, _| {
            s.events.push("disabled:copy".to_owned());
            Some(ClipboardContent::new("NOPE"))
        }));

        col()
            .size(280.0, 140.0)
            .child(
                TextField::input(&s.via_acts, st)
                    .key("acts")
                    .with_edits(acts)
                    .build()
                    .size(220.0, 32.0),
            )
            .child(
                TextField::input(&s.via_field, st)
                    .key("field")
                    .on_edit_lens(EditLens::new(|s: &mut App| &mut s.via_field))
                    .on_paste_handler(InputPasteHandler::new(|s: &mut App, c, _| {
                        s.events.push(format!("field:paste:{}", c.text()));
                        s.via_field.paste("[field]");
                        true
                    }))
                    .on_copy_handler(InputCopyHandler::new(|s: &mut App, cut, _| {
                        s.events.push(format!("field:copy:{cut}"));
                        Some(ClipboardContent::new("FIELD_COPY"))
                    }))
                    .build()
                    .size(220.0, 32.0),
            )
            .child(
                TextField::input(&s.disabled, st)
                    .key("disabled")
                    .disabled(true)
                    .with_edits(off)
                    .build()
                    .size(220.0, 32.0),
            )
    }

    let board = rune::clipboard::memory();
    let mut rt = Runtime::new(
        App {
            via_acts: make_edit("alpha"),
            via_field: make_edit("beta"),
            disabled: make_edit("locked"),
            events: Vec::new(),
        },
        view,
        (280.0, 140.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let cmd = |c: char| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } };

    // 1. `EditActs::copy_handler` and `EditActs::paste_handler`.
    rt.update(|s, _| s.via_acts.focused = true);
    rt.frame(0.0);
    rt.key(cmd('c'));
    rt.frame(0.0);
    assert_eq!(board.content().unwrap().text(), "ACTS_COPY");
    board.set_content(ClipboardContent::new("in1"));
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.via_acts.text, "[acts]");

    // 2. `TextField::on_copy_handler` and `TextField::on_paste_handler`.
    rt.update(|s, _| {
        s.via_acts.focused = false;
        s.via_field.focused = true;
    });
    rt.frame(0.0);
    rt.key(cmd('x'));
    rt.frame(0.0);
    assert_eq!(board.content().unwrap().text(), "FIELD_COPY");
    assert!(rt.state.via_field.text.is_empty());
    board.set_content(ClipboardContent::new("in2"));
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.via_field.text, "[field]");

    // 3. Disabled `TextField` drops both `paste_handler` and `copy_handler`.
    rt.update(|s, _| {
        s.via_field.focused = false;
        s.disabled.focused = true;
    });
    rt.frame(0.0);
    rt.key(cmd('c'));
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.disabled.text, "locked");
    assert_eq!(
        rt.state.events,
        ["acts:copy:false", "acts:paste:in1", "field:copy:true", "field:paste:in2"]
    );
}

#[test]
fn edit_acts_pill_field_menu_and_secondary_press_handlers_respect_disabled() {
    use rune::{
        App, AppSpec, EditLens, FieldMenuBuildHandler, FieldMenuPickHandler, FieldMenuRequest,
        PillPressHandler, PointerHandler, PopupEntry, PopupItem,
    };

    struct State {
        enabled_pill: TextEdit,
        disabled_pill: TextEdit,
        enabled_sec: TextEdit,
        disabled_sec: TextEdit,
        events: Vec<String>,
        menus: Vec<FieldMenuRequest>,
    }

    fn make_pill() -> TextEdit {
        let mut e = TextEdit::new("").rich();
        e.insert_pill("tag:rust", "@rust");
        e.insert(" body");
        e
    }

    let app = App::new(AppSpec::new(
        "headless-edit-acts-erased",
        (320.0, 200.0),
        || State {
            enabled_pill: make_pill(),
            disabled_pill: make_pill(),
            enabled_sec: TextEdit::new("sec"),
            disabled_sec: TextEdit::new("sec-off"),
            events: Vec::new(),
            menus: Vec::new(),
        },
        |s: &State, _| {
            let st = TextStyle::new(14.0, 400.0).lh(20.0);
            let mut on_pill = EditActs::new();
            on_pill.edit_lens(EditLens::new(|s: &mut State| &mut s.enabled_pill));
            on_pill.pill_press_handler(PillPressHandler::new(|s: &mut State, id, _, _| {
                s.events.push(format!("pill:on:{id}"));
                true
            }));
            on_pill.pill_secondary_handler(PillPressHandler::new(|s: &mut State, id, _, _| {
                s.events.push(format!("pill_sec:on:{id}"));
                true
            }));
            on_pill.field_menu_handler(
                FieldMenuBuildHandler::new(|_: &mut State, _, m| m.item(PopupItem::new("custom-op", "Custom"))),
                FieldMenuPickHandler::new(|s: &mut State, id, _, _| {
                    s.events.push(format!("menu:on:{id}"));
                }),
            );

            let mut off_pill = EditActs::new();
            off_pill.edit_lens(EditLens::new(|s: &mut State| &mut s.disabled_pill));
            off_pill.pill_press_handler(PillPressHandler::new(|s: &mut State, id, _, _| {
                s.events.push(format!("pill:off:{id}"));
                true
            }));
            off_pill.pill_secondary_handler(PillPressHandler::new(|s: &mut State, id, _, _| {
                s.events.push(format!("pill_sec:off:{id}"));
                true
            }));
            off_pill.field_menu_handler(
                FieldMenuBuildHandler::new(|s: &mut State, _, m| {
                    s.events.push("menu_build:off".to_owned());
                    m
                }),
                FieldMenuPickHandler::new(|s: &mut State, id, _, _| {
                    s.events.push(format!("menu:off:{id}"));
                }),
            );

            let mut on_sec = EditActs::new();
            on_sec.edit_lens(EditLens::new(|s: &mut State| &mut s.enabled_sec));
            on_sec.secondary_press_handler(PointerHandler::new(|s: &mut State, ev, _| {
                assert!(ev.w > 0.0 && ev.h > 0.0);
                let _win = ev.window();
                s.events.push("sec:on".to_owned());
            }));

            let mut off_sec = EditActs::new();
            off_sec.edit_lens(EditLens::new(|s: &mut State| &mut s.disabled_sec));
            off_sec.secondary_press_handler(PointerHandler::new(|s: &mut State, _, _| {
                s.events.push("sec:off".to_owned());
            }));

            col()
                .size(320.0, 200.0)
                .child(
                    TextField::input(&s.enabled_pill, st)
                        .key("pill-on")
                        .with_edits(on_pill)
                        .build()
                        .size(280.0, 36.0),
                )
                .child(
                    TextField::input(&s.disabled_pill, st)
                        .key("pill-off")
                        .disabled(true)
                        .with_edits(off_pill)
                        .build()
                        .size(280.0, 36.0),
                )
                .child(
                    TextField::input(&s.enabled_sec, st)
                        .key("sec-on")
                        .with_edits(on_sec)
                        .build()
                        .size(280.0, 36.0),
                )
                .child(
                    TextField::input(&s.disabled_sec, st)
                        .key("sec-off")
                        .disabled(true)
                        .with_edits(off_sec)
                        .build()
                        .size(280.0, 36.0),
                )
        },
    ))
    .in_window_popup_menus(true)
    .on_field_menu(|s: &mut State, req, _| s.menus.push(req));

    let mut rt = app.headless_runtime((320.0, 200.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);

    let rect_of = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect
    };

    // 1. Enabled pill primary + secondary press (near left edge where `@rust` chip starts).
    let r_on = rect_of(&rt, "pill-on");
    let (px, py) = (r_on[0] + 16.0, r_on[1] + r_on[3] * 0.5);
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.secondary_down(px, py);
    rt.secondary_up(px, py);
    rt.frame(0.0);

    // 2. Enabled `field_menu_handler` to the right of the pill.
    let mx = r_on[0] + 160.0;
    rt.secondary_down(mx, py);
    rt.secondary_up(mx, py);
    rt.frame(0.0);
    assert_eq!(rt.state.menus.len(), 1);
    assert!(
        rt.state.menus[0]
            .menu()
            .entries()
            .iter()
            .any(|e| matches!(e, PopupEntry::Item(it) if it.id() == "custom-op"))
    );
    rt.update(|_, tx| tx.resolve_field_menu(Some("custom-op")));
    rt.frame(0.0);

    // 3. Disabled pill & field_menu drop all interactive hooks.
    let r_off = rect_of(&rt, "pill-off");
    let (dx, dy) = (r_off[0] + 16.0, r_off[1] + r_off[3] * 0.5);
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.secondary_down(dx, dy);
    rt.secondary_up(dx, dy);
    rt.secondary_down(r_off[0] + 160.0, dy);
    rt.secondary_up(r_off[0] + 160.0, dy);
    rt.frame(0.0);
    assert_eq!(rt.state.menus.len(), 1);

    // 4. `EditActs::secondary_press_handler` fires when enabled (and replaces field menu), drops when disabled.
    let s_on = rect_of(&rt, "sec-on");
    rt.secondary_down(s_on[0] + 24.0, s_on[1] + s_on[3] * 0.5);
    rt.secondary_up(s_on[0] + 24.0, s_on[1] + s_on[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.menus.len(), 1, "secondary_press_handler replaces built-in field menu");

    let s_off = rect_of(&rt, "sec-off");
    rt.secondary_down(s_off[0] + 24.0, s_off[1] + s_off[3] * 0.5);
    rt.secondary_up(s_off[0] + 24.0, s_off[1] + s_off[3] * 0.5);
    rt.frame(0.0);

    assert_eq!(
        rt.state.events,
        ["pill:on:tag:rust", "pill_sec:on:tag:rust", "menu:on:custom-op", "sec:on"]
    );
}

#[test]
fn text_field_on_edit_opt_edits_some_and_drops_none() {
    struct State {
        field: Option<TextEdit>,
        acts: Option<TextEdit>,
        fallback: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut acts = EditActs::new();
        acts.edit_opt(|s: &mut State| s.acts.as_mut());
        col()
            .size(260.0, 120.0)
            .child(
                TextField::input(s.field.as_ref().unwrap_or(&s.fallback), style())
                    .key("f")
                    .on_edit_opt(|s: &mut State| s.field.as_mut())
                    .build()
                    .size(220.0, 32.0),
            )
            .child(
                TextField::input(s.acts.as_ref().unwrap_or(&s.fallback), style())
                    .key("a")
                    .with_edits(acts)
                    .build()
                    .size(220.0, 32.0),
            )
    }
    let mut f = TextEdit::new("hi");
    f.focused = true;
    f.set_caret(2);
    let mut rt = Runtime::new(
        State { field: Some(f), acts: Some(TextEdit::new("yo")), fallback: TextEdit::new("snap") },
        view,
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.field.as_ref().unwrap().text, "hi!");

    rt.state.field = None;
    rt.state.acts = None;
    rt.key(KeyEvent { key: Key::Text("?".into()), mods: Mods::default() });
    rt.paste("dropped");
    let a = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("a")).unwrap().rect;
    rt.pointer_down(a[0] + 8.0, a[1] + a[3] * 0.5);
    rt.pointer_up(a[0] + 8.0, a[1] + a[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.fallback.text, "snap");
    assert!(!rt.state.fallback.focused);
}

#[test]
fn text_field_and_edit_acts_forward_multi_caret_click_and_default_off() {
    struct State {
        default_off: TextEdit,
        primary: TextEdit,
        alt_acts: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut acts = EditActs::new();
        acts.edit(|s: &mut State| &mut s.alt_acts);
        acts.multi_caret_click(rune::MultiCaretClick::Alt);
        col()
            .size(320.0, 140.0)
            .gap(6.0)
            .child(
                TextField::input(&s.default_off, style())
                    .key("off")
                    .on_edit(|s: &mut State| &mut s.default_off)
                    .build()
                    .size(280.0, 32.0),
            )
            .child(
                TextField::input(&s.primary, style())
                    .key("primary")
                    .multi_caret_click(true)
                    .on_edit(|s: &mut State| &mut s.primary)
                    .build()
                    .size(280.0, 32.0),
            )
            .child(
                TextField::input(&s.alt_acts, style())
                    .key("alt")
                    .with_edits(acts)
                    .build()
                    .size(280.0, 32.0),
            )
    }

    let mut rt = Runtime::new(
        State {
            default_off: TextEdit::new("alpha beta gamma"),
            primary: TextEdit::new("alpha beta gamma"),
            alt_acts: TextEdit::new("alpha beta gamma"),
        },
        view,
        (320.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(rune::KeyPlatform::Linux);
    rt.frame(0.0);

    let click = |rt: &mut Runtime<State>, key: &str, dx: f32, mods: Mods| {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        let (x, y) = (r[0] + dx, r[1] + r[3] * 0.5);
        rt.physical_input(rune::PhysicalInput::Modifiers(mods));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.physical_input(rune::PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0);
    };
    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };

    click(&mut rt, "off", 2.0, Mods::default());
    click(&mut rt, "off", 70.0, ctrl);
    assert_eq!(rt.state.default_off.carets().len(), 1, "TextField defaults to MultiCaretClick::Off");

    click(&mut rt, "primary", 2.0, Mods::default());
    click(&mut rt, "primary", 70.0, ctrl);
    assert_eq!(rt.state.primary.carets().len(), 2, "TextField::multi_caret_click(true) enables Primary");

    click(&mut rt, "alt", 2.0, Mods::default());
    click(&mut rt, "alt", 70.0, ctrl);
    assert_eq!(rt.state.alt_acts.carets().len(), 1, "Alt mode ignores Ctrl+click");
    click(&mut rt, "alt", 2.0, alt);
    assert_eq!(rt.state.alt_acts.carets().len(), 2, "EditActs::multi_caret_click(Alt) enables Alt+click");
}

#[test]
fn headless_text_field_required_and_required_opt_forward_and_toggle() {
    struct State {
        unset: TextEdit,
        req_input: TextEdit,
        req_area: TextEdit,
        opt_field: TextEdit,
        wrapped_keep: TextEdit,
        wrapped_clear: TextEdit,
        ortho: TextEdit,
        required: bool,
        opt_required: Option<bool>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let st = style();
        col()
            .size(320.0, 260.0)
            .child(
                TextField::input(&s.unset, st)
                    .key("unset")
                    .label("Unset")
                    .build()
                    .size(200.0, 24.0),
            )
            .child(
                TextField::input(&s.req_input, st)
                    .key("req-input")
                    .label("Email")
                    .required(s.required)
                    .build()
                    .size(200.0, 24.0),
            )
            .child(
                TextField::area(&s.req_area, st)
                    .key("req-area")
                    .label("Summary")
                    .required(true)
                    .build()
                    .size(200.0, 48.0),
            )
            .child(
                TextField::input(&s.opt_field, st)
                    .key("opt-field")
                    .label("Optional")
                    .required_opt(s.opt_required)
                    .build()
                    .size(200.0, 24.0),
            )
            .child(
                TextField::wrap(text_input(&s.wrapped_keep, st).single_line().required(true))
                    .key("wrapped-keep")
                    .label("Keep")
                    .required_opt(None)
                    .build()
                    .size(200.0, 24.0),
            )
            .child(
                TextField::wrap(text_input(&s.wrapped_clear, st).single_line().required(true))
                    .key("wrapped-clear")
                    .label("Clear")
                    .required_opt(Some(false))
                    .build()
                    .size(200.0, 24.0),
            )
            .child(
                TextField::input(&s.ortho, st)
                    .key("ortho")
                    .label("Locked")
                    .required(true)
                    .invalid(true)
                    .read_only(true)
                    .disabled(true)
                    .build()
                    .size(200.0, 24.0),
            )
    }

    let mut rt = Runtime::new(
        State {
            unset: TextEdit::default(),
            req_input: TextEdit::default(),
            req_area: TextEdit::default(),
            opt_field: TextEdit::default(),
            wrapped_keep: TextEdit::default(),
            wrapped_clear: TextEdit::default(),
            ortho: TextEdit::default(),
            required: true,
            opt_required: Some(true),
        },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    assert!(!has_state(find_a11y(&tree, "unset").unwrap(), "required"));
    assert!(has_state(find_a11y(&tree, "req-input").unwrap(), "required"));
    assert!(has_state(find_a11y(&tree, "req-area").unwrap(), "required"));
    assert!(has_state(find_a11y(&tree, "opt-field").unwrap(), "required"));
    assert!(has_state(find_a11y(&tree, "wrapped-keep").unwrap(), "required"));
    assert!(!has_state(find_a11y(&tree, "wrapped-clear").unwrap(), "required"));

    let ortho = find_a11y(&tree, "ortho").unwrap();
    assert!(has_state(ortho, "required"));
    assert!(has_state(ortho, "invalid"));
    assert!(has_state(ortho, "read-only"));
    assert!(has_state(ortho, "disabled"));

    // Toggle `required(false)` and `required_opt(Some(false))` / `required_opt(None)`.
    rt.update(|s, _| {
        s.required = false;
        s.opt_required = Some(false);
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(!has_state(find_a11y(&tree, "req-input").unwrap(), "required"));
    assert!(!has_state(find_a11y(&tree, "opt-field").unwrap(), "required"));

    rt.update(|s, _| s.opt_required = None);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(!has_state(find_a11y(&tree, "opt-field").unwrap(), "required"));
}

#[test]
fn text_field_and_edit_acts_forward_physical_input_and_drop_when_disabled() {
    use rune::{PhysicalInput, PhysicalInputHandler, PhysicalKeyCode};
    #[derive(Default)]
    struct S { a: TextEdit, b: TextEdit, c: TextEdit, dis: TextEdit, hits: Vec<&'static str> }
    fn hit(ev: &PhysicalInput, tx: &rune::Tx) -> bool {
        tx.key_fallback().is_none() && matches!(ev, PhysicalInput::Key { key: PhysicalKeyCode::KeyA, pressed: true, .. })
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = style();
        let mut acts = EditActs::new();
        acts.edit(|s: &mut S| &mut s.c);
        acts.on_physical_input(|s: &mut S, ev, tx| { if hit(ev, tx) { s.hits.push("acts"); return true; } false });
        col()
            .child(TextField::input(&s.a, st).key("a").on_edit(|s: &mut S| &mut s.a)
                .on_physical_input(|s: &mut S, ev, tx| { if hit(ev, tx) { s.hits.push("fn"); return true; } false })
                .build().size(120.0, 24.0))
            .child(TextField::input(&s.b, st).key("b").on_edit(|s: &mut S| &mut s.b)
                .on_physical_input_handler(PhysicalInputHandler::new(|s: &mut S, ev, tx| { if hit(ev, tx) { s.hits.push("handler"); return true; } false }))
                .build().size(120.0, 24.0))
            .child(TextField::input(&s.c, st).key("c").with_edits(acts).build().size(120.0, 24.0))
            .child(TextField::input(&s.dis, st).key("dis").disabled(true).on_edit(|s: &mut S| &mut s.dis)
                .on_physical_input(|s: &mut S, _, _| { s.hits.push("dis"); true }).build().size(120.0, 24.0))
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for key in ["a", "b", "c", "dis"] {
        rt.update(|_, tx| tx.blur());
        rt.frame(0.0);
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        rt.physical_input(PhysicalInput::Key { key: PhysicalKeyCode::KeyA, mods: Mods::default(), pressed: true, repeat: false, text: None, consumed_mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.hits, vec!["fn", "handler", "acts"]);
}

#[test]
fn indent_with_tab_survives_with_edits_and_defaults_true() {
    struct S { prev: TextEdit, ed: TextEdit, next: TextEdit, opt: Option<bool> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut acts = EditActs::new();
        acts.edit(|s: &mut S| &mut s.ed);
        let mut mid = TextField::area(&s.ed, style()).key("ed");
        if let Some(on) = s.opt { mid = mid.indent_with_tab(on); }
        col().size(240.0, 120.0)
            .child(TextField::input(&s.prev, style()).key("prev").on_edit(|s: &mut S| &mut s.prev).build().size(200.0, 24.0))
            .child(mid.with_edits(acts).build().size(200.0, 48.0))
            .child(TextField::input(&s.next, style()).key("next").on_edit(|s: &mut S| &mut s.next).build().size(200.0, 24.0))
    }
    let mut ed = TextEdit::from_parts("x", vec![], vec![rune::Block::Code]).rich();
    ed.set_caret(0);
    ed.focused = true;
    let mut rt = Runtime::new(S { prev: TextEdit::default(), ed, next: TextEdit::default(), opt: Some(false) }, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.next.focused && !rt.state.ed.focused && rt.state.ed.text == "x");
    rt.update(|s, tx| { s.opt = None; tx.focus("ed", true); });
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.ed.focused && rt.state.ed.text == "\tx");
}
