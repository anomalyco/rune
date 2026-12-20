use winit::dpi::PhysicalPosition;
use winit::event::MouseScrollDelta;
#[cfg(target_os = "macos")]
use winit::keyboard::ModifiersState;

use super::*;
use crate::{Cx, El, Env, GesturePhase, Runtime, WheelEvent, col, el};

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

fn send_wheel_for_platform(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: GesturePhase,
    scale: f32,
    is_macos: bool,
    is_win_or_linux: bool,
) {
    let points = 40.0;
    let (dx, dy) = crate::runtime::wheel_delta(to_wheel_scroll_delta(delta), scale, false, points);
    let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
    let (ticks, ticks_x) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (CompactOptF32::some(y), CompactOptF32::some(x)),
        MouseScrollDelta::PixelDelta(_) => (CompactOptF32::NONE, CompactOptF32::NONE),
    };
    let notch = line_delta_is_notch(delta, is_macos, is_win_or_linux);
    let _ = wheel_core(
        rt,
        WheelInput {
            dx,
            dy,
            ticks, ticks_x,
            unrouted_dy: None,
            page: false,
            mods: crate::Mods::default(),
            phase,
            cancelled: false,
            precise,
            notch,
            pinch: true, source: WheelSourceKind::Unknown,
        },
    );
}

#[test]
fn line_delta_is_notch_classifies_macos_windows_linux_and_other_platforms() {
    // macOS: AppKit sets hasPreciseScrollingDeltas == false (LineDelta) only for discrete
    // physical mouse wheels, whose OS-accelerated deltas are often fractional or multi-line.
    assert!(line_delta_is_notch(MouseScrollDelta::LineDelta(0.0, -0.3), true, false));
    assert!(line_delta_is_notch(MouseScrollDelta::LineDelta(0.0, -3.5), true, false));
    assert!(line_delta_is_notch(MouseScrollDelta::LineDelta(0.0, -1.0), true, false));
    assert!(line_delta_is_notch(MouseScrollDelta::LineDelta(-0.25, 0.0), true, false));
    // Trackpads, Magic Mouse, Mighty Mouse, and smooth-scroll utilities send PixelDelta.
    assert!(!line_delta_is_notch(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -12.0)),
        true,
        false,
    ));
    assert!(!line_delta_is_notch(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(-8.0, 0.0)),
        true,
        false,
    ));

    // Windows and Linux: whole lines are notched detents; fractions are precision touchpads
    // or free-spinning wheels.
    assert!(line_delta_is_notch(MouseScrollDelta::LineDelta(0.0, -3.0), false, true));
    assert!(line_delta_is_notch(MouseScrollDelta::LineDelta(1.0, 0.0), false, true));
    assert!(!line_delta_is_notch(MouseScrollDelta::LineDelta(0.0, -0.5), false, true));
    assert!(!line_delta_is_notch(MouseScrollDelta::LineDelta(0.0, -3.5), false, true));
    assert!(!line_delta_is_notch(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -40.0)),
        false,
        true,
    ));

    // Other platforms (e.g. web / iOS): never marked as desktop notched wheel here.
    assert!(!line_delta_is_notch(MouseScrollDelta::LineDelta(0.0, -1.0), false, false));
    assert!(!line_delta_is_notch(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -40.0)),
        false,
        false,
    ));
}

#[test]
fn fractional_macos_line_delta_eases_and_respects_reduced_motion_glide_toggle_and_trackpad() {
    // 1. Normal macOS fractional mouse-wheel deltas ease smoothly across frames under WheelCurve.
    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // First fractional notch: -0.3 lines * 40 pt = -12 pt -> target y = 12.0.
    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -0.3), GesturePhase::Moved, 1.0, true, false);
    assert!(rt.frame(DT), "first frame after macOS fractional notch must schedule easing");
    let first = scroll_offset(&rt, "board").0;
    assert!(first > 0.0 && first < 12.0, "ease must advance on its first frame, got {first}");

    // Stack an accelerated multi-line notch mid-ease: -3.5 lines * 40 pt = -140 pt -> target y = 152.0.
    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -3.5), GesturePhase::Moved, 1.0, true, false);
    assert!(rt.frame(DT), "second frame must still be easing");
    let mid = scroll_offset(&rt, "board").0;
    assert!(mid > first && mid < 152.0, "expected intermediate eased offset in ({first}, 152), got {mid}");

    let mut settled = false;
    for _ in 0..30 {
        if !rt.frame(DT) {
            settled = true;
            break;
        }
    }
    assert!(settled, "wheel ease must settle idle");
    assert!((scroll_offset(&rt, "board").0 - 152.0).abs() < 1e-3, "expected target 152.0, got {:?}", scroll_offset(&rt, "board"));

    // Horizontal fractional macOS line delta also eases smoothly and lands on target.
    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::LineDelta(-1.5, 0.0), GesturePhase::Moved, 1.0, true, false);
    assert!(rt.frame(DT), "horizontal macOS fractional notch must ease");
    assert!(rt.frame(DT), "horizontal ease must continue on next frame");
    let mid_x = scroll_offset(&rt, "board").1;
    assert!(mid_x > 0.0 && mid_x < 60.0, "expected intermediate horizontal offset in (0, 60), got {mid_x}");
    let mut x_settled = false;
    for _ in 0..30 {
        if !rt.frame(DT) {
            x_settled = true;
            break;
        }
    }
    assert!(x_settled, "horizontal wheel ease must settle idle");
    assert!((scroll_offset(&rt, "board").1 - 60.0).abs() < 1e-3, "expected horizontal target 60.0, got {:?}", scroll_offset(&rt, "board"));

    // 2. Trackpad / Magic Mouse PixelDelta with full Began -> Moved -> Ended phases stays 1:1.
    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)), GesturePhase::Began, 2.0, true, false);
    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)), GesturePhase::Moved, 2.0, true, false);
    assert_eq!(scroll_offset(&rt, "board").0, 176.0, "trackpad PixelDelta moves 1:1 immediately (-48 px / 2.0 = -24 pt)");
    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)), GesturePhase::Ended, 2.0, true, false);
    assert!(!rt.frame(DT), "trackpad PixelDelta must not start WheelCurve animation frames");
    assert_eq!(scroll_offset(&rt, "board").0, 176.0);

    // 3. Reduced motion lands fractional macOS notches instantly with no ease frames.
    let mut rt_rm = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    rt_rm.pointer_move(100.0, 100.0);
    send_wheel_for_platform(rt_rm.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.5), GesturePhase::Moved, 1.0, true, false);
    assert!(!rt_rm.frame(DT), "reduced_motion must land fractional notch without ease frames");
    assert_eq!(scroll_offset(&rt_rm, "board").0, 60.0);

    // 4. Runtime::set_wheel_glide(false) lands fractional macOS notches instantly too.
    let mut rt_off = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_off.set_wheel_glide(false);
    rt_off.frame(0.0);
    rt_off.pointer_move(100.0, 100.0);
    send_wheel_for_platform(rt_off.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.5), GesturePhase::Moved, 1.0, true, false);
    assert!(!rt_off.frame(DT), "set_wheel_glide(false) must land fractional notch without ease frames");
    assert_eq!(scroll_offset(&rt_off, "board").0, 60.0);

    // 5. Windows/Linux fractional LineDelta still moves 1:1 (unchanged), while whole-line eases.
    let mut rt_wl = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_wl.frame(0.0);
    rt_wl.pointer_move(100.0, 100.0);
    send_wheel_for_platform(rt_wl.core_mut(), MouseScrollDelta::LineDelta(0.0, -0.5), GesturePhase::Moved, 1.0, false, true);
    assert!(!rt_wl.frame(DT), "Windows/Linux fractional LineDelta must move 1:1 without easing");
    assert_eq!(scroll_offset(&rt_wl, "board").0, 20.0);
    // After RUN_IDLE (> 0.5 s), a whole-line Windows/Linux delta starts a notched ease.
    rt_wl.frame(1.0);
    send_wheel_for_platform(rt_wl.core_mut(), MouseScrollDelta::LineDelta(0.0, -3.0), GesturePhase::Moved, 1.0, false, true);
    assert!(rt_wl.frame(DT), "Windows/Linux whole-line LineDelta must ease");
}

