use winit::dpi::PhysicalPosition;
use winit::event::MouseScrollDelta;

use super::*;
use crate::{Cx, El, Env, GesturePhase, Mods, Runtime, ScrollSpec, col, el};

const DT: f64 = 1.0 / 60.0;

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key}"))
        .id;
    let st = rt.core().semantic_view().scroll_state(id).unwrap();
    (st.offset, st.x.offset)
}

fn board_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(200.0, 200.0).child(
        col()
            .key("board")
            .size(200.0, 200.0)
            .scroll_xy()
            .child(el().size(2000.0, 2000.0)),
    )
}

fn web_px_input(
    dx: f32,
    dy: f32,
    wdx: Option<f32>,
    wdy: Option<f32>,
    scale: f32,
    mods: Mods,
    is_mac: bool,
) -> WheelInput {
    let delta = MouseScrollDelta::PixelDelta(PhysicalPosition::new(
        f64::from(-dx * scale),
        f64::from(-dy * scale),
    ));
    let meta = WebWheelMeta {
        delta_mode: 0,
        delta_x: dx,
        delta_y: dy,
        wheel_delta_x: wdx,
        wheel_delta_y: wdy,
    };
    web_mouse_wheel_input_with_meta(delta, GesturePhase::Moved, false, scale, mods, is_mac, 40.0, Some(meta))
}

fn settle_frames<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> bool {
    for _ in 0..max_frames {
        if !rt.frame(DT) {
            return true;
        }
    }
    false
}

#[test]
fn decode_web_wheel_meta_validates_lanes_and_handles_absent_wheel_delta() {
    assert_eq!(
        decode_web_wheel_meta(&[0.0, 0.0, 100.0, 0.0, -120.0]),
        Some(WebWheelMeta {
            delta_mode: 0,
            delta_x: 0.0,
            delta_y: 100.0,
            wheel_delta_x: Some(0.0),
            wheel_delta_y: Some(-120.0),
        }),
    );
    assert_eq!(
        decode_web_wheel_meta(&[0.0, 0.0, 100.0, f64::NAN, f64::NAN]),
        Some(WebWheelMeta {
            delta_mode: 0,
            delta_x: 0.0,
            delta_y: 100.0,
            wheel_delta_x: None,
            wheel_delta_y: None,
        }),
    );
    assert_eq!(decode_web_wheel_meta(&[f64::NAN, 0.0, 100.0, 0.0, -120.0]), None);
    assert_eq!(decode_web_wheel_meta(&[-1.0, 0.0, 100.0, 0.0, -120.0]), None);
    assert_eq!(decode_web_wheel_meta(&[0.0, f64::INFINITY, 0.0, 0.0, -120.0]), None);
}

