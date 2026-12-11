use std::cell::RefCell;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_3};
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::el::PointerTelemetry;
use crate::runtime::PointerTarget;
use crate::{Cursor, Cx, El, Env, PointerEvent, PointerKind, Runtime, TouchPhase, col, el};

use super::hover::*;
use super::lifecycle::EventPump;
use super::machine::{self, Effect, Event, State};

fn collect(state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(state, event).into_iter().collect()
}

fn attached_state() -> State {
    let mut s = State::default();
    let fx = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (820.0, 1180.0),
            scale: 2.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert!(!fx.is_empty());
    s
}

#[test]
fn gesture_state_maps_began_changed_to_move_and_ended_cancelled_to_leave() {
    assert_eq!(gesture_action_from_raw(UI_GESTURE_STATE_POSSIBLE), None);
    assert_eq!(
        gesture_action_from_raw(UI_GESTURE_STATE_BEGAN),
        Some(HoverGestureAction::Move)
    );
    assert_eq!(
        gesture_action_from_raw(UI_GESTURE_STATE_CHANGED),
        Some(HoverGestureAction::Move)
    );
    assert_eq!(
        gesture_action_from_raw(UI_GESTURE_STATE_ENDED),
        Some(HoverGestureAction::Leave)
    );
    assert_eq!(
        gesture_action_from_raw(UI_GESTURE_STATE_CANCELLED),
        Some(HoverGestureAction::Leave)
    );
    assert_eq!(gesture_action_from_raw(UI_GESTURE_STATE_FAILED), None);
    assert_eq!(gesture_action_from_raw(-1), None);
    assert_eq!(gesture_action_from_raw(99), None);
}

#[test]
fn hover_telemetry_selects_mouse_or_pencil_and_converts_tilt_and_roll() {
    // Legacy iPadOS without zOffset/altitude/roll selectors reports Mouse with None metrics.
    let legacy_mouse = raw_hover_to_pointer(RawUiHoverTelemetry {
        id: 11,
        ..Default::default()
    });
    assert_eq!(legacy_mouse.kind, PointerKind::Mouse);
    assert_eq!(legacy_mouse.id, 11);
    assert_eq!(legacy_mouse.metrics, None);

    // Trackpad / mouse on iPadOS 16.4+ reports 0.0 for zOffset, altitudeAngle, and rollAngle.
    let modern_mouse = raw_hover_to_pointer(RawUiHoverTelemetry {
        id: 12,
        z_offset: Some(0.0),
        altitude_rad: Some(0.0),
        azimuth_rad: Some(0.0),
        roll_rad: Some(0.0),
    });
    assert_eq!(modern_mouse.kind, PointerKind::Mouse);
    assert_eq!(modern_mouse.metrics, None);

    // Non-finite or negative telemetry safely falls back to Mouse.
    let invalid = raw_hover_to_pointer(RawUiHoverTelemetry {
        id: 13,
        z_offset: Some(f64::NAN),
        altitude_rad: Some(-0.5),
        azimuth_rad: Some(f64::INFINITY),
        roll_rad: Some(f64::NAN),
    });
    assert_eq!(invalid.kind, PointerKind::Mouse);
    assert_eq!(invalid.metrics, None);

    // Apple Pencil hover on iPadOS 16.1+ (zOffset only).
    let z_only_pencil = raw_hover_to_pointer(RawUiHoverTelemetry {
        id: 21,
        z_offset: Some(0.35),
        ..Default::default()
    });
    assert_eq!(z_only_pencil.kind, PointerKind::Pen);
    assert_eq!(z_only_pencil.id, 21);
    let zm = z_only_pencil.metrics.expect("z-only pencil metrics");
    assert_eq!(zm.pressure, None);
    assert_eq!(zm.tilt_x, 0.0);
    assert_eq!(zm.tilt_y, 0.0);

    // Apple Pencil hover on iPadOS 16.4+ / 17.5+ with altitude, azimuth, and rollAngle.
    let full_pencil = raw_hover_to_pointer(RawUiHoverTelemetry {
        id: 22,
        z_offset: Some(0.2),
        altitude_rad: Some(FRAC_PI_3),
        azimuth_rad: Some(0.0),
        roll_rad: Some(FRAC_PI_2),
    });
    assert_eq!(full_pencil.kind, PointerKind::Pen);
    let fm = full_pencil.metrics.expect("full pencil metrics");
    assert_eq!(fm.pressure, None);
    assert!((fm.tilt_x - 30.0).abs() < 1e-2);
    assert!(fm.tilt_y.abs() < 1e-2);
    assert!((fm.twist - 90.0).abs() < 1e-2);

    // Positive altitude alone (even when zOffset reaches 0.0 near the glass) selects Pen.
    let alt_only_pencil = raw_hover_to_pointer(RawUiHoverTelemetry {
        id: 23,
        z_offset: Some(0.0),
        altitude_rad: Some(FRAC_PI_3),
        azimuth_rad: Some(FRAC_PI_2),
        roll_rad: None,
    });
    assert_eq!(alt_only_pencil.kind, PointerKind::Pen);
    let am = alt_only_pencil.metrics.expect("altitude pencil metrics");
    assert!(am.tilt_x.abs() < 1e-2);
    assert!((am.tilt_y - 30.0).abs() < 1e-2);
}

