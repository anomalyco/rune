//! Canonical accessibility role lookup in `ui::values::role` (delegated to
//! `rune::a11y::intern_role`).

#[cfg(feature = "compiler")]
use rune::{Cx, Env, Runtime};

use super::role;
#[cfg(feature = "compiler")]
use crate::{Script, Sources};

#[test]
fn role_preserves_legacy_allowlist_and_supports_canonical_aria_roles() {
    let legacy = [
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
    ];
    let extended = [
        "listbox",
        "option",
        "menu",
        "menubar",
        "menuitem",
        "menuitemcheckbox",
        "menuitemradio",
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
        "separator",
        "navigation",
        "main",
        "banner",
        "contentinfo",
        "complementary",
        "form",
        "search",
        "searchbox",
        "article",
        "document",
        "figure",
        "blockquote",
        "note",
        "term",
        "definition",
        "presentation",
        "scrollbar",
        "description-list",
        "toggle",
        "swatch",
        "segmented",
        "terminal",
        "code",
        "canvas",
        "window",
        "paragraph",
        "label",
        "text",
        "icon",
        "image",
    ];
    for name in legacy.into_iter().chain(extended) {
        let owned = name.to_owned();
        let resolved = role(&owned).unwrap_or_else(|| panic!("expected canonical role {name:?}"));
        assert_eq!(resolved, name);
        assert_eq!(
            resolved,
            rune::a11y::intern_role(&owned).expect("canonical")
        );
    }

    for invalid in [
        "", "widget", "BUTTON", "Button", "ListBox", "OPTION", "Timer", "listbox ", " option",
        "list_box",
    ] {
        assert_eq!(role(invalid), None, "expected None for {invalid:?}");
    }
}

#[test]
#[cfg(feature = "compiler")]
fn js_ui_box_accepts_canonical_roles_and_rejects_wrong_case_or_unknown() {
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    render() {
        return ui.col({ w: 300, h: 400 }, [
            ui.box({ key: "lb", role: "listbox", label: "Items", w: 100, h: 40 }, [
                ui.box({ key: "opt", role: "option", label: "First", w: 100, h: 20 }),
            ]),
            ui.box({ key: "tmr", role: "timer", label: "Countdown", w: 100, h: 20 }),
            ui.box({ key: "mnu", role: "menu", label: "Actions", w: 100, h: 40 }, [
                ui.box({ key: "mi", role: "menuitem", label: "Copy", w: 100, h: 20 }),
            ]),
            ui.box({ key: "tp", role: "tabpanel", label: "Details", w: 100, h: 20 }),
            ui.box({ key: "sep", role: "separator", label: "Divider", w: 100, h: 1 }),
            ui.box({ key: "adlg", role: "alertdialog", label: "Confirm", w: 100, h: 20 }),
            ui.box({ key: "mtr", role: "meter", label: "Usage", w: 100, h: 20 }),
            ui.box({ key: "fd", role: "feed", label: "Stream", w: 100, h: 20 }),
            ui.box({ key: "lg", role: "log", label: "Events", w: 100, h: 20 }),
        ]);
    },
};
"#;
    let script = Script::new("canonical_roles", Sources::single(src));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.log().is_empty(),
        "unexpected logs: {:?}",
        rt.state.log()
    );

    let elements = rt.elements();
    let tree = rt.accessibility_json();
    let role_in_a11y = |key: &str| -> Option<&str> {
        let mut stack = vec![&tree];
        while let Some(node) = stack.pop() {
            if node.get("key").and_then(|k| k.as_str()) == Some(key) {
                return node.get("role").and_then(|r| r.as_str());
            }
            if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
                stack.extend(children);
            }
        }
        None
    };

    for (key, rune_role, ak_role) in [
        ("lb", "listbox", "list-box"),
        ("opt", "option", "list-box-option"),
        ("tmr", "timer", "timer"),
        ("mnu", "menu", "menu"),
        ("mi", "menuitem", "menu-item"),
        ("tp", "tabpanel", "tab-panel"),
        ("sep", "separator", "splitter"),
        ("adlg", "alertdialog", "alert-dialog"),
        ("mtr", "meter", "meter"),
        ("fd", "feed", "feed"),
        ("lg", "log", "log"),
    ] {
        let el = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"));
        assert_eq!(el.role, rune_role, "Rune role for {key}");
        assert_eq!(role_in_a11y(key), Some(ak_role), "AccessKit role for {key}");
    }

    for bad_role in ["ListBox", "TIMER", "widget", ""] {
        let bad_src = format!(
            r#"const ui = require("@rune/ui"); module.exports = {{ render() {{ return ui.box({{ role: {bad_role:?} }}); }} }};"#
        );
        let bad = Script::new("bad_role_case", Sources::single(bad_src));
        let _ = bad.render_uncached::<()>("render", true);
        let expected = format!("unknown role {bad_role}");
        assert!(
            bad.log().iter().any(|l| l.message.contains(&expected)),
            "expected {expected:?} in {:?}",
            bad.log()
        );
    }
}
