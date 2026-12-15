//! Cross-platform unit tests for Wayland cursor planning, pixel padding, WM capability gating,
//! preedit cursor sanitization, and `zwp_text_input_v3` state transitions.

use crate::event::Ime;
use crate::window::{ImePurpose, WaylandWmCapabilities, WindowId};

use super::{
    WaylandCursorPlan, WaylandTextInputMachine, WaylandTextInputRequests,
    gate_wayland_wm_capabilities, pad_argb8888_buffer, plan_wayland_cursor_surface,
    rgba_to_padded_premultiplied_argb8888, sanitize_preedit_cursor,
};

#[test]
fn xcursor_buffer_scale_pads_to_exact_multiples_and_respects_surface_v2() {
    // 64x64 Xcursor on 3x display pads up to 66x66 so buffer_width % 3 == 0.
    let plan_3x = plan_wayland_cursor_surface(64, 64, 12, 18, 3.0, 4, true, false);
    assert_eq!(
        plan_3x,
        WaylandCursorPlan {
            buffer_width: 66,
            buffer_height: 66,
            buffer_scale: 3,
            viewport_destination: None,
            hotspot_x: 4,
            hotspot_y: 6,
        }
    );
    assert_eq!(plan_3x.buffer_width % plan_3x.buffer_scale, 0);
    assert_eq!(plan_3x.buffer_height % plan_3x.buffer_scale, 0);

    let src_64 = vec![0x7fu8; 64 * 64 * 4];
    let padded_66 = pad_argb8888_buffer(&src_64, 64, 64, 66, 66);
    assert_eq!(padded_66.len(), 66 * 66 * 4);
    for y in 0..66usize {
        for x in 0..66usize {
            let off = (y * 66 + x) * 4;
            let expected = if x < 64 && y < 64 { [0x7f; 4] } else { [0; 4] };
            assert_eq!(&padded_66[off..off + 4], &expected, "pixel ({x}, {y})");
        }
    }

    // Odd 19x25 Xcursor at 2x pads to 20x26.
    let plan_2x = plan_wayland_cursor_surface(19, 25, 5, 7, 2.0, 4, false, false);
    assert_eq!(
        plan_2x,
        WaylandCursorPlan {
            buffer_width: 20,
            buffer_height: 26,
            buffer_scale: 2,
            viewport_destination: None,
            hotspot_x: 2,
            hotspot_y: 3,
        }
    );

    // wl_surface v2 lacks set_buffer_scale: stays at scale 1 with no padding.
    let plan_v2 = plan_wayland_cursor_surface(64, 64, 12, 18, 3.0, 2, false, false);
    assert_eq!(
        plan_v2,
        WaylandCursorPlan {
            buffer_width: 64,
            buffer_height: 64,
            buffer_scale: 1,
            viewport_destination: None,
            hotspot_x: 12,
            hotspot_y: 18,
        }
    );
}

