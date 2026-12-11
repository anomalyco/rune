use std::sync::{Arc, Mutex};

use crate::{KeyPlatform, MenuItem, Shortcut};

use super::{
    CommandTable, CommandToken, EntryPlan, MenuStore, Sink, UI_KEY_MODIFIER_ALTERNATE,
    UI_KEY_MODIFIER_COMMAND, UI_KEY_MODIFIER_CONTROL, UI_KEY_MODIFIER_SHIFT,
    UI_MENU_ELEMENT_ATTRIBUTES_DISABLED, UI_MENU_ELEMENT_STATE_OFF, UI_MENU_ELEMENT_STATE_ON,
    UI_MENU_ID_EDIT, UI_MENU_ID_FILE, UI_MENU_ID_FORMAT, UI_MENU_ID_HELP, UI_MENU_ID_VIEW,
    UI_MENU_ID_WINDOW, UI_MENU_OPTIONS_DISPLAY_INLINE, UiKeyEquivalent, ValidationState, plan_menu,
    system_menu_identifier,
};
use crate::native_menu::Description;

fn split_items(items: Vec<MenuItem<()>>) -> Vec<Description> {
    let mut actions = Vec::new();
    items.into_iter().map(|i| i.split(&mut actions)).collect()
}

fn mac_shortcut(accel: &str) -> Shortcut {
    Shortcut::parse_on(accel, KeyPlatform::Mac).unwrap()
}

fn recording_sink() -> (Sink, Arc<Mutex<Vec<String>>>) {
    let hits: Arc<Mutex<Vec<String>>> = Arc::default();
    let cloned = Arc::clone(&hits);
    let sink: Sink = Arc::new(move |id: &str| {
        cloned.lock().unwrap().push(id.to_owned());
    });
    (sink, hits)
}

#[test]
fn shortcut_maps_to_uikit_inputs_and_modifier_flags() {
    let map = |accel: &str| UiKeyEquivalent::from_shortcut(&mac_shortcut(accel));

    // Letters, digits, punctuation, and modifier flag combinations.
    assert_eq!(
        map("mod+b"),
        Some(UiKeyEquivalent {
            input: "b".into(),
            modifier_flags: UI_KEY_MODIFIER_COMMAND,
        })
    );
    assert_eq!(
        map("cmd+shift+z"),
        Some(UiKeyEquivalent {
            input: "z".into(),
            modifier_flags: UI_KEY_MODIFIER_SHIFT | UI_KEY_MODIFIER_COMMAND,
        })
    );
    assert_eq!(
        map("ctrl+alt+shift+cmd+k"),
        Some(UiKeyEquivalent {
            input: "k".into(),
            modifier_flags: UI_KEY_MODIFIER_CONTROL
                | UI_KEY_MODIFIER_ALTERNATE
                | UI_KEY_MODIFIER_SHIFT
                | UI_KEY_MODIFIER_COMMAND,
        })
    );
    assert_eq!(
        map("cmd+shift+="),
        Some(UiKeyEquivalent {
            input: "=".into(),
            modifier_flags: UI_KEY_MODIFIER_SHIFT | UI_KEY_MODIFIER_COMMAND,
        })
    );
    assert_eq!(
        map("cmd+1"),
        Some(UiKeyEquivalent {
            input: "1".into(),
            modifier_flags: UI_KEY_MODIFIER_COMMAND,
        })
    );
    assert_eq!(
        map("cmd+/"),
        Some(UiKeyEquivalent {
            input: "/".into(),
            modifier_flags: UI_KEY_MODIFIER_COMMAND,
        })
    );

    // Control-character inputs.
    assert_eq!(
        map("cmd+enter"),
        Some(UiKeyEquivalent {
            input: "\r".into(),
            modifier_flags: UI_KEY_MODIFIER_COMMAND,
        })
    );
    assert_eq!(
        map("ctrl+tab"),
        Some(UiKeyEquivalent {
            input: "\t".into(),
            modifier_flags: UI_KEY_MODIFIER_CONTROL,
        })
    );
    assert_eq!(
        map("cmd+backspace"),
        Some(UiKeyEquivalent {
            input: "\u{8}".into(),
            modifier_flags: UI_KEY_MODIFIER_COMMAND,
        })
    );
    assert_eq!(
        map("cmd+space"),
        Some(UiKeyEquivalent {
            input: " ".into(),
            modifier_flags: UI_KEY_MODIFIER_COMMAND,
        })
    );

    // UIKit `UIKeyInput*` sentinels for named keys and F1..F12.
    for (accel, expected_input, expected_flags) in [
        ("cmd+escape", "UIKeyInputEscape", UI_KEY_MODIFIER_COMMAND),
        ("cmd+up", "UIKeyInputUpArrow", UI_KEY_MODIFIER_COMMAND),
        ("cmd+down", "UIKeyInputDownArrow", UI_KEY_MODIFIER_COMMAND),
        ("alt+cmd+left", "UIKeyInputLeftArrow", UI_KEY_MODIFIER_ALTERNATE | UI_KEY_MODIFIER_COMMAND),
        ("cmd+right", "UIKeyInputRightArrow", UI_KEY_MODIFIER_COMMAND),
        ("cmd+pageup", "UIKeyInputPageUp", UI_KEY_MODIFIER_COMMAND),
        ("cmd+pagedown", "UIKeyInputPageDown", UI_KEY_MODIFIER_COMMAND),
        ("cmd+home", "UIKeyInputHome", UI_KEY_MODIFIER_COMMAND),
        ("cmd+end", "UIKeyInputEnd", UI_KEY_MODIFIER_COMMAND),
        ("cmd+delete", "UIKeyInputDelete", UI_KEY_MODIFIER_COMMAND),
        ("f1", "UIKeyInputF1", 0),
        ("shift+f12", "UIKeyInputF12", UI_KEY_MODIFIER_SHIFT),
    ] {
        assert_eq!(
            map(accel),
            Some(UiKeyEquivalent {
                input: expected_input.into(),
                modifier_flags: expected_flags,
            }),
            "{accel}"
        );
    }

    // Keys without UIKit `UIKeyCommand` inputs return `None` (fall back to `UICommand`).
    assert_eq!(map("cmd+insert"), None);
    assert_eq!(map("printscreen"), None);
    assert_eq!(map("f13"), None);
    assert_eq!(map("shift+f24"), None);

    // Inline option constant matches `UIMenuOptionsDisplayInline`.
    assert_eq!(UI_MENU_OPTIONS_DISPLAY_INLINE, 1);
}

