use std::cell::Cell;
use std::rc::Rc;

use rune_win32::Win32::UI::WindowsAndMessaging::{
    NID_EXTERNAL_PEN, NID_EXTERNAL_TOUCH, NID_INTEGRATED_PEN, NID_INTEGRATED_TOUCH, NID_MULTI_INPUT,
    NID_READY,
};
use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, Touch, TouchPhase as WinitTouchPhase};
use winit::platform::windows::{
    Win32PenInfo, Win32PointerSample, Win32TouchInfo, with_win32_pointer_sample_for_test,
};

use super::{
    PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE, PEN_MASK_ROTATION,
    PEN_MASK_TILT_X, PEN_MASK_TILT_Y, POINTER_DEVICE_PRODUCT_STRING_MAX,
    POINTER_DEVICE_TYPE_TOUCH, PointerDeviceInfo, PromotedSource, RawPenInfo, RawTouchInfo,
    SystemTouchMetrics, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE, classify_extra_info,
    current_touch_telemetry, has_only_virtual_touch_devices, has_touch_digitizer,
    is_tablet_posture, is_tablet_posture_with_devices, is_tablet_setting_change_area,
    is_virtual_digitizer_product, pen_info_to_telemetry, touch_info_to_telemetry,
};
use crate::runtime::PrimaryPointer;
use crate::{Cx, El, Env, Runtime, col, el, text};

#[test]
fn system_touch_metrics_classify_digitizer_and_tablet_posture() {
    let desktop_no_touch = SystemTouchMetrics {
        max_touches: 0,
        digitizer: 0,
        slate_mode: 1,
        mouse_present: 1,
    };
    assert!(!has_touch_digitizer(desktop_no_touch));
    assert!(!is_tablet_posture(desktop_no_touch));

    let no_touch_slate_zero = SystemTouchMetrics { slate_mode: 0, mouse_present: 0, ..desktop_no_touch };
    assert!(!has_touch_digitizer(no_touch_slate_zero));
    assert!(!is_tablet_posture(no_touch_slate_zero));

    let pen_only = SystemTouchMetrics {
        max_touches: 1,
        digitizer: NID_READY | NID_INTEGRATED_PEN | NID_EXTERNAL_PEN,
        slate_mode: 0,
        mouse_present: 0,
    };
    assert!(!has_touch_digitizer(pen_only));
    assert!(!is_tablet_posture(pen_only));

    let unready_touch = SystemTouchMetrics {
        max_touches: 10,
        digitizer: NID_INTEGRATED_TOUCH | NID_MULTI_INPUT,
        slate_mode: 0,
        mouse_present: 0,
    };
    assert!(!has_touch_digitizer(unready_touch));
    assert!(!is_tablet_posture(unready_touch));

    let clamshell_touch = SystemTouchMetrics {
        max_touches: 10,
        digitizer: NID_READY | NID_INTEGRATED_TOUCH | NID_MULTI_INPUT,
        slate_mode: 1,
        mouse_present: 1,
    };
    assert!(has_touch_digitizer(clamshell_touch));
    assert!(!is_tablet_posture(clamshell_touch));

    let external_touch_desktop = SystemTouchMetrics {
        max_touches: 10,
        digitizer: NID_READY | NID_EXTERNAL_TOUCH,
        slate_mode: 1,
        mouse_present: 1,
    };
    assert!(has_touch_digitizer(external_touch_desktop));
    assert!(!is_tablet_posture(external_touch_desktop));

    let slate_tablet = SystemTouchMetrics {
        max_touches: 10,
        digitizer: NID_READY | NID_INTEGRATED_TOUCH | NID_MULTI_INPUT,
        slate_mode: 0,
        mouse_present: 1,
    };
    assert!(has_touch_digitizer(slate_tablet));
    assert!(is_tablet_posture(slate_tablet));

    let touch_only_kiosk = SystemTouchMetrics {
        max_touches: 5,
        digitizer: NID_READY | NID_EXTERNAL_TOUCH,
        slate_mode: 1,
        mouse_present: 0,
    };
    assert!(has_touch_digitizer(touch_only_kiosk));
    assert!(is_tablet_posture(touch_only_kiosk));
}