#[test]
fn web_chromium_and_safari_discrete_pixel_notches_classify_and_smooth_glide() {
    let plain = Mods::default();

    // Windows/Linux Chromium discrete mouse wheel across browser zoom levels, unscaled HiDPI
    // (100% browser zoom at 1.25x/1.5x/2.0x OS scale), and OS line settings, plus macOS
    // Chromium/Safari discrete mouse wheels.
    let cases = [
        // (delta_y, wheel_delta_y, scale, is_mac, expected_ticks)
        (100.0_f32, -120.0_f32, 1.0_f32, false, -1.0_f32),  // 100% zoom, 3 lines
        (100.0, -120.0, 1.25, false, -1.0),                 // 100% zoom, 1.25x OS HiDPI
        (100.0, -120.0, 1.5, false, -1.0),                  // 100% zoom, 1.5x OS HiDPI
        (100.0, -120.0, 2.0, false, -1.0),                  // 100% zoom, 2.0x OS HiDPI
        (80.0, -96.0, 1.25, false, -1.0),                   // 125% browser zoom, 3 lines
        (100.0 / 1.5, -80.0, 1.5, false, -1.0),             // 150% browser zoom, 3 lines
        (100.0 / 1.4, -85.0, 1.4, false, -1.0),             // 140% browser zoom, 1 notch down
        (-100.0 / 1.4, 85.0, 1.4, false, 1.0),              // 140% browser zoom, 1 notch up
        (200.0 / 1.4, -171.0, 1.4, false, -2.0),            // 140% browser zoom, 2 notches down
        (-200.0 / 1.4, 171.0, 1.4, false, 2.0),             // 140% browser zoom, 2 notches up
        (33.33, -120.0, 1.0, false, -1.0),                  // 1-line OS setting
        (200.0, -120.0, 1.0, false, -1.0),                  // 6-line OS setting
        (200.0, -240.0, 2.0, false, -2.0),                  // coalesced 2-notch scroll (2.0x HiDPI)
        (10.0, -120.0, 2.0, true, -1.0),                    // macOS Safari/Chrome discrete click
        (53.0, -120.0, 2.0, true, -1.0),                    // macOS Chrome accelerated click
    ];
    for (dy, wdy, scale, is_mac, expected_ticks) in cases {
        let input = web_px_input(0.0, dy, Some(0.0), Some(wdy), scale, plain, is_mac);
        assert!(
            input.notch && !input.precise,
            "expected notch for dy={dy}, wdy={wdy}, scale={scale}, mac={is_mac}: {input:?}",
        );
        assert_eq!(input.ticks, Some(expected_ticks));
        assert!((input.dy + dy).abs() < 1e-3, "scroll distance must stay 1:1 with browser CSS px");
    }

    // End-to-end smooth glide across multiple frames on default AppConfig (wheel_glide = true).
    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    let input = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 2.0, plain, false);
    assert_eq!(web_wheel(rt.core_mut(), input, false, false), (true, None));
    assert!(rt.frame(DT), "first frame after Chrome mouse-wheel notch must start WheelEase");
    assert_eq!(scroll_offset(&rt, "board").0, 0.0, "ease starts from rest on its first frame");
    assert!(rt.frame(DT), "second frame must still be easing");
    let mid = scroll_offset(&rt, "board").0;
    assert!(mid > 0.0 && mid < 100.0, "expected intermediate eased offset in (0, 100), got {mid}");

    // Stacking a second notch mid-ease smoothly retargets to 180.0 (125% browser zoom 80 px notch).
    let second = web_px_input(0.0, 80.0, Some(0.0), Some(-96.0), 1.25, plain, false);
    assert_eq!(web_wheel(rt.core_mut(), second, false, false), (true, None));
    assert!(settle_frames(&mut rt, 60), "stacked web wheel ease must settle idle");
    assert!(
        (scroll_offset(&rt, "board").0 - 180.0).abs() < 1e-2,
        "expected landed target 180.0, got {:?}",
        scroll_offset(&rt, "board"),
    );

    // End-to-end multi-frame WheelEase smooth glide at 140% Chromium zoom (`wdy = -85` / `-171`).
    let mut rt_140 = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.4));
    rt_140.frame(0.0);
    rt_140.pointer_move(100.0, 100.0);

    let step1 = 100.0_f32 / 1.4_f32;
    let first_140 = web_px_input(0.0, step1, Some(0.0), Some(-85.0), 1.4, plain, false);
    assert!(first_140.notch && !first_140.precise && first_140.ticks == Some(-1.0));
    assert_eq!(web_wheel(rt_140.core_mut(), first_140, false, false), (true, None));
    assert!(rt_140.frame(DT), "first frame at 140% zoom must start WheelEase");
    assert_eq!(scroll_offset(&rt_140, "board").0, 0.0, "ease starts from rest on its first frame");
    assert!(rt_140.frame(DT), "second frame at 140% zoom must still be easing");
    let mid_140 = scroll_offset(&rt_140, "board").0;
    assert!(
        mid_140 > 0.0 && mid_140 < f64::from(step1),
        "expected intermediate eased offset in (0, {step1}), got {mid_140}",
    );

    let step2 = 200.0_f32 / 1.4_f32;
    let second_140 = web_px_input(0.0, step2, Some(0.0), Some(-171.0), 1.4, plain, false);
    assert!(second_140.notch && !second_140.precise && second_140.ticks == Some(-2.0));
    assert_eq!(web_wheel(rt_140.core_mut(), second_140, false, false), (true, None));
    assert!(settle_frames(&mut rt_140, 60), "stacked 140% zoom wheel ease must settle idle");
    let expected_140 = f64::from(step1) + f64::from(step2);
    assert!(
        (scroll_offset(&rt_140, "board").0 - expected_140).abs() < 1e-2,
        "expected landed target {expected_140}, got {:?}",
        scroll_offset(&rt_140, "board"),
    );

    // Dual-axis diagonal events (even exact 100/120 multiples with -120 wheelDelta on both axes)
    // and DOM_DELTA_PIXEL events without legacy wheelDelta fields must NEVER classify as notches.
    let reject_cases = [
        (100.0_f32, 100.0_f32, Some(-120.0_f32), Some(-120.0_f32), false),
        (100.0, 100.0, Some(-120.0), Some(-120.0), true),
        (100.0, 100.0, Some(0.0), Some(-120.0), false),
        (0.2, 100.0, Some(0.0), Some(-120.0), false),
        (0.0, 100.0, Some(-120.0), Some(-120.0), false),
        (0.0, 100.0, Some(-120.0), Some(0.0), false),
        (0.0, 100.0, None, None, false),
        (0.0, 100.0, None, None, true),
        (0.0, -240.0, None, None, false),
        (0.0, -240.0, Some(0.0), Some(0.0), false),
        (100.0, 0.0, None, None, false),
    ];
    for (dx, dy, wdx, wdy, is_mac) in reject_cases {
        let input = web_px_input(dx, dy, wdx, wdy, 1.0, plain, is_mac);
        assert!(
            !input.notch && input.precise && input.ticks.is_none(),
            "dual-axis or absent wheelDelta must stay precise: dx={dx}, dy={dy}, wdx={wdx:?}, wdy={wdy:?}, mac={is_mac}: {input:?}",
        );
    }
}