#[test]
fn cursor_maps_to_expected_uipointer_style_kind_and_clamps_geometry() {
    // Cursor::Text -> vertical I-beam with clamped preferred length and fallback.
    assert_eq!(
        pointer_style_for_target(
            PointerTarget {
                cursor: Cursor::Text,
                target_id: 1,
                rect: Some([10.0, 20.0, 200.0, 32.0]),
                corner_radius: 0.0,
                beam_length: Some(24.0),
            },
            (50.0, 30.0),
        ),
        PointerStyleKind::Beam {
            preferred_length: 24.0,
        }
    );
    assert_eq!(
        pointer_style_for_target(
            PointerTarget {
                cursor: Cursor::Text,
                beam_length: Some(4.0),
                ..PointerTarget::default()
            },
            (50.0, 30.0),
        ),
        PointerStyleKind::Beam {
            preferred_length: MIN_BEAM_LENGTH,
        }
    );
    assert_eq!(
        pointer_style_for_target(
            PointerTarget {
                cursor: Cursor::Text,
                beam_length: Some(120.0),
                ..PointerTarget::default()
            },
            (50.0, 30.0),
        ),
        PointerStyleKind::Beam {
            preferred_length: MAX_BEAM_LENGTH,
        }
    );
    assert_eq!(
        pointer_style_for_target(
            PointerTarget {
                cursor: Cursor::Text,
                beam_length: None,
                ..PointerTarget::default()
            },
            (50.0, 30.0),
        ),
        PointerStyleKind::Beam {
            preferred_length: DEFAULT_BEAM_LENGTH,
        }
    );

    // Cursor::Pointer -> element rounded rect with corner radius clamped to half shortest side.
    let button_target = PointerTarget {
        cursor: Cursor::Pointer,
        target_id: 2,
        rect: Some([40.0, 60.0, 120.0, 36.0]),
        corner_radius: 999.0,
        beam_length: None,
    };
    assert_eq!(
        pointer_style_for_target(button_target, (80.0, 75.0)),
        PointerStyleKind::RoundedRect {
            rect: [40.0, 60.0, 120.0, 36.0],
            corner_radius: 18.0,
        }
    );
    assert_eq!(
        pointer_region_rect(button_target, (80.0, 75.0)),
        Some([40.0, 60.0, 120.0, 36.0])
    );

    // Cursor::Pointer without valid bounds falls back to a clean centered rounded rect.
    assert_eq!(
        pointer_style_for_target(
            PointerTarget {
                cursor: Cursor::Pointer,
                rect: None,
                corner_radius: 6.0,
                ..PointerTarget::default()
            },
            (100.0, 200.0),
        ),
        PointerStyleKind::RoundedRect {
            rect: [
                100.0 - FALLBACK_POINTER_RECT_SIZE * 0.5,
                200.0 - FALLBACK_POINTER_RECT_SIZE * 0.5,
                FALLBACK_POINTER_RECT_SIZE,
                FALLBACK_POINTER_RECT_SIZE,
            ],
            corner_radius: FALLBACK_POINTER_RADIUS,
        }
    );

    // Cursor::Hidden -> hiddenPointerStyle.
    assert_eq!(
        pointer_style_for_target(
            PointerTarget {
                cursor: Cursor::Hidden,
                ..PointerTarget::default()
            },
            (10.0, 10.0),
        ),
        PointerStyleKind::Hidden
    );

    // Default and unmapped cursors -> SystemDefault (nil) and None region.
    for cursor in [
        Cursor::Default,
        Cursor::Grab,
        Cursor::Grabbing,
        Cursor::Crosshair,
        Cursor::NotAllowed,
        Cursor::ResizeEw,
    ] {
        let target = PointerTarget {
            cursor,
            rect: Some([0.0, 0.0, 50.0, 50.0]),
            ..PointerTarget::default()
        };
        assert_eq!(
            pointer_style_for_target(target, (25.0, 25.0)),
            PointerStyleKind::SystemDefault
        );
        assert_eq!(pointer_region_rect(target, (25.0, 25.0)), None);
    }
}