#[test]
fn macos_on_wheel_first_refusal_receives_notch_flag_and_blocks_scroll() {
    #[derive(Default)]
    struct S { events: Vec<WheelEvent> }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("board")
                .size(200.0, 200.0)
                .scroll_xy()
                .on_wheel(|s: &mut S, ev, _| {
                    s.events.push(ev);
                    true
                })
                .child(el().size(2000.0, 2000.0)),
        )
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -0.3), GesturePhase::Moved, 1.0, true, false);
    send_wheel_for_platform(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -20.0)), GesturePhase::Moved, 1.0, true, false);
    assert!(!rt.frame(DT), "claimed wheel events must not start viewport easing");
    assert_eq!(scroll_offset(&rt, "board"), (0.0, 0.0));
    assert_eq!(rt.state.events.len(), 2);
    assert!(rt.state.events[0].notch && !rt.state.events[0].precise);
    assert!(!rt.state.events[1].notch && rt.state.events[1].precise);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_host_wheel_path_eases_fractional_lines_and_keeps_trackpad_pixel_deltas_unchanged() {
    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // Real winit -> host_events::wheel path with fractional macOS LineDelta (-0.3 * 40 = -12 pt).
    wheel(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -0.3), GesturePhase::Moved, 2.0, ModifiersState::empty());
    assert!(rt.frame(DT), "real macOS wheel() must ease fractional LineDelta");
    let first = scroll_offset(&rt, "board").0;
    assert!(first > 0.0 && first < 12.0, "ease must advance on its first frame, got {first}");

    // Second accelerated LineDelta (-3.5 * 40 = -140 pt -> total 152 pt).
    wheel(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -3.5), GesturePhase::Moved, 2.0, ModifiersState::empty());
    assert!(rt.frame(DT));
    let mid = scroll_offset(&rt, "board").0;
    assert!(mid > first && mid < 152.0, "expected intermediate eased offset in ({first}, 152), got {mid}");

    let mut settled = false;
    for _ in 0..30 {
        if !rt.frame(DT) {
            settled = true;
            break;
        }
    }
    assert!(settled);
    assert!((scroll_offset(&rt, "board").0 - 152.0).abs() < 1e-3);

    // Real winit -> host_events::wheel path with phased trackpad PixelDelta (-48 px / 2.0 = -24 pt).
    wheel(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)), GesturePhase::Began, 2.0, ModifiersState::empty());
    wheel(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)), GesturePhase::Moved, 2.0, ModifiersState::empty());
    assert_eq!(scroll_offset(&rt, "board").0, 176.0, "trackpad PixelDelta must move 1:1 immediately");
    wheel(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)), GesturePhase::Ended, 2.0, ModifiersState::empty());
    assert!(!rt.frame(DT), "trackpad PixelDelta must not animate on WheelCurve");
}

