//! Unit tests for `on_window_pointer`, zero-alloc privacy-safe `Runtime::visit_layout`,
//! and `OverlaySpec` observability parity (`on_frame_encoded`, `on_frame_drawn`,
//! `on_window_pointer`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::{
    App, AppSpec, Color, Cx, El, Env, LayoutNode, OverlaySpec, PointerHandled, Runtime, ScrollSpec,
    SharedWindowSpec, WebIsland, WindowPointerEvent, WindowPointerKind, WindowSpec, col, el, text,
};

#[derive(Default)]
struct Demo {
    clicks: u32,
}

fn demo_view(_s: &Demo, _cx: &mut Cx<Demo>) -> El {
    col()
        .trace_name("root")
        .size(200.0, 320.0)
        .fill(Color::WHITE)
        .child(
            el().key("dyn-secret-btn-key")
                .trace_name("save_btn")
                .role("button")
                .size(200.0, 40.0)
                .on_press(|s: &mut Demo| s.clicks += 1)
                .child(text("Save secret payload")),
        )
        .child(
            el().key("dyn-static-key")
                .trace_name("static_box")
                .size(200.0, 40.0)
                .child(text("Plain label")),
        )
        .child(
            el().key("dyn-disabled-key")
                .trace_name("disabled_btn")
                .role("button")
                .disabled(true)
                .size(200.0, 40.0)
                .on_press(|s: &mut Demo| s.clicks += 1),
        )
        .child(
            el().key("dyn-focus-key")
                .trace_name("focus_ctl")
                .focusable(true)
                .size(200.0, 40.0),
        )
        .child(
            el().key("dyn-secure-key")
                .trace_name("secret_box")
                .secure()
                .size(200.0, 40.0)
                .child(text("s3cr3t")),
        )
        .child(
            col()
                .key("scroller")
                .trace_name("scroll_box")
                .size(200.0, 120.0)
                .scroll(ScrollSpec::default())
                .child(el().trace_name("scroll_item").size(200.0, 400.0)),
        )
}

fn build_demo_runtime(
    sink: Option<Rc<RefCell<Vec<WindowPointerEvent>>>>,
    window_key: &str,
) -> Box<Runtime<Demo>> {
    let spec = AppSpec::new("obs-demo", (200.0, 320.0), Demo::default, demo_view);
    let mut app = App::new(spec);
    if let Some(sink) = sink {
        app = app.on_window_pointer(move |ev| sink.borrow_mut().push(ev.clone()));
    }
    let (spec, state, _, runtime) = app.into_parts(None);
    let mut rt = crate::app::runtime_for_configured(
        &spec,
        state,
        spec.size,
        Env::new(false, 1.0),
        Arc::new(|| {}),
        Some(runtime),
    );
    rt.set_window_key(Some(window_key));
    rt.set_wheel_glide(false);
    rt.frame(1.0 / 60.0);
    rt
}

fn assert_copy<T: Copy>() {}

#[test]
fn unset_observability_hooks_default_to_none_and_stay_inactive() {
    assert_copy::<LayoutNode>();
    assert_copy::<WindowPointerKind>();
    assert_copy::<PointerHandled>();
    assert!(!PointerHandled::None.is_handled());
    assert!(PointerHandled::BuiltIn.is_handled());
    assert!(PointerHandled::Handler.is_handled());

    let rt = build_demo_runtime(None, "plain");
    assert!(!rt.core().has_window_pointer_hook());

    let app = App::new(AppSpec::new("plain", (100.0, 80.0), || (), |_, _| el()));
    assert!(app.runtime.core.on_window_pointer.is_none());

    let win = WindowSpec::new(
        "sec",
        AppSpec::new("sec", (100.0, 80.0), || (), |_, _| el()),
    )
    .on_window_pointer(|_| {});
    assert!(win.app.runtime.core.on_window_pointer.is_some());

    let shared_plain = SharedWindowSpec::new("sw", "SW", (100.0, 80.0), |_: &(), _| el());
    assert!(!shared_plain.has_window_pointer_hook());
    assert!(shared_plain.options.extra.is_none());
    let shared_hooked = shared_plain
        .on_window_pointer(|_| {})
        .options(crate::WindowOptions::default());
    assert!(shared_hooked.has_window_pointer_hook());

    let island_plain = WebIsland::new("canvas-a", |_: &(), _| el());
    assert!(!island_plain.has_window_pointer_hook());
    let mut island_hooked = island_plain.on_window_pointer(|_| {});
    assert!(island_hooked.has_window_pointer_hook());
    assert!(
        island_hooked
            .take_window_observability()
            .on_frame_observation
            .is_none()
    );
    assert!(!island_hooked.has_window_pointer_hook());

    let mut island_both = WebIsland::new("canvas-b", |_: &(), _| el())
        .on_window_pointer(|_| {})
        .on_frame_observation_when(crate::FrameGate::new(false), |_| {});
    assert!(island_both.has_window_pointer_hook());
    assert!(
        island_both
            .take_window_observability()
            .on_frame_observation
            .is_some()
    );
    assert!(!island_both.has_window_pointer_hook());
    drop(WebIsland::new("canvas-c", |_: &(), _| el()).on_window_pointer(|_| {}));

    let ov_plain = OverlaySpec::new("hud", (100.0, 40.0), |_: &(), _| el());
    assert!(ov_plain.on_frame_encoded.is_none());
    assert!(ov_plain.on_frame_drawn.is_none());
    assert!(ov_plain.runtime.core.on_window_pointer.is_none());
}

