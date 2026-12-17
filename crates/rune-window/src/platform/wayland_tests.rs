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

fn disable_req() -> WaylandTextInputRequests {
    WaylandTextInputRequests { disable: true, commit: true, ..Default::default() }
}

#[test]
fn text_input_machine_leave_and_window_closed_disable_on_wire_and_wrap_serials() {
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

    // Leave emits disable + commit, advances commit_serial, and emits Preedit("", None) then Disabled.
    let serial_before_leave = ti.commit_serial();
    let leave = ti.on_leave(wid);
    assert_eq!(leave.requests, vec![disable_req()]);
    assert_eq!(ti.commit_serial(), serial_before_leave.wrapping_add(1));
    assert_eq!(ti.focused_window(), None);
    assert!(!ti.is_enabled());
    assert_eq!(
        leave.events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );

    // Direct refocus re-enables immediately; WindowClosed emits disable + commit and clears preedit.
    let reenter = ti.on_enter(wid, true, ImePurpose::Terminal, None);
    assert_eq!(reenter.requests.len(), 1);
    assert!(reenter.requests[0].enable && reenter.requests[0].commit);
    assert_eq!(reenter.events, vec![(wid, Ime::Enabled)]);
    ti.on_preedit_string(Some("cmd".into()), 0, 3);
    let _ = ti.on_done(ti.commit_serial());
    let serial_before_close = ti.commit_serial();
    let closed = ti.on_window_closed(wid);
    assert_eq!(closed.requests, vec![disable_req()]);
    assert_eq!(ti.commit_serial(), serial_before_close.wrapping_add(1));
    assert_eq!(ti.focused_window(), None);
    assert!(!ti.is_enabled());
    assert_eq!(
        closed.events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );

    // Deferred refocus (enter with allowed=false, then sync_for_window(true, false)) re-enables cleanly.
    let deferred = ti.on_enter(wid, false, ImePurpose::Normal, None);
    assert!(deferred.requests.is_empty());
    assert!(deferred.events.is_empty());
    assert_eq!(ti.focused_window(), Some(wid));
    assert!(!ti.is_enabled());
    let synced = ti.sync_for_window(true, false, ImePurpose::Normal, Some((2, 4, 3, 12)));
    assert_eq!(synced.requests.len(), 1);
    assert!(synced.requests[0].enable && synced.requests[0].commit);
    assert_eq!(synced.requests[0].cursor_rectangle, Some((2, 4, 3, 12)));
    assert_eq!(synced.events, vec![(wid, Ime::Enabled)]);
    assert!(ti.is_enabled());
    assert_eq!(ti.commit_serial(), serial_before_close.wrapping_add(2));
}

