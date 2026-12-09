//! Unit and runtime tests ensuring `ui::values::role` stays locked to `rune::a11y`'s canonical
//! role table (`intern_role` / `known_roles`).

use std::collections::HashSet;

use rune::accesskit::Role;
use rune::{Cx, Env, Runtime};

use crate::{Script, Sources};

#[test]
fn role_accepts_every_canonical_rune_role() {
    let iter = rune::a11y::known_roles();
    let expected_len = iter.len();
    let roles: Vec<&'static str> = iter.collect();
    assert_eq!(roles.len(), expected_len);
    assert!(!roles.is_empty());

    let mut seen = HashSet::with_capacity(roles.len());
    for &expected in &roles {
        assert!(!expected.is_empty());
        assert!(
            expected
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-'),
            "expected lowercase ASCII kebab-case role name, got {expected:?}"
        );
        assert!(seen.insert(expected), "duplicate canonical role {expected:?}");

        let dynamic = String::from(expected);
        let interned = super::role(dynamic.as_str())
            .unwrap_or_else(|| panic!("ui::values::role rejected canonical role {expected:?}"));
        assert_eq!(interned, expected);
        assert!(
            std::ptr::eq(interned, expected),
            "role({expected:?}) must return the canonical &'static str slice"
        );
        assert_eq!(Some(interned), rune::a11y::intern_role(dynamic.as_str()));
    }

    // Legacy 24-entry allowlist plus WAI-ARIA roles and Rune component aliases previously rejected.
    let must_accept = [
        // Original 24
        "none",
        "group",
        "region",
        "button",
        "link",
        "switch",
        "checkbox",
        "radio",
        "tab",
        "tablist",
        "list",
        "listitem",
        "heading",
        "img",
        "status",
        "timer",
        "alert",
        "slider",
        "spinbutton",
        "textbox",
        "progressbar",
        "dialog",
        "combobox",
        "tooltip",
        // Previously rejected WAI-ARIA roles
        "listbox",
        "option",
        "menu",
        "menuitem",
        "menuitemcheckbox",
        "menuitemradio",
        "menubar",
        "tree",
        "treeitem",
        "treegrid",
        "radiogroup",
        "toolbar",
        "table",
        "row",
        "rowgroup",
        "cell",
        "columnheader",
        "rowheader",
        "grid",
        "gridcell",
        "tabpanel",
        "alertdialog",
        "log",
        "feed",
        "meter",
        "scrollbar",
        "search",
        "searchbox",
        "separator",
        "presentation",
        "main",
        "navigation",
        "banner",
        "complementary",
        "contentinfo",
        "form",
        "article",
        "document",
        "figure",
        "note",
        "blockquote",
        "code",
        "paragraph",
        "term",
        "definition",
        "description-list",
        // Rune component role aliases present in the canonical table
        "text",
        "icon",
        "image",
        "list-marker",
        "mark",
        "segment",
        "window",
        "canvas",
        "terminal",
        "toggle",
        "swatch",
        "sidebar-toggle",
        "segmented",
        "section-header",
        "label",
        "sidebar-list",
        "sidebar-grip",
    ];
    for name in must_accept {
        let dynamic = String::from(name);
        assert_eq!(
            super::role(dynamic.as_str()),
            Some(name),
            "expected role {name:?} to be accepted"
        );
    }
}

#[test]
fn role_rejects_unknown_empty_padded_and_wrong_case_names() {
    for bad in [
        "",
        " ",
        " listbox",
        "listbox ",
        "Listbox",
        "LISTBOX",
        "Button",
        "widget",
        "command",
        "composite",
        "input",
        "landmark",
        "range",
        "roletype",
        "section",
        "sectionhead",
        "select",
        "structure",
        "unknown",
        "list_box",
        "role\0",
    ] {
        assert_eq!(super::role(bad), None, "expected role {bad:?} to be rejected");
    }
}