#[test]
fn custom_cursor_scales_for_integer_and_fractional_hidpi_outputs() {
    // 48x48 @ 2x -> integer buffer_scale 2, no viewport destination.
    let plan_2x = plan_wayland_cursor_surface(48, 48, 10, 14, 2.0, 4, true, true);
    assert_eq!(
        plan_2x,
        WaylandCursorPlan {
            buffer_width: 48,
            buffer_height: 48,
            buffer_scale: 2,
            viewport_destination: None,
            hotspot_x: 5,
            hotspot_y: 7,
        }
    );

    // 72x72 @ 3x -> integer buffer_scale 3, exact multiple.
    let plan_3x_exact = plan_wayland_cursor_surface(72, 72, 15, 21, 3.0, 4, true, true);
    assert_eq!(
        plan_3x_exact,
        WaylandCursorPlan {
            buffer_width: 72,
            buffer_height: 72,
            buffer_scale: 3,
            viewport_destination: None,
            hotspot_x: 5,
            hotspot_y: 7,
        }
    );

    // 50x50 @ 3x -> integer buffer_scale 3, padded to 51x51 with transparent border.
    let plan_3x_pad = plan_wayland_cursor_surface(50, 50, 15, 18, 3.0, 4, true, true);
    assert_eq!(
        plan_3x_pad,
        WaylandCursorPlan {
            buffer_width: 51,
            buffer_height: 51,
            buffer_scale: 3,
            viewport_destination: None,
            hotspot_x: 5,
            hotspot_y: 6,
        }
    );
    let mut rgba = vec![0u8; 50 * 50 * 4];
    rgba[0..4].copy_from_slice(&[200, 100, 50, 128]);
    let argb = rgba_to_padded_premultiplied_argb8888(&rgba, 50, 50, 51, 51);
    assert_eq!(argb.len(), 51 * 51 * 4);
    let r = (200u32 * 128 + 127) / 255;
    let g = (100u32 * 128 + 127) / 255;
    let b = (50u32 * 128 + 127) / 255;
    assert_eq!(&argb[0..4], &((128u32 << 24) | (r << 16) | (g << 8) | b).to_le_bytes());
    let right_pad = 50 * 4;
    let bottom_pad = 50 * 51 * 4;
    assert_eq!(&argb[right_pad..right_pad + 4], &[0, 0, 0, 0]);
    assert_eq!(&argb[bottom_pad..bottom_pad + 4], &[0, 0, 0, 0]);

    // 36x36 @ 1.5x with wp_viewport -> buffer_scale 1 + logical 24x24 destination.
    let plan_frac = plan_wayland_cursor_surface(36, 36, 9, 15, 1.5, 4, true, true);
    assert_eq!(
        plan_frac,
        WaylandCursorPlan {
            buffer_width: 36,
            buffer_height: 36,
            buffer_scale: 1,
            viewport_destination: Some((24, 24)),
            hotspot_x: 6,
            hotspot_y: 10,
        }
    );
    // Hotspot at bottom-right pixel clamps inside 0..dst-1.
    let plan_frac_edge = plan_wayland_cursor_surface(36, 36, 35, 35, 1.5, 4, true, true);
    assert_eq!((plan_frac_edge.hotspot_x, plan_frac_edge.hotspot_y), (23, 23));

    // Without wp_viewport, fractional 1.5x falls back to integer buffer_scale 2.
    let plan_no_vp = plan_wayland_cursor_surface(36, 36, 10, 14, 1.5, 4, false, true);
    assert_eq!(plan_no_vp.buffer_scale, 2);
    assert_eq!(plan_no_vp.viewport_destination, None);
    assert_eq!((plan_no_vp.hotspot_x, plan_no_vp.hotspot_y), (5, 7));
}

#[test]
fn wm_capabilities_gate_requires_v5_and_explicit_event() {
    let caps = WaylandWmCapabilities::MAXIMIZE | WaylandWmCapabilities::MINIMIZE;
    assert_eq!(gate_wayland_wm_capabilities(4, true, caps), None);
    assert_eq!(gate_wayland_wm_capabilities(5, false, WaylandWmCapabilities::empty()), None);
    assert_eq!(
        gate_wayland_wm_capabilities(5, true, WaylandWmCapabilities::empty()),
        Some(WaylandWmCapabilities::empty())
    );
    assert_eq!(gate_wayland_wm_capabilities(6, true, caps), Some(caps));
}

#[test]
fn sanitize_preedit_cursor_handles_utf8_boundaries_reversals_and_sentinels() {
    assert_eq!(sanitize_preedit_cursor("日本語", 4, 1), Some((0, 3)));
    assert_eq!(sanitize_preedit_cursor("日本語", -1, -1), None);
    assert_eq!(sanitize_preedit_cursor("日本語", -1, 3), None);
    assert_eq!(sanitize_preedit_cursor("日本語", 3, -1), Some((3, 3)));
    assert_eq!(sanitize_preedit_cursor("日本語", 4, -1), Some((3, 3)));
    assert_eq!(sanitize_preedit_cursor("日本語", 99, 120), Some((9, 9)));
    assert_eq!(sanitize_preedit_cursor("", 0, 0), Some((0, 0)));
    assert_eq!(sanitize_preedit_cursor("", 5, 10), Some((0, 0)));
}