#[test]
fn zoom_coordinate_scaling_converts_points_and_rects_cleanly() {
    assert_eq!(scale_window_point_by_zoom(150.0, 90.0, 1.5), Some((100.0, 60.0)));
    assert_eq!(scale_window_point_by_zoom(80.0, 40.0, 1.0), Some((80.0, 40.0)));
    assert_eq!(scale_window_point_by_zoom(f32::NAN, 10.0, 1.5), None);
    assert_eq!(scale_window_point_by_zoom(10.0, 10.0, 0.0), None);
    assert_eq!(scale_window_point_by_zoom(10.0, 10.0, -1.0), None);

    assert_eq!(
        scale_view_rect_by_zoom([10.0, 20.0, 100.0, 40.0], 8.0, 1.5),
        Some(([15.0, 30.0, 150.0, 60.0], 12.0))
    );
    assert_eq!(
        scale_view_rect_by_zoom([0.0, 0.0, 80.0, 24.0], 999.0, 2.0),
        Some(([0.0, 0.0, 160.0, 48.0], 24.0))
    );
    assert_eq!(scale_view_rect_by_zoom([0.0, 0.0, 0.0, 24.0], 4.0, 1.5), None);
    assert_eq!(scale_view_rect_by_zoom([0.0, 0.0, 20.0, 24.0], 4.0, 0.0), None);
}

#[test]
fn pointer_target_change_detection_filters_subpixel_jitter() {
    let base = PointerTarget {
        cursor: Cursor::Pointer,
        target_id: 7,
        rect: Some([10.0, 20.0, 100.0, 40.0]),
        corner_radius: 8.0,
        beam_length: None,
    };
    let jittered = PointerTarget {
        rect: Some([10.2, 20.1, 100.0, 40.2]),
        corner_radius: 8.1,
        ..base
    };
    assert!(!pointer_target_changed(&base, &jittered));

    let shifted = PointerTarget {
        rect: Some([12.0, 20.0, 100.0, 40.0]),
        ..base
    };
    assert!(pointer_target_changed(&base, &shifted));

    let other_cursor = PointerTarget {
        cursor: Cursor::Text,
        ..base
    };
    assert!(pointer_target_changed(&base, &other_cursor));
}