#[test]
fn script_renders_all_canonical_roles_and_maps_aria_roles_to_accesskit() {
    let roles: Vec<&'static str> = rune::a11y::known_roles().collect();
    let mut src = String::from(
        "const ui = require(\"@rune/ui\");\nmodule.exports = {\n    render() {\n        return ui.col({ w: 300, h: 2000 }, [\n",
    );
    for &r in &roles {
        src.push_str(&format!(
            "            ui.box({{ key: \"r_{r}\", role: \"{r}\", label: \"{r}\", w: 40, h: 12 }}),\n"
        ));
    }
    src.push_str("        ]);\n    },\n};\n");

    let script = Script::new("all_roles", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (320.0, 2000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );

    let elements = rt.elements();
    for &r in &roles {
        let key = format!("r_{r}");
        let el = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key.as_str()))
            .unwrap_or_else(|| panic!("missing rendered element for role {r:?}"));
        assert_eq!(el.role, r, "element {key} Rune role mismatch");
    }

    let tree = rt.accessibility_tree();
    let ak_role = |key: &str| -> Option<Role> {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(_, n)| n.role())
    };
    let expected_ak = [
        ("listbox", Role::ListBox),
        ("option", Role::ListBoxOption),
        ("menu", Role::Menu),
        ("menuitem", Role::MenuItem),
        ("menuitemcheckbox", Role::MenuItemCheckBox),
        ("menuitemradio", Role::MenuItemRadio),
        ("menubar", Role::MenuBar),
        ("tree", Role::Tree),
        ("treeitem", Role::TreeItem),
        ("treegrid", Role::TreeGrid),
        ("radiogroup", Role::RadioGroup),
        ("toolbar", Role::Toolbar),
        ("table", Role::Table),
        ("row", Role::Row),
        ("rowgroup", Role::RowGroup),
        ("cell", Role::Cell),
        ("columnheader", Role::ColumnHeader),
        ("rowheader", Role::RowHeader),
        ("grid", Role::Grid),
        ("gridcell", Role::GridCell),
        ("tabpanel", Role::TabPanel),
        ("alertdialog", Role::AlertDialog),
        ("log", Role::Log),
        ("feed", Role::Feed),
        ("meter", Role::Meter),
        ("scrollbar", Role::ScrollBar),
        ("search", Role::Search),
        ("searchbox", Role::Group),
        ("separator", Role::Splitter),
        ("main", Role::Main),
        ("navigation", Role::Navigation),
        ("banner", Role::Banner),
        ("complementary", Role::Complementary),
        ("contentinfo", Role::ContentInfo),
        ("form", Role::Form),
        ("article", Role::Article),
        ("document", Role::Document),
        ("figure", Role::Figure),
        ("note", Role::Note),
        ("blockquote", Role::Blockquote),
        ("code", Role::Code),
        ("paragraph", Role::Paragraph),
        ("term", Role::Term),
        ("definition", Role::Definition),
        ("description-list", Role::DescriptionList),
    ];
    for (role_name, expected) in expected_ak {
        let key = format!("r_{role_name}");
        assert_eq!(
            ak_role(key.as_str()),
            Some(expected),
            "AccessKit role mismatch for {role_name:?}"
        );
    }
    assert_eq!(ak_role("r_none"), None, "role \"none\" must be omitted");
    assert_eq!(
        ak_role("r_presentation"),
        None,
        "role \"presentation\" must be omitted"
    );

    let bad = Script::new(
        "bad_role",
        Sources::single(
            r#"const ui = require("@rune/ui"); module.exports = { render() { return ui.box({ role: "listbox-invalid" }); } };"#,
        ),
    );
    let mut bad_rt = Runtime::new(
        bad,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    bad_rt.frame(0.0);
    assert!(
        bad_rt
            .state
            .log()
            .iter()
            .any(|l| l.message.contains("unknown role listbox-invalid")),
        "unknown role must log an error, got {:?}",
        bad_rt.state.log()
    );
}
