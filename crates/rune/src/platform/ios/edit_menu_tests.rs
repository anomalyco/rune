//! Host-runnable tests for `platform::ios::edit_menu`: action availability matrix, selection
//! anchor rect & source point clamping, `UIEditMenuInteraction` state machine transitions, and
//! popup-vs-direct S3 `EditAction` dispatch.

use crate::runtime::selection::touch_ui::{
    HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};
use crate::{PopupItem, PopupMenu};

use super::edit_actions::EditAction;
use super::edit_menu::{
    EditMenuActions, EditMenuEffect, EditMenuEvent, EditMenuPhase, EditMenuState,
    anchor_for_selection, step_edit_menu,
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

    // Presenting with pending popup transitions to Visible and emits Present.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Show {
            target_rect: [40.0, 80.0, 100.0, 20.0],
            source_point: (90.0, 80.0),
            actions,
            has_pending_popup: true,
        },
    );
    assert!(state.is_visible());
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::Present {
            target_rect: [40.0, 80.0, 100.0, 20.0],
            source_point: (90.0, 80.0),
            actions,
        }]
    );

    // Sub-pixel jitter during Sync emits nothing.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Sync {
            target_rect: [40.4, 80.2, 100.0, 20.0],
            source_point: (90.4, 80.2),
            actions,
        },
    );
    assert!(effs.is_empty());

    // Scrolling selection rect emits UpdatePosition.
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Sync {
            target_rect: [40.0, 130.0, 100.0, 20.0],
            source_point: (90.0, 130.0),
            actions,
        },
    );
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::UpdatePosition {
            target_rect: [40.0, 130.0, 100.0, 20.0],
            source_point: (90.0, 130.0),
            actions,
        }]
    );

    // Picking Copy resolves the open popup with `Some("copy")`.
    let effs = step_edit_menu(&mut state, EditMenuEvent::ActionPicked(EditAction::Copy));
    assert_eq!(state.phase, EditMenuPhase::Hidden);
    assert_eq!(Vec::from_iter(effs).as_slice(), &[EditMenuEffect::ResolvePopup(Some("copy"))]);

    // Toggle (3-finger tap) opens without a pending popup; picking Undo dispatches directly.
    let undo_acts = EditMenuActions::from_flags(false, false, true, false, true, false);
    let effs = step_edit_menu(
        &mut state,
        EditMenuEvent::Toggle {
            target_rect: [10.0, 20.0, 2.0, 18.0],
            source_point: (11.0, 20.0),
            actions: undo_acts,
        },
    );
    assert!(state.is_visible());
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
            actions,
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
            actions,
            has_pending_popup: true,
        },
    );
    let effs = step_edit_menu(&mut state, EditMenuEvent::Hide);
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[EditMenuEffect::ResolvePopup(None), EditMenuEffect::Dismiss]
    );
}