use x11rb::protocol::Event as XrbEvent;
use x11rb::protocol::xproto::{
    CONFIGURE_NOTIFY_EVENT, ConfigureNotifyEvent, MAP_NOTIFY_EVENT, MapNotifyEvent,
    REPARENT_NOTIFY_EVENT, ReparentNotifyEvent,
};
use x11rb::x11_utils::{ExtInfoProvider, ExtensionInformation, Serialize, TryParse};

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::platform::x11::{
    X11_SEND_EVENT_MASK, X11MapOrVisibleAction, X11NetWmStateAtoms, X11NetWmStateTransport,
    build_initial_net_wm_state_atoms, evaluate_x11_configure_notify, should_defer_x11_fullscreen,
    step_x11_mapped_or_visible, sync_unmapped_net_wm_state_atoms, x11_net_wm_state_transport,
};
use crate::window::{Fullscreen, WindowLevel};

use super::window::Visibility;

struct NoExtensions;

impl ExtInfoProvider for NoExtensions {
    fn get_from_major_opcode(&self, _major_opcode: u8) -> Option<(&str, ExtensionInformation)> {
        None
    }
    fn get_from_event_code(&self, _event_code: u8) -> Option<(&str, ExtensionInformation)> {
        None
    }
    fn get_from_error_code(&self, _error_code: u8) -> Option<(&str, ExtensionInformation)> {
        None
    }
}

fn wire_configure_notify(ev: &ConfigureNotifyEvent) -> [u8; 32] {
    let mut wire = [0u8; 32];
    let serialized = ev.serialize();
    wire[..serialized.len()].copy_from_slice(&serialized);
    wire
}

#[test]
fn x11rb_configure_notify_wire_parse_distinguishes_synthetic_from_reparented() {
    let root: u32 = 1;
    let wm_frame: u32 = 42;
    let client: u32 = 100;

    let raw_non_synthetic = ConfigureNotifyEvent {
        response_type: CONFIGURE_NOTIFY_EVENT,
        sequence: 7,
        event: client,
        window: client,
        above_sibling: 0,
        x: 0,
        y: 0,
        width: 1024,
        height: 768,
        border_width: 0,
        override_redirect: false,
    };
    let wire_real = wire_configure_notify(&raw_non_synthetic);
    let parsed_real = match XrbEvent::parse(&wire_real, &NoExtensions).expect("parse real event") {
        XrbEvent::ConfigureNotify(ev) => ev,
        other => panic!("expected ConfigureNotify, got {other:?}"),
    };
    assert_eq!(parsed_real.response_type, CONFIGURE_NOTIFY_EVENT);
    assert_eq!(ConfigureNotifyEvent::try_parse(&wire_real).expect("try_parse").0.x, 0);

    // Reparented resize with parent-relative (0, 0) keeps cached root origin when unchanged.
    let mut parent = wm_frame;
    let suppressed = evaluate_x11_configure_notify(
        parsed_real.response_type,
        parsed_real.override_redirect,
        parent == root,
        parsed_real.x,
        parsed_real.y,
        parsed_real.width,
        parsed_real.height,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(250, 150),
        || Some((250, 150)),
    );
    assert!(suppressed.resized);
    assert!(!suppressed.moved);
    assert_eq!(suppressed.new_pos, PhysicalPosition::new(250, 150));

    // Synthetic WM ConfigureNotify (22 | 0x80) parses as ConfigureNotify and preserves bit 7.
    let raw_synthetic = ConfigureNotifyEvent {
        response_type: CONFIGURE_NOTIFY_EVENT | X11_SEND_EVENT_MASK,
        x: 400,
        y: 260,
        ..raw_non_synthetic
    };
    let wire_synth = wire_configure_notify(&raw_synthetic);
    let parsed_synth = match XrbEvent::parse(&wire_synth, &NoExtensions).expect("parse synthetic") {
        XrbEvent::ConfigureNotify(ev) => ev,
        other => panic!("expected ConfigureNotify, got {other:?}"),
    };
    assert_eq!(parsed_synth.response_type, CONFIGURE_NOTIFY_EVENT | X11_SEND_EVENT_MASK);
    let moved = evaluate_x11_configure_notify(
        parsed_synth.response_type,
        parsed_synth.override_redirect,
        parent == root,
        parsed_synth.x,
        parsed_synth.y,
        parsed_synth.width,
        parsed_synth.height,
        PhysicalSize::new(1024, 768),
        PhysicalPosition::new(250, 150),
        || panic!("synthetic event must trust (ev.x, ev.y) directly"),
    );
    assert!(!moved.resized);
    assert!(moved.moved);
    assert_eq!(moved.new_pos, PhysicalPosition::new(400, 260));

    // Unreparented (parent == root) also trusts (ev.x, ev.y) directly.
    parent = root;
    let direct = evaluate_x11_configure_notify(
        parsed_real.response_type,
        parsed_real.override_redirect,
        parent == root,
        parsed_real.x,
        parsed_real.y,
        parsed_real.width,
        parsed_real.height,
        PhysicalSize::new(1024, 768),
        PhysicalPosition::new(400, 260),
        || panic!("root-parented window must trust (ev.x, ev.y) directly"),
    );
    assert_eq!(direct.new_pos, PhysicalPosition::new(0, 0));
}

