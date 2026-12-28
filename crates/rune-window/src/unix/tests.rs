//! Unit tests for Unix (Wayland + X11 + XKB + poll_loop) state machines and pure decoders.

use std::time::Duration;

use crate::keyboard::{Key, KeyLocation, NamedKey};
use crate::unix::poll_loop::{TimerQueue, WakePipe, duration_to_poll_ms, poll_fds};
use crate::unix::xkb::keymap::{keysym_location, keysym_to_key};

#[test]
fn xkb_maps_meta_keysyms_to_named_meta_with_sided_locations() {
    use rune_xkb::keysyms;
    assert_eq!(keysym_to_key(keysyms::Meta_L), Key::Named(NamedKey::Meta));
    assert_eq!(keysym_to_key(keysyms::Meta_R), Key::Named(NamedKey::Meta));
    assert_eq!(keysym_location(keysyms::Meta_L), KeyLocation::Left);
    assert_eq!(keysym_location(keysyms::Meta_R), KeyLocation::Right);
}

#[test]
fn wake_pipe_and_poll_fds_wake_and_drain() {
    let pipe = WakePipe::new().expect("create WakePipe");
    let dummy = WakePipe::new().expect("create dummy display pipe");

    let idle = poll_fds(dummy.read_fd(), pipe.read_fd(), None, Some(Duration::ZERO))
        .expect("poll idle");
    assert!(!idle.wake_readable);
    assert!(!idle.display_readable);

    pipe.wake();
    let woken = poll_fds(dummy.read_fd(), pipe.read_fd(), None, Some(Duration::from_millis(50)))
        .expect("poll woken");
    assert!(woken.wake_readable);

    pipe.drain();
    let after = poll_fds(dummy.read_fd(), pipe.read_fd(), None, Some(Duration::ZERO))
        .expect("poll after drain");
    assert!(!after.wake_readable);
}

#[test]
fn duration_to_poll_ms_rounds_up_and_saturates() {
    let max_ms = libc::c_int::MAX as u64;
    let cases = [
        (Duration::ZERO, 0),
        (Duration::from_nanos(1), 1),
        (Duration::from_nanos(999_999), 1),
        (Duration::from_millis(1), 1),
        (Duration::from_nanos(1_000_001), 2),
        (Duration::from_millis(5), 5),
        (Duration::from_micros(5_001), 6),
        (Duration::new(0, 999_999_999), 1_000),
        (Duration::from_micros(496_600), 497),
        (Duration::from_millis(max_ms), libc::c_int::MAX),
        (Duration::from_millis(max_ms) + Duration::from_nanos(1), libc::c_int::MAX),
        (Duration::from_secs(u64::MAX), libc::c_int::MAX),
        (Duration::MAX, libc::c_int::MAX),
    ];
    for (dur, expected) in cases {
        assert_eq!(duration_to_poll_ms(dur), expected, "dur={dur:?}");
    }
}

#[test]
fn poll_fds_fractional_timeout_does_not_wake_early() {
    let pipe = WakePipe::new().expect("create WakePipe");
    let dummy = WakePipe::new().expect("create dummy display pipe");
    let wait = Duration::from_micros(5_800);

    let t0 = rune_core::time::now();
    let ready = poll_fds(dummy.read_fd(), pipe.read_fd(), None, Some(wait))
        .expect("poll fractional timeout");
    let elapsed = rune_core::time::now().saturating_duration_since(t0);

    assert!(!ready.wake_readable);
    assert!(!ready.display_readable);
    assert!(elapsed >= wait, "poll_fds returned early: elapsed={elapsed:?}, wait={wait:?}");
}

#[test]
fn timer_queue_orders_cancels_and_pops_due() {
    let base = rune_core::time::now();
    let mut q = TimerQueue::default();
    let t2 = q.insert(base + Duration::from_millis(20));
    let t1 = q.insert(base + Duration::from_millis(10));
    let t3 = q.insert(base + Duration::from_millis(30));

    assert_eq!(q.next_deadline(), Some(base + Duration::from_millis(10)));
    q.cancel(t1);
    assert_eq!(q.next_deadline(), Some(base + Duration::from_millis(20)));

    let due = q.pop_due(base + Duration::from_millis(25));
    assert_eq!(due, vec![t2]);
    assert_eq!(q.next_deadline(), Some(base + Duration::from_millis(30)));

    let rest = q.pop_due(base + Duration::from_millis(40));
    assert_eq!(rest, vec![t3]);
    assert_eq!(q.next_deadline(), None);
}

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
mod wayland_tests {
    use rune_wayland::protocol::wl_pointer::AxisSource;