#[test]
fn machine_routes_hover_move_leave_and_clears_hover_on_background_or_detach() {
    // Detached state ignores hover events cleanly.
    let mut detached = State::default();
    assert!(collect(
        &mut detached,
        Event::Hover {
            raw_state: UI_GESTURE_STATE_BEGAN,
            x: 10.0,
            y: 20.0,
            telemetry: RawUiHoverTelemetry::default(),
        },
    )
    .is_empty());

    let mut s = attached_state();
    // Possible / Failed states emit nothing.
    assert!(collect(
        &mut s,
        Event::Hover {
            raw_state: UI_GESTURE_STATE_POSSIBLE,
            x: 10.0,
            y: 20.0,
            telemetry: RawUiHoverTelemetry::default(),
        },
    )
    .is_empty());
    assert!(!s.hovering);

    // Began emits PointerHover and marks hovering active.
    let begin_fx = collect(
        &mut s,
        Event::Hover {
            raw_state: UI_GESTURE_STATE_BEGAN,
            x: 120.0,
            y: 45.0,
            telemetry: RawUiHoverTelemetry {
                id: 5,
                ..Default::default()
            },
        },
    );
    assert_eq!(
        begin_fx,
        vec![Effect::PointerHover {
            x: 120.0,
            y: 45.0,
            telemetry: PointerTelemetry::mouse_with_id(5),
        }]
    );
    assert!(s.hovering);

    // Non-finite coordinates are dropped.
    assert!(collect(
        &mut s,
        Event::Hover {
            raw_state: UI_GESTURE_STATE_CHANGED,
            x: f32::NAN,
            y: 45.0,
            telemetry: RawUiHoverTelemetry::default(),
        },
    )
    .is_empty());

    // Ended emits PointerLeave once; duplicate leave is a no-op.
    assert_eq!(
        collect(&mut s, Event::HoverLeave),
        vec![Effect::PointerLeave]
    );
    assert!(!s.hovering);
    assert!(collect(&mut s, Event::HoverLeave).is_empty());

    // Backgrounding while hovering emits PointerLeave so hover state never sticks.
    let pencil_fx = collect(
        &mut s,
        Event::Hover {
            raw_state: UI_GESTURE_STATE_CHANGED,
            x: 60.0,
            y: 80.0,
            telemetry: RawUiHoverTelemetry {
                id: 9,
                z_offset: Some(0.5),
                ..Default::default()
            },
        },
    );
    assert_eq!(pencil_fx.len(), 1);
    assert!(s.hovering);
    let bg_fx = collect(&mut s, Event::Backgrounded);
    assert!(bg_fx.contains(&Effect::PointerLeave));
    assert!(!s.hovering);

    // Late hover moves arriving while backgrounded are dropped so hover never sticks.
    for raw_state in [UI_GESTURE_STATE_BEGAN, UI_GESTURE_STATE_CHANGED] {
        assert!(
            collect(
                &mut s,
                Event::Hover {
                    raw_state,
                    x: 40.0,
                    y: 50.0,
                    telemetry: RawUiHoverTelemetry {
                        id: 9,
                        ..Default::default()
                    },
                },
            )
            .is_empty()
        );
        assert!(!s.hovering);
    }

    // Returning to the foreground resumes hover move delivery cleanly.
    assert!(!collect(&mut s, Event::Foregrounded).is_empty());
    let resume_fx = collect(
        &mut s,
        Event::Hover {
            raw_state: UI_GESTURE_STATE_CHANGED,
            x: 40.0,
            y: 50.0,
            telemetry: RawUiHoverTelemetry {
                id: 9,
                ..Default::default()
            },
        },
    );
    assert_eq!(
        resume_fx,
        vec![Effect::PointerHover {
            x: 40.0,
            y: 50.0,
            telemetry: PointerTelemetry::mouse_with_id(9),
        }]
    );
    assert!(s.hovering);
}