#[test]
fn web_trackpad_pixel_deltas_stay_precise_and_land_immediately_without_ease() {
    let plain = Mods::default();

    // Fast swipe hitting 40 px / 80 px matches Blink/WebKit's continuous formula `wheelDelta == -3 * delta`,
    // small deltas, diagonal swipes, and sub-pixel diagonal deltas all stay precise.
    let trackpad_cases = [
        (0.0_f32, 40.0_f32, Some(0.0_f32), Some(-120.0_f32), false),
        (0.0, 80.0, Some(0.0), Some(-240.0), true),
        (0.0, 3.0, Some(0.0), Some(-9.0), false),
        (4.0, 12.0, Some(-12.0), Some(-36.0), true),
        (0.2, 40.0, Some(0.0), Some(-120.0), true),
        (0.0, 15.0, Some(0.0), Some(-45.0), false), // high-res free-spinning wheel fraction
    ];
    for (dx, dy, wdx, wdy, is_mac) in trackpad_cases {
        let input = web_px_input(dx, dy, wdx, wdy, 2.0, plain, is_mac);
        assert!(!input.notch && input.precise && input.ticks.is_none(), "must stay precise: {input:?}");
    }

    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // 40 px fast trackpad swipe lands 1:1 immediately with ZERO ease frames.
    let fast = web_px_input(0.0, 40.0, Some(0.0), Some(-120.0), 2.0, plain, false);
    assert_eq!(web_wheel(rt.core_mut(), fast, false, false), (true, None));
    assert_eq!(scroll_offset(&rt, "board").0, 40.0, "trackpad must move 1:1 immediately");
    assert!(!rt.frame(DT), "trackpad swipe must not schedule WheelEase frames");

    // Small delta lands 1:1 immediately.
    let small = web_px_input(0.0, 3.0, Some(0.0), Some(-9.0), 2.0, plain, false);
    assert_eq!(web_wheel(rt.core_mut(), small, false, false), (true, None));
    assert_eq!(scroll_offset(&rt, "board").0, 43.0);
    assert!(!rt.frame(DT));

    // WheelLock::DeltaKind mixed run: once a run is Precise, a subsequent mid-swipe notched
    // frame within RUN_IDLE stays precise (1:1, no ease) rather than oscillating into glide.
    let stray = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, plain, false);
    assert!(stray.notch && !stray.precise && stray.ticks == Some(-1.0));
    assert_eq!(web_wheel(rt.core_mut(), stray, false, false), (true, None));
    assert_eq!(scroll_offset(&rt, "board").0, 143.0, "active precise run must stay 1:1");
    assert!(!rt.frame(DT), "active precise run must not start WheelEase");
}