    use crate::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
    use crate::event::{MouseScrollDelta, MouseScrollSource, TouchPhase};
    use crate::unix::wayland::output::{remove_monitor, upsert_monitor};
    use crate::unix::wayland::seat::axis::{
        AxisFrame, PendingAxisFrame, translate_axis_frame, value120_to_lines,
    };
    #[cfg(feature = "wayland-full")]
    use crate::unix::wayland::seat::gestures::{
        PinchState, pinch_rotation_delta, pinch_scale_delta,
    };
    use crate::unix::wayland::state::should_mark_dispatched;
    use crate::unix::wayland::window::configure::{
        ActiveTouches, ConfirmedConfigure, XdgDecorationMode, XdgWindowStates, evaluate_configure,
        opaque_region_rects, parse_wm_capabilities, position_within_surface,
        suspended_occlusion_transition,
    };
    use crate::window::WaylandWmCapabilities;
    #[cfg(feature = "wayland-full")]
    use crate::window::WindowId;

    #[test]
    fn empty_sink_read_sets_dispatched_only_when_wake_flag_enabled() {
        assert!(!should_mark_dispatched(true, false, false, false));
        assert!(should_mark_dispatched(true, true, false, false));
        assert!(!should_mark_dispatched(false, true, false, false));
        assert!(should_mark_dispatched(true, false, true, false));
        assert!(should_mark_dispatched(true, false, false, true));
    }

    #[test]
    fn monitor_upsert_and_remove_deduplicate_sway_outputs() {
        let mut monitors = vec![58u32];
        upsert_monitor(&mut monitors, 58, |a, b| a == b);
        assert_eq!(monitors, vec![58]);
        assert!(remove_monitor(&mut monitors, &58, |a, b| a == b));
        assert!(monitors.is_empty());

        let mut dup = vec![58u32, 59, 58];
        upsert_monitor(&mut dup, 58, |a, b| a == b);
        assert_eq!(dup, vec![58, 59]);
    }

    #[test]
    fn active_touches_track_down_up_and_multitouch_serials() {
        let mut touches = ActiveTouches::default();
        assert_eq!(touches.latest(), None);

        touches.down(0, "seat0", 41);
        assert_eq!(touches.latest(), Some((&"seat0", 41)));

        touches.down(1, "seat0", 42);
        assert_eq!(touches.latest(), Some((&"seat0", 42)));
        touches.up(1, &"seat0");
        assert_eq!(touches.latest(), Some((&"seat0", 41)));

        touches.down(0, "seat0", 43);
        assert_eq!(touches.latest(), Some((&"seat0", 43)));
        touches.up(0, &"seat0");
        assert_eq!(touches.latest(), None);

        // Seat capability loss clears only that seat's active touches.
        touches.down(0, "seat0", 50);
        touches.down(1, "seat1", 51);
        touches.clear_seat(&"seat1");
        assert_eq!(touches.latest(), Some((&"seat0", 50)));
        touches.clear_seat(&"seat0");
        assert_eq!(touches.latest(), None);
    }

    #[cfg(feature = "wayland-full")]
    #[test]
    fn wayland_icon_center_pads_non_square_rgba_to_square_premultiplied_argb() {
        use crate::unix::wayland::icon::rgba_to_square_premultiplied_argb8888;
        // 4x2 opaque red icon -> 4x4 square with rows 0 and 3 transparent, rows 1..=2 opaque red.
        let mut rgba = Vec::new();
        for _ in 0..8 {
            rgba.extend_from_slice(&[255, 0, 0, 255]);
        }
        let (side, argb) = rgba_to_square_premultiplied_argb8888(&rgba, 4, 2).expect("square icon");
        assert_eq!(side, 4);
        assert_eq!(argb.len(), 4 * 4 * 4);
        // Top padding row (y = 0) is transparent
        assert_eq!(&argb[0..16], &[0u8; 16]);
        // Center row (y = 1, x = 0): little-endian ARGB8888 for opaque red = [0, 0, 255, 255]
        let row1_px0 = &argb[16..20];
        assert_eq!(row1_px0, &[0, 0, 255, 255]);
        // Bottom padding row (y = 3) is transparent
        assert_eq!(&argb[48..64], &[0u8; 16]);
    }

    #[test]
    fn pointer_warp_bounds_reject_outside_zero_and_non_finite() {
        let size = LogicalSize::new(640, 480);
        assert!(position_within_surface(LogicalPosition::new(0.0, 0.0), size));
        assert!(position_within_surface(LogicalPosition::new(639.99, 479.99), size));
        assert!(!position_within_surface(LogicalPosition::new(-0.01, 10.0), size));
        assert!(!position_within_surface(LogicalPosition::new(640.0, 10.0), size));
        assert!(!position_within_surface(LogicalPosition::new(f64::NAN, 10.0), size));
        assert!(!position_within_surface(LogicalPosition::new(0.0, 0.0), LogicalSize::new(0, 480)));
    }

