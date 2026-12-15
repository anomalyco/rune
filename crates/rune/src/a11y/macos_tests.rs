//! Regression checks for macOS NSAccessibility role mappings in `vendor/accesskit_macos`
//! alongside Rune's scroll-viewport AccessKit output.

use accesskit::{Action as Ak, Role};

use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el, row, text};

const MACOS_NODE_RS: &str = include_str!("../../../../vendor/accesskit_macos/src/node.rs");
const MACOS_SUBCLASS_RS: &str = include_str!("../../../../vendor/accesskit_macos/src/subclass.rs");
const MACOS_PATCH: &str = include_str!("../../../../vendor/accesskit_macos.patch");
const SYSTEM_MATERIAL_MACOS_RS: &str = include_str!("../system_material/macos.rs");

#[path = "macos/roles_tests.rs"]
mod roles_tests;

fn ns_role_body() -> &'static str {
    let start = MACOS_NODE_RS
        .find("fn ns_role(")
        .expect("fn ns_role present in vendor/accesskit_macos/src/node.rs");
    let end = MACOS_NODE_RS[start..]
        .find("fn label_is_exposed_in_value(")
        .expect("fn label_is_exposed_in_value follows fn ns_role");
    &MACOS_NODE_RS[start..start + end]
}

fn ns_role_arm(role_variant: &str) -> &'static str {
    let needle = format!("Role::{role_variant} =>");
    ns_role_body()
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(&needle))
        .unwrap_or_else(|| panic!("missing ns_role arm for Role::{role_variant}"))
}

#[test]
fn scroll_viewports_emit_scroll_view_and_map_to_ax_scroll_area_on_macos() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row().size(900.0, 320.0)
            .child(
                col().key("pane").w(300.0).h(300.0).scroll(ScrollSpec::default())
                    .children((0..50).map(|i| text(format!("Row {i}")))),
            )
            .child(
                row().key("strip").w(300.0).h(300.0).scroll_x()
                    .child(el().size(900.0, 200.0)),
            )
            .child(
                col().key("board").w(300.0).h(300.0).scroll_xy()
                    .child(el().size(900.0, 900.0)),
            )
    }

    let mut rt = Runtime::new((), view, (900.0, 320.0), Env::new(true, 1.0));
    for _ in 0..2 {
        rt.frame(0.0);
    }

    let tree = rt.accessibility_tree();
    let json = rt.accessibility_json();

    for key in ["pane", "strip", "board"] {
        let (_, node) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .unwrap_or_else(|| panic!("missing scrolling viewport {key}"));
        assert_eq!(node.role(), Role::ScrollView, "{key} must emit Role::ScrollView");
        assert!(node.clips_children(), "{key} must clip children");
        assert!(node.supports_action(Ak::SetScrollOffset), "{key} must support SetScrollOffset");
        assert!(node.supports_action(Ak::ScrollDown), "{key} must support ScrollDown");
        if key != "pane" {
            assert!(node.supports_action(Ak::ScrollRight), "{key} must support ScrollRight");
        }
    }

    // Verify JSON dump and that every visible node role in the tree avoids AXUnknown on macOS.
    let children = json["children"].as_array().expect("root children");
    for key in ["pane", "strip", "board"] {
        let entry = children
            .iter()
            .find(|c| c["key"].as_str() == Some(key))
            .unwrap_or_else(|| panic!("missing {key} in accessibility_json()"));
        assert_eq!(entry["role"].as_str(), Some("scroll-view"));
    }

    for (_, node) in &tree.nodes {
        let role = node.role();
        if matches!(role, Role::GenericContainer | Role::TextRun) {
            // Excluded from the macOS AX tree by accesskit_consumer::common_filter.
            continue;
        }
        let arm = ns_role_arm(&format!("{role:?}"));
        assert!(
            !arm.contains("NSAccessibilityUnknownRole"),
            "visible role {role:?} must not map to NSAccessibilityUnknownRole on macOS: {arm}"
        );
    }
}

