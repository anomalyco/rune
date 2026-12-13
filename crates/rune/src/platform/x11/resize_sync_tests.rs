use super::*;

const WM_PROTOCOLS: u32 = 100;
const WM_DELETE_WINDOW: u32 = 101;
const NET_WM_PING: u32 = 102;
const NET_WM_SYNC_REQUEST: u32 = 103;

#[test]
fn counter_value_64bit_lo_hi_roundtrips() {
    let cases = [
        (0i64, 0i32, 0u32),
        (1, 0, 1),
        (i64::from(u32::MAX), 0, u32::MAX),
        (1i64 << 32, 1, 0),
        ((1i64 << 32) | 0x8000_0001, 1, 0x8000_0001),
        (i64::MAX, i32::MAX, u32::MAX),
        (-1, -1, u32::MAX),
        (i64::MIN, i32::MIN, 0),
        (-0x1_0000_0000, -1, 0),
    ];
    for (raw, hi, lo) in cases {
        let v = SyncCounterValue::from_i64(raw);
        assert_eq!(v, SyncCounterValue { hi, lo }, "from_i64({raw:#x})");
        assert_eq!(v.to_i64(), raw, "to_i64({v:?})");
        assert_eq!(v.is_zero(), raw == 0);
    }
}

#[test]
fn parse_client_message_extracts_counter_and_handles_sign_extended_longs() {
    // 64-bit Xlib can sign-extend bit 31 of format-32 data.l entries into i64.
    let sign_extended_lo = 0xFFFF_FFFF_8000_0005_u64 as i64;
    let sign_extended_ts = 0xFFFF_FFFF_ABCD_1234_u64 as i64;
    let req = parse_sync_request_client_message(
        WM_PROTOCOLS,
        WM_PROTOCOLS,
        32,
        NET_WM_SYNC_REQUEST,
        [i64::from(NET_WM_SYNC_REQUEST), sign_extended_ts, sign_extended_lo, 2, 0],
    )
    .expect("valid _NET_WM_SYNC_REQUEST");

    assert_eq!(req.timestamp, 0xABCD_1234);
    assert_eq!(req.value, SyncCounterValue { hi: 2, lo: 0x8000_0005 });
    assert_eq!(req.value.to_i64(), (2i64 << 32) | 0x8000_0005);

    // lo == 0 with hi != 0 is a valid non-zero 64-bit value (e.g. 1 << 32).
    let carry = parse_sync_request_client_message(
        WM_PROTOCOLS,
        WM_PROTOCOLS,
        32,
        NET_WM_SYNC_REQUEST,
        [i64::from(NET_WM_SYNC_REQUEST), 123, 0, 1, 0],
    )
    .expect("lo == 0 with hi == 1 must be accepted");
    assert_eq!(carry.value, SyncCounterValue { hi: 1, lo: 0 });
    assert_eq!(carry.value.to_i64(), 1i64 << 32);

    // Non-zero data.l[4] is ignored safely in basic EWMH §6.2 mode.
    let with_extra = parse_sync_request_client_message(
        WM_PROTOCOLS,
        WM_PROTOCOLS,
        32,
        NET_WM_SYNC_REQUEST,
        [i64::from(NET_WM_SYNC_REQUEST), 456, 7, 0, 1],
    )
    .expect("basic mode accepts non-zero data.l[4]");
    assert_eq!(with_extra.value, SyncCounterValue { hi: 0, lo: 7 });
}

#[test]
fn parse_client_message_rejects_zero_and_non_sync_messages() {
    // Illegal EWMH §6.2 zero counter value.
    assert_eq!(
        parse_sync_request_client_message(
            WM_PROTOCOLS,
            WM_PROTOCOLS,
            32,
            NET_WM_SYNC_REQUEST,
            [i64::from(NET_WM_SYNC_REQUEST), 10, 0, 0, 0],
        ),
        None,
    );
    // Wrong message_type.
    assert_eq!(
        parse_sync_request_client_message(
            999,
            WM_PROTOCOLS,
            32,
            NET_WM_SYNC_REQUEST,
            [i64::from(NET_WM_SYNC_REQUEST), 10, 1, 0, 0],
        ),
        None,
    );
    // Wrong format (not 32).
    assert_eq!(
        parse_sync_request_client_message(
            WM_PROTOCOLS,
            WM_PROTOCOLS,
            8,
            NET_WM_SYNC_REQUEST,
            [i64::from(NET_WM_SYNC_REQUEST), 10, 1, 0, 0],
        ),
        None,
    );
    // Other WM_PROTOCOLS atoms (WM_DELETE_WINDOW, _NET_WM_PING).
    for other in [WM_DELETE_WINDOW, NET_WM_PING] {
        assert_eq!(
            parse_sync_request_client_message(
                WM_PROTOCOLS,
                WM_PROTOCOLS,
                32,
                NET_WM_SYNC_REQUEST,
                [i64::from(other), 10, 1, 0, 0],
            ),
            None,
        );
    }
}

