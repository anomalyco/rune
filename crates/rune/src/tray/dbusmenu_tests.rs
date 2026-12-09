use super::*;
use crate::KeyPlatform;

fn linux_shortcut(accel: &str) -> Shortcut {
    Shortcut::parse_on(accel, KeyPlatform::Linux).unwrap()
}

#[test]
fn dbusmenu_shortcut_formats_modifiers_and_keysyms() {
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("mod+q")),
        vec![vec!["Control", "q"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("mod+comma")),
        vec![vec!["Control", "comma"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+alt+shift+super+s")),
        vec![vec!["Control", "Alt", "Shift", "Super", "s"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("alt+f4")),
        vec![vec!["Alt", "F4"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("shift+enter")),
        vec![vec!["Shift", "Return"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+pageup")),
        vec![vec!["Control", "Prior"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+pagedown")),
        vec![vec!["Control", "Next"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+backspace")),
        vec![vec!["Control", "BackSpace"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+left")),
        vec![vec!["Control", "Left"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+space")),
        vec![vec!["Control", "space"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+quote")),
        vec![vec!["Control", "apostrophe"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("ctrl+backquote")),
        vec![vec!["Control", "grave"]]
    );
    assert_eq!(
        dbusmenu_shortcut(&linux_shortcut("printscreen")),
        vec![vec!["Print"]]
    );
}

#[test]
fn dbusmenu_submenus_emit_children_display_nested_children_and_dispatch_ids() {
    let menu = DbusMenu::new(vec![
        TrayItem::submenu(
            "Recent_Files",
            vec![
                TrayItem::action("doc1", "Alpha.md").key_equivalent(linux_shortcut("mod+1")),
                TrayItem::Separator,
                TrayItem::submenu(
                    "More",
                    vec![TrayItem::check("pin", "Pin_Top", true)
                        .key_equivalent(linux_shortcut("mod+shift+p"))],
                ),
            ],
        ),
        TrayItem::submenu("Empty", Vec::new()),
        TrayItem::action("quit", "Quit").key_equivalent(linux_shortcut("mod+q")),
    ]);

    assert!(!menu.is_empty());
    let root_kids = menu.children_of(DBUSMENU_ROOT);
    assert_eq!(root_kids.len(), 3);
    let (recent_id, empty_id, quit_id) = (root_kids[0], root_kids[1], root_kids[2]);

    // Submenus emit children-display = "submenu" even when empty, and never resolve as actions.
    assert_eq!(
        menu.properties(recent_id),
        vec![
            ("type", DbusMenuValue::StaticStr("standard")),
            ("label", DbusMenuValue::Str("Recent__Files".into())),
            ("enabled", DbusMenuValue::Bool(true)),
            ("children-display", DbusMenuValue::StaticStr("submenu")),
        ]
    );
    assert_eq!(menu.action_id(recent_id), None);

    assert_eq!(
        menu.properties(empty_id),
        vec![
            ("type", DbusMenuValue::StaticStr("standard")),
            ("label", DbusMenuValue::Str("Empty".into())),
            ("enabled", DbusMenuValue::Bool(true)),
            ("children-display", DbusMenuValue::StaticStr("submenu")),
        ]
    );
    assert!(menu.children_of(empty_id).is_empty());
    assert_eq!(menu.action_id(empty_id), None);

    let recent_kids = menu.children_of(recent_id);
    assert_eq!(recent_kids.len(), 3);
    let (doc1_id, sep_id, more_id) = (recent_kids[0], recent_kids[1], recent_kids[2]);
    assert_eq!(menu.action_id(doc1_id), Some("doc1"));
    assert_eq!(menu.action_id(sep_id), None);
    assert_eq!(menu.action_id(more_id), None);

    let doc1_props = menu.properties(doc1_id);
    assert!(doc1_props.contains(&(
        "shortcut",
        DbusMenuValue::Shortcut(vec![vec!["Control".into(), "1".into()]]),
    )));

    let more_kids = menu.children_of(more_id);
    assert_eq!(more_kids.len(), 1);
    let pin_id = more_kids[0];
    assert_eq!(menu.action_id(pin_id), Some("pin"));
    assert_eq!(
        menu.properties(pin_id),
        vec![
            ("type", DbusMenuValue::StaticStr("standard")),
            ("label", DbusMenuValue::Str("Pin__Top".into())),
            ("enabled", DbusMenuValue::Bool(true)),
            ("toggle-type", DbusMenuValue::StaticStr("checkmark")),
            ("toggle-state", DbusMenuValue::Int(1)),
            (
                "shortcut",
                DbusMenuValue::Shortcut(vec![vec![
                    "Control".into(),
                    "Shift".into(),
                    "p".into(),
                ]]),
            ),
        ]
    );

    assert_eq!(menu.action_id(quit_id), Some("quit"));
    // ids() returns every node in pre-order (root children + descendants).
    assert_eq!(
        menu.ids().collect::<Vec<_>>(),
        vec![recent_id, doc1_id, sep_id, more_id, pin_id, empty_id, quit_id]
    );
    // Single empty submenu still counts as non-empty root menu.
    let only_empty = DbusMenu::new(vec![TrayItem::submenu("Empty", [])]);
    assert!(!only_empty.is_empty());
}

#[test]
fn dbusmenu_disabled_submenu_suppresses_descendant_dispatch_and_marks_disabled() {
    let menu = DbusMenu::new(vec![
        TrayItem::submenu(
            "Tools",
            vec![
                TrayItem::action("run", "Run"),
                TrayItem::submenu("Inner", vec![TrayItem::check("flag", "Flag", true)]),
            ],
        )
        .enabled(false),
    ]);

    let tools_id = menu.children_of(DBUSMENU_ROOT)[0];
    let tools_kids = menu.children_of(tools_id);
    let (run_id, inner_id) = (tools_kids[0], tools_kids[1]);
    let flag_id = menu.children_of(inner_id)[0];

    for id in [tools_id, run_id, inner_id, flag_id] {
        assert_eq!(menu.action_id(id), None);
        assert!(menu.properties(id).contains(&("enabled", DbusMenuValue::Bool(false))));
    }
}

#[test]
fn dbusmenu_submenu_ids_stay_stable_per_parent_and_never_switch_kind() {
    let mut menu = DbusMenu::new(vec![
        TrayItem::submenu("A", vec![TrayItem::action("open", "Open A")]),
        TrayItem::submenu("B", vec![TrayItem::action("open", "Open B")]),
    ]);
    let root = menu.children_of(DBUSMENU_ROOT).to_vec();
    let (a_id, b_id) = (root[0], root[1]);
    let a_open = menu.children_of(a_id)[0];
    let b_open = menu.children_of(b_id)[0];
    assert_ne!(a_open, b_open);

    // Updating submenu A keeps A, B, and their existing "open" ids stable.
    menu.update(vec![
        TrayItem::submenu(
            "A",
            vec![
                TrayItem::action("new", "New A"),
                TrayItem::action("open", "Open A"),
            ],
        ),
        TrayItem::submenu("B", vec![TrayItem::action("open", "Open B")]),
    ]);
    assert_eq!(menu.children_of(DBUSMENU_ROOT), &[a_id, b_id]);
    assert_eq!(menu.children_of(a_id)[1], a_open);
    assert_eq!(menu.children_of(b_id), &[b_open]);

    // Replacing submenu "A" with an Action "A" allocates a fresh id (never switches kind).
    menu.update(vec![
        TrayItem::action("A", "A"),
        TrayItem::submenu("B", vec![TrayItem::action("open", "Open B")]),
    ]);
    let root_after = menu.children_of(DBUSMENU_ROOT);
    assert_ne!(root_after[0], a_id);
    assert_eq!(root_after[1], b_id);
}

#[test]
fn dbusmenu_bounds_submenu_depth_at_max_submenu_depth() {
    // Build a chain deeper than MAX_SUBMENU_DEPTH ending in a leaf action.
    let total_submenus = MAX_SUBMENU_DEPTH + 5;
    let mut current = TrayItem::action("deep", "Deep Leaf");
    for level in (0..total_submenus).rev() {
        current = TrayItem::submenu(format!("L{level}"), vec![current]);
    }
    let menu = DbusMenu::new(vec![current]);

    // Walk down from ROOT and confirm truncation at depth MAX_SUBMENU_DEPTH.
    let mut cursor = DBUSMENU_ROOT;
    let mut levels = 0usize;
    while let Some(&child) = menu.children_of(cursor).first() {
        levels += 1;
        cursor = child;
    }
    // Depth 0..=MAX_SUBMENU_DEPTH yields MAX_SUBMENU_DEPTH + 1 submenu nodes; the final one is empty.
    assert_eq!(levels, MAX_SUBMENU_DEPTH + 1);
    assert!(menu.children_of(cursor).is_empty());
    assert_eq!(menu.action_id(cursor), None);
    // Truncated "deep" leaf received no entry or action id.
    assert!(menu.ids().all(|id| menu.action_id(id) != Some("deep")));
}

#[test]
fn dbusmenu_omits_shortcut_property_when_absent_and_drops_unknown_parent() {
    let menu = DbusMenu::new(vec![TrayItem::action("plain", "Plain")]);
    let id = menu.children_of(DBUSMENU_ROOT)[0];
    assert!(menu.properties(id).iter().all(|(k, _)| *k != "shortcut"));
    assert!(menu.children_of(999).is_empty());
    assert!(menu.children_of(-1).is_empty());
}

#[test]
fn dbusmenu_update_skips_revision_bump_when_unchanged_and_detects_all_changes() {
    let build_menu = || {
        vec![
            TrayItem::action("open", "Open").key_equivalent(linux_shortcut("mod+o")),
            TrayItem::check("pin", "Pin", false),
            TrayItem::Separator,
            TrayItem::submenu(
                "Recent",
                vec![
                    TrayItem::action("doc1", "Alpha.md"),
                    TrayItem::check("watch", "Watch", true),
                ],
            ),
            TrayItem::action("quit", "Quit"),
        ]
    };

    let mut menu = DbusMenu::new(build_menu());
    assert_eq!(menu.revision(), 1);
    let initial_ids: Vec<i32> = menu.ids().collect();

    // Exact repeat leaves revision and assigned ids untouched.
    assert!(!menu.update(build_menu()));
    assert_eq!(menu.revision(), 1);
    assert_eq!(menu.ids().collect::<Vec<_>>(), initial_ids);

    // Changing only an action label advances revision.
    let mut items = build_menu();
    items[0] = TrayItem::action("open", "Open Window").key_equivalent(linux_shortcut("mod+o"));
    assert!(menu.update(items.clone()));
    assert_eq!(menu.revision(), 2);
    assert!(!menu.update(items.clone()));
    assert_eq!(menu.revision(), 2);

    // Changing only enabled state advances revision.
    items[4] = TrayItem::action("quit", "Quit").enabled(false);
    assert!(menu.update(items.clone()));
    assert_eq!(menu.revision(), 3);
    assert!(!menu.update(items.clone()));
    assert_eq!(menu.revision(), 3);

    // Toggling a check item advances revision.
    items[1] = TrayItem::check("pin", "Pin", true);
    assert!(menu.update(items.clone()));
    assert_eq!(menu.revision(), 4);
    assert!(!menu.update(items.clone()));
    assert_eq!(menu.revision(), 4);

    // Changing or removing a shortcut advances revision.
    items[0] = TrayItem::action("open", "Open Window").key_equivalent(linux_shortcut("alt+o"));
    assert!(menu.update(items.clone()));
    assert_eq!(menu.revision(), 5);
    assert!(!menu.update(items.clone()));
    assert_eq!(menu.revision(), 5);

    items[0] = TrayItem::action("open", "Open Window");
    assert!(menu.update(items.clone()));
    assert_eq!(menu.revision(), 6);
    assert!(!menu.update(items.clone()));
    assert_eq!(menu.revision(), 6);

    // Changing a nested submenu descendant advances revision.
    items[3] = TrayItem::submenu(
        "Recent",
        vec![
            TrayItem::action("doc1", "Beta.md"),
            TrayItem::check("watch", "Watch", true),
        ],
    );
    assert!(menu.update(items.clone()));
    assert_eq!(menu.revision(), 7);
    assert!(!menu.update(items.clone()));
    assert_eq!(menu.revision(), 7);

    // Reordering sibling items advances revision.
    items.swap(0, 1);
    assert!(menu.update(items.clone()));
    assert_eq!(menu.revision(), 8);
    assert!(!menu.update(items));
    assert_eq!(menu.revision(), 8);

    // Clearing to empty advances once; repeated empty updates are no-ops.
    assert!(menu.update(Vec::new()));
    assert_eq!(menu.revision(), 9);
    assert!(!menu.update(Vec::new()));
    assert_eq!(menu.revision(), 9);
}

#[test]
fn dbusmenu_empty_initial_menu_skips_empty_update() {
    let mut menu = DbusMenu::new(Vec::new());
    assert_eq!(menu.revision(), 1);
    assert!(!menu.update(Vec::new()));
    assert_eq!(menu.revision(), 1);
    assert!(menu.update(vec![TrayItem::action("quit", "Quit")]));
    assert_eq!(menu.revision(), 2);
}