    #[test]
    fn suspended_occlusion_transition_gates_on_v6_and_deduplicates() {
        let empty = XdgWindowStates::empty();
        let activated = XdgWindowStates::ACTIVATED;
        let suspended = XdgWindowStates::SUSPENDED;

        assert_eq!(suspended_occlusion_transition(6, None, empty), None);
        assert_eq!(suspended_occlusion_transition(6, None, suspended), Some(true));
        assert_eq!(suspended_occlusion_transition(6, Some(activated), suspended), Some(true));
        assert_eq!(suspended_occlusion_transition(6, Some(suspended), suspended), None);
        assert_eq!(suspended_occlusion_transition(6, Some(suspended), activated), Some(false));
        assert_eq!(suspended_occlusion_transition(5, None, suspended), None);
        assert_eq!(suspended_occlusion_transition(5, Some(empty), suspended), None);
    }

    #[test]
    fn configure_evaluation_and_opaque_region_cutouts() {
        let prev = ConfirmedConfigure {
            states: XdgWindowStates::ACTIVATED,
            decoration_mode: XdgDecorationMode::Client,
            capabilities: WaylandWmCapabilities::MAXIMIZE,
            has_capabilities: true,
        };
        let next = ConfirmedConfigure {
            states: XdgWindowStates::ACTIVATED | XdgWindowStates::SUSPENDED,
            ..prev
        };
        let sz = LogicalSize::new(800, 600);
        let outcome = evaluate_configure(6, Some(prev), next, true, sz, sz);
        assert!(!outcome.resized);
        assert_eq!(outcome.occluded, Some(true));

        let (rects, count) = opaque_region_rects(800, 600, 10.0);
        assert_eq!(count, 3);
        assert_eq!(rects[0], (10, 0, 780, 10));
        assert_eq!(rects[1], (0, 10, 800, 580));
        assert_eq!(rects[2], (10, 590, 780, 10));

        let (short_rects, short_count) = opaque_region_rects(800, 16, 10.0);
        assert_eq!(short_count, 1);
        assert_eq!(short_rects[0], (8, 0, 784, 16));

        let (narrow_rects, narrow_count) = opaque_region_rects(16, 600, 10.0);
        assert_eq!(narrow_count, 1);
        assert_eq!(narrow_rects[0], (0, 8, 16, 584));

        let (_, tiny_count) = opaque_region_rects(16, 16, 10.0);
        assert_eq!(tiny_count, 0);

        let (full_rects, full_count) = opaque_region_rects(800, 600, 0.0);
        assert_eq!(full_count, 1);
        assert_eq!(full_rects[0], (0, 0, i32::MAX, i32::MAX));

        let caps_bytes: Vec<u8> = [1u32, 2, 4].into_iter().flat_map(u32::to_le_bytes).collect();
        let caps = parse_wm_capabilities(&caps_bytes);
        assert!(caps.contains(WaylandWmCapabilities::WINDOW_MENU));
        assert!(caps.contains(WaylandWmCapabilities::MAXIMIZE));
        assert!(caps.contains(WaylandWmCapabilities::MINIMIZE));
        assert!(!caps.contains(WaylandWmCapabilities::FULLSCREEN));
    }

    #[cfg(feature = "wayland-full")]
    #[test]
    fn pinch_state_scale_and_ccw_rotation() {
        let mut prev = 1.0;
        let d1 = pinch_scale_delta(&mut prev, 1.5).unwrap();
        assert!((d1 - 0.5).abs() < 1e-12);
        assert!(pinch_scale_delta(&mut prev, 0.0).is_none());
        assert!(pinch_scale_delta(&mut prev, f64::NAN).is_none());
        assert_eq!(prev, 1.5);

        assert_eq!(pinch_rotation_delta(0.0), None);
        assert_eq!(pinch_rotation_delta(12.5), Some(-12.5));

        let mut st = PinchState::Active { window_id: WindowId(7), prev_scale: 1.5, rotated: true };
        assert_eq!(st.take_active(), Some((WindowId(7), true)));
        assert_eq!(st, PinchState::Idle);
    }