fn pointer_device(pointer_device_type: i32, product: &str) -> PointerDeviceInfo {
    let mut product_string = [0u16; POINTER_DEVICE_PRODUCT_STRING_MAX];
    for (dst, unit) in product_string.iter_mut().zip(product.encode_utf16()) {
        *dst = unit;
    }
    PointerDeviceInfo {
        pointer_device_type,
        max_active_contacts: 2,
        product_string,
        ..PointerDeviceInfo::default()
    }
}

#[test]
fn virtual_digitizer_product_matches_nt_and_win32_paths_case_insensitively() {
    for name in [
        r"\??\VIRTUAL_DIGITIZER",
        r"\??\virtual_digitizer",
        r"\??\Virtual_Digitizer",
        r"\\?\VIRTUAL_DIGITIZER",
        r"\\?\virtual_digitizer",
    ] {
        let dev = pointer_device(POINTER_DEVICE_TYPE_TOUCH, name);
        assert!(is_virtual_digitizer_product(&dev.product_string), "{name}");
    }

    // Trailing bytes after the first NUL terminator are ignored.
    let mut with_trailing = pointer_device(POINTER_DEVICE_TYPE_TOUCH, r"\??\VIRTUAL_DIGITIZER");
    with_trailing.product_string[30] = b'X' as u16;
    assert!(is_virtual_digitizer_product(&with_trailing.product_string));

    for name in [
        "",
        "HID-compliant touch screen",
        r"\\?\HID#VID_04F3&PID_2A10#0",
        r"\??\VIRTUAL_DIGITIZER_EXTRA",
        "VIRTUAL_DIGITIZER",
    ] {
        let dev = pointer_device(POINTER_DEVICE_TYPE_TOUCH, name);
        assert!(!is_virtual_digitizer_product(&dev.product_string), "{name}");
    }

    // Unterminated full buffer is handled without panicking.
    let full = [b'A' as u16; POINTER_DEVICE_PRODUCT_STRING_MAX];
    assert!(!is_virtual_digitizer_product(&full));
}

#[test]
fn tablet_posture_ignores_injection_only_virtual_digitizers() {
    const POINTER_DEVICE_TYPE_INTEGRATED_PEN: i32 = 1;
    const POINTER_DEVICE_TYPE_TOUCH_PAD: i32 = 4;

    // Desktop PC with a mouse and an active touch-injection companion (SM_DIGITIZER = 0xC1,
    // SM_MAXIMUMTOUCHES = 2, SM_CONVERTIBLESLATEMODE = 0).
    let injected_desktop = SystemTouchMetrics {
        max_touches: 2,
        digitizer: NID_READY | NID_MULTI_INPUT | NID_INTEGRATED_TOUCH,
        slate_mode: 0,
        mouse_present: 1,
    };
    assert!(is_tablet_posture(injected_desktop));

    let nt_virtual = pointer_device(POINTER_DEVICE_TYPE_TOUCH, r"\??\VIRTUAL_DIGITIZER");
    let win32_virtual = pointer_device(POINTER_DEVICE_TYPE_TOUCH, r"\\?\virtual_digitizer");
    let real_touch = pointer_device(POINTER_DEVICE_TYPE_TOUCH, r"\\?\HID#VID_045E&PID_0C1A#0");
    let unnamed_panel = pointer_device(POINTER_DEVICE_TYPE_TOUCH, "");
    let pen = pointer_device(POINTER_DEVICE_TYPE_INTEGRATED_PEN, "Surface Pen");
    let touchpad = pointer_device(POINTER_DEVICE_TYPE_TOUCH_PAD, "Precision Touchpad");

    assert!(has_only_virtual_touch_devices(&[nt_virtual]));
    assert!(has_only_virtual_touch_devices(&[nt_virtual, win32_virtual, pen, touchpad]));
    assert!(!is_tablet_posture_with_devices(injected_desktop, Some(&[nt_virtual])));
    assert!(!is_tablet_posture_with_devices(
        injected_desktop,
        Some(&[nt_virtual, win32_virtual, pen]),
    ));

    // Real hardware and unnamed (iProduct == 0) touch panels remain in tablet posture.
    assert!(!has_only_virtual_touch_devices(&[nt_virtual, real_touch]));
    assert!(is_tablet_posture_with_devices(injected_desktop, Some(&[nt_virtual, real_touch])));
    assert!(!has_only_virtual_touch_devices(&[unnamed_panel]));
    assert!(is_tablet_posture_with_devices(injected_desktop, Some(&[unnamed_panel])));
    assert!(is_tablet_posture_with_devices(injected_desktop, Some(&[nt_virtual, unnamed_panel])));

    // Unavailable API, empty device list, or non-touch-only list preserves the metrics result.
    assert!(!has_only_virtual_touch_devices(&[]));
    assert!(!has_only_virtual_touch_devices(&[pen, touchpad]));
    assert!(is_tablet_posture_with_devices(injected_desktop, None));
    assert!(is_tablet_posture_with_devices(injected_desktop, Some(&[])));
    assert!(is_tablet_posture_with_devices(injected_desktop, Some(&[pen, touchpad])));

    // Non-tablet metrics short-circuit to false even with real touch hardware attached.
    let clamshell = SystemTouchMetrics { slate_mode: 1, ..injected_desktop };
    assert!(!is_tablet_posture_with_devices(clamshell, Some(&[real_touch])));
    assert!(!is_tablet_posture_with_devices(clamshell, None));
}