#[test]
fn web_firefox_line_delta_notches_ease_on_wheel_curve_and_pixel_deltas_stay_direct() {
    let send_web = |rt: &mut RuntimeCore, delta: MouseScrollDelta, is_mac: bool| {
        let (dx, dy) = crate::runtime::wheel_delta(to_wheel_scroll_delta(delta), 1.0, false, 40.0);
        let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
        let notch = line_delta_is_notch(delta, is_mac, !is_mac);
        let input = WheelInput {
            dx, dy, ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: crate::Mods::default(),
            phase: GesturePhase::Moved, cancelled: false, precise, notch, pinch: false, source: WheelSourceKind::Unknown,
        };
        web_wheel(rt, input, false, false)
    };

    // 1. Windows/Linux Firefox: whole 3-line detent (-120 pt) eases on WheelCurve instead of jumping in one frame.
    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    let (redraw, used) = send_web(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -3.0), false);
    assert!(redraw && used == Some(true));
    assert!(rt.frame(DT), "Firefox 3-line detent must schedule WheelCurve easing");
    let first = scroll_offset(&rt, "board").0;
    assert!(first > 0.0 && first < 120.0, "ease must advance on its first frame, got {first}");
    assert!(rt.frame(DT));
    let mid = scroll_offset(&rt, "board").0;
    assert!(mid > first && mid < 120.0, "expected intermediate eased offset in ({first}, 120), got {mid}");

    // Stacking a second 3-line detent mid-ease smoothly retargets to 240 pt.
    let (redraw, _) = send_web(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -3.0), false);
    assert!(redraw);
    let mut settled = false;
    for _ in 0..40 {
        if !rt.frame(DT) { settled = true; break; }
    }
    assert!(settled, "stacked Firefox wheel ease must settle idle");
    assert!((scroll_offset(&rt, "board").0 - 240.0).abs() < 1e-3);

    // 2. Chrome/Safari/trackpad PixelDelta moves 1:1 immediately with no ease frames.
    rt.frame(1.0); // past WheelLock RUN_IDLE
    let (redraw, _) = send_web(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -40.0)), false);
    assert!(redraw);
    assert_eq!(scroll_offset(&rt, "board").0, 280.0, "PixelDelta must land 1:1 immediately");
    assert!(!rt.frame(DT), "PixelDelta must not start WheelCurve easing");

    // 3. Windows/Linux fractional LineDelta stays 1:1; macOS Firefox fractional accelerated LineDelta eases.
    rt.frame(1.0);
    let (redraw, _) = send_web(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -0.5), false);
    assert!(redraw);
    assert_eq!(scroll_offset(&rt, "board").0, 300.0, "non-mac fractional LineDelta moves 1:1");
    assert!(!rt.frame(DT));

    rt.frame(1.0);
    let (redraw, _) = send_web(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.5), true);
    assert!(redraw);
    assert!(rt.frame(DT), "macOS Firefox fractional LineDelta must ease on WheelCurve");
    assert!(rt.frame(DT));
    let mac_mid = scroll_offset(&rt, "board").0;
    assert!(mac_mid > 300.0 && mac_mid < 360.0, "expected macOS ease in (300, 360), got {mac_mid}");
    for _ in 0..40 { if !rt.frame(DT) { break; } }
    assert!((scroll_offset(&rt, "board").0 - 360.0).abs() < 1e-3);
}

#[test]
fn web_gesture_start_only_claims_magnify_or_rotate_outside_document_and_fit_height() {
    #[derive(Default)]
    struct S { modal: bool }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.zoom(1.5);
        let mut root = col().size(400.0, 400.0)
            .child(el().key("plain").size(100.0, 50.0).hit())
            .child(col().key("scroller").size(100.0, 50.0).scroll_xy().child(el().size(100.0, 200.0)))
            .child(el().key("zoomable").size(100.0, 50.0).on_magnify(|_: &mut S, _, _| true))
            .child(el().key("any_zoom").size(100.0, 50.0).on_magnify_any(|_, _| true))
            .child(el().key("rotatable").size(100.0, 50.0).on_rotate(|_: &mut S, _, _| true))
            .child(el().key("inert_zoom").size(100.0, 50.0).inert().on_magnify(|_: &mut S, _, _| true));
        if s.modal {
            root = root.child(el().key("modal").size(400.0, 400.0).modal(false, |_: &mut S| {}).hit());
        }
        root
    }
    let mut rt = Runtime::new(S::default(), view, (600.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let at = |rt: &Runtime<S>, key: &str| {
        let (vx, vy) = rt.find(key).unwrap();
        // Convert back to CSS window points (zoom 1.5) and through window_point to test zoom scaling.
        window_point(rt.core(), vx * 1.5, vy * 1.5)
    };

    // Plain elements and plain scroll viewports leave Safari pinch-zoom untouched.
    assert!(!web_gesture_start(rt.core(), Some(at(&rt, "plain")), false, false));
    assert!(!web_gesture_start(rt.core(), Some(at(&rt, "scroller")), false, false));
    assert!(!web_gesture_start(rt.core(), Some(at(&rt, "inert_zoom")), false, false));

    // on_magnify, on_magnify_any, and on_rotate claim Safari pinch/rotation gestures.
    let zoom_pt = at(&rt, "zoomable");
    assert!(web_gesture_start(rt.core(), Some(zoom_pt), false, false));
    assert!(web_gesture_start(rt.core(), Some(at(&rt, "any_zoom")), false, false));
    assert!(web_gesture_start(rt.core(), Some(at(&rt, "rotatable")), false, false));

    // Document mode and fit_height canvases never prevent browser pinch-zoom.
    assert!(!web_gesture_start(rt.core(), Some(zoom_pt), true, false));
    assert!(!web_gesture_start(rt.core(), Some(zoom_pt), false, true));

    // Missing event coordinates fall back to rt.pointer().
    assert!(!web_gesture_start(rt.core(), None, false, false), "no pointer -> unclaimed");
    rt.pointer_move(zoom_pt.0, zoom_pt.1);
    assert!(web_gesture_start(rt.core(), None, false, false), "pointer over on_magnify -> claimed");
    let plain_pt = at(&rt, "plain");
    rt.pointer_move(plain_pt.0, plain_pt.1);
    assert!(!web_gesture_start(rt.core(), None, false, false), "pointer over plain -> unclaimed");

    // An open modal blocks underlying on_magnify elements.
    rt.update(|s, _| s.modal = true);
    rt.frame(0.0);
    assert!(!web_gesture_start(rt.core(), Some(zoom_pt), false, false), "modal blocks underlying on_magnify");
}

#[test]
fn app_wheel_line_and_glide_apply_to_notches_while_touchpad_and_pinch_keep_defaults() {
    #[derive(Default)]
    struct S { magnified: Vec<f32> }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("board")
                .size(200.0, 200.0)
                .scroll_xy()
                .on_magnify(|s: &mut S, ev, _| {
                    s.magnified.push(ev.delta);
                    true
                })
                .child(el().size(2000.0, 2000.0)),
        )
    }
    let spec = crate::AppSpec::new("wheel-cfg", (200.0, 200.0), S::default, view);
    let mut rt = crate::App::new(spec)
        .wheel_line(60.0)
        .wheel_glide(false)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // 1. One vertical wheel notch scrolls 60 pt immediately with no glide frames.
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::LineDelta(0.0, -1.0),
        GesturePhase::Moved,
        2.0,
        crate::Mods::default(),
    );
    assert!(!rt.frame(DT), "wheel_glide(false) must land notch without ease frames");
    assert_eq!(scroll_offset(&rt, "board"), (60.0, 0.0));

    // 2. Half-detent high-res wheel scrolls 30 pt immediately.
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::LineDelta(0.0, -0.5),
        GesturePhase::Moved,
        2.0,
        crate::Mods::default(),
    );
    assert!(!rt.frame(DT));
    assert_eq!(scroll_offset(&rt, "board"), (90.0, 0.0));

    // 3. Horizontal line delta scrolls 60 pt immediately.
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::LineDelta(-1.0, 0.0),
        GesturePhase::Moved,
        2.0,
        crate::Mods::default(),
    );
    assert!(!rt.frame(DT));
    assert_eq!(scroll_offset(&rt, "board"), (90.0, 60.0));

    // 4. Touchpad PixelDelta keeps its exact point delta (-48 px / 2.0 = -24 pt -> +24 pt).
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
        GesturePhase::Began,
        2.0,
        crate::Mods::default(),
    );
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)),
        GesturePhase::Moved,
        2.0,
        crate::Mods::default(),
    );
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
        GesturePhase::Ended,
        2.0,
        crate::Mods::default(),
    );
    assert!(!rt.frame(DT));
    assert_eq!(scroll_offset(&rt, "board"), (114.0, 60.0));

    // 5. Off macOS, Ctrl + mouse wheel pinch still zooms by 1.2x (+0.2) per notch regardless of
    //    wheel_line; on macOS, Ctrl + LineDelta scrolls instead of synthesizing pinch_wheel.
    let ctrl = crate::Mods { ctrl: true, ..crate::Mods::default() };
    let ctrl_outcome = wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::LineDelta(0.0, 1.0),
        GesturePhase::Moved,
        2.0,
        ctrl,
    );
    rt.frame(0.0);
    if cfg!(target_os = "macos") {
        assert_eq!(ctrl_outcome, WheelOutcome::Scrolled);
        assert!(rt.state.magnified.is_empty());
        assert_eq!(scroll_offset(&rt, "board"), (54.0, 60.0));
    } else {
        assert_eq!(ctrl_outcome, WheelOutcome::Pinched);
        assert_eq!(rt.state.magnified.len(), 1);
        assert!((rt.state.magnified[0] - 0.2).abs() < 1e-4, "expected +0.2 pinch delta, got {:?}", rt.state.magnified);
    }
    // 6. With default wheel_glide(true) + wheel_line(60.0), a whole notch eases and lands at 60 pt.
    let mut rt_glide = crate::App::new(crate::AppSpec::new("wheel-glide", (200.0, 200.0), || (), board_view))
        .wheel_line(60.0)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt_glide.frame(0.0);
    rt_glide.pointer_move(100.0, 100.0);
    wheel_from_delta(
        rt_glide.core_mut(),
        MouseScrollDelta::LineDelta(0.0, -1.0),
        GesturePhase::Moved,
        1.0,
        crate::Mods::default(),
    );
    assert!(rt_glide.frame(DT), "default wheel_glide(true) must ease whole notch");
    let mut settled = false;
    for _ in 0..30 {
        if !rt_glide.frame(DT) {
            settled = true;
            break;
        }
    }
    assert!(settled, "wheel ease must settle");
    assert!((scroll_offset(&rt_glide, "board").0 - 60.0).abs() < 1e-3);
}