    #[test]
    fn translate_axis_frame_value120_and_finger_gain() {
        assert_eq!(value120_to_lines(120), -1.0);
        assert_eq!(value120_to_lines(-60), 0.5);

        let mut phase = TouchPhase::Ended;
        let wheel = PendingAxisFrame {
            horizontal: AxisFrame::default(),
            vertical: AxisFrame { absolute: 15.0, discrete: 0, value120: 60, stop: false },
            source: Some(AxisSource::Wheel),
        };
        let (delta, out_phase, source) = translate_axis_frame(wheel, 2.0, true, &mut phase).unwrap();
        assert_eq!(delta, MouseScrollDelta::LineDelta(0.0, -0.5));
        assert_eq!((out_phase, source), (TouchPhase::Moved, MouseScrollSource::Wheel));
        assert_eq!(phase, TouchPhase::Ended);

        let finger = PendingAxisFrame {
            horizontal: AxisFrame::default(),
            vertical: AxisFrame { absolute: 2.0, discrete: 0, value120: 0, stop: false },
            source: Some(AxisSource::Finger),
        };
        let (delta, out_phase, source) = translate_axis_frame(finger, 2.0, true, &mut phase).unwrap();
        // -2.0 * 2.5 * scale(2.0) = -10.0 physical px
        assert_eq!(delta, MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -10.0)));
        assert_eq!((out_phase, source), (TouchPhase::Started, MouseScrollSource::Touchpad));
        assert_eq!(phase, TouchPhase::Started);

        let stop = PendingAxisFrame {
            horizontal: AxisFrame::default(),
            vertical: AxisFrame { absolute: 0.0, discrete: 0, value120: 0, stop: true },
            source: Some(AxisSource::Finger),
        };
        let (_, end_phase, end_source) = translate_axis_frame(stop, 2.0, true, &mut phase).unwrap();
        assert_eq!((end_phase, end_source), (TouchPhase::Ended, MouseScrollSource::Touchpad));
        assert_eq!(phase, TouchPhase::Ended);
    }
}

#[cfg(feature = "x11")]
mod x11_tests {
    use std::path::PathBuf;

    use rune_x11::sync;
    use rune_x11::xinput::{NotifyDetail, NotifyMode};

    use crate::dpi::{LogicalSize, PhysicalSize, Size};
    use crate::unix::x11::dnd::{Dnd, DndDataParseError, DndState};
    use crate::unix::x11::hints::{DpiNormalHints, adjust_size_for_dpi, dpi_normal_hints};
    use crate::unix::x11::input::ignores_xinput2_focus;
    use crate::unix::x11::sync_counter::SyncRequestState;
    use crate::unix::x11::xsettings::{ParserError, SettingData, parse_xft_dpi, read_settings};

    #[test]
    fn sync_request_state_pairs_configure_acks_and_ages_safety_net() {
        let mut st = SyncRequestState::Idle;
        let v1 = sync::Int64 { hi: 0, lo: 42 };
        st.note_request(sync::Int64 { hi: 0, lo: 0 });
        assert_eq!(st, SyncRequestState::Idle);

        st.note_request(v1);
        assert!(st.take_post_present_ack().is_none());
        st.note_configure();
        let ack = st.take_post_present_ack().expect("post present ack");
        assert_eq!((ack.hi, ack.lo), (v1.hi, v1.lo));
        assert_eq!(st, SyncRequestState::Idle);

        // Unconfigured request ages 1 turn, then auto-acks on turn 2 so WM never stalls.
        let v2 = sync::Int64 { hi: 1, lo: 7 };
        st.note_request(v2);
        assert!(st.has_pending_configure());
        assert!(st.finish_turn().is_none());
        assert!(st.has_pending_configure());
        let ack2 = st.finish_turn().expect("turn 2 ack");
        assert_eq!((ack2.hi, ack2.lo), (v2.hi, v2.lo));
        assert_eq!(st, SyncRequestState::Idle);
    }