#[test]
fn vendored_accesskit_macos_maps_scroll_view_to_scroll_area_and_patch_preserves_it() {
    assert_eq!(
        ns_role_arm("ScrollView"),
        "Role::ScrollView => NSAccessibilityScrollAreaRole,",
        "vendor/accesskit_macos/src/node.rs must map Role::ScrollView to NSAccessibilityScrollAreaRole"
    );
    assert!(
        MACOS_PATCH.contains("-            Role::ScrollView => NSAccessibilityUnknownRole,")
            && MACOS_PATCH.contains("+            Role::ScrollView => NSAccessibilityScrollAreaRole,"),
        "vendor/accesskit_macos.patch must carry the ScrollView -> NSAccessibilityScrollAreaRole mapping"
    );
}

#[test]
fn vendored_accesskit_macos_exposes_ax_aria_current_and_patch_preserves_it() {
    assert!(
        MACOS_NODE_RS.contains("ns_string!(\"AXARIACurrent\")")
            && MACOS_NODE_RS.contains("aria_current_str(node).is_some()"),
        "vendor/accesskit_macos/src/node.rs must expose AXARIACurrent via accessibilityAttributeValue:"
    );
    for token in ["\"page\"", "\"step\"", "\"location\"", "\"date\"", "\"time\"", "\"true\""] {
        assert!(
            MACOS_NODE_RS.contains(token),
            "vendor/accesskit_macos/src/node.rs must map AriaCurrent token {token}"
        );
    }
    assert!(
        MACOS_PATCH.contains("+                } else if attr == ns_string!(\"AXARIACurrent\") {")
            && MACOS_PATCH.contains("+                        || aria_current_str(node).is_some()"),
        "vendor/accesskit_macos.patch must carry the AXARIACurrent mapping"
    );
}

#[test]
fn vendored_accesskit_macos_exposes_native_child_views_and_patch_preserves_it() {
    // children: merges AppKit's unignored native subviews after AccessKit's children,
    // after releasing the adapter borrow.
    assert!(
        MACOS_SUBCLASS_RS.contains("arrayByAddingObjectsFromArray: native_children")
            && MACOS_SUBCLASS_RS.contains("msg_send![super(this, prev), accessibilityChildren]"),
        "vendor/accesskit_macos/src/subclass.rs must append native subview accessibilityChildren"
    );
    // hit_test: asks AppKit's subview hit-test first and rejects self/ancestor fallbacks (e.g. NSWindow).
    assert!(
        MACOS_SUBCLASS_RS.contains("fn is_self_or_ancestor(")
            && MACOS_SUBCLASS_RS.contains("msg_send![super(this, prev), accessibilityHitTest: point]")
            && MACOS_SUBCLASS_RS.contains("is_self_or_ancestor(this, native_hit.cast::<AnyObject>())"),
        "vendor/accesskit_macos/src/subclass.rs must delegate accessibilityHitTest: to native subviews while filtering self/ancestors"
    );
    // focus: forwards accessibilityFocusedUIElement to a focused descendant NSView with a re-entrancy guard.
    assert!(
        MACOS_SUBCLASS_RS.contains("fn focused_native_subview(")
            && MACOS_SUBCLASS_RS.contains("window.firstResponder()")
            && MACOS_SUBCLASS_RS.contains("responder_view.isDescendantOf(view)")
            && MACOS_SUBCLASS_RS.contains("IN_NATIVE_FOCUS"),
        "vendor/accesskit_macos/src/subclass.rs must forward accessibilityFocusedUIElement to focused descendant NSViews"
    );
    // Patch file must carry all three changes so scripts/vendor-accesskit-macos.sh reproduces them.
    assert!(
        MACOS_PATCH.contains("+unsafe fn is_self_or_ancestor(")
            && MACOS_PATCH.contains("+unsafe fn focused_native_subview(")
            && MACOS_PATCH.contains("+    unsafe { msg_send![ak_children, arrayByAddingObjectsFromArray: native_children] }"),
        "vendor/accesskit_macos.patch must carry the native child view accessibility hooks"
    );
}

#[test]
fn macos_material_host_hides_backdrop_views_from_accessibility() {
    for selector in [
        "sel!(isAccessibilityElement)",
        "sel!(accessibilityIsIgnored)",
        "sel!(accessibilityChildren)",
        "sel!(accessibilityChildrenInNavigationOrder)",
        "sel!(accessibilityHitTest:)",
    ] {
        assert!(
            SYSTEM_MATERIAL_MACOS_RS.contains(selector),
            "RuneMaterialHost in crates/rune/src/system_material/macos.rs must override {selector} so native backdrop views stay invisible to VoiceOver and hit tests"
        );
    }
}