#[test]
fn shift_keeps_pixel_delta_vertical_in_on_wheel_and_turns_line_delta() {
    #[derive(Default)]
    struct S {
        seen: Vec<(f32, f32, bool, GesturePhase, bool)>,
        consume: bool,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).child(
            col().key("board").size(200.0, 200.0).scroll_xy()
                .on_wheel(|s: &mut S, ev, _| {
                    s.seen.push((ev.dx, ev.dy, ev.mods.shift, ev.phase, ev.precise));
                    s.consume
                })
                .child(el().size(2000.0, 2000.0)),
        )
    }

    let mut rt = Runtime::new(S { seen: Vec::new(), consume: true }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    let shift = crate::Mods { shift: true, ..crate::Mods::default() };

    // Vertical touchpad PixelDelta with Shift stays vertical in on_wheel across Began and Moved.
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)),
        GesturePhase::Began,
        2.0,
        shift,
    );
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -24.0)),
        GesturePhase::Moved,
        2.0,
        shift,
    );
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
        GesturePhase::Ended,
        2.0,
        shift,
    );
    // Sideways touchpad PixelDelta with Shift stays horizontal, distinct from vertical.
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(-48.0, 0.0)),
        GesturePhase::Began,
        2.0,
        shift,
    );
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
        GesturePhase::Ended,
        2.0,
        shift,
    );
    // Advance past WheelLock RUN_IDLE (0.5 s) so the prior touchpad PixelDelta sequence does not
    // latch DeltaKind::Precise onto the subsequent discrete mouse-wheel LineDelta.
    rt.frame(1.0);
    // Mouse-wheel LineDelta with Shift still turns horizontal where SHIFT_TURNS_WHEEL is true.
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::LineDelta(0.0, -1.0),
        GesturePhase::Moved,
        2.0,
        shift,
    );
    rt.frame(DT);

    assert_eq!(rt.state.seen[0], (0.0, -24.0, true, GesturePhase::Began, true));
    assert_eq!(rt.state.seen[1], (0.0, -12.0, true, GesturePhase::Moved, true));
    assert_eq!(rt.state.seen[3], (-24.0, 0.0, true, GesturePhase::Began, true));
    let line = rt.state.seen[5];
    if crate::runtime::SHIFT_TURNS_WHEEL {
        assert!(line.0 < 0.0 && line.1 == 0.0 && line.2 && !line.4, "Shift + LineDelta turns horizontal: {line:?}");
    } else {
        assert!(line.0 == 0.0 && line.1 < 0.0 && line.2 && !line.4, "macOS leaves LineDelta to AppKit: {line:?}");
    }

    // Unhandled vertical Shift + PixelDelta still falls through to shift_scroll_delta.
    rt.state.consume = false;
    wheel_from_delta(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)),
        GesturePhase::Began,
        2.0,
        shift,
    );
    rt.frame(DT);
    if crate::runtime::SHIFT_TURNS_WHEEL {
        assert_eq!(scroll_offset(&rt, "board"), (0.0, 24.0));
    } else {
        assert_eq!(scroll_offset(&rt, "board"), (24.0, 0.0));
    }
}

