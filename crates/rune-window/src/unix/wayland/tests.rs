//! Wayland backend unit tests covering cursor XCursor/SHM integration, `xdg_toplevel` WM
//! capabilities configure transitions, and `zwp_text_input_v3` protocol invariants.

use crate::dpi::{LogicalSize, PhysicalSize};
use crate::event::Ime;
use crate::platform::wayland::{
    WaylandTextInputMachine, WaylandTextInputRequests, pad_argb8888_buffer,
    plan_wayland_cursor_surface, rgba_to_padded_premultiplied_argb8888,
};
use crate::window::{ImePurpose, WaylandWmCapabilities, WindowId};

use super::cursor::parse_xcursor;
use super::shm::rgba_to_premultiplied_argb8888;
use super::logical_to_physical_rounded;
use super::window::configure::{
    ConfirmedConfigure, PendingConfigure, XdgDecorationMode, XdgSizeConstraintOp,
    XdgSizeConstraints, XdgWindowStates, accept_requested_inner_size, clamp_requested_inner_size,
    clamp_u32_to_xdg_i32,
    clamp_xdg_size, commit_pending_configure, evaluate_configure, normalize_xdg_min_max,
    opaque_region_rects, parse_wm_capabilities, plan_xdg_size_constraint_ops,
    resolve_configure_size, resolve_effective_corner_radius, resolve_has_server_decorations,
    resolve_resize_bounds, resolve_xdg_size_constraints, xdg_window_geometry,
};