#[test]
fn menu_tree_plans_locations_order_anchors_separators_submenus_and_priority() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    let items = vec![
        MenuItem::about("About Rune", |_, _| {}).id("about"),
        MenuItem::separator(),
        MenuItem::new("Settings…", |_, _| {})
            .id("settings")
            .key_equivalent(mac_shortcut("mod+,")),
        MenuItem::separator(),
        MenuItem::separator(),
        MenuItem::new("Check for Updates", |_, _| {}).id("updates"),
        MenuItem::separator(),
        // Dock items are macOS-only and omitted on iOS.
        MenuItem::new("Dock Only", |_, _| {}).id("dock-only").dock(),
        // Named menus given out of canonical order.
        MenuItem::new("Docs", |_, _| {}).id("docs").menu("Help"),
        MenuItem::new("Toggle Sidebar", |_, _| {})
            .id("sidebar")
            .menu("View")
            .checked(true)
            .key_equivalent(mac_shortcut("mod+b")),
        MenuItem::separator().menu("View"),
        MenuItem::new("After 1", |_, _| {})
            .id("after-1")
            .menu("View")
            .after("sidebar"),
        MenuItem::new("After 2", |_, _| {})
            .id("after-2")
            .menu("View")
            .after("sidebar"),
        MenuItem::new("Keys First", |_, _| {})
            .id("keys-first")
            .menu("View")
            .key_equivalent(mac_shortcut("mod+k"))
            .keys_first(),
        MenuItem::new("No UIKit Key", |_, _| {})
            .id("print-item")
            .menu("View")
            .key_equivalent(mac_shortcut("printscreen")),
        MenuItem::submenu(
            "Disabled Group",
            [
                MenuItem::new("Blocked Leaf", |_, _| {})
                    .id("blocked")
                    .checked(true)
                    .key_equivalent(mac_shortcut("mod+j")),
                MenuItem::separator(),
                MenuItem::submenu(
                    "Nested",
                    [MenuItem::new("Deep Blocked", |_, _| {}).id("deep-blocked")],
                ),
            ],
        )
        .enabled(false)
        .menu("Session"),
        MenuItem::new("New Tab", |_, _| {})
            .id("new-tab")
            .menu("File")
            .key_equivalent(mac_shortcut("mod+t")),
        MenuItem::new("Find", |_, _| {})
            .id("find")
            .menu("Edit")
            .key_equivalent(mac_shortcut("mod+f")),
        MenuItem::new("Bold", |_, _| {}).id("bold").menu("Format"),
        MenuItem::new("Minimize", |_, _| {}).id("min").menu("Window"),
        MenuItem::new("Lint", |_, _| {}).id("lint").menu("Tools"),
    ];

    let plan = plan_menu(&split_items(items), |name| {
        crate::labels::label(crate::Label::Menu(name))
    });

    // Standard system menu identifier lookup.
    assert_eq!(system_menu_identifier("File"), Some(UI_MENU_ID_FILE));
    assert_eq!(system_menu_identifier("Edit"), Some(UI_MENU_ID_EDIT));
    assert_eq!(system_menu_identifier("Format"), Some(UI_MENU_ID_FORMAT));
    assert_eq!(system_menu_identifier("View"), Some(UI_MENU_ID_VIEW));
    assert_eq!(system_menu_identifier("Window"), Some(UI_MENU_ID_WINDOW));
    assert_eq!(system_menu_identifier("Help"), Some(UI_MENU_ID_HELP));
    assert_eq!(system_menu_identifier("Session"), None);

    // About item separated cleanly; leading/duplicate/trailing separators collapsed into 2 sections.
    assert!(matches!(
        &plan.about,
        Some(EntryPlan::Command { title, validation, .. })
            if title == "About Rune" && validation.enabled && !validation.checked
    ));
    assert_eq!(plan.app_sections.len(), 2);
    assert_eq!(plan.app_sections[0].len(), 1);
    assert_eq!(plan.app_sections[1].len(), 1);

    // Top-level menus ordered: File, Edit, Format, View, Session, Tools, Window, Help.
    let top_names: Vec<&str> = plan.tops.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        top_names,
        ["File", "Edit", "Format", "View", "Session", "Tools", "Window", "Help"]
    );
    assert_eq!(plan.tops[0].system_identifier, Some(UI_MENU_ID_FILE));
    assert_eq!(plan.tops[4].system_identifier, None);

    // View menu: anchor chaining placed After 1 & After 2 right after Sidebar, before separator.
    let view = &plan.tops[3];
    assert_eq!(view.sections.len(), 2);
    let first_sec_titles: Vec<&str> = view.sections[0]
        .iter()
        .map(|e| match e {
            EntryPlan::Command { title, .. } | EntryPlan::Submenu { title, .. } => title.as_str(),
        })
        .collect();
    assert_eq!(first_sec_titles, ["Toggle Sidebar", "After 1", "After 2"]);

    // `wants_priority_over_system`: default true, `.keys_first()` sets false.
    let EntryPlan::Command {
        wants_priority_over_system: sidebar_priority,
        validation: sidebar_val,
        ..
    } = &view.sections[0][0]
    else {
        panic!("expected sidebar command");
    };
    assert!(*sidebar_priority);
    assert_eq!(*sidebar_val, ValidationState { enabled: true, checked: true });

    let EntryPlan::Command {
        wants_priority_over_system: kf_priority,
        key: kf_key,
        ..
    } = &view.sections[1][0]
    else {
        panic!("expected keys-first command");
    };
    assert!(!*kf_priority);
    assert!(kf_key.is_some());

    // Unsupported UIKeyCommand key (`printscreen`) falls back to `key: None` while staying enabled.
    let EntryPlan::Command {
        command_id: print_cmd,
        key: print_key,
        validation: print_val,
        ..
    } = &view.sections[1][1]
    else {
        panic!("expected print command");
    };
    assert_eq!(*print_key, None);
    assert!(print_val.enabled);
    assert_eq!(plan.commands.lookup_action(*print_cmd), Some("print-item"));

    // Disabled submenu propagates disabled state to all descendants while preserving checked state.
    let session = &plan.tops[4];
    let EntryPlan::Submenu { sections: sub_secs, .. } = &session.sections[0][0] else {
        panic!("expected Disabled Group submenu");
    };
    assert_eq!(sub_secs.len(), 2);
    let EntryPlan::Command {
        command_id: blocked_cmd,
        validation: blocked_val,
        ..
    } = &sub_secs[0][0]
    else {
        panic!("expected Blocked Leaf command");
    };
    assert_eq!(*blocked_val, ValidationState { enabled: false, checked: true });
    assert_eq!(plan.commands.lookup_action(*blocked_cmd), None);

    let EntryPlan::Submenu { sections: deep_secs, .. } = &sub_secs[1][0] else {
        panic!("expected Nested submenu");
    };
    let EntryPlan::Command {
        command_id: deep_cmd,
        validation: deep_val,
        ..
    } = &deep_secs[0][0]
    else {
        panic!("expected Deep Blocked command");
    };
    assert_eq!(*deep_val, ValidationState { enabled: false, checked: false });
    assert_eq!(plan.commands.lookup_action(*deep_cmd), None);

    // Dock-only item never enters the iOS command table.
    let all_ids: Vec<&str> = (0..plan.commands.len() as u32)
        .filter_map(|id| plan.commands.lookup_action(id))
        .collect();
    assert!(!all_ids.contains(&"dock-only"));
}