#[test]
fn windows_wheel_metadata_preserves_ticks_unrouted_dy_and_page_across_shift_and_zoom() {
    #[derive(Default)]
    struct S { seen: Vec<WheelEvent> }
    // Window viewport 800x400 at zoom 2.0 -> view viewport 400x200; scroller is 300x120 view pt.
    fn view(_: &S, cx: &mut Cx<S>) -> El {
        cx.zoom(2.0);
        col().size(400.0, 200.0).child(
            col().key("scroller").size(300.0, 120.0).scroll_xy()
                .on_wheel(|s: &mut S, ev, _| { s.seen.push(ev); true })
                .child(el().size(2000.0, 2000.0)),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (800.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 50.0);

    let plain = crate::Mods::default();
    let shift = crate::Mods { shift: true, ..plain };
    let ctrl_shift = crate::Mods { ctrl: true, shift: true, ..plain };

    // 1. Standard 3 scroll lines (100 window pt = 50 view pt at zoom 2.0), unshifted.
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, plain, 3);
    // 2. Shift + vertical line delta routes into dx, preserving ticks and view-point unrouted_dy.
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, shift, 3);
    // 3. Shift + native horizontal wheel keeps unrouted_dy == None and ticks == Some(0.0).
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(-1.0, 0.0), GesturePhase::Moved, 2.0, shift, 1);
    rt.frame(1.0); // Past WheelLock RUN_IDLE (0.5 s) so fractional detent classifies as notch == false.
    // 4. Fractional high-resolution detent under Shift keeps exact ticks and notch == false.
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -0.25), GesturePhase::Moved, 2.0, shift, 3);
    // 5. PixelDelta (trackpad) has ticks == None, unrouted_dy == None, page == false even with Shift.
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)), GesturePhase::Moved, 2.0, shift, 3);
    rt.frame(1.0); // Past WheelLock RUN_IDLE (0.5 s) so subsequent notched detents keep notch/ticks.
    // 6. Ctrl + Shift stays vertical (no Shift swap).
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, ctrl_shift, 3);
    // 7. WHEEL_PAGESCROLL (u32::MAX) without Shift uses vertical scroller height (120 * 0.875 = 105 view pt).
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, plain, u32::MAX);
    // 8. WHEEL_PAGESCROLL with Shift routes width (300 * 0.875 = 262.5) to dx and height (-105) to unrouted_dy.
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, shift, u32::MAX);
    // 9. Native horizontal LineDelta with identical (-50, 0) stays distinct from Shift-routed vertical and never sets page == true.
    assert!(!rt.core().resolve_windows_wheel_points(crate::runtime::WheelScrollDelta::Line(-1.0, 0.0), u32::MAX, true).2);
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(-1.0, 0.0), GesturePhase::Moved, 2.0, shift, 3);
    // 10. Explicit wheel_line override disables WHEEL_PAGESCROLL expansion (page == false).
    rt.core_mut().set_wheel_line(Some(60.0));
    windows_wheel_from_delta_with_count(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, shift, u32::MAX);
    rt.frame(DT);

    let ev = &rt.state.seen;
    assert_eq!(ev.len(), 10);
    let near = |a: f32, b: f32| (a - b).abs() < 1e-4;

    assert!(near(ev[0].dx, 0.0) && near(ev[0].dy, -50.0) && ev[0].ticks == Some(-1.0) && ev[0].ticks_x == Some(0.0) && ev[0].unrouted_dy.is_none() && !ev[0].page);
    assert!(near(ev[1].dx, -50.0) && near(ev[1].dy, 0.0) && ev[1].ticks == Some(-1.0) && ev[1].ticks_x == Some(0.0) && ev[1].unrouted_dy.is_some_and(|d| near(d, -50.0)) && !ev[1].page);
    assert!(near(ev[2].dx, -(50.0 / 3.0)) && near(ev[2].dy, 0.0) && ev[2].ticks == Some(0.0) && ev[2].ticks_x == Some(-1.0) && ev[2].unrouted_dy.is_none() && !ev[2].page);
    assert!(near(ev[3].dx, -12.5) && near(ev[3].dy, 0.0) && ev[3].ticks == Some(-0.25) && ev[3].ticks_x == Some(0.0) && ev[3].unrouted_dy.is_some_and(|d| near(d, -12.5)) && !ev[3].page && !ev[3].notch);
    assert!(near(ev[4].dx, 0.0) && near(ev[4].dy, -12.0) && ev[4].ticks.is_none() && ev[4].ticks_x.is_none() && ev[4].unrouted_dy.is_none() && !ev[4].page && ev[4].precise);
    assert!(near(ev[5].dx, 0.0) && near(ev[5].dy, -50.0) && ev[5].ticks == Some(-1.0) && ev[5].ticks_x == Some(0.0) && ev[5].unrouted_dy.is_none() && !ev[5].page);
    assert!(near(ev[6].dx, 0.0) && near(ev[6].dy, -105.0) && ev[6].ticks == Some(-1.0) && ev[6].ticks_x == Some(0.0) && ev[6].unrouted_dy.is_none() && ev[6].page);
    assert!(near(ev[7].dx, -262.5) && near(ev[7].dy, 0.0) && ev[7].ticks == Some(-1.0) && ev[7].ticks_x == Some(0.0) && ev[7].unrouted_dy.is_some_and(|d| near(d, -105.0)) && ev[7].page);
    assert!(near(ev[8].dx, -50.0) && near(ev[8].dy, 0.0) && ev[8].ticks == Some(0.0) && ev[8].ticks_x == Some(-1.0) && ev[8].unrouted_dy.is_none() && !ev[8].page);
    assert!(near(ev[9].dx, -30.0) && near(ev[9].dy, 0.0) && ev[9].ticks == Some(-1.0) && ev[9].ticks_x == Some(0.0) && ev[9].unrouted_dy.is_some_and(|d| near(d, -30.0)) && !ev[9].page);
}

