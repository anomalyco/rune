//! Host-runnable tests for `platform::ios::edit_menu`: action availability matrix, `PopupMenu` ->
//! `EditMenuPlan` planning (inline sections, nested submenus, SF Symbols, disabled/destructive/
//! checked attributes), selection anchor rect & source point clamping, `UIEditMenuInteraction`
//! state machine transitions (including the next-frame `SyncPopup` clobber guard), and
//! popup-vs-direct S3 `EditAction` dispatch.

use std::sync::Arc;

use crate::runtime::selection::touch_ui::{
    HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};
use crate::{PopupItem, PopupMenu};

use super::context_menu::{
    ItemAttributes, UI_MENU_ELEMENT_ATTRIBUTES_DESTRUCTIVE, UI_MENU_ELEMENT_ATTRIBUTES_DISABLED,
    UI_MENU_ELEMENT_STATE_OFF, UI_MENU_ELEMENT_STATE_ON,
};
use super::edit_actions::EditAction;
use super::edit_menu::{
    EditMenuActions, EditMenuContent, EditMenuEffect, EditMenuEvent, EditMenuNode, EditMenuPhase,
    EditMenuPlan, EditMenuState, UI_EDIT_MENU_ARROW_DIRECTION_DOWN, anchor_for_selection,
    step_edit_menu,
};

#[test]
fn edit_menu_actions_order_and_popup_extraction() {
    let menu = PopupMenu::new()
        .item(PopupItem::new("cut", "Cut").enabled(false))
        .item(PopupItem::new("copy", "Copy").enabled(true))
        .item(PopupItem::new("paste", "Paste").enabled(true))
        .item(PopupItem::new("select-all", "Select All").enabled(true));

    let acts = EditMenuActions::from_popup_menu(&menu, true);
    assert!(!acts.contains(EditMenuActions::CUT));
    assert!(acts.contains(EditMenuActions::COPY));
    assert!(acts.contains(EditMenuActions::PASTE));
    assert!(acts.contains(EditMenuActions::SELECT_ALL));
    assert_eq!(
        acts.ordered_actions(),
        vec![EditAction::Copy, EditAction::Paste, EditAction::SelectAll]
    );

    // Empty field suppresses Select All even when the popup item is present.
    let empty_acts = EditMenuActions::from_popup_menu(&menu, false);
    assert!(!empty_acts.contains(EditMenuActions::SELECT_ALL));

    // Full flag set including Undo/Redo preserves canonical order.
    assert!(EditMenuActions::NONE.is_empty());
    let all = EditMenuActions::from_flags(true, true, true, true, true, true);
    assert_eq!(
        all.ordered_actions(),
        vec![
            EditAction::Cut,
            EditAction::Copy,
            EditAction::Paste,
            EditAction::SelectAll,
            EditAction::Undo,
            EditAction::Redo,
        ]
    );
}