const MACOS_EVENT_RS: &str = include_str!("../../../../vendor/accesskit_macos/src/event.rs");

#[test]
fn outline_treegrid_and_disclosure_emit_accesskit_state_for_macos_ax_attributes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 320.0)
            .child(
                col().key("files").role("tree").label("Files")
                    .child(
                        row().key("dir-open").role("treeitem").label("src")
                            .level(1).expanded(true).focusable(true)
                            .on_press(|_: &mut ()| {})
                            .size(200.0, 24.0),
                    )
                    .child(
                        row().key("file-leaf").role("treeitem").label("main.rs")
                            .level(2).focusable(true)
                            .size(200.0, 24.0),
                    )
                    .child(
                        row().key("dir-closed").role("treeitem").label("tests")
                            .level(1).expanded(false).focusable(true)
                            .on_press(|_: &mut ()| {})
                            .size(200.0, 24.0),
                    ),
            )
            .child(
                row().key("toggle").role("button").label("Details")
                    .expanded(true).focusable(true)
                    .on_press(|_: &mut ()| {})
                    .size(120.0, 24.0),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();

    let by_key = |key: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(_, n)| n)
            .unwrap_or_else(|| panic!("missing a11y node {key}"))
    };

    assert_eq!(by_key("files").role(), Role::Tree);

    let open = by_key("dir-open");
    assert_eq!(open.role(), Role::TreeItem);
    assert_eq!(open.level(), Some(0), "level(1) encodes as 0-based 0 for AXDisclosureLevel");
    assert_eq!(open.is_expanded(), Some(true));
    assert!(open.supports_action(Ak::Collapse));

    let leaf = by_key("file-leaf");
    assert_eq!(leaf.role(), Role::TreeItem);
    assert_eq!(leaf.level(), Some(1), "level(2) encodes as 0-based 1 for AXDisclosureLevel");
    assert_eq!(leaf.is_expanded(), None);

    let closed = by_key("dir-closed");
    assert_eq!(closed.role(), Role::TreeItem);
    assert_eq!(closed.level(), Some(0));
    assert_eq!(closed.is_expanded(), Some(false));
    assert!(closed.supports_action(Ak::Expand));

    let toggle = by_key("toggle");
    assert_eq!(toggle.role(), Role::Button);
    assert_eq!(toggle.is_expanded(), Some(true));
}

#[test]
fn vendored_accesskit_macos_exposes_outline_row_ax_attributes_and_patch_preserves_them() {
    for snippet in [
        "#[unsafe(method(accessibilityIndex))]",
        "#[unsafe(method(accessibilityDisclosureLevel))]",
        "#[unsafe(method(isAccessibilityDisclosed))]",
        "#[unsafe(method(setAccessibilityDisclosed:))]",
        "#[unsafe(method(isAccessibilityExpanded))]",
        "#[unsafe(method_id(accessibilityVisibleRows))]",
        "if selector == sel!(accessibilityIndex)",
        "if selector == sel!(accessibilityDisclosureLevel)",
        "if selector == sel!(isAccessibilityDisclosed)",
        "if selector == sel!(setAccessibilityDisclosed:)",
        "if selector == sel!(isAccessibilityExpanded)",
        "if selector == sel!(accessibilityVisibleRows)",
    ] {
        assert!(
            MACOS_NODE_RS.contains(snippet),
            "vendor/accesskit_macos/src/node.rs must include {snippet}"
        );
        assert!(
            MACOS_PATCH.contains(&format!("+{snippet}"))
                || MACOS_PATCH.contains(snippet),
            "vendor/accesskit_macos.patch must preserve {snippet}"
        );
    }

    for notif in [
        "NSAccessibilityRowExpandedNotification",
        "NSAccessibilityRowCollapsedNotification",
    ] {
        assert!(
            MACOS_EVENT_RS.contains(notif),
            "vendor/accesskit_macos/src/event.rs must post {notif}"
        );
        assert!(
            MACOS_PATCH.contains(notif),
            "vendor/accesskit_macos.patch must preserve {notif}"
        );
    }
}

const MACOS_ADAPTER_RS: &str = include_str!("../../../../vendor/accesskit_macos/src/adapter.rs");