    #[test]
    fn dnd_parse_data_supports_localhost_comments_and_missing_fallback() {
        let payload = b"# comment\r\nfile://localhost/nonexistent/rune-dnd/a%20b.txt\nfile:///nonexistent/rune-dnd/c.txt\r\n\0";
        let parsed = Dnd::parse_data(payload).expect("valid URIs");
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/nonexistent/rune-dnd/a b.txt"),
                PathBuf::from("/nonexistent/rune-dnd/c.txt"),
            ]
        );
        use crate::platform::x11::X11DndAction;
        assert_eq!(Dnd::status_state(None), DndState::Accepted(X11DndAction::Private));
        assert_eq!(Dnd::finish_state(None), DndState::Rejected);
        assert_eq!(Dnd::finish_state(Some(&Ok(parsed))), DndState::Accepted(X11DndAction::Private));

        let mixed = b"https://example.com/a\r\nfile://remote/b\r\nfile:///nonexistent/ok.txt\r\n";
        assert_eq!(Dnd::parse_data(mixed).unwrap(), vec![PathBuf::from("/nonexistent/ok.txt")]);

        assert!(matches!(Dnd::parse_data(b""), Err(DndDataParseError::EmptyData)));
        assert!(matches!(
            Dnd::parse_data(b"https://example.com\r\n"),
            Err(DndDataParseError::UnexpectedProtocol(_))
        ));
        assert!(matches!(
            Dnd::parse_data(b"file://remote/a.txt\r\n"),
            Err(DndDataParseError::HostnameSpecified(_))
        ));
    }

    #[test]
    fn dpi_normal_hints_uses_absolute_scale_and_size_uses_relative_ratio() {
        let min = Some(Size::Logical(LogicalSize::new(400.0, 300.0)));
        let max = Some(Size::Logical(LogicalSize::new(1200.0, 900.0)));
        let inc = Some(Size::Logical(LogicalSize::new(10.0, 20.0)));
        let base = Some(Size::Logical(LogicalSize::new(100.0, 50.0)));

        assert_eq!(
            dpi_normal_hints(max, min, inc, base, 2.0),
            DpiNormalHints {
                max_size: Some((2400, 1800)),
                min_size: Some((800, 600)),
                size_increment: Some((20, 40)),
                base_size: Some((200, 100)),
            }
        );

        let phys = Some(Size::Physical(PhysicalSize::new(500, 400)));
        assert_eq!(dpi_normal_hints(None, phys, None, None, 2.0).min_size, Some((500, 400)));
        assert_eq!(adjust_size_for_dpi(1.5, 2.0, 1200, 900), (1600, 1200));
    }

    #[test]
    fn xinput2_focus_filter_ignores_grab_ungrab_and_pointer() {
        assert!(ignores_xinput2_focus(NotifyMode::GRAB, NotifyDetail::ANCESTOR));
        assert!(ignores_xinput2_focus(NotifyMode::UNGRAB, NotifyDetail::NONLINEAR));
        assert!(ignores_xinput2_focus(NotifyMode::PASSIVE_GRAB, NotifyDetail::ANCESTOR));
        assert!(ignores_xinput2_focus(NotifyMode::PASSIVE_UNGRAB, NotifyDetail::NONLINEAR));
        assert!(ignores_xinput2_focus(NotifyMode::NORMAL, NotifyDetail::POINTER));
        assert!(ignores_xinput2_focus(NotifyMode::WHILE_GRABBED, NotifyDetail::POINTER));

        assert!(!ignores_xinput2_focus(NotifyMode::NORMAL, NotifyDetail::ANCESTOR));
        assert!(!ignores_xinput2_focus(NotifyMode::WHILE_GRABBED, NotifyDetail::NONLINEAR));
    }

    #[test]
    fn xsettings_binary_parser_decodes_xft_dpi_and_strings() {
        assert!(matches!(read_settings(&[]), Err(ParserError::NoMoreBytes { .. })));

        // Little-endian XSettings payload with 2 entries: Xft/DPI = 144 * 1024 and Xft/RGBA = "rgb"
        let mut buf = Vec::new();
        buf.push(b'l');
        buf.extend_from_slice(&[0, 0, 0]); // pad
        buf.extend_from_slice(&1u32.to_le_bytes()); // serial
        buf.extend_from_slice(&2i32.to_le_bytes()); // count

        // Entry 1: Integer "Xft/DPI" (len 7 -> 1 byte pad)
        buf.extend_from_slice(&[0u8, 0u8]);
        buf.extend_from_slice(&7u16.to_le_bytes());
        buf.extend_from_slice(b"Xft/DPI");
        buf.push(0); // pad to 4
        buf.extend_from_slice(&0u32.to_le_bytes()); // serial
        buf.extend_from_slice(&(144 * 1024i32).to_le_bytes());

        // Entry 2: String "Xft/RGBA" (len 8 -> 0 pad) = "rgb" (len 3 -> 1 pad)
        buf.extend_from_slice(&[1u8, 0u8]);
        buf.extend_from_slice(&8u16.to_le_bytes());
        buf.extend_from_slice(b"Xft/RGBA");
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&3u32.to_le_bytes());
        buf.extend_from_slice(b"rgb");
        buf.push(0);

        let settings = read_settings(&buf).expect("parse xsettings");
        assert_eq!(settings.len(), 2);
        assert_eq!(settings[0].data, SettingData::Integer(144 * 1024));
        assert_eq!(settings[1].data, SettingData::String(b"rgb"));
        assert_eq!(parse_xft_dpi(&buf).expect("dpi"), Some(144.0));
    }
}
#[test]
#[allow(unsafe_code)]
fn xkb_read_utf8_snprintf_handles_empty_error_stack_boundary_heap_and_invalid_utf8() {
    use std::ffi::{c_char, c_int};
    use crate::unix::xkb::read_utf8_snprintf;

    let sim = |src: &'static [u8]| {
        move |dst: *mut c_char, cap: usize| -> c_int {
            if cap > 0 && !dst.is_null() {
                let copy = src.len().min(cap - 1);
                // SAFETY: `dst` has `cap` writable bytes provided by `read_utf8_snprintf`.
                unsafe {
                    std::ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), copy);
                    *dst.cast::<u8>().add(copy) = 0;
                }
            }
            src.len() as c_int
        }
    };

    assert_eq!(read_utf8_snprintf(|_, _| 0), None);
    assert_eq!(read_utf8_snprintf(|_, _| -1), None);
    assert_eq!(read_utf8_snprintf(sim("á".as_bytes())), Some("á".into()));

    let exact_63 = "a".repeat(63).into_boxed_str();
    let exact_63_bytes: &'static [u8] = Box::leak(exact_63).as_bytes();
    assert_eq!(read_utf8_snprintf(sim(exact_63_bytes)), Some("a".repeat(63)));

    let boundary_64 = "b".repeat(64).into_boxed_str();
    let boundary_64_bytes: &'static [u8] = Box::leak(boundary_64).as_bytes();
    assert_eq!(read_utf8_snprintf(sim(boundary_64_bytes)), Some("b".repeat(64)));

    let long_128 = "é".repeat(64).into_boxed_str();
    let long_128_bytes: &'static [u8] = Box::leak(long_128).as_bytes();
    assert_eq!(read_utf8_snprintf(sim(long_128_bytes)), Some("é".repeat(64)));

    assert_eq!(read_utf8_snprintf(sim(&[0xff, 0xfe])), None);
}

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
#[test]
fn wayland_serial_tracker_records_press_popup_and_input_serials() {
    use crate::platform::wayland::{WaylandCapturedSerial, WaylandSerialKind};
    use crate::unix::wayland::seat::serial::WaylandSerialTracker;

    let mut tracker = WaylandSerialTracker::default();
    tracker.on_seat_added(1);
    tracker.on_pointer_enter(1, 10);
    tracker.on_pointer_button(1, 100, true);
    tracker.on_pointer_button(1, 101, false);

    assert_eq!(
        tracker.latest_press(10),
        Some(WaylandCapturedSerial {
            seat: 1,
            serial: 100,
            kind: WaylandSerialKind::Pointer,
            source_surface: Some(10),
        }),
    );
    assert_eq!(
        tracker.latest_input(),
        Some(WaylandCapturedSerial {
            seat: 1,
            serial: 101,
            kind: WaylandSerialKind::Pointer,
            source_surface: Some(10),
        }),
    );

    tracker.on_keyboard_enter(1, 20);
    tracker.on_keyboard_key(1, 200, true);
    assert_eq!(
        tracker.latest_popup_grab(20),
        Some(WaylandCapturedSerial {
            seat: 1,
            serial: 200,
            kind: WaylandSerialKind::Keyboard,
            source_surface: Some(20),
        }),
    );
    tracker.on_surface_destroyed(20);
    assert_eq!(tracker.latest_popup_grab(20), None);
}
#[cfg(any(feature = "wayland", feature = "wayland-core"))]
#[test]
fn wayland_output_snapshot_stages_until_done_and_commits_v1_immediately() {
    use crate::unix::wayland::output::OutputSnapshotState;

    // wl_output v4 + zxdg_output_v1: partial updates stay staged until wl_output::done.
    let mut out_a = OutputSnapshotState::new(10, 4, true);
    assert_eq!(out_a.committed(), None);
    assert!(!out_a.on_geometry(100, 200, 1));
    assert!(!out_a.on_current_mode(2560, 1440, 60_000));
    assert!(!out_a.on_scale(2));
    assert_eq!(out_a.committed(), None, "partial updates must stay hidden before done");

    out_a.on_logical_position(50, 100);
    out_a.on_logical_size(1280, 720);
    assert_eq!(out_a.committed(), None, "xdg_output fields must stay hidden before done");

    // wl_output::done commits atomically (xdg-output v3 path without zxdg_output_v1::done).
    assert!(out_a.on_wl_done());
    let snap = out_a.committed().expect("committed after wl_output::done");
    assert_eq!(snap.global_name, 10);
    assert_eq!(snap.physical_position, (100, 200));
    assert_eq!(snap.physical_size, (2560, 1440));
    assert_eq!(snap.logical_position, Some((50, 100)));
    assert_eq!(snap.logical_size, Some((1280, 720)));
    assert_eq!(snap.scale_factor, 2);
    assert_eq!(snap.transform, 1);
    assert_eq!(snap.refresh_millihertz, 60_000);

    // Subsequent partial mutation does NOT leak into committed snapshot until next done!
    assert!(!out_a.on_current_mode(3840, 2160, 120_000));
    assert_eq!(out_a.committed().unwrap().physical_size, (2560, 1440));
    assert!(out_a.on_wl_done());
    assert_eq!(out_a.committed().unwrap().physical_size, (3840, 2160));

    // wl_output v1 without zxdg_output_v1 never sends done: commits immediately.
    let mut out_v1 = OutputSnapshotState::new(11, 1, false);
    assert!(out_v1.on_geometry(0, 0, 0));
    assert!(out_v1.on_current_mode(1920, 1080, 60_000));
    assert_eq!(out_v1.committed().unwrap().physical_size, (1920, 1080));
}

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
#[test]
fn wayland_set_parent_rejects_cross_display_and_self_parent() {
    use crate::unix::wayland::window::can_set_wayland_parent;
    use crate::window::WindowId;

    let child = WindowId(1);
    let parent = WindowId(2);
    assert!(can_set_wayland_parent(0x1000, child, 0x1000, parent));
    assert!(!can_set_wayland_parent(0x1000, child, 0x2000, parent), "cross-display must be rejected");
    assert!(!can_set_wayland_parent(0x1000, child, 0x1000, child), "self-parent must be rejected");
    assert!(!can_set_wayland_parent(0, child, 0, parent), "null display must be rejected");
}