#[test]
fn pointer_hook_reports_handled_builtin_dead_click_drag_and_scroll() {
    let events = Rc::new(RefCell::new(Vec::<WindowPointerEvent>::new()));
    let mut rt = build_demo_runtime(Some(Rc::clone(&events)), "main-win");
    assert!(rt.core().has_window_pointer_hook());

    // Capture stable button id from visit_layout.
    let mut save_id = None;
    rt.visit_layout(|n| {
        if n.trace_name == Some("save_btn") {
            save_id = Some(n.id);
        }
    });
    let save_id = save_id.expect("save_btn presented");

    // 1. Click explicit on_press button at (20, 20).
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    {
        let log = events.borrow();
        let kinds: Vec<_> = log.iter().map(WindowPointerEvent::kind).collect();
        assert_eq!(
            kinds,
            vec![
                WindowPointerKind::Down,
                WindowPointerKind::Up,
                WindowPointerKind::Click
            ]
        );
        let click = &log[2];
        assert_eq!(click.window(), Some("main-win"));
        assert_eq!(click.pos(), [20.0, 20.0]);
        assert_eq!(click.node_id(), Some(save_id));
        assert_eq!(click.role(), "button");
        assert_eq!(click.trace_name(), Some("save_btn"));
        assert!(!click.disabled());
        assert_eq!(click.handled(), PointerHandled::Handler);
        assert!(click.is_handled());
    }
    events.borrow_mut().clear();

    // 2. Dead click on static element at (20, 60).
    rt.pointer_down(20.0, 60.0);
    rt.pointer_up(20.0, 60.0);
    {
        let log = events.borrow();
        let click = log
            .iter()
            .find(|e| e.kind() == WindowPointerKind::Click)
            .expect("dead click emitted");
        assert_eq!(click.handled(), PointerHandled::None);
        assert!(!click.is_handled());
        assert!(!click.disabled());
    }
    events.borrow_mut().clear();

    // 3. Click on disabled button at (20, 100).
    rt.pointer_down(20.0, 100.0);
    rt.pointer_up(20.0, 100.0);
    {
        let log = events.borrow();
        let click = log
            .iter()
            .find(|e| e.kind() == WindowPointerKind::Click)
            .expect("disabled click emitted");
        assert!(click.disabled());
        assert_eq!(click.handled(), PointerHandled::None);
    }
    events.borrow_mut().clear();

    // 4. Click on focusable control at (20, 140) -> BuiltIn.
    rt.pointer_down(20.0, 140.0);
    rt.pointer_up(20.0, 140.0);
    {
        let log = events.borrow();
        let click = log
            .iter()
            .find(|e| e.kind() == WindowPointerKind::Click)
            .expect("focus click emitted");
        assert_eq!(click.handled(), PointerHandled::BuiltIn);
        assert!(click.is_handled());
    }
    events.borrow_mut().clear();

    // 5. Drag past click slop produces no synthesized Click.
    rt.pointer_down(20.0, 60.0);
    rt.pointer_move(90.0, 60.0);
    rt.pointer_up(90.0, 60.0);
    {
        let log = events.borrow();
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Down));
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Move));
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Up));
        assert!(!log.iter().any(|e| e.kind() == WindowPointerKind::Click));
    }
    events.borrow_mut().clear();

    // 6. Scroll inside scroll_box (20, 240) -> BuiltIn; scroll over non-scrollable static_box -> None.
    rt.wheel(20.0, 240.0, -40.0);
    rt.wheel(20.0, 60.0, -40.0);
    {
        let log = events.borrow();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].kind(), WindowPointerKind::Scroll);
        assert_eq!(log[0].handled(), PointerHandled::BuiltIn);
        assert_eq!(log[1].kind(), WindowPointerKind::Scroll);
        assert_eq!(log[1].handled(), PointerHandled::None);
    }
}

