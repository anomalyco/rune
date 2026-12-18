//! Tooltip fallback naming (HTML `title` / AccName 1.2): an element with no accessible name
//! takes its non-blank, non-truncation `El::help` tooltip as its name and does not repeat it as
//! its description; an element that already has a name keeps tooltip-as-description behaviour.

use crate::edit::TextEdit;
use crate::{Color, Cx, El, Env, HelpKey, Icon, Runtime, col, el, icon, row, text, text_input};

use super::tests_support::{ak_node, find};

const ROTATE_ICON: Icon = Icon {
    name: "test-rotate",
    view: 16.0,
    body: r#"<path d="M3 8a5 5 0 1 1 5 5" fill="none" stroke="currentColor" stroke-width="1.5"/>"#,
};

#[test]
fn icon_only_button_takes_help_as_name_and_skips_description() {
    #[derive(Default)]
    struct S;
    let mut rt = Runtime::new(S, |_: &S, _: &mut Cx<S>| {
        col().size(400.0, 300.0)
            // Icon-only button: no label, no text -> help supplies name, description is omitted.
            .child(
                row().key("rotate").role("button").help("Rotate").on_press(|_: &mut S| {})
                    .child(icon(&ROTATE_ICON, 16.0).key("rotate-ic").size(16.0, 16.0)),
            )
            // Icon-only button with explicit description: help supplies name, explicit description stays.
            .child(
                row().key("rotate-desc").role("button").help("Rotate").description("Turns 90 degrees").on_press(|_: &mut S| {})
                    .child(icon(&ROTATE_ICON, 16.0).size(16.0, 16.0)),
            )
            // Button with both explicit label and help: keeps label as name and help as description.
            .child(
                row().key("turn").role("button").label("Turn").help("Rotate").on_press(|_: &mut S| {})
                    .child(icon(&ROTATE_ICON, 16.0).size(16.0, 16.0)),
            )
            // Button with keycap help and no label: help_words supplies name, description is omitted.
            .child(
                row().key("shortcut").role("button").help("Search").help_keys([HelpKey::cmd(), HelpKey::text("K")]).on_press(|_: &mut S| {})
                    .child(icon(&ROTATE_ICON, 16.0).size(16.0, 16.0)),
            )
    }, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let (_, rot) = ak_node(&tree, "rotate");
    assert_eq!(rot.label(), Some("Rotate"));
    assert_eq!(rot.description(), None);
    assert!(rot.children().is_empty(), "nameless keyed icon collapses into tooltip-named button");

    let (_, rot_desc) = ak_node(&tree, "rotate-desc");
    assert_eq!(rot_desc.label(), Some("Rotate"));
    assert_eq!(rot_desc.description(), Some("Turns 90 degrees"));

    let (_, turn) = ak_node(&tree, "turn");
    assert_eq!(turn.label(), Some("Turn"));
    assert_eq!(turn.description(), Some("Rotate"));

    let (_, shortcut) = ak_node(&tree, "shortcut");
    assert_eq!(shortcut.label(), Some("Search ⌘ K"));
    assert_eq!(shortcut.description(), None);

    let json = rt.accessibility_json();
    assert_eq!(find(&json, "rotate").unwrap()["name"], "Rotate");
    assert!(find(&json, "rotate").unwrap()["description"].is_null());
    assert_eq!(find(&json, "turn").unwrap()["name"], "Turn");
    assert_eq!(find(&json, "turn").unwrap()["description"], "Rotate");
}

#[test]
fn existing_content_text_or_labelled_by_wins_over_help() {
    #[derive(Default)]
    struct S;
    let mut rt = Runtime::new(S, |_: &S, _: &mut Cx<S>| {
        col().size(400.0, 300.0)
            // Button named by child text: keeps child text as name, help becomes description.
            .child(
                row().key("trash").role("button").help("Moves it to the Trash").on_press(|_: &mut S| {})
                    .child(text("Delete")),
            )
            // Button named by child text where help repeats it: keeps child text, skips description.
            .child(
                row().key("save").role("button").help("Save the file").on_press(|_: &mut S| {})
                    .child(text("Save")),
            )
            // Named-from-content role (tab) with child text + help.
            .child(
                row().key("tab-text").role("tab").help("Browse repository files").on_press(|_: &mut S| {})
                    .child(text("Files")),
            )
            // Named-from-content role (tab) with icon only + help.
            .child(
                row().key("tab-icon").role("tab").help("Settings").on_press(|_: &mut S| {})
                    .child(icon(&ROTATE_ICON, 16.0).size(16.0, 16.0)),
            )
            // Labelled-by wins over help; help remains description.
            .child(text("Preferences").key("pref-heading"))
            .child(
                row().key("pref-btn").role("button").labelled_by("pref-heading").help("Open workspace settings").on_press(|_: &mut S| {}),
            )
            // Plain text element (Role::Label): spoken text stays as value, help stays description.
            .child(text("Hello").key("plain-text").help("Greeting detail"))
            // Text input with help and no label: help becomes name, placeholder stays placeholder.
            .child(
                text_input(&TextEdit::new(""), crate::tok::type_::BODY)
                    .key("search-field")
                    .placeholder("Find...", Color::WHITE)
                    .help("Search workspace"),
            )
    }, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let json = rt.accessibility_json();

    let (_, trash) = ak_node(&tree, "trash");
    assert_eq!(trash.label(), None, "AccessKit derives button name from child text");
    assert_eq!(trash.description(), Some("Moves it to the Trash"));
    assert_eq!(find(&json, "trash").unwrap()["name"], "Delete");
    assert_eq!(find(&json, "trash").unwrap()["description"], "Moves it to the Trash");

    let (_, save) = ak_node(&tree, "save");
    assert_eq!(save.label(), None);
    assert_eq!(save.description(), None);
    assert_eq!(find(&json, "save").unwrap()["name"], "Save");

    let (_, tab_text) = ak_node(&tree, "tab-text");
    assert_eq!(tab_text.label(), Some("Files"));
    assert_eq!(tab_text.description(), Some("Browse repository files"));

    let (_, tab_icon) = ak_node(&tree, "tab-icon");
    assert_eq!(tab_icon.label(), Some("Settings"));
    assert_eq!(tab_icon.description(), None);

    let (pref_heading_id, _) = ak_node(&tree, "pref-heading");
    let (_, pref) = ak_node(&tree, "pref-btn");
    assert_eq!(pref.label(), Some("Preferences"));
    assert_eq!(pref.labelled_by(), &[pref_heading_id]);
    assert_eq!(pref.description(), Some("Open workspace settings"));

    let (_, plain) = ak_node(&tree, "plain-text");
    assert_eq!(plain.label(), None, "Role::Label keeps spoken text as value instead of overwriting label with help");
    assert_eq!(plain.value(), Some("Hello"));
    assert_eq!(plain.description(), Some("Greeting detail"));

    let (_, field) = ak_node(&tree, "search-field");
    assert_eq!(field.label(), Some("Search workspace"));
    assert_eq!(field.placeholder(), Some("Find..."));
    assert_eq!(field.description(), None);
}

#[test]
fn blank_help_and_help_when_truncated_do_not_become_name() {
    #[derive(Default)]
    struct S {
        cut: bool,
        has_text: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut toggle_btn = row().key("dyn").role("button").on_press(|_: &mut S| {});
        toggle_btn = if s.cut {
            toggle_btn.help_when_truncated("Rotate")
        } else {
            toggle_btn.help("Rotate")
        };
        if s.has_text {
            toggle_btn = toggle_btn.child(text("Turn"));
        }
        col().size(400.0, 200.0)
            .child(row().key("blank").role("button").help("   ").on_press(|_: &mut S| {}))
            .child(row().key("cut").role("button").help_when_truncated("Full text").on_press(|_: &mut S| {}))
            .child(el().key("empty-keys").help("   ").help_keys([HelpKey::text(" ")]))
            .child(toggle_btn)
    }

    let mut rt = Runtime::new(S { cut: false, has_text: false }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("Window");
    rt.a11y_update();

    let tree = rt.accessibility_tree();
    let (_, blank) = ak_node(&tree, "blank");
    assert_eq!(blank.label(), None);
    assert_eq!(blank.description(), None);

    let (_, cut) = ak_node(&tree, "cut");
    assert_eq!(cut.label(), None);
    assert_eq!(cut.description(), None);

    let (_, empty_keys) = ak_node(&tree, "empty-keys");
    assert_eq!(empty_keys.label(), None);
    assert_eq!(empty_keys.description(), None);

    let (_, dyn_btn) = ak_node(&tree, "dyn");
    assert_eq!(dyn_btn.label(), Some("Rotate"));
    assert_eq!(dyn_btn.description(), None);

    // Switching the same help string to help_when_truncated invalidates the incremental a11y tree.
    rt.update(|s, _| s.cut = true);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some(), "toggling help_cut updates the accessibility tree");
    let tree = rt.accessibility_tree();
    let (_, dyn_btn) = ak_node(&tree, "dyn");
    assert_eq!(dyn_btn.label(), None);
    assert_eq!(dyn_btn.description(), None);

    // Switching back to normal help + adding visible child text demotes help to description.
    rt.update(|s, _| {
        s.cut = false;
        s.has_text = true;
    });
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    let tree = rt.accessibility_tree();
    let (_, dyn_btn) = ak_node(&tree, "dyn");
    assert_eq!(dyn_btn.label(), None);
    assert_eq!(dyn_btn.description(), Some("Rotate"));
    assert_eq!(find(&rt.accessibility_json(), "dyn").unwrap()["name"], "Turn");
}

#[test]
fn labelled_by_populates_target_node_id_and_tracks_visibility_changes() {
    #[derive(Default)]
    struct S {
        hide_label: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut lbl = text("Workspace").key("ws-lbl");
        if s.hide_label {
            lbl = lbl.a11y_hidden();
        }
        col().size(400.0, 300.0).child(lbl).child(
            row()
                .key("ws-btn")
                .role("button")
                .labelled_by("ws-lbl")
                .on_press(|_: &mut S| {}),
        )
    }
    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("Window");
    rt.a11y_update();
    let tree = rt.accessibility_tree();
    let (lbl_id, _) = ak_node(&tree, "ws-lbl");
    let (_, btn) = ak_node(&tree, "ws-btn");
    assert_eq!(btn.label(), Some("Workspace"));
    assert_eq!(btn.labelled_by(), &[lbl_id]);

    // Hiding the label from the accessibility tree keeps the resolved name text while clearing
    // `labelled_by` (no dangling NodeId) and invalidating the cached node fingerprint.
    rt.update(|s, _| s.hide_label = true);
    rt.frame(0.0);
    let upd = rt
        .a11y_update()
        .expect("hiding labelled_by target must emit an a11y update");
    let (_, btn_upd) = ak_node(&upd, "ws-btn");
    assert_eq!(btn_upd.label(), Some("Workspace"));
    assert_eq!(btn_upd.labelled_by(), &[]);
}