fn build_synthetic_xcursor(width: u32, height: u32, xhot: u32, yhot: u32, fill: [u8; 4]) -> Vec<u8> {
    const IMAGE_TYPE: u32 = 0xfffd_0002;
    let header_len: u32 = 16;
    let chunk_pos: u32 = header_len + 12;
    let pixel_count = (width as usize) * (height as usize);
    let mut bytes = Vec::with_capacity((chunk_pos as usize) + 36 + pixel_count * 4);
    bytes.extend_from_slice(b"Xcur");
    bytes.extend_from_slice(&header_len.to_le_bytes());
    bytes.extend_from_slice(&0x0001_0000u32.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    // TOC entry: type, subtype (nominal size), position.
    bytes.extend_from_slice(&IMAGE_TYPE.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&chunk_pos.to_le_bytes());
    // Image chunk header (36 bytes).
    bytes.extend_from_slice(&36u32.to_le_bytes());
    bytes.extend_from_slice(&IMAGE_TYPE.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&xhot.to_le_bytes());
    bytes.extend_from_slice(&yhot.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for _ in 0..pixel_count {
        bytes.extend_from_slice(&fill);
    }
    bytes
}

#[test]
fn xcursor_parse_plan_and_pad_produces_valid_3x_and_2x_shm_buffers() {
    let raw_64 = build_synthetic_xcursor(64, 64, 12, 18, [0x10, 0x20, 0x30, 0xff]);
    let img = parse_xcursor(&raw_64, 72).expect("parse 64x64 XCursor");
    let plan = plan_wayland_cursor_surface(img.width, img.height, img.xhot, img.yhot, 3.0, 4, true, false);
    assert_eq!((plan.buffer_width, plan.buffer_height, plan.buffer_scale), (66, 66, 3));
    assert_eq!((plan.hotspot_x, plan.hotspot_y), (4, 6));
    assert_eq!(plan.viewport_destination, None);
    let padded = pad_argb8888_buffer(&img.argb, img.width, img.height, plan.buffer_width, plan.buffer_height);
    assert_eq!(padded.len(), 66 * 66 * 4);
    assert_eq!(&padded[0..4], &[0x10, 0x20, 0x30, 0xff]);
    assert_eq!(&padded[(63 * 66 + 63) * 4..(63 * 66 + 63) * 4 + 4], &[0x10, 0x20, 0x30, 0xff]);
    assert_eq!(&padded[(63 * 66 + 64) * 4..(63 * 66 + 64) * 4 + 4], &[0, 0, 0, 0]);
    assert_eq!(&padded[(65 * 66) * 4..(65 * 66) * 4 + 4], &[0, 0, 0, 0]);

    let raw_odd = build_synthetic_xcursor(19, 25, 5, 7, [0xaa, 0xbb, 0xcc, 0xff]);
    let odd = parse_xcursor(&raw_odd, 48).expect("parse 19x25 XCursor");
    let plan_odd = plan_wayland_cursor_surface(odd.width, odd.height, odd.xhot, odd.yhot, 2.0, 4, false, false);
    assert_eq!((plan_odd.buffer_width, plan_odd.buffer_height, plan_odd.buffer_scale), (20, 26, 2));
    assert_eq!((plan_odd.hotspot_x, plan_odd.hotspot_y), (2, 3));
}

#[test]
fn padded_custom_cursor_rgba_conversion_matches_shm_premultiplication() {
    let rgba = [
        255, 0, 0, 255,
        120, 200, 80, 128,
        10, 20, 30, 0,
        255, 255, 255, 64,
    ];
    let mut direct = vec![0u8; rgba.len()];
    rgba_to_premultiplied_argb8888(&rgba, &mut direct);
    let same_size = rgba_to_padded_premultiplied_argb8888(&rgba, 2, 2, 2, 2);
    assert_eq!(same_size, direct);

    let padded = rgba_to_padded_premultiplied_argb8888(&rgba, 2, 2, 3, 3);
    assert_eq!(padded.len(), 3 * 3 * 4);
    assert_eq!(&padded[0..8], &direct[0..8]);
    assert_eq!(&padded[8..12], &[0, 0, 0, 0]);
    assert_eq!(&padded[12..20], &direct[8..16]);
    assert_eq!(&padded[20..36], &[0; 16]);
}

#[test]
fn confirmed_configure_wm_state_and_evaluate_configure_track_has_capabilities() {
    let before = ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED,
        decoration_mode: XdgDecorationMode::Client,
        capabilities: WaylandWmCapabilities::empty(),
        has_capabilities: false,
    };
    let after_empty = ConfirmedConfigure {
        capabilities: parse_wm_capabilities(&[]),
        has_capabilities: true,
        ..before
    };

    // Before wm_capabilities arrives on v5+, capabilities must be None (not Some(empty)).
    assert_eq!(before.wm_state(5).capabilities, None);
    assert_eq!(before.wm_state(4).capabilities, None);
    // Once advertised as empty on v5+, capabilities is Some(empty); on v4 it stays None.
    assert_eq!(after_empty.wm_state(5).capabilities, Some(WaylandWmCapabilities::empty()));
    assert_eq!(after_empty.wm_state(4).capabilities, None);

    // Transition from has_capabilities false -> true with empty caps must trigger reconfigure.
    let sz = LogicalSize::new(640, 480);
    let transition = evaluate_configure(5, Some(before), after_empty, true, sz, sz);
    assert!(transition.resized);

    // Repeating the same confirmed empty capabilities does not spuriously mark resized.
    let steady = evaluate_configure(5, Some(after_empty), after_empty, true, sz, sz);
    assert!(!steady.resized);
}

#[test]
fn wayland_text_input_end_to_end_leave_disables_on_wire_and_refocuses() {
    let wid = WindowId(99);
    let mut ti = WaylandTextInputMachine::new();
    let disable = WaylandTextInputRequests { disable: true, commit: true, ..Default::default() };
    let enter = ti.on_enter(wid, true, ImePurpose::Normal, Some((8, 12, 2, 16)));
    assert_eq!(enter.requests.len(), 1);
    assert!(enter.requests[0].enable && enter.requests[0].commit);
    assert_eq!(enter.events, vec![(wid, Ime::Enabled)]);
    let s1 = ti.commit_serial();

    ti.on_preedit_string(Some("日本語".into()), 4, 1);
    assert_eq!(ti.on_done(s1), vec![(wid, Ime::Preedit("日本語".into(), Some((0, 3))))]);

    let leave = ti.on_leave(wid);
    assert_eq!(leave.requests, vec![disable]);
    assert_eq!(ti.commit_serial(), s1.wrapping_add(1));
    assert_eq!(
        leave.events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );

    let deferred = ti.on_enter(wid, false, ImePurpose::Normal, None);
    assert!(deferred.requests.is_empty() && deferred.events.is_empty());
    let synced = ti.sync_for_window(true, false, ImePurpose::Normal, Some((8, 12, 2, 16)));
    assert_eq!(synced.requests.len(), 1);
    assert!(synced.requests[0].enable && synced.requests[0].commit);
    assert_eq!(synced.events, vec![(wid, Ime::Enabled)]);
    assert_eq!(ti.commit_serial(), s1.wrapping_add(2));

    let closed = ti.on_window_closed(wid);
    assert_eq!(closed.requests, vec![disable]);
    assert_eq!(closed.events, vec![(wid, Ime::Disabled)]);
    assert_eq!(ti.commit_serial(), s1.wrapping_add(3));
    let direct = ti.on_enter(wid, true, ImePurpose::Normal, None);
    assert_eq!(direct.requests.len(), 1);
    assert!(direct.requests[0].enable && direct.requests[0].commit);
    assert_eq!(direct.events, vec![(wid, Ime::Enabled)]);
}

#[cfg(feature = "wayland-full")]
#[test]
fn wayland_content_type_private_sets_sensitive_data_without_hiding_text() {
    use rune_wayland::wp::text_input::zv3::client::zwp_text_input_v3::{ContentHint as H, ContentPurpose as P};
    use super::seat::text_input::content_type_for as ct;
    assert_eq!(ct(ImePurpose::Normal, false), (H::None, P::Normal));
    assert_eq!(ct(ImePurpose::Normal, true), (H::SensitiveData, P::Normal));
    assert_eq!(ct(ImePurpose::Terminal, true), (H::SensitiveData, P::Terminal));
    assert_eq!(ct(ImePurpose::Password, false), (H::HiddenText | H::SensitiveData, P::Password));
    assert_eq!(ct(ImePurpose::Password, true), (H::HiddenText | H::SensitiveData, P::Password));
}

#[test]
fn xdg_min_max_normalization_clamps_negatives_overflow_and_inverted_axes() {
    assert_eq!(
        normalize_xdg_min_max((-5, -1), (-3, 200)),
        XdgSizeConstraints { min: (0, 0), max: (0, 200) }
    );
    assert_eq!(
        normalize_xdg_min_max((i32::MIN, 500), (i32::MIN, 300)),
        XdgSizeConstraints { min: (0, 300), max: (0, 300) }
    );
    // Per-axis inversion: bounded X clamps min down to max; unbounded Y (max == 0) stays intact.
    assert_eq!(
        normalize_xdg_min_max((800, 600), (400, 0)),
        XdgSizeConstraints { min: (400, 600), max: (400, 0) }
    );
    assert_eq!(
        normalize_xdg_min_max((200, 900), (0, 350)),
        XdgSizeConstraints { min: (200, 350), max: (0, 350) }
    );

    // u32::MAX clamps to i32::MAX instead of wrapping negative.
    assert_eq!(clamp_u32_to_xdg_i32(u32::MAX), i32::MAX);
    assert_eq!(clamp_u32_to_xdg_i32(0), 0);
    assert_eq!(
        clamp_xdg_size(LogicalSize::new(0, u32::MAX)),
        LogicalSize::new(1, i32::MAX as u32)
    );
    assert_eq!(
        resolve_xdg_size_constraints(
            true,
            LogicalSize::new(800, 600),
            Some(LogicalSize::new(u32::MAX, 0)),
            Some(LogicalSize::new(u32::MAX, 0)),
        ),
        XdgSizeConstraints { min: (i32::MAX, 1), max: (i32::MAX, 0) }
    );
    // Missing bounds default to (1, 1) min and (0, 0) unbounded max when resizable.
    assert_eq!(
        resolve_xdg_size_constraints(true, LogicalSize::new(800, 600), None, None),
        XdgSizeConstraints { min: (1, 1), max: (0, 0) }
    );
    // Non-resizable pins both min and max to the clamped window size.
    assert_eq!(
        resolve_xdg_size_constraints(
            false,
            LogicalSize::new(0, u32::MAX),
            Some(LogicalSize::new(400, 300)),
            Some(LogicalSize::new(500, 400)),
        ),
        XdgSizeConstraints { min: (1, i32::MAX), max: (1, i32::MAX) }
    );
}

#[test]
fn xdg_size_constraint_planner_avoids_transient_invalid_intermediate_states() {
    let assert_valid = |state: XdgSizeConstraints| {
        assert!(state.min.0 >= 0 && state.min.1 >= 0);
        assert!(state.max.0 >= 0 && state.max.1 >= 0);
        assert!(state.max.0 == 0 || state.min.0 <= state.max.0, "invalid X: {state:?}");
        assert!(state.max.1 == 0 || state.min.1 <= state.max.1, "invalid Y: {state:?}");
    };
    let apply = |initial: XdgSizeConstraints, ops: &[XdgSizeConstraintOp]| {
        let mut cur = initial;
        for &op in ops {
            match op {
                XdgSizeConstraintOp::Min(w, h) => cur.min = (w, h),
                XdgSizeConstraintOp::Max(w, h) => cur.max = (w, h),
            }
            assert_valid(cur);
        }
        cur
    };

    // Initial creation starts from (0, 0) / (0, 0).
    let target = XdgSizeConstraints { min: (400, 300), max: (800, 600) };
    let (ops, count) = plan_xdg_size_constraint_ops(None, target);
    assert_eq!(
        &ops[..count],
        &[XdgSizeConstraintOp::Min(400, 300), XdgSizeConstraintOp::Max(800, 600)]
    );
    assert_eq!(apply(XdgSizeConstraints::default(), &ops[..count]), target);

    // No-op emits zero requests.
    let (_, noop_count) = plan_xdg_size_constraint_ops(Some(target), target);
    assert_eq!(noop_count, 0);

    // Shrinking sends min before max.
    let shrunk = XdgSizeConstraints { min: (200, 150), max: (300, 250) };
    let (ops, count) = plan_xdg_size_constraint_ops(Some(target), shrunk);
    assert_eq!(
        &ops[..count],
        &[XdgSizeConstraintOp::Min(200, 150), XdgSizeConstraintOp::Max(300, 250)]
    );
    assert_eq!(apply(target, &ops[..count]), shrunk);

    // Expanding sends max before min.
    let expanded = XdgSizeConstraints { min: (900, 700), max: (1000, 900) };
    let (ops, count) = plan_xdg_size_constraint_ops(Some(target), expanded);
    assert_eq!(
        &ops[..count],
        &[XdgSizeConstraintOp::Max(1000, 900), XdgSizeConstraintOp::Min(900, 700)]
    );
    assert_eq!(apply(target, &ops[..count]), expanded);

    // Opposite-direction conflict across X and Y clears max to (0, 0) first.
    let crossed = XdgSizeConstraints { min: (900, 150), max: (1000, 250) };
    let (ops, count) = plan_xdg_size_constraint_ops(Some(target), crossed);
    assert_eq!(
        &ops[..count],
        &[
            XdgSizeConstraintOp::Max(0, 0),
            XdgSizeConstraintOp::Min(900, 150),
            XdgSizeConstraintOp::Max(1000, 250),
        ]
    );
    assert_eq!(apply(target, &ops[..count]), crossed);

    // Exhaustive transition grid over bounded and unbounded axes.
    let samples = [
        XdgSizeConstraints { min: (0, 0), max: (0, 0) },
        XdgSizeConstraints { min: (1, 1), max: (0, 0) },
        XdgSizeConstraints { min: (200, 200), max: (300, 300) },
        XdgSizeConstraints { min: (400, 400), max: (800, 800) },
        XdgSizeConstraints { min: (900, 900), max: (1000, 0) },
        XdgSizeConstraints { min: (900, 100), max: (1000, 200) },
        XdgSizeConstraints { min: (100, 900), max: (0, 1000) },
        XdgSizeConstraints { min: (500, 500), max: (500, 500) },
    ];
    for prev in samples {
        for next in samples {
            let (ops, count) = plan_xdg_size_constraint_ops(Some(prev), next);
            assert_eq!(apply(prev, &ops[..count]), next);
        }
    }
}

#[test]
fn xdg_window_geometry_rejects_unconfigured_and_non_positive_sizes() {
    assert_eq!(xdg_window_geometry(false, 0, 0, 800, 600), None);
    assert_eq!(xdg_window_geometry(true, 0, 0, 0, 600), None);
    assert_eq!(xdg_window_geometry(true, 0, 0, 800, 0), None);
    assert_eq!(xdg_window_geometry(true, 0, 0, -1, 600), None);
    assert_eq!(xdg_window_geometry(true, 0, 0, 800, i32::MIN), None);
    assert_eq!(xdg_window_geometry(true, 0, 0, 1, 1), Some((0, 0, 1, 1)));
    assert_eq!(
        xdg_window_geometry(true, 4, 8, i32::MAX, i32::MAX),
        Some((4, 8, i32::MAX, i32::MAX))
    );
    // Opaque region computation does not overflow `2 * r` at `i32::MAX`.
    assert_eq!(opaque_region_rects(i32::MAX, i32::MAX, f32::MAX).1, 0);
}

#[test]
fn pending_configure_clears_new_size_across_cycles_and_obeys_compositor_axes() {
    let min = Some(LogicalSize::new(400, 300));
    let max = Some(LogicalSize::new(1280, 720));

    // Cycle 1: compositor configures 1000x650, consuming pending `new_size`.
    let mut pending = PendingConfigure {
        new_size: (Some(1000), Some(650)),
        suggested_bounds: Some((1200, 700)),
        states: XdgWindowStates::ACTIVATED,
        decoration_mode: XdgDecorationMode::Client,
        capabilities: WaylandWmCapabilities::empty(),
        has_capabilities: false,
    };
    let (c1, sz1, out1) = commit_pending_configure(
        6,
        &mut pending,
        None,
        true,
        LogicalSize::new(800, 600),
        LogicalSize::new(800, 600),
        min,
        max,
    );
    assert_eq!(sz1, LogicalSize::new(1000, 650));
    assert!(out1.resized);
    assert_eq!(pending.new_size, (None, None));
    assert_eq!(pending.suggested_bounds, Some((1200, 700)));

    // Client resizes locally to 640x480; Cycle 2 updates only decoration mode (no toplevel
    // configure). Stale 1000x650 must NOT be replayed.
    pending.decoration_mode = XdgDecorationMode::Server;
    let (c2, sz2, out2) = commit_pending_configure(
        6,
        &mut pending,
        Some(c1),
        true,
        LogicalSize::new(640, 480),
        LogicalSize::new(640, 480),
        min,
        max,
    );
    assert_eq!(sz2, LogicalSize::new(640, 480));
    assert!(out2.resized);
    assert_eq!(pending.new_size, (None, None));

    // Cycle 3: explicit (0, 0) (both `Some(0)` and `None`) falls back to client-chosen size clamped
    // to `suggested_bounds` and normalized `min`/`max`.
    pending.new_size = (Some(0), None);
    let (_, sz3, _) = commit_pending_configure(
        6,
        &mut pending,
        Some(c2),
        true,
        LogicalSize::new(1600, 200),
        LogicalSize::new(1600, 200),
        min,
        max,
    );
    assert_eq!(sz3, LogicalSize::new(1200, 300));
    assert_eq!(pending.new_size, (None, None));

    // Maximized/fullscreen/resizing/tiled configures with non-zero dimensions must be obeyed even
    // when outside client min/max (otherwise the compositor raises `invalid_surface_state`).
    for states in [
        XdgWindowStates::MAXIMIZED,
        XdgWindowStates::FULLSCREEN,
        XdgWindowStates::TILED_LEFT | XdgWindowStates::TILED_RIGHT,
        XdgWindowStates::RESIZING,
    ] {
        let cfg = PendingConfigure {
            new_size: (Some(1920), Some(1080)),
            suggested_bounds: Some((1200, 700)),
            states,
            ..PendingConfigure::default()
        };
        assert_eq!(
            resolve_configure_size(
                cfg,
                true,
                LogicalSize::new(800, 600),
                LogicalSize::new(800, 600),
                min,
                max,
            ),
            LogicalSize::new(1920, 1080),
            "must obey larger compositor axis for {states:?}"
        );
        let smaller = PendingConfigure { new_size: (Some(320), Some(200)), ..cfg };
        assert_eq!(
            resolve_configure_size(
                smaller,
                true,
                LogicalSize::new(800, 600),
                LogicalSize::new(800, 600),
                min,
                max,
            ),
            LogicalSize::new(320, 200),
            "must obey smaller compositor axis for {states:?}"
        );
    }

    // Confirmed maximized/fullscreen state predicate remains distinct from floating/tiled.
    assert!(ConfirmedConfigure { states: XdgWindowStates::MAXIMIZED, ..c2 }.is_maximized_or_fullscreen());
    assert!(ConfirmedConfigure { states: XdgWindowStates::FULLSCREEN, ..c2 }.is_maximized_or_fullscreen());
    assert!(!ConfirmedConfigure { states: XdgWindowStates::ACTIVATED, ..c2 }.is_maximized_or_fullscreen());
    assert!(!ConfirmedConfigure { states: XdgWindowStates::TILED_LEFT, ..c2 }.is_maximized_or_fullscreen());

    // Oversized compositor/client dimensions clamp to i32::MAX, never wrapping negative.
    let huge = PendingConfigure {
        new_size: (Some(u32::MAX), None),
        ..PendingConfigure::default()
    };
    assert_eq!(
        resolve_configure_size(
            huge,
            true,
            LogicalSize::new(800, u32::MAX),
            LogicalSize::new(800, u32::MAX),
            None,
            None,
        ),
        LogicalSize::new(i32::MAX as u32, i32::MAX as u32)
    );
    // Inverted min/max on a client-chosen configure clamps min down to max.
    let client_chosen = PendingConfigure::default();
    assert_eq!(
        resolve_configure_size(
            client_chosen,
            true,
            LogicalSize::new(600, 600),
            LogicalSize::new(600, 600),
            Some(LogicalSize::new(800, 200)),
            Some(LogicalSize::new(400, 0)),
        ),
        LogicalSize::new(400, 600)
    );
}

#[test]
fn sizeless_configure_preserves_compositor_mandated_geometry() {
    let min = Some(LogicalSize::new(400, 300));
    let max = Some(LogicalSize::new(1280, 720));

    // Maximized 1920x1080 with client max 1280x720 and smaller suggested_bounds.
    let mut pending = PendingConfigure {
        new_size: (Some(1920), Some(1080)),
        suggested_bounds: Some((1200, 700)),
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::MAXIMIZED,
        decoration_mode: XdgDecorationMode::Client,
        capabilities: WaylandWmCapabilities::empty(),
        has_capabilities: false,
    };
    let floating = LogicalSize::new(800, 600);
    let (c1, sz1, _) =
        commit_pending_configure(6, &mut pending, None, true, floating, floating, min, max);
    assert_eq!(sz1, LogicalSize::new(1920, 1080));
    assert_eq!(pending.new_size, (None, None));

    // Decoration-only configure (no new toplevel size) must preserve 1920x1080, not `floating`.
    pending.decoration_mode = XdgDecorationMode::Server;
    let (c2, sz2, _) =
        commit_pending_configure(6, &mut pending, Some(c1), true, sz1, floating, min, max);
    assert_eq!(sz2, LogicalSize::new(1920, 1080));

    // Capability-only configure (no new toplevel size) must also preserve 1920x1080.
    pending.capabilities = WaylandWmCapabilities::MAXIMIZE;
    pending.has_capabilities = true;
    let (c3, sz3, _) =
        commit_pending_configure(6, &mut pending, Some(c2), true, sz2, floating, min, max);
    assert_eq!(sz3, LogicalSize::new(1920, 1080));

    // Partial update while maximized updates the supplied axis and preserves the omitted axis.
    pending.new_size = (Some(2560), None);
    let (c4, sz4, _) =
        commit_pending_configure(6, &mut pending, Some(c3), true, sz3, floating, min, max);
    assert_eq!(sz4, LogicalSize::new(2560, 1080));

    // Fullscreen and tiled states preserve oversized confirmed geometry; resizing and maximized
    // preserve undersized confirmed geometry without expanding to client min or `floating`.
    for states in [XdgWindowStates::FULLSCREEN, XdgWindowStates::TILED_LEFT] {
        let cfg = PendingConfigure {
            states,
            suggested_bounds: Some((1200, 700)),
            ..PendingConfigure::default()
        };
        assert_eq!(
            resolve_configure_size(cfg, true, LogicalSize::new(1920, 1080), floating, min, max),
            LogicalSize::new(1920, 1080)
        );
    }
    for states in [XdgWindowStates::MAXIMIZED, XdgWindowStates::RESIZING] {
        let cfg = PendingConfigure { states, ..PendingConfigure::default() };
        assert_eq!(
            resolve_configure_size(cfg, true, LogicalSize::new(320, 200), floating, min, max),
            LogicalSize::new(320, 200)
        );
    }

    // Leaving maximized to floating with a size-less configure re-applies client max/bounds to an
    // oversized floating size.
    pending.states = XdgWindowStates::ACTIVATED;
    pending.suggested_bounds = None;
    let (_, sz5, _) = commit_pending_configure(
        6,
        &mut pending,
        Some(c4),
        true,
        LogicalSize::new(1920, 1080),
        LogicalSize::new(1920, 1080),
        min,
        max,
    );
    assert_eq!(sz5, LogicalSize::new(1280, 720));

    // Oversized/zero stored extents still clamp into 1..=i32::MAX when preserving.
    let max_cfg = PendingConfigure { states: XdgWindowStates::MAXIMIZED, ..PendingConfigure::default() };
    assert_eq!(
        resolve_configure_size(max_cfg, true, LogicalSize::new(u32::MAX, 0), floating, min, max),
        LogicalSize::new(i32::MAX as u32, 1)
    );
}

#[test]
fn request_inner_size_clamps_to_configured_bounds_during_resizing() {
    let resizing = Some(ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::RESIZING,
        ..ConfirmedConfigure::default()
    });
    let floating = Some(ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED,
        ..ConfirmedConfigure::default()
    });

    // Entering RESIZING with 1000x800 sets both ceilings.
    let b1 = resolve_resize_bounds(
        XdgWindowStates::RESIZING,
        (Some(1000), Some(800)),
        (None, None),
    );
    assert_eq!(b1, (Some(1000), Some(800)));
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(1200, 950), resizing, b1),
        LogicalSize::new(1000, 800)
    );
    // Smaller requests stay intact (e.g. cell/aspect snapping), and later requests up to the
    // compositor ceiling remain allowed.
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(640, 480), resizing, b1),
        LogicalSize::new(640, 480)
    );
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(950, 850), resizing, b1),
        LogicalSize::new(950, 800)
    );

    // Size-less configure during RESIZING preserves the active ceiling; a newer configure updates it.
    let b2 = resolve_resize_bounds(XdgWindowStates::RESIZING, (None, None), b1);
    assert_eq!(b2, (Some(1000), Some(800)));
    let b3 = resolve_resize_bounds(XdgWindowStates::RESIZING, (Some(700), Some(600)), b2);
    assert_eq!(b3, (Some(700), Some(600)));
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(900, 500), resizing, b3),
        LogicalSize::new(700, 500)
    );

    // Partial and zero/omitted bounds clamp only non-zero axes (plus 1..=i32::MAX).
    let partial = resolve_resize_bounds(XdgWindowStates::RESIZING, (Some(1000), None), (None, None));
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(1200, 900), resizing, partial),
        LogicalSize::new(1000, 900)
    );
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(1200, 900), resizing, (Some(0), None)),
        LogicalSize::new(1200, 900)
    );
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(u32::MAX, 0), resizing, (Some(u32::MAX), Some(800))),
        LogicalSize::new(i32::MAX as u32, 1)
    );

    // Exiting RESIZING clears the bounds so requests are no longer clamped.
    let cleared = resolve_resize_bounds(XdgWindowStates::ACTIVATED, (Some(700), Some(600)), b3);
    assert_eq!(cleared, (None, None));
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(1200, 950), floating, cleared),
        LogicalSize::new(1200, 950)
    );
    assert_eq!(
        clamp_requested_inner_size(LogicalSize::new(1200, 950), floating, b3),
        LogicalSize::new(1200, 950)
    );
}