#[test]
fn wheel_from_delta_and_web_helpers_populate_metadata_with_zoom() {
    #[derive(Default)]
    struct S { seen: Vec<WheelEvent> }
    fn view(_: &S, cx: &mut Cx<S>) -> El {
        cx.zoom(2.0);
        el().size(200.0, 100.0).hit().on_wheel(|s: &mut S, ev, _| { s.seen.push(ev); true })
    }
    let mut rt = Runtime::new(S::default(), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_wheel_line(Some(60.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 50.0);

    let plain = crate::Mods::default();
    let shift = crate::Mods { shift: true, ..plain };

    // Native wheel_from_delta with wheel_line(60.0) at zoom 2.0 -> 30 view pt per notch.
    wheel_from_delta(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 1.0, shift);
    wheel_from_delta(rt.core_mut(), MouseScrollDelta::LineDelta(-1.0, 0.0), GesturePhase::Moved, 1.0, shift);

    // Web DOM_DELTA_PAGE (400x200 window, zoom 2.0 -> 200x100 view: h page = 87.5, w page = 175).
    let p_plain = wheel_page_input(rt.core(), 0.0, -1.0, plain, false);
    assert!(web_wheel(rt.core_mut(), p_plain, false, false).0);
    let p_shift = wheel_page_input(rt.core(), 0.0, -1.0, shift, true);
    assert!(web_wheel(rt.core_mut(), p_shift, false, false).0);
    let p_horiz = wheel_page_input(rt.core(), -1.0, 0.0, shift, true);
    assert!(web_wheel(rt.core_mut(), p_horiz, false, false).0);

    // Web DOM_DELTA_LINE (Firefox non-macOS vs macOS) and DOM_DELTA_PIXEL (non-macOS Shift swap).
    let w_line_win = web_mouse_wheel_input(MouseScrollDelta::LineDelta(0.0, -3.0), GesturePhase::Moved, 1.0, shift, false, 40.0);
    assert!(web_wheel(rt.core_mut(), w_line_win, false, false).0);
    let w_line_mac = web_mouse_wheel_input(MouseScrollDelta::LineDelta(0.0, -3.0), GesturePhase::Moved, 1.0, shift, true, 40.0);
    assert!(web_wheel(rt.core_mut(), w_line_mac, false, false).0);
    let w_px_swap = web_mouse_wheel_input(MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -40.0)), GesturePhase::Moved, 1.0, shift, false, 40.0);
    assert!(web_wheel(rt.core_mut(), w_px_swap, false, false).0);
    let w_px_horiz = web_mouse_wheel_input(MouseScrollDelta::PixelDelta(PhysicalPosition::new(-40.0, 0.0)), GesturePhase::Moved, 1.0, shift, false, 40.0);
    assert!(web_wheel(rt.core_mut(), w_px_horiz, false, false).0);
    rt.frame(DT);

    let ev = &rt.state.seen;
    assert_eq!(ev.len(), 9);
    let near = |a: f32, b: f32| (a - b).abs() < 1e-4;

    if crate::runtime::SHIFT_TURNS_WHEEL {
        assert!(near(ev[0].dx, -30.0) && near(ev[0].dy, 0.0) && ev[0].ticks == Some(-1.0) && ev[0].ticks_x == Some(0.0) && ev[0].unrouted_dy.is_some_and(|d| near(d, -30.0)) && !ev[0].page);
    } else {
        assert!(near(ev[0].dx, 0.0) && near(ev[0].dy, -30.0) && ev[0].ticks == Some(-1.0) && ev[0].ticks_x == Some(0.0) && ev[0].unrouted_dy.is_none() && !ev[0].page);
    }
    assert!(near(ev[1].dx, -30.0) && near(ev[1].dy, 0.0) && ev[1].ticks == Some(0.0) && ev[1].ticks_x == Some(-1.0) && ev[1].unrouted_dy.is_none() && !ev[1].page);

    assert!(near(ev[2].dx, 0.0) && near(ev[2].dy, -87.5) && ev[2].ticks == Some(-1.0) && ev[2].ticks_x == Some(0.0) && ev[2].unrouted_dy.is_none() && ev[2].page);
    assert!(near(ev[3].dx, -175.0) && near(ev[3].dy, 0.0) && ev[3].ticks == Some(-1.0) && ev[3].ticks_x == Some(0.0) && ev[3].unrouted_dy.is_some_and(|d| near(d, -87.5)) && ev[3].page);
    assert!(near(ev[4].dx, -175.0) && near(ev[4].dy, 0.0) && ev[4].ticks == Some(0.0) && ev[4].ticks_x == Some(-1.0) && ev[4].unrouted_dy.is_none() && ev[4].page);

    assert!(near(ev[5].dx, -60.0) && near(ev[5].dy, 0.0) && ev[5].ticks == Some(-3.0) && ev[5].ticks_x == Some(0.0) && ev[5].unrouted_dy.is_some_and(|d| near(d, -60.0)) && !ev[5].page && ev[5].notch);
    assert!(near(ev[6].dx, 0.0) && near(ev[6].dy, -60.0) && ev[6].ticks == Some(-3.0) && ev[6].ticks_x == Some(0.0) && ev[6].unrouted_dy.is_none() && !ev[6].page && ev[6].notch);
    assert!(near(ev[7].dx, -20.0) && near(ev[7].dy, 0.0) && ev[7].ticks.is_none() && ev[7].ticks_x.is_none() && ev[7].unrouted_dy.is_some_and(|d| near(d, -20.0)) && !ev[7].page && ev[7].precise);
    assert!(near(ev[8].dx, -20.0) && near(ev[8].dy, 0.0) && ev[8].ticks.is_none() && ev[8].ticks_x.is_none() && ev[8].unrouted_dy.is_none() && !ev[8].page && ev[8].precise);
}

