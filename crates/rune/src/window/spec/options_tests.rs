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
    assert!(launcher.macos_options().launcher && launcher.macos_options().nonactivating_panel);
    assert_eq!(launcher.macos_options().collection_behavior, None);

    let bits = launcher.macos_options().panel_collection_behavior();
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
        .macos_options()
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
    assert!(!ordinary.macos_options().nonactivating_panel && !ordinary.macos_options().launcher);
    assert_eq!(ordinary.macos_options().window_collection_behavior(), None);
}

#[test]
fn explicit_collection_behavior_overrides_launcher_and_panel_defaults() {
    // Callers can explicitly opt a launcher back into CanJoinAllSpaces or Default (0).
    let explicit_all = MAC_COLLECTION_CAN_JOIN_ALL_SPACES
        | MAC_COLLECTION_STATIONARY
        | MAC_COLLECTION_IGNORES_CYCLE
        | MAC_COLLECTION_FULL_SCREEN_AUXILIARY;
    let launcher_all = WindowOptions::launcher_panel().macos(|m| m.collection_behavior(explicit_all));
    assert_eq!(launcher_all.macos_options().panel_collection_behavior(), explicit_all);
    assert_ne!(launcher_all.macos_options().panel_collection_behavior() & MAC_COLLECTION_CAN_JOIN_ALL_SPACES, 0);
    assert_eq!(launcher_all.macos_options().panel_collection_behavior() & MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE, 0);

    let launcher_default = WindowOptions::launcher_panel().macos(|m| m.collection_behavior(0));
    assert_eq!(launcher_default.macos_options().panel_collection_behavior(), 0);

    // Unknown/future macOS bits pass through unchanged.
    let future_bit = 1usize << 20;
    let custom = MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE | MAC_COLLECTION_FULL_SCREEN_AUXILIARY | future_bit;
    let launcher_custom = WindowOptions::launcher_panel().macos(|m| m.collection_behavior(custom));
    assert_eq!(launcher_custom.macos_options().panel_collection_behavior(), custom);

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
    assert_eq!(panel.macos_options().panel_collection_behavior(), LAUNCHER_PANEL_COLLECTION_BEHAVIOR);
    let ordinary = MacWindowOptions::default().collection_behavior(bare_conflict);
    assert_eq!(ordinary.window_collection_behavior(), Some(MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE));
}

#[test]
fn sanitize_collection_behavior_preserves_torn_tab_preview_flags_and_strips_conflict() {
    const FULL_SCREEN_DISALLOWS_TILING: usize = 1 << 12;
    let preview = MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE
        | MAC_COLLECTION_FULL_SCREEN_AUXILIARY
        | FULL_SCREEN_DISALLOWS_TILING;
    assert_eq!(sanitize_collection_behavior(preview), preview);
    assert_valid_appkit_groups(sanitize_collection_behavior(preview), "torn tab preview");
    let ordinary = MacWindowOptions::default().collection_behavior(preview);
    assert_eq!(ordinary.window_collection_behavior(), Some(preview));

    // Adding the mutually exclusive CanJoinAllSpaces bit clears only CanJoinAllSpaces.
    let conflicting = preview | MAC_COLLECTION_CAN_JOIN_ALL_SPACES;
    assert_eq!(sanitize_collection_behavior(conflicting), preview);
    assert_valid_appkit_groups(sanitize_collection_behavior(conflicting), "torn tab preview sanitized");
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

#[test]
fn active_space_rejoin_action_only_resets_visible_stranded_all_spaces_panels() {
    assert!(panel_joins_all_spaces(OVERLAY_PANEL_COLLECTION_BEHAVIOR));
    assert!(!panel_joins_all_spaces(LAUNCHER_PANEL_COLLECTION_BEHAVIOR));
    assert!(!panel_joins_all_spaces(0));
    assert!(!panel_joins_all_spaces(OVERLAY_PANEL_COLLECTION_BEHAVIOR | MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE));

    // Only visible CanJoinAllSpaces panels off the active Space auto-rejoin on Space switches.
    assert_eq!(
        active_space_rejoin_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, true, false),
        RejoinAction::ResetAllSpaces { order_out: true }
    );
    assert_eq!(
        active_space_rejoin_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, true, true),
        RejoinAction::None
    );
    assert_eq!(
        active_space_rejoin_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, false, false),
        RejoinAction::None
    );
    assert_eq!(
        active_space_rejoin_action(OVERLAY_PANEL_COLLECTION_BEHAVIOR, false, true),
        RejoinAction::None
    );

    // MoveToActiveSpace panels (launchers and custom overlays) stay on their Space until shown.
    for (visible, active) in [(false, false), (false, true), (true, false), (true, true)] {
        assert_eq!(active_space_rejoin_action(LAUNCHER_PANEL_COLLECTION_BEHAVIOR, visible, active), RejoinAction::None);
        assert_eq!(active_space_rejoin_action(0, visible, active), RejoinAction::None);
        let combined = OVERLAY_PANEL_COLLECTION_BEHAVIOR | MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE;
        assert_eq!(active_space_rejoin_action(combined, visible, active), RejoinAction::None);
    }
}