#[test]
fn scale_factor_override_preserves_maximized_and_clamps_resizing() {
    let apply_override = |current: LogicalSize<u32>,
                          floating: LogicalSize<u32>,
                          override_phys: PhysicalSize<u32>,
                          scale: f64,
                          configured: bool,
                          last: Option<ConfirmedConfigure>,
                          resize_bounds: (Option<u32>, Option<u32>)| {
        let requested = override_phys.to_logical::<u32>(scale);
        let (floating_target, accepted) = accept_requested_inner_size(
            requested,
            configured,
            last,
            resize_bounds,
            true,
            None,
            None,
        );
        let (logical, next_floating) = match accepted {
            Some(sz) => (sz, floating_target),
            None => (current, floating),
        };
        (logical, next_floating, logical_to_physical_rounded(logical, scale))
    };

    let maximized = Some(ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::MAXIMIZED,
        ..ConfirmedConfigure::default()
    });
    let fullscreen = Some(ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::FULLSCREEN,
        ..ConfirmedConfigure::default()
    });
    let tiled = Some(ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::TILED_LEFT,
        ..ConfirmedConfigure::default()
    });
    let resizing = Some(ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::RESIZING,
        ..ConfirmedConfigure::default()
    });

    // Maximized, fullscreen, and tiled ignore conflicting scale-factor overrides once configured
    // without overwriting the latched floating size.
    for state in [maximized, fullscreen, tiled] {
        assert_eq!(
            apply_override(
                LogicalSize::new(1920, 1080),
                LogicalSize::new(720, 540),
                PhysicalSize::new(1600, 1200),
                2.0,
                true,
                state,
                (None, None),
            ),
            (LogicalSize::new(1920, 1080), LogicalSize::new(720, 540), PhysicalSize::new(3840, 2160))
        );
    }

    // RESIZING clamps override to configured bounds and reports matching physical size.
    assert_eq!(
        apply_override(
            LogicalSize::new(900, 700),
            LogicalSize::new(800, 600),
            PhysicalSize::new(2400, 1900),
            2.0,
            true,
            resizing,
            (Some(1000), Some(800)),
        ),
        (LogicalSize::new(1000, 800), LogicalSize::new(1200, 950), PhysicalSize::new(2000, 1600))
    );

    // Pre-initial-configure override still accepts and clamps into 1..=i32::MAX.
    assert_eq!(
        apply_override(
            LogicalSize::new(800, 600),
            LogicalSize::new(800, 600),
            PhysicalSize::new(u32::MAX, 0),
            1.0,
            false,
            maximized,
            (None, None),
        ),
        (
            LogicalSize::new(i32::MAX as u32, 1),
            LogicalSize::new(i32::MAX as u32, 1),
            PhysicalSize::new(i32::MAX as u32, 1),
        )
    );
}

