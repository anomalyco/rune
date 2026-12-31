use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use rune_x11::{
    Event as XrbEvent, ExtensionSet,
    xproto::{
        AtomEnum, CONFIGURE_NOTIFY_EVENT, ConfigureNotifyEvent, GetPropertyReply, MAP_NOTIFY_EVENT,
        MapNotifyEvent, REPARENT_NOTIFY_EVENT, ReparentNotifyEvent, UNMAP_NOTIFY_EVENT,
        UnmapNotifyEvent, VISIBILITY_NOTIFY_EVENT, VisibilityNotifyEvent,
    },
};

use crate::cursor::Cursor;
use crate::dpi::{LogicalSize, PhysicalPosition, PhysicalSize, Size};
use crate::platform::x11::{
    X11_SEND_EVENT_MASK, X11MapOrVisibleAction, X11NetWmStateAtoms, X11NetWmStateTransport,
    build_initial_net_wm_state_atoms, should_defer_x11_fullscreen,
    sync_unmapped_net_wm_state_atoms, x11_net_wm_state_transport,
};
use crate::window::{CursorGrabMode, Fullscreen, WindowButtons, WindowLevel};

use super::connection::{bounded_property_long_length, take_bounded_property_bytes};
use super::cursor::plan_put_image_row_band;
use super::dnd::MAX_DND_URI_LIST_BYTES;
use super::event_loop::{restore_scratch, should_drain_ime};
use super::input::{
    root_xinput_event_mask, root_xinput_raw_event_mask, should_select_raw_device_events,
};
use super::events::{
    MAP_CLEAR_OCCLUSION_MASK, VISIBILITY_FULLY_OBSCURED, apply_configure_notify_state,
    apply_map_notify_state, apply_reparent_notify_state, apply_unmap_notify_state,
    visibility_notify_obscured,
};
use super::window::inner::{
    HIDDEN_EWMH, HIDDEN_ICONIC, HIDDEN_MASK, HIDDEN_UNMAPPED, OCCLUDED_OBSCURED, clamp_hint_size,
    parse_net_wm_state_reply, update_hidden_flag,
};
use super::window::{
    Visibility, X11WindowInner, X11WindowState, clamp_x11_coord_i16, clamp_x11_dim_u16,
    ime_spot_coords, outer_pos_from_extents, pack_net_wm_moveresize, window_center_point,
};

fn wire_configure_notify(ev: &ConfigureNotifyEvent) -> [u8; 32] {
    ev.serialize()
}

fn make_window_state(
    parent: u32,
    size: PhysicalSize<u32>,
    pos: PhysicalPosition<i32>,
    visibility: Visibility,
    pending_focus: bool,
    desired_fullscreen: Option<Option<Fullscreen>>,
) -> Mutex<X11WindowState> {
    Mutex::new(X11WindowState {
        parent,
        inner_size: size,
        inner_position: pos,
        initial_position: None,
        scale_factor: 1.0,
        title: String::new(),
        resizable: true,
        decorated: true,
        enabled_buttons: WindowButtons::all(),
        min_inner_size: None,
        max_inner_size: None,
        resize_increments: None,
        base_size: None,
        aspect_ratio: None,
        visibility,
        has_focus: false,
        pending_focus,
        desired_fullscreen,
        theme: None,
        cursor: Cursor::default(),
        cursor_visible: true,
        transient_cursor: None,
        cursor_grab: CursorGrabMode::None,
        locked_cursor_pos: None,
    })
}

