use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::window::{Fullscreen, WindowLevel};

use super::{
    X11_SEND_EVENT_MASK, X11CapturedSerial, X11ConfigureOutcome, X11MapOrVisibleAction,
    X11NetWmStateAtoms, X11NetWmStateTransport, X11PressKind, X11Visibility,
    build_initial_net_wm_state_atoms, evaluate_x11_configure_notify, pack_x11_press_serial,
    should_defer_x11_fullscreen, step_x11_mapped_or_visible, sync_unmapped_net_wm_state_atoms,
    unpack_x11_press_serial, x11_net_wm_state_transport,
};

const CONFIGURE_NOTIFY_CODE: u8 = 22;
const ATOM_MAX_HORZ: u32 = 101;
const ATOM_MAX_VERT: u32 = 102;
const ATOM_ABOVE: u32 = 103;
const ATOM_BELOW: u32 = 104;
const ATOM_FULLSCREEN: u32 = 105;
const ATOM_MODAL: u32 = 201;
const ATOM_SKIP_TASKBAR: u32 = 202;

fn sample_atoms() -> X11NetWmStateAtoms {
    X11NetWmStateAtoms {
        maximized_horz: ATOM_MAX_HORZ,
        maximized_vert: ATOM_MAX_VERT,
        above: ATOM_ABOVE,
        below: ATOM_BELOW,
        fullscreen: ATOM_FULLSCREEN,
    }
}

#[test]
fn configure_notify_suppresses_bogus_zero_origin_on_reparented_resize() {
    let mut translate_calls = 0usize;
    let outcome = evaluate_x11_configure_notify(
        CONFIGURE_NOTIFY_CODE,
        false,
        false,
        0,
        0,
        960,
        640,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(320, 180),
        || {
            translate_calls += 1;
            Some((320, 180))
        },
    );
    assert_eq!(translate_calls, 1);
    assert_eq!(
        outcome,
        X11ConfigureOutcome {
            new_size: PhysicalSize::new(960, 640),
            new_pos: PhysicalPosition::new(320, 180),
            resized: true,
            moved: false,
        }
    );
}

#[test]
fn configure_notify_emits_real_top_left_resize_move_on_reparented_window() {
    let outcome = evaluate_x11_configure_notify(
        CONFIGURE_NOTIFY_CODE,
        false,
        false,
        0,
        0,
        820,
        615,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(320, 180),
        || Some((300, 165)),
    );
    assert_eq!(
        outcome,
        X11ConfigureOutcome {
            new_size: PhysicalSize::new(820, 615),
            new_pos: PhysicalPosition::new(300, 165),
            resized: true,
            moved: true,
        }
    );
}

#[test]
fn configure_notify_preserves_current_pos_when_translate_fails() {
    let outcome = evaluate_x11_configure_notify(
        CONFIGURE_NOTIFY_CODE,
        false,
        false,
        0,
        0,
        900,
        700,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(240, 140),
        || None,
    );
    assert_eq!(outcome.new_size, PhysicalSize::new(900, 700));
    assert_eq!(outcome.new_pos, PhysicalPosition::new(240, 140));
    assert!(outcome.resized);
    assert!(!outcome.moved);
}

#[test]
fn configure_notify_trusts_synthetic_event_without_translate() {
    let outcome = evaluate_x11_configure_notify(
        CONFIGURE_NOTIFY_CODE | X11_SEND_EVENT_MASK,
        false,
        false,
        410,
        220,
        800,
        600,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(320, 180),
        || panic!("synthetic ConfigureNotify must not query translate_coordinates"),
    );
    assert_eq!(outcome.new_pos, PhysicalPosition::new(410, 220));
    assert!(!outcome.resized);
    assert!(outcome.moved);
}

#[test]
fn configure_notify_trusts_root_parent_and_override_redirect_without_translate() {
    let unreparented = evaluate_x11_configure_notify(
        CONFIGURE_NOTIFY_CODE,
        false,
        true,
        120,
        90,
        0,
        0,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(0, 0),
        || panic!("root-parented ConfigureNotify must not query translate_coordinates"),
    );
    assert_eq!(unreparented.new_size, PhysicalSize::new(1, 1));
    assert_eq!(unreparented.new_pos, PhysicalPosition::new(120, 90));
    assert!(unreparented.resized);
    assert!(unreparented.moved);

    let popup = evaluate_x11_configure_notify(
        CONFIGURE_NOTIFY_CODE,
        true,
        false,
        55,
        75,
        200,
        150,
        PhysicalSize::new(200, 150),
        PhysicalPosition::new(10, 20),
        || panic!("override_redirect ConfigureNotify must not query translate_coordinates"),
    );
    assert_eq!(popup.new_pos, PhysicalPosition::new(55, 75));
    assert!(!popup.resized);
    assert!(popup.moved);
}

#[test]
fn map_notify_flushes_yes_wait_fullscreen_and_focus_then_visibility_is_idempotent() {
    let mut vis = X11Visibility::YesWait;
    let mut desired_fs = Some(Some(Fullscreen::Borderless(None)));
    let mut pending_focus = true;

    let first = step_x11_mapped_or_visible(&mut vis, &mut desired_fs, &mut pending_focus);
    assert_eq!(vis, X11Visibility::Yes);
    assert_eq!(desired_fs, None);
    assert!(!pending_focus);
    assert_eq!(
        first,
        X11MapOrVisibleAction::Apply {
            fullscreen: Some(Some(Fullscreen::Borderless(None))),
            focus: true,
        }
    );

    let second = step_x11_mapped_or_visible(&mut vis, &mut desired_fs, &mut pending_focus);
    assert_eq!(vis, X11Visibility::Yes);
    assert_eq!(
        second,
        X11MapOrVisibleAction::Apply {
            fullscreen: None,
            focus: false,
        }
    );

    // Later focus requests queued after map still drain on VisibilityNotify/MapNotify.
    pending_focus = true;
    let third = step_x11_mapped_or_visible(&mut vis, &mut desired_fs, &mut pending_focus);
    assert!(!pending_focus);
    assert_eq!(
        third,
        X11MapOrVisibleAction::Apply {
            fullscreen: None,
            focus: true,
        }
    );
}