#[test]
fn edit_menu_plan_maps_sections_submenus_symbols_and_attributes() {
    let menu = PopupMenu::new()
        .item(PopupItem::new("cut", "Cut").enabled(false))
        .item(PopupItem::new("copy", "Copy").enabled(true))
        .item(PopupItem::new("look-up", "Look Up").symbol(" book "))
        .item(PopupItem::new("search", "Search Web").symbol("   "))
        .separator()
        .item(PopupItem::new("highlight", "Highlight").checked(true))
        .item(PopupItem::new("note", "Unavailable").enabled(false))
        .item(PopupItem::new("delete", "Delete").destructive(true))
        .submenu(
            "More",
            PopupMenu::new()
                .item(PopupItem::new("share", "Share").symbol("square.and.arrow.up"))
                .separator()
                .item(PopupItem::new("report", "Report").destructive(true)),
        )
        .submenu_enabled(
            "Disabled Group",
            PopupMenu::new().item(PopupItem::new("child", "Child")),
            false,
        );

    let plan = EditMenuPlan::from_popup_menu(&menu, false).expect("non-empty plan");
    assert_eq!(plan.sections.len(), 2);
    assert_eq!(plan.sections[0].len(), 3, "disabled built-in Cut is omitted");
    assert_eq!(
        plan.sections[0][0],
        EditMenuNode::Action {
            id: "copy".into(),
            title: "Copy".into(),
            symbol: None,
            attributes: ItemAttributes { enabled: true, destructive: false, checked: false },
        }
    );
    assert_eq!(
        plan.sections[0][1],
        EditMenuNode::Action {
            id: "look-up".into(),
            title: "Look Up".into(),
            symbol: Some("book".into()),
            attributes: ItemAttributes { enabled: true, destructive: false, checked: false },
        }
    );
    assert_eq!(
        plan.sections[0][2],
        EditMenuNode::Action {
            id: "search".into(),
            title: "Search Web".into(),
            symbol: None,
            attributes: ItemAttributes { enabled: true, destructive: false, checked: false },
        }
    );

    assert_eq!(plan.sections[1].len(), 5);
    let EditMenuNode::Action { attributes: hl_attrs, .. } = &plan.sections[1][0] else {
        panic!("expected highlight action");
    };
    assert_eq!(hl_attrs.uikit_state(), UI_MENU_ELEMENT_STATE_ON);
    assert_eq!(hl_attrs.uikit_attributes(), 0);

    let EditMenuNode::Action { attributes: dis_attrs, .. } = &plan.sections[1][1] else {
        panic!("expected disabled note action");
    };
    assert_eq!(dis_attrs.uikit_attributes(), UI_MENU_ELEMENT_ATTRIBUTES_DISABLED);
    assert_eq!(dis_attrs.uikit_state(), UI_MENU_ELEMENT_STATE_OFF);

    let EditMenuNode::Action { attributes: del_attrs, .. } = &plan.sections[1][2] else {
        panic!("expected destructive delete action");
    };
    assert_eq!(del_attrs.uikit_attributes(), UI_MENU_ELEMENT_ATTRIBUTES_DESTRUCTIVE);

    let EditMenuNode::Submenu { title, enabled, sections } = &plan.sections[1][3] else {
        panic!("expected More submenu");
    };
    assert_eq!(title, "More");
    assert!(*enabled);
    assert_eq!(sections.len(), 2);

    let EditMenuNode::Submenu { title, enabled, sections } = &plan.sections[1][4] else {
        panic!("expected Disabled Group submenu");
    };
    assert_eq!(title, "Disabled Group");
    assert!(!*enabled);
    let EditMenuNode::Action { attributes: child_attrs, .. } = &sections[0][0] else {
        panic!("expected cascaded disabled child action");
    };
    assert!(!child_attrs.enabled);

    // Duplicate ids fail validation and produce no plan.
    let dup = PopupMenu::new()
        .item(PopupItem::new("dup", "One"))
        .item(PopupItem::new("dup", "Two"));
    assert!(EditMenuPlan::from_popup_menu(&dup, true).is_none());

    // Menu with only disabled built-in Copy produces no plan.
    let only_disabled_copy = PopupMenu::new().item(PopupItem::new("copy", "Copy").enabled(false));
    assert!(EditMenuPlan::from_popup_menu(&only_disabled_copy, false).is_none());
}

#[test]
fn anchor_for_selection_prefers_content_rect_clamps_to_viewport_and_falls_back_to_caret() {
    let snap = TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldRange,
        start: HandleAnchor { x: 40.0, top: 80.0, bottom: 100.0, visible: true },
        end: Some(HandleAnchor { x: 140.0, top: 80.0, bottom: 100.0, visible: true }),
        content_rect: [40.0, 80.0, 140.0, 100.0],
        editable: true,
        can_copy: true,
        can_select_all: true,
        revision: 1,
    };
    let (rect, pt) = anchor_for_selection(Some(&snap), [0.0; 4], (390.0, 844.0));
    assert_eq!(rect, [40.0, 80.0, 100.0, 20.0]);
    assert_eq!(pt, (90.0, 80.0));

    // Off-screen negative/oversized content rect clamps into viewport bounds.
    let off = TouchSelectionSnapshot {
        content_rect: [-20.0, -10.0, 500.0, 30.0],
        ..snap
    };
    let (rect, pt) = anchor_for_selection(Some(&off), [0.0; 4], (390.0, 844.0));
    assert_eq!(rect, [0.0, 0.0, 390.0, 30.0]);
    assert_eq!(pt, (195.0, 0.0));

    // Missing snapshot falls back to sanitized caret rect.
    let (rect, pt) = anchor_for_selection(None, [60.0, 120.0, 2.0, 20.0], (390.0, 844.0));
    assert_eq!(rect, [60.0, 120.0, 2.0, 20.0]);
    assert_eq!(pt, (61.0, 120.0));
}