#[test]
fn x11rb_configure_notify_dispatch_handles_reparented_synthetic_and_root_parent() {
    let root: u32 = 1;
    let wm_frame: u32 = 42;
    let client: u32 = 100;
    let state = make_window_state(
        root,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(250, 150),
        Visibility::Yes,
        false,
        None,
    );

    // Reparent the window into the WM frame via the production ReparentNotify helper.
    let reparent = ReparentNotifyEvent {
        response_type: REPARENT_NOTIFY_EVENT,
        sequence: 1,
        event: client,
        window: client,
        parent: wm_frame,
        x: 0,
        y: 0,
        override_redirect: false,
    };
    assert!(!apply_reparent_notify_state(&state, &reparent));
    assert_eq!(state.lock().unwrap().parent, wm_frame);

    // Non-synthetic server ConfigureNotify with parent-relative (0, 0): parsed from 32-byte wire
    // format, translated OUTSIDE `state` mutex, and bogus (0, 0) move is suppressed.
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
    let parsed_real = match XrbEvent::parse(&wire_real, &ExtensionSet::default()).expect("parse real event") {
        XrbEvent::ConfigureNotify(ev) => ev,
        other => panic!("expected ConfigureNotify, got {other:?}"),
    };
    assert_eq!(parsed_real.response_type, CONFIGURE_NOTIFY_EVENT);
    assert_eq!(ConfigureNotifyEvent::try_parse(&wire_real).expect("try_parse").0.x, 0);

    let suppressed = apply_configure_notify_state(&state, root, &parsed_real, || {
        assert!(
            state.try_lock().is_ok(),
            "translate_coordinates must execute outside win.state mutex"
        );
        Some((250, 150))
    });
    assert!(suppressed.resized);
    assert!(!suppressed.moved);
    assert_eq!(suppressed.new_pos, PhysicalPosition::new(250, 150));
    assert_eq!(state.lock().unwrap().inner_size, PhysicalSize::new(1024, 768));
    assert_eq!(state.lock().unwrap().inner_position, PhysicalPosition::new(250, 150));

    // Real top-left resize move on reparented window emits Moved with translated root origin.
    let top_left = apply_configure_notify_state(&state, root, &parsed_real, || Some((210, 130)));
    assert!(!top_left.resized);
    assert!(top_left.moved);
    assert_eq!(top_left.new_pos, PhysicalPosition::new(210, 130));
    assert_eq!(state.lock().unwrap().inner_position, PhysicalPosition::new(210, 130));

    // Synthetic WM ConfigureNotify (22 | 0x80) parses as ConfigureNotify and trusts (ev.x, ev.y).
    let raw_synthetic = ConfigureNotifyEvent {
        response_type: CONFIGURE_NOTIFY_EVENT | X11_SEND_EVENT_MASK,
        x: 400,
        y: 260,
        ..raw_non_synthetic
    };
    let wire_synth = wire_configure_notify(&raw_synthetic);
    let parsed_synth = match XrbEvent::parse(&wire_synth, &ExtensionSet::default()).expect("parse synthetic") {
        XrbEvent::ConfigureNotify(ev) => ev,
        other => panic!("expected ConfigureNotify, got {other:?}"),
    };
    assert_eq!(parsed_synth.response_type, CONFIGURE_NOTIFY_EVENT | X11_SEND_EVENT_MASK);
    let moved = apply_configure_notify_state(&state, root, &parsed_synth, || {
        panic!("synthetic event must trust (ev.x, ev.y) directly")
    });
    assert!(!moved.resized);
    assert!(moved.moved);
    assert_eq!(moved.new_pos, PhysicalPosition::new(400, 260));

    // Reparenting back to root makes non-synthetic ConfigureNotify trust (ev.x, ev.y) directly.
    let unreparent = ReparentNotifyEvent { parent: root, ..reparent };
    apply_reparent_notify_state(&state, &unreparent);
    let direct = apply_configure_notify_state(&state, root, &parsed_real, || {
        panic!("root-parented window must trust (ev.x, ev.y) directly")
    });
    assert_eq!(direct.new_pos, PhysicalPosition::new(0, 0));
}

#[test]
fn reparent_map_and_visibility_dispatch_preserve_focus_and_flush_once() {
    let root: u32 = 1;
    let frame: u32 = 55;
    let client: u32 = 99;
    let state = make_window_state(
        root,
        PhysicalSize::new(800, 600),
        PhysicalPosition::new(0, 0),
        Visibility::YesWait,
        true,
        Some(Some(Fullscreen::Borderless(None))),
    );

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
    assert!(!apply_reparent_notify_state(&state, &reparent));
    {
        let st = state.lock().unwrap();
        assert_eq!(st.parent, frame);
        assert!(st.pending_focus, "ReparentNotify must not steal pending_focus");
        assert!(should_defer_x11_fullscreen(st.visibility));
    }

    // Substructure MapNotify (event != window) is ignored by production dispatch.
    let child_map = MapNotifyEvent {
        response_type: MAP_NOTIFY_EVENT,
        sequence: 2,
        event: frame,
        window: client,
        override_redirect: false,
    };
    assert_eq!(apply_map_notify_state(&state, &child_map), None);
    assert_eq!(state.lock().unwrap().visibility, Visibility::YesWait);
    assert!(state.lock().unwrap().pending_focus);

    // Matching MapNotify (event == window) transitions YesWait -> Yes and drains both.
    let self_map = MapNotifyEvent { event: client, ..child_map };
    let mapped = apply_map_notify_state(&state, &self_map);
    assert_eq!(
        mapped,
        Some(X11MapOrVisibleAction::Apply {
            fullscreen: Some(Some(Fullscreen::Borderless(None))),
            focus: true,
        })
    );
    assert_eq!(state.lock().unwrap().visibility, Visibility::Yes);
    assert!(!state.lock().unwrap().pending_focus);

    // Subsequent VisibilityNotify is idempotent once visibility is Yes.
    let second = X11WindowInner::apply_mapped_or_visible_state(&state);
    assert_eq!(second, X11MapOrVisibleAction::Apply { fullscreen: None, focus: false });
}

#[test]
fn net_wm_state_reply_parser_and_unmapped_sync_guard_unrelated_atoms() {
    let missing = GetPropertyReply {
        format: 0,
        sequence: 1,
        length: 0,
        type_: u32::from(AtomEnum::NONE),
        bytes_after: 0,
        value_len: 0,
        value: Vec::new(),
    };
    assert_eq!(parse_net_wm_state_reply(&missing), Some(Vec::new()));

    let mut value = Vec::new();
    value.extend_from_slice(&90u32.to_ne_bytes());
    value.extend_from_slice(&91u32.to_ne_bytes());
    let valid = GetPropertyReply {
        format: 32,
        sequence: 2,
        length: 2,
        type_: u32::from(AtomEnum::ATOM),
        bytes_after: 0,
        value_len: 2,
        value,
    };
    let existing = parse_net_wm_state_reply(&valid).expect("valid ATOM[] reply");
    assert_eq!(existing, vec![90, 91]);
    assert_eq!(sync_unmapped_net_wm_state_atoms(&existing, &[13], &[12]), vec![90, 91, 13]);

    // Truncated or mismatched replies return None so callers bail out without replacing atoms.
    let truncated = GetPropertyReply { bytes_after: 4, ..valid.clone() };
    assert_eq!(parse_net_wm_state_reply(&truncated), None);
    let wrong_type = GetPropertyReply { type_: u32::from(AtomEnum::CARDINAL), ..valid };
    assert_eq!(parse_net_wm_state_reply(&wrong_type), None);

    let atoms = X11NetWmStateAtoms {
        maximized_horz: 10,
        maximized_vert: 11,
        above: 12,
        below: 13,
        fullscreen: 14,
    };
    assert_eq!(
        build_initial_net_wm_state_atoms(&atoms, true, WindowLevel::AlwaysOnTop, true),
        vec![10, 11, 12, 14]
    );
    assert_eq!(x11_net_wm_state_transport(Visibility::No), X11NetWmStateTransport::Property);
    assert_eq!(x11_net_wm_state_transport(Visibility::Yes), X11NetWmStateTransport::ClientMessage);
}