#[test]
fn request_inner_size_rejects_tiled_maximized_fullscreen_and_latches_floating_size() {
    let min = Some(LogicalSize::new(400, 300));
    let max = Some(LogicalSize::new(1280, 900));
    let ls = LogicalSize::new;
    for states in [
        XdgWindowStates::MAXIMIZED,
        XdgWindowStates::FULLSCREEN,
        XdgWindowStates::TILED_LEFT,
        XdgWindowStates::TILED_RIGHT,
        XdgWindowStates::TILED_TOP,
        XdgWindowStates::TILED_BOTTOM,
        XdgWindowStates::TILED_LEFT | XdgWindowStates::TILED_RIGHT,
        XdgWindowStates::TILED_LEFT | XdgWindowStates::RESIZING,
    ] {
        let cfg = ConfirmedConfigure { states: XdgWindowStates::ACTIVATED | states, ..Default::default() };
        assert!(!cfg.is_floating(), "{states:?} must not be floating");
        assert_eq!(accept_requested_inner_size(ls(720, 540), true, Some(cfg), (None, None), true, min, max), (ls(720, 540), None));
        assert_eq!(accept_requested_inner_size(ls(200, 1400), true, Some(cfg), (None, None), true, min, max), (ls(400, 900), None));
    }

    // Returning to floating with omitted or zero axes restores the latched floating size.
    let max_cfg = ConfirmedConfigure { states: XdgWindowStates::ACTIVATED | XdgWindowStates::MAXIMIZED, ..Default::default() };
    let mut pending = PendingConfigure { states: XdgWindowStates::ACTIVATED, ..Default::default() };
    let (next, sz, out) = commit_pending_configure(6, &mut pending, Some(max_cfg), true, ls(1920, 1080), ls(720, 540), min, max);
    assert!(next.is_floating() && out.resized && sz == ls(720, 540));

    pending.new_size = (Some(0), Some(0));
    assert_eq!(commit_pending_configure(6, &mut pending, Some(max_cfg), true, ls(1920, 1080), ls(720, 540), min, max).1, ls(720, 540));

    // Partial floating configure supplies one axis and resolves the omitted axis from floating_size.
    pending.new_size = (Some(1000), None);
    assert_eq!(commit_pending_configure(6, &mut pending, Some(max_cfg), true, ls(1920, 1080), ls(720, 540), min, max).1, ls(1000, 540));

    // Fixed-size (`!resizable`) untiling restores its latched floating size, not tiled size.
    assert_eq!(commit_pending_configure(6, &mut pending, Some(max_cfg), false, ls(960, 1080), ls(640, 480), min, max).1, ls(640, 480));

    // Pre-initial-configure updates both floating target and accepted size without rejecting.
    assert_eq!(accept_requested_inner_size(ls(200, 1400), false, Some(max_cfg), (None, None), true, min, max), (ls(400, 900), Some(ls(400, 900))));
}