#[test]
fn text_input_machine_ignores_done_when_disabled_and_clears_preedit_on_disable() {
    let wid = WindowId(7);
    let mut ti = WaylandTextInputMachine::new();

    // Events while disabled are ignored.
    ti.on_preedit_string(Some("abc".into()), 0, 3);
    ti.on_commit_string(Some("abc".into()));
    assert!(ti.on_done(0).is_empty());

    let enter = ti.on_enter(wid, true, ImePurpose::Normal, Some((10, 20, 4, 18)));
    assert_eq!(enter.requests.len(), 1);
    assert!(enter.requests[0].enable && enter.requests[0].commit);
    assert_eq!(enter.events, vec![(wid, Ime::Enabled)]);
    let s1 = ti.commit_serial();

    ti.on_preedit_string(Some("日本語".into()), 4, 1);
    assert_eq!(ti.on_done(s1), vec![(wid, Ime::Preedit("日本語".into(), Some((0, 3))))]);

    // Buffer pending data then disable: pending buffers drop and Preedit("", None) precedes Disabled.
    ti.on_preedit_string(Some("pending".into()), 0, 7);
    ti.on_commit_string(Some("stale".into()));
    let disable = ti.sync_for_window(false, true, ImePurpose::Normal, None);
    assert_eq!(disable.requests.len(), 1);
    assert!(disable.requests[0].disable && disable.requests[0].commit);
    assert_eq!(
        disable.events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );
    assert!(!ti.is_enabled());
    assert!(ti.on_done(ti.commit_serial()).is_empty());
}

#[test]
fn text_input_machine_rejects_stale_done_across_rapid_disable_enable_and_survives_cursor_rect() {
    let wid = WindowId(11);
    let mut ti = WaylandTextInputMachine::new();

    let _ = ti.on_enter(wid, true, ImePurpose::Normal, None);
    let s1 = ti.commit_serial();

    // Cursor rectangle update increments commit_serial without invalidating in-flight Done(s1).
    let rect_req = ti.update_cursor_rectangle(Some((40, 50, 0, 16)));
    assert_eq!(rect_req.cursor_rectangle, Some((40, 50, 1, 16)));
    assert!(rect_req.commit && !rect_req.enable && !rect_req.disable);
    let s2 = ti.commit_serial();
    assert_eq!(s2, s1.wrapping_add(1));

    ti.on_preedit_string(Some("かな".into()), 0, 6);
    assert_eq!(ti.on_done(s1), vec![(wid, Ime::Preedit("かな".into(), Some((0, 6))))]);

    // Rapid disable -> enable advances min_valid_serial so stale Done(s1)/Done(s2)/Done(s_dis) drop.
    let _ = ti.sync_for_window(false, true, ImePurpose::Normal, None);
    let s_dis = ti.commit_serial();
    let reenable = ti.sync_for_window(true, false, ImePurpose::Normal, None);
    assert_eq!(reenable.requests.len(), 1);
    assert!(reenable.requests[0].enable && reenable.requests[0].commit);
    assert_eq!(reenable.events, vec![(wid, Ime::Enabled)]);
    let s_new = ti.commit_serial();

    ti.on_commit_string(Some("stale_commit".into()));
    ti.on_preedit_string(Some("stale_preedit".into()), 0, 5);
    assert!(ti.on_done(s1).is_empty());
    assert!(ti.on_done(s2).is_empty());
    assert!(ti.on_done(s_dis).is_empty());

    // Rejected Done drained pending buffers; fresh Done(s_new) emits only fresh text.
    ti.on_commit_string(Some("fresh".into()));
    assert_eq!(ti.on_done(s_new), vec![(wid, Ime::Commit("fresh".into()))]);

    // Purpose change also advances min_valid_serial.
    let _ = ti.sync_for_window(true, false, ImePurpose::Password, None);
    let s_pw = ti.commit_serial();
    ti.on_commit_string(Some("old_purpose".into()));
    assert!(ti.on_done(s_new).is_empty());
    ti.on_commit_string(Some("pw".into()));
    assert_eq!(ti.on_done(s_pw), vec![(wid, Ime::Commit("pw".into()))]);
}

