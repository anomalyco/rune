use super::*;

/// Before a host binds it, a handle keeps its requests in order; a headless run takes them
/// each turn and the handle goes on keeping later ones.
#[test]
fn an_unbound_handle_queues_its_requests_for_the_host_or_a_headless_run() {
    let handle = WindowHandle::new("w");
    assert!(!handle.headless_pending());
    handle.focus();
    handle.set_position((3, 4));
    assert!(handle.headless_pending());
    let taken = handle.take_headless();
    assert!(matches!(taken[..], [WakeEvent::Focus(0), WakeEvent::Position(0, (3, 4))]));
    assert!(!handle.headless_pending() && handle.take_headless().is_empty());
    handle.hide();
    assert!(matches!(handle.take_headless()[..], [WakeEvent::Window(0, WindowRequest::Hide)]));
}

/// `hide_now` with no native window still asks the host to hide, as `hide` does.
#[test]
fn hide_now_queues_the_hosts_hide() {
    let handle = WindowHandle::new("shot");
    handle.hide_now();
    assert!(matches!(handle.take_headless()[..], [WakeEvent::Window(0, WindowRequest::Hide)]));
}

#[test]
fn handle_queues_exclude_from_capture_requests_in_order() {
    let handle = WindowHandle::new("private");
    handle.set_exclude_from_capture(true);
    handle.set_exclude_from_capture(false);
    let taken = handle.take_headless();
    assert!(matches!(
        taken[..],
        [WakeEvent::ExcludeFromCapture(0, true), WakeEvent::ExcludeFromCapture(0, false)]
    ));
}

#[test]
fn handle_queues_color_scheme_requests_in_order() {
    let handle = WindowHandle::new("settings");
    handle.set_color_scheme(crate::ColorScheme::Light);
    handle.set_color_scheme(crate::ColorScheme::Dark);
    handle.set_color_scheme(crate::ColorScheme::System);
    let taken = handle.take_headless();
    assert!(matches!(
        taken[..],
        [
            WakeEvent::ColorScheme(0, crate::ColorScheme::Light),
            WakeEvent::ColorScheme(0, crate::ColorScheme::Dark),
            WakeEvent::ColorScheme(0, crate::ColorScheme::System),
        ]
    ));
}

#[test]
fn handle_queues_resize_anchor_requests_in_order() {
    use crate::ResizeAnchor;
    let handle = WindowHandle::new("launcher");
    handle.set_resize_anchor(ResizeAnchor::Bottom);
    handle.set_resize_anchor(ResizeAnchor::BottomRight);
    handle.set_resize_anchor(ResizeAnchor::TopLeft);
    let taken = handle.take_headless();
    assert!(matches!(
        taken[..],
        [
            WakeEvent::ResizeAnchor(0, ResizeAnchor::Bottom),
            WakeEvent::ResizeAnchor(0, ResizeAnchor::BottomRight),
            WakeEvent::ResizeAnchor(0, ResizeAnchor::TopLeft),
        ]
    ));
}

#[test]
fn handle_queues_size_limits_in_order_before_resize_and_sanitizes() {
    use crate::window::spec::WindowSizeLimits;
    let handle = WindowHandle::new("device");
    handle.set_size_limits(Some((200.0, 240.0)), None);
    handle.resize((200.0, 240.0));
    handle.set_size_limits(Some((f32::NAN, 500.0)), Some((300.0, 400.0)));
    handle.set_size_limits(None, None);
    let taken = handle.take_headless();
    assert_eq!(taken.len(), 4);
    assert!(matches!(&taken[0], WakeEvent::SizeLimits(0, l) if *l == WindowSizeLimits { min: (200.0, 240.0), max: None }));
    assert!(matches!(&taken[1], WakeEvent::Frame(0, req) if req.size == Some((200.0, 240.0))));
    assert!(matches!(&taken[2], WakeEvent::SizeLimits(0, l) if *l == WindowSizeLimits { min: (0.0, 400.0), max: Some((300.0, 400.0)) }));
    assert!(matches!(&taken[3], WakeEvent::SizeLimits(0, l) if *l == WindowSizeLimits { min: (0.0, 0.0), max: None }));
}

#[test]
fn handle_queues_aspect_ratio_requests_sanitized_in_order() {
    let handle = WindowHandle::new("device");
    handle.set_aspect_ratio(Some((9.0, 19.5)));
    handle.set_aspect_ratio(Some((0.0, 19.5)));
    handle.set_aspect_ratio(Some((-1.0, 2.0)));
    handle.set_aspect_ratio(Some((f32::NAN, 1.0)));
    handle.set_aspect_ratio(Some((16.0, 9.0)));
    handle.set_aspect_ratio(None);
    let taken = handle.take_headless();
    assert!(matches!(
        taken[..],
        [
            WakeEvent::AspectRatio(0, Some((w1, h1))),
            WakeEvent::AspectRatio(0, None),
            WakeEvent::AspectRatio(0, None),
            WakeEvent::AspectRatio(0, None),
            WakeEvent::AspectRatio(0, Some((w2, h2))),
            WakeEvent::AspectRatio(0, None),
        ] if (w1, h1) == (9.0, 19.5) && (w2, h2) == (16.0, 9.0)
    ));

}