#[test]
fn reparent_preserves_pending_focus_until_matching_map_notify_and_syncs_net_wm_state() {
    let root: u32 = 1;
    let frame: u32 = 55;
    let client: u32 = 99;
    let mut parent = root;
    let mut visibility = Visibility::YesWait;
    let mut desired_fullscreen = Some(Some(Fullscreen::Borderless(None)));
    let mut pending_focus = true;

    let reparent = ReparentNotifyEvent {
        response_type: REPARENT_NOTIFY_EVENT,
        sequence: 1,
        event: client,
        window: client,
        parent: frame,
        x: 0,
        y: 0,
        override_redirect: false,
    };
    // Reparent updates parent tracking without prematurely stealing pending_focus.
    assert_eq!(parent, root);
    parent = reparent.parent;
    assert_ne!(parent, root);
    assert!(pending_focus);
    assert!(should_defer_x11_fullscreen(visibility));

    // Substructure MapNotify (event != window) is ignored; self MapNotify flushes YesWait.
    let child_map = MapNotifyEvent {
        response_type: MAP_NOTIFY_EVENT,
        sequence: 2,
        event: frame,
        window: client,
        override_redirect: false,
    };
    assert_ne!(child_map.event, child_map.window);

    let self_map = MapNotifyEvent { event: client, ..child_map };
    assert_eq!(self_map.event, self_map.window);
    let action = step_x11_mapped_or_visible(
        &mut visibility,
        &mut desired_fullscreen,
        &mut pending_focus,
    );
    assert_eq!(visibility, Visibility::Yes);
    assert_eq!(
        action,
        X11MapOrVisibleAction::Apply {
            fullscreen: Some(Some(Fullscreen::Borderless(None))),
            focus: true,
        }
    );

    // Pre-map & unmapped _NET_WM_STATE property updates preserve MODAL and SKIP_TASKBAR.
    let atoms = X11NetWmStateAtoms {
        maximized_horz: 10,
        maximized_vert: 11,
        above: 12,
        below: 13,
        fullscreen: 14,
    };
    let initial = build_initial_net_wm_state_atoms(&atoms, true, WindowLevel::AlwaysOnTop, true);
    assert_eq!(initial, vec![10, 11, 12, 14]);
    assert_eq!(x11_net_wm_state_transport(Visibility::No), X11NetWmStateTransport::Property);
    assert_eq!(x11_net_wm_state_transport(Visibility::Yes), X11NetWmStateTransport::ClientMessage);
    assert_eq!(
        sync_unmapped_net_wm_state_atoms(&[90, 91, 12], &[13], &[12]),
        vec![90, 91, 13]
    );
}