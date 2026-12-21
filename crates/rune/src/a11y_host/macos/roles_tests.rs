//! Regression checks for macOS `Role::Feed` mapping and catalog-wide non-`AXUnknown` coverage in
//! `vendor/accesskit_macos`.

use rune_a11y::Role;

use super::{MACOS_NODE_RS, MACOS_ROLES_RS, ns_role_body};
use crate::a11y::roles::{AkRole, ROLES, RoleCtx, map};
use crate::{Cx, El, Env, Runtime, col, text};

fn ns_role_rhs(role_variant: &str) -> String {
    let body = ns_role_body();
    let match_start = body
        .find("match role {")
        .expect("match role present in ns_role");
    let target = format!("Role::{role_variant}");
    let mut cur = String::new();
    let mut depth: i32 = 0;
    let mut seen_arrow = false;

    for raw in body[match_start + "match role {".len()..].lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if depth == 0 && cur.is_empty() && line == "}" {
            break;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(line);
        if line.contains("=>") {
            seen_arrow = true;
        }
        for ch in line.chars() {
            if ch == '{' {
                depth += 1;
            } else if ch == '}' {
                depth -= 1;
            }
        }
        if seen_arrow && depth == 0 && (line.ends_with(',') || line.ends_with('}')) {
            if let Some((lhs, rhs)) = cur.split_once("=>") {
                if lhs.split('|').any(|pat| pat.trim() == target) {
                    return rhs.trim().to_string();
                }
            }
            cur.clear();
            seen_arrow = false;
        }
    }

    panic!("missing ns_role arm for Role::{role_variant}");
}

fn base_ctx() -> RoleCtx {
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
fn feed_role_preserves_accesskit_feed_and_maps_to_ax_group_on_macos() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(400.0, 320.0)
            .child(
                col()
                    .key("list")
                    .role("feed")
                    .label("Posts")
                    .children((0..3).map(|i| {
                        col()
                            .key(format!("a{i}"))
                            .role("article")
                            .child(text(format!("Post {i}")))
                    })),
            )
            .child(
                col()
                    .key("custom-feed")
                    .role("feed")
                    .label("Updates")
                    .role_description("news stream")
                    .child(col().key("u0").role("article").child(text("Update 0"))),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let json = rt.accessibility_json();

    let by_key = |key: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(_, n)| n)
            .unwrap_or_else(|| panic!("missing a11y node {key}"))
    };

    let feed = by_key("list");
    assert_eq!(
        feed.role(),
        Role::Feed,
        "AccessKit must keep cross-platform Role::Feed"
    );
    assert_eq!(feed.label(), Some("Posts"));
    assert_eq!(feed.role_description(), None);

    let custom_feed = by_key("custom-feed");
    assert_eq!(custom_feed.role(), Role::Feed);
    assert_eq!(custom_feed.role_description(), Some("news stream"));

    for i in 0..3 {
        assert_eq!(by_key(&format!("a{i}")).role(), Role::Article);
    }

    let children = json["children"].as_array().expect("root children");
    let feed_json = children
        .iter()
        .find(|c| c["key"].as_str() == Some("list"))
        .expect("list in accessibility_json()");
    assert_eq!(feed_json["role"].as_str(), Some("feed"));

    assert_eq!(
        ns_role_rhs("Feed"),
        "NSAccessibilityGroupRole,",
        "crates/rune-a11y/src/macos/roles.rs must map Role::Feed to NSAccessibilityGroupRole"
    );
    assert!(
        MACOS_ROLES_RS.contains("Role::Feed => Some(ns_string!(\"AXApplicationGroup\")),"),
        "crates/rune-a11y/src/macos/roles.rs must keep AXApplicationGroup subrole for Role::Feed"
    );
    for snippet in [
        "fn default_role_description(role: Role) -> Option<&'static str>",
        "Role::Feed => Some(\"feed\"),",
    ] {
        assert!(
            MACOS_ROLES_RS.contains(snippet),
            "crates/rune-a11y/src/macos/roles.rs must include {snippet}"
        );
    }
    assert!(
        MACOS_NODE_RS.contains(".or_else(|| default_role_description(node.role()))"),
        "crates/rune-a11y/src/macos/node.rs must fall back to default_role_description"
    );
}