#[test]
fn floating_interactive_resizing_updates_floating_size_while_tiled_resizing_preserves_it() {
    let ls = LogicalSize::new;
    // Floating `ACTIVATED | RESIZING` updates `floating_size`; subsequent `(0, 0)` keeps it.
    let mut floating = ls(640, 640);
    let mut pending = PendingConfigure {
        new_size: (Some(900), Some(700)),
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::RESIZING,
        ..Default::default()
    };
    let (c1, sz1, _) = commit_pending_configure(6, &mut pending, None, true, floating, floating, None, None);
    assert!(c1.is_floating() && c1.states.preserves_omitted_size() && sz1 == ls(900, 700));
    if c1.is_floating() { floating = sz1; }
    assert_eq!(floating, ls(900, 700));
    assert_eq!(
        accept_requested_inner_size(ls(1200, 950), true, Some(c1), (Some(1000), Some(800)), true, None, None),
        (ls(1200, 950), Some(ls(1000, 800)))
    );
    pending.new_size = (Some(0), Some(0));
    pending.states = XdgWindowStates::ACTIVATED;
    assert_eq!(commit_pending_configure(6, &mut pending, Some(c1), true, sz1, floating, None, None).1, ls(900, 700));

    // Tiled `TILED_LEFT | RESIZING` leaves `floating_size` intact; subsequent `(0, 0)` restores it.
    let mut tiled_floating = ls(640, 640);
    let mut tiled_pending = PendingConfigure {
        new_size: (Some(900), Some(700)),
        states: XdgWindowStates::TILED_LEFT | XdgWindowStates::RESIZING,
        ..Default::default()
    };
    let (c3, sz3, _) = commit_pending_configure(6, &mut tiled_pending, None, true, tiled_floating, tiled_floating, None, None);
    assert!(!c3.is_floating() && sz3 == ls(900, 700));
    if c3.is_floating() { tiled_floating = sz3; }
    assert_eq!(tiled_floating, ls(640, 640));
    tiled_pending.new_size = (Some(0), Some(0));
    tiled_pending.states = XdgWindowStates::ACTIVATED;
    assert_eq!(commit_pending_configure(6, &mut tiled_pending, Some(c3), true, sz3, tiled_floating, None, None).1, ls(640, 640));
}