#[test]
fn vendored_accesskit_macos_exposes_host_activation_and_deactivation_and_patch_preserves_them() {
    for snippet in [
        "pub fn activate_placeholder(&mut self) -> bool",
        "pub(crate) fn take_active_state(&mut self) -> Option<Rc<Context>>",
        "pub fn deactivate(&mut self) -> bool",
    ] {
        assert!(
            MACOS_ADAPTER_RS.contains(snippet),
            "vendor/accesskit_macos/src/adapter.rs must include {snippet}"
        );
        assert!(
            MACOS_PATCH.contains(snippet),
            "vendor/accesskit_macos.patch must preserve {snippet}"
        );
    }

    for snippet in [
        "pub fn activate_placeholder(&mut self) -> bool",
        "pub fn deactivate(&mut self) -> bool",
        "state.adapter.take_active_state()",
    ] {
        assert!(
            MACOS_SUBCLASS_RS.contains(snippet),
            "vendor/accesskit_macos/src/subclass.rs must include {snippet}"
        );
        assert!(
            MACOS_PATCH.contains(snippet),
            "vendor/accesskit_macos.patch must preserve {snippet}"
        );
    }
}

#[test]
fn macos_app_ax_state_machine_handles_manual_enhanced_and_workspace_at() {
    use super::macos::state::{AppAxAttr, AppAxEffect, AppAxEvent, AppAxMode, step};

    let mut mode = AppAxMode::default();
    assert_eq!(mode, AppAxMode::Lazy);
    assert!(!mode.is_active());
    assert!(!mode.value(AppAxAttr::ManualAccessibility));
    assert!(!mode.value(AppAxAttr::EnhancedUserInterface));

    // Clearing while already lazy is a no-op.
    assert_eq!(
        step(
            &mut mode,
            AppAxEvent::SetAttr {
                attr: AppAxAttr::ManualAccessibility,
                enabled: false,
                workspace_at_active: false,
            },
        ),
        None
    );
    assert_eq!(mode, AppAxMode::Lazy);

    // Setting AXManualAccessibility = true activates from Lazy.
    assert_eq!(
        step(
            &mut mode,
            AppAxEvent::SetAttr {
                attr: AppAxAttr::ManualAccessibility,
                enabled: true,
                workspace_at_active: false,
            },
        ),
        Some(AppAxEffect::ActivateUnpinned)
    );
    assert!(mode.is_active());
    assert!(mode.value(AppAxAttr::ManualAccessibility));
    assert!(!mode.value(AppAxAttr::EnhancedUserInterface));

    // Setting AXEnhancedUserInterface = true while already active keeps active with no duplicate edge.
    assert_eq!(
        step(
            &mut mode,
            AppAxEvent::SetAttr {
                attr: AppAxAttr::EnhancedUserInterface,
                enabled: true,
                workspace_at_active: false,
            },
        ),
        None
    );
    assert!(mode.value(AppAxAttr::ManualAccessibility));
    assert!(mode.value(AppAxAttr::EnhancedUserInterface));

    // Clearing AXManualAccessibility while AXEnhancedUserInterface is still true keeps active.
    assert_eq!(
        step(
            &mut mode,
            AppAxEvent::SetAttr {
                attr: AppAxAttr::ManualAccessibility,
                enabled: false,
                workspace_at_active: false,
            },
        ),
        None
    );
    assert!(mode.is_active());
    assert!(!mode.value(AppAxAttr::ManualAccessibility));
    assert!(mode.value(AppAxAttr::EnhancedUserInterface));

    // Clearing AXEnhancedUserInterface with workspace AT still on defers deactivation.
    assert_eq!(
        step(
            &mut mode,
            AppAxEvent::SetAttr {
                attr: AppAxAttr::EnhancedUserInterface,
                enabled: false,
                workspace_at_active: true,
            },
        ),
        None
    );
    assert_eq!(mode, AppAxMode::HeldByWorkspaceAt);
    assert!(mode.is_active());
    assert!(!mode.value(AppAxAttr::EnhancedUserInterface));

    // Once workspace reports no active AT client, deactivation fires and returns to Lazy.
    assert_eq!(
        step(&mut mode, AppAxEvent::WorkspaceChanged { workspace_at_active: true }),
        None
    );
    assert_eq!(
        step(&mut mode, AppAxEvent::WorkspaceChanged { workspace_at_active: false }),
        Some(AppAxEffect::DeactivateUnpinned)
    );
    assert_eq!(mode, AppAxMode::Lazy);
    assert!(!mode.is_active());
}