#[test]
fn application_role_maps_to_ax_group_and_web_application_subrole() {
    assert_eq!(ns_role_rhs("Application"), "NSAccessibilityGroupRole,");
    assert!(MACOS_ROLES_RS.contains("Role::Application => Some(ns_string!(\"AXWebApplication\")),"));
    assert_eq!(ns_role_rhs("Pane"), "NSAccessibilityGroupRole,");
    assert_eq!(ns_role_rhs("RootWebArea"), "ns_string!(\"AXWebArea\"),");
}

#[test]
fn catalog_roles_never_map_to_unknown_on_macos() {
    // Sanity check: the ns_role parser detects NSAccessibilityUnknownRole arms.
    assert!(
        ns_role_rhs("Unknown").contains("NSAccessibilityUnknownRole"),
        "ns_role parser must detect NSAccessibilityUnknownRole"
    );

    let mut checked = 0usize;
    let mut assert_known = |name: &str, role: Role| {
        let rhs = ns_role_rhs(&format!("{role:?}"));
        assert!(
            !rhs.contains("NSAccessibilityUnknownRole"),
            "catalog role {name:?} ({role:?}) must not map to NSAccessibilityUnknownRole on macOS: {rhs}"
        );
        checked += 1;
    };

    for spec in ROLES {
        match spec.ak {
            AkRole::Fixed(role) => assert_known(spec.name, role),
            AkRole::Button => {
                let mut cx = base_ctx();
                assert_known(spec.name, map(spec.name, &cx).expect("button role"));
                cx.default_button = true;
                assert_known(spec.name, map(spec.name, &cx).expect("default button role"));
            }
            AkRole::Icon => {
                let mut cx = base_ctx();
                cx.labelled = true;
                assert_known(spec.name, map(spec.name, &cx).expect("labelled icon role"));
            }
            AkRole::Separator => {
                let mut cx = base_ctx();
                cx.labelled = true;
                assert_known(
                    spec.name,
                    map(spec.name, &cx).expect("labelled separator role"),
                );
            }
            AkRole::TextBoxWrapper => {
                let mut cx = base_ctx();
                cx.keyed = true;
                assert_known(
                    spec.name,
                    map(spec.name, &cx).expect("keyed textbox wrapper"),
                );
                cx.input = true;
                assert_known(spec.name, map(spec.name, &cx).expect("single-line input"));
                cx.multiline = true;
                assert_known(spec.name, map(spec.name, &cx).expect("multiline input"));
                cx.secure = true;
                assert_known(spec.name, map(spec.name, &cx).expect("password input"));
            }
            AkRole::Group => {
                let variants: [fn(&mut RoleCtx); 6] = [
                    |c| c.modal = true,
                    |c| {
                        c.pressable = true;
                        c.focusable = true;
                    },
                    |c| c.scrolls = true,
                    |c| c.has_text = true,
                    |c| {
                        c.image = true;
                        c.labelled = true;
                    },
                    |c| c.labelled = true,
                ];
                for make in variants {
                    let mut cx = base_ctx();
                    make(&mut cx);
                    assert_known(spec.name, map(spec.name, &cx).expect("group variant"));
                }
            }
            AkRole::Omit => {
                assert_eq!(map(spec.name, &base_ctx()), None);
            }
            AkRole::Fallback => {
                let mut cx = base_ctx();
                assert_known(spec.name, map(spec.name, &cx).expect("fallback group"));
                cx.pressable = true;
                cx.focusable = true;
                assert_known(spec.name, map(spec.name, &cx).expect("fallback button"));
            }
        }
    }

    // Also cover input-promoted catalog roles (combobox -> EditableComboBox, spinbutton -> SpinButton).
    for name in ["combobox", "spinbutton", "searchbox"] {
        let mut cx = base_ctx();
        cx.input = true;
        assert_known(name, map(name, &cx).expect("input-promoted role"));
    }

    assert!(
        checked >= ROLES.len() - 2,
        "expected every non-omitted catalog role to be checked"
    );
}