#[test]
fn request_inner_size_clamps_to_normalized_min_max_on_resizable_windows_and_allows_fixed_self_resize() {
    let ls = LogicalSize::new;
    let max_i32 = i32::MAX as u32;
    let floating = Some(ConfirmedConfigure { states: XdgWindowStates::ACTIVATED, ..Default::default() });
    let tiled = Some(ConfirmedConfigure { states: XdgWindowStates::ACTIVATED | XdgWindowStates::TILED_LEFT, ..Default::default() });
    let min = Some(ls(400, 300));
    let max_unbounded_h = Some(ls(1280, 0));

    // Resizable clamps to normalized (min, max) while treating max == 0 as unbounded.
    assert_eq!(accept_requested_inner_size(ls(200, 100), true, floating, (None, None), true, min, max_unbounded_h), (ls(400, 300), Some(ls(400, 300))));
    assert_eq!(accept_requested_inner_size(ls(2000, 5000), true, floating, (None, None), true, min, max_unbounded_h), (ls(1280, 5000), Some(ls(1280, 5000))));
    assert_eq!(accept_requested_inner_size(ls(0, u32::MAX), true, floating, (None, None), true, min, max_unbounded_h), (ls(400, max_i32), Some(ls(400, max_i32))));

    // Inverted bounds normalize by clamping min down to max.
    let (inv_min, inv_max) = (Some(ls(800, 500)), Some(ls(400, 300)));
    assert_eq!(accept_requested_inner_size(ls(600, 400), true, floating, (None, None), true, inv_min, inv_max), (ls(400, 300), Some(ls(400, 300))));
    assert_eq!(accept_requested_inner_size(ls(200, 200), true, floating, (None, None), true, inv_min, inv_max), (ls(400, 300), Some(ls(400, 300))));

    // Fixed-size (`!resizable`) allows self-resize outside min/max (only clamping 1..=i32::MAX).
    let max = Some(ls(1280, 720));
    assert_eq!(accept_requested_inner_size(ls(200, 150), true, floating, (None, None), false, min, max), (ls(200, 150), Some(ls(200, 150))));
    assert_eq!(accept_requested_inner_size(ls(1600, 900), true, floating, (None, None), false, min, max), (ls(1600, 900), Some(ls(1600, 900))));
    assert_eq!(accept_requested_inner_size(ls(0, u32::MAX), true, floating, (None, None), false, min, max), (ls(1, max_i32), Some(ls(1, max_i32))));
    assert_eq!(accept_requested_inner_size(ls(1600, 900), true, tiled, (None, None), false, min, max), (ls(1600, 900), None));
}