#[test]
fn moveresize_sign_extends_negative_root_coords_and_window_coord_math_never_overflows() {
    assert_eq!(pack_net_wm_moveresize(-1, -42, 8), [0xFFFF_FFFF, 0xFFFF_FFD6, 8, 1, 1]);
    assert_eq!(pack_net_wm_moveresize(i16::MIN, i16::MAX, 4), [0xFFFF_8000, 0x0000_7FFF, 4, 1, 1]);
    assert_eq!(pack_net_wm_moveresize(0, 120, 0), [0, 120, 0, 1, 1]);

    assert_eq!(clamp_x11_coord_i16(i32::MIN), i16::MIN);
    assert_eq!(clamp_x11_coord_i16(i32::MAX), i16::MAX);
    assert_eq!(clamp_x11_coord_i16(-32_769), i16::MIN);
    assert_eq!(clamp_x11_coord_i16(32_768), i16::MAX);
    assert_eq!(clamp_x11_coord_i16(-123), -123);

    assert_eq!(clamp_x11_dim_u16(0), 1);
    assert_eq!(clamp_x11_dim_u16(1), 1);
    assert_eq!(clamp_x11_dim_u16(1920), 1920);
    assert_eq!(clamp_x11_dim_u16(u32::from(u16::MAX) + 1), u32::from(u16::MAX));
    assert_eq!(clamp_x11_dim_u16(u32::MAX), u32::from(u16::MAX));

    assert_eq!(
        clamp_hint_size(Size::Physical(PhysicalSize::new(u32::MAX, 600))),
        Size::Physical(PhysicalSize::new(i32::MAX as u32, 600))
    );
    assert_eq!(
        clamp_hint_size(Size::Logical(LogicalSize::new(800.0, 600.0))),
        Size::Logical(LogicalSize::new(800.0, 600.0))
    );

    let pos = PhysicalPosition::new(100, 200);
    assert_eq!(outer_pos_from_extents(pos, &[8, 8, 32, 8]), PhysicalPosition::new(92, 168));
    assert_eq!(outer_pos_from_extents(pos, &[8, 8, 32]), pos);
    assert_eq!(
        outer_pos_from_extents(pos, &[u32::MAX, 0, 0x8000_0000, 0]),
        PhysicalPosition::new(100 - i32::MAX, 200 - i32::MAX)
    );
    assert_eq!(
        outer_pos_from_extents(PhysicalPosition::new(-100, i32::MIN), &[u32::MAX, 0, 1, 0]),
        PhysicalPosition::new(i32::MIN, i32::MIN)
    );

    assert_eq!(
        ime_spot_coords(PhysicalPosition::new(50, 100), PhysicalSize::new(2, 20)),
        (50, 120)
    );
    assert_eq!(
        ime_spot_coords(PhysicalPosition::new(50, 100), PhysicalSize::new(2, -20)),
        (50, 100)
    );
    assert_eq!(
        ime_spot_coords(PhysicalPosition::new(i32::MAX, i32::MAX), PhysicalSize::new(0, 50)),
        (i16::MAX, i16::MAX)
    );
    assert_eq!(
        ime_spot_coords(PhysicalPosition::new(i32::MIN, i32::MIN), PhysicalSize::new(0, i32::MIN)),
        (i16::MIN, i16::MIN)
    );

    assert_eq!(
        window_center_point(PhysicalPosition::new(100, 200), PhysicalSize::new(800, 600)),
        (500, 500)
    );
    assert_eq!(
        window_center_point(
            PhysicalPosition::new(i32::MAX, i32::MAX - 1),
            PhysicalSize::new(u32::MAX, 10)
        ),
        (i32::MAX, i32::MAX)
    );
    assert_eq!(
        window_center_point(PhysicalPosition::new(i32::MIN, -10), PhysicalSize::new(0, 20)),
        (i32::MIN, 0)
    );
}

