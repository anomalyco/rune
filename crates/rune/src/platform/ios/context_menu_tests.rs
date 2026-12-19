//! Unit and headless [`Runtime`] tests for opt-in native iOS `UIContextMenuInteraction`
//! (`El::system_context_menu`), `PopupMenu` -> `UIMenu`/`UIAction` planning, rounded
//! `UITargetedPreview` geometry sanitization, session registry validation, `keep_epoch` / memo
//! diff parity, and 64-bit `El`/`Node` size preservation.

use std::rc::Rc;

use crate::memo::MemoVerifyMode;
use crate::{
    Cx, El, Env, PopupItem, PopupMenu, Runtime, SystemContextMenuActionHandler,
    SystemContextMenuBuildHandler, SystemContextMenuTarget, Tx, col, el, memo,
};

use super::context_menu::{
    ContextMenuNode, ContextMenuRegistry, ItemAttributes, PreviewGeometry,
    UI_MENU_ELEMENT_ATTRIBUTES_DESTRUCTIVE, UI_MENU_ELEMENT_ATTRIBUTES_DISABLED,
    UI_MENU_ELEMENT_STATE_OFF, UI_MENU_ELEMENT_STATE_ON, format_config_identifier,
    parse_config_identifier, plan_context_menu,
};

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn node_epoch<S: 'static>(rt: &Runtime<S>, key: &str) -> u32 {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("expected keyed node")
        .epoch()
}

// ── Planner, attributes, submenus, SF Symbols, preview geometry, registry ────────────────────

#[test]
fn item_attributes_map_disabled_destructive_and_checked_flags() {
    let plain = ItemAttributes {
        enabled: true,
        destructive: false,
        checked: false,
    };
    assert_eq!(plain.uikit_attributes(), 0);
    assert_eq!(plain.uikit_state(), UI_MENU_ELEMENT_STATE_OFF);

    let disabled = ItemAttributes {
        enabled: false,
        destructive: false,
        checked: true,
    };
    assert_eq!(disabled.uikit_attributes(), UI_MENU_ELEMENT_ATTRIBUTES_DISABLED);
    assert_eq!(disabled.uikit_state(), UI_MENU_ELEMENT_STATE_ON);

    let destructive = ItemAttributes {
        enabled: true,
        destructive: true,
        checked: false,
    };
    assert_eq!(
        destructive.uikit_attributes(),
        UI_MENU_ELEMENT_ATTRIBUTES_DESTRUCTIVE
    );

    let both = ItemAttributes {
        enabled: false,
        destructive: true,
        checked: true,
    };
    assert_eq!(
        both.uikit_attributes(),
        UI_MENU_ELEMENT_ATTRIBUTES_DISABLED | UI_MENU_ELEMENT_ATTRIBUTES_DESTRUCTIVE
    );
    assert_eq!(both.uikit_state(), UI_MENU_ELEMENT_STATE_ON);
}