#[test]
fn hidden_visibility_unmaps_and_defers_fullscreen_for_both_no_and_yes_wait() {
    let mut vis = X11Visibility::No;
    let mut desired_fs = Some(Some(Fullscreen::Borderless(None)));
    let mut pending_focus = true;

    let action = step_x11_mapped_or_visible(&mut vis, &mut desired_fs, &mut pending_focus);
    assert_eq!(action, X11MapOrVisibleAction::Unmap);
    assert_eq!(vis, X11Visibility::No);
    assert_eq!(desired_fs, Some(Some(Fullscreen::Borderless(None))));
    assert!(pending_focus);

    assert!(should_defer_x11_fullscreen(X11Visibility::No));
    assert!(should_defer_x11_fullscreen(X11Visibility::YesWait));
    assert!(!should_defer_x11_fullscreen(X11Visibility::Yes));
}

#[test]
fn initial_net_wm_state_atoms_build_deduplicated_pre_map_list() {
    let atoms = sample_atoms();
    assert!(build_initial_net_wm_state_atoms(&atoms, false, WindowLevel::Normal, false).is_empty());

    assert_eq!(
        build_initial_net_wm_state_atoms(&atoms, true, WindowLevel::AlwaysOnTop, true),
        vec![ATOM_MAX_HORZ, ATOM_MAX_VERT, ATOM_ABOVE, ATOM_FULLSCREEN]
    );

    assert_eq!(
        build_initial_net_wm_state_atoms(&atoms, false, WindowLevel::AlwaysOnBottom, false),
        vec![ATOM_BELOW]
    );

    // Degenerate duplicate or zero atoms are deduplicated and skipped.
    let dup_atoms = X11NetWmStateAtoms {
        maximized_horz: ATOM_MAX_HORZ,
        maximized_vert: ATOM_MAX_HORZ,
        above: 0,
        below: ATOM_BELOW,
        fullscreen: ATOM_MAX_HORZ,
    };
    assert_eq!(
        build_initial_net_wm_state_atoms(&dup_atoms, true, WindowLevel::AlwaysOnTop, true),
        vec![ATOM_MAX_HORZ]
    );
}

#[test]
fn unmapped_net_wm_state_sync_preserves_modal_and_skip_taskbar_and_selects_transport() {
    let existing = [ATOM_MODAL, ATOM_SKIP_TASKBAR, ATOM_MODAL, 0];

    let after_max =
        sync_unmapped_net_wm_state_atoms(&existing, &[ATOM_MAX_HORZ, ATOM_MAX_VERT], &[]);
    assert_eq!(after_max, vec![ATOM_MODAL, ATOM_SKIP_TASKBAR, ATOM_MAX_HORZ, ATOM_MAX_VERT]);

    let after_above = sync_unmapped_net_wm_state_atoms(&after_max, &[ATOM_ABOVE], &[ATOM_BELOW]);
    assert_eq!(
        after_above,
        vec![ATOM_MODAL, ATOM_SKIP_TASKBAR, ATOM_MAX_HORZ, ATOM_MAX_VERT, ATOM_ABOVE]
    );

    let after_unmax =
        sync_unmapped_net_wm_state_atoms(&after_above, &[], &[ATOM_MAX_HORZ, ATOM_MAX_VERT]);
    assert_eq!(after_unmax, vec![ATOM_MODAL, ATOM_SKIP_TASKBAR, ATOM_ABOVE]);

    let after_bottom =
        sync_unmapped_net_wm_state_atoms(&after_unmax, &[ATOM_BELOW], &[ATOM_ABOVE]);
    assert_eq!(after_bottom, vec![ATOM_MODAL, ATOM_SKIP_TASKBAR, ATOM_BELOW]);

    let after_normal =
        sync_unmapped_net_wm_state_atoms(&after_bottom, &[], &[ATOM_ABOVE, ATOM_BELOW]);
    assert_eq!(after_normal, vec![ATOM_MODAL, ATOM_SKIP_TASKBAR]);

    assert_eq!(x11_net_wm_state_transport(X11Visibility::No), X11NetWmStateTransport::Property);
    assert_eq!(
        x11_net_wm_state_transport(X11Visibility::YesWait),
        X11NetWmStateTransport::ClientMessage
    );
    assert_eq!(
        x11_net_wm_state_transport(X11Visibility::Yes),
        X11NetWmStateTransport::ClientMessage
    );
}

#[test]
fn x11_press_serial_packing_round_trips_all_kinds_and_rejects_zero_or_invalid_tags() {
    assert_eq!(unpack_x11_press_serial(0), None);
    assert_eq!(pack_x11_press_serial(0, X11PressKind::Pointer), 0);
    assert_eq!(unpack_x11_press_serial(1), None);
    assert_eq!(unpack_x11_press_serial((7u64 << 8) | 0), None);
    assert_eq!(unpack_x11_press_serial((7u64 << 8) | 4), None);

    for (serial, kind) in [
        (1, X11PressKind::Pointer),
        (42, X11PressKind::Touch),
        (u32::MAX, X11PressKind::Keyboard),
    ] {
        let packed = pack_x11_press_serial(serial, kind);
        assert_ne!(packed, 0);
        assert_eq!(
            unpack_x11_press_serial(packed),
            Some(X11CapturedSerial { serial, kind }),
        );
    }
}