#[test]
fn post_present_ack_updates_counter_once_after_configure_and_present() {
    let mut state = SyncState::Idle;
    let val = SyncCounterValue::from_i64(42);

    assert!(step(&mut state, SyncEvent::SyncRequest(val)).is_empty());
    assert_eq!(state, SyncState::PendingConfigure { value: val, waited_turn: false });

    assert!(step(&mut state, SyncEvent::ConfigureNotify).is_empty());
    assert_eq!(state, SyncState::ReadyToAck(val));

    // Presenting the resized frame immediately acknowledges the counter.
    let effects: Vec<_> = step(&mut state, SyncEvent::Presented).into_iter().collect();
    assert_eq!(effects, vec![SyncEffect::SetCounter(val)]);
    assert_eq!(state, SyncState::Idle);

    // End-of-turn safety net is now a no-op (no duplicate counter write).
    assert!(step(&mut state, SyncEvent::TurnFinished).is_empty());
    assert_eq!(state, SyncState::Idle);
}

#[test]
fn unrelated_present_before_configure_does_not_ack_prematurely() {
    let mut state = SyncState::Idle;
    let val = SyncCounterValue::from_i64(5);

    // Turn 1: ClientMessage arrived in socket read, ConfigureNotify still in flight.
    assert!(step(&mut state, SyncEvent::SyncRequest(val)).is_empty());
    // An unrelated animation frame presents at the OLD size: must NOT ack serial 5 yet!
    assert!(step(&mut state, SyncEvent::Presented).is_empty());
    assert_eq!(state, SyncState::PendingConfigure { value: val, waited_turn: false });
    // End of Turn 1 ages PendingConfigure without acking yet.
    assert!(step(&mut state, SyncEvent::TurnFinished).is_empty());
    assert_eq!(state, SyncState::PendingConfigure { value: val, waited_turn: true });

    // Turn 2: ConfigureNotify arrives -> resized frame presents -> acks serial 5!
    assert!(step(&mut state, SyncEvent::ConfigureNotify).is_empty());
    assert_eq!(state, SyncState::ReadyToAck(val));
    let effects: Vec<_> = step(&mut state, SyncEvent::Presented).into_iter().collect();
    assert_eq!(effects, vec![SyncEffect::SetCounter(val)]);
    assert_eq!(state, SyncState::Idle);
}

#[test]
fn coalesced_resizes_ack_latest_counter_and_handle_wm_restart() {
    let mut state = SyncState::Idle;
    let v1 = SyncCounterValue::from_i64(10);
    let v2 = SyncCounterValue::from_i64(11);

    assert!(step(&mut state, SyncEvent::SyncRequest(v1)).is_empty());
    assert!(step(&mut state, SyncEvent::ConfigureNotify).is_empty());
    assert!(step(&mut state, SyncEvent::SyncRequest(v2)).is_empty());
    assert!(step(&mut state, SyncEvent::ConfigureNotify).is_empty());

    let effects: Vec<_> = step(&mut state, SyncEvent::Presented).into_iter().collect();
    assert_eq!(effects, vec![SyncEffect::SetCounter(v2)]);
    assert_eq!(state, SyncState::Idle);

    // WM restart resets counter serial from 500 back to 1.
    let v_high = SyncCounterValue::from_i64(500);
    let v_restarted = SyncCounterValue::from_i64(1);
    assert!(step(&mut state, SyncEvent::SyncRequest(v_high)).is_empty());
    assert!(step(&mut state, SyncEvent::SyncRequest(v_restarted)).is_empty());
    assert!(step(&mut state, SyncEvent::ConfigureNotify).is_empty());
    let effects: Vec<_> = step(&mut state, SyncEvent::Presented).into_iter().collect();
    assert_eq!(effects, vec![SyncEffect::SetCounter(v_restarted)]);
}