#[test]
fn text_input_machine_refocus_reactivates_and_rejects_stale_done_across_leave() {
    let wid = WindowId(41);
    let mut ti = WaylandTextInputMachine::new();
    ti.set_commit_serial_for_test(u32::MAX - 1);

    let enter1 = ti.on_enter(wid, true, ImePurpose::Normal, Some((10, 20, 4, 18)));
    assert_eq!(enter1.requests.len(), 1);
    assert!(enter1.requests[0].enable && enter1.requests[0].commit);
    let s_enter1 = ti.commit_serial();
    assert_eq!(s_enter1, u32::MAX);
    ti.on_preedit_string(Some("vi".into()), 0, 2);
    assert_eq!(ti.on_done(s_enter1), vec![(wid, Ime::Preedit("vi".into(), Some((0, 2))))]);

    // Leave sends disable + commit so Hyprland/wlroots clears enabled state (wrapping serial to 0).
    let leave = ti.on_leave(wid);
    assert_eq!(leave.requests, vec![disable_req()]);
    assert_eq!(
        leave.events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );
    let s_leave = ti.commit_serial();
    assert_eq!(s_leave, 0);

    // Stale Done(s_enter1) and Done(s_leave) are ignored while Disabled.
    ti.on_commit_string(Some("stale_while_disabled".into()));
    assert!(ti.on_done(s_enter1).is_empty());
    assert!(ti.on_done(s_leave).is_empty());

    // Direct refocus enables with a fresh serial; prior Done(s_enter1)/Done(s_leave) remain rejected.
    let enter2 = ti.on_enter(wid, true, ImePurpose::Normal, Some((10, 20, 4, 18)));
    assert_eq!(
        enter2.requests,
        vec![WaylandTextInputRequests {
            enable: true,
            content_type: Some(ImePurpose::Normal),
            cursor_rectangle: Some((10, 20, 4, 18)),
            commit: true,
            ..Default::default()
        }]
    );
    assert_eq!(enter2.events, vec![(wid, Ime::Enabled)]);
    let s_enter2 = ti.commit_serial();
    assert_eq!(s_enter2, 1);

    ti.on_commit_string(Some("stale_enter1".into()));
    assert!(ti.on_done(s_enter1).is_empty());
    ti.on_commit_string(Some("stale_leave".into()));
    assert!(ti.on_done(s_leave).is_empty());
    ti.on_commit_string(Some("tiếng".into()));
    assert_eq!(ti.on_done(s_enter2), vec![(wid, Ime::Commit("tiếng".into()))]);

    // Deferred refocus after leave also rejects stale serials and accepts the new enable serial.
    let leave2 = ti.on_leave(wid);
    assert_eq!(leave2.requests, vec![disable_req()]);
    let s_leave2 = ti.commit_serial();
    let deferred = ti.on_enter(wid, false, ImePurpose::Normal, None);
    assert!(deferred.requests.is_empty() && deferred.events.is_empty());
    let sync = ti.sync_for_window(true, false, ImePurpose::Normal, None);
    assert_eq!(sync.requests.len(), 1);
    assert!(sync.requests[0].enable && sync.requests[0].commit);
    assert_eq!(sync.events, vec![(wid, Ime::Enabled)]);
    let s_enter3 = ti.commit_serial();
    ti.on_commit_string(Some("stale_enter2".into()));
    assert!(ti.on_done(s_enter2).is_empty());
    ti.on_commit_string(Some("stale_leave2".into()));
    assert!(ti.on_done(s_leave2).is_empty());
    ti.on_commit_string(Some("việt".into()));
    assert_eq!(ti.on_done(s_enter3), vec![(wid, Ime::Commit("việt".into()))]);
}

#[test]
fn text_input_machine_leave_is_idempotent_when_disabled_or_unfocused() {
    let (w1, w2) = (WindowId(51), WindowId(52));
    let mut ti = WaylandTextInputMachine::new();

    let _ = ti.on_enter(w1, true, ImePurpose::Normal, None);
    let s1 = ti.commit_serial();

    // Leaving an unfocused window does not disturb w1 or bump commit_serial.
    let wrong_leave = ti.on_leave(w2);
    assert!(wrong_leave.requests.is_empty() && wrong_leave.events.is_empty());
    assert_eq!(ti.focused_window(), Some(w1));
    assert!(ti.is_enabled());
    assert_eq!(ti.commit_serial(), s1);

    // Explicit disable sends disable + commit once; subsequent leave and repeat leave are no-ops.
    let dis = ti.sync_for_window(false, false, ImePurpose::Normal, None);
    assert_eq!(dis.requests, vec![disable_req()]);
    assert_eq!(dis.events, vec![(w1, Ime::Disabled)]);
    let s_dis = ti.commit_serial();
    assert_eq!(s_dis, s1.wrapping_add(1));

    let leave_disabled = ti.on_leave(w1);
    assert!(leave_disabled.requests.is_empty() && leave_disabled.events.is_empty());
    assert_eq!(ti.focused_window(), None);
    assert_eq!(ti.commit_serial(), s_dis);

    let leave_again = ti.on_leave(w1);
    assert!(leave_again.requests.is_empty() && leave_again.events.is_empty());
    assert_eq!(ti.commit_serial(), s_dis);

    // Closing a focused window while Disabled emits no wire request and leaves serial unchanged.
    let _ = ti.on_enter(w1, false, ImePurpose::Normal, None);
    let close_disabled = ti.on_window_closed(w1);
    assert!(close_disabled.requests.is_empty() && close_disabled.events.is_empty());
    assert_eq!(ti.focused_window(), None);
    assert_eq!(ti.commit_serial(), s_dis);
}