#[test]
fn extra_info_distinguishes_mouse_pen_and_touch() {
    assert_eq!(classify_extra_info(0), PromotedSource::Mouse);
    assert_eq!(classify_extra_info(0x1234_5678), PromotedSource::Mouse);
    assert_eq!(classify_extra_info(0xFF51_5680), PromotedSource::Mouse);

    assert_eq!(classify_extra_info(0xFF51_5700), PromotedSource::Pen);
    assert_eq!(classify_extra_info(0xFF51_5701), PromotedSource::Pen);
    assert_eq!(classify_extra_info(0xFF51_577F), PromotedSource::Pen);

    assert_eq!(classify_extra_info(0xFF51_5780), PromotedSource::Touch);
    assert_eq!(classify_extra_info(0xFF51_5783), PromotedSource::Touch);
    assert_eq!(classify_extra_info(0xFF51_57FF), PromotedSource::Touch);
}

#[test]
fn tablet_setting_change_area_matches_slate_and_interaction_mode() {
    assert!(is_tablet_setting_change_area(Some("ConvertibleSlateMode")));
    assert!(is_tablet_setting_change_area(Some("convertibleslatemode")));
    assert!(is_tablet_setting_change_area(Some("UserInteractionMode")));
    assert!(!is_tablet_setting_change_area(None));
    assert!(!is_tablet_setting_change_area(Some("")));
    assert!(!is_tablet_setting_change_area(Some("ImmersiveColorSet")));
    assert!(!is_tablet_setting_change_area(Some("WindowsThemeElement")));
}