#[test]
fn plan_put_image_row_band_splits_large_cursors_and_rejects_unfit_inputs() {
    assert_eq!(plan_put_image_row_band(0, 16, 262_140), None);
    assert_eq!(plan_put_image_row_band(16, 0, 262_140), None);
    assert_eq!(plan_put_image_row_band(0, 0, 4_194_300), None);

    assert_eq!(plan_put_image_row_band(1, 1, 0), None);
    assert_eq!(plan_put_image_row_band(1, 1, 24), None);
    assert_eq!(plan_put_image_row_band(1, 1, 27), None);
    assert_eq!(plan_put_image_row_band(1, 1, 28), Some(1));
    assert_eq!(plan_put_image_row_band(1024, 1024, 24 + 4095), None);
    assert_eq!(plan_put_image_row_band(1024, 1024, 24 + 4096), Some(1));

    // Core X11 maximum request size (u16::MAX * 4 = 262_140 bytes, no BIG-REQUESTS word).
    assert_eq!(plan_put_image_row_band(1024, 1024, 262_140), Some(63));
    assert_eq!(plan_put_image_row_band(2048, 2048, 262_140), Some(31));
    assert_eq!(plan_put_image_row_band(32, 32, 262_140), Some(32));
    assert_eq!(plan_put_image_row_band(65_529, 2, 262_140), Some(1));
    assert_eq!(plan_put_image_row_band(65_530, 2, 262_140), None);

    // BIG-REQUESTS limit (4_194_300 bytes) and exact 4-byte extended-length word boundary.
    assert_eq!(plan_put_image_row_band(1024, 1024, 4_194_300), Some(1023));
    assert_eq!(plan_put_image_row_band(2048, 2048, 4_194_300), Some(511));
    assert_eq!(plan_put_image_row_band(1024, 64, 262_144 + 24), Some(63));
    assert_eq!(plan_put_image_row_band(1024, 64, 262_144 + 28), Some(64));
    assert_eq!(plan_put_image_row_band(1024, 1024, 4_194_304 + 24), Some(1023));
    assert_eq!(plan_put_image_row_band(1024, 1024, 4_194_304 + 28), Some(1024));
    assert_eq!(plan_put_image_row_band(4, 7, 4_194_300), Some(7));

    for (w, h, max_req) in [(1024u16, 1024u16, 4_194_300usize), (2048, 2048, 262_140)] {
        let band = plan_put_image_row_band(w, h, max_req).expect("band must fit");
        let total = 24 + usize::from(w) * usize::from(band) * 4;
        let wire = if total > 262_140 { total + 4 } else { total };
        assert!(wire <= max_req);
        assert!(band < h);
        let next_total = 24 + usize::from(w) * usize::from(band + 1) * 4;
        let next_wire = if next_total > 262_140 { next_total + 4 } else { next_total };
        assert!(next_wire > max_req);
    }
}

#[test]
fn bounded_property_helpers_enforce_exact_cap_and_reject_trailing_bytes() {
    assert_eq!(bounded_property_long_length(0), Some(1));
    assert_eq!(bounded_property_long_length(1), Some(2));
    assert_eq!(bounded_property_long_length(4), Some(2));
    assert_eq!(bounded_property_long_length(5), Some(3));
    assert_eq!(
        bounded_property_long_length(MAX_DND_URI_LIST_BYTES),
        Some((1024 * 1024 / 4) + 1),
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(bounded_property_long_length((u32::MAX as usize) * 4), Some(u32::MAX));
        assert_eq!(bounded_property_long_length(usize::MAX), None);
    }

    let make_reply = |len: usize, bytes_after: u32| GetPropertyReply {
        format: 8,
        sequence: 1,
        length: len.div_ceil(4) as u32,
        type_: u32::from(AtomEnum::STRING),
        bytes_after,
        value_len: len as u32,
        value: vec![b'a'; len],
    };

    assert_eq!(take_bounded_property_bytes(make_reply(0, 0), 0), Some(Vec::new()));
    assert_eq!(take_bounded_property_bytes(make_reply(3, 0), 8), Some(vec![b'a'; 3]));
    assert_eq!(take_bounded_property_bytes(make_reply(8, 0), 8), Some(vec![b'a'; 8]));
    assert_eq!(take_bounded_property_bytes(make_reply(9, 0), 8), None);
    assert_eq!(take_bounded_property_bytes(make_reply(8, 1), 8), None);
    assert_eq!(take_bounded_property_bytes(make_reply(0, 4), 8), None);
}

#[test]
fn scratch_restore_reuses_caps_at_64_and_preserves_reentrant_slot() {
    let mut slot: Vec<u32> = Vec::new();
    let mut taken = core::mem::take(&mut slot);
    taken.extend(0..12);
    let (warm_ptr, warm_cap) = (taken.as_ptr(), taken.capacity());
    restore_scratch(&mut slot, taken);
    assert!(slot.is_empty());
    assert_eq!((slot.as_ptr(), slot.capacity()), (warm_ptr, warm_cap));

    // Oversized bursts shrink back to the 64-element retention ceiling.
    let mut burst = core::mem::take(&mut slot);
    burst.extend(0..200);
    assert!(burst.capacity() >= 200);
    restore_scratch(&mut slot, burst);
    assert!(slot.is_empty());
    assert!(slot.capacity() <= 64);
    assert!(slot.capacity() > 0);

    // Re-entrant slots with larger empty capacity or live entries are never clobbered.
    let mut outer = Vec::with_capacity(8);
    outer.push(1);
    let mut reentrant: Vec<u32> = Vec::with_capacity(32);
    let reentrant_cap = reentrant.capacity();
    restore_scratch(&mut reentrant, outer);
    assert!(reentrant.is_empty());
    assert_eq!(reentrant.capacity(), reentrant_cap);

    let mut non_empty = vec![99];
    restore_scratch(&mut non_empty, Vec::with_capacity(48));
    assert_eq!(non_empty, [99]);

    // `should_drain_ime` skips snapshotting only when XIM is absent and both queues are empty.
    assert!(!should_drain_ime(false, 0, 0));
    assert!(should_drain_ime(true, 0, 0));
    assert!(should_drain_ime(false, 1, 0));
    assert!(should_drain_ime(false, 0, 1));
    assert!(should_drain_ime(true, 2, 3));
}