#[test]
fn text_input_machine_missing_leave_enter_unknown_and_seat_removed() {
    let (w1, w2) = (WindowId(61), WindowId(62));
    let mut ti = WaylandTextInputMachine::new();

    // Cross-window enter without leave when next window has ime_allowed = false.
    let _ = ti.on_enter(w1, true, ImePurpose::Normal, None);
    ti.on_preedit_string(Some("a".into()), 0, 1);
    let _ = ti.on_done(ti.commit_serial());
    let s1 = ti.commit_serial();
    let switch_off = ti.on_enter(w2, false, ImePurpose::Normal, None);
    assert_eq!(switch_off.requests, vec![disable_req()]);
    assert_eq!(
        switch_off.events,
        vec![(w1, Ime::Preedit(String::new(), None)), (w1, Ime::Disabled)]
    );
    assert_eq!(ti.focused_window(), Some(w2));
    assert!(!ti.is_enabled());
    assert_eq!(ti.commit_serial(), s1.wrapping_add(1));

    // Cross-window enter without leave when next window has ime_allowed = true.
    let _ = ti.on_enter(w1, true, ImePurpose::Normal, None);
    let s2 = ti.commit_serial();
    let switch_on = ti.on_enter(w2, true, ImePurpose::Terminal, Some((1, 2, 3, 4)));
    assert_eq!(
        switch_on.requests,
        vec![
            disable_req(),
            WaylandTextInputRequests {
                enable: true,
                content_type: Some(ImePurpose::Terminal),
                cursor_rectangle: Some((1, 2, 3, 4)),
                commit: true,
                ..Default::default()
            },
        ]
    );
    assert_eq!(switch_on.events, vec![(w1, Ime::Disabled), (w2, Ime::Enabled)]);
    assert_eq!(ti.focused_window(), Some(w2));
    assert!(ti.is_enabled());
    assert_eq!(ti.commit_serial(), s2.wrapping_add(2));

    // Duplicate same-window enter without leave also resets on the wire and advances min_valid_serial.
    let s3 = ti.commit_serial();
    let dup = ti.on_enter(w2, true, ImePurpose::Terminal, None);
    assert_eq!(dup.requests.len(), 2);
    assert_eq!(dup.requests[0], disable_req());
    assert!(dup.requests[1].enable && dup.requests[1].commit);
    assert_eq!(dup.events, vec![(w2, Ime::Disabled), (w2, Ime::Enabled)]);
    assert_eq!(ti.commit_serial(), s3.wrapping_add(2));
    ti.on_commit_string(Some("stale_dup".into()));
    assert!(ti.on_done(s3).is_empty());

    // Entering an unknown surface disables on the wire and bumps commit_serial.
    ti.on_preedit_string(Some("x".into()), 0, 1);
    let _ = ti.on_done(ti.commit_serial());
    let s4 = ti.commit_serial();
    let unknown = ti.on_enter_unknown();
    assert_eq!(unknown.requests, vec![disable_req()]);
    assert_eq!(
        unknown.events,
        vec![(w2, Ime::Preedit(String::new(), None)), (w2, Ime::Disabled)]
    );
    assert_eq!(ti.focused_window(), None);
    assert!(!ti.is_enabled());
    assert_eq!(ti.commit_serial(), s4.wrapping_add(1));
    let unknown_again = ti.on_enter_unknown();
    assert!(unknown_again.requests.is_empty() && unknown_again.events.is_empty());
    assert_eq!(ti.commit_serial(), s4.wrapping_add(1));

    // Seat removal performs local-only cleanup with zero serial bump before proxy destruction.
    let _ = ti.on_enter(w1, true, ImePurpose::Normal, None);
    ti.on_preedit_string(Some("gone".into()), 0, 4);
    let _ = ti.on_done(ti.commit_serial());
    let s5 = ti.commit_serial();
    let removed = ti.on_seat_removed();
    assert_eq!(removed, vec![(w1, Ime::Preedit(String::new(), None)), (w1, Ime::Disabled)]);
    assert_eq!(ti.focused_window(), None);
    assert!(!ti.is_enabled());
    assert_eq!(ti.commit_serial(), s5);
    assert!(ti.on_seat_removed().is_empty());
    assert_eq!(ti.commit_serial(), s5);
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