#[test]
fn visit_layout_exposes_stable_ids_scroll_offsets_and_privacy_flags() {
    let mut rt = build_demo_runtime(None, "layout-win");

    let collect = |rt: &Runtime<Demo>| -> Vec<LayoutNode> {
        let mut out = Vec::new();
        rt.visit_layout(|n| out.push(*n));
        out
    };
    let first = collect(&rt);
    let by_name = |nodes: &[LayoutNode], name: &str| {
        nodes
            .iter()
            .copied()
            .find(|n| n.trace_name == Some(name))
            .expect(name)
    };

    let root = by_name(&first, "root");
    let save = by_name(&first, "save_btn");
    let disabled = by_name(&first, "disabled_btn");
    let secret = by_name(&first, "secret_box");
    let scroller = by_name(&first, "scroll_box");
    let item = by_name(&first, "scroll_item");

    assert_eq!(save.parent_id, Some(root.id));
    assert_eq!(save.role, "button");
    assert_eq!(root.effective_fill, Some(Color::WHITE));
    assert!(!save.disabled);
    assert!(disabled.disabled);
    assert!(!save.is_secure);
    assert!(secret.is_secure);
    assert!(scroller.clips);
    assert_eq!(scroller.scroll_axes, [false, true]);
    assert_eq!(scroller.scroll_offset, [0.0, 0.0]);
    assert_eq!(item.parent_id, Some(scroller.id));
    assert_eq!(item.scrolled, [0.0, 0.0]);

    // Child inside secure box inherits is_secure = true.
    let secret_child = first
        .iter()
        .copied()
        .find(|n| n.parent_id == Some(secret.id))
        .expect("secret child");
    assert!(secret_child.is_secure);
    assert_eq!(secret_child.trace_name, None);

    // Scroll, hover, press, and focus reflect on the next frame while IDs stay stable.
    rt.wheel(20.0, 240.0, -50.0);
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);

    let second = collect(&rt);
    let save2 = by_name(&second, "save_btn");
    let scroller2 = by_name(&second, "scroll_box");
    let item2 = by_name(&second, "scroll_item");
    assert_eq!(save2.id, save.id);
    assert_eq!(scroller2.id, scroller.id);
    assert!(save2.pressed);
    assert!(scroller2.scroll_offset[1] > 0.0);
    assert!(item2.scrolled[1] > 0.0);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn overlay_and_shared_window_wire_observability_hooks() {
    use std::sync::Mutex;

    use crate::FrameOutcome;
    use crate::app::shared_runtime::shared_runtime_for_spec;
    use crate::overlay::app::OverlayHost;
    use crate::window::DriverBridge;

    let encoded_names = Rc::new(RefCell::new(Vec::<(Option<String>, FrameOutcome)>::new()));
    let drawn_count = Rc::new(RefCell::new(0usize));
    let ptr_windows = Rc::new(RefCell::new(Vec::<Option<String>>::new()));

    let e_sink = Rc::clone(&encoded_names);
    let d_sink = Rc::clone(&drawn_count);
    let p_sink = Rc::clone(&ptr_windows);

    let ov_spec = OverlaySpec::new("hud-obs", (120.0, 40.0), |_: &(), _| {
        el().trace_name("hud_root").size(120.0, 40.0)
    })
    .on_frame_encoded(move |ev| {
        e_sink
            .borrow_mut()
            .push((ev.window().map(str::to_owned), ev.outcome()));
    })
    .on_frame_drawn(move |rt| {
        let mut count = 0usize;
        rt.visit_layout(|_| count += 1);
        *d_sink.borrow_mut() += count;
    })
    .on_window_pointer(move |ev| {
        p_sink.borrow_mut().push(ev.window().map(str::to_owned));
    });

    let app_spec = AppSpec::new("host", (200.0, 120.0), || (), |_, _| el());
    let (mut host, _) = OverlayHost::new(ov_spec, (), &app_spec, Default::default());
    assert_eq!(host.app.rt().window_key(), Some("hud-obs"));
    assert!(host.app.rt().has_window_pointer_hook());

    host.app.frame(1.0 / 60.0);
    let now = crate::time::now();
    let _seq = host.core.frame_reports.drawn(Some(now), None, now, 0.5);
    host.app.run_on_frame_drawn();
    host.app.pointer_down(10.0, 10.0);

    assert_eq!(
        *encoded_names.borrow(),
        vec![(Some("hud-obs".to_owned()), FrameOutcome::Drawn)]
    );
    assert!(*drawn_count.borrow() > 0);
    assert_eq!(*ptr_windows.borrow(), vec![Some("hud-obs".to_owned())]);

    // SharedWindowSpec wires on_window_pointer with Send + 'static.
    let shared_seen = Arc::new(Mutex::new(Vec::<WindowPointerKind>::new()));
    let s_sink = Arc::clone(&shared_seen);
    let sw_spec = SharedWindowSpec::new("peer-win", "Peer", (120.0, 60.0), |_: &(), _| el())
        .on_window_pointer(move |ev| {
            if let Ok(mut v) = s_sink.lock() {
                v.push(ev.kind());
            }
        });
    let shared_state = crate::runtime::shared_state::SharedState::new(());
    let shared_rt = shared_runtime_for_spec(
        &sw_spec,
        shared_state,
        (120.0, 60.0),
        Env::default(),
        Arc::new(|| {}),
        None,
        false,
    );
    assert!(shared_rt.core.has_window_pointer_hook());
}