#[test]
fn event_sink_coalesces_92_configure_burst_preserving_interleaved_events_and_slot() {
    use crate::dpi::{PhysicalPosition, PhysicalSize};
    use crate::event::{DeviceId, WindowEvent};
    use crate::unix::{EventSink, QueuedEvent};
    use crate::window::WindowId;

    let mut sink = EventSink::new();
    let win = WindowId(1);
    for i in 1u32..=92 {
        sink.push_window_event(
            WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(f64::from(i), f64::from(i) * 2.0),
                time: None,
            },
            win,
        );
        if i == 1 {
            sink.push_window_event(WindowEvent::Occluded(false), win);
        }
        sink.push_resized_coalesced(PhysicalSize::new(800 + i, 600 + i), win);
    }
    sink.push_window_event(
        WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(999.0, 999.0),
            time: None,
        },
        win,
    );

    let drained: Vec<QueuedEvent> = sink.drain().collect();
    assert_eq!(drained.len(), 95);
    assert!(matches!(
        &drained[1],
        QueuedEvent::Window { window_id, event: WindowEvent::Occluded(false) } if *window_id == win
    ));

    let resize_positions: Vec<(usize, PhysicalSize<u32>)> = drained
        .iter()
        .enumerate()
        .filter_map(|(idx, ev)| match ev {
            QueuedEvent::Window { window_id, event: WindowEvent::Resized(sz) }
                if *window_id == win =>
            {
                Some((idx, *sz))
            }
            _ => None,
        })
        .collect();
    assert_eq!(resize_positions, vec![(93, PhysicalSize::new(892, 692))]);

    let cursor_xs: Vec<f64> = drained
        .iter()
        .filter_map(|ev| match ev {
            QueuedEvent::Window {
                window_id,
                event: WindowEvent::CursorMoved { position, .. },
            } if *window_id == win => Some(position.x),
            _ => None,
        })
        .collect();
    let mut expected_xs: Vec<f64> = (1u32..=92).map(f64::from).collect();
    expected_xs.push(999.0);
    assert_eq!(cursor_xs, expected_xs);
}