#[test]
fn token_roundtrip_action_lookup_and_stale_generation_rejection() {
    // CommandToken encode/decode round-trip and rejection of foreign/malformed property lists.
    for token in [
        CommandToken { generation: 0, command_id: 0 },
        CommandToken { generation: 1, command_id: 7 },
        CommandToken { generation: u64::MAX, command_id: u32::MAX },
    ] {
        assert_eq!(CommandToken::decode(&token.encode()), Some(token));
    }
    for bad in ["", "rune:", "rune:1", "rune:1:2:3", "other:1:0", "rune:abc:0", "rune:1:-1"] {
        assert_eq!(CommandToken::decode(bad), None, "must reject {bad:?}");
    }

    // CommandTable direct lookup refuses disabled and out-of-range ids.
    let mut table = CommandTable::default();
    let enabled_id = table.alloc("save".into(), true, false).unwrap();
    let disabled_id = table.alloc("undo".into(), false, true).unwrap();
    assert_eq!(table.len(), 2);
    assert!(!table.is_empty());
    assert_eq!(table.lookup_action(enabled_id), Some("save"));
    assert_eq!(table.lookup_action(disabled_id), None);
    assert_eq!(table.lookup_action(99), None);

    // MenuStore lifecycle: generation bump, active dispatch, stale-generation rejection, ownership.
    let mut store = MenuStore::default();
    let label_menu = |name: &str| name.to_owned();
    let (sink1, hits1) = recording_sink();
    let v1 = split_items(vec![
        MenuItem::new("Save", |_, _| {}).id("save").menu("File"),
        MenuItem::new("Export", |_, _| {})
            .id("export")
            .menu("File")
            .enabled(false),
    ]);
    assert!(store.sync(1, &v1, &label_menu, sink1.clone()));
    let gen1 = store.generation();
    assert!(gen1 > 0);
    assert!(store.snapshot().is_some());

    let save_v1 = CommandToken { generation: gen1, command_id: 0 };
    let export_v1 = CommandToken { generation: gen1, command_id: 1 };
    assert!(store.can_perform(None));
    assert!(store.can_perform(Some(save_v1)));
    // Known disabled current-gen command still routes to `validateCommand:` so UIKit shows it disabled.
    assert!(store.can_perform(Some(export_v1)));
    assert!(!store.can_perform(Some(CommandToken { generation: gen1, command_id: 99 })));

    let (resolved_sink, resolved_id) = store.resolve_dispatch(save_v1).expect("enabled item resolves");
    resolved_sink(&resolved_id);
    assert_eq!(*hits1.lock().unwrap(), ["save"]);
    assert!(store.resolve_dispatch(export_v1).is_none(), "disabled item must not dispatch");

    // Second guard cannot overwrite active owner without claim.
    let (sink2, hits2) = recording_sink();
    let v2 = split_items(vec![MenuItem::new("Other", |_, _| {}).id("other").menu("File")]);
    assert!(!store.sync(2, &v2, &label_menu, sink2.clone()));
    assert_eq!(store.generation(), gen1);
    assert!(!store.clear_owner(2), "non-owner clear must be a no-op");

    // Replacing menu tree bumps generation and rejects every token from generation 1.
    let v1_next = split_items(vec![
        MenuItem::new("Save As", |_, _| {}).id("save-as").menu("File"),
    ]);
    assert!(store.sync(1, &v1_next, &label_menu, sink1));
    let gen2 = store.generation();
    assert_ne!(gen2, gen1);
    assert!(store.resolve_dispatch(save_v1).is_none(), "stale token must be rejected");
    assert!(!store.can_perform(Some(save_v1)));
    assert_eq!(store.validate(save_v1), ValidationState::STALE);

    let save_as_v2 = CommandToken { generation: gen2, command_id: 0 };
    let (resolved_sink, resolved_id) = store.resolve_dispatch(save_as_v2).unwrap();
    resolved_sink(&resolved_id);
    assert_eq!(*hits1.lock().unwrap(), ["save", "save-as"]);

    // Claiming for guard 2 transfers ownership and invalidates guard 1's tokens.
    assert!(!store.release_for_claim(1));
    assert!(store.release_for_claim(2));
    assert!(store.resolve_dispatch(save_as_v2).is_none());
    assert!(store.sync(2, &v2, &label_menu, sink2));
    let gen3 = store.generation();
    let other_v3 = CommandToken { generation: gen3, command_id: 0 };
    let (resolved_sink, resolved_id) = store.resolve_dispatch(other_v3).unwrap();
    resolved_sink(&resolved_id);
    assert_eq!(*hits2.lock().unwrap(), ["other"]);

    // Clearing owner empties snapshot and rejects prior tokens.
    assert!(store.clear_owner(2));
    assert!(store.snapshot().is_none());
    assert!(!store.can_perform(None));
    assert!(!store.can_perform(Some(other_v3)));
    assert!(store.resolve_dispatch(other_v3).is_none());
    assert_eq!(store.validate(other_v3), ValidationState::STALE);
}