#[test]
fn web_discrete_mouse_wheel_respects_wheel_glide_toggle_and_reduced_motion() {
    let plain = Mods::default();
    let notch = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, plain, false);

    // 1. App::wheel_glide(false) lands 1:1 immediately with no ease frames.
    let spec = crate::AppSpec::new("web-wheel-glide-off", (200.0, 200.0), Default::default, board_view);
    let mut rt_app_off = crate::App::new(spec)
        .wheel_glide(false)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt_app_off.frame(0.0);
    rt_app_off.pointer_move(100.0, 100.0);
    assert_eq!(web_wheel(rt_app_off.core_mut(), notch, false, false), (true, None));
    assert_eq!(scroll_offset(&rt_app_off, "board").0, 100.0);
    assert!(!rt_app_off.frame(DT), "App::wheel_glide(false) must skip WheelEase");

    // 2. Runtime::set_wheel_glide(false) lands 1:1 immediately with no ease frames.
    let mut rt_off = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_off.set_wheel_glide(false);
    rt_off.frame(0.0);
    rt_off.pointer_move(100.0, 100.0);
    assert_eq!(web_wheel(rt_off.core_mut(), notch, false, false), (true, None));
    assert_eq!(scroll_offset(&rt_off, "board").0, 100.0);
    assert!(!rt_off.frame(DT), "Runtime::set_wheel_glide(false) must skip WheelEase");

    // 3. System reduced_motion lands 1:1 immediately with no ease frames.
    let mut rt_rm = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    rt_rm.pointer_move(100.0, 100.0);
    assert_eq!(web_wheel(rt_rm.core_mut(), notch, false, false), (true, None));
    assert_eq!(scroll_offset(&rt_rm, "board").0, 100.0);
    assert!(!rt_rm.frame(DT), "reduced_motion must skip WheelEase");
}