#[test]
fn fixed_size_rejected_resize_signals_constraint_resync_on_unmaximize_and_untile() {
    let ls = LogicalSize::new;
    let floating =
        ConfirmedConfigure { states: XdgWindowStates::ACTIVATED, ..Default::default() };
    let initial_sent = resolve_xdg_size_constraints(false, ls(640, 480), None, None);

    // Entering maximized/tiled keeps floating fixed-size constraints; a rejected resize latches
    // the new target, and returning to floating signals a resync (even when the latched target
    // matches the maximized size).
    for (state, state_size, requested) in [
        (XdgWindowStates::MAXIMIZED, ls(1920, 1080), ls(800, 500)),
        (XdgWindowStates::TILED_LEFT, ls(960, 1080), ls(720, 540)),
        (XdgWindowStates::MAXIMIZED, ls(1920, 1080), ls(1920, 1080)),
    ] {
        let mut pending = PendingConfigure {
            new_size: (Some(state_size.width), Some(state_size.height)),
            states: XdgWindowStates::ACTIVATED | state,
            ..Default::default()
        };
        let (non_float, cur, enter_out) = commit_pending_configure(
            6,
            &mut pending,
            Some(floating),
            false,
            ls(640, 480),
            ls(640, 480),
            None,
            None,
        );
        assert_eq!(cur, state_size);
        assert!(!enter_out.resync_size_constraints);

        let (latched, accepted) = accept_requested_inner_size(
            requested,
            true,
            Some(non_float),
            (None, None),
            false,
            None,
            None,
        );
        assert_eq!((latched, accepted), (requested, None));

        pending.new_size = (Some(0), Some(0));
        pending.states = XdgWindowStates::ACTIVATED;
        let (restored_cfg, restored, exit_out) = commit_pending_configure(
            6,
            &mut pending,
            Some(non_float),
            false,
            cur,
            latched,
            None,
            None,
        );
        assert!(restored_cfg.is_floating());
        assert_eq!(restored, requested);
        assert!(exit_out.resync_size_constraints);

        let next_constraints = resolve_xdg_size_constraints(false, restored, None, None);
        let (_, op_count) = plan_xdg_size_constraint_ops(Some(initial_sent), next_constraints);
        assert!(op_count > 0);
        assert_eq!(next_constraints.min, (requested.width as i32, requested.height as i32));
        assert_eq!(next_constraints.max, next_constraints.min);
    }

    // Steady floating fixed-size and resizable unmaximize configures do not signal a resync.
    let mut pending =
        PendingConfigure { states: XdgWindowStates::ACTIVATED, ..Default::default() };
    let (_, _, steady_out) = commit_pending_configure(
        6,
        &mut pending,
        Some(floating),
        false,
        ls(640, 480),
        ls(640, 480),
        None,
        None,
    );
    assert!(!steady_out.resync_size_constraints);

    let max_cfg = ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED | XdgWindowStates::MAXIMIZED,
        ..Default::default()
    };
    let (_, _, resizable_out) = commit_pending_configure(
        6,
        &mut pending,
        Some(max_cfg),
        true,
        ls(1920, 1080),
        ls(800, 600),
        None,
        None,
    );
    assert!(!resizable_out.resync_size_constraints);
}