#[test]
fn macos_app_ax_registry_activates_open_and_new_windows_and_respects_direct_view_pins() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::AccessibilityLink;
    use super::macos::state::{AppAxAttr, AppAxRegistry};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(320.0, 200.0).child(
            row()
                .key("ok")
                .role("button")
                .focusable(true)
                .on_press(|_: &mut ()| {})
                .child(text("OK")),
        )
    }

    let make_rt = || {
        let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    };

    let registry = Arc::new(AppAxRegistry::new());
    let wakes_a = Arc::new(AtomicUsize::new(0));
    let wakes_b = Arc::new(AtomicUsize::new(0));
    let mut link_a = AccessibilityLink::with_wake({
        let w = Arc::clone(&wakes_a);
        Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })
    });
    let mut link_b = AccessibilityLink::with_wake({
        let w = Arc::clone(&wakes_b);
        Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })
    });

    let (reg_a, pin_a) = registry.register(&link_a.shared);
    let (reg_b, _pin_b) = registry.register(&link_b.shared);
    assert_eq!(registry.registered_count(), 2);

    let mut rt_a = make_rt();
    let mut rt_b = make_rt();

    // Lazy by default: zero wakes and no tree built.
    assert_eq!(wakes_a.load(Ordering::SeqCst), 0);
    assert_eq!(wakes_b.load(Ordering::SeqCst), 0);
    assert!(link_a.service(&mut rt_a, "WinA").is_none());
    assert!(link_b.service(&mut rt_b, "WinB").is_none());
    assert!(!rt_a.core().a11y_active());
    assert!(!rt_b.core().a11y_active());

    // Direct NSView query on WinA while lazy pins WinA.
    registry.note_direct_view_activation(&pin_a);
    link_a.activate();
    assert!(link_a.service(&mut rt_a, "WinA").is_some());
    assert!(rt_a.core().a11y_active());

    // Setting AXManualAccessibility = true activates WinB without redundantly waking pinned WinA.
    registry.set_attr(AppAxAttr::ManualAccessibility, true, false);
    assert!(registry.is_active());
    assert!(registry.attr_value(AppAxAttr::ManualAccessibility));
    assert_eq!(wakes_a.load(Ordering::SeqCst), 1);
    assert_eq!(wakes_b.load(Ordering::SeqCst), 1);
    let update_b = link_b.service(&mut rt_b, "WinB").expect("WinB full tree");
    assert!(update_b.nodes.iter().any(|(_, n)| n.author_id() == Some("ok")));
    assert!(rt_b.core().a11y_active());

    // A third window mounted while active receives an immediate activation wake.
    let wakes_c = Arc::new(AtomicUsize::new(0));
    let mut link_c = AccessibilityLink::with_wake({
        let w = Arc::clone(&wakes_c);
        Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })
    });
    let (reg_c, pin_c) = registry.register(&link_c.shared);
    assert_eq!(wakes_c.load(Ordering::SeqCst), 1);
    // A subsequent NSView query on WinC while app AX is already active must NOT pin WinC.
    registry.note_direct_view_activation(&pin_c);
    let mut rt_c = make_rt();
    assert!(link_c.service(&mut rt_c, "WinC").is_some());
    assert!(rt_c.core().a11y_active());

    // Clearing AXManualAccessibility deactivates unpinned WinB & WinC while keeping pinned WinA active.
    registry.set_attr(AppAxAttr::ManualAccessibility, false, false);
    assert!(!registry.is_active());
    assert!(link_a.service(&mut rt_a, "WinA").is_none());
    assert!(rt_a.core().a11y_active(), "direct NSView client on WinA must stay active");
    assert!(link_b.service(&mut rt_b, "WinB").is_none());
    assert!(!rt_b.core().a11y_active(), "WinB must deactivate");
    assert!(link_c.service(&mut rt_c, "WinC").is_none());
    assert!(!rt_c.core().a11y_active(), "WinC must deactivate");

    // Workspace AT active defers deactivation until workspace_changed(false).
    registry.set_attr(AppAxAttr::EnhancedUserInterface, true, true);
    assert!(link_b.service(&mut rt_b, "WinB").is_some());
    assert!(rt_b.core().a11y_active());
    registry.set_attr(AppAxAttr::EnhancedUserInterface, false, true);
    assert!(link_b.service(&mut rt_b, "WinB").is_none());
    assert!(rt_b.core().a11y_active(), "workspace AT must hold WinB active");
    registry.workspace_changed(false);
    assert!(link_b.service(&mut rt_b, "WinB").is_none());
    assert!(!rt_b.core().a11y_active(), "workspace_changed(false) must deactivate WinB");

    // Dropping registrations cleans up the registry.
    drop((reg_a, reg_b, reg_c));
    assert_eq!(registry.registered_count(), 0);
}