#[test]
fn web_discrete_mouse_wheel_routes_scroll_x_wheel_and_shift_wheel_horizontally() {
    fn strip_view(_: &(), _: &mut Cx<()>) -> El {
        let strip = col()
            .key("strip")
            .w_full()
            .h(100.0)
            .scroll_x()
            .scroll_x_wheel(true)
            .child(el().w(900.0).h(100.0));
        col()
            .key("page")
            .size(300.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(col().w_full().h(1000.0).child(strip))
    }

    // 1. El::scroll_x_wheel(true) receives vertical Chromium discrete wheel (`!precise && notch`)
    //    and glides horizontally while leaving the outer vertical page untouched.
    let mut rt = Runtime::new((), strip_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 50.0);

    let vertical_notch = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, Mods::default(), false);
    assert_eq!(web_wheel(rt.core_mut(), vertical_notch, false, false), (true, None));
    assert!(rt.frame(DT), "scroll_x_wheel notch must start XMotion::Wheel ease");
    assert!(rt.frame(DT));
    let mid_x = scroll_offset(&rt, "strip").1;
    assert!(mid_x > 0.0 && mid_x < 100.0, "expected mid-glide x in (0, 100), got {mid_x}");
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_offset(&rt, "strip").1 - 100.0).abs() < 1e-2);
    assert_eq!(scroll_offset(&rt, "page").0, 0.0);

    // Trackpad vertical swipe over the same scroll_x_wheel strip stays precise and scrolls `page`.
    rt.frame(1.0);
    let trackpad = web_px_input(0.0, 40.0, Some(0.0), Some(-120.0), 1.0, Mods::default(), false);
    assert_eq!(web_wheel(rt.core_mut(), trackpad, false, false), (true, None));
    assert_eq!(scroll_offset(&rt, "page").0, 40.0);
    assert!((scroll_offset(&rt, "strip").1 - 100.0).abs() < 1e-2);
    assert!(!rt.frame(DT));

    // 2. Shift+wheel (both browser-swapped deltaX and unswapped deltaY) eases horizontally on board.
    let mut rt_shift = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_shift.frame(0.0);
    rt_shift.pointer_move(100.0, 100.0);
    let shift = Mods { shift: true, ..Mods::default() };

    // Browser-swapped Shift+wheel (Chrome/Edge Windows & macOS AppKit).
    let swapped = web_px_input(100.0, 0.0, Some(-120.0), Some(0.0), 1.0, shift, false);
    assert!(swapped.notch && !swapped.precise && swapped.ticks == Some(0.0));
    assert_eq!(web_wheel(rt_shift.core_mut(), swapped, false, false), (true, None));
    assert!(rt_shift.frame(DT));
    assert!(rt_shift.frame(DT));
    let mid_swapped = scroll_offset(&rt_shift, "board").1;
    assert!(mid_swapped > 0.0 && mid_swapped < 100.0, "got {mid_swapped}");
    assert!(settle_frames(&mut rt_shift, 60));
    assert!((scroll_offset(&rt_shift, "board").1 - 100.0).abs() < 1e-2);
    assert_eq!(scroll_offset(&rt_shift, "board").0, 0.0);

    // Unswapped Shift+wheel (deltaX == 0, deltaY == 100): web_mouse_wheel_input swaps into dx.
    rt_shift.frame(1.0);
    let unswapped = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, shift, false);
    assert!(unswapped.notch && !unswapped.precise && unswapped.ticks == Some(-1.0));
    assert_eq!(unswapped.unrouted_dy, Some(-100.0));
    assert_eq!(web_wheel(rt_shift.core_mut(), unswapped, false, false), (true, None));
    assert!(rt_shift.frame(DT));
    assert!(settle_frames(&mut rt_shift, 60));
    assert!((scroll_offset(&rt_shift, "board").1 - 200.0).abs() < 1e-2);
    assert_eq!(scroll_offset(&rt_shift, "board").0, 0.0);
}

#[test]
fn web_ctrl_wheel_pinch_stays_pinch_and_ctrl_alt_wheel_scrolls_as_notch() {
    #[derive(Default)]
    struct S {
        pinches: Vec<crate::MagnifyEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("board")
                .size(200.0, 200.0)
                .scroll_xy()
                .on_magnify(|s: &mut S, ev, _| {
                    s.pinches.push(ev);
                    true
                })
                .child(el().size(2000.0, 2000.0)),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let ctrl_wheel = web_px_input(0.0, -100.0, Some(0.0), Some(120.0), 1.0, ctrl, false);
    assert!(!ctrl_wheel.notch && ctrl_wheel.precise && ctrl_wheel.ticks.is_none());
    assert_eq!(web_wheel(rt.core_mut(), ctrl_wheel, false, false), (true, Some(true)));
    rt.frame(0.0);
    assert_eq!(rt.state.pinches.len(), 1);
    assert_eq!(scroll_offset(&rt, "board"), (0.0, 0.0));

    // Ctrl+Alt+wheel is NOT pinch: classifies as a discrete notch and glides smoothly.
    let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };
    let ctrl_alt_wheel = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, ctrl_alt, false);
    assert!(ctrl_alt_wheel.notch && !ctrl_alt_wheel.precise && ctrl_alt_wheel.ticks == Some(-1.0));
    assert_eq!(web_wheel(rt.core_mut(), ctrl_alt_wheel, false, false), (true, None));
    assert!(rt.frame(DT));
    assert!(settle_frames(&mut rt, 60));
    assert_eq!(rt.state.pinches.len(), 1);
    assert!((scroll_offset(&rt, "board").0 - 100.0).abs() < 1e-2);
}