#[test]
fn windows_touch_core_distinguishes_finger_touch_from_pen_without_breaking_clicks() {
    struct State {
        clicks: usize,
        seen_touch: Rc<Cell<bool>>,
        seen_hover_none: Rc<Cell<bool>>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let touch = cx.touch_controls();
        let hover_none = cx.hover_none();
        s.seen_touch.set(touch);
        s.seen_hover_none.set(hover_none);
        col().size(200.0, 100.0).child(
            el().key("btn")
                .size(120.0, 60.0)
                .on_press(|s: &mut State| s.clicks += 1)
                .child(text(if touch { "Touch targets" } else { "Mouse targets" })),
        )
    }

    let seen_touch = Rc::new(Cell::new(false));
    let seen_hover_none = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        State { clicks: 0, seen_touch: seen_touch.clone(), seen_hover_none: seen_hover_none.clone() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!seen_touch.get());
    assert!(!seen_hover_none.get());

    let mk = |id: u64, phase: WinitTouchPhase| Touch {
        device_id: DeviceId::dummy(),
        phase,
        location: PhysicalPosition::new(40.0, 25.0),
        force: None,
        id,
    };

    with_win32_pointer_sample_for_test(Some(1), Some(Win32PointerSample::Touch(None)), || {
        let (core, mut app) = rt.split_mut();
        crate::window::touch_core_at(core, &mut app, &mk(1, WinitTouchPhase::Started), 0.0);
        crate::window::touch_core_at(core, &mut app, &mk(1, WinitTouchPhase::Ended), 0.02);
    });
    rt.frame(0.0);
    assert!(seen_touch.get(), "finger touch enables Cx::touch_controls");
    assert!(seen_hover_none.get(), "finger touch enables Cx::hover_none");
    assert_eq!(rt.state.clicks, 1, "finger tap still clicks");

    with_win32_pointer_sample_for_test(Some(2), Some(Win32PointerSample::Pen(None)), || {
        let (core, mut app) = rt.split_mut();
        crate::window::touch_core_at(core, &mut app, &mk(2, WinitTouchPhase::Started), 0.1);
        crate::window::touch_core_at(core, &mut app, &mk(2, WinitTouchPhase::Ended), 0.12);
    });
    rt.frame(0.0);
    assert!(!seen_touch.get(), "pen input leaves Cx::touch_controls false");
    assert!(!seen_hover_none.get(), "pen input leaves Cx::hover_none false");
    assert_eq!(rt.state.clicks, 2, "pen tap still clicks normally");

    with_win32_pointer_sample_for_test(None, None, || {
        let (core, mut app) = rt.split_mut();
        crate::window::touch_core_at(core, &mut app, &mk(3, WinitTouchPhase::Started), 0.2);
        crate::window::touch_core_at(core, &mut app, &mk(3, WinitTouchPhase::Ended), 0.22);
    });
    rt.frame(0.0);
    assert!(seen_touch.get());
    assert_eq!(rt.state.clicks, 3);
}