#[test]
fn has_server_decorations_prefers_confirmed_configure_over_proxy_presence() {
    // Before the initial configure arrives, follow proxy presence gated on requested decorations.
    assert!(resolve_has_server_decorations(true, true, None));
    assert!(!resolve_has_server_decorations(true, false, None));
    assert!(!resolve_has_server_decorations(false, true, None));
    assert!(!resolve_has_server_decorations(false, false, None));

    // Once confirmed, the compositor's decoration_mode is authoritative even when
    // zxdg_decoration_manager_v1 is advertised (e.g. KWin with NoPlugin=true or COSMIC).
    let client = ConfirmedConfigure {
        decoration_mode: XdgDecorationMode::Client,
        ..Default::default()
    };
    let server = ConfirmedConfigure {
        decoration_mode: XdgDecorationMode::Server,
        ..Default::default()
    };
    for has_deco in [false, true] {
        for decorate in [false, true] {
            assert!(!resolve_has_server_decorations(has_deco, decorate, Some(client)));
            assert!(resolve_has_server_decorations(has_deco, decorate, Some(server)));
        }
    }

    // Live Server <-> Client configure transitions toggle the result and mark a resize.
    let sz = LogicalSize::new(800, 600);
    let mut pending = PendingConfigure {
        decoration_mode: XdgDecorationMode::Client,
        ..Default::default()
    };
    let (c_client, _, out1) =
        commit_pending_configure(6, &mut pending, Some(server), true, sz, sz, None, None);
    assert!(out1.resized);
    assert!(!resolve_has_server_decorations(true, true, Some(c_client)));

    pending.decoration_mode = XdgDecorationMode::Server;
    let (c_server, _, out2) =
        commit_pending_configure(6, &mut pending, Some(c_client), true, sz, sz, None, None);
    assert!(out2.resized);
    assert!(resolve_has_server_decorations(true, true, Some(c_server)));
}

#[test]
fn effective_corner_radius_distinguishes_explicit_zero_from_unset() {
    let client = ConfirmedConfigure { decoration_mode: XdgDecorationMode::Client, ..Default::default() };
    let server = ConfirmedConfigure { decoration_mode: XdgDecorationMode::Server, ..Default::default() };
    let max_client = ConfirmedConfigure { states: XdgWindowStates::MAXIMIZED, ..client };
    let tiled_client = ConfirmedConfigure { states: XdgWindowStates::TILED_LEFT, ..client };

    // Unset (`None`) keeps the 10.0 fallback only for decorated floating Client windows.
    assert_eq!(resolve_effective_corner_radius(None, true, Some(client)), 10.0);
    assert_eq!(resolve_effective_corner_radius(None, false, Some(client)), 0.0);
    assert_eq!(resolve_effective_corner_radius(None, true, Some(server)), 0.0);
    assert_eq!(resolve_effective_corner_radius(None, true, None), 0.0);

    // Explicit `Some(0.0)` stays square on decorated floating Client windows (e.g. Auto/Opaque).
    assert_eq!(resolve_effective_corner_radius(Some(0.0), true, Some(client)), 0.0);
    assert_eq!(resolve_effective_corner_radius(Some(12.0), true, Some(client)), 12.0);
    assert_eq!(resolve_effective_corner_radius(Some(12.0), true, None), 12.0);

    // Maximized and tiled surfaces always square to 0.0 regardless of explicit radius.
    for state in [max_client, tiled_client] {
        assert_eq!(resolve_effective_corner_radius(None, true, Some(state)), 0.0);
        assert_eq!(resolve_effective_corner_radius(Some(12.0), true, Some(state)), 0.0);
    }
}