#[test]
fn latched_precise_trackpad_run_never_triggers_scroll_x_wheel() {
    #[derive(Default)]
    struct Seen {
        events: Vec<(bool, bool, Option<f32>)>,
    }
    fn standalone_strip_view(_: &Seen, _: &mut Cx<Seen>) -> El {
        col()
            .key("strip")
            .size(300.0, 100.0)
            .scroll_x()
            .scroll_x_wheel(true)
            .on_wheel(|s: &mut Seen, ev, _| {
                s.events.push((ev.precise, ev.notch, ev.ticks));
                false
            })
            .child(el().w(900.0).h(100.0))
    }

    // 1. Standalone scroll_x_wheel strip (no vertical scroller to mask via wheel_vertical_run):
    //    once a trackpad swipe latches WheelLock::DeltaKind as Precise, a mid-swipe notched event
    //    within RUN_IDLE has notch cleared, precise set to true, ticks cleared, and never scrolls X.
    let mut rt = Runtime::new(Seen::default(), standalone_strip_view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 50.0);

    let trackpad = web_px_input(0.0, 12.0, Some(0.0), Some(-36.0), 1.0, Mods::default(), false);
    assert!(trackpad.precise && !trackpad.notch && trackpad.ticks.is_none());
    assert_eq!(web_wheel(rt.core_mut(), trackpad, false, false), (true, None));
    rt.frame(DT);
    assert_eq!(rt.state.events, [(true, false, None)]);
    assert_eq!(scroll_offset(&rt, "strip").1, 0.0);

    let mid_swipe_notch = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, Mods::default(), false);
    assert!(!mid_swipe_notch.precise && mid_swipe_notch.notch && mid_swipe_notch.ticks == Some(-1.0));
    assert_eq!(web_wheel(rt.core_mut(), mid_swipe_notch, false, false), (true, None));
    rt.frame(DT);
    assert_eq!(
        rt.state.events,
        [(true, false, None), (true, false, None)],
        "latched Precise run must clear notch/ticks and set precise=true on mid-swipe event",
    );
    assert!(settle_frames(&mut rt, 10));
    assert_eq!(
        scroll_offset(&rt, "strip").1,
        0.0,
        "latched trackpad run must never trigger El::scroll_x_wheel",
    );

    // After RUN_IDLE expires, a genuine discrete mouse-wheel notch triggers scroll_x_wheel normally.
    rt.frame(1.0);
    let real_notch = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, Mods::default(), false);
    assert_eq!(web_wheel(rt.core_mut(), real_notch, false, false), (true, None));
    rt.frame(DT);
    assert_eq!(rt.state.events.last().copied(), Some((false, true, Some(-1.0))));
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_offset(&rt, "strip").1 - 100.0).abs() < 1e-2);

    // 2. Strip inside vertical page (no on_wheel handler): a mid-swipe notched event during a
    //    latched trackpad run scrolls the outer page 1:1 with zero ease and leaves strip at 0.
    fn nested_strip_view(_: &(), _: &mut Cx<()>) -> El {
        let strip = col()
            .key("strip")
            .w_full()
            .h(100.0)
            .scroll_x()
            .scroll_x_wheel(true)
            .child(el().w(900.0).h(100.0));
        col()
            .key("page")
            .size(300.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(col().w_full().h(1000.0).child(strip))
    }
    let mut nested = Runtime::new((), nested_strip_view, (300.0, 300.0), Env::new(true, 1.0));
    nested.frame(0.0);
    nested.pointer_move(50.0, 50.0);

    // Start at top with an unmoved upward trackpad swipe so wheel_vertical_run does NOT latch page;
    // then reverse downward with a mid-swipe notched event within RUN_IDLE.
    let up_trackpad = web_px_input(0.0, -12.0, Some(0.0), Some(36.0), 1.0, Mods::default(), false);
    assert_eq!(web_wheel(nested.core_mut(), up_trackpad, false, false), (true, None));
    assert_eq!(scroll_offset(&nested, "page").0, 0.0);
    assert_eq!(scroll_offset(&nested, "strip").1, 0.0);
    assert!(!nested.frame(DT));

    let down_stray = web_px_input(0.0, 100.0, Some(0.0), Some(-120.0), 1.0, Mods::default(), false);
    assert_eq!(web_wheel(nested.core_mut(), down_stray, false, false), (true, None));
    assert_eq!(scroll_offset(&nested, "strip").1, 0.0, "strip must not hijack latched trackpad run");
    assert_eq!(scroll_offset(&nested, "page").0, 100.0, "outer page must scroll 1:1 immediately");
    assert!(!nested.frame(DT), "latched trackpad run must not start WheelEase");
}