#[test]
fn visibility_notify_obscured_tracks_occlusion_separately_from_minimized_and_clears_on_map_unmap() {
    let client: u32 = 77;
    let vis_ev = |state: u8| VisibilityNotifyEvent {
        response_type: VISIBILITY_NOTIFY_EVENT,
        sequence: 1,
        window: client,
        state,
    };
    assert!(!visibility_notify_obscured(&vis_ev(0))); // VisibilityUnobscured
    assert!(!visibility_notify_obscured(&vis_ev(1))); // VisibilityPartiallyObscured
    assert!(visibility_notify_obscured(&vis_ev(VISIBILITY_FULLY_OBSCURED)));

    // Verify 32-byte wire parsing preserves the VisibilityNotify state byte at offset 8.
    let mut wire = [0u8; 32];
    wire[0] = VISIBILITY_NOTIFY_EVENT;
    wire[4..8].copy_from_slice(&client.to_ne_bytes());
    wire[8] = VISIBILITY_FULLY_OBSCURED;
    match XrbEvent::parse(&wire, &ExtensionSet::default()).expect("parse VisibilityNotify") {
        XrbEvent::VisibilityNotify(ev) => {
            assert_eq!(ev.window, client);
            assert!(visibility_notify_obscured(&ev));
        }
        other => panic!("expected VisibilityNotify, got {other:?}"),
    }

    // Fully obscured sets Occluded(true) once without flipping HIDDEN_MASK (is_minimized).
    let hidden = AtomicU8::new(0);
    assert_eq!(update_hidden_flag(&hidden, OCCLUDED_OBSCURED, true), Some(true));
    assert_eq!(hidden.load(Ordering::Acquire) & HIDDEN_MASK, 0);
    assert_ne!(hidden.load(Ordering::Acquire) & OCCLUDED_OBSCURED, 0);
    assert_eq!(update_hidden_flag(&hidden, OCCLUDED_OBSCURED, true), None);

    // Partially obscured / unobscured clears OCCLUDED_OBSCURED and emits Occluded(false) once.
    assert_eq!(
        update_hidden_flag(&hidden, OCCLUDED_OBSCURED, visibility_notify_obscured(&vis_ev(1))),
        Some(false),
    );
    assert_eq!(hidden.load(Ordering::Acquire), 0);
    assert_eq!(
        update_hidden_flag(&hidden, OCCLUDED_OBSCURED, visibility_notify_obscured(&vis_ev(0))),
        None,
    );

    // Combined hidden + obscured stays occluded until every flag clears; HIDDEN_MASK stays exact.
    assert_eq!(update_hidden_flag(&hidden, HIDDEN_EWMH, true), Some(true));
    assert_eq!(update_hidden_flag(&hidden, OCCLUDED_OBSCURED, true), None);
    assert_ne!(hidden.load(Ordering::Acquire) & HIDDEN_MASK, 0);
    assert_eq!(update_hidden_flag(&hidden, HIDDEN_EWMH, false), None);
    assert_eq!(hidden.load(Ordering::Acquire) & HIDDEN_MASK, 0);
    assert_eq!(update_hidden_flag(&hidden, OCCLUDED_OBSCURED, false), Some(false));
    assert_eq!(hidden.load(Ordering::Acquire), 0);

    // Synthetic and substructure UnmapNotify leave OCCLUDED_OBSCURED untouched.
    let win_state = make_window_state(
        1,
        PhysicalSize::new(640, 480),
        PhysicalPosition::new(0, 0),
        Visibility::Yes,
        false,
        None,
    );
    assert_eq!(update_hidden_flag(&hidden, OCCLUDED_OBSCURED, true), Some(true));
    let synth_unmap = UnmapNotifyEvent {
        response_type: UNMAP_NOTIFY_EVENT | X11_SEND_EVENT_MASK,
        sequence: 2,
        event: client,
        window: client,
        from_configure: false,
    };
    assert_eq!(apply_unmap_notify_state(&win_state, &hidden, &synth_unmap), None);
    assert_ne!(hidden.load(Ordering::Acquire) & OCCLUDED_OBSCURED, 0);
    let child_unmap = UnmapNotifyEvent {
        response_type: UNMAP_NOTIFY_EVENT,
        event: client + 1,
        ..synth_unmap
    };
    assert_eq!(apply_unmap_notify_state(&win_state, &hidden, &child_unmap), None);
    assert_ne!(hidden.load(Ordering::Acquire) & OCCLUDED_OBSCURED, 0);

    // External self-UnmapNotify replaces OCCLUDED_OBSCURED with HIDDEN_UNMAPPED without a
    // duplicate Occluded(true) or spurious Occluded(false); MapNotify then clears to visible.
    let self_unmap = UnmapNotifyEvent { event: client, ..child_unmap };
    assert_eq!(apply_unmap_notify_state(&win_state, &hidden, &self_unmap), None);
    assert_eq!(hidden.load(Ordering::Acquire) & OCCLUDED_OBSCURED, 0);
    assert_ne!(hidden.load(Ordering::Acquire) & HIDDEN_UNMAPPED, 0);
    assert_eq!(update_hidden_flag(&hidden, MAP_CLEAR_OCCLUSION_MASK, false), Some(false));
    assert_eq!(hidden.load(Ordering::Acquire), 0);

    // Direct MapNotify clear drops stale OCCLUDED_OBSCURED, unless HIDDEN_ICONIC remains set.
    assert_eq!(update_hidden_flag(&hidden, OCCLUDED_OBSCURED, true), Some(true));
    assert_eq!(update_hidden_flag(&hidden, MAP_CLEAR_OCCLUSION_MASK, false), Some(false));
    assert_eq!(hidden.load(Ordering::Acquire), 0);
    assert_eq!(update_hidden_flag(&hidden, HIDDEN_ICONIC | OCCLUDED_OBSCURED, true), Some(true));
    assert_eq!(update_hidden_flag(&hidden, MAP_CLEAR_OCCLUSION_MASK, false), None);
    assert_eq!(hidden.load(Ordering::Acquire) & OCCLUDED_OBSCURED, 0);
    assert_eq!(update_hidden_flag(&hidden, HIDDEN_ICONIC, false), Some(false));

    // Self-UnmapNotify after set_visible(false) (Visibility::No) also clears stale
    // OCCLUDED_OBSCURED while keeping OCCLUDED_REPORTED pending until remap.
    win_state.lock().unwrap().visibility = Visibility::No;
    assert_eq!(update_hidden_flag(&hidden, OCCLUDED_OBSCURED, true), Some(true));
    assert_eq!(apply_unmap_notify_state(&win_state, &hidden, &self_unmap), None);
    assert_eq!(hidden.load(Ordering::Acquire) & (HIDDEN_MASK | OCCLUDED_OBSCURED), 0);
    assert_eq!(update_hidden_flag(&hidden, MAP_CLEAR_OCCLUSION_MASK, false), Some(false));
    assert_eq!(hidden.load(Ordering::Acquire), 0);
}

