use std::collections::HashSet;

use super::*;

fn cx() -> RoleCtx {
    RoleCtx {
        pressable: false,
        focusable: false,
        input: false,
        multiline: false,
        secure: false,
        scrolls: false,
        modal: false,
        default_button: false,
        labelled: false,
        keyed: false,
        has_text: false,
        image: false,
    }
}

#[test]
fn maps_aria_roles_and_rune_component_roles() {
    assert_eq!(map("button", &cx()), Some(Role::Button));
    assert_eq!(
        map(
            "button",
            &RoleCtx {
                default_button: true,
                ..cx()
            }
        ),
        Some(Role::DefaultButton)
    );
    assert_eq!(map("switch", &cx()), Some(Role::Switch));
    assert_eq!(map("option", &cx()), Some(Role::ListBoxOption));
    assert_eq!(map("progressbar", &cx()), Some(Role::ProgressIndicator));
    assert_eq!(map("segmented", &cx()), Some(Role::RadioGroup));
    assert_eq!(
        map(
            "none",
            &RoleCtx {
                pressable: true,
                ..cx()
            }
        ),
        None
    );
    assert_eq!(map("scrollbar", &cx()), Some(Role::ScrollBar));
    assert_eq!(
        map(
            "scrollbar",
            &RoleCtx {
                pressable: true,
                focusable: true,
                ..cx()
            }
        ),
        Some(Role::ScrollBar)
    );
}

#[test]
fn text_fields_take_their_kind_from_the_editor() {
    let field = RoleCtx {
        input: true,
        ..cx()
    };
    assert_eq!(map("textbox", &field), Some(Role::TextInput));
    assert_eq!(map("searchbox", &field), Some(Role::SearchInput));
    assert_eq!(map("combobox", &field), Some(Role::EditableComboBox));
    assert_eq!(map("spinbutton", &field), Some(Role::SpinButton));
    assert_eq!(map("combobox", &cx()), Some(Role::ComboBox));
    assert_eq!(
        map(
            "textbox",
            &RoleCtx {
                multiline: true,
                ..field
            }
        ),
        Some(Role::MultilineTextInput)
    );
    assert_eq!(
        map(
            "textbox",
            &RoleCtx {
                secure: true,
                ..field
            }
        ),
        Some(Role::PasswordInput)
    );
    assert_eq!(
        map(
            "combobox",
            &RoleCtx {
                secure: true,
                ..field
            }
        ),
        Some(Role::PasswordInput)
    );
    assert_eq!(
        map(
            "spinbutton",
            &RoleCtx {
                secure: true,
                ..field
            }
        ),
        Some(Role::PasswordInput)
    );
    assert_eq!(focus_role(Role::EditableComboBox), "combobox");
    assert_eq!(focus_role(Role::SpinButton), "spinbutton");
}

#[test]
fn plain_boxes_join_their_parent_unless_they_mean_something() {
    assert_eq!(map("group", &cx()), None);
    assert_eq!(
        map(
            "group",
            &RoleCtx {
                keyed: true,
                ..cx()
            }
        ),
        Some(Role::Group)
    );
    assert_eq!(
        map(
            "group",
            &RoleCtx {
                scrolls: true,
                ..cx()
            }
        ),
        Some(Role::ScrollView)
    );
    assert_eq!(
        map(
            "group",
            &RoleCtx {
                pressable: true,
                focusable: true,
                ..cx()
            }
        ),
        Some(Role::Button)
    );
    assert_eq!(
        map(
            "group",
            &RoleCtx {
                pressable: true,
                ..cx()
            }
        ),
        None
    );
    assert_eq!(
        map(
            "group",
            &RoleCtx {
                modal: true,
                ..cx()
            }
        ),
        Some(Role::Dialog)
    );
    assert_eq!(map("icon", &cx()), None);
    assert_eq!(
        map(
            "icon",
            &RoleCtx {
                labelled: true,
                ..cx()
            }
        ),
        Some(Role::Image)
    );
    assert_eq!(
        map(
            "whatever",
            &RoleCtx {
                pressable: true,
                focusable: true,
                ..cx()
            }
        ),
        Some(Role::Button)
    );
    assert_eq!(
        map(
            "whatever",
            &RoleCtx {
                pressable: true,
                ..cx()
            }
        ),
        Some(Role::Group)
    );
}

#[test]
fn names_are_kebab_case() {
    assert_eq!(name(Role::ListBoxOption), "list-box-option");
    assert_eq!(name(Role::Button), "button");
}

#[test]
fn canonical_table_is_unique_complete_and_consistent() {
    let mut seen = HashSet::new();
    for (i, row) in ROLES.iter().enumerate() {
        assert!(
            seen.insert(row.name),
            "duplicate role in ROLES: {}",
            row.name
        );
        assert_eq!(
            index(row.name),
            Some(i as u8),
            "index mismatch for {}",
            row.name
        );
        let tag = crate::el::RoleTag::of(row.name).expect("RoleTag covers every ROLES row");
        assert_eq!(tag.name(), Some(row.name));
        if let Some(aria) = row.container_aria {
            assert_eq!(
                row.container_tag,
                Some("div"),
                "container_aria role {} should use div tag",
                row.name
            );
            assert_eq!(aria, row.name);
        }
        if let Some(ctrl) = row.web_control_role {
            assert_eq!(ctrl, row.name);
            assert!(
                row.warn_nameless,
                "web control role {} should warn when nameless",
                row.name
            );
            if let AkRole::Fixed(ak) = row.ak {
                assert_eq!(
                    focus_role(ak),
                    ctrl,
                    "focus_role disagrees with web_control_role for {}",
                    row.name
                );
            }
        }
        if let AkRole::Fixed(ak) = row.ak {
            assert!(
                !(named_from_content(ak) && named_by_bridge(ak)),
                "role {ak:?} cannot be named both by Rune and by AccessKit"
            );
        }
    }
    assert!(!(named_from_content(Role::Button) && named_by_bridge(Role::Button)));
    assert!(!(named_from_content(Role::DefaultButton) && named_by_bridge(Role::DefaultButton)));
}

#[test]
fn canonical_table_preserves_web_and_warning_projections() {
    let warn: Vec<&str> = ROLES
        .iter()
        .filter(|r| r.warn_nameless)
        .map(|r| r.name)
        .collect();
    assert_eq!(warn.len(), 19);
    for name in [
        "button",
        "toggle",
        "swatch",
        "sidebar-toggle",
        "checkbox",
        "switch",
        "radio",
        "segment",
        "link",
        "tab",
        "menuitem",
        "menuitemcheckbox",
        "menuitemradio",
        "option",
        "treeitem",
        "slider",
        "combobox",
        "spinbutton",
        "scrollbar",
    ] {
        assert!(warn_nameless(name), "expected warn_nameless({name})");
    }
    let pointer: Vec<&str> = ROLES
        .iter()
        .filter(|r| r.takes_pointer)
        .map(|r| r.name)
        .collect();
    assert_eq!(pointer.len(), 16);
    for name in [
        "button",
        "link",
        "tab",
        "checkbox",
        "switch",
        "radio",
        "combobox",
        "option",
        "menuitem",
        "menuitemcheckbox",
        "menuitemradio",
        "slider",
        "spinbutton",
        "scrollbar",
        "textbox",
        "searchbox",
    ] {
        assert!(takes_pointer(name), "expected takes_pointer({name})");
    }
    assert_eq!(container_tag("navigation"), Some("nav"));
    assert_eq!(container_tag("banner"), Some("header"));
    assert_eq!(container_tag("contentinfo"), Some("footer"));
    assert_eq!(container_tag("region"), Some("section"));
    assert_eq!(container_tag("complementary"), Some("aside"));
    assert_eq!(container_tag("list"), Some("ul"));
    assert_eq!(container_tag("sidebar-list"), Some("ul"));
    assert_eq!(container_aria("sidebar-list"), None);
    assert_eq!(container_tag("blockquote"), Some("blockquote"));
    assert_eq!(container_aria("blockquote"), None);
    assert_eq!(container_tag("listitem"), Some("li"));
    assert_eq!(container_tag("description-list"), Some("dl"));
    assert_eq!(container_aria("description-list"), None);
    assert_eq!(map("description-list", &cx()), Some(Role::DescriptionList));
    assert_eq!(container_tag("term"), Some("dt"));
    assert_eq!(container_aria("term"), None);
    assert_eq!(map("term", &cx()), Some(Role::Term));
    assert_eq!(focus_role(Role::Term), "term");
    assert_eq!(container_tag("definition"), Some("dd"));
    assert_eq!(container_aria("definition"), None);
    assert_eq!(map("definition", &cx()), Some(Role::Definition));
    assert_eq!(focus_role(Role::Definition), "definition");
    assert_eq!(container_tag("dialog"), Some("div"));
    assert_eq!(container_aria("dialog"), Some("dialog"));
    assert_eq!(container_tag("menu"), Some("div"));
    assert_eq!(container_aria("menu"), Some("menu"));
    assert_eq!(container_tag("tablist"), Some("div"));
    assert_eq!(container_aria("tablist"), Some("tablist"));
    assert_eq!(container_tag("radiogroup"), Some("div"));
    assert_eq!(container_aria("radiogroup"), Some("radiogroup"));
    assert_eq!(container_tag("status"), Some("div"));
    assert_eq!(container_aria("status"), Some("status"));
    assert_eq!(container_tag("alert"), Some("div"));
    assert_eq!(container_aria("alert"), Some("alert"));
    assert_eq!(container_tag("log"), Some("div"));
    assert_eq!(container_aria("log"), Some("log"));
    assert_eq!(container_tag("feed"), Some("div"));
    assert_eq!(container_aria("feed"), Some("feed"));
    assert_eq!(map("feed", &cx()), Some(Role::Feed));
    assert!(ordered_set(Role::Feed));
    assert_eq!(default_live("feed"), None);
    assert_eq!(focus_role(Role::Article), "article");
    assert_eq!(focus_role(Role::Feed), "feed");
    assert_eq!(focus_role(Role::Log), "log");
    assert_eq!(container_aria("table"), Some("table"));
    for role in [
        "menu",
        "menubar",
        "tree",
        "treegrid",
        "tabpanel",
        "toolbar",
        "grid",
        "gridcell",
        "rowgroup",
        "form",
        "search",
        "note",
        "code",
        "separator",
        "document",
    ] {
        assert_eq!(
            container_tag(role),
            Some("div"),
            "expected div container_tag({role})"
        );
        assert_eq!(
            container_aria(role),
            Some(role),
            "expected container_aria({role})"
        );
    }
    assert_eq!(container_aria("main"), None);
    assert_eq!(web_control_role("option"), Some("option"));
    assert_eq!(web_control_role("combobox"), Some("combobox"));
    assert_eq!(web_control_role("slider"), Some("slider"));
    assert_eq!(web_control_role("spinbutton"), Some("spinbutton"));
    assert_eq!(web_control_role("scrollbar"), Some("scrollbar"));
    assert_eq!(web_control_role("link"), Some("link"));
    assert_eq!(web_control_role("button"), None);
    assert_eq!(focus_role(Role::ScrollBar), "scrollbar");
    assert_eq!(default_live("status"), Some(LiveRegion::Polite));
    assert_eq!(default_live("log"), Some(LiveRegion::Polite));
    assert_eq!(default_live("alert"), Some(LiveRegion::Assertive));
    assert_eq!(default_live("region"), None);
    assert_eq!(focus_role(Role::DefaultButton), "button");
    assert_eq!(focus_role(Role::Terminal), "textbox");
    assert_eq!(focus_role(Role::Cell), "cell");
    assert_eq!(focus_role(Role::GridCell), "gridcell");
    assert_eq!(focus_role(Role::ColumnHeader), "columnheader");
    assert_eq!(focus_role(Role::RowHeader), "rowheader");
    assert_eq!(focus_role(Role::Image), "img");
    assert_eq!(focus_role(Role::ListBox), "listbox");
    assert_eq!(focus_role(Role::Menu), "menu");
    assert_eq!(focus_role(Role::MenuBar), "menubar");
    assert_eq!(focus_role(Role::Tree), "tree");
    assert_eq!(focus_role(Role::TabList), "tablist");
    assert_eq!(focus_role(Role::TabPanel), "tabpanel");
    assert_eq!(focus_role(Role::RadioGroup), "radiogroup");
    assert_eq!(focus_role(Role::Toolbar), "toolbar");
    assert_eq!(focus_role(Role::Grid), "grid");
    assert_eq!(focus_role(Role::TreeGrid), "treegrid");
    assert_eq!(focus_role(Role::Document), "document");
    assert_eq!(map("application", &cx()), Some(Role::Application));
    assert_eq!(container_tag("application"), Some("div"));
    assert_eq!(container_aria("application"), Some("application"));
    assert_eq!(focus_role(Role::Application), "application");
    assert_eq!(name(Role::Application), "application");
    assert_eq!(intern_role("application"), Some("application"));
    assert_eq!(map("pane", &cx()), Some(Role::Pane));
    assert_eq!(container_tag("pane"), None);
    assert_eq!(container_aria("pane"), None);
    assert_eq!(web_control_role("pane"), None);
    assert_eq!(intern_role("pane"), Some("pane"));
    assert_eq!(map("root_web_area", &cx()), Some(Role::RootWebArea));
    assert_eq!(container_tag("root_web_area"), None);
    assert_eq!(container_aria("root_web_area"), None);
    assert_eq!(web_control_role("root_web_area"), None);
    assert_eq!(intern_role("root_web_area"), Some("root_web_area"));
    assert_eq!(focus_role(Role::List), "group");
}

#[test]
fn separator_role_mapping_keeps_interactive_labelled_or_keyed_and_omits_bare() {
    assert_eq!(map("separator", &cx()), Some(Role::Splitter), "explicit separator is exposed even when unkeyed and unlabelled");
    assert_eq!(map("sidebar-grip", &cx()), None, "bare sidebar-grip stays omitted");
    for role_name in ["separator", "sidebar-grip"] {
        assert_eq!(
            map(
                role_name,
                &RoleCtx {
                    labelled: true,
                    ..cx()
                }
            ),
            Some(Role::Splitter)
        );
        assert_eq!(
            map(
                role_name,
                &RoleCtx {
                    keyed: true,
                    ..cx()
                }
            ),
            Some(Role::Splitter)
        );
        assert_eq!(
            map(
                role_name,
                &RoleCtx {
                    pressable: true,
                    ..cx()
                }
            ),
            Some(Role::Splitter)
        );
        assert_eq!(
            map(
                role_name,
                &RoleCtx {
                    focusable: true,
                    ..cx()
                }
            ),
            Some(Role::Splitter)
        );
        assert_eq!(
            map(
                role_name,
                &RoleCtx {
                    pressable: true,
                    focusable: true,
                    labelled: true,
                    keyed: true,
                    ..cx()
                }
            ),
            Some(Role::Splitter),
        );
    }
    assert!(!ordered_set_item_in(Role::Splitter, Role::List));
}

#[test]
fn separator_nodes_in_accesskit_tree_cover_static_interactive_and_excluded_cases() {
    use super::super::tests_support::{actions, ak_node, find};
    use crate::{Cx, El, Env, Orientation, Runtime, col, el, text};
    use rune_a11y::{Action as Ak, Orientation as AkOrientation};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(320.0, 260.0)
            // Non-pressable labelled + keyed static separator (repro from #4351).
            .child(
                el().key("unread-divider")
                    .role("separator")
                    .label("New messages")
                    .size(300.0, 1.0),
            )
            // Non-pressable labelled unkeyed static separator with explicit horizontal orientation.
            .child(
                el().role("separator")
                    .label("Yesterday")
                    .orientation(Orientation::Horizontal)
                    .size(300.0, 1.0),
            )
            // Non-pressable unlabelled keyed static separator with explicit vertical orientation.
            .child(
                el().key("rail-divider")
                    .role("separator")
                    .orientation(Orientation::Vertical)
                    .size(1.0, 40.0),
            )
            // Unlabelled unkeyed explicit separators (exposed as static Role::Splitter unless a11y_hidden).
            .child(el().role("separator").size(300.0, 1.0))
            .child(el().role("separator").label("   ").size(300.0, 1.0))
            // Explicitly hidden labelled + keyed separator (must stay omitted).
            .child(
                el().key("hidden-divider")
                    .role("separator")
                    .label("Hidden")
                    .a11y_hidden()
                    .size(300.0, 1.0),
            )
            // Interactive pressable + focusable splitter (unchanged behavior).
            .child(
                el().key("pane-splitter")
                    .role("separator")
                    .label("Resize panes")
                    .orientation(Orientation::Vertical)
                    .range_value(240.0, 120.0, 480.0)
                    .range_step(8.0)
                    .focusable(true)
                    .on_press(|_: &mut ()| {})
                    .on_step(|_: &mut (), _, _| {})
                    .size(6.0, 120.0),
            )
            // Keyboard-only focusable separator without key, label, or press handler.
            .child(el().role("separator").focusable(true).size(6.0, 40.0))
            // Static separator inside an ordered list does not affect sibling item numbering.
            .child(
                col()
                    .key("messages")
                    .role("list")
                    .size(300.0, 80.0)
                    .child(
                        el().key("msg-1")
                            .role("listitem")
                            .size(300.0, 20.0)
                            .child(text("First")),
                    )
                    .child(
                        el().key("msg-sep")
                            .role("separator")
                            .label("Today")
                            .size(300.0, 1.0),
                    )
                    .child(
                        el().key("msg-2")
                            .role("listitem")
                            .size(300.0, 20.0)
                            .child(text("Second")),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let splitters: Vec<_> = tree
        .nodes
        .iter()
        .map(|(_, n)| n)
        .filter(|n| n.role() == Role::Splitter)
        .collect();
    assert_eq!(
        splitters.len(),
        8,
        "explicit separators (including bare unkeyed ones) are exposed; only a11y_hidden is omitted"
    );

    let (_, unread) = ak_node(&tree, "unread-divider");
    assert_eq!(unread.role(), Role::Splitter);
    assert_eq!(unread.label(), Some("New messages"));
    assert_eq!(unread.orientation(), None);
    assert!(!unread.supports_action(Ak::Focus));
    assert!(!unread.supports_action(Ak::Click));

    let unkeyed_labelled = splitters
        .iter()
        .find(|n| n.author_id().is_none() && n.label() == Some("Yesterday"))
        .expect("unkeyed labelled separator present");
    assert_eq!(
        unkeyed_labelled.orientation(),
        Some(AkOrientation::Horizontal)
    );
    assert!(!unkeyed_labelled.supports_action(Ak::Focus));
    assert!(!unkeyed_labelled.supports_action(Ak::Click));

    let (_, rail) = ak_node(&tree, "rail-divider");
    assert_eq!(rail.role(), Role::Splitter);
    assert_eq!(rail.label(), None);
    assert_eq!(rail.orientation(), Some(AkOrientation::Vertical));
    assert!(!rail.supports_action(Ak::Focus));
    assert!(!rail.supports_action(Ak::Click));

    assert!(
        tree.nodes
            .iter()
            .all(|(_, n)| n.author_id() != Some("hidden-divider"))
    );

    let (_, interactive) = ak_node(&tree, "pane-splitter");
    assert_eq!(interactive.role(), Role::Splitter);
    assert_eq!(interactive.label(), Some("Resize panes"));
    assert_eq!(interactive.orientation(), Some(AkOrientation::Vertical));
    assert_eq!(interactive.numeric_value(), Some(240.0));
    assert_eq!(interactive.min_numeric_value(), Some(120.0));
    assert_eq!(interactive.max_numeric_value(), Some(480.0));
    assert_eq!(interactive.numeric_value_step(), Some(8.0));
    assert!(interactive.supports_action(Ak::Focus));
    assert!(interactive.supports_action(Ak::Click));
    assert!(interactive.supports_action(Ak::Increment));
    assert!(interactive.supports_action(Ak::Decrement));
    assert!(interactive.supports_action(Ak::SetValue));

    let bare_static = splitters
        .iter()
        .filter(|n| n.author_id().is_none() && n.label().is_none() && !n.supports_action(Ak::Focus))
        .count();
    assert_eq!(bare_static, 2, "unkeyed unlabelled explicit separators stay exposed as static Role::Splitter");
    let focus_only = splitters
        .iter()
        .find(|n| n.author_id().is_none() && n.label().is_none() && n.supports_action(Ak::Focus))
        .expect("bare focusable separator stays Role::Splitter instead of Role::Group");
    assert!(focus_only.supports_action(Ak::Focus));
    assert!(!focus_only.supports_action(Ak::Click));

    let (_, msg_sep) = ak_node(&tree, "msg-sep");
    assert_eq!(msg_sep.role(), Role::Splitter);
    assert_eq!(msg_sep.label(), Some("Today"));
    assert_eq!(msg_sep.position_in_set(), None);
    assert_eq!(ak_node(&tree, "messages").1.children().len(), 3);
    assert!(!ordered_set_item_in(
        msg_sep.role(),
        ak_node(&tree, "messages").1.role()
    ));

    let dump = rt.accessibility_json();
    let unread_json = find(&dump, "unread-divider").expect("unread-divider in JSON");
    assert_eq!(unread_json["role"], "splitter");
    assert_eq!(unread_json["name"], "New messages");
    assert!(actions(unread_json).is_empty());

    let rail_json = find(&dump, "rail-divider").expect("rail-divider in JSON");
    assert_eq!(rail_json["role"], "splitter");
    assert!(rail_json["name"].is_null());
    assert_eq!(rail_json["orientation"], "vertical");
    assert!(actions(rail_json).is_empty());

    assert!(find(&dump, "hidden-divider").is_none());
}

#[test]
fn intern_role_round_trips_every_canonical_role_and_rejects_invalid_and_non_canonical_case() {
    const CONST_TIMER: Option<&'static str> = intern_role("timer");
    const CONST_LISTBOX: Option<&'static str> = intern_role("listbox");
    const CONST_OPTION: Option<&'static str> = intern_role("option");
    const CONST_INVALID: Option<&'static str> = intern_role("widget");
    assert_eq!(CONST_TIMER, Some("timer"));
    assert_eq!(CONST_LISTBOX, Some("listbox"));
    assert_eq!(CONST_OPTION, Some("option"));
    assert_eq!(CONST_INVALID, None);

    for (i, row) in ROLES.iter().enumerate() {
        let owned = row.name.to_owned();
        let interned: &'static str =
            intern_role(&owned).unwrap_or_else(|| panic!("missing role {}", row.name));
        assert_eq!(interned, row.name);
        // `ROLES` is a `const` slice in `rune-el`, so promoted copies need not share an address
        // across crates, CGUs, or optimization boundaries; verify `interned` does not alias the
        // caller's heap buffer without comparing promoted slice addresses.
        assert_ne!(
            interned.as_ptr(),
            owned.as_ptr(),
            "intern_role must not borrow the caller buffer for {}",
            row.name
        );
        assert_eq!(index(&owned), Some(i as u8));
        assert_eq!(spec(&owned).map(|s| s.name), Some(row.name));

        // Exact lowercase only: uppercase and title-case variants must be rejected.
        let upper = row.name.to_ascii_uppercase();
        assert_eq!(
            intern_role(&upper),
            None,
            "uppercase {upper} must return None"
        );
        let mut chars = row.name.chars();
        let first = chars.next().expect("non-empty role").to_ascii_uppercase();
        let title = format!("{first}{}", chars.as_str());
        assert_eq!(
            intern_role(&title),
            None,
            "mixed-case {title} must return None"
        );
    }

    for expected in [
        "checkbox",
        "button",
        "separator",
        "status",
        "alert",
        "tab",
        "tabpanel",
        "dialog",
        "menu",
        "menuitem",
        "timer",
        "listbox",
        "option",
        "tree",
        "treeitem",
        "radiogroup",
        "toolbar",
        "table",
        "row",
        "grid",
        "gridcell",
        "alertdialog",
        "log",
        "feed",
        "meter",
        "presentation",
        "none",
    ] {
        assert_eq!(intern_role(expected), Some(expected));
    }

    let overlong = "a".repeat(64);
    for bad in [
        "",
        "a",
        "ab",
        "widget",
        "button ",
        " button",
        "button\n",
        "listbox\0",
        "list_box",
        "buttön",
        overlong.as_str(),
    ] {
        assert_eq!(intern_role(bad), None, "unexpected match for {bad:?}");
        assert_eq!(index(bad), None, "unexpected index for {bad:?}");
        assert!(spec(bad).is_none(), "unexpected spec for {bad:?}");
    }

    // Verify open-addressing probe lengths stay bounded for constant-time lookup.
    let mask = ROLE_INDEX_LEN - 1;
    let mut max_probes = 0usize;
    for row in ROLES {
        let mut slot = hash_role(row.name.as_bytes()) & mask;
        let mut probes = 1usize;
        while ROLE_INDEX[slot] != EMPTY_SLOT && ROLES[ROLE_INDEX[slot] as usize].name != row.name {
            slot = (slot + 1) & mask;
            probes += 1;
        }
        assert_ne!(ROLE_INDEX[slot], EMPTY_SLOT);
        max_probes = max_probes.max(probes);
    }
    assert!(
        max_probes <= 8,
        "unexpectedly deep probe chain: {max_probes}"
    );
}