#[test]
fn web_zoom_matrix_and_compound_hidpi_notches_recover_integer_ticks() {
    let plain = Mods::default();

    // Full Chromium browser zoom matrix (67%..=200%) plus compound `(os_scale, browser_zoom)`
    // ratios on Windows/Linux and macOS Retina.
    let zoom_cases = [
        // (delta_y, wheel_delta_y, scale, is_mac, expected_ticks)
        (100.0_f32 / 0.67, -179.0_f32, 0.67_f32, false, -1.0_f32), // 67% zoom
        (100.0 / 0.75, -160.0, 0.75, false, -1.0),                 // 75% zoom
        (100.0 / 0.8, -149.0, 0.8, false, -1.0),                   // 80% zoom (truncated lower ULP)
        (100.0 / 0.8, -150.0, 0.8, false, -1.0),                   // 80% zoom (exact)
        (100.0 / 0.9, -133.0, 0.9, false, -1.0),                   // 90% zoom
        (100.0 / 1.1, -109.0, 1.1, false, -1.0),                   // 110% zoom
        (100.0 / 1.25, -96.0, 1.25, false, -1.0),                  // 125% zoom
        (100.0 / (4.0 / 3.0), -89.0, 4.0 / 3.0, false, -1.0),      // 133% zoom (truncated lower ULP)
        (100.0 / (4.0 / 3.0), -90.0, 4.0 / 3.0, false, -1.0),      // 133% zoom (exact)
        (100.0 / 1.33, -90.0, 1.33, false, -1.0),                  // 133% zoom (decimal 1.33)
        (100.0 / 1.4, -85.0, 1.4, false, -1.0),                    // 140% zoom, 1 notch
        (200.0 / 1.4, -171.0, 1.4, false, -2.0),                   // 140% zoom, 2 notches
        (100.0 / 1.5, -80.0, 1.5, false, -1.0),                    // 150% zoom
        (100.0 / 1.75, -68.0, 1.75, false, -1.0),                  // 175% zoom, 1 notch
        (200.0 / 1.75, -137.0, 1.75, false, -2.0),                 // 175% zoom, 2 notches
        (100.0 / 2.0, -60.0, 2.0, false, -1.0),                    // 200% zoom
        // Compound (os_scale * browser_zoom)
        (100.0 / 1.25, -96.0, 1.5 * 1.25, false, -1.0),  // Windows/Linux 150% OS * 125% zoom = 1.875
        (100.0 / 1.4, -85.0, 1.25 * 1.4, false, -1.0),   // Windows/Linux 125% OS * 140% zoom = 1.75
        (100.0 / 1.4, -85.0, 2.0 * 1.4, true, -1.0),     // macOS 2.0x Retina * 140% zoom = 2.8
    ];
    for (dy, wdy, scale, is_mac, expected_ticks) in zoom_cases {
        let input = web_px_input(0.0, dy, Some(0.0), Some(wdy), scale, plain, is_mac);
        assert!(
            input.notch && !input.precise,
            "expected discrete notch for dy={dy}, wdy={wdy}, scale={scale}, mac={is_mac}: {input:?}",
        );
        assert_eq!(
            input.ticks,
            Some(expected_ticks),
            "unexpected tick count for dy={dy}, wdy={wdy}, scale={scale}, mac={is_mac}",
        );
    }

    // Horizontal Shift+wheel at 140% zoom (`wdx = -85`) classifies as a horizontal notch
    // (`ticks = Some(0.0)`) and eases horizontally.
    let shift = Mods { shift: true, ..Mods::default() };
    let dx_140 = 100.0_f32 / 1.4_f32;
    let horiz = web_px_input(dx_140, 0.0, Some(-85.0), Some(0.0), 1.4, shift, false);
    assert!(horiz.notch && !horiz.precise && horiz.ticks == Some(0.0));

    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.4));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    assert_eq!(web_wheel(rt.core_mut(), horiz, false, false), (true, None));
    assert!(rt.frame(DT), "horizontal 140% zoom notch must start XMotion::Wheel ease");
    assert!(rt.frame(DT));
    let mid_x = scroll_offset(&rt, "board").1;
    assert!(mid_x > 0.0 && mid_x < f64::from(dx_140), "expected mid-glide x in (0, {dx_140}), got {mid_x}");
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_offset(&rt, "board").1 - f64::from(dx_140)).abs() < 1e-2);
    assert_eq!(scroll_offset(&rt, "board").0, 0.0);
}