#[test]
fn same_size_configure_skipped_frame_and_missing_configure_never_stall() {
    // 1. Same-size ConfigureNotify or occluded/minimized frame that did not present:
    //    TurnFinished safety net acks ReadyToAck at the end of the turn.
    let mut state = SyncState::Idle;
    let v3 = SyncCounterValue::from_i64(3);
    assert!(step(&mut state, SyncEvent::SyncRequest(v3)).is_empty());
    assert!(step(&mut state, SyncEvent::ConfigureNotify).is_empty());
    let effects: Vec<_> = step(&mut state, SyncEvent::TurnFinished).into_iter().collect();
    assert_eq!(effects, vec![SyncEffect::SetCounter(v3)]);
    assert_eq!(state, SyncState::Idle);

    // 2. Non-compliant WM sends _NET_WM_SYNC_REQUEST without a following ConfigureNotify:
    //    Turn 1 ages waited_turn; Turn 2 flushes it so the WM never freezes indefinitely.
    let v7 = SyncCounterValue::from_i64(7);
    assert!(step(&mut state, SyncEvent::SyncRequest(v7)).is_empty());
    assert!(step(&mut state, SyncEvent::TurnFinished).is_empty());
    let effects: Vec<_> = step(&mut state, SyncEvent::TurnFinished).into_iter().collect();
    assert_eq!(effects, vec![SyncEffect::SetCounter(v7)]);
    assert_eq!(state, SyncState::Idle);

    // 3. Idle events are no-ops.
    assert!(step(&mut state, SyncEvent::ConfigureNotify).is_empty());
    assert!(step(&mut state, SyncEvent::Presented).is_empty());
    assert!(step(&mut state, SyncEvent::TurnFinished).is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn vendored_winit_x11_resize_sync_wiring_and_patch_parity() {
    let read = |rel: &str| {
        std::fs::read_to_string(format!("{}/../../{rel}", env!("CARGO_MANIFEST_DIR")))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
    };

    let winit_cargo = read("vendor/winit/Cargo.toml");
    assert!(
        winit_cargo.contains("\"sync\","),
        "vendor/winit/Cargo.toml must enable x11rb's sync feature",
    );

    let atoms_rs = read("vendor/winit/src/platform_impl/linux/x11/atoms.rs");
    for needle in ["_NET_WM_SYNC_REQUEST,", "_NET_WM_SYNC_REQUEST_COUNTER,"] {
        assert!(atoms_rs.contains(needle), "atoms.rs must intern {needle}");
    }

    let xdisplay_rs = read("vendor/winit/src/platform_impl/linux/x11/xdisplay.rs");
    for needle in [
        "sync::X11_EXTENSION_NAME",
        "sync_initialize(3, 1)",
        "pub fn sync_supported(&self) -> bool",
    ] {
        assert!(xdisplay_rs.contains(needle), "xdisplay.rs must contain `{needle}`");
    }

    let window_rs = read("vendor/winit/src/platform_impl/linux/x11/window.rs");
    for needle in [
        "sync_create_counter(counter, sync::Int64 { hi: 0, lo: 0 })",
        "atoms[_NET_WM_SYNC_REQUEST_COUNTER]",
        "protocols.push(atoms[_NET_WM_SYNC_REQUEST])",
        "pub(crate) fn note_sync_request(&self, value: sync::Int64)",
        "pub(crate) fn note_sync_configure(&self)",
        "pub fn ack_sync_request(&self) -> bool",
        "pub(crate) fn finish_sync_turn(&self)",
        "xcb.sync_set_counter(counter, value)",
        "xcb.flush()",
        "pub(crate) fn destroy_sync_counter(&self)",
    ] {
        assert!(window_rs.contains(needle), "window.rs must contain `{needle}`");
    }

    let event_proc_rs = read("vendor/winit/src/platform_impl/linux/x11/event_processor.rs");
    for needle in [
        "xev.data.get_long(0) as xproto::Atom == wt.net_wm_sync_request",
        "if hi != 0 || lo != 0",
        "window.note_sync_request(x11rb::protocol::sync::Int64 { hi, lo })",
        "window.note_sync_configure();",
    ] {
        assert!(event_proc_rs.contains(needle), "event_processor.rs must contain `{needle}`");
    }

    let x11_mod_rs = read("vendor/winit/src/platform_impl/linux/x11/mod.rs");
    for needle in [
        "net_wm_sync_request: xproto::Atom",
        "self.finish_sync_turn();",
        "window.destroy_sync_counter();",
    ] {
        assert!(x11_mod_rs.contains(needle), "x11/mod.rs must contain `{needle}`");
    }

    let platform_x11_rs = read("vendor/winit/src/platform/x11.rs");
    assert!(
        platform_x11_rs.contains("fn ack_sync_request(&self) -> bool;"),
        "platform/x11.rs must expose WindowExtX11::ack_sync_request",
    );

    let patch = read("vendor/winit.patch");
    for needle in [
        "_NET_WM_SYNC_REQUEST_COUNTER",
        "sync_initialize(3, 1)",
        "sync_create_counter(counter, sync::Int64 { hi: 0, lo: 0 })",
        "fn ack_sync_request(&self) -> bool",
        "window.note_sync_configure();",
        "self.finish_sync_turn();",
        "window.destroy_sync_counter();",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves X11 resize sync",
        );
    }

    // Rune's X11 present paths (GPU window, CPU-first Linux window, X11 overlay) must ack right
    // after presenting.
    for path in [
        "crates/rune/src/window/host/render/submit.rs",
        "crates/rune/src/window/linux/cpu_frame.rs",
        "crates/rune/src/overlay/frame.rs",
    ] {
        let src = read(path);
        assert!(
            src.contains("crate::platform::x11::resize_sync::ack_after_present("),
            "{path} must acknowledge X11 _NET_WM_SYNC_REQUEST right after presenting",
        );
    }
}

#[test]
fn should_defer_surface_configure_requires_live_gpu_x11_surface() {
    for defer_x11 in [false, true] {
        for has_surface in [false, true] {
            for has_gpu in [false, true] {
                assert_eq!(
                    should_defer_surface_configure(defer_x11, has_surface, has_gpu),
                    defer_x11 && has_surface && has_gpu,
                    "defer_x11={defer_x11}, has_surface={has_surface}, has_gpu={has_gpu}",
                );
            }
        }
    }
}

#[test]
fn pending_surface_resize_coalesces_bursts_and_cancels_round_trips() {
    let configured = (1000, 650);
    let mut pending = PendingSurfaceResize::default();
    assert!(!pending.is_pending());
    assert_eq!(pending.effective(configured), configured);

    // Same-size event is a no-op and stays unpending.
    assert_eq!(pending.stage(configured, configured), (false, configured));
    assert!(!pending.is_pending());

    // Multi-event drag burst before RedrawRequested retains only the final size.
    assert_eq!(pending.stage(configured, (1012, 650)), (true, (1012, 650)));
    assert!(pending.is_pending());
    assert_eq!(pending.effective(configured), (1012, 650));

    // Duplicate size during the burst reports unchanged and keeps the pending target.
    assert_eq!(pending.stage(configured, (1012, 650)), (false, (1012, 650)));
    assert!(pending.is_pending());

    // Subsequent distinct sizes overwrite earlier unpresented intermediates.
    assert_eq!(pending.stage(configured, (1040, 680)), (true, (1040, 680)));
    assert_eq!(pending.stage(configured, (1120, 710)), (true, (1120, 710)));
    assert_eq!(pending.effective(configured), (1120, 710));

    // Returning to the already-configured size before acquire cancels the pending configure
    // while still signalling `changed == true` so the runtime viewport resets back to `configured`.
    assert_eq!(pending.stage(configured, configured), (true, configured));
    assert!(!pending.is_pending());
    assert_eq!(pending.effective(configured), configured);

    // Repeating `configured` afterwards is a no-op.
    assert_eq!(pending.stage(configured, configured), (false, configured));
    assert!(!pending.is_pending());
}

#[test]
fn pending_surface_resize_take_and_clear_reset_state() {
    let configured = (800, 600);
    let mut pending = PendingSurfaceResize::default();
    assert_eq!(pending.take(), None);

    assert_eq!(pending.stage(configured, (960, 720)), (true, (960, 720)));
    assert_eq!(pending.take(), Some((960, 720)));
    assert!(!pending.is_pending());
    assert_eq!(pending.take(), None);

    assert_eq!(pending.stage(configured, (1280, 720)), (true, (1280, 720)));
    pending.clear();
    assert!(!pending.is_pending());
    assert_eq!(pending.effective(configured), configured);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn x11_deferred_resize_and_roundtrip_wiring_stays_intact() {
    let read = |rel: &str| {
        std::fs::read_to_string(format!("{}/../../{rel}", env!("CARGO_MANIFEST_DIR")))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
    };

    let geometry_rs = read("crates/rune/src/window/host/events/window/geometry.rs");
    assert_eq!(
        geometry_rs.matches("l.resize_or_stage_surface(").count(),
        3,
        "on_moved, on_resized, and on_scale_factor_changed must route through Win::resize_or_stage_surface",
    );
    assert!(
        geometry_rs.contains("l.clear_pending_surface_resize();"),
        "zero-size on_resized must clear any staged X11 resize",
    );
    assert!(
        geometry_rs.contains("l.live_state_with_inner("),
        "on_resized must reuse the reported size via Win::live_state_with_inner to avoid XGetGeometry",
    );

    let draw_rs = read("crates/rune/src/window/host/draw.rs");
    assert!(
        draw_rs.contains("fn prepare_surface_for_acquire(&mut self)"),
        "draw.rs must expose WindowFrame::prepare_surface_for_acquire",
    );
    assert!(
        draw_rs.contains("l.take_pending_surface_resize()"),
        "prepare_surface_for_acquire must reconcile pending X11 resizes when live geometry reverted",
    );

    let quiet_rs = read("crates/rune/src/window/host/draw/quiet.rs");
    assert!(
        quiet_rs.contains("l.has_pending_surface_resize()"),
        "WindowFrame::check_unchanged must refuse to skip while an X11 resize is staged",
    );
    let frame_rs = read("crates/rune/src/window/host/draw/frame.rs");
    assert!(
        frame_rs.contains("self.prepare_surface_for_acquire()"),
        "WindowFrame::acquire must call prepare_surface_for_acquire before acquiring a drawable",
    );

    for path in [
        "crates/rune/src/window/host/create/surface.rs",
        "crates/rune/src/window/host/gpu_loss.rs",
    ] {
        let src = read(path);
        assert!(
            src.contains("w.clear_pending_surface_resize();"),
            "{path} must clear staged X11 resize state when replacing the window surface",
        );
    }

    let helpers_rs = read("crates/rune/src/window/helpers.rs");
    let sync_idx = helpers_rs
        .find("pub(crate) fn sync_screen_origin_core(")
        .unwrap_or_else(|| panic!("locate sync_screen_origin_core"));
    let sync_body = &helpers_rs[sync_idx..];
    let non_mac_idx = sync_body
        .find(r#"#[cfg(not(target_os = "macos"))]"#)
        .unwrap_or_else(|| panic!("locate non-macOS branch of sync_screen_origin_core"));
    let non_mac_end = sync_body[non_mac_idx..]
        .find("pub(crate) fn backing_scale(")
        .unwrap_or_else(|| panic!("locate end of sync_screen_origin_core"));
    let non_mac_branch = &sync_body[non_mac_idx..non_mac_idx + non_mac_end];
    assert_eq!(
        non_mac_branch.matches("inner_position()").count(),
        1,
        "sync_screen_origin_core must query window.inner_position() once on non-macOS hosts",
    );
    assert!(
        !non_mac_branch.contains("screen_origin(window)"),
        "sync_screen_origin_core must not re-query inner_position() via screen_origin(window)",
    );

    let wm_state_rs = read("crates/rune/src/platform/x11/wm_state.rs");
    assert!(
        wm_state_rs.contains("q.wm_state_atoms.get()"),
        "wm_state.rs must reuse cached EWMH/GTK atoms stored on X11Connection",
    );
}