#[test]
fn event_sink_resize_coalescing_isolates_windows_and_respects_barriers_and_round_trips() {
    use crate::dpi::PhysicalSize;
    use crate::event::WindowEvent;
    use crate::unix::{EventSink, QueuedEvent};
    use crate::window::WindowId;

    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let a = PhysicalSize::new(640, 480);
    let b = PhysicalSize::new(800, 600);
    let c = PhysicalSize::new(1024, 768);
    let d = PhysicalSize::new(1280, 720);

    // Multi-window isolation (including cross-window barriers).
    let mut sink = EventSink::new();
    sink.push_resized_coalesced(a, w1);
    sink.push_resized_coalesced(b, w2);
    sink.push_scale_factor_changed(w2, 2.0, c);
    sink.push_resized_coalesced(c, w1);
    sink.push_resized_coalesced(d, w2);
    let drained: Vec<QueuedEvent> = sink.drain().collect();
    assert_eq!(drained.len(), 4);
    assert!(matches!(
        &drained[0],
        QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
            if *window_id == w2 && *s == b
    ));
    assert!(matches!(
        &drained[1],
        QueuedEvent::ScaleFactorChanged { window_id, .. } if *window_id == w2
    ));
    assert!(matches!(
        &drained[2],
        QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
            if *window_id == w1 && *s == c
    ));
    assert!(matches!(
        &drained[3],
        QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
            if *window_id == w2 && *s == d
    ));

    // ScaleFactorChanged barrier: [A, B, ScaleFactorChanged, C, D] -> [B, ScaleFactorChanged, D].
    sink.push_resized_coalesced(a, w1);
    sink.push_resized_coalesced(b, w1);
    sink.push_scale_factor_changed(w1, 1.5, b);
    sink.push_resized_coalesced(c, w1);
    sink.push_resized_coalesced(d, w1);
    let drained: Vec<QueuedEvent> = sink.drain().collect();
    assert_eq!(drained.len(), 3);
    assert!(matches!(
        &drained[0],
        QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
            if *window_id == w1 && *s == b
    ));
    assert!(matches!(
        &drained[1],
        QueuedEvent::ScaleFactorChanged { window_id, .. } if *window_id == w1
    ));
    assert!(matches!(
        &drained[2],
        QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
            if *window_id == w1 && *s == d
    ));

    // CloseRequested and Destroyed barriers stop coalescing for the same window.
    for barrier in [WindowEvent::CloseRequested, WindowEvent::Destroyed] {
        sink.push_resized_coalesced(a, w1);
        sink.push_resized_coalesced(b, w1);
        sink.push_window_event(barrier.clone(), w1);
        sink.push_resized_coalesced(c, w1);
        sink.push_resized_coalesced(d, w1);
        let drained: Vec<QueuedEvent> = sink.drain().collect();
        assert_eq!(drained.len(), 3);
        assert!(matches!(
            &drained[0],
            QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
                if *window_id == w1 && *s == b
        ));
        assert!(matches!(
            &drained[1],
            QueuedEvent::Window { window_id, event } if *window_id == w1 && *event == barrier
        ));
        assert!(matches!(
            &drained[2],
            QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
                if *window_id == w1 && *s == d
        ));
    }

    // Round-trip [Resized(B), Resized(A)] coalesces to [Resized(A)].
    sink.push_resized_coalesced(b, w1);
    sink.push_resized_coalesced(a, w1);
    let drained: Vec<QueuedEvent> = sink.drain().collect();
    assert_eq!(drained.len(), 1);
    assert!(matches!(
        &drained[0],
        QueuedEvent::Window { window_id, event: WindowEvent::Resized(s) }
            if *window_id == w1 && *s == a
    ));
}