#[test]
fn validation_state_encodes_live_enabled_checked_and_preserves_other_uikit_attributes() {
    let cases = [
        (true, false, 0usize, UI_MENU_ELEMENT_STATE_OFF),
        (true, true, 0usize, UI_MENU_ELEMENT_STATE_ON),
        (false, false, UI_MENU_ELEMENT_ATTRIBUTES_DISABLED, UI_MENU_ELEMENT_STATE_OFF),
        (false, true, UI_MENU_ELEMENT_ATTRIBUTES_DISABLED, UI_MENU_ELEMENT_STATE_ON),
    ];
    for (enabled, checked, expected_attrs, expected_state) in cases {
        let state = ValidationState { enabled, checked };
        assert_eq!(state.uikit_attributes(), expected_attrs);
        assert_eq!(state.uikit_state(), expected_state);
    }

    // `apply_attributes` toggles only the Disabled bit while preserving other UIKit bits (e.g.
    // Destructive = 1 << 1, KeepsMenuPresented = 1 << 3).
    let extra_bits = (1usize << 1) | (1usize << 3);
    assert_eq!(
        ValidationState { enabled: false, checked: false }.apply_attributes(extra_bits),
        extra_bits | UI_MENU_ELEMENT_ATTRIBUTES_DISABLED
    );
    assert_eq!(
        ValidationState { enabled: true, checked: true }
            .apply_attributes(extra_bits | UI_MENU_ELEMENT_ATTRIBUTES_DISABLED),
        extra_bits
    );

    // Live updates in `MenuStore` reflect toggled enabled/checked state on the new generation
    // while marking the previous generation stale (disabled + unchecked).
    let mut store = MenuStore::default();
    let label_menu = |name: &str| name.to_owned();
    let (sink, _hits) = recording_sink();

    let initial = split_items(vec![
        MenuItem::new("Wrap Lines", |_, _| {})
            .id("wrap")
            .menu("View")
            .enabled(true)
            .checked(false),
    ]);
    assert!(store.sync(1, &initial, &label_menu, sink.clone()));
    let tok_v1 = CommandToken { generation: store.generation(), command_id: 0 };
    assert_eq!(store.validate(tok_v1), ValidationState { enabled: true, checked: false });

    let updated = split_items(vec![
        MenuItem::new("Wrap Lines", |_, _| {})
            .id("wrap")
            .menu("View")
            .enabled(false)
            .checked(true),
    ]);
    assert!(store.sync(1, &updated, &label_menu, sink));
    let tok_v2 = CommandToken { generation: store.generation(), command_id: 0 };
    assert_eq!(store.validate(tok_v1), ValidationState::STALE);
    assert_eq!(store.validate(tok_v2), ValidationState { enabled: false, checked: true });
    assert_eq!(store.validate(tok_v2).uikit_attributes(), UI_MENU_ELEMENT_ATTRIBUTES_DISABLED);
    assert_eq!(store.validate(tok_v2).uikit_state(), UI_MENU_ELEMENT_STATE_ON);
}