#[test]
fn macos_rejoin_spaces_flushes_transaction_and_covers_visible_overlays_and_panels() {
    let presentation = include_str!("../../../../rune-host/src/platform/macos/presentation.rs");
    let default_pos = presentation
        .find("panel.set_collection_behavior(Behavior::Default);")
        .expect("Behavior::Default reset");
    let flush_pos = presentation[default_pos..]
        .find("super::flush_present_transaction();")
        .expect("CATransaction flush between Default and restored behavior");
    let restore_pos = presentation[default_pos..]
        .find("panel.set_collection_behavior(sanitized);")
        .expect("restored collection behavior");
    assert!(
        flush_pos < restore_pos,
        "flush_present_transaction must run between Default and restored behavior"
    );
    assert!(presentation.contains("pub fn joins_all_spaces("));
    assert!(presentation.contains("pub fn rejoin_shown("));
    assert!(presentation.contains("pub fn rejoin_on_active_space_change("));

    let overlay_lifetime = include_str!("../../../../rune-host/src/overlay/lifetime.rs");
    assert!(
        overlay_lifetime.contains("self.rejoin_shown_panel(app);"),
        "show_fading must rejoin an already-shown macOS overlay stranded on another Space"
    );
    let overlay_host = include_str!("../../../../rune-host/src/overlay/any_host.rs");
    assert!(
        overlay_host.contains("Panel::joins_all_spaces")
            && overlay_host.contains("self.core.rejoin_active_space_panel(&mut *self.app);"),
        "OverlayHost must watch active Space changes for shown CanJoinAllSpaces panels and rejoin"
    );
    let window_show = include_str!("../../../../rune-host/src/window/host/lifecycle/show.rs");
    assert!(
        window_show.contains("Win::rejoin_shown_panel"),
        "Host::reveal must rejoin already-shown non-launcher macOS panels"
    );
    let window_host = include_str!("../../../../rune-host/src/window/host/any_host.rs");
    assert!(
        window_host.contains("Win::panel_joins_all_spaces")
            && window_host.contains("h.rejoin_active_space_panel();"),
        "Host must watch active Space changes for shown CanJoinAllSpaces panels and rejoin"
    );
}

#[test]
fn app_and_window_spec_app_id_default_override_and_clear() {
    let spec = || crate::AppSpec::new("Chooser", (640.0, 480.0), || (), |_, _| crate::el());
    assert_eq!(crate::App::new(spec()).app_id, None);
    assert_eq!(crate::WindowSpec::new("chooser", spec()).app.app_id, None);

    // Per-window app_id on App survives WindowSpec::from_app and .options().
    let app = crate::App::new(spec()).app_id("  io.example.Main.FileChooser  ");
    assert_eq!(app.app_id.as_deref(), Some("io.example.Main.FileChooser"));
    let from_app = crate::WindowSpec::from_app("chooser", app)
        .options(WindowOptions::default().resizable(false));
    assert_eq!(from_app.app.app_id.as_deref(), Some("io.example.Main.FileChooser"));

    // WindowSpec::app_id accepts owned Strings and overrides an App's value; options() keeps it.
    let overridden = from_app
        .app_id(String::from("io.example.Main.Dialog"))
        .options(WindowOptions::default());
    assert_eq!(overridden.app.app_id.as_deref(), Some("io.example.Main.Dialog"));

    // Blank strings clear the override back to None (inheriting process-global set_app_id).
    assert_eq!(overridden.app_id("   ").app.app_id, None);
    assert_eq!(crate::App::new(spec()).app_id("").app_id, None);
}

