use super::*;

// AppKit NSWindow.CollectionBehavior mutual-exclusion groups (from AppKit/NSWindow.h):
// at most one bit from each group may be set at once.
const SPACE_GROUP: usize = MAC_COLLECTION_CAN_JOIN_ALL_SPACES | MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE;
const EXPOSE_GROUP: usize = (1 << 2) | (1 << 3) | MAC_COLLECTION_STATIONARY; // Managed | Transient | Stationary
const CYCLE_GROUP: usize = (1 << 5) | MAC_COLLECTION_IGNORES_CYCLE; // ParticipatesInCycle | IgnoresCycle
const FULL_SCREEN_GROUP: usize = (1 << 7) | MAC_COLLECTION_FULL_SCREEN_AUXILIARY | (1 << 9); // Primary | Auxiliary | None
const TILING_GROUP: usize = (1 << 11) | (1 << 12); // FullScreenAllowsTiling | FullScreenDisallowsTiling
const STAGE_GROUP: usize = (1 << 16) | (1 << 17) | MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS; // Primary | Auxiliary | CanJoinAllApplications

fn assert_valid_appkit_groups(bits: usize, label: &str) {
    for (name, group) in [
        ("space", SPACE_GROUP),
        ("expose", EXPOSE_GROUP),
        ("cycle", CYCLE_GROUP),
        ("full_screen", FULL_SCREEN_GROUP),
        ("tiling", TILING_GROUP),
        ("stage", STAGE_GROUP),
    ] {
        assert!(
            (bits & group).count_ones() <= 1,
            "{label}: AppKit {name} group has mutually exclusive bits set in {bits:#x}"
        );
    }
}

#[test]
fn launcher_panel_defaults_to_move_to_active_space_without_can_join_all_spaces() {
    let launcher = WindowOptions::launcher_panel();
    assert!(launcher.native.launcher && launcher.native.nonactivating_panel);
    assert_eq!(launcher.native.collection_behavior, None);

    let bits = launcher.native.panel_collection_behavior();
    assert_eq!(bits, LAUNCHER_PANEL_COLLECTION_BEHAVIOR);
    assert_ne!(bits & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE, 0, "launcher must move to active Space");
    assert_eq!(bits & MAC_COLLECTION_CAN_JOIN_ALL_SPACES, 0, "launcher must not combine CanJoinAllSpaces");
    assert_ne!(bits & MAC_COLLECTION_STATIONARY, 0);
    assert_ne!(bits & MAC_COLLECTION_IGNORES_CYCLE, 0);
    assert_ne!(bits & MAC_COLLECTION_FULL_SCREEN_AUXILIARY, 0);
    assert_ne!(bits & MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS, 0);
    assert_valid_appkit_groups(bits, "launcher default");

    // Amending unrelated options or runtime overlays keeps the launcher default mask.
    let amended = WindowOptions::launcher_panel()
        .macos(|m| m.corner_radius(16.0).shadow(true))
        .native
        .with_portable_exclude(Some(true))
        .with_runtime_document(None, Some(&false));
    assert_eq!(amended.panel_collection_behavior(), LAUNCHER_PANEL_COLLECTION_BEHAVIOR);
}

#[test]
fn overlay_and_non_launcher_panel_keep_can_join_all_spaces() {
    assert_valid_appkit_groups(OVERLAY_PANEL_COLLECTION_BEHAVIOR, "overlay default");
    assert_ne!(OVERLAY_PANEL_COLLECTION_BEHAVIOR & MAC_COLLECTION_CAN_JOIN_ALL_SPACES, 0);
    assert_eq!(OVERLAY_PANEL_COLLECTION_BEHAVIOR & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE, 0);

    let panel = MacWindowOptions::default().nonactivating_panel(true);
    assert!(!panel.launcher);
    assert_eq!(panel.panel_collection_behavior(), OVERLAY_PANEL_COLLECTION_BEHAVIOR);

    // Turning off nonactivating_panel clears launcher mode and leaves ordinary window defaults untouched.
    let ordinary = WindowOptions::launcher_panel().macos(|m| m.nonactivating_panel(false));
    assert!(!ordinary.native.nonactivating_panel && !ordinary.native.launcher);
    assert_eq!(ordinary.native.window_collection_behavior(), None);
}

#[test]
fn explicit_collection_behavior_overrides_launcher_and_panel_defaults() {
    // Callers can explicitly opt a launcher back into CanJoinAllSpaces or Default (0).
    let explicit_all = MAC_COLLECTION_CAN_JOIN_ALL_SPACES
        | MAC_COLLECTION_STATIONARY
        | MAC_COLLECTION_IGNORES_CYCLE
        | MAC_COLLECTION_FULL_SCREEN_AUXILIARY;
    let launcher_all = WindowOptions::launcher_panel().macos(|m| m.collection_behavior(explicit_all));
    assert_eq!(launcher_all.native.panel_collection_behavior(), explicit_all);
    assert_ne!(launcher_all.native.panel_collection_behavior() & MAC_COLLECTION_CAN_JOIN_ALL_SPACES, 0);
    assert_eq!(launcher_all.native.panel_collection_behavior() & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE, 0);

    let launcher_default = WindowOptions::launcher_panel().macos(|m| m.collection_behavior(0));
    assert_eq!(launcher_default.native.panel_collection_behavior(), 0);

    // Unknown/future macOS bits pass through unchanged.
    let future_bit = 1usize << 20;
    let custom = MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE | MAC_COLLECTION_FULL_SCREEN_AUXILIARY | future_bit;
    let launcher_custom = WindowOptions::launcher_panel().macos(|m| m.collection_behavior(custom));
    assert_eq!(launcher_custom.native.panel_collection_behavior(), custom);

    let ordinary = MacWindowOptions::default().collection_behavior(explicit_all);
    assert_eq!(ordinary.window_collection_behavior(), Some(explicit_all));
}