#[test]
fn tablet_posture_sync_updates_on_transitions_without_clobbering_live_touch_on_refocus() {
    let seen = Rc::new(Cell::new(false));
    let seen_v = seen.clone();
    let mut rt = Runtime::new(
        seen_v,
        |s: &Rc<Cell<bool>>, cx: &mut Cx<Rc<Cell<bool>>>| {
            s.set(cx.touch_controls());
            el().size(100.0, 100.0)
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().sync_system_tablet_mode(false);
    rt.frame(0.0);
    assert!(!seen.get());

    rt.touch(1, crate::TouchPhase::Started, 50.0, 50.0, 0.0);
    rt.touch(1, crate::TouchPhase::Ended, 50.0, 50.0, 0.02);
    rt.frame(0.0);
    assert!(seen.get());

    assert!(!rt.core_mut().sync_system_tablet_mode(false));
    rt.frame(0.0);
    assert!(seen.get(), "unchanged tablet_mode on focus must not reset live touch mode");

    let _ = rt.core_mut().sync_system_tablet_mode(true);
    rt.frame(0.0);
    assert!(seen.get());
    assert!(rt.core_mut().sync_system_tablet_mode(false), "leaving tablet mode dirties view");
    rt.frame(0.0);
    assert!(!seen.get(), "leaving tablet mode switches back to fine controls");
}

#[test]
fn pen_and_touch_info_convert_to_sanitized_w3c_telemetry() {
    let pen = pen_info_to_telemetry(
        RawPenInfo {
            pointer_id: 12,
            pen_flags: PEN_FLAG_BARREL | PEN_FLAG_ERASER,
            pen_mask: PEN_MASK_PRESSURE | PEN_MASK_ROTATION | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
            pressure: 512,
            rotation: 270,
            tilt_x: 30,
            tilt_y: -45,
        },
        None,
    );
    assert_eq!(pen.kind, crate::PointerKind::Pen);
    assert_eq!(pen.id, 12);
    let m = pen.metrics.expect("pen metrics");
    assert_eq!(m.pressure, Some(0.5));
    assert_eq!((m.tilt_x, m.tilt_y), (30.0, -45.0));
    assert_eq!(m.twist, 270.0);
    assert!(m.barrel);
    assert!(m.eraser);

    let inv = pen_info_to_telemetry(
        RawPenInfo {
            pointer_id: 13,
            pen_flags: PEN_FLAG_INVERTED,
            pen_mask: 0,
            pressure: 999,
            rotation: 120,
            tilt_x: 40,
            tilt_y: 40,
        },
        Some(0.75),
    );
    let im = inv.metrics.expect("inverted pen metrics");
    assert_eq!(im.pressure, Some(0.75));
    assert_eq!((im.tilt_x, im.tilt_y, im.twist), (0.0, 0.0, 0.0));
    assert!(im.eraser && !im.barrel);

    let touch = touch_info_to_telemetry(
        RawTouchInfo {
            pointer_id: 4,
            touch_mask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE,
            contact_width_px: 48,
            contact_height_px: 36,
            pressure: 1024,
        },
        None,
        2.0,
    );
    assert_eq!(touch.kind, crate::PointerKind::Touch);
    assert_eq!(touch.id, 4);
    let tm = touch.metrics.expect("touch metrics");
    assert_eq!(tm.pressure, Some(1.0));
    assert_eq!(tm.contact_size, Some([24.0, 18.0]));
}

#[test]
fn win32_pen_routes_through_hover_pointer_with_telemetry_and_no_scroll_pan() {
    #[derive(Default)]
    struct S {
        drags: Vec<(crate::Phase, crate::PointerKind, u64, Option<crate::PointerMetrics>, bool)>,
    }
    let mut rt = Runtime::new(
        S::default(),
        |_: &S, _: &mut Cx<S>| {
            col()
                .size(200.0, 200.0)
                .child(el().key("pad").size(200.0, 200.0).on_drag(|s: &mut S, d: &mut crate::Drag, _| {
                    s.drags.push((d.phase, d.pointer_kind(), d.pointer_id(), d.metrics(), d.touch()));
                }))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let pen_down = Win32PenInfo {
        pointer_id: 99,
        pen_flags: PEN_FLAG_BARREL,
        pen_mask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y | PEN_MASK_ROTATION,
        pressure: 256,
        rotation: 45,
        tilt_x: 15,
        tilt_y: -20,
    };
    let pen_move = Win32PenInfo { pressure: 768, tilt_x: 25, ..pen_down };
    let mk = |phase: WinitTouchPhase, x: f64, y: f64| Touch {
        device_id: DeviceId::dummy(),
        phase,
        location: PhysicalPosition::new(x, y),
        force: None,
        id: 99,
    };

    with_win32_pointer_sample_for_test(Some(99), Some(Win32PointerSample::Pen(Some(pen_down))), || {
        let (core, mut app) = rt.split_mut();
        crate::window::touch_core_at(core, &mut app, &mk(WinitTouchPhase::Started, 40.0, 40.0), 0.0);
    });
    with_win32_pointer_sample_for_test(Some(99), Some(Win32PointerSample::Pen(Some(pen_move))), || {
        let (core, mut app) = rt.split_mut();
        crate::window::touch_core_at(core, &mut app, &mk(WinitTouchPhase::Moved, 80.0, 60.0), 0.016);
    });
    with_win32_pointer_sample_for_test(Some(99), Some(Win32PointerSample::Pen(Some(pen_move))), || {
        let (core, mut app) = rt.split_mut();
        crate::window::touch_core_at(core, &mut app, &mk(WinitTouchPhase::Ended, 80.0, 60.0), 0.032);
    });
    rt.frame(0.0);

    assert_eq!(rt.state.drags.len(), 3);
    assert_eq!(rt.state.drags[0].1, crate::PointerKind::Pen);
    assert_eq!(rt.state.drags[0].2, 99);
    assert!(!rt.state.drags[0].4, "Win32 PT_PEN must report touch() == false");
    assert_eq!(rt.state.drags[0].3.unwrap().pressure, Some(0.25));
    assert_eq!(rt.state.drags[1].3.unwrap().pressure, Some(0.75));
    assert_eq!(rt.state.drags[1].3.unwrap().tilt_x, 25.0);
    assert_eq!(rt.state.drags[1].3.unwrap().twist, 45.0);
    assert!(rt.state.drags[1].3.unwrap().barrel);
}

#[test]
fn win32_pen_capture_loss_cancels_active_pen_drag_without_touch_controls() {
    #[derive(Default)]
    struct S {
        drags: Vec<(crate::Phase, bool, bool, crate::PointerKind, bool)>,
        seen_touch_controls: Rc<Cell<bool>>,
    }
    let seen_touch_controls = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        S { drags: Vec::new(), seen_touch_controls: seen_touch_controls.clone() },
        |s: &S, cx: &mut Cx<S>| {
            s.seen_touch_controls.set(cx.touch_controls());
            col().size(200.0, 200.0).child(
                el().key("pad").size(200.0, 200.0).on_drag(|s: &mut S, d: &mut crate::Drag, _| {
                    s.drags.push((d.phase, d.cancelled(), d.escaped(), d.pointer_kind(), d.touch()));
                }),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mk = |id: u64, phase: WinitTouchPhase, x: f64, y: f64| Touch {
        device_id: DeviceId::dummy(),
        phase,
        location: PhysicalPosition::new(x, y),
        force: None,
        id,
    };

    // Exercises the production `RuneWndProc` pointer-sample scope matched by `pointer_id`.
    with_win32_pointer_sample_for_test(Some(99), Some(Win32PointerSample::Pen(None)), || {
        let (core, mut app) = rt.split_mut();
        crate::window::touch_core_at(core, &mut app, &mk(99, WinitTouchPhase::Started, 40.0, 40.0), 0.0);
    });
    assert!(rt.core().pointer_captured(), "active pen drag holds pointer capture");

    // Outer finger 100 sample does NOT leak into queries for pen 99; each buffered pen 99 event
    // restores its own `Win32PointerSample::Pen` scope during `EventLoopRunner::dispatch_buffered_events`.
    let finger100 = Win32TouchInfo { pointer_id: 100, touch_mask: 0, contact_width_px: 0, contact_height_px: 0, pressure: 0 };
    with_win32_pointer_sample_for_test(Some(100), Some(Win32PointerSample::Touch(Some(finger100))), || {
        let (p100, t100) = current_touch_telemetry(100, crate::TouchPhase::Started, None, 1.0);
        assert_eq!(p100, PrimaryPointer::Touch);
        assert_eq!(t100.kind, crate::PointerKind::Touch);

        with_win32_pointer_sample_for_test(Some(99), Some(Win32PointerSample::Pen(None)), || {
            let (core, mut app) = rt.split_mut();
            crate::window::touch_core_at(core, &mut app, &mk(99, WinitTouchPhase::Moved, 70.0, 55.0), 0.016);
        });
        with_win32_pointer_sample_for_test(Some(99), Some(Win32PointerSample::Pen(None)), || {
            let (core, mut app) = rt.split_mut();
            crate::window::touch_core_at(core, &mut app, &mk(99, WinitTouchPhase::Cancelled, 70.0, 55.0), 0.032);
        });
    });

    rt.frame(0.0);

    assert!(!rt.core().pointer_captured(), "pen capture loss must release active pen capture");
    assert!(!seen_touch_controls.get(), "buffered pen capture loss must not flip Cx::touch_controls");
    assert_eq!(
        rt.state.drags,
        vec![
            (crate::Phase::Down, false, false, crate::PointerKind::Pen, false),
            (crate::Phase::Move, false, false, crate::PointerKind::Pen, false),
            (crate::Phase::Up, true, false, crate::PointerKind::Pen, false),
        ],
    );
}