#[test]
fn xcursor_rejects_out_of_bounds_hotspot_and_bounds_cache_entries_and_bytes() {
    use std::sync::Arc;
    use crate::cursor::CursorIcon;
    use super::xcursor::{BoundedXCursorCache, XCursorImage, parse_xcursor};

    // Build minimal valid 1x1 XCursor binary, then verify xhot >= width is rejected.
    let make_xcur = |w: u32, h: u32, xhot: u32, yhot: u32| -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"Xcur");
        out.extend_from_slice(&16u32.to_le_bytes()); // header len
        out.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // version
        out.extend_from_slice(&1u32.to_le_bytes()); // ntoc
        // TOC entry (12 bytes): type, subtype (size), position (16 + 12 = 28)
        out.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&28u32.to_le_bytes());
        // Image chunk header (36 bytes)
        out.extend_from_slice(&36u32.to_le_bytes());
        out.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&xhot.to_le_bytes());
        out.extend_from_slice(&yhot.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // delay
        out.resize(out.len() + (w * h * 4) as usize, 0xff);
        out
    };
    assert!(parse_xcursor(&make_xcur(4, 4, 3, 3), 4).is_some());
    assert!(parse_xcursor(&make_xcur(4, 4, 4, 0), 4).is_none());
    assert!(parse_xcursor(&make_xcur(4, 4, 0, 4), 4).is_none());

    // Bounded cache enforces both max_entries and max_bytes with FIFO eviction.
    let img = |bytes: usize| {
        Some(Arc::new(XCursorImage {
            width: 1,
            height: 1,
            xhot: 0,
            yhot: 0,
            argb: vec![0u8; bytes],
        }))
    };
    let mut cache = BoundedXCursorCache::new(2, 100);
    cache.insert((CursorIcon::Default, 24), img(40));
    cache.insert((CursorIcon::Pointer, 24), img(40));
    assert_eq!((cache.len(), cache.total_bytes()), (2, 80));
    cache.insert((CursorIcon::Text, 24), img(40));
    assert_eq!((cache.len(), cache.total_bytes()), (2, 80));
    assert!(cache.get(&(CursorIcon::Default, 24)).is_none());
    assert!(cache.get(&(CursorIcon::Text, 24)).is_some());
    // Single entry exceeding max_bytes is skipped rather than overflowing budget.
    cache.insert((CursorIcon::Wait, 24), img(120));
    assert_eq!((cache.len(), cache.total_bytes()), (2, 80));
}