#[test]
fn sanitize_collection_behavior_prevents_mutually_exclusive_space_bits() {
    // Combining CanJoinAllSpaces and MoveToActiveSpace throws NSInvalidArgumentException in AppKit.
    let combined = OVERLAY_PANEL_COLLECTION_BEHAVIOR | MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE;
    assert_eq!(sanitize_collection_behavior(combined), LAUNCHER_PANEL_COLLECTION_BEHAVIOR);
    assert_valid_appkit_groups(sanitize_collection_behavior(combined), "sanitized combined");

    let bare_conflict = MAC_COLLECTION_CAN_JOIN_ALL_SPACES | MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE;
    assert_eq!(sanitize_collection_behavior(bare_conflict), MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE);

    let future_bit = 1usize << 22;
    let with_extra = bare_conflict | MAC_COLLECTION_FULL_SCREEN_AUXILIARY | future_bit;
    assert_eq!(
        sanitize_collection_behavior(with_extra),
        MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE | MAC_COLLECTION_FULL_SCREEN_AUXILIARY | future_bit
    );

    // Non-conflicting masks pass through unchanged.
    for mask in [
        0,
        MAC_COLLECTION_CAN_JOIN_ALL_SPACES,
        MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE,
        OVERLAY_PANEL_COLLECTION_BEHAVIOR,
        LAUNCHER_PANEL_COLLECTION_BEHAVIOR,
        MAC_COLLECTION_STATIONARY | MAC_COLLECTION_FULL_SCREEN_AUXILIARY,
    ] {
        assert_eq!(sanitize_collection_behavior(mask), mask);
    }

    // Both panel and ordinary-window accessors apply the guard.
    let panel = WindowOptions::launcher_panel().macos(|m| m.collection_behavior(combined));
    assert_eq!(panel.native.panel_collection_behavior(), LAUNCHER_PANEL_COLLECTION_BEHAVIOR);
    let ordinary = MacWindowOptions::default().collection_behavior(bare_conflict);
    assert_eq!(ordinary.window_collection_behavior(), Some(MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE));
}

#[test]
fn rejoin_spaces_action_handles_all_spaces_and_move_to_active_space_panels() {
    // CanJoinAllSpaces panels (overlays): toggle Default -> mask unless already visible on active Space.
    assert_eq!(
        rejoin_spaces_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, false, false),
        RejoinAction::ResetAllSpaces { order_out: false }
    );
    assert_eq!(
        rejoin_spaces_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, false, true),
        RejoinAction::ResetAllSpaces { order_out: false }
    );
    assert_eq!(
        rejoin_spaces_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, true, true),
        RejoinAction::None
    );
    assert_eq!(
        rejoin_spaces_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, true, false),
        RejoinAction::ResetAllSpaces { order_out: true }
    );

    // MoveToActiveSpace panels (launchers): hidden panels simply order in; a panel still visible
    // on another Space orders out first so OrderIn moves it onto the active Space.
    assert_eq!(
        rejoin_spaces_action(LAUNCHER_PANEL_COLLECTION_BEHAVIOR, false, false),
        RejoinAction::None
    );
    assert_eq!(
        rejoin_spaces_action(LAUNCHER_PANEL_COLLECTION_BEHAVIOR, false, true),
        RejoinAction::None
    );
    assert_eq!(
        rejoin_spaces_action(LAUNCHER_PANEL_COLLECTION_BEHAVIOR, true, true),
        RejoinAction::None
    );
    assert_eq!(
        rejoin_spaces_action(LAUNCHER_PANEL_COLLECTION_BEHAVIOR, true, false),
        RejoinAction::OrderOut
    );

    // Panels with neither Space bit need no rejoin action.
    let neutral = MAC_COLLECTION_STATIONARY | MAC_COLLECTION_FULL_SCREEN_AUXILIARY;
    for (visible, active) in [(false, false), (false, true), (true, false), (true, true)] {
        assert_eq!(rejoin_spaces_action(0, visible, active), RejoinAction::None);
        assert_eq!(rejoin_spaces_action(neutral, visible, active), RejoinAction::None);
    }

    // Defensive: a conflicting mask resolves to MoveToActiveSpace rather than all-Spaces reset.
    let combined = OVERLAY_PANEL_COLLECTION_BEHAVIOR | MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE;
    assert_eq!(rejoin_spaces_action(combined, false, false), RejoinAction::None);
    assert_eq!(rejoin_spaces_action(combined, true, false), RejoinAction::OrderOut);
}