#[test]
fn root_xinput_event_mask_always_tracks_hierarchy_and_device_changes() {
    use crate::event::DeviceEvents;
    use rune_x11::xinput::XIEventMask;

    let base = XIEventMask::HIERARCHY | XIEventMask::DEVICE_CHANGED;
    assert_eq!(root_xinput_event_mask(), base);
    assert_eq!(root_xinput_raw_event_mask(false), XIEventMask::default());
    assert_eq!(
        root_xinput_raw_event_mask(true),
        XIEventMask::RAW_MOTION
            | XIEventMask::RAW_BUTTON_PRESS
            | XIEventMask::RAW_BUTTON_RELEASE
            | XIEventMask::RAW_KEY_PRESS
            | XIEventMask::RAW_KEY_RELEASE,
    );

    assert!(!should_select_raw_device_events(DeviceEvents::Never, false));
    assert!(!should_select_raw_device_events(DeviceEvents::Never, true));
    assert!(!should_select_raw_device_events(DeviceEvents::WhenFocused, false));
    assert!(should_select_raw_device_events(DeviceEvents::WhenFocused, true));
    assert!(should_select_raw_device_events(DeviceEvents::Always, false));
    assert!(should_select_raw_device_events(DeviceEvents::Always, true));
}

#[test]
fn x11_locked_cursor_pos_saves_restores_clamps_and_skips_unfocused() {
    use super::window::step_locked_cursor_pos;

    let size = PhysicalSize::new(480, 320);
    let mut saved = None;

    // Entering Locked records the queried position; re-applying Locked preserves it.
    assert_eq!(
        step_locked_cursor_pos(&mut saved, CursorGrabMode::None, CursorGrabMode::Locked, Some((120, 80)), true, size),
        None,
    );
    assert_eq!(saved, Some((120, 80)));
    assert_eq!(
        step_locked_cursor_pos(&mut saved, CursorGrabMode::Locked, CursorGrabMode::Locked, Some((300, 200)), true, size),
        None,
    );
    assert_eq!(saved, Some((120, 80)));

    // Leaving Locked while focused restores the saved point, clamped to the current window size.
    assert_eq!(
        step_locked_cursor_pos(&mut saved, CursorGrabMode::Locked, CursorGrabMode::None, None, true, PhysicalSize::new(100, 60)),
        Some((99, 59)),
    );
    assert_eq!(saved, None);

    // Leaving Locked on blur clears the saved point without warping the cursor.
    saved = Some((120, 80));
    assert_eq!(
        step_locked_cursor_pos(&mut saved, CursorGrabMode::Locked, CursorGrabMode::None, None, false, size),
        None,
    );
    assert_eq!(saved, None);

    // Leaving Locked to Confined while focused restores; zero-sized window skips warping.
    saved = Some((-5, 40));
    assert_eq!(
        step_locked_cursor_pos(&mut saved, CursorGrabMode::Locked, CursorGrabMode::Confined, None, true, size),
        Some((0, 40)),
    );
    saved = Some((10, 10));
    assert_eq!(
        step_locked_cursor_pos(&mut saved, CursorGrabMode::Locked, CursorGrabMode::None, None, true, PhysicalSize::new(0, 100)),
        None,
    );
    assert_eq!(saved, None);
}