#[test]
fn plan_context_menu_groups_separators_cascades_disabled_submenus_and_trims_symbols() {
    let menu = PopupMenu::new()
        .separator()
        .item(
            PopupItem::new("pin", "Pin")
                .symbol("  pin.fill  ")
                .badge("offline")
                .checked(true),
        )
        .item(PopupItem::new("blank-sym", "Plain").symbol("   ").badge(""))
        .separator()
        .separator()
        .submenu(
            "Share",
            PopupMenu::new()
                .item(PopupItem::new("copy-link", "Copy Link").symbol("link"))
                .separator()
                .item(PopupItem::new("airdrop", "AirDrop").enabled(false)),
        )
        .submenu_enabled(
            "Disabled Group",
            PopupMenu::new().item(PopupItem::new("inside-disabled", "Hidden Action")),
            false,
        )
        .submenu("Empty Group", PopupMenu::new().separator())
        .separator()
        .item(
            PopupItem::new("delete", "Delete")
                .symbol("trash")
                .destructive(true),
        )
        .separator();

    let target = SystemContextMenuTarget {
        path: "root/row".into(),
        key: Some("row".into()),
        menu,
        rect: [12.0, 24.0, 200.0, 44.0],
        corner_radius: 14.0,
    };
    let plan = plan_context_menu(&target).expect("menu must produce a valid plan");
    assert_eq!(plan.path, "root/row");
    assert_eq!(plan.sections.len(), 3, "leading/trailing/consecutive separators collapse");

    // Section 0: Pin (checked + trimmed SF symbol) & Plain (empty symbol filtered out).
    assert_eq!(plan.sections[0].len(), 2);
    assert_eq!(
        plan.sections[0][0],
        ContextMenuNode::Action {
            command_id: 0,
            title: "Pin".into(),
            badge: Some("offline".into()),
            symbol: Some("pin.fill".into()),
            attributes: ItemAttributes {
                enabled: true,
                destructive: false,
                checked: true,
            },
        }
    );
    assert_eq!(
        plan.sections[0][1],
        ContextMenuNode::Action {
            command_id: 1,
            title: "Plain".into(),
            badge: None,
            symbol: None,
            attributes: ItemAttributes {
                enabled: true,
                destructive: false,
                checked: false,
            },
        }
    );

    // Section 1: enabled Share submenu (2 nested sections) + disabled submenu; Empty Group omitted.
    assert_eq!(plan.sections[1].len(), 2);
    match &plan.sections[1][0] {
        ContextMenuNode::Submenu {
            title,
            enabled,
            sections,
        } => {
            assert_eq!(title, "Share");
            assert!(*enabled);
            assert_eq!(sections.len(), 2);
            assert_eq!(sections[0].len(), 1);
            assert_eq!(sections[1].len(), 1);
        }
        other => panic!("expected Share submenu, got {other:?}"),
    }
    match &plan.sections[1][1] {
        ContextMenuNode::Submenu {
            title,
            enabled,
            sections,
        } => {
            assert_eq!(title, "Disabled Group");
            assert!(!*enabled);
            assert_eq!(sections.len(), 1);
            match &sections[0][0] {
                ContextMenuNode::Action {
                    command_id,
                    attributes,
                    ..
                } => {
                    assert!(!attributes.enabled, "disabled submenu cascades to children");
                    assert!(!plan.commands[*command_id as usize].enabled);
                }
                other => panic!("expected nested disabled action, got {other:?}"),
            }
        }
        other => panic!("expected Disabled Group submenu, got {other:?}"),
    }

    // Section 2: Delete (destructive + trash SF symbol).
    assert_eq!(plan.sections[2].len(), 1);
    assert_eq!(
        plan.sections[2][0],
        ContextMenuNode::Action {
            command_id: 5,
            title: "Delete".into(),
            badge: None,
            symbol: Some("trash".into()),
            attributes: ItemAttributes {
                enabled: true,
                destructive: true,
                checked: false,
            },
        }
    );

    // Destructive flag is reflected in PopupMenu JSON only when true.
    let json = target.menu.to_json();
    let items = json["items"].as_array().expect("items array");
    assert_eq!(items[1].get("destructive"), None);
    assert_eq!(items[items.len() - 2]["destructive"], true);
}

#[test]
fn preview_geometry_sanitizes_and_clamps_to_view_bounds() {
    assert_eq!(PreviewGeometry::sanitize([0.0, 0.0, 0.0, 20.0], 8.0), None);
    assert_eq!(PreviewGeometry::sanitize([f32::NAN, 0.0, 40.0, 20.0], 8.0), None);
    assert_eq!(PreviewGeometry::sanitize([0.0, 0.0, 40.0, -5.0], 8.0), None);

    // Corner radius clamps to half the shortest edge; negative/NaN radii become 0.
    let pill = PreviewGeometry::sanitize([10.0, 20.0, 100.0, 30.0], 50.0).unwrap();
    assert!(approx(pill.corner_radius, 15.0));
    let nan_r = PreviewGeometry::sanitize([10.0, 20.0, 100.0, 30.0], f32::NAN).unwrap();
    assert!(approx(nan_r.corner_radius, 0.0));

    // Viewport clamping trims overhang and re-clamps radius to the visible portion.
    let overhang = PreviewGeometry::sanitize([-10.0, 180.0, 80.0, 40.0], 20.0).unwrap();
    let clamped = overhang.clamp_to_bounds(300.0, 200.0).unwrap();
    assert!(approx(clamped.rect[0], 0.0));
    assert!(approx(clamped.rect[1], 180.0));
    assert!(approx(clamped.rect[2], 70.0));
    assert!(approx(clamped.rect[3], 20.0));
    assert!(approx(clamped.corner_radius, 10.0));

    // Completely off-screen rect returns None.
    assert_eq!(overhang.clamp_to_bounds(300.0, 150.0), None);
}