#[test]
fn with_raw_handle_and_with_raw_display_handle_return_closed_when_unbound() {
    let handle = WindowHandle::new("display");
    let mut window_called = false;
    let mut display_called = false;
    let window_err = handle.with_raw_handle(|raw| {
        window_called = true;
        format!("{:?}", raw.as_raw())
    });
    let display_err = handle.with_raw_display_handle(|raw| {
        display_called = true;
        format!("{:?}", raw.as_raw())
    });
    assert!(!window_called && !display_called);
    assert_eq!(window_err, Err("window is closed".into()));
    assert_eq!(display_err, Err("window is closed".into()));
}

#[test]
fn activate_queues_open_with_token_and_drops_empty_tokens() {
    let handle = WindowHandle::new("notify");
    handle.open();
    handle.activate("xdg-token-1");
    handle.activate("");
    handle.activate(String::from("xdg-token-2"));
    let taken = handle.take_headless();
    assert_eq!(taken.len(), 4);
    assert!(matches!(&taken[0], WakeEvent::Window(0, WindowRequest::Open(None))));
    assert!(matches!(&taken[1], WakeEvent::Window(0, WindowRequest::Open(Some(t))) if t == "xdg-token-1"));
    assert!(matches!(&taken[2], WakeEvent::Window(0, WindowRequest::Open(None))));
    assert!(matches!(&taken[3], WakeEvent::Window(0, WindowRequest::Open(Some(t))) if t == "xdg-token-2"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn extract_startup_activation_token_takes_leading_activate_and_preserves_order() {
    // Leading activate token is extracted while surrounding non-window requests stay in order.
    let (token, rest) = extract_startup_activation_token(vec![
        WakeEvent::Position(0, (10, 20)),
        WakeEvent::Window(0, WindowRequest::Open(Some("xdg-token-1".into()))),
        WakeEvent::Focus(0),
    ]);
    assert_eq!(token.as_deref(), Some("xdg-token-1"));
    assert_eq!(rest.len(), 2);
    assert!(matches!(&rest[0], WakeEvent::Position(0, (10, 20))));
    assert!(matches!(&rest[1], WakeEvent::Focus(0)));

    // Multiple leading activate tokens coalesce to the latest.
    let (token, rest) = extract_startup_activation_token(vec![
        WakeEvent::Window(0, WindowRequest::Open(Some("first".into()))),
        WakeEvent::Window(0, WindowRequest::Open(Some("second".into()))),
    ]);
    assert_eq!(token.as_deref(), Some("second"));
    assert!(rest.is_empty());

    // A leading activate before Hide/Close extracts only the leading token and leaves Hide/Close
    // plus any subsequent reopen token in order.
    let (token, rest) = extract_startup_activation_token(vec![
        WakeEvent::Window(0, WindowRequest::Open(Some("before-hide".into()))),
        WakeEvent::Window(0, WindowRequest::Hide),
        WakeEvent::Window(0, WindowRequest::Open(Some("after-hide".into()))),
    ]);
    assert_eq!(token.as_deref(), Some("before-hide"));
    assert_eq!(rest.len(), 2);
    assert!(matches!(&rest[0], WakeEvent::Window(0, WindowRequest::Hide)));
    assert!(matches!(&rest[1], WakeEvent::Window(0, WindowRequest::Open(Some(t))) if t == "after-hide"));

    // Never reorder an activate token across an earlier Hide or Close.
    for blocker in [WindowRequest::Hide, WindowRequest::Close] {
        let (token, rest) = extract_startup_activation_token(vec![
            WakeEvent::Window(0, blocker.clone()),
            WakeEvent::Window(0, WindowRequest::Open(Some("after-blocker".into()))),
        ]);
        assert_eq!(token, None);
        assert_eq!(rest.len(), 2);
        assert!(matches!(&rest[0], WakeEvent::Window(0, r) if *r == blocker));
        assert!(matches!(&rest[1], WakeEvent::Window(0, WindowRequest::Open(Some(t))) if t == "after-blocker"));
    }

    // Open(None), empty tokens, and Show are left untouched.
    let (token, rest) = extract_startup_activation_token(vec![
        WakeEvent::Window(0, WindowRequest::Open(None)),
        WakeEvent::Window(0, WindowRequest::Open(Some(String::new()))),
        WakeEvent::Window(0, WindowRequest::Show),
    ]);
    assert_eq!(token, None);
    assert_eq!(rest.len(), 3);
    assert!(matches!(&rest[0], WakeEvent::Window(0, WindowRequest::Open(None))));
    assert!(matches!(&rest[1], WakeEvent::Window(0, WindowRequest::Open(Some(t))) if t.is_empty()));
    assert!(matches!(&rest[2], WakeEvent::Window(0, WindowRequest::Show)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn callback_route_drains_pre_bind_requests_and_forwards_live_requests_and_readiness() {
    let handle = WindowHandle::new("prefs");
    assert!(!handle.is_ready());
    assert_eq!(handle.scale(), None);

    // Requests queued before binding wait until bind_callback drains them in order.
    handle.open();
    handle.focus();

    let received: Arc<Mutex<Vec<(usize, &'static str)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    handle.bind_callback(
        Arc::new(move |ev| {
            let tag = match ev {
                WakeEvent::Window(slot, WindowRequest::Open(_)) => (slot, "open"),
                WakeEvent::Window(slot, WindowRequest::Close) => (slot, "close"),
                WakeEvent::Focus(slot) => (slot, "focus"),
                _ => (usize::MAX, "other"),
            };
            sink.lock().unwrap().push(tag);
        }),
        7,
    );

    // Subsequent requests forward immediately with the bound slot.
    handle.close();
    assert!(!handle.headless_pending());
    assert!(handle.take_headless().is_empty());
    assert_eq!(*received.lock().unwrap(), vec![(7, "open"), (7, "focus"), (7, "close")]);

    // Non-winit readiness and scale publish without a winit::window::Window.
    handle.set_ready(true);
    handle.set_non_winit_scale(Some(2.5));
    assert!(handle.is_ready());
    assert_eq!(handle.scale(), Some(2.5));
    assert_eq!(handle.display(), None);
    handle.set_ready(false);
    handle.set_non_winit_scale(None);
    assert!(!handle.is_ready());
    assert_eq!(handle.scale(), None);
    assert_eq!(handle.display(), None);
}

#[test]
fn display_returns_none_when_unbound_or_headless_even_with_remembered_displays() {
    crate::window::displays::reset();
    let handle = WindowHandle::new("browser");
    assert_eq!(handle.display(), None);
    assert_eq!(handle.placement(), None);

    // Even when rune::displays() has remembered virtual-desktop monitors (headless run), an
    // unbound/closed WindowHandle has no native window to resolve a current monitor from.
    let virtual_display = crate::Display {
        id: None,
        name: Some("headless".into()),
        position: (0, 0),
        size: (1920, 1080),
        scale: 2.0,
        primary: true,
    };
    crate::window::displays::remember(&[virtual_display]);
    assert_eq!(crate::displays().len(), 1);
    assert_eq!(handle.display(), None);
    crate::window::displays::reset();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn bound_route_drains_pre_bind_requests_outside_lock_and_allows_reentrant_send() {
    let handle = WindowHandle::new("reentrant");
    handle.activate("tok-startup");
    let reentrant_in_queued = handle.clone();
    handle.send(move |slot| {
        reentrant_in_queued.focus();
        WakeEvent::Position(slot, (1, 2))
    });
    handle.set_position((3, 4));

    let received: Arc<Mutex<Vec<(usize, &'static str)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    let sent_close = Arc::new(AtomicBool::new(false));
    let sent_close_flag = Arc::clone(&sent_close);
    let reentrant_in_sink = handle.clone();
    handle.bind_sink(
        BoundSink::Test(Arc::new(move |ev| {
            let tag = match ev {
                WakeEvent::Focus(slot) => (slot, "focus"),
                WakeEvent::Position(slot, (1, 2)) => (slot, "pos_1_2"),
                WakeEvent::Position(slot, (3, 4)) => (slot, "pos_3_4"),
                WakeEvent::Window(slot, WindowRequest::Close) => (slot, "close"),
                WakeEvent::Window(slot, WindowRequest::Hide) => (slot, "hide"),
                _ => (usize::MAX, "other"),
            };
            sink.lock().unwrap().push(tag);
            if !sent_close_flag.swap(true, Ordering::AcqRel) {
                reentrant_in_sink.close();
            }
        })),
        5,
        true,
    );

    assert_eq!(handle.take_startup_token().as_deref(), Some("tok-startup"));
    assert_eq!(handle.take_startup_token(), None);

    let reentrant_in_live_send = handle.clone();
    handle.send(move |slot| {
        reentrant_in_live_send.hide();
        WakeEvent::Position(slot, (1, 2))
    });

    assert_eq!(
        *received.lock().unwrap(),
        vec![
            (5, "focus"),
            (5, "close"),
            (5, "pos_1_2"),
            (5, "pos_3_4"),
            (5, "hide"),
            (5, "pos_1_2"),
        ]
    );
}

#[test]
fn window_handle_tolerates_poisoned_route_and_window_mutexes() {
    let handle = WindowHandle::new("poisoned");
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = handle.native.route.lock().unwrap();
        panic!("poison route");
    })).is_err());
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = handle.native.window.lock().unwrap();
        panic!("poison window");
    })).is_err());
    assert!(handle.native.route.is_poisoned());
    assert!(handle.native.window.is_poisoned());

    assert!(!handle.headless_pending());
    handle.focus();
    assert!(handle.headless_pending());
    let taken = handle.take_headless();
    assert!(matches!(taken[..], [WakeEvent::Focus(0)]));
    assert_eq!(handle.window().err().as_deref(), Some("window is closed"));
    assert!(!handle.is_ready());
    assert_eq!(handle.window_number(), None);
    assert_eq!(handle.scale(), None);
    assert_eq!(handle.restorable_state(), None);

    #[cfg(not(target_arch = "wasm32"))]
    {
        handle.activate("poison-token");
        let events: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));
        let sink = Arc::clone(&events);
        handle.bind_sink(
            BoundSink::Test(Arc::new(move |_| *sink.lock().unwrap() += 1)),
            3,
            true,
        );
        assert_eq!(handle.take_startup_token().as_deref(), Some("poison-token"));
        handle.close();
        assert_eq!(*events.lock().unwrap(), 1);
    }
}