#[test]
fn x11_fullscreen_initial_position_and_normal_hints_target_requested_monitor() {
    use rune_x11::properties::WmSizeHintsSpecification;

    use super::hints::{build_normal_hints, fullscreen_target_move, initial_x11_position};
    use crate::dpi::Position;
    use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId};

    let mon2 = MonitorHandle::new(MonitorInfo {
        name: Some("DP-2".into()),
        size: PhysicalSize::new(2560, 1440),
        position: PhysicalPosition::new(1920, 0),
        scale_factor: 1.0,
        refresh_rate_millihertz: Some(60_000),
        native_id: MonitorNativeId::X11(2),
        video_modes: vec![],
    });
    let fs_mon2 = Fullscreen::Borderless(Some(mon2));

    // No position + explicit fullscreen monitor -> monitor origin.
    assert_eq!(initial_x11_position(None, Some(&fs_mon2), 1.0), Some((1920, 0)));
    // Position already on target monitor -> keep saved position.
    assert_eq!(
        initial_x11_position(Some(Position::Physical(PhysicalPosition::new(2100, 120))), Some(&fs_mon2), 1.0),
        Some((2100, 120)),
    );
    // Stale position on monitor 1 + explicit monitor 2 -> monitor 2 origin.
    assert_eq!(
        initial_x11_position(Some(Position::Physical(PhysicalPosition::new(100, 100))), Some(&fs_mon2), 1.0),
        Some((1920, 0)),
    );
    // Neither position nor explicit monitor -> WM chooses.
    assert_eq!(initial_x11_position(None, Some(&Fullscreen::Borderless(None)), 1.0), None);

    // Move only when the window's center is outside the target monitor.
    assert_eq!(
        fullscreen_target_move(Some(&fs_mon2), PhysicalPosition::new(100, 100), PhysicalSize::new(800, 600)),
        Some((1920, 0)),
    );
    assert_eq!(
        fullscreen_target_move(Some(&fs_mon2), PhysicalPosition::new(2000, 100), PhysicalSize::new(800, 600)),
        None,
    );

    // `USPosition` is emitted before the window is mapped, and omitted once mapped.
    let state = make_window_state(
        1,
        PhysicalSize::new(1280, 800),
        PhysicalPosition::new(1920, 0),
        Visibility::YesWait,
        true,
        Some(Some(Fullscreen::Borderless(None))),
    );
    {
        let mut st = state.lock().unwrap();
        st.initial_position = Some((1920, 0));
        assert_eq!(
            build_normal_hints(&st).position,
            Some((WmSizeHintsSpecification::UserSpecified, 1920, 0)),
        );
        st.visibility = Visibility::Yes;
        assert_eq!(build_normal_hints(&st).position, None);
    }
}

#[test]
fn x11_xi2_version_and_window_event_masks_fall_back_to_core_pointer() {
    use rune_x11::xinput::XIEventMask;
    use rune_x11::xproto::{EventMask, NotifyDetail, NotifyMode};

    use super::connection::supported_xi2_version;
    use super::input::{
        CORE_POINTER_EVENT_MASK, ignores_core_focus, window_core_event_mask,
        window_xinput_event_mask,
    };

    assert_eq!(supported_xi2_version(0, 0), None);
    assert_eq!(supported_xi2_version(1, 3), None);
    assert_eq!(supported_xi2_version(1, 5), None);
    assert_eq!(supported_xi2_version(2, 0), Some((2, 0)));
    assert_eq!(supported_xi2_version(2, 1), Some((2, 1)));
    assert_eq!(supported_xi2_version(2, 2), Some((2, 2)));
    assert_eq!(supported_xi2_version(2, 4), Some((2, 4)));

    let xi2_core_mask = window_core_event_mask(true);
    assert!(!xi2_core_mask.intersects(CORE_POINTER_EVENT_MASK));
    assert!(xi2_core_mask.contains(EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::FOCUS_CHANGE));

    let fallback_mask = window_core_event_mask(false);
    assert!(fallback_mask.contains(xi2_core_mask));
    assert!(fallback_mask.contains(
        EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW,
    ));

    let base_xi = XIEventMask::BUTTON_PRESS
        | XIEventMask::BUTTON_RELEASE
        | XIEventMask::MOTION
        | XIEventMask::ENTER
        | XIEventMask::LEAVE
        | XIEventMask::FOCUS_IN
        | XIEventMask::FOCUS_OUT;
    let touch_xi = XIEventMask::TOUCH_BEGIN | XIEventMask::TOUCH_UPDATE | XIEventMask::TOUCH_END;
    assert_eq!(window_xinput_event_mask((2, 0)), base_xi);
    assert_eq!(window_xinput_event_mask((2, 1)), base_xi);
    assert_eq!(window_xinput_event_mask((2, 2)), base_xi | touch_xi);

    assert!(ignores_core_focus(NotifyMode::GRAB, NotifyDetail::ANCESTOR));
    assert!(ignores_core_focus(NotifyMode::UNGRAB, NotifyDetail::NONLINEAR));
    assert!(ignores_core_focus(NotifyMode::NORMAL, NotifyDetail::POINTER));
    assert!(!ignores_core_focus(NotifyMode::NORMAL, NotifyDetail::NONLINEAR));
    assert!(!ignores_core_focus(NotifyMode::WHILE_GRABBED, NotifyDetail::ANCESTOR));
}