#[test]
fn table_and_grid_headers_emit_accesskit_roles_indices_and_spans_for_macos() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(480.0, 320.0).child(
            col().key("metrics").role("grid").label("Metrics").row_count(3).column_count(3)
                .child(
                    col().key("thead").role("rowgroup").child(
                        row().key("hdr-row").role("row").row_index(1)
                            .child(
                                text("Region").key("col-region").role("columnheader")
                                    .column_index(1).size(120.0, 24.0),
                            )
                            .child(
                                text("Totals").key("col-totals").role("columnheader")
                                    .column_index(2).column_span(2).size(240.0, 24.0),
                            ),
                    ),
                )
                .child(
                    col().key("tbody").role("rowgroup")
                        .child(
                            row().key("row-emea").role("row").row_index(2)
                                .child(
                                    text("EMEA").key("rh-emea").role("rowheader")
                                        .column_index(1).row_span(2).size(120.0, 24.0),
                                )
                                .child(
                                    text("100").key("c-rev").role("gridcell")
                                        .column_index(2).size(120.0, 24.0),
                                )
                                .child(
                                    text("40").key("c-cost").role("gridcell")
                                        .column_index(3).size(120.0, 24.0),
                                ),
                        )
                        .child(
                            row().key("row-emea-sub").role("row").row_index(3)
                                .child(
                                    text("60").key("c-net").role("gridcell")
                                        .column_index(2).column_span(2).size(240.0, 24.0),
                                ),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (480.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();

    let by_key = |key: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(_, n)| n)
            .unwrap_or_else(|| panic!("missing a11y node {key}"))
    };

    assert_eq!(by_key("metrics").role(), Role::Grid);
    assert_eq!(by_key("thead").role(), Role::RowGroup);

    let col_totals = by_key("col-totals");
    assert_eq!(col_totals.role(), Role::ColumnHeader);
    assert_eq!(col_totals.column_index(), Some(1));
    assert_eq!(col_totals.column_span(), Some(2));

    let rh_emea = by_key("rh-emea");
    assert_eq!(rh_emea.role(), Role::RowHeader);
    assert_eq!(rh_emea.column_index(), Some(0));
    assert_eq!(rh_emea.row_span(), Some(2));

    let c_net = by_key("c-net");
    assert_eq!(c_net.role(), Role::GridCell);
    assert_eq!(c_net.column_index(), Some(1));
    assert_eq!(c_net.column_span(), Some(2));
}

#[test]
fn vendored_accesskit_macos_exposes_table_header_ax_attributes_and_patch_preserves_them() {
    for snippet in [
        "#[unsafe(method_id(accessibilityColumnHeaderUIElements))]",
        "#[unsafe(method_id(accessibilityRowHeaderUIElements))]",
        "#[unsafe(method_id(accessibilityHeader))]",
        "if selector == sel!(accessibilityColumnHeaderUIElements)",
        "|| selector == sel!(accessibilityRowHeaderUIElements)",
        "if selector == sel!(accessibilityHeader)",
        "fn table_headers_for_node<'a>(",
        "fn table_header<'a>(",
    ] {
        assert!(
            MACOS_NODE_RS.contains(snippet),
            "vendor/accesskit_macos/src/node.rs must include {snippet}"
        );
        assert!(
            MACOS_PATCH.contains(&format!("+{snippet}")) || MACOS_PATCH.contains(snippet),
            "vendor/accesskit_macos.patch must preserve {snippet}"
        );
    }
}

#[test]
fn vendored_accesskit_macos_posts_text_selection_changed_user_info_and_patch_preserves_it() {
    for snippet in [
        "TextSelectionChanged {",
        "AX_TEXT_STATE_CHANGE_TYPE_KEY: &str = \"AXTextStateChangeType\"",
        "AX_TEXT_SELECTION_DIRECTION_KEY: &str = \"AXTextSelectionDirection\"",
        "AX_TEXT_SELECTION_GRANULARITY_KEY: &str = \"AXTextSelectionGranularity\"",
        "AX_TEXT_STATE_SYNC_KEY: &str = \"AXTextStateSync\"",
        "AX_TEXT_SELECTION_CHANGED_FOCUS_KEY: &str = \"AXTextSelectionChangedFocus\"",
        "AX_TEXT_CHANGE_ELEMENT_KEY: &str = \"AXTextChangeElement\"",
        "AX_TEXT_EDIT_TYPE_KEY: &str = \"AXTextEditType\"",
        "fn build_text_selection_user_info(",
        "fn derive_text_selection_change(",
        "NSAccessibilityPostNotificationWithUserInfo(",
        "NSAccessibilitySelectedTextChangedNotification",
    ] {
        assert!(
            MACOS_EVENT_RS.contains(snippet),
            "vendor/accesskit_macos/src/event.rs must include {snippet}"
        );
        assert!(
            MACOS_PATCH.contains(&format!("+{snippet}")) || MACOS_PATCH.contains(snippet),
            "vendor/accesskit_macos.patch must preserve {snippet}"
        );
    }

    // Bare QueuedEvent::Generic must no longer be used for AXSelectedTextChanged.
    let bare_generic = "QueuedEvent::Generic {\n                node_id,\n                notification: unsafe { NSAccessibilitySelectedTextChangedNotification }";
    assert!(
        !MACOS_EVENT_RS.replace("\r\n", "\n").contains(bare_generic),
        "AXSelectedTextChanged must dispatch via QueuedEvent::TextSelectionChanged with userInfo"
    );
}

#[test]
fn text_input_selection_navigation_and_edits_emit_accesskit_transitions_for_macos_userinfo() {
    use accesskit::{ActionData, ActionRequest, TextPosition, TextSelection, TreeId};

    use crate::{TextEdit, text_input};

    struct Editor {
        edit: TextEdit,
    }

    fn view(s: &Editor, _: &mut Cx<Editor>) -> El {
        col().size(360.0, 120.0).child(
            text_input(&s.edit, crate::tok::type_::BODY)
                .key("editor")
                .w(320.0)
                .on_edit(|s: &mut Editor| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("hello world");
    edit.focused = true;
    edit.set_selection(0, 0);
    let mut rt = Runtime::new(Editor { edit }, view, (360.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let (input_id, input_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("editor"))
        .expect("editor node");
    let (run_id, run_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == Role::TextRun)
        .expect("TextRun child");
    assert_eq!(run_node.value(), Some("hello world"));
    assert!(
        run_node.word_starts().contains(&6),
        "TextRun must publish word_starts for macOS word granularity: {:?}",
        run_node.word_starts()
    );
    let initial_sel = input_node.text_selection().expect("initial selection");
    assert_eq!((initial_sel.anchor.character_index, initial_sel.focus.character_index), (0, 0));

    // Extend selection across "hello" (0..5) via SetTextSelection.
    let extend = ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: *input_id,
        data: Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition { node: *run_id, character_index: 0 },
            focus: TextPosition { node: *run_id, character_index: 5 },
        })),
    };
    assert!(rt.a11y_action(&extend));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, input_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("editor"))
        .expect("editor node after extend");
    let extended_sel = input_node.text_selection().expect("extended selection");
    assert_eq!((extended_sel.anchor.character_index, extended_sel.focus.character_index), (0, 5));

    // Replace selected text "hello" with "hi" -> value + selection transition for AXTextEditType.
    assert!(rt.accessibility_action(
        "editor",
        Ak::ReplaceSelectedText,
        Some(ActionData::Value("hi".into())),
    ));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, input_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("editor"))
        .expect("editor node after edit");
    let (_, run_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == Role::TextRun)
        .expect("TextRun after edit");
    assert_eq!(run_node.value(), Some("hi world"));
    let edited_sel = input_node.text_selection().expect("selection after edit");
    assert_eq!((edited_sel.anchor.character_index, edited_sel.focus.character_index), (2, 2));
}