#[test]
fn text_input_machine_leave_and_window_closed_emit_zero_wire_requests_and_wrap_serials() {
    let wid = WindowId(21);
    let mut ti = WaylandTextInputMachine::new();
    ti.set_commit_serial_for_test(u32::MAX - 1);

    let _ = ti.on_enter(wid, true, ImePurpose::Normal, None);
    let s_max = ti.commit_serial();
    assert_eq!(s_max, u32::MAX);
    let _ = ti.update_cursor_rectangle(Some((1, 2, 3, 4)));
    assert_eq!(ti.commit_serial(), 0);
    let _ = ti.update_cursor_rectangle(Some((5, 6, 7, 8)));
    assert_eq!(ti.commit_serial(), 1);

    // Wraparound window [u32::MAX, 1] rejects u32::MAX - 1 and accepts u32::MAX and 0.
    ti.on_preedit_string(Some("stale".into()), 0, 5);
    assert!(ti.on_done(u32::MAX - 1).is_empty());
    ti.on_preedit_string(Some("ok".into()), 0, 2);
    assert_eq!(ti.on_done(u32::MAX), vec![(wid, Ime::Preedit("ok".into(), Some((0, 2))))]);

    // Leave emits Preedit("", None) then Disabled with ZERO wire disable/commit requests.
    let serial_before_leave = ti.commit_serial();
    let leave = ti.on_leave(wid);
    assert!(leave.requests.is_empty());
    assert_eq!(ti.commit_serial(), serial_before_leave);
    assert_eq!(ti.focused_window(), None);
    assert!(!ti.is_enabled());
    assert_eq!(
        leave.events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );

    // WindowClosed also drops active state and emits Preedit("", None) then Disabled cleanly.
    let _ = ti.on_enter(wid, true, ImePurpose::Terminal, None);
    ti.on_preedit_string(Some("cmd".into()), 0, 3);
    let _ = ti.on_done(ti.commit_serial());
    let closed_events = ti.on_window_closed(wid);
    assert_eq!(ti.focused_window(), None);
    assert!(!ti.is_enabled());
    assert_eq!(
        closed_events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );
}

#[test]
fn text_input_machine_coalesced_same_turn_disable_enable_resets_same_purpose_session() {
    let wid = WindowId(33);
    let mut ti = WaylandTextInputMachine::new();

    let _ = ti.on_enter(wid, true, ImePurpose::Normal, Some((10, 20, 4, 18)));
    let s_field_a = ti.commit_serial();
    ti.on_preedit_string(Some("field_a".into()), 0, 7);
    assert_eq!(ti.on_done(s_field_a), vec![(wid, Ime::Preedit("field_a".into(), Some((0, 7))))]);

    // Buffer pending preedit/commit from field A right before a coalesced same-turn
    // set_ime_allowed(false) -> set_ime_allowed(true) with identical ImePurpose::Normal.
    ti.on_preedit_string(Some("pending_a".into()), 0, 9);
    ti.on_commit_string(Some("commit_a".into()));
    let reset = ti.sync_for_window(true, true, ImePurpose::Normal, Some((80, 90, 2, 16)));
    assert_eq!(
        reset.requests,
        vec![
            WaylandTextInputRequests { disable: true, commit: true, ..Default::default() },
            WaylandTextInputRequests {
                enable: true,
                content_type: Some(ImePurpose::Normal),
                cursor_rectangle: Some((80, 90, 2, 16)),
                commit: true,
                ..Default::default()
            },
        ]
    );
    assert_eq!(
        reset.events,
        vec![
            (wid, Ime::Preedit(String::new(), None)),
            (wid, Ime::Disabled),
            (wid, Ime::Enabled),
        ]
    );
    let s_field_b = ti.commit_serial();
    assert_eq!(s_field_b, s_field_a.wrapping_add(2));

    // Stale Done from field A (or from the intermediate disable commit) is strictly rejected.
    ti.on_commit_string(Some("late_a".into()));
    assert!(ti.on_done(s_field_a).is_empty());
    assert!(ti.on_done(s_field_a.wrapping_add(1)).is_empty());

    // Fresh Done for field B's new enable serial succeeds cleanly without leaked field A text.
    ti.on_commit_string(Some("field_b".into()));
    assert_eq!(ti.on_done(s_field_b), vec![(wid, Ime::Commit("field_b".into()))]);
}