#[test]
fn effective_app_id_prefers_window_override_and_falls_back_to_process() {
    assert_eq!(
        effective_app_id(Some("io.example.Main.FileChooser"), Some("io.example.Main")),
        Some("io.example.Main.FileChooser")
    );
    assert_eq!(
        effective_app_id(Some("  io.example.Main.FileChooser "), Some("io.example.Main")),
        Some("io.example.Main.FileChooser")
    );
    assert_eq!(
        effective_app_id(Some("io.example.Main.FileChooser"), None),
        Some("io.example.Main.FileChooser")
    );
    assert_eq!(effective_app_id(None, Some("io.example.Main")), Some("io.example.Main"));
    assert_eq!(effective_app_id(Some(""), Some("io.example.Main")), Some("io.example.Main"));
    assert_eq!(effective_app_id(Some("   "), Some("io.example.Main")), Some("io.example.Main"));
    assert_eq!(effective_app_id(None, None), None);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn apply_unix_app_id_sets_winit_name_with_window_precedence_and_process_fallback() {
    let base = || WindowOptions::default().attributes("Chooser", (640.0, 480.0), None, true);

    let none = format!("{:?}", apply_unix_app_id(base(), None, None));
    assert!(none.contains("name: None"), "expected no name when both unset, got {none}");

    let process_only = format!("{:?}", apply_unix_app_id(base(), None, Some("io.example.Main")));
    assert!(
        process_only.contains("general: \"io.example.Main\", instance: \"io.example.Main\""),
        "expected process app_id fallback, got {process_only}"
    );

    let blank_window = format!("{:?}", apply_unix_app_id(base(), Some("  "), Some("io.example.Main")));
    assert!(
        blank_window.contains("general: \"io.example.Main\", instance: \"io.example.Main\""),
        "expected blank window app_id to fall back to process app_id, got {blank_window}"
    );

    let overridden = format!(
        "{:?}",
        apply_unix_app_id(base(), Some("io.example.Main.FileChooser"), Some("io.example.Main"))
    );
    assert!(
        overridden.contains("general: \"io.example.Main.FileChooser\", instance: \"io.example.Main.FileChooser\""),
        "expected per-window app_id to override process app_id, got {overridden}"
    );
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn host_creation_and_wayland_activation_use_per_window_app_id() {
    let create = include_str!("../../../../rune-host/src/window/host/create/plan.rs");
    assert!(
        create.contains("apply_unix_app_id(attrs, self.app_id.as_deref(), crate::app::app_id())"),
        "Host::try_create must apply per-window app_id with process fallback"
    );
    let show = include_str!("../../../../rune-host/src/window/host/lifecycle/show.rs");
    assert!(
        show.contains("effective_app_id(self.app_id.as_deref(), crate::app::app_id())"),
        "Host::wayland_activate must pass the resolved per-window app_id"
    );
}

#[test]
fn mac_window_options_restorable_state_normalizes_and_survives_overlays() {
    let default = MacWindowOptions::default();
    assert_eq!(default.restorable_state, None);
    assert!(!default.has_restorable_state());

    let empty = MacWindowOptions::default().restorable_state(Vec::new());
    assert_eq!(empty.restorable_state, None);
    assert!(!empty.has_restorable_state());

    let payload = vec![0x62, 0x70, 0x6c, 0x69, 0x73, 0x74];
    let configured = WindowOptions::default()
        .macos(|m| m.restorable_state(payload.clone()));
    assert_eq!(configured.macos_options().restorable_state.as_deref(), Some(payload.as_slice()));
    assert!(configured.macos_options().has_restorable_state());

    let overlaid = configured
        .macos_options()
        .with_portable_exclude(Some(true))
        .with_runtime_document(None, Some(&true));
    assert_eq!(overlaid.restorable_state.as_deref(), Some(payload.as_slice()));

    let cleared = configured.macos(|m| m.restorable_state(Vec::new()));
    assert_eq!(cleared.macos_options().restorable_state, None);
    assert!(!cleared.macos_options().has_restorable_state());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn macos_defers_initial_show_for_ordinary_windows_with_restorable_state_or_tabbing() {
    use crate::window::host::create::macos_defers_initial_show;
    use crate::window::state::{ReopenState, apply_create_plan};
    use crate::windows::OpenAs;
    use winit::dpi::{LogicalPosition, Position};

    // Ordinary windows with default options order front immediately; any pre-show property defers.
    assert!(!macos_defers_initial_show(false, false, false, false, false, false, false));
    assert!(macos_defers_initial_show(false, true, false, false, false, false, false));
    assert!(macos_defers_initial_show(false, false, true, false, false, false, false));
    assert!(macos_defers_initial_show(false, false, false, true, false, false, false));
    assert!(macos_defers_initial_show(false, false, false, false, true, false, false));
    assert!(macos_defers_initial_show(false, false, false, false, false, true, false));
    assert!(macos_defers_initial_show(false, false, false, false, false, false, true));
    // Exhaustive check across all 128 flag combinations; panels always keep their own hidden path.
    for bits in 0u8..(1 << 7) {
        let panel = (bits & (1 << 0)) != 0;
        let restorable = (bits & (1 << 1)) != 0;
        let tabbing = (bits & (1 << 2)) != 0;
        let collection = (bits & (1 << 3)) != 0;
        let level = (bits & (1 << 4)) != 0;
        let always_on_top = (bits & (1 << 5)) != 0;
        let click_through = (bits & (1 << 6)) != 0;
        let expected = !panel && (restorable || tabbing || collection || level || always_on_top || click_through);
        assert_eq!(
            macos_defers_initial_show(panel, restorable, tabbing, collection, level, always_on_top, click_through),
            expected,
            "bits={bits:#09b}",
        );
    }

    // Deferring open_as preserves explicit position and size while withholding maximized and
    // fullscreen until after `restoreStateWithCoder:` and tabbing setup run on the hidden NSWindow.
    let mut reopen = ReopenState::new(OpenAs::FullScreen { maximized: true });
    reopen.seed_initial(
        Some(Position::Logical(LogicalPosition::new(120.0, 80.0))),
        Some(crate::window::state::reopen::RestoredSize::Logical(960.0, 640.0)),
    );
    let plan = reopen.create_plan(true, false);
    let base = WindowOptions::default().attributes("Notes", (640.0, 480.0), None, false);
    let deferred = apply_create_plan(base, plan, true);
    assert_eq!(deferred.position, Some(Position::Logical(LogicalPosition::new(120.0, 80.0))));
    assert!(!deferred.maximized);
    assert!(deferred.fullscreen.is_none());
}

#[test]
fn mac_tabbing_mode_defaults_and_raw_round_trip() {
    assert_eq!(MacTabbingMode::default(), MacTabbingMode::Automatic);
    assert_eq!(MacTabbingMode::Automatic.to_raw(), 0);
    assert_eq!(MacTabbingMode::Preferred.to_raw(), 1);
    assert_eq!(MacTabbingMode::Disallowed.to_raw(), 2);

    assert_eq!(MacTabbingMode::from_raw(0), Some(MacTabbingMode::Automatic));
    assert_eq!(MacTabbingMode::from_raw(1), Some(MacTabbingMode::Preferred));
    assert_eq!(MacTabbingMode::from_raw(2), Some(MacTabbingMode::Disallowed));
    assert_eq!(MacTabbingMode::from_raw(-1), None);
    assert_eq!(MacTabbingMode::from_raw(3), None);
    assert_eq!(MacTabbingMode::from_raw(isize::MAX), None);
}

#[test]
fn mac_window_options_tabbing_normalizes_and_propagates_across_builders() {
    let default = MacWindowOptions::default();
    assert_eq!(default.tabbing_identifier, None);
    assert_eq!(default.tabbing_mode, None);
    assert!(!default.has_tabbing_config());

    // Blank and whitespace-only identifiers clear to None.
    let blank = MacWindowOptions::default().tabbing_identifier("");
    assert_eq!(blank.tabbing_identifier, None);
    assert!(!blank.has_tabbing_config());
    let spaces = MacWindowOptions::default().tabbing_identifier("   \t\n ");
    assert_eq!(spaces.tabbing_identifier, None);
    assert!(!spaces.has_tabbing_config());

    // Identifier trims surrounding whitespace without forcing tabbing_mode to Preferred.
    let id_only = MacWindowOptions::default().tabbing_identifier("  com.example.docs  ");
    assert_eq!(id_only.tabbing_identifier.as_deref(), Some("com.example.docs"));
    assert_eq!(id_only.tabbing_mode, None);
    assert!(id_only.has_tabbing_config());

    // Mode alone flags has_tabbing_config so NSWindow.setTabbingMode runs before order-in.
    let mode_only = MacWindowOptions::default().tabbing_mode(MacTabbingMode::Disallowed);
    assert_eq!(mode_only.tabbing_identifier, None);
    assert_eq!(mode_only.tabbing_mode, Some(MacTabbingMode::Disallowed));
    assert!(mode_only.has_tabbing_config());

    // Clearing a previously set identifier restores None.
    let cleared = id_only.clone().tabbing_identifier("   ");
    assert_eq!(cleared.tabbing_identifier, None);
    assert!(!cleared.has_tabbing_config());

    // Both together survive overlays and WindowOptions amendments.
    let opts = MacWindowOptions::default()
        .tabbing_identifier("com.example.workspace")
        .tabbing_mode(MacTabbingMode::Preferred);
    let overlaid = opts
        .with_portable_exclude(Some(true))
        .with_runtime_document(None, Some(&true));
    assert_eq!(overlaid.tabbing_identifier.as_deref(), Some("com.example.workspace"));
    assert_eq!(overlaid.tabbing_mode, Some(MacTabbingMode::Preferred));

    let amended = WindowOptions::default()
        .macos(|_| opts.clone())
        .macos(|m| m.tabbing_mode(MacTabbingMode::Automatic));
    assert_eq!(amended.macos_options().tabbing_identifier.as_deref(), Some("com.example.workspace"));
    assert_eq!(amended.macos_options().tabbing_mode, Some(MacTabbingMode::Automatic));

    // Propagates cleanly through App, WindowSpec, and SharedWindowSpec.
    let make_spec = || crate::AppSpec::new("Doc", (640.0, 480.0), || (), |_, _| crate::el());
    let app = crate::App::new(make_spec()).macos_window(opts.clone());
    assert_eq!(app.macos_window.tabbing_identifier.as_deref(), Some("com.example.workspace"));
    assert_eq!(app.macos_window.tabbing_mode, Some(MacTabbingMode::Preferred));

    let from_app = crate::WindowSpec::from_app("doc-1", app);
    assert_eq!(from_app.app.macos_window.tabbing_identifier.as_deref(), Some("com.example.workspace"));
    assert_eq!(from_app.app.macos_window.tabbing_mode, Some(MacTabbingMode::Preferred));

    let via_spec = crate::WindowSpec::new("doc-2", make_spec()).macos_window(opts.clone());
    assert_eq!(via_spec.app.macos_window.tabbing_identifier.as_deref(), Some("com.example.workspace"));
    assert_eq!(via_spec.app.macos_window.tabbing_mode, Some(MacTabbingMode::Preferred));
    let reset_spec = via_spec.options(WindowOptions::default());
    assert_eq!(reset_spec.app.macos_window.tabbing_identifier, None);
    assert_eq!(reset_spec.app.macos_window.tabbing_mode, None);

    let shared = crate::SharedWindowSpec::<()>::new("shared-1", "Shared", (640.0, 480.0), |_, _| crate::el())
        .macos_window(opts.clone());
    assert_eq!(shared.macos_window.tabbing_identifier.as_deref(), Some("com.example.workspace"));
    assert_eq!(shared.macos_window.tabbing_mode, Some(MacTabbingMode::Preferred));

    let shared_cfg = crate::SharedWindowSpec::<()>::new("shared-2", "Shared 2", (640.0, 480.0), |_, _| crate::el())
        .options(WindowOptions::default().macos(|_| opts));
    assert_eq!(shared_cfg.macos_window.tabbing_identifier.as_deref(), Some("com.example.workspace"));
    assert_eq!(shared_cfg.macos_window.tabbing_mode, Some(MacTabbingMode::Preferred));
    let shared_reset = shared_cfg.options(WindowOptions::default());
    assert_eq!(shared_reset.macos_window.tabbing_identifier, None);
    assert_eq!(shared_reset.macos_window.tabbing_mode, None);
}

#[test]
fn tabbing_eligibility_rejects_panels_borderless_disallowed_and_self() {
    let auto = TabbingEligibility { is_panel: false, is_titled: true, mode: Some(MacTabbingMode::Automatic) };
    let pref = TabbingEligibility { is_panel: false, is_titled: true, mode: Some(MacTabbingMode::Preferred) };
    let unknown = TabbingEligibility { is_panel: false, is_titled: true, mode: None };
    let disallowed = TabbingEligibility { is_panel: false, is_titled: true, mode: Some(MacTabbingMode::Disallowed) };
    let borderless = TabbingEligibility { is_panel: false, is_titled: false, mode: Some(MacTabbingMode::Preferred) };
    let panel = TabbingEligibility { is_panel: true, is_titled: true, mode: Some(MacTabbingMode::Preferred) };

    assert!(auto.allows_action());
    assert!(pref.allows_action());
    assert!(unknown.allows_action());
    assert!(!disallowed.allows_action());
    assert!(!borderless.allows_action());
    assert!(!panel.allows_action());

    assert!(can_add_tabbed_window(false, auto, pref));
    assert!(can_add_tabbed_window(false, pref, unknown));
    assert!(!can_add_tabbed_window(true, pref, pref));
    assert!(!can_add_tabbed_window(false, disallowed, pref));
    assert!(!can_add_tabbed_window(false, pref, disallowed));
    assert!(!can_add_tabbed_window(false, borderless, pref));
    assert!(!can_add_tabbed_window(false, pref, borderless));
    assert!(!can_add_tabbed_window(false, panel, pref));
    assert!(!can_add_tabbed_window(false, pref, panel));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn x11_defers_initial_show_only_off_wayland_with_transient_or_skip_taskbar() {
    use crate::window::host::create::x11_defers_initial_show;

    assert!(!x11_defers_initial_show(false, false, false));
    assert!(x11_defers_initial_show(false, true, false));
    assert!(x11_defers_initial_show(false, false, true));
    assert!(x11_defers_initial_show(false, true, true));
    assert!(!x11_defers_initial_show(true, false, false));
    assert!(!x11_defers_initial_show(true, true, false));
    assert!(!x11_defers_initial_show(true, false, true));
    assert!(!x11_defers_initial_show(true, true, true));
}

#[test]
fn window_placement_remains_copy_and_exhaustive_literal_safe() {
    fn assert_copy<T: Copy>(v: T) -> T { v }
    let p = crate::WindowPlacement {
        position: (10, 20),
        content_position: (10, 48),
        content_size: (800, 600),
        scale: 2.0,
        maximized: false,
        minimized: false,
        full_screen: false,
        restore: None,
        display: None,
        work_area: None,
    };
    assert_eq!(assert_copy(p), p);
}

#[test]
fn window_spec_from_app_unpacked_options_respect_later_overrides_and_direct_literals() {
    let make_spec = || crate::AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| crate::el());
    let app = crate::App::new(make_spec())
        .window_options(WindowOptions::launcher_panel().resize_edges(crate::ResizeEdges::Never));
    assert!(app.window_options.extra.is_none());
    assert!(app.macos_window.launcher);
    assert_eq!(app.resize_edges, crate::ResizeEdges::Never);

    // WindowSpec::from_app clones the unpacked portable options, so later overrides on WindowSpec
    // are never clobbered by a stale cloned platform block.
    let mut from_app = crate::WindowSpec::from_app("panel", app)
        .macos_window(MacWindowOptions::default().shadow(false))
        .resize_edges(crate::ResizeEdges::Always);
    assert!(from_app.options.extra.is_none());
    from_app.options.apply_pending_extra(
        &mut from_app.app.macos_window,
        &mut from_app.app.windows_window,
        &mut from_app.app.linux_window,
        &mut from_app.app.resize_edges,
        &mut from_app.app.transient,
    );
    assert!(!from_app.app.macos_window.launcher);
    assert_eq!(from_app.app.macos_window.shadow, Some(false));
    assert_eq!(from_app.app.resize_edges, crate::ResizeEdges::Always);

    // Direct WindowSpec { options, .. } assignment carrying extra still applies on host init.
    let mut literal = crate::WindowSpec {
        key: "literal".into(),
        app: crate::App::new(make_spec()),
        options: WindowOptions::launcher_panel().windows(|w| w.tool_window(true)),
        on_created: None,
    };
    literal.options.apply_pending_extra(
        &mut literal.app.macos_window,
        &mut literal.app.windows_window,
        &mut literal.app.linux_window,
        &mut literal.app.resize_edges,
        &mut literal.app.transient,
    );
    assert!(literal.options.extra.is_none());
    assert!(literal.app.macos_window.launcher);
    assert!(literal.app.windows_window.tool_window);

    // Chaining .macos_window(...) (or .windows_window/.resize_edges/.transient_for/.modal/.map_app)
    // after a WindowSpec literal flushes pending extra first so the later builder wins.
    let mut overridden = crate::WindowSpec {
        key: "override".into(),
        app: crate::App::new(make_spec()),
        options: WindowOptions::launcher_panel()
            .windows(|w| w.tool_window(true))
            .resize_edges(crate::ResizeEdges::Never),
        on_created: None,
    }
    .macos_window(MacWindowOptions::default().shadow(false));
    assert!(overridden.options.extra.is_none());
    overridden.options.apply_pending_extra(
        &mut overridden.app.macos_window,
        &mut overridden.app.windows_window,
        &mut overridden.app.linux_window,
        &mut overridden.app.resize_edges,
        &mut overridden.app.transient,
    );
    assert!(!overridden.app.macos_window.launcher);
    assert_eq!(overridden.app.macos_window.shadow, Some(false));
    assert!(overridden.app.windows_window.tool_window);
    assert_eq!(overridden.app.resize_edges, crate::ResizeEdges::Never);

    // apply_pending_extra with only modal(true) leaves app's prior macos_window / windows_window intact.
    let mut modal_only = crate::WindowSpec {
        key: "modal".into(),
        app: crate::App::new(make_spec())
            .macos_window(MacWindowOptions::default().shadow(false))
            .windows_window(WindowsWindowOptions::default().no_activate(true)),
        options: WindowOptions::default().modal(true),
        on_created: None,
    };
    modal_only.options.apply_pending_extra(
        &mut modal_only.app.macos_window,
        &mut modal_only.app.windows_window,
        &mut modal_only.app.linux_window,
        &mut modal_only.app.resize_edges,
        &mut modal_only.app.transient,
    );
    assert_eq!(modal_only.app.macos_window.shadow, Some(false));
    assert!(modal_only.app.windows_window.no_activate);
    assert!(modal_only.app.transient.is_modal());
}

#[test]
fn linux_window_options_defaults_builders_and_forwarding() {
    fn assert_copy<T: Copy>(v: T) -> T { v }

    let defaults = LinuxWindowOptions::default();
    assert!(!defaults.skip_taskbar);
    assert_eq!(assert_copy(defaults), defaults);

    const _: () = assert!(LinuxWindowOptions { skip_taskbar: false }.skip_taskbar(true).skip_taskbar);

    let enabled = LinuxWindowOptions::default().skip_taskbar(true);
    assert!(enabled.skip_taskbar);
    let cleared = enabled.skip_taskbar(false);
    assert!(!cleared.skip_taskbar);

    let via_opts = WindowOptions::default().linux(|l| l.skip_taskbar(true));
    assert!(via_opts.linux_options().skip_taskbar);
    let amended = via_opts.clone().linux(|l| l.skip_taskbar(false));
    assert!(!amended.linux_options().skip_taskbar);
    assert_eq!(WindowOptions::default().linux_options(), LinuxWindowOptions::default());

    let make_spec = || crate::AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| crate::el());
    let app = crate::App::new(make_spec()).linux_window(enabled);
    assert_eq!(app.linux_window, enabled);

    let from_app = crate::WindowSpec::from_app("panel", app);
    assert_eq!(from_app.app.linux_window, enabled);

    let via_window_opts = crate::App::new(make_spec()).window_options(via_opts.clone());
    assert!(via_window_opts.window_options.extra.is_none());
    assert_eq!(via_window_opts.linux_window, enabled);

    let reset_app = via_window_opts.window_options(WindowOptions::default());
    assert_eq!(reset_app.linux_window, LinuxWindowOptions::default());

    let via_spec = crate::WindowSpec::new("panel", make_spec()).linux_window(enabled);
    assert_eq!(via_spec.app.linux_window, enabled);
    let reset_spec = via_spec.options(WindowOptions::default());
    assert_eq!(reset_spec.app.linux_window, LinuxWindowOptions::default());
    let spec_via_opts = crate::WindowSpec::new("panel", make_spec()).options(via_opts.clone());
    assert_eq!(spec_via_opts.app.linux_window, enabled);

    let mut literal = crate::WindowSpec {
        key: "literal-linux".into(),
        app: crate::App::new(make_spec()),
        options: via_opts.clone(),
        on_created: None,
    }
    .linux_window(cleared);
    assert!(literal.options.extra.is_none());
    literal.options.apply_pending_extra(
        &mut literal.app.macos_window,
        &mut literal.app.windows_window,
        &mut literal.app.linux_window,
        &mut literal.app.resize_edges,
        &mut literal.app.transient,
    );
    assert_eq!(literal.app.linux_window, cleared);

    let shared = crate::SharedWindowSpec::new("panel", "Panel", (320.0, 200.0), |_: &(), _| crate::el())
        .linux_window(enabled);
    assert_eq!(shared.linux_window, enabled);
    let shared_via_opts = crate::SharedWindowSpec::new("panel", "Panel", (320.0, 200.0), |_: &(), _| crate::el())
        .options(via_opts);
    assert_eq!(shared_via_opts.linux_window, enabled);
    let shared_reset = shared_via_opts.options(WindowOptions::default());
    assert_eq!(shared_reset.linux_window, LinuxWindowOptions::default());

    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<WindowOptions>() <= 64);
}

#[test]
fn macos_panel_key_policy_defaults_to_on_demand_and_allows_none() {
    let default_panel = MacWindowOptions::default().nonactivating_panel(true);
    assert_eq!(default_panel.panel_key_policy(), crate::KeyPolicy::OnDemand);
    assert_eq!(
        WindowOptions::launcher_panel().macos_options().panel_key_policy(),
        crate::KeyPolicy::OnDemand,
    );

    let pointer_only = MacWindowOptions::default()
        .nonactivating_panel(true)
        .key_policy(crate::KeyPolicy::None);
    assert_eq!(pointer_only.panel_key_policy(), crate::KeyPolicy::None);
    assert!(!pointer_only.panel_key_policy().takes_keys());

    let overlaid = pointer_only
        .with_portable_exclude(Some(true))
        .with_runtime_document(None, Some(&false));
    assert_eq!(overlaid.panel_key_policy(), crate::KeyPolicy::None);

    let shared = crate::SharedWindowSpec::new("shelf", "Shelf", (240.0, 160.0), |_: &(), _| crate::el())
        .macos_window(pointer_only);
    assert_eq!(shared.macos_window.panel_key_policy(), crate::KeyPolicy::None);

    let via_opts = WindowOptions::default()
        .macos(|m| m.nonactivating_panel(true).key_policy(crate::KeyPolicy::None));
    let shared_via_opts = crate::SharedWindowSpec::new("shelf", "Shelf", (240.0, 160.0), |_: &(), _| crate::el())
        .options(via_opts);
    assert_eq!(shared_via_opts.macos_window.panel_key_policy(), crate::KeyPolicy::None);

    let shared_reset = shared_via_opts.options(WindowOptions::default());
    assert_eq!(shared_reset.macos_window.panel_key_policy(), crate::KeyPolicy::OnDemand);
}