#[test]
fn registry_enforces_generation_enabled_state_single_fire_and_teardown() {
    assert_eq!(parse_config_identifier(&format_config_identifier(42)), Some(42));
    assert_eq!(parse_config_identifier("rune-ctx:0"), None);
    assert_eq!(parse_config_identifier("other:1"), None);

    let target = SystemContextMenuTarget {
        path: "root/row".into(),
        key: Some("row".into()),
        menu: PopupMenu::new()
            .item(PopupItem::new("open", "Open"))
            .item(PopupItem::new("disabled", "Disabled").enabled(false)),
        rect: [8.0, 16.0, 120.0, 40.0],
        corner_radius: 10.0,
    };
    let plan = plan_context_menu(&target).unwrap();
    let mut reg = ContextMenuRegistry::default();
    let (gen1, ident1) = reg.begin(plan.clone());
    assert_eq!(reg.preview_for(&ident1), Some(plan.preview));
    assert_eq!(reg.preview_for("rune-ctx:999"), None);

    // Disabled item and out-of-range id are rejected without consuming the session.
    assert_eq!(reg.resolve_action(gen1, 1), None);
    assert_eq!(reg.resolve_action(gen1, 99), None);

    // Valid item resolves once; duplicate invocation is rejected.
    assert_eq!(
        reg.resolve_action(gen1, 0),
        Some(("root/row".into(), "open".into()))
    );
    assert_eq!(reg.resolve_action(gen1, 0), None);

    // Starting a new session invalidates earlier generations; clear() invalidates active session.
    let (gen2, ident2) = reg.begin(plan);
    assert_ne!(gen1, gen2);
    assert_eq!(reg.preview_for(&ident1), None);
    assert!(reg.preview_for(&ident2).is_some());
    reg.clear();
    assert_eq!(reg.preview_for(&ident2), None);
    assert_eq!(reg.resolve_action(gen2, 0), None);
}

// ── Headless Runtime hit-testing, dispatch, custom menu isolation, memo & size tests ─────────