#[test]
fn ctrl_wheel_line_delta_uses_chrome_notch_step_and_keeps_pixel_delta_scale() {
    #[derive(Default)]
    struct S { pinches: Vec<crate::MagnifyEvent> }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 200.0).hit()
            .on_magnify(|s: &mut S, ev, _| { s.pinches.push(ev); true })
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 50.0);

    // One forward notch zooms in by Chrome's 1.2x step (+0.2), independent of OS scroll lines.
    wheel(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, 1.0), GesturePhase::Moved, 1.0, ModifiersState::CONTROL);
    // One backward notch zooms out by 1/1.2x (-1/6) so forward + backward round-trips cleanly.
    wheel(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 1.0, ModifiersState::CONTROL);
    // Pixel-precise Ctrl+wheel keeps dy / 200.0 (at scale 2.0, physical 40 -> 20 pt -> 0.1).
    wheel(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 40.0)), GesturePhase::Moved, 2.0, ModifiersState::CONTROL);
    // Horizontal line-delta wheel does not pinch.
    wheel(rt.core_mut(), MouseScrollDelta::LineDelta(1.0, 0.0), GesturePhase::Moved, 1.0, ModifiersState::CONTROL);
    let ctrl = crate::Mods { ctrl: true, ..crate::Mods::default() };
    let pinch_in = |dx, dy, ticks, page, precise, notch| WheelInput { dx, dy, ticks: CompactOptF32::from_option(ticks), ticks_x: CompactOptF32::NONE, unrouted_dy: None, page, mods: ctrl, phase: GesturePhase::Moved, cancelled: false, precise, notch, pinch: true, source: WheelSourceKind::Unknown };
    if cfg!(target_os = "macos") {
        rt.frame(0.0);
        assert!(rt.state.pinches.is_empty(), "macOS Ctrl+wheel must not synthesize pinch_wheel");
        for (input, want) in [
            (pinch_in(0.0, 40.0, Some(1.0), false, false, true), WheelOutcome::Pinched),
            (pinch_in(0.0, -40.0, Some(-1.0), false, false, true), WheelOutcome::Pinched),
            (pinch_in(0.0, 20.0, None, false, true, false), WheelOutcome::Pinched),
            (pinch_in(40.0, 0.0, Some(0.0), false, false, true), WheelOutcome::Scrolled),
        ] {
            assert_eq!(wheel_core(rt.core_mut(), input), want);
        }
    }
    // Line-delta Ctrl+wheel is independent of scroll-line pixel distance (e.g. WHEEL_PAGESCROLL or 0 lines).
    assert_eq!(wheel_core(rt.core_mut(), pinch_in(0.0, 700.0, Some(1.0), true, false, true)), WheelOutcome::Pinched);
    assert_eq!(wheel_core(rt.core_mut(), pinch_in(0.0, 0.0, Some(1.0), false, false, true)), WheelOutcome::Pinched);
    rt.frame(0.0);

    assert_eq!(rt.state.pinches.len(), 5);
    let (fwd, back, px, page, zero_lines) = (
        rt.state.pinches[0],
        rt.state.pinches[1],
        rt.state.pinches[2],
        rt.state.pinches[3],
        rt.state.pinches[4],
    );
    assert!(fwd.wheel && back.wheel && px.wheel && page.wheel && zero_lines.wheel);
    assert_eq!((fwd.ticks, back.ticks, px.ticks, page.ticks, zero_lines.ticks), (Some(1.0), Some(-1.0), None, Some(1.0), Some(1.0)));
    assert!((fwd.delta - 0.2).abs() < 1e-5, "forward notch delta should be +0.2, got {}", fwd.delta);
    assert!(((1.0 + fwd.delta) * (1.0 + back.delta) - 1.0).abs() < 1e-5, "forward + backward must round-trip: fwd={}, back={}", fwd.delta, back.delta);
    assert!((px.delta - 0.1).abs() < 1e-5, "PixelDelta keeps dy / 200.0, got {}", px.delta);
    assert!((page.delta - 0.2).abs() < 1e-5, "page-scroll dy does not inflate Ctrl+wheel zoom, got {}", page.delta);
    assert!((zero_lines.delta - 0.2).abs() < 1e-5, "zero scroll lines still zooms by 1.2x per tick, got {}", zero_lines.delta);
}