#[test]
fn edit_menu_state_machine_presents_updates_resolves_popups_and_dismisses() {
    let mut state = EditMenuState::default();
    let actions = EditMenuActions::from_flags(true, true, true, true, false, false);
    let content = EditMenuContent::Standard(actions);

    // Presenting with pending popup transitions to Visible and emits Present.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Show {
            target_rect: [40.0, 80.0, 100.0, 20.0],
            source_point: (90.0, 80.0),
            content: content.clone(),
            has_pending_popup: true,
        },
    );
    assert!(state.is_visible());
    assert!(state.has_pending_popup());
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::Present {
            target_rect: [40.0, 80.0, 100.0, 20.0],
            source_point: (90.0, 80.0),
            content: content.clone(),
        }]
    );

    // Sub-pixel jitter during Sync emits nothing.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Sync {
            target_rect: [40.4, 80.2, 100.0, 20.0],
            source_point: (90.4, 80.2),
            content: content.clone(),
        },
    );
    assert!(effs.is_empty());

    // Scrolling selection rect emits UpdatePosition.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Sync {
            target_rect: [40.0, 130.0, 100.0, 20.0],
            source_point: (90.0, 130.0),
            content: content.clone(),
        },
    );
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::UpdatePosition {
            target_rect: [40.0, 130.0, 100.0, 20.0],
            source_point: (90.0, 130.0),
            content: content.clone(),
        }]
    );

    // Picking Copy resolves the open popup with `Some("copy")`.
    let effs = step_edit_menu(&mut state, EditMenuEvent::ActionPicked(EditAction::Copy));
    assert_eq!(state.phase, EditMenuPhase::Hidden);
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::ResolvePopup(Some("copy".into()))]
    );

    // Toggle (3-finger tap) opens without a pending popup; picking Undo dispatches directly.
    let undo_acts = EditMenuActions::from_flags(false, false, true, false, true, false);
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Toggle {
            target_rect: [10.0, 20.0, 2.0, 18.0],
            source_point: (11.0, 20.0),
            content: EditMenuContent::Standard(undo_acts),
        },
    );
    assert!(state.is_visible());
    assert!(!state.has_pending_popup());
    assert!(matches!(Vec::from_iter(effs).as_slice(), [EditMenuEffect::Present { .. }]));

    let effs = step_edit_menu(&mut state, EditMenuEvent::ActionPicked(EditAction::Undo));
    assert_eq!(state.phase, EditMenuPhase::Hidden);
    assert_eq!(Vec::from_iter(effs).as_slice(), &[EditMenuEffect::DispatchAction(EditAction::Undo)]);

    // UIKit dismissal cancels any open popup without emitting redundant Dismiss.
    let _ = step_edit_menu(
        &mut state,
        EditMenuEvent::Show {
            target_rect: [40.0, 80.0, 100.0, 20.0],
            source_point: (90.0, 80.0),
            content: content.clone(),
            has_pending_popup: true,
        },
    );
    let effs = step_edit_menu(&mut state, EditMenuEvent::UiKitDismissed);
    assert_eq!(state.phase, EditMenuPhase::Hidden);
    assert_eq!(Vec::from_iter(effs).as_slice(), &[EditMenuEffect::ResolvePopup(None)]);

    // Hide while visible emits both ResolvePopup(None) and Dismiss.
    let _ = step_edit_menu(
        &mut state,
        EditMenuEvent::Show {
            target_rect: [40.0, 80.0, 100.0, 20.0],
            source_point: (90.0, 80.0),
            content,
            has_pending_popup: true,
        },
    );
    let effs = step_edit_menu(&mut state, EditMenuEvent::Hide);
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::ResolvePopup(None), EditMenuEffect::Dismiss]
    );
}