#[test]
fn multi_touch_does_not_synthesize_click() {
    use crate::TouchPhase;

    let events = Rc::new(RefCell::new(Vec::<WindowPointerEvent>::new()));
    let mut rt = build_demo_runtime(Some(Rc::clone(&events)), "touch-win");

    // Baseline single-finger tap emits Down, Up, Click.
    rt.touch(1, TouchPhase::Started, 20.0, 60.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 20.0, 60.0, 0.05);
    assert_eq!(
        events
            .borrow()
            .iter()
            .map(WindowPointerEvent::kind)
            .collect::<Vec<_>>(),
        vec![
            WindowPointerKind::Down,
            WindowPointerKind::Up,
            WindowPointerKind::Click,
        ]
    );
    events.borrow_mut().clear();

    // Second finger presses and releases before first lifts -> no Click.
    rt.touch(1, TouchPhase::Started, 20.0, 60.0, 0.10);
    rt.touch(2, TouchPhase::Started, 100.0, 60.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 100.0, 60.0, 0.14);
    rt.touch(1, TouchPhase::Ended, 20.0, 60.0, 0.16);
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| e.kind() == WindowPointerKind::Click)
    );
    events.borrow_mut().clear();

    // Second finger presses and cancels before first lifts -> no Click.
    rt.touch(1, TouchPhase::Started, 20.0, 60.0, 0.20);
    rt.touch(2, TouchPhase::Started, 100.0, 60.0, 0.22);
    rt.touch(2, TouchPhase::Cancelled, 100.0, 60.0, 0.24);
    rt.touch(1, TouchPhase::Ended, 20.0, 60.0, 0.26);
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| e.kind() == WindowPointerKind::Click)
    );
    events.borrow_mut().clear();

    // First finger lifts while second stays down, then second lifts -> no Click.
    rt.touch(1, TouchPhase::Started, 20.0, 60.0, 0.30);
    rt.touch(2, TouchPhase::Started, 100.0, 60.0, 0.32);
    rt.touch(1, TouchPhase::Ended, 20.0, 60.0, 0.34);
    rt.touch(2, TouchPhase::Ended, 100.0, 60.0, 0.36);
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| e.kind() == WindowPointerKind::Click)
    );
    events.borrow_mut().clear();

    // Third finger taps while first remains held -> no Click.
    rt.touch(1, TouchPhase::Started, 20.0, 60.0, 0.40);
    rt.touch(2, TouchPhase::Started, 100.0, 60.0, 0.42);
    rt.touch(2, TouchPhase::Ended, 100.0, 60.0, 0.44);
    rt.touch(3, TouchPhase::Started, 140.0, 60.0, 0.46);
    rt.touch(3, TouchPhase::Ended, 140.0, 60.0, 0.48);
    rt.touch(1, TouchPhase::Ended, 20.0, 60.0, 0.50);
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| e.kind() == WindowPointerKind::Click)
    );
    events.borrow_mut().clear();

    // Multi-touch cancellation on an on_press button triggers neither on_press nor Click.
    rt.touch(10, TouchPhase::Started, 20.0, 20.0, 0.60);
    rt.touch(11, TouchPhase::Started, 100.0, 20.0, 0.62);
    rt.touch(11, TouchPhase::Cancelled, 100.0, 20.0, 0.64);
    rt.touch(10, TouchPhase::Ended, 20.0, 20.0, 0.66);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 0);
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| e.kind() == WindowPointerKind::Click)
    );
}