#[test]
fn runtime_hit_testing_bounds_zoom_and_action_dispatch() {
    #[derive(Default)]
    struct S {
        zoom: f32,
        modal_open: bool,
        inner_disabled: bool,
        suppress_menu: bool,
        picked: Vec<String>,
        secondary_hits: usize,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if s.zoom > 0.0 {
            cx.zoom(s.zoom);
        }
        col()
            .key("root")
            .size(360.0, 240.0)
            .child(
                // Outer opted-in card with only system_context_menu (no on_press) + rounded corners.
                el().key("outer")
                    .size(200.0, 120.0)
                    .pin(Some(20.0), Some(16.0), None, None)
                    .radius(12.0)
                    .system_context_menu(
                        |s: &S| {
                            if s.suppress_menu {
                                PopupMenu::new()
                            } else {
                                PopupMenu::new()
                                    .item(PopupItem::new("outer-open", "Open").symbol("eye"))
                                    .separator()
                                    .item(
                                        PopupItem::new("outer-delete", "Delete")
                                            .symbol("trash")
                                            .destructive(true),
                                    )
                            }
                        },
                        |s: &mut S, id: &str, _| s.picked.push(format!("outer:{id}")),
                    )
                    // Interactive child without system_context_menu bubbles up to outer.
                    .child(
                        el().key("plain-child")
                            .size(60.0, 40.0)
                            .pin(Some(10.0), Some(10.0), None, None)
                            .on_hover(|_: &mut S| {}),
                    )
                    // Nested opted-in child wins when enabled; skipped when disabled.
                    .child(
                        el().key("inner")
                            .size(80.0, 40.0)
                            .pin(Some(100.0), Some(10.0), None, None)
                            .radius(8.0)
                            .disabled(s.inner_disabled)
                            .system_context_menu(
                                |_: &S| PopupMenu::new().item(PopupItem::new("inner-act", "Inner")),
                                |s: &mut S, id: &str, _| s.picked.push(format!("inner:{id}")),
                            ),
                    ),
            )
            // Existing custom Rune secondary menu stays completely untouched.
            .child(
                el().key("custom-row")
                    .size(200.0, 40.0)
                    .pin(Some(20.0), Some(150.0), None, None)
                    .on_secondary_press(|s: &mut S, _, _| s.secondary_hits += 1),
            )
            .children(s.modal_open.then(|| {
                el().key("dialog")
                    .size(120.0, 80.0)
                    .pin(Some(90.0), Some(60.0), None, None)
                    .modal(true, |s: &mut S| s.modal_open = false)
            }))
    }

    let mut rt = Runtime::new(
        S {
            zoom: 1.0,
            ..S::default()
        },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Plain child inside outer bubbles to outer and reports outer's rounded rect.
    let hit_outer = rt
        .system_context_menu_at(40.0, 30.0)
        .expect("outer should match via plain child");
    assert_eq!(hit_outer.key.as_deref(), Some("outer"));
    assert!(approx(hit_outer.rect[0], 20.0));
    assert!(approx(hit_outer.rect[1], 16.0));
    assert!(approx(hit_outer.rect[2], 200.0));
    assert!(approx(hit_outer.rect[3], 120.0));
    assert!(approx(hit_outer.corner_radius, 12.0));
    assert!(plan_context_menu(&hit_outer).is_some());

    // 2. Deepest opted-in child wins over outer.
    let hit_inner = rt
        .system_context_menu_at(140.0, 36.0)
        .expect("inner should win over outer");
    assert_eq!(hit_inner.key.as_deref(), Some("inner"));
    assert!(approx(hit_inner.corner_radius, 8.0));

    // 3. Action dispatch runs on_action and commits state.
    assert!(rt.invoke_system_context_menu_action(&hit_inner.path, "inner-act"));
    assert!(rt.invoke_system_context_menu_action(&hit_outer.path, "outer-delete"));
    assert!(!rt.invoke_system_context_menu_action("root/missing", "outer-open"));
    rt.frame(0.0);
    assert_eq!(rt.state.picked, ["inner:inner-act", "outer:outer-delete"]);

    // 4. Disabled inner is skipped and bubbles to enabled outer; invoking disabled path returns false.
    rt.update(|s, _| s.inner_disabled = true);
    rt.frame(0.0);
    let bubbled = rt
        .system_context_menu_at(140.0, 36.0)
        .expect("disabled inner should bubble to outer");
    assert_eq!(bubbled.key.as_deref(), Some("outer"));
    assert!(!rt.invoke_system_context_menu_action(&hit_inner.path, "inner-act"));

    // 5. Empty PopupMenu suppresses the system context menu.
    rt.update(|s, _| s.suppress_menu = true);
    rt.frame(0.0);
    assert!(rt.system_context_menu_at(40.0, 30.0).is_none());

    // 6. Active modal blocks system context menu queries and action dispatch behind it.
    rt.update(|s, _| {
        s.suppress_menu = false;
        s.modal_open = true;
    });
    rt.frame(0.0);
    assert!(rt.system_context_menu_at(40.0, 30.0).is_none());
    assert!(!rt.invoke_system_context_menu_action(&hit_outer.path, "outer-open"));

    // 7. Existing custom Rune secondary menu works normally and never triggers system context menu.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(0.0);
    assert!(rt.system_context_menu_at(60.0, 170.0).is_none());
    rt.secondary_down(60.0, 170.0);
    rt.secondary_up(60.0, 170.0);
    rt.frame(0.0);
    assert_eq!(rt.state.secondary_hits, 1);

    // 8. Window-space projection scales bounds and corner radius by zoom.
    rt.update(|s, _| s.zoom = 1.5);
    rt.frame(0.0);
    let win_hit = rt
        .system_context_menu_at_window(60.0, 45.0)
        .expect("zoomed window hit should resolve outer");
    assert_eq!(win_hit.key.as_deref(), Some("outer"));
    assert!(approx(win_hit.rect[0], 30.0));
    assert!(approx(win_hit.rect[1], 24.0));
    assert!(approx(win_hit.rect[2], 300.0));
    assert!(approx(win_hit.rect[3], 180.0));
    assert!(approx(win_hit.corner_radius, 18.0));
}

#[test]
fn system_context_menu_preserves_erased_rc_memo_keep_epoch_and_hot_sizes() {
    // 1. 64-bit packed El/Node/Handlers sizes stay untouched and plain elements skip HandlersRare.
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must stay 160 bytes");
        assert_eq!(
            std::mem::size_of::<crate::runtime::Node>(),
            136,
            "Node must stay 136 bytes"
        );
        assert!(
            std::mem::size_of::<crate::el::Handlers>() <= 128,
            "Handlers must stay <= 128 bytes"
        );
    }
    let plain = el().on_press(|_: &mut ()| {});
    assert!(
        plain.handlers.get().unwrap().rare.is_empty(),
        "plain interactive elements must not allocate HandlersRare"
    );

    // 2. Pre-erased handlers move single Rc directly into SystemContextMenuSpec without wrapping.
    #[derive(Clone, Default)]
    struct S {
        attached: bool,
        tick: u32,
        picked: Vec<String>,
    }
    let build = SystemContextMenuBuildHandler::new(|_: &S| {
        PopupMenu::new().item(PopupItem::new("share", "Share"))
    });
    let act = SystemContextMenuActionHandler::new(|s: &mut S, id: &str, _: &mut Tx| {
        s.picked.push(id.to_owned());
    });
    let built = el().system_context_menu_handler(build.clone(), act.clone());
    let spec = built
        .handlers
        .get()
        .unwrap()
        .system_context_menu
        .as_ref()
        .unwrap();
    assert!(Rc::ptr_eq(&spec.build, &build.0));
    assert!(Rc::ptr_eq(&spec.on_action, &act.0));

    // 3. Memo verification + keep_epoch detect toggling system_context_menu cleanly.
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let attached = s.attached;
        let row = memo("memo-row", attached, move || {
            let base = el().size(120.0, 40.0);
            if attached {
                base.system_context_menu(
                    |_: &S| PopupMenu::new().item(PopupItem::new("copy", "Copy")),
                    |s: &mut S, id: &str, _| s.picked.push(id.to_owned()),
                )
            } else {
                base
            }
        });
        col()
            .key("root")
            .size(200.0, 100.0)
            .child(row)
            .child(el().key("ticker").size(10.0, 10.0 + s.tick as f32))
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.verify_memos(MemoVerifyMode::STRICT);
    rt.frame(0.0);
    let epoch_without = node_epoch(&rt, "memo-row");
    assert!(rt.system_context_menu_at(40.0, 20.0).is_none());

    // Unrelated commit keeps memo-row epoch unchanged.
    rt.update(|s, _| s.tick = 1);
    rt.frame(0.0);
    assert_eq!(node_epoch(&rt, "memo-row"), epoch_without);

    // Enabling system_context_menu invalidates keep_epoch and exposes the hit target.
    rt.update(|s, _| s.attached = true);
    rt.frame(0.0);
    let epoch_with = node_epoch(&rt, "memo-row");
    assert_ne!(
        epoch_with, epoch_without,
        "attaching system_context_menu must advance keep_epoch"
    );
    let hit = rt
        .system_context_menu_at(40.0, 20.0)
        .expect("memo-row should expose system_context_menu");
    assert!(rt.invoke_system_context_menu_action(&hit.path, "copy"));
    rt.frame(0.0);
    assert_eq!(rt.state.picked, ["copy"]);

    // Unrelated commit while attached preserves keep_epoch and passes strict memo verification.
    rt.update(|s, _| s.tick = 2);
    rt.frame(0.0);
    assert_eq!(node_epoch(&rt, "memo-row"), epoch_with);

    // Removing system_context_menu advances keep_epoch again.
    rt.update(|s, _| s.attached = false);
    rt.frame(0.0);
    assert_ne!(node_epoch(&rt, "memo-row"), epoch_with);
    assert!(rt.system_context_menu_at(40.0, 20.0).is_none());
}