#[test]
fn ctrl_option_wheel_scrolls_while_plain_ctrl_wheel_and_trackpad_pinch_magnify() {
    #[derive(Default)]
    struct S {
        magnified: Vec<(f32, bool, Option<f32>)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 200.0)
            .on_magnify(|s: &mut S, ev, _| {
                s.magnified.push((ev.delta, ev.wheel, ev.ticks));
                true
            })
            .child(
                col()
                    .key("board")
                    .size(200.0, 200.0)
                    .scroll_xy()
                    .child(el().size(2000.0, 2000.0).on_magnify(|s: &mut S, ev, _| {
                        s.magnified.push((ev.delta, ev.wheel, ev.ticks));
                        true
                    })),
            )
    }
    let spec = crate::AppSpec::new("ctrl-option-wheel", (200.0, 200.0), S::default, view);
    let mut rt = crate::App::new(spec)
        .wheel_line(60.0)
        .wheel_glide(false)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    let plain = crate::Mods::default();
    let ctrl = crate::Mods { ctrl: true, ..plain };
    let alt = crate::Mods { alt: true, ..plain };
    let ctrl_alt = crate::Mods { ctrl: true, alt: true, ..plain };

    // Native delta pinch policy: disabled on macOS (#5231), enabled on Windows/Linux.
    assert!(!delta_pinch_enabled(true));
    assert!(delta_pinch_enabled(false));

    // 1. Baseline plain wheel displacement (60 pt line notch + 24 pt pixel delta).
    assert_eq!(
        wheel_from_delta(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, plain),
        WheelOutcome::Scrolled,
    );
    assert_eq!(
        wheel_from_delta(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)), GesturePhase::Moved, 2.0, plain),
        WheelOutcome::Scrolled,
    );
    rt.frame(DT);
    assert!(rt.state.magnified.is_empty());
    assert_eq!(scroll_offset(&rt, "board"), (84.0, 0.0));

    // 2. Ctrl+Option+wheel routes to normal scroll with identical displacement and zero on_magnify
    //    across native wheel_from_delta, pinch-enabled wheel_core, wheel_precise_step, and web_wheel.
    assert_eq!(
        wheel_from_delta(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, ctrl_alt),
        WheelOutcome::Scrolled,
    );
    assert_eq!(
        wheel_from_delta(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -48.0)), GesturePhase::Moved, 2.0, ctrl_alt),
        WheelOutcome::Scrolled,
    );
    assert_eq!(
        wheel_core(
            rt.core_mut(),
            WheelInput {
                dx: 0.0,
                dy: -60.0,
                ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0),
                unrouted_dy: None,
                page: false,
                mods: ctrl_alt,
                phase: GesturePhase::Moved,
                cancelled: false,
                precise: false,
                notch: true,
                pinch: true, source: WheelSourceKind::Unknown,
            },
        ),
        WheelOutcome::Scrolled,
    );
    assert_eq!(
        wheel_precise_step(rt.core_mut(), 0.0, -48.0, GesturePhase::Moved, false, false, 2.0, ctrl_alt),
        WheelOutcome::Scrolled,
    );
    let web_ctrl_alt = web_mouse_wheel_input(MouseScrollDelta::LineDelta(0.0, -1.0), GesturePhase::Moved, 2.0, ctrl_alt, true, 60.0);
    assert_eq!(web_wheel(rt.core_mut(), web_ctrl_alt, false, false), (true, Some(true)));
    rt.frame(DT);
    assert!(rt.state.magnified.is_empty(), "Ctrl+Option+wheel must never fire on_magnify");
    assert_eq!(scroll_offset(&rt, "board"), (312.0, 0.0));

    // 3. macOS Control+wheel (pinch: false) also scrolls normally when an ancestor has on_magnify (#5231).
    assert_eq!(
        wheel_core(
            rt.core_mut(),
            WheelInput {
                dx: 0.0,
                dy: -60.0,
                ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0),
                unrouted_dy: None,
                page: false,
                mods: ctrl,
                phase: GesturePhase::Moved,
                cancelled: false,
                precise: false,
                notch: true,
                pinch: false, source: WheelSourceKind::Unknown,
            },
        ),
        WheelOutcome::Scrolled,
    );
    rt.frame(DT);
    assert!(rt.state.magnified.is_empty());
    assert_eq!(scroll_offset(&rt, "board"), (372.0, 0.0));

    // 4. Plain Ctrl+wheel (without Option) triggers on_magnify on non-macOS hosts and pinch-enabled
    //    paths (wheel_core with pinch: true, wheel_precise_step, web_wheel), and scrolls on macOS.
    let native_ctrl_line = wheel_from_delta(rt.core_mut(), MouseScrollDelta::LineDelta(0.0, 1.0), GesturePhase::Moved, 2.0, ctrl);
    let native_ctrl_px = wheel_from_delta(rt.core_mut(), MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 48.0)), GesturePhase::Moved, 2.0, ctrl);
    rt.frame(DT);
    if cfg!(target_os = "macos") {
        assert_eq!((native_ctrl_line, native_ctrl_px), (WheelOutcome::Scrolled, WheelOutcome::Scrolled));
        assert!(rt.state.magnified.is_empty());
        assert_eq!(scroll_offset(&rt, "board"), (288.0, 0.0));
    } else {
        assert_eq!((native_ctrl_line, native_ctrl_px), (WheelOutcome::Pinched, WheelOutcome::Pinched));
        assert_eq!(rt.state.magnified.len(), 2);
        assert!((rt.state.magnified[0].0 - 0.2).abs() < 1e-4 && rt.state.magnified[0].1 && rt.state.magnified[0].2 == Some(1.0));
        assert!((rt.state.magnified[1].0 - 0.12).abs() < 1e-4 && rt.state.magnified[1].1 && rt.state.magnified[1].2.is_none());
        assert_eq!(scroll_offset(&rt, "board"), (372.0, 0.0));
    }

    let offset_before_pinch = scroll_offset(&rt, "board");
    rt.state.magnified.clear();
    assert_eq!(
        wheel_core(
            rt.core_mut(),
            WheelInput {
                dx: 0.0,
                dy: 60.0,
                ticks: CompactOptF32::some(1.0), ticks_x: CompactOptF32::some(0.0),
                unrouted_dy: None,
                page: false,
                mods: ctrl,
                phase: GesturePhase::Moved,
                cancelled: false,
                precise: false,
                notch: true,
                pinch: true, source: WheelSourceKind::Unknown,
            },
        ),
        WheelOutcome::Pinched,
    );
    assert_eq!(
        wheel_precise_step(rt.core_mut(), 0.0, 48.0, GesturePhase::Moved, false, false, 2.0, ctrl),
        WheelOutcome::Pinched,
    );
    let web_ctrl = web_mouse_wheel_input(MouseScrollDelta::LineDelta(0.0, 1.0), GesturePhase::Moved, 2.0, ctrl, false, 60.0);
    assert_eq!(web_wheel(rt.core_mut(), web_ctrl, false, false), (true, Some(true)));
    rt.frame(0.0);
    assert_eq!(scroll_offset(&rt, "board"), offset_before_pinch);
    assert_eq!(rt.state.magnified.len(), 3);
    assert!(rt.state.magnified.iter().all(|&(d, w, _)| d > 0.0 && w));
    assert_eq!([rt.state.magnified[0].2, rt.state.magnified[1].2, rt.state.magnified[2].2], [Some(1.0), None, Some(1.0)]);

    // 5. True trackpad pinch (PinchGesture -> magnify) still triggers on_magnify even with Option
    //    or Ctrl+Option held.
    rt.state.magnified.clear();
    for held in [alt, ctrl_alt] {
        rt.physical_input(crate::PhysicalInput::Modifiers(held));
        assert!(magnify(rt.core_mut(), 0.0, GesturePhase::Began, false));
        assert!(magnify(rt.core_mut(), 0.15, GesturePhase::Moved, false));
        assert!(magnify(rt.core_mut(), 0.0, GesturePhase::Ended, false));
        rt.frame(0.0);
    }
    assert_eq!(rt.state.magnified.len(), 6);
    assert!(rt.state.magnified.iter().all(|&(_, w, t)| !w && t.is_none()));
    assert!((rt.state.magnified[1].0 - 0.15).abs() < 1e-5);
    assert!((rt.state.magnified[4].0 - 0.15).abs() < 1e-5);
}