#[test]
fn web_truncation_boundary_trackpad_and_invalid_wheel_deltas_never_ease() {
    let plain = Mods::default();

    // Fast trackpad swipes hitting the `static_cast<int>(-3 * delta)` truncation boundary,
    // same-sign deltas, and non-integer `wheelDelta` values must all stay precise with zero ease.
    let cases = [
        (40.0_f32 / 1.4, -85.0_f32, 1.4_f32), // 140% zoom fast 40 px trackpad swipe (`-3 * 28.57 = -85.71`)
        (40.3, -120.0, 1.0),                  // 100% zoom truncation boundary (`-3 * 40.3 = -120.9`)
        (100.0, 120.0, 1.0),                  // same-sign deltaY and wheelDeltaY
        (100.0 / 1.4, -85.4, 1.4),            // non-integer wheelDeltaY
    ];
    for (dy, wdy, scale) in cases {
        let input = web_px_input(0.0, dy, Some(0.0), Some(wdy), scale, plain, false);
        assert!(
            input.precise && !input.notch && input.ticks.is_none(),
            "must stay precise for dy={dy}, wdy={wdy}, scale={scale}: {input:?}",
        );

        let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, scale));
        rt.frame(0.0);
        rt.pointer_move(100.0, 100.0);
        assert_eq!(web_wheel(rt.core_mut(), input, false, false), (true, None));
        assert!(
            (scroll_offset(&rt, "board").0 - f64::from(dy)).abs() < 1e-2,
            "rejected event must scroll 1:1 immediately for dy={dy}, wdy={wdy}, scale={scale}",
        );
        assert!(
            !rt.frame(DT),
            "rejected event must schedule zero WheelEase frames for dy={dy}, wdy={wdy}, scale={scale}",
        );
    }
}