#[test]
fn runtime_window_hover_and_pointer_target_respect_zoom_and_cursor_shapes() {
    #[derive(Default)]
    struct S {
        button_hovered: bool,
        presses: usize,
        moves: Vec<PointerEvent>,
    }

    fn view(_: &S, cx: &mut Cx<S>) -> El {
        cx.zoom(1.5);
        col()
            .size(300.0, 200.0)
            .child(
                el().key("btn")
                    .size(100.0, 40.0)
                    .radius(8.0)
                    .cursor(Cursor::Pointer)
                    .on_hover_change(|s: &mut S, h, _| s.button_hovered = h)
                    .on_press(|s: &mut S| s.presses += 1)
                    .on_pointer_move_local(|s: &mut S, ev, _| s.moves.push(ev)),
            )
            .child(
                el().key("field")
                    .size(100.0, 30.0)
                    .hit()
                    .cursor(Cursor::Text),
            )
            .child(
                el().key("blank")
                    .size(100.0, 30.0)
                    .hit()
                    .cursor(Cursor::Hidden),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (450.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // At zoom = 1.5, the 100x40 button occupies [0, 0, 150, 60] in UIKit window points,
    // and its 8pt corner radius scales to 12pt.
    let pen_tel = raw_hover_to_pointer(RawUiHoverTelemetry {
        id: 42,
        z_offset: Some(0.4),
        altitude_rad: Some(FRAC_PI_3),
        azimuth_rad: Some(0.0),
        roll_rad: None,
    });
    assert!(rt.dispatch_window_hover(120.0, 45.0, pen_tel));
    rt.frame(0.0);
    assert!(rt.state.button_hovered, "zoomed UIKit hover activates on_hover");
    let mv = rt.state.moves.last().copied().expect("hover pointer move");
    assert_eq!(mv.pointer_kind(), PointerKind::Pen);
    assert!(!mv.touch());
    assert!((mv.x - 80.0).abs() < 1e-2);
    assert!((mv.y - 30.0).abs() < 1e-2);

    let btn_target = rt.pointer_target_at_window(120.0, 45.0);
    assert_eq!(btn_target.cursor, Cursor::Pointer);
    assert_eq!(rt.core().current_pointer_target(), btn_target);
    let rect = btn_target.rect.expect("button window rect");
    assert!((rect[0] - 0.0).abs() < 0.5);
    assert!((rect[1] - 0.0).abs() < 0.5);
    assert!((rect[2] - 150.0).abs() < 0.5);
    assert!((rect[3] - 60.0).abs() < 0.5);
    assert!((btn_target.corner_radius - 12.0).abs() < 0.5);
    assert!(matches!(
        pointer_style_for_target(btn_target, (120.0, 45.0)),
        PointerStyleKind::RoundedRect { .. }
    ));

    // Text region sits at view y = 40..70 -> window y = 60..105.
    let text_target = rt.pointer_target_at_window(30.0, 75.0);
    assert_eq!(text_target.cursor, Cursor::Text);
    assert!(matches!(
        pointer_style_for_target(text_target, (30.0, 75.0)),
        PointerStyleKind::Beam { .. }
    ));

    // Hidden region sits at view y = 70..100 -> window y = 105..150.
    let hidden_target = rt.pointer_target_at_window(30.0, 120.0);
    assert_eq!(hidden_target.cursor, Cursor::Hidden);
    assert_eq!(
        pointer_style_for_target(hidden_target, (30.0, 120.0)),
        PointerStyleKind::Hidden
    );

    // Empty area resets to system default.
    let empty_target = rt.pointer_target_at_window(400.0, 250.0);
    assert_eq!(empty_target.cursor, Cursor::Default);
    assert_eq!(
        pointer_style_for_target(empty_target, (400.0, 250.0)),
        PointerStyleKind::SystemDefault
    );

    // Indirect pointer click at the same zoomed UIKit window coordinate hits the button too.
    let mouse_tel = PointerTelemetry::mouse_with_id(7);
    assert!(rt.dispatch_window_platform_pointer(7, TouchPhase::Started, 120.0, 45.0, 0.1, mouse_tel));
    assert!(rt.dispatch_window_platform_pointer(7, TouchPhase::Ended, 120.0, 45.0, 0.12, mouse_tel));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1, "zoomed indirect pointer click hits button");

    // Leaving clears hover cleanly.
    assert!(rt.core_mut().observe_pointer_leave());
    rt.frame(0.0);
    assert!(!rt.state.button_hovered);
    assert_eq!(rt.core().current_pointer_target(), PointerTarget::default());
}

#[test]
fn pointer_region_ring_resolves_interleaved_regions_and_rejects_stale_ids() {
    let mut ring = PointerRegionRing::default();
    let button = PointerTarget {
        cursor: Cursor::Pointer,
        target_id: 10,
        rect: Some([10.0, 20.0, 120.0, 40.0]),
        corner_radius: 8.0,
        beam_length: None,
    };
    let field = PointerTarget {
        cursor: Cursor::Text,
        target_id: 20,
        rect: Some([10.0, 80.0, 200.0, 28.0]),
        corner_radius: 0.0,
        beam_length: Some(22.0),
    };
    let hidden = PointerTarget {
        cursor: Cursor::Hidden,
        target_id: 30,
        rect: Some([10.0, 120.0, 80.0, 80.0]),
        corner_radius: 0.0,
        beam_length: None,
    };

    let id_btn = ring.record(button, (50.0, 35.0));
    let id_field = ring.record(field, (60.0, 90.0));
    let id_hidden = ring.record(hidden, (25.0, 140.0));
    assert!(id_btn < id_field && id_field < id_hidden);

    // Identifier round-trip and rejection of unknown/malformed identifiers.
    let ident_btn = format_region_identifier(id_btn);
    let ident_field = format_region_identifier(id_field);
    assert_eq!(parse_region_identifier(&ident_btn), Some(id_btn));
    assert_eq!(parse_region_identifier(&ident_field), Some(id_field));
    assert_eq!(parse_region_identifier(""), None);
    assert_eq!(parse_region_identifier("rune:ptr:0"), None);
    assert_eq!(parse_region_identifier("rune:ptr:not-a-number"), None);
    assert_eq!(parse_region_identifier("other:1"), None);

    // Interleaved styleForRegion: callbacks resolve their exact recorded region, not only the last.
    assert_eq!(ring.lookup(id_btn), Some((button, (50.0, 35.0))));
    assert_eq!(ring.lookup(id_hidden), Some((hidden, (25.0, 140.0))));
    assert_eq!(ring.lookup(id_field), Some((field, (60.0, 90.0))));
    assert_eq!(ring.lookup(0), None);
    assert_eq!(ring.lookup(999), None);

    // Recording past capacity evicts the oldest entries while keeping the newest intact.
    let mut last_id = id_hidden;
    for i in 0..POINTER_REGION_RING_CAPACITY {
        last_id = ring.record(
            PointerTarget {
                cursor: Cursor::Pointer,
                target_id: 100 + i as u64,
                ..PointerTarget::default()
            },
            (i as f32, i as f32),
        );
    }
    assert_eq!(ring.lookup(id_btn), None);
    assert_eq!(ring.lookup(id_field), None);
    assert_eq!(ring.lookup(id_hidden), None);
    assert!(ring.lookup(last_id).is_some());
}

#[test]
fn guard_read_defers_reentrant_destroy_so_shutdown_is_never_skipped() {
    let pump = EventPump::new();
    let inner = RefCell::new(attached_state());
    let mut replayed = Vec::new();
    let mut shutdown_ran = false;

    let read_hovering = pump
        .guard_read(
            || {
                let guard = inner.try_borrow().expect("immutable borrow succeeds");
                // Simulate a reentrant `Event::Destroy` fired while `inner` is immutably borrowed.
                pump.dispatch_handled(Event::Destroy, |_| {
                    unreachable!("Destroy must be deferred while guard_read is active")
                });
                guard.hovering
            },
            |ev| {
                replayed.push(ev.clone());
                pump.dispatch_handled(ev, |next| {
                    let Ok(mut state) = inner.try_borrow_mut() else {
                        return false;
                    };
                    let fx = collect(&mut state, next);
                    if fx.contains(&Effect::Shutdown) {
                        shutdown_ran = true;
                    }
                    true
                });
            },
        )
        .expect("guard_read runs when pump is idle");

    assert!(!read_hovering);
    assert_eq!(replayed, vec![Event::Destroy]);
    assert!(shutdown_ran, "deferred Destroy must run Effect::Shutdown");
    assert!(inner.borrow().destroyed);

    // Belt-and-suspenders: if `dispatch_handled` fails to acquire `inner` on `Destroy`, it does
    // not permanently strand `destroyed = true` without running `Shutdown`.
    let pump2 = EventPump::new();
    let inner2 = RefCell::new(attached_state());
    {
        let _held = inner2.borrow();
        pump2.dispatch_handled(Event::Destroy, |_| inner2.try_borrow_mut().is_ok());
    }
    let mut shutdown2 = false;
    pump2.dispatch_handled(Event::Destroy, |next| {
        let Ok(mut state) = inner2.try_borrow_mut() else {
            return false;
        };
        if collect(&mut state, next).contains(&Effect::Shutdown) {
            shutdown2 = true;
        }
        true
    });
    assert!(shutdown2, "retry after borrow conflict must still run Effect::Shutdown");
}

#[test]
fn guard_read_replays_queued_destroy_even_when_read_callback_panics() {
    let pump = EventPump::new();
    let inner = RefCell::new(attached_state());
    let replayed = RefCell::new(Vec::new());
    let shutdown_ran = RefCell::new(false);

    let res = catch_unwind(AssertUnwindSafe(|| {
        pump.guard_read::<bool>(
            || {
                let guard = inner.try_borrow().expect("immutable borrow succeeds");
                // Simulate a reentrant detach + Destroy queued from a custom `pointer_map`
                // callback that then panics while `inner` is immutably borrowed.
                pump.dispatch_handled(Event::WindowDetached, |_| {
                    unreachable!("WindowDetached must be deferred while guard_read is active")
                });
                pump.dispatch_handled(Event::Destroy, |_| {
                    unreachable!("Destroy must be deferred while guard_read is active")
                });
                assert!(!guard.destroyed);
                panic!("simulated pointer_map panic");
            },
            |ev| {
                replayed.borrow_mut().push(ev.clone());
                pump.dispatch_handled(ev, |next| {
                    let Ok(mut state) = inner.try_borrow_mut() else {
                        return false;
                    };
                    let fx = collect(&mut state, next);
                    if fx.contains(&Effect::Shutdown) {
                        *shutdown_ran.borrow_mut() = true;
                    }
                    true
                });
            },
        )
    }));

    assert!(res.is_err(), "read callback panic should still propagate");
    assert_eq!(
        *replayed.borrow(),
        vec![Event::WindowDetached, Event::Destroy],
        "queued lifecycle events and Destroy must replay in FIFO order on unwind"
    );
    assert!(
        *shutdown_ran.borrow(),
        "replayed Destroy during guard_read unwind must run Effect::Shutdown"
    );
    assert!(inner.borrow().destroyed);
}