#[test]
fn wheel_hook_classifies_after_handler_runs() {
    use crate::{GesturePhase, WheelEvent};

    #[derive(Default)]
    struct WheelDemo {
        claim_plain: bool,
        claim_scroll: bool,
        plain_seen: usize,
        scroll_seen: usize,
    }

    fn view(_: &WheelDemo, _: &mut Cx<WheelDemo>) -> El {
        col()
            .size(200.0, 200.0)
            .child(el().trace_name("plain_wheel").size(200.0, 80.0).on_wheel(
                |s: &mut WheelDemo, _, _| {
                    s.plain_seen += 1;
                    s.claim_plain
                },
            ))
            .child(
                col()
                    .trace_name("scroll_wheel")
                    .size(200.0, 120.0)
                    .scroll(ScrollSpec::default())
                    .on_wheel(|s: &mut WheelDemo, _, _| {
                        s.scroll_seen += 1;
                        s.claim_scroll
                    })
                    .child(el().size(200.0, 400.0)),
            )
    }

    let events = Rc::new(RefCell::new(Vec::<WindowPointerEvent>::new()));
    let sink = Rc::clone(&events);
    let app = App::new(AppSpec::new(
        "wheel-obs",
        (200.0, 200.0),
        WheelDemo::default,
        view,
    ))
    .on_window_pointer(move |ev| sink.borrow_mut().push(ev.clone()));
    let (spec, state, _, runtime) = app.into_parts(None);
    let mut rt = crate::app::runtime_for_configured(
        &spec,
        state,
        spec.size,
        Env::new(false, 1.0),
        Arc::new(|| {}),
        Some(runtime),
    );
    rt.set_wheel_glide(false);
    rt.frame(1.0 / 60.0);

    // 1. Declining handler over non-scrollable element -> deferred until frame, then None.
    rt.wheel_event(
        WheelEvent::new(0.0, -30.0)
            .at(20.0, 40.0)
            .phase(GesturePhase::Began)
            .time(Some(1.0)),
    );
    assert!(events.borrow().is_empty());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.plain_seen, 1);
    {
        let log = events.borrow();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].kind(), WindowPointerKind::Scroll);
        assert_eq!(log[0].handled(), PointerHandled::None);
    }
    events.borrow_mut().clear();

    // 2. Declining handler over scroll view -> falls through to BuiltIn scroll.
    rt.wheel_event(
        WheelEvent::new(0.0, -30.0)
            .at(20.0, 140.0)
            .phase(GesturePhase::Began)
            .time(Some(2.0)),
    );
    assert!(events.borrow().is_empty());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.scroll_seen, 1);
    {
        let log = events.borrow();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].kind(), WindowPointerKind::Scroll);
        assert_eq!(log[0].handled(), PointerHandled::BuiltIn);
    }
    events.borrow_mut().clear();

    // 3. Accepting handler -> Handler targeting the accepting node.
    rt.state.claim_plain = true;
    rt.wheel_event(
        WheelEvent::new(0.0, -30.0)
            .at(20.0, 40.0)
            .phase(GesturePhase::Began)
            .time(Some(3.0)),
    );
    assert!(events.borrow().is_empty());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.plain_seen, 2);
    {
        let log = events.borrow();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].kind(), WindowPointerKind::Scroll);
        assert_eq!(log[0].handled(), PointerHandled::Handler);
        assert_eq!(log[0].trace_name(), Some("plain_wheel"));
    }
}

#[test]
fn raw_first_multi_touch_does_not_synthesize_click() {
    use crate::{TouchEvent, TouchPhase};

    #[derive(Default)]
    struct RawDemo {
        claim: bool,
        raw_seen: usize,
    }

    fn view(_: &RawDemo, _: &mut Cx<RawDemo>) -> El {
        col()
            .size(200.0, 160.0)
            .child(el().trace_name("raw_pad").size(200.0, 80.0).on_touch(
                |s: &mut RawDemo, _ev: TouchEvent, _| {
                    s.raw_seen += 1;
                    s.claim
                },
            ))
            .child(el().trace_name("plain_pad").size(200.0, 80.0))
    }

    let events = Rc::new(RefCell::new(Vec::<WindowPointerEvent>::new()));
    let sink = Rc::clone(&events);
    let app = App::new(AppSpec::new(
        "raw-touch-obs",
        (200.0, 160.0),
        RawDemo::default,
        view,
    ))
    .on_window_pointer(move |ev| sink.borrow_mut().push(ev.clone()));
    let (spec, state, _, runtime) = app.into_parts(None);
    let mut rt = crate::app::runtime_for_configured(
        &spec,
        state,
        spec.size,
        Env::new(false, 1.0),
        Arc::new(|| {}),
        Some(runtime),
    );
    rt.state.claim = true;
    rt.frame(1.0 / 60.0);

    // 1. Finger A holds a claimed raw `on_touch` target; finger B taps plain area -> no Click.
    rt.touch(1, TouchPhase::Started, 20.0, 40.0, 0.10);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.raw_seen, 1);
    assert!(rt.touching());
    rt.touch(2, TouchPhase::Started, 20.0, 120.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 20.0, 120.0, 0.14);
    rt.touch(1, TouchPhase::Ended, 20.0, 40.0, 0.16);
    rt.frame(1.0 / 60.0);
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| e.kind() == WindowPointerKind::Click)
    );
    events.borrow_mut().clear();

    // 2. Single-finger tap on a declined raw `on_touch` target still synthesizes a Click.
    rt.state.claim = false;
    rt.touch(3, TouchPhase::Started, 20.0, 40.0, 0.20);
    rt.frame(1.0 / 60.0);
    rt.touch(3, TouchPhase::Ended, 20.0, 40.0, 0.22);
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| e.kind() == WindowPointerKind::Click)
            .count(),
        1
    );
}

#[test]
fn pointer_hook_reports_every_mouse_button_and_none_for_touch_move_scroll() {
    use crate::{PointerButton, TouchPhase};

    let events = Rc::new(RefCell::new(Vec::<WindowPointerEvent>::new()));
    let mut rt = build_demo_runtime(Some(Rc::clone(&events)), "btn-win");

    // Primary reports Down, Up, and Click with Some(Primary).
    rt.button_down(20.0, 60.0, PointerButton::Primary);
    rt.button_up(20.0, 60.0, PointerButton::Primary);
    rt.frame(1.0 / 60.0);
    {
        let seen: Vec<_> = events.borrow().iter().map(|e| (e.kind(), e.button())).collect();
        assert_eq!(
            seen,
            vec![
                (WindowPointerKind::Down, Some(PointerButton::Primary)),
                (WindowPointerKind::Up, Some(PointerButton::Primary)),
                (WindowPointerKind::Click, Some(PointerButton::Primary)),
            ]
        );
    }
    events.borrow_mut().clear();

    // Every non-primary button reports Down and Up with its exact button and no Click.
    for button in [
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
        PointerButton::Forward,
        PointerButton::Other(9),
    ] {
        rt.button_down(20.0, 60.0, button);
        rt.pointer_move(40.0, 60.0);
        rt.button_up(40.0, 60.0, button);
        rt.frame(1.0 / 60.0);
        let seen: Vec<_> = events.borrow().iter().map(|e| (e.kind(), e.button())).collect();
        assert_eq!(
            seen,
            vec![
                (WindowPointerKind::Down, Some(button)),
                (WindowPointerKind::Move, None),
                (WindowPointerKind::Up, Some(button)),
            ],
            "unexpected sequence for {button:?}"
        );
        events.borrow_mut().clear();
    }

    // Overlapping buttons distinguish each press and release in order.
    rt.button_down(20.0, 60.0, PointerButton::Primary);
    rt.button_down(20.0, 60.0, PointerButton::Secondary);
    rt.button_down(20.0, 60.0, PointerButton::Middle);
    rt.button_up(20.0, 60.0, PointerButton::Middle);
    rt.button_up(20.0, 60.0, PointerButton::Secondary);
    rt.button_up(20.0, 60.0, PointerButton::Primary);
    rt.frame(1.0 / 60.0);
    {
        let seen: Vec<_> = events.borrow().iter().map(|e| (e.kind(), e.button())).collect();
        assert_eq!(
            seen,
            vec![
                (WindowPointerKind::Down, Some(PointerButton::Primary)),
                (WindowPointerKind::Down, Some(PointerButton::Secondary)),
                (WindowPointerKind::Down, Some(PointerButton::Middle)),
                (WindowPointerKind::Up, Some(PointerButton::Middle)),
                (WindowPointerKind::Up, Some(PointerButton::Secondary)),
                (WindowPointerKind::Up, Some(PointerButton::Primary)),
                (WindowPointerKind::Click, Some(PointerButton::Primary)),
            ]
        );
    }
    events.borrow_mut().clear();

    // Scroll and touch events report button() == None.
    rt.wheel(20.0, 240.0, -20.0);
    rt.touch(1, TouchPhase::Started, 20.0, 60.0, 0.10);
    rt.touch(1, TouchPhase::Moved, 21.0, 60.0, 0.11);
    rt.touch(1, TouchPhase::Ended, 21.0, 60.0, 0.12);
    {
        let log = events.borrow();
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Scroll));
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Down));
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Move));
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Up));
        assert!(log.iter().any(|e| e.kind() == WindowPointerKind::Click));
        assert!(log.iter().all(|e| e.button().is_none()));
    }
}

#[test]
fn pointer_hook_classifies_extra_button_targets_and_handled_state() {
    use crate::PointerButton;

    #[derive(Default)]
    struct BtnState {
        middle: u32,
        opted: u32,
        extra: u32,
        secondary: u32,
    }

    fn view(_s: &BtnState, _cx: &mut Cx<BtnState>) -> El {
        col()
            .size(200.0, 200.0)
            .child(
                el().trace_name("middle_btn")
                    .size(200.0, 40.0)
                    .on_middle_press(|s: &mut BtnState| s.middle += 1)
                    .child(el().trace_name("middle_child").size(200.0, 40.0)),
            )
            .child(
                el().trace_name("opted_btn")
                    .size(200.0, 40.0)
                    .pointer_buttons([PointerButton::Back, PointerButton::Other(9)])
                    .on_press(|s: &mut BtnState| s.opted += 1)
                    .child(el().trace_name("opted_child").size(200.0, 40.0)),
            )
            .child(
                el().trace_name("on_button_box")
                    .size(200.0, 40.0)
                    .on_button(|s: &mut BtnState, _b, _tx| {
                        s.extra += 1;
                        true
                    }),
            )
            .child(
                el().trace_name("secondary_only")
                    .size(200.0, 40.0)
                    .on_secondary_press(|s: &mut BtnState, _p, _tx| s.secondary += 1),
            )
    }

    let events = Rc::new(RefCell::new(Vec::<WindowPointerEvent>::new()));
    let sink = Rc::clone(&events);
    let app = App::new(AppSpec::new("extra-btn-obs", (200.0, 200.0), BtnState::default, view))
        .on_window_pointer(move |ev| sink.borrow_mut().push(ev.clone()));
    let (spec, state, _, runtime) = app.into_parts(None);
    let mut rt = crate::app::runtime_for_configured(
        &spec,
        state,
        spec.size,
        Env::new(false, 1.0),
        Arc::new(|| {}),
        Some(runtime),
    );
    rt.frame(1.0 / 60.0);

    // Middle press on a child of `on_middle_press` targets the holding ancestor as Handler.
    rt.button_down(20.0, 20.0, PointerButton::Middle);
    rt.button_up(20.0, 20.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.middle, 1);
    {
        let log = events.borrow();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].trace_name(), Some("middle_btn"));
        assert_eq!(log[0].handled(), PointerHandled::Handler);
        assert_eq!(log[1].trace_name(), Some("middle_btn"));
        assert_eq!(log[1].handled(), PointerHandled::Handler);
    }
    events.borrow_mut().clear();

    // Opted-in `pointer_buttons` targets the holding ancestor as Handler; un-opted Forward is None.
    for button in [PointerButton::Back, PointerButton::Other(9)] {
        rt.button_down(20.0, 60.0, button);
        rt.button_up(20.0, 60.0, button);
        rt.frame(1.0 / 60.0);
        let log = events.borrow();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].trace_name(), Some("opted_btn"));
        assert_eq!(log[0].handled(), PointerHandled::Handler);
        assert_eq!(log[1].trace_name(), Some("opted_btn"));
        assert_eq!(log[1].handled(), PointerHandled::Handler);
        drop(log);
        events.borrow_mut().clear();
    }
    assert_eq!(rt.state.opted, 2);

    rt.button_down(20.0, 60.0, PointerButton::Forward);
    rt.button_up(20.0, 60.0, PointerButton::Forward);
    assert_eq!(events.borrow()[0].handled(), PointerHandled::None);
    assert_eq!(events.borrow()[1].handled(), PointerHandled::None);
    events.borrow_mut().clear();

    // `on_button` marks Down as Handler.
    rt.button_down(20.0, 100.0, PointerButton::Forward);
    rt.button_up(20.0, 100.0, PointerButton::Forward);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.extra, 1);
    assert_eq!(events.borrow()[0].handled(), PointerHandled::Handler);
    events.borrow_mut().clear();

    // A secondary-only element is Handler for Secondary, not for Middle/Back.
    rt.button_down(20.0, 140.0, PointerButton::Middle);
    rt.button_up(20.0, 140.0, PointerButton::Middle);
    assert_eq!(events.borrow()[0].handled(), PointerHandled::None);
    assert_eq!(events.borrow()[1].handled(), PointerHandled::None);
    events.borrow_mut().clear();

    rt.button_down(20.0, 140.0, PointerButton::Secondary);
    rt.button_up(20.0, 140.0, PointerButton::Secondary);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.secondary, 1);
    assert_eq!(events.borrow()[0].handled(), PointerHandled::Handler);
    assert_eq!(events.borrow()[1].handled(), PointerHandled::Handler);
}

#[test]
fn pointer_hook_classifies_primary_selection_middle_paste_as_builtin() {
    use crate::{ClipboardContent, PointerButton, TextEdit, TextStyle, text_input};

    struct PasteState {
        edit: TextEdit,
        middle: u32,
    }

    fn view(s: &PasteState, _cx: &mut Cx<PasteState>) -> El {
        col()
            .size(220.0, 80.0)
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
                    .single_line()
                    .label("Paste field")
                    .trace_name("paste_field")
                    .size(200.0, 40.0)
                    .on_middle_press(|s: &mut PasteState| s.middle += 1)
                    .on_edit(|s: &mut PasteState| &mut s.edit),
            )
    }

    let events = Rc::new(RefCell::new(Vec::<WindowPointerEvent>::new()));
    let sink = Rc::clone(&events);
    let app = App::new(AppSpec::new(
        "primary-paste-obs",
        (220.0, 80.0),
        || PasteState { edit: TextEdit::new("world"), middle: 0 },
        view,
    ))
    .on_window_pointer(move |ev| sink.borrow_mut().push(ev.clone()));
    let (spec, state, _, runtime) = app.into_parts(None);
    let mut rt = crate::app::runtime_for_configured(
        &spec,
        state,
        spec.size,
        Env::new(false, 1.0),
        Arc::new(|| {}),
        Some(runtime),
    );
    rt.frame(1.0 / 60.0);

    // Primary-selection middle click pastes into the field as BuiltIn and suppresses on_middle_press.
    {
        let (core, mut app) = rt.split_mut();
        core.button_down_with_primary(&mut app, 2.0, 20.0, PointerButton::Middle, true);
    }
    rt.button_up(2.0, 20.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.middle, 0);
    let queued = rt.core_mut().edit.primary.paste.take();
    assert!(queued.is_some(), "expected primary paste to be queued");
    {
        let log = events.borrow();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].kind(), WindowPointerKind::Down);
        assert_eq!(log[0].button(), Some(PointerButton::Middle));
        assert_eq!(log[0].trace_name(), Some("paste_field"));
        assert_eq!(log[0].handled(), PointerHandled::BuiltIn);
        assert_eq!(log[1].kind(), WindowPointerKind::Up);
        assert_eq!(log[1].button(), Some(PointerButton::Middle));
    }
    rt.paste_result(queued, ClipboardContent::new("hello "));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.text, "hello world");
    events.borrow_mut().clear();

    // Without primary paste enabled, the same middle click runs on_middle_press as Handler.
    {
        let (core, mut app) = rt.split_mut();
        core.button_down_with_primary(&mut app, 2.0, 20.0, PointerButton::Middle, false);
    }
    rt.button_up(2.0, 20.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.middle, 1);
    assert!(rt.core().edit.primary.paste.is_none());
    {
        let log = events.borrow();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].kind(), WindowPointerKind::Down);
        assert_eq!(log[0].button(), Some(PointerButton::Middle));
        assert_eq!(log[0].handled(), PointerHandled::Handler);
        assert_eq!(log[1].kind(), WindowPointerKind::Up);
        assert_eq!(log[1].button(), Some(PointerButton::Middle));
        assert_eq!(log[1].handled(), PointerHandled::Handler);
    }
}