#[test]
fn transient_outcome_is_none_without_live_window_and_stores_raw_state() {
    let handle = WindowHandle::new("chooser");
    assert_eq!(handle.transient_outcome(), None);
    #[cfg(not(target_arch = "wasm32"))]
    {
        handle.set_transient_outcome(Some(crate::TransientOutcome::Applied));
        assert_eq!(
            crate::TransientOutcome::from_raw(handle.native.transient_outcome.load(Ordering::Acquire)),
            Some(crate::TransientOutcome::Applied),
        );
        // Still None externally while no native window backs the handle.
        assert_eq!(handle.transient_outcome(), None);
        handle.set_transient_outcome(None);
        assert_eq!(
            crate::TransientOutcome::from_raw(handle.native.transient_outcome.load(Ordering::Acquire)),
            None,
        );
    }
}

#[test]
fn accepts_pointer_hittest_matrix_covers_click_through_and_concealed() {
    assert!(accepts_pointer_hittest(false, false));
    assert!(!accepts_pointer_hittest(true, false));
    assert!(!accepts_pointer_hittest(false, true));
    assert!(!accepts_pointer_hittest(true, true));
}

#[test]
fn closed_window_neither_conceals_nor_raises_and_queues_no_wake_events() {
    let handle = WindowHandle::new("tab-strip");
    assert!(!handle.is_concealed());
    assert!(!handle.set_concealed(true));
    assert!(!handle.is_concealed());
    assert!(!handle.set_concealed(false));
    assert!(!handle.raise());
    assert!(!handle.headless_pending(), "conceal and raise must act directly without queuing hide/focus wake events");

    // Even if the raw atomic flag were set without a live native window, `is_concealed` stays false.
    handle.native.concealed.store(true, Ordering::Release);
    assert!(!handle.is_concealed());
    handle.native.concealed.store(false, Ordering::Release);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConcealCall {
    Visual(bool),
    Hittest(bool),
}

struct FakeConcealSeam {
    visible: bool,
    allow_visual: bool,
    allow_hittest: bool,
    calls: Vec<ConcealCall>,
}

impl FakeConcealSeam {
    fn visible() -> Self {
        Self { visible: true, allow_visual: true, allow_hittest: true, calls: Vec::new() }
    }
}

impl ConcealSeam for FakeConcealSeam {
    fn is_visible(&self) -> bool { self.visible }
    fn set_visually_concealed(&mut self, concealed: bool) -> bool {
        self.calls.push(ConcealCall::Visual(concealed));
        self.allow_visual
    }
    fn set_cursor_hittest(&mut self, hittest: bool) -> bool {
        self.calls.push(ConcealCall::Hittest(hittest));
        self.allow_hittest
    }
}

#[test]
fn conceal_seam_round_trip_preserves_and_composes_click_through() {
    let handle = WindowHandle::new("source");
    let mut seam = FakeConcealSeam::visible();

    // Conceal an interactive window: visually concealed + hit-testing disabled.
    assert!(apply_conceal_with(&handle.native, true, true, &mut seam));
    assert!(handle.native.concealed.load(Ordering::Acquire));
    assert_eq!(seam.calls, vec![ConcealCall::Visual(true), ConcealCall::Hittest(false)]);

    // Repeating conceal is an idempotent no-op.
    seam.calls.clear();
    assert!(apply_conceal_with(&handle.native, true, true, &mut seam));
    assert!(seam.calls.is_empty());

    // Revealing restores full opacity and hit-testing when click_through is false.
    assert!(apply_conceal_with(&handle.native, false, true, &mut seam));
    assert!(!handle.native.concealed.load(Ordering::Acquire));
    assert_eq!(seam.calls, vec![ConcealCall::Visual(false), ConcealCall::Hittest(true)]);

    // A click-through window stays non-hit-testable after conceal -> reveal.
    handle.native.click_through.store(true, Ordering::Release);
    seam.calls.clear();
    assert!(apply_conceal_with(&handle.native, true, true, &mut seam));
    assert!(apply_conceal_with(&handle.native, false, true, &mut seam));
    assert_eq!(
        seam.calls,
        vec![
            ConcealCall::Visual(true),
            ConcealCall::Hittest(false),
            ConcealCall::Visual(false),
            ConcealCall::Hittest(false),
        ],
    );

    // Changing click_through while concealed takes effect on reveal.
    seam.calls.clear();
    assert!(apply_conceal_with(&handle.native, true, true, &mut seam));
    handle.native.click_through.store(false, Ordering::Release);
    assert!(apply_conceal_with(&handle.native, false, true, &mut seam));
    assert_eq!(
        seam.calls,
        vec![
            ConcealCall::Visual(true),
            ConcealCall::Hittest(false),
            ConcealCall::Visual(false),
            ConcealCall::Hittest(true),
        ],
    );
}

#[test]
fn conceal_seam_rejects_hidden_window_rolls_back_on_error_and_cleans_up_on_hide() {
    let handle = WindowHandle::new("hidden");
    let mut hidden = FakeConcealSeam { visible: false, allow_visual: true, allow_hittest: true, calls: Vec::new() };
    assert!(!apply_conceal_with(&handle.native, true, true, &mut hidden));
    assert!(!apply_conceal_with(&handle.native, false, true, &mut hidden));
    assert!(hidden.calls.is_empty());
    assert!(!handle.native.concealed.load(Ordering::Acquire));

    // Visual conceal failure aborts before touching hit-testing.
    let mut deny_visual = FakeConcealSeam { visible: true, allow_visual: false, allow_hittest: true, calls: Vec::new() };
    assert!(!apply_conceal_with(&handle.native, true, true, &mut deny_visual));
    assert_eq!(deny_visual.calls, vec![ConcealCall::Visual(true)]);
    assert!(!handle.native.concealed.load(Ordering::Acquire));

    // Hit-test failure rolls back visual conceal so the window is not left invisible.
    let mut deny_hit = FakeConcealSeam { visible: true, allow_visual: true, allow_hittest: false, calls: Vec::new() };
    assert!(!apply_conceal_with(&handle.native, true, true, &mut deny_hit));
    assert_eq!(
        deny_hit.calls,
        vec![ConcealCall::Visual(true), ConcealCall::Hittest(false), ConcealCall::Visual(false)],
    );
    assert!(!handle.native.concealed.load(Ordering::Acquire));

    // Hide cleanup (`require_visible = false`) restores opacity and hit-testing even after the OS window hides.
    let mut seam = FakeConcealSeam::visible();
    assert!(apply_conceal_with(&handle.native, true, true, &mut seam));
    seam.visible = false;
    seam.calls.clear();
    assert!(apply_conceal_with(&handle.native, false, false, &mut seam));
    assert!(!handle.native.concealed.load(Ordering::Acquire));
    assert_eq!(seam.calls, vec![ConcealCall::Visual(false), ConcealCall::Hittest(true)]);
}

#[test]
fn set_pointer_position_rejects_non_finite_and_unbound_handles() {
    let handle = WindowHandle::new("cad");

    // Non-finite coordinates fail before touching the native window and queue no wake events.
    for bad in [
        (f64::NAN, 10.0),
        (10.0, f64::NAN),
        (f64::INFINITY, 10.0),
        (10.0, f64::NEG_INFINITY),
    ] {
        assert_eq!(handle.set_pointer_position(bad), Err("pointer position must be finite".into()));
        assert!(validate_pointer_position(bad).is_err());
    }

    // Valid finite coordinates preserve logical window points and fail cleanly when unbound/closed.
    let pos = validate_pointer_position((123.5, 45.25)).expect("finite coordinates");
    assert_eq!((pos.x, pos.y), (123.5, 45.25));
    assert_eq!(handle.set_pointer_position((123.5, 45.25)), Err("window is closed".into()));
    assert!(!handle.headless_pending());
}

#[test]
fn outer_size_returns_none_when_unbound_and_scales_physical_sizes_cleanly() {
    let handle = WindowHandle::new("main");
    assert_eq!(handle.outer_size(), None);
    assert!(!handle.headless_pending());

    // 1x, 1.5x, 2x, and invalid scale fallback to 1.0.
    assert_eq!(physical_outer_size_to_logical((816, 639), 1.0), (816.0, 639.0));
    assert_eq!(physical_outer_size_to_logical((1200, 900), 1.5), (800.0, 600.0));
    assert_eq!(physical_outer_size_to_logical((1920, 1080), 2.0), (960.0, 540.0));
    assert_eq!(physical_outer_size_to_logical((640, 480), 0.0), (640.0, 480.0));
    assert_eq!(physical_outer_size_to_logical((640, 480), -2.0), (640.0, 480.0));
    assert_eq!(physical_outer_size_to_logical((640, 480), f64::NAN), (640.0, 480.0));
    assert_eq!(physical_outer_size_to_logical((640, 480), f64::INFINITY), (640.0, 480.0));
}

#[test]
fn set_outer_frame_validates_inputs_and_queues_ordered_wake_events() {
    let handle = WindowHandle::new("inspector");

    // Non-finite positions and non-finite or non-positive sizes are ignored cleanly.
    for (pos, size) in [
        ((f64::NAN, 10.0), (400.0, 300.0)),
        ((10.0, f64::INFINITY), (400.0, 300.0)),
        ((10.0, 20.0), (0.0, 300.0)),
        ((10.0, 20.0), (400.0, -1.0)),
        ((10.0, 20.0), (f32::NAN, 300.0)),
        ((10.0, 20.0), (400.0, f32::INFINITY)),
    ] {
        assert_eq!(sanitize_outer_frame(pos, size), None);
        handle.set_outer_frame(pos, size);
    }
    assert!(!handle.headless_pending());

    // Negative origins (displays left of or above primary) and fractional points are preserved.
    handle.set_outer_frame((-500.5, -1300.25), (640.5, 480.25));
    handle.zoom();
    let taken = handle.take_headless();
    assert!(matches!(
        taken[..],
        [
            WakeEvent::OuterFrame(0, (-500.5, -1300.25), (640.5, 480.25)),
            WakeEvent::Zoom(0),
        ]
    ));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn outer_frame_and_zoom_deliver_through_bound_callback_and_latched_gpu_loss() {
    let handle = WindowHandle::new("secondary");
    let seen = Arc::new(Mutex::new(Vec::<(usize, &'static str)>::new()));
    let sink = Arc::clone(&seen);
    handle.set_outer_frame((120.0, 80.0), (500.0, 400.0));
    handle.zoom();

    handle.bind_callback(
        Arc::new(move |ev| {
            let tag = match ev {
                WakeEvent::OuterFrame(slot, (120.0, 80.0), (500.0, 400.0)) => (slot, "outer_frame"),
                WakeEvent::Zoom(slot) => (slot, "zoom"),
                _ => (usize::MAX, "other"),
            };
            sink.lock().unwrap().push(tag);
        }),
        4,
    );
    // Live sends after bind also deliver directly to slot 4.
    handle.zoom();
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(4, "outer_frame"), (4, "zoom"), (4, "zoom")]
    );

    // Terminal GPU loss still allows non-GPU shell geometry/zoom events.
    assert_eq!(
        crate::window::host::gpu_loss::classify_latched_wake_event(&WakeEvent::OuterFrame(
            0,
            (10.0, 20.0),
            (300.0, 200.0),
        )),
        crate::window::host::gpu_loss::LatchedWakeAction::NonGpuShell,
    );
    assert_eq!(
        crate::window::host::gpu_loss::classify_latched_wake_event(&WakeEvent::Zoom(0)),
        crate::window::host::gpu_loss::LatchedWakeAction::NonGpuShell,
    );
}

#[test]
fn top_down_to_appkit_rect_flips_across_primary_and_secondary_displays() {
    // Primary 1920x1080 display: top-left (0, 0), 800x600 -> AppKit bottom at 1080 - 600 = 480.
    assert_eq!(top_down_to_appkit_rect(1080.0, (0.0, 0.0), (800.0, 600.0)), [0.0, 480.0, 800.0, 600.0]);
    // Secondary display above primary (origin_y = -1080): top-left (100, -1080), 800x600 -> AppKit y = 1560.
    assert_eq!(top_down_to_appkit_rect(1080.0, (100.0, -1080.0), (800.0, 600.0)), [100.0, 1560.0, 800.0, 600.0]);
    // Secondary display below primary (origin_y = 1080): top-left (100, 1080), 800x600 -> AppKit y = -600.
    assert_eq!(top_down_to_appkit_rect(1080.0, (100.0, 1080.0), (800.0, 600.0)), [100.0, -600.0, 800.0, 600.0]);
    // Secondary display left of primary (x < 0) with fractional coordinates.
    assert_eq!(
        top_down_to_appkit_rect(1117.0, (-1440.5, 44.5), (900.0, 700.5)),
        [-1440.5, 1117.0 - 44.5 - 700.5, 900.0, 700.5],
    );
}

#[test]
fn outer_to_inner_logical_size_subtracts_frame_borders_and_clamps_limits() {
    // Borderless window: outer == inner.
    assert_eq!(
        outer_to_inner_logical_size((800.0, 600.0), (1600, 1200), (1600, 1200), 2.0, (100.0, 100.0), None),
        (800.0, 600.0),
    );
    // Decorated X11/CSD window at 2x scale: 20 px horizontal, 76 px vertical physical chrome -> (10, 38) pt.
    assert_eq!(
        outer_to_inner_logical_size((810.0, 638.0), (1620, 1276), (1600, 1200), 2.0, (100.0, 100.0), None),
        (800.0, 600.0),
    );
    // Clamps to min and max content size limits even if requested outer size is smaller than chrome.
    assert_eq!(
        outer_to_inner_logical_size((20.0, 20.0), (1020, 840), (1000, 800), 1.0, (200.0, 150.0), Some((900.0, 700.0))),
        (200.0, 150.0),
    );
    assert_eq!(
        outer_to_inner_logical_size((1400.0, 1200.0), (1020, 840), (1000, 800), 1.0, (200.0, 150.0), Some((900.0, 700.0))),
        (900.0, 700.0),
    );
    // Without min_size, still floors at 1.0 x 1.0 when borders exceed requested outer size.
    assert_eq!(
        outer_to_inner_logical_size((10.0, 10.0), (1020, 840), (1000, 800), 1.0, (0.0, 0.0), None),
        (1.0, 1.0),
    );
}

#[test]
fn macos_zoom_action_guards_panels_borderless_fullscreen_and_hidden_traffic_lights() {
    // Ordinary titled, resizable, non-fullscreen window with visible enabled zoom button -> performZoom:.
    assert_eq!(macos_zoom_action(false, true, true, false, true, true), MacZoomAction::PerformZoom);
    // Titled, resizable custom chrome with hidden traffic lights -> direct zoom: (avoids NSBeep).
    assert_eq!(macos_zoom_action(false, true, true, false, false, true), MacZoomAction::Zoom);
    // Adopted panel, borderless, non-resizable, fullscreen, or disabled zoom button -> Ignore.
    assert_eq!(macos_zoom_action(true, true, true, false, true, true), MacZoomAction::Ignore);
    assert_eq!(macos_zoom_action(false, false, true, false, true, true), MacZoomAction::Ignore);
    assert_eq!(macos_zoom_action(false, true, false, false, true, true), MacZoomAction::Ignore);
    assert_eq!(macos_zoom_action(false, true, true, true, true, true), MacZoomAction::Ignore);
    assert_eq!(macos_zoom_action(false, true, true, false, true, false), MacZoomAction::Ignore);
    assert_eq!(macos_zoom_action(false, true, true, false, false, false), MacZoomAction::Ignore);
}

#[test]
fn closed_window_handle_queries_and_direct_mutations_return_closed_without_panicking() {
    let handle = WindowHandle::new("closed");
    handle.native.ready.store(true, Ordering::Release);
    handle.native.number.store(42, Ordering::Release);
    handle.native.concealed.store(true, Ordering::Release);
    #[cfg(not(target_arch = "wasm32"))]
    handle.set_transient_outcome(Some(crate::TransientOutcome::Applied));

    assert!(!handle.is_ready());
    assert_eq!(handle.transient_outcome(), None);
    assert_eq!(handle.window_number(), None);
    assert_eq!(handle.scale(), None);
    assert_eq!(handle.display(), None);
    assert_eq!(handle.placement(), None);
    assert_eq!(handle.outer_size(), None);
    assert_eq!(handle.restorable_state(), None);
    assert!(!handle.is_concealed());
    assert!(!handle.set_concealed(true));
    assert!(!handle.set_concealed(false));
    assert!(!handle.raise());
    assert_eq!(handle.set_click_through(true), Err("window is closed".into()));
    assert!(!handle.native.click_through.load(Ordering::Acquire));
    assert_eq!(handle.set_pointer_position((10.0, 20.0)), Err("window is closed".into()));
    assert_eq!(handle.with_raw_handle(|_| ()), Err("window is closed".into()));
    assert_eq!(handle.with_raw_display_handle(|_| ()), Err("window is closed".into()));
    handle.set_taskbar(crate::Taskbar::default());
    assert!(!handle.headless_pending(), "direct WindowHandle calls must not enqueue wake events");
}

/// Structural seam guard for #3967: Windows `WindowHandle::window()` must reject destroyed HWNDs,
/// `sample_native_placement()` must read rects via the fallible Win32 helper rather than winit's
/// panicking `GetWindowRect`/`ClientToScreen`/`GetClientRect`, and `destroy_window_now()` must
/// detach `native_handle` immediately so fast-exit hooks never observe a stale `Weak<Window>`.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn windows_destroyed_hwnd_guards_stay_wired() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/window");
    let handle_src = std::fs::read_to_string(root.join("handle.rs")).expect("read handle.rs");
    let window_fn = handle_src
        .split("pub(super) fn window(&self)")
        .nth(1)
        .and_then(|s| s.split("pub(crate) fn native_window").next())
        .expect("locate WindowHandle::window");
    assert!(
        window_fn.contains("crate::platform::win32::is_live_window"),
        "WindowHandle::window must filter destroyed Win32 HWNDs via is_live_window",
    );

    let placement_src = std::fs::read_to_string(root.join("placement.rs")).expect("read placement.rs");
    let sample_fn = placement_src
        .split("pub(in crate::window) fn sample_native_placement(")
        .nth(1)
        .and_then(|s| s.split("fn sample_window_placement(").next())
        .expect("locate sample_native_placement");
    assert!(
        sample_fn.contains("crate::platform::win32::window_placement_rects"),
        "sample_native_placement must use fallible win32::window_placement_rects on Windows",
    );

    let close_src = std::fs::read_to_string(root.join("host/lifecycle/close.rs")).expect("read close.rs");
    let after_destroy = close_src
        .split("crate::platform::win32::destroy_window_now(&w.window);")
        .nth(1)
        .expect("locate destroy_window_now call in close.rs");
    let next_lines: String = after_destroy.lines().take(5).collect::<Vec<_>>().join("\n");
    assert!(
        next_lines.contains("self.clear_native_handle();"),
        "destroy_window_now must immediately detach native_handle via self.clear_native_handle()",
    );
}

#[test]
fn handle_queues_flash_requests_and_web_is_noop() {
    let handle = WindowHandle::new("alert");
    handle.flash(true);
    handle.flash(false);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let taken = handle.take_headless();
        assert!(matches!(taken[..], [WakeEvent::Flash(0, true), WakeEvent::Flash(0, false)]));
    }
    #[cfg(target_arch = "wasm32")]
    {
        assert!(!handle.headless_pending());
        assert!(handle.take_headless().is_empty());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn flash_routes_across_threads_through_bound_sink_and_latched_gpu_loss() {
    let handle = WindowHandle::new("alert");
    // Pre-bind call queues in FIFO order until bound.
    handle.flash(true);

    let seen = Arc::new(Mutex::new(Vec::<(usize, bool)>::new()));
    let sink = Arc::clone(&seen);
    handle.bind_sink(
        BoundSink::Test(Arc::new(move |ev| match ev {
            WakeEvent::Flash(slot, on) => sink.lock().unwrap().push((slot, on)),
            _ => panic!("unexpected wake event"),
        })),
        5,
        false,
    );

    let bg = handle.clone();
    std::thread::spawn(move || {
        bg.flash(false);
        bg.flash(true);
    })
    .join()
    .expect("background flash thread must not panic");

    assert_eq!(*seen.lock().unwrap(), vec![(5, true), (5, false), (5, true)]);
    assert!(!handle.headless_pending());

    assert_eq!(
        crate::window::host::gpu_loss::classify_latched_wake_event(&WakeEvent::Flash(0, true)),
        crate::window::host::gpu_loss::LatchedWakeAction::NonGpuShell,
    );
    assert_eq!(
        crate::window::host::gpu_loss::classify_latched_wake_event(&WakeEvent::Flash(0, false)),
        crate::window::host::gpu_loss::LatchedWakeAction::NonGpuShell,
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn flash_wake_preserves_timer_quiet_and_loop_frame_untouched() {
    use crate::window::host::events::note_wake_pacing;
    use crate::window::surface::{LoopFrame, TimerFrame};

    let now = crate::time::now();

    // Pending quiet timer + untouched loop frame stay intact across Flash(true) and Flash(false).
    let mut timer = TimerFrame::default();
    let mut loops = LoopFrame::default();
    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::Flash(0, true), &mut timer, &mut loops);
    note_wake_pacing(&WakeEvent::Flash(0, false), &mut timer, &mut loops);
    assert!(timer.take_quiet(), "WakeEvent::Flash must preserve QuietPending timer status");
    assert!(loops.only_loops(), "WakeEvent::Flash must leave LoopFrame untouched");

    // Latched quiet timer after a draw also stays intact across Flash.
    timer.asked_quiet(now);
    timer.drawn();
    note_wake_pacing(&WakeEvent::Flash(0, true), &mut timer, &mut loops);
    assert!(timer.take_quiet(), "WakeEvent::Flash must preserve QuietLatched timer status");
    assert!(loops.only_loops(), "WakeEvent::Flash must leave LoopFrame untouched after drawn()");

    // Contrast: DisplayTick preserves both; FrameSlot defers quiet clearing until Slot::came_back
    // resolves the wait outcome (never promoting Owed/Idle); Focus and Live clear both.
    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::DisplayTick(0), &mut timer, &mut loops);
    assert!(timer.take_quiet());
    assert!(loops.only_loops());

    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
    assert!(timer.take_quiet(), "FrameSlot defers quiet clearing to Slot::came_back");
    assert!(loops.only_loops());

    timer.asked_quiet(now);
    timer.drawn();
    note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
    assert!(timer.take_quiet(), "FrameSlot preserves QuietLatched until outcome resolves");
    assert!(loops.only_loops());

    timer.asked_quiet(now);
    timer.no_longer_quiet();
    note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
    assert!(!timer.take_quiet(), "FrameSlot must never promote Owed to quiet");
    assert!(loops.only_loops());

    #[cfg(target_os = "windows")]
    {
        use crate::window::slot::CameBack;

        for outcome in [CameBack::Ready, CameBack::Stale] {
            timer.asked_quiet(now);
            outcome.apply_quiet_timer(&mut timer);
            assert!(timer.take_quiet(), "{outcome:?} must preserve QuietPending");
            timer.asked_quiet(now);
            timer.drawn();
            outcome.apply_quiet_timer(&mut timer);
            assert!(timer.take_quiet(), "{outcome:?} must preserve QuietLatched");
            timer.asked_quiet(now);
            timer.no_longer_quiet();
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must never promote Owed");
            timer.drawn();
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must never promote Idle");
        }
        for outcome in [CameBack::TimedOut, CameBack::Probe, CameBack::Failed] {
            timer.asked_quiet(now);
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must clear QuietPending");
            timer.asked_quiet(now);
            timer.drawn();
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must clear QuietLatched");
        }
    }

    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::Focus(0), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert!(!loops.only_loops());

    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::Live(0), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert!(!loops.only_loops());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn flash_policy_maps_attention_and_life_states() {
    use crate::window::host::lifecycle::flash_applies_in_life;
    use crate::window::state::{Cover, Life};
    use crate::window::surface::win::user_attention_for_flash;

    assert_eq!(user_attention_for_flash(true), Some(winit::window::UserAttentionType::Informational));
    assert_eq!(user_attention_for_flash(false), None);

    let mut life = Life::default();
    assert!(!flash_applies_in_life(life, true));
    assert!(!flash_applies_in_life(life, false));

    assert!(life.show());
    assert!(flash_applies_in_life(life, true));
    assert!(flash_applies_in_life(life, false));

    // Minimized / occluded windows remain `Life::Shown { sight: Sight::Covered(_) }`.
    assert!(!life.cover(Cover::System, true));
    assert!(flash_applies_in_life(life, true));
    assert!(flash_applies_in_life(life, false));

    // Hidden windows do not start attention, but still allow clearing stale OS urgency hints.
    life.hide(|| 1);
    assert!(!flash_applies_in_life(life, true));
    assert!(flash_applies_in_life(life, false));

    // Finished / closed windows ignore both.
    life.finish();
    assert!(!flash_applies_in_life(life, true));
    assert!(!flash_applies_in_life(life, false));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn flash_does_not_steal_focus_unminimize_or_request_redraw() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/window");
    let show_src = std::fs::read_to_string(root.join("host/lifecycle/show.rs")).expect("read show.rs");
    let flash_fn = show_src
        .split("pub(in crate::window) fn flash(&mut self, on: bool)")
        .nth(1)
        .and_then(|s| s.split("/// Wayland: activates this window").next())
        .expect("locate Host::flash");
    assert!(flash_fn.contains("w.flash(on)"), "Host::flash must delegate to Win::flash: {flash_fn}");
    for forbidden in ["unminimize_window", "wayland_activate", ".focus(", "request_redraw", "reset_frame_hold"] {
        assert!(!flash_fn.contains(forbidden), "Host::flash must not call {forbidden}: {flash_fn}");
    }

    let handler_src = std::fs::read_to_string(root.join("handler.rs")).expect("read handler.rs");
    let promote_line = handler_src
        .lines()
        .find(|l| l.contains("focus_order.promote"))
        .expect("locate focus_order.promote");
    let promote_ctx = handler_src
        .split(promote_line)
        .next()
        .and_then(|s| s.lines().last())
        .expect("locate focus_order guard");
    assert!(!promote_ctx.contains("Flash"), "WakeEvent::Flash must not promote focus_order: {promote_ctx}");

    let win_src = std::fs::read_to_string(root.join("surface/win.rs")).expect("read win.rs");
    let win_flash = win_src
        .split("pub(in crate::window) fn flash(&self, on: bool)")
        .nth(1)
        .and_then(|s| s.split("pub(in crate::window) fn is_panel").next())
        .expect("locate Win::flash");
    assert!(win_flash.contains("crate::platform::win32::is_live_window"));
    assert!(win_flash.contains("crate::platform::win32::taskbar::flash"));
    assert!(win_flash.contains("request_user_attention(user_attention_for_flash(on))"));
}
