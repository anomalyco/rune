//! Tests for `El::checked` state mapping across selectable roles (`option`, `tab`) and
//! toggleable roles (`checkbox`, `switch`, `radio`, `button`, menu items, `treeitem`),
//! ensuring native AccessKit matches the web accessibility mirror.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_a11y::{Role, Toggled};
use rune_json::json;

use super::tests_support::{ak_node, find, states};
use crate::runtime::web_a11y::A11yMirror;
use crate::{AccessibilityLink, Cx, El, Env, Runtime, col, row, text};

#[test]
fn option_and_tab_checked_map_to_selected_instead_of_toggled() {
    #[derive(Clone, Copy)]
    struct Scene {
        files_checked: bool,
        search_checked: bool,
        active: usize,
    }

    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        col().w_full().gap(4.0)
            // Multi-select listbox in a focus_group where checked state is independent of the
            // active Tab stop (focus_selected).
            .child(
                col().key("list").role("listbox").label("Filters").multiselectable(true).focus_group()
                    .child(
                        row().key("opt-files").role("option").label("Files")
                            .checked(s.files_checked)
                            .focusable(true)
                            .focus_selected(s.active == 0)
                            .size(160.0, 24.0),
                    )
                    .child(
                        row().key("opt-search").role("option").label("Search")
                            .checked(s.search_checked)
                            .focusable(true)
                            .focus_selected(s.active == 1)
                            .size(160.0, 24.0),
                    )
                    .child(
                        row().key("opt-plain").role("option").label("Plain")
                            .focusable(true)
                            .focus_selected(s.active == 2)
                            .size(160.0, 24.0),
                    ),
            )
            // Content-named option outside a focus_group with explicit checked(true/false).
            .child(
                row().key("opt-standalone-on").role("option").checked(true).focusable(true).size(160.0, 24.0)
                    .child(text("Standalone On")),
            )
            .child(
                row().key("opt-standalone-off").role("option").label("Standalone Off").checked(false).focusable(true)
                    .size(160.0, 24.0),
            )
            .child(
                row().key("opt-standalone-unset").role("option").label("Standalone Unset").focusable(true)
                    .size(160.0, 24.0),
            )
            // Tabs with checked(true/false), including checked overriding focus_selected.
            .child(
                row().key("tabs").role("tablist").label("Sections").focus_group()
                    .child(
                        row().key("tab-checked").role("tab").label("Code")
                            .checked(true).focusable(true).focus_selected(false).size(80.0, 24.0),
                    )
                    .child(
                        row().key("tab-unchecked").role("tab").label("Issues")
                            .checked(false).focusable(true).focus_selected(true).size(80.0, 24.0),
                    ),
            )
    }

    // Files is checked(true) while Search is the active focus_selected(true) stop and checked(false).
    let mut rt = Runtime::new(
        Scene { files_checked: true, search_checked: false, active: 1 },
        view,
        (360.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let json = rt.accessibility_json();

    // Multi-select options: label preserved, toggled unset (so macOS AXValue exposes the label,
    // not "true"), and selected reflects checked (winning over focus_selected).
    let (_, files) = ak_node(&tree, "opt-files");
    assert_eq!(files.role(), Role::ListBoxOption);
    assert_eq!(files.label(), Some("Files"));
    assert_eq!(files.value(), None);
    assert_eq!(files.toggled(), None);
    assert_eq!(files.is_selected(), Some(true));

    let files_j = find(&json, "opt-files").unwrap();
    assert_eq!(files_j["name"], "Files");
    let files_states = states(files_j);
    assert!(files_states.contains(&"selected"), "opt-files states: {files_states:?}");
    assert!(!files_states.contains(&"checked") && !files_states.contains(&"unchecked"));

    let (_, search) = ak_node(&tree, "opt-search");
    assert_eq!(search.role(), Role::ListBoxOption);
    assert_eq!(search.label(), Some("Search"));
    assert_eq!(search.value(), None);
    assert_eq!(search.toggled(), None);
    assert_eq!(search.is_selected(), Some(false), "checked(false) must override focus_selected(true)");

    let search_j = find(&json, "opt-search").unwrap();
    assert_eq!(search_j["name"], "Search");
    let search_states = states(search_j);
    assert!(search_states.contains(&"unselected"), "opt-search states: {search_states:?}");
    assert!(!search_states.contains(&"checked") && !search_states.contains(&"unchecked"));

    // Option in a focus_group without checked keeps focus_selected behavior.
    let (_, plain) = ak_node(&tree, "opt-plain");
    assert_eq!(plain.toggled(), None);
    assert_eq!(plain.is_selected(), Some(false));

    // Standalone options outside a focus_group.
    let (_, standalone_on) = ak_node(&tree, "opt-standalone-on");
    assert_eq!(standalone_on.role(), Role::ListBoxOption);
    assert_eq!(standalone_on.label(), Some("Standalone On"));
    assert_eq!(standalone_on.toggled(), None);
    assert_eq!(standalone_on.is_selected(), Some(true));

    let (_, standalone_off) = ak_node(&tree, "opt-standalone-off");
    assert_eq!(standalone_off.role(), Role::ListBoxOption);
    assert_eq!(standalone_off.label(), Some("Standalone Off"));
    assert_eq!(standalone_off.toggled(), None);
    assert_eq!(standalone_off.is_selected(), Some(false));

    let (_, standalone_unset) = ak_node(&tree, "opt-standalone-unset");
    assert_eq!(standalone_unset.toggled(), None);
    assert_eq!(standalone_unset.is_selected(), None);

    // Tabs: checked maps to selected and overrides focus_selected, with toggled unset.
    let (_, tab_on) = ak_node(&tree, "tab-checked");
    assert_eq!(tab_on.role(), Role::Tab);
    assert_eq!(tab_on.label(), Some("Code"));
    assert_eq!(tab_on.toggled(), None);
    assert_eq!(tab_on.is_selected(), Some(true));

    let (_, tab_off) = ak_node(&tree, "tab-unchecked");
    assert_eq!(tab_off.role(), Role::Tab);
    assert_eq!(tab_off.label(), Some("Issues"));
    assert_eq!(tab_off.toggled(), None);
    assert_eq!(tab_off.is_selected(), Some(false));

    let tab_on_j = find(&json, "tab-checked").unwrap();
    assert!(states(tab_on_j).contains(&"selected"));
    assert!(!states(tab_on_j).contains(&"checked"));

    // Web mirror and focus proxy parity for the exact same multi-select listbox scene.
    let mut mirror = A11yMirror::default();
    let web_items: Vec<rune_json::Value> =
        rune_json::parse_owned(rt.web_a11y(&mut mirror).expect("initial web mirror")).unwrap().into_array().expect("json array");
    let web_item = |label: &str| {
        web_items.iter().find(|v| v["t"] == label).unwrap_or_else(|| panic!("missing {label}: {web_items:?}"))
    };
    let w_files = web_item("Files");
    assert_eq!((w_files.get("o"), w_files.get("se"), w_files.get("c")), (Some(&json!("option")), Some(&json!(true)), None));
    let w_search = web_item("Search");
    assert_eq!((w_search.get("o"), w_search.get("se"), w_search.get("c")), (Some(&json!("option")), Some(&json!(false)), None));
    let w_code = web_item("Code");
    assert_eq!((w_code.get("o"), w_code.get("se"), w_code.get("c")), (Some(&json!("tab")), Some(&json!(true)), None));
    let w_issues = web_item("Issues");
    assert_eq!((w_issues.get("o"), w_issues.get("se"), w_issues.get("c")), (Some(&json!("tab")), Some(&json!(false)), None));

    rt.update(|_, tx| tx.focus("opt-files", true));
    rt.frame(0.0);
    let focus_files: rune_json::Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus proxy")).unwrap();
    assert_eq!(
        (focus_files.get("o"), focus_files.get("t"), focus_files.get("s"), focus_files.get("c")),
        (Some(&json!("option")), Some(&json!("Files")), Some(&json!(true)), None),
    );

    // Incremental updates via AccessibilityLink reflect toggling checked on an option.
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(link.service(&mut rt, "Filters").is_some());

    rt.update(|s, _| {
        s.files_checked = false;
        s.search_checked = true;
    });
    rt.frame(0.0);
    let delta = link.service(&mut rt, "Filters").expect("toggling option checked emits update");
    assert!(!delta.nodes.is_empty());

    let updated = rt.accessibility_tree();
    let (_, files_after) = ak_node(&updated, "opt-files");
    assert_eq!((files_after.label(), files_after.toggled(), files_after.is_selected()), (Some("Files"), None, Some(false)));
    let (_, search_after) = ak_node(&updated, "opt-search");
    assert_eq!((search_after.label(), search_after.toggled(), search_after.is_selected()), (Some("Search"), None, Some(true)));
}

#[test]
fn toggleable_controls_keep_toggled_state_unchanged() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().gap(4.0)
            .child(row().key("chk-on").role("checkbox").label("Auto save").checked(true).focusable(true).size(120.0, 24.0))
            .child(row().key("chk-mixed").role("checkbox").label("All files").checked_mixed().focusable(true).size(120.0, 24.0))
            .child(row().key("sw-off").role("switch").label("Notifications").checked(false).focusable(true).size(120.0, 24.0))
            .child(row().key("btn-on").role("button").label("Bold").checked(true).focusable(true).size(80.0, 24.0))
            .child(row().key("radio-on").role("radio").label("Fast").checked(true).focusable(true).size(80.0, 24.0))
            .child(row().key("radio-focus").role("radio").label("Slow").focus_selected(true).focusable(true).size(80.0, 24.0))
            .child(row().key("mi-chk").role("menuitemcheckbox").label("Wrap").checked(true).focusable(true).size(120.0, 24.0))
            .child(row().key("mi-rad").role("menuitemradio").label("Dark").checked(false).focusable(true).size(120.0, 24.0))
            .child(row().key("tree-chk").role("treeitem").label("src").checked(true).focus_selected(true).focusable(true).size(120.0, 24.0))
    }

    let mut rt = Runtime::new((), view, (320.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();

    for (key, expected_role, expected_toggled) in [
        ("chk-on", Role::CheckBox, Toggled::True),
        ("chk-mixed", Role::CheckBox, Toggled::Mixed),
        ("sw-off", Role::Switch, Toggled::False),
        ("btn-on", Role::Button, Toggled::True),
        ("radio-on", Role::RadioButton, Toggled::True),
        ("radio-focus", Role::RadioButton, Toggled::True),
        ("mi-chk", Role::MenuItemCheckBox, Toggled::True),
        ("mi-rad", Role::MenuItemRadio, Toggled::False),
    ] {
        let (_, node) = ak_node(&tree, key);
        assert_eq!(node.role(), expected_role, "{key} role");
        assert_eq!(node.toggled(), Some(expected_toggled), "{key} toggled");
        assert_eq!(node.is_selected(), None, "{key} should not set selected");
    }

    // TreeItem supports both aria-checked (toggled) and aria-selected (selected).
    let (_, tree_item) = ak_node(&tree, "tree-chk");
    assert_eq!(tree_item.role(), Role::TreeItem);
    assert_eq!(tree_item.toggled(), Some(Toggled::True));
    assert_eq!(tree_item.is_selected(), Some(true));
}