#[test]
fn x11_core_pointer_fallback_translates_events_only_when_xi2_inactive() {
    use std::time::Duration;

    use rune_x11::xproto::{ButtonPressEvent, EnterNotifyEvent, KeyPressEvent, MotionNotifyEvent};

    use crate::event::{
        ElementState, MouseButton, MouseScrollDelta, MouseScrollSource, TouchPhase, WindowEvent,
    };
    use crate::unix::{EventSink, QueuedEvent};

    use super::events::input::{
        CORE_POINTER_DEVICE_ID, CorePointerMeta, push_core_pointer_event,
    };
    use super::make_window_id;

    const WIN: u32 = 0x1234;
    let wid = make_window_id(WIN);
    let drain_window = |sink: &mut EventSink| -> Vec<WindowEvent> {
        sink.drain()
            .filter_map(|q| match q {
                QueuedEvent::Window { window_id, event } => {
                    assert_eq!(window_id, wid);
                    Some(event)
                }
                _ => None,
            })
            .collect()
    };

    let enter = XrbEvent::EnterNotify(EnterNotifyEvent {
        event: WIN,
        time: 10,
        event_x: 40,
        event_y: 50,
        ..Default::default()
    });
    let motion = XrbEvent::MotionNotify(MotionNotifyEvent {
        event: WIN,
        time: 20,
        event_x: -12,
        event_y: 34,
        ..Default::default()
    });
    let left_down = XrbEvent::ButtonPress(ButtonPressEvent {
        event: WIN,
        time: 30,
        detail: 1,
        ..Default::default()
    });
    let left_up = XrbEvent::ButtonRelease(ButtonPressEvent {
        event: WIN,
        time: 40,
        detail: 1,
        ..Default::default()
    });
    let leave = XrbEvent::LeaveNotify(EnterNotifyEvent {
        event: WIN,
        time: 50,
        ..Default::default()
    });

    // When XI2 is active, core pointer events are suppressed to prevent double delivery.
    let mut sink = EventSink::new();
    for ev in [&enter, &motion, &left_down, &left_up, &leave] {
        assert_eq!(push_core_pointer_event(ev, true, |_| true, &mut sink), None);
    }
    assert!(sink.is_empty());

    // Non-pointer events are ignored; unknown windows still return their timestamp without events.
    let key = XrbEvent::KeyPress(KeyPressEvent { event: WIN, time: 5, detail: 38, ..Default::default() });
    assert_eq!(push_core_pointer_event(&key, false, |_| true, &mut sink), None);
    assert_eq!(
        push_core_pointer_event(&left_down, false, |_| false, &mut sink),
        Some(CorePointerMeta { window: WIN, time: 30, record_press: false }),
    );
    assert!(sink.is_empty());

    // Enter emits CursorEntered + CursorMoved so stationary clicks have a valid position.
    assert_eq!(
        push_core_pointer_event(&enter, false, |w| w == WIN, &mut sink),
        Some(CorePointerMeta { window: WIN, time: 10, record_press: false }),
    );
    assert_eq!(
        drain_window(&mut sink),
        vec![
            WindowEvent::CursorEntered { device_id: CORE_POINTER_DEVICE_ID },
            WindowEvent::CursorMoved {
                device_id: CORE_POINTER_DEVICE_ID,
                position: PhysicalPosition::new(40.0, 50.0),
                time: Some(Duration::from_millis(10)),
            },
        ],
    );

    // Motion preserves negative coordinates (e.g. dragging past the window origin).
    push_core_pointer_event(&motion, false, |w| w == WIN, &mut sink);
    assert_eq!(
        drain_window(&mut sink),
        vec![WindowEvent::CursorMoved {
            device_id: CORE_POINTER_DEVICE_ID,
            position: PhysicalPosition::new(-12.0, 34.0),
            time: Some(Duration::from_millis(20)),
        }],
    );

    // Button press records a press serial; release does not.
    assert_eq!(
        push_core_pointer_event(&left_down, false, |w| w == WIN, &mut sink),
        Some(CorePointerMeta { window: WIN, time: 30, record_press: true }),
    );
    assert_eq!(
        push_core_pointer_event(&left_up, false, |w| w == WIN, &mut sink),
        Some(CorePointerMeta { window: WIN, time: 40, record_press: false }),
    );
    assert_eq!(
        drain_window(&mut sink),
        vec![
            WindowEvent::MouseInput {
                device_id: CORE_POINTER_DEVICE_ID,
                state: ElementState::Pressed,
                button: MouseButton::Left,
                time: Some(Duration::from_millis(30)),
            },
            WindowEvent::MouseInput {
                device_id: CORE_POINTER_DEVICE_ID,
                state: ElementState::Released,
                button: MouseButton::Left,
                time: Some(Duration::from_millis(40)),
            },
        ],
    );

    // Buttons 4..=7 translate to discrete wheel deltas on press only and do not record a press.
    for (detail, dx, dy) in [(4u8, 0.0, 1.0), (5, 0.0, -1.0), (6, 1.0, 0.0), (7, -1.0, 0.0)] {
        let down = XrbEvent::ButtonPress(ButtonPressEvent { event: WIN, time: 60, detail, ..Default::default() });
        let up = XrbEvent::ButtonRelease(ButtonPressEvent { event: WIN, time: 61, detail, ..Default::default() });
        assert_eq!(
            push_core_pointer_event(&down, false, |w| w == WIN, &mut sink),
            Some(CorePointerMeta { window: WIN, time: 60, record_press: false }),
        );
        assert_eq!(
            push_core_pointer_event(&up, false, |w| w == WIN, &mut sink),
            Some(CorePointerMeta { window: WIN, time: 61, record_press: false }),
        );
        assert_eq!(
            drain_window(&mut sink),
            vec![WindowEvent::MouseWheel {
                device_id: CORE_POINTER_DEVICE_ID,
                delta: MouseScrollDelta::LineDelta(dx, dy),
                phase: TouchPhase::Moved,
                source: MouseScrollSource::Wheel,
                inverted: None,
                momentum: None,
                may_begin: None,
                momentum_follows: None,
                time: Some(Duration::from_millis(60)),
            }],
        );
    }

    // Leave emits CursorLeft.
    push_core_pointer_event(&leave, false, |w| w == WIN, &mut sink);
    assert_eq!(
        drain_window(&mut sink),
        vec![WindowEvent::CursorLeft { device_id: CORE_POINTER_DEVICE_ID }],
    );
}