#[test]
fn sync_popup_preserves_custom_content_across_frames_repositions_and_dismisses_on_close() {
    let mut state = EditMenuState::default();
    let custom_menu = PopupMenu::new()
        .item(PopupItem::new("copy", "Copy"))
        .item(PopupItem::new("look-up", "Look Up").symbol("book"))
        .item(PopupItem::new("search-web", "Search Web"));
    let plan = Arc::new(EditMenuPlan::from_popup_menu(&custom_menu, false).expect("plan"));
    let popup_content = EditMenuContent::Popup(Arc::clone(&plan));

    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Show {
            target_rect: [30.0, 60.0, 90.0, 22.0],
            source_point: (75.0, 60.0),
            content: popup_content.clone(),
            has_pending_popup: true,
        },
    );
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::Present {
            target_rect: [30.0, 60.0, 90.0, 22.0],
            source_point: (75.0, 60.0),
            content: popup_content.clone(),
        }]
    );

    // Next-frame SyncPopup while front text menu is still open must NOT clobber or re-present.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::SyncPopup {
            target_rect: [30.2, 60.3, 90.0, 22.0],
            source_point: (75.2, 60.3),
            popup_still_open: true,
        },
    );
    assert!(effs.is_empty());
    assert!(matches!(
        &state.phase,
        EditMenuPhase::Visible { content, has_pending_popup: true, .. } if *content == popup_content
    ));

    // Scrolling updates position while preserving the exact Popup(Arc<EditMenuPlan>) content.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::SyncPopup {
            target_rect: [30.0, 120.0, 90.0, 22.0],
            source_point: (75.0, 120.0),
            popup_still_open: true,
        },
    );
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::UpdatePosition {
            target_rect: [30.0, 120.0, 90.0, 22.0],
            source_point: (75.0, 120.0),
            content: popup_content.clone(),
        }]
    );

    // Picking a custom item resolves the popup with that exact id.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::PopupItemPicked("look-up".to_owned()),
    );
    assert_eq!(state.phase, EditMenuPhase::Hidden);
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::ResolvePopup(Some("look-up".into()))]
    );

    // Re-open, then simulate runtime closing the text menu: SyncPopup dismisses without a
    // spurious ResolvePopup(None).
    let _ = step_edit_menu(
        &mut state,
        EditMenuEvent::Show {
            target_rect: [30.0, 60.0, 90.0, 22.0],
            source_point: (75.0, 60.0),
            content: popup_content,
            has_pending_popup: true,
        },
    );
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::SyncPopup {
            target_rect: [30.0, 60.0, 90.0, 22.0],
            source_point: (75.0, 60.0),
            popup_still_open: false,
        },
    );
    assert_eq!(state.phase, EditMenuPhase::Hidden);
    assert_eq!(Vec::from_iter(effs).as_slice(), &[EditMenuEffect::Dismiss]);
}

#[test]
fn edit_menu_plan_formats_badge_into_title_and_skips_empty() {
    let menu = PopupMenu::new()
        .item(PopupItem::new("plain", "Plain"))
        .item(PopupItem::new("empty", "Empty").badge(""))
        .item(PopupItem::new("host", "prod-db").badge("offline"));
    let plan = EditMenuPlan::from_popup_menu(&menu, false).expect("non-empty plan");
    let titles: Vec<&str> = plan.sections[0]
        .iter()
        .map(|node| match node {
            EditMenuNode::Action { title, .. } => title.as_str(),
            other => panic!("expected action, got {other:?}"),
        })
        .collect();
    assert_eq!(titles, ["Plain", "Empty", "prod-db (offline)"]);
}

#[test]
fn edit_menu_prefers_downward_arrow_above_selection() {
    // Matches UIKit's `UIEditMenuArrowDirectionDown` (NSInteger = 2; Automatic = 0, Up = 1).
    assert_eq!(UI_EDIT_MENU_ARROW_DIRECTION_DOWN, 2isize);
}