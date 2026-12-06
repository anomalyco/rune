use std::collections::HashSet;

use super::*;

fn cx() -> RoleCtx {
    RoleCtx { pressable: false, focusable: false, input: false, multiline: false, secure: false, scrolls: false, modal: false,
        default_button: false, labelled: false, keyed: false, has_text: false, image: false }
}

#[test]
fn maps_aria_roles_and_rune_component_roles() {
    assert_eq!(map("button", &cx()), Some(Role::Button));
    assert_eq!(map("button", &RoleCtx { default_button: true, ..cx() }), Some(Role::DefaultButton));
    assert_eq!(map("switch", &cx()), Some(Role::Switch));
    assert_eq!(map("option", &cx()), Some(Role::ListBoxOption));
    assert_eq!(map("progressbar", &cx()), Some(Role::ProgressIndicator));
    assert_eq!(map("segmented", &cx()), Some(Role::RadioGroup));
    assert_eq!(map("none", &RoleCtx { pressable: true, ..cx() }), None);
    assert_eq!(map("scrollbar", &cx()), Some(Role::ScrollBar));
    assert_eq!(map("scrollbar", &RoleCtx { pressable: true, focusable: true, ..cx() }), Some(Role::ScrollBar));
}

#[test]
fn text_fields_take_their_kind_from_the_editor() {
    let field = RoleCtx { input: true, ..cx() };
    assert_eq!(map("textbox", &field), Some(Role::TextInput));
    assert_eq!(map("searchbox", &field), Some(Role::SearchInput));
    assert_eq!(map("combobox", &field), Some(Role::EditableComboBox));
    assert_eq!(map("spinbutton", &field), Some(Role::SpinButton));
    assert_eq!(map("combobox", &cx()), Some(Role::ComboBox));
    assert_eq!(map("textbox", &RoleCtx { multiline: true, ..field }), Some(Role::MultilineTextInput));
    assert_eq!(map("textbox", &RoleCtx { secure: true, ..field }), Some(Role::PasswordInput));
    assert_eq!(map("combobox", &RoleCtx { secure: true, ..field }), Some(Role::PasswordInput));
    assert_eq!(map("spinbutton", &RoleCtx { secure: true, ..field }), Some(Role::PasswordInput));
    assert_eq!(focus_role(Role::EditableComboBox), "combobox");
    assert_eq!(focus_role(Role::SpinButton), "spinbutton");
}

#[test]
fn plain_boxes_join_their_parent_unless_they_mean_something() {
    assert_eq!(map("group", &cx()), None);
    assert_eq!(map("group", &RoleCtx { keyed: true, ..cx() }), Some(Role::Group));
    assert_eq!(map("group", &RoleCtx { scrolls: true, ..cx() }), Some(Role::ScrollView));
    assert_eq!(map("group", &RoleCtx { pressable: true, focusable: true, ..cx() }), Some(Role::Button));
    assert_eq!(map("group", &RoleCtx { pressable: true, ..cx() }), None);
    assert_eq!(map("group", &RoleCtx { modal: true, ..cx() }), Some(Role::Dialog));
    assert_eq!(map("icon", &cx()), None);
    assert_eq!(map("icon", &RoleCtx { labelled: true, ..cx() }), Some(Role::Image));
    assert_eq!(map("whatever", &RoleCtx { pressable: true, focusable: true, ..cx() }), Some(Role::Button));
    assert_eq!(map("whatever", &RoleCtx { pressable: true, ..cx() }), Some(Role::Group));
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
        assert!(seen.insert(row.name), "duplicate role in ROLES: {}", row.name);
        assert_eq!(index(row.name), Some(i as u8), "index mismatch for {}", row.name);
        let tag = crate::el::RoleTag::of(row.name).expect("RoleTag covers every ROLES row");
        assert_eq!(tag.name(), Some(row.name));
        if let Some(aria) = row.container_aria {
            assert_eq!(row.container_tag, Some("div"), "container_aria role {} should use div tag", row.name);
            assert_eq!(aria, row.name);
        }
        if let Some(ctrl) = row.web_control_role {
            assert_eq!(ctrl, row.name);
            assert!(row.warn_nameless, "web control role {} should warn when nameless", row.name);
            if let AkRole::Fixed(ak) = row.ak {
                assert_eq!(focus_role(ak), ctrl, "focus_role disagrees with web_control_role for {}", row.name);
            }
        }
        if let AkRole::Fixed(ak) = row.ak {
            assert!(!(named_from_content(ak) && named_by_accesskit(ak)),
                "role {ak:?} cannot be named both by Rune and by AccessKit");
        }
    }
    assert!(!(named_from_content(Role::Button) && named_by_accesskit(Role::Button)));
    assert!(!(named_from_content(Role::DefaultButton) && named_by_accesskit(Role::DefaultButton)));
}

#[test]
fn canonical_table_preserves_web_and_warning_projections() {
    let warn: Vec<&str> = ROLES.iter().filter(|r| r.warn_nameless).map(|r| r.name).collect();
    assert_eq!(warn.len(), 19);
    for name in ["button", "toggle", "swatch", "sidebar-toggle", "checkbox", "switch", "radio", "segment", "link",
        "tab", "menuitem", "menuitemcheckbox", "menuitemradio", "option", "treeitem", "slider", "combobox", "spinbutton", "scrollbar"] {
        assert!(warn_nameless(name), "expected warn_nameless({name})");
    }
    let pointer: Vec<&str> = ROLES.iter().filter(|r| r.takes_pointer).map(|r| r.name).collect();
    assert_eq!(pointer.len(), 16);
    for name in ["button", "link", "tab", "checkbox", "switch", "radio", "combobox", "option",
        "menuitem", "menuitemcheckbox", "menuitemradio", "slider", "spinbutton", "scrollbar", "textbox", "searchbox"] {
        assert!(takes_pointer(name), "expected takes_pointer({name})");
    }
    assert_eq!(container_tag("navigation"), Some("nav"));
    assert_eq!(container_tag("banner"), Some("header"));
    assert_eq!(container_tag("contentinfo"), Some("footer"));
    assert_eq!(container_tag("region"), Some("section"));
    assert_eq!(container_tag("complementary"), Some("aside"));
    assert_eq!(container_tag("list"), Some("ul"));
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
    for role in ["menu", "menubar", "tree", "treegrid", "tabpanel", "toolbar", "grid", "gridcell", "rowgroup", "form", "search"] {
        assert_eq!(container_tag(role), Some("div"), "expected div container_tag({role})");
        assert_eq!(container_aria(role), Some(role), "expected container_aria({role})");
    }
    assert_eq!(container_aria("main"), None);
    assert_eq!(web_control_role("option"), Some("option"));
    assert_eq!(web_control_role("combobox"), Some("combobox"));
    assert_eq!(web_control_role("slider"), Some("slider"));
    assert_eq!(web_control_role("spinbutton"), Some("spinbutton"));
    assert_eq!(web_control_role("scrollbar"), Some("scrollbar"));
    assert_eq!(web_control_role("button"), None);
    assert_eq!(focus_role(Role::ScrollBar), "scrollbar");
    assert_eq!(default_live("status"), Some(LiveRegion::Polite));
    assert_eq!(default_live("log"), Some(LiveRegion::Polite));
    assert_eq!(default_live("alert"), Some(LiveRegion::Assertive));
    assert_eq!(default_live("region"), None);
    assert_eq!(focus_role(Role::DefaultButton), "button");
    assert_eq!(focus_role(Role::Terminal), "textbox");
    assert_eq!(focus_role(Role::Cell), "gridcell");
    assert_eq!(focus_role(Role::Image), "img");
    assert_eq!(focus_role(Role::List), "group");
}
