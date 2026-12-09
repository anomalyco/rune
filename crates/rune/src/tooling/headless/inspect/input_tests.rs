//! Unit tests for headless `--inspect-socket` `pointer-leave`, out-of-bounds `move` leave, and
//! cross-window `SelectWindow` (`AppDrag` and `drag_out`) input sequences.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, mpsc};

use serde_json::Value;

use super::super::super::HeadlessWake;
use super::super::super::windows::{HostedWindow, OpenedGuard, WindowPool};
use super::super::dispatch::HeadlessInspectBridge;
use crate::app_drag::{DragPayload, PayloadDragOutcome, PayloadHoverPhase, reset_global_for_test};
use crate::drag_out::{DragItem, DragOutcome};
use crate::frame::clock::FrameClock;
use crate::tooling::inspect_socket::protocol::{ERR_INPUT, ParseOutcome, parse_line};
use crate::tooling::inspect_socket::transport::{IncomingRequest, ReplyHandle};
use crate::tooling::{Args, try_desktop};
use crate::{App, AppSpec, Color, Cx, El, WindowOptions, col, el};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

struct DragTestGuard;

impl DragTestGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragTestGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

fn send_rpc(
    bridge: &mut HeadlessInspectBridge,
    pool: &mut WindowPool,
    clocks: &mut [FrameClock],
    raw: &str,
    now: crate::time::Instant,
) -> mpsc::Receiver<Value> {
    let ParseOutcome::Request(request) = parse_line(raw) else {
        panic!("expected valid JSON-RPC request: {raw}");
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let reply = ReplyHandle::new(request.id.clone(), tx);
    bridge.dispatch_one(
        IncomingRequest { request, reply },
        pool,
        1.0,
        now,
        0.0,
        clocks,
        None,
    );
    rx
}

fn step_cpu_frame(win: &mut HostedWindow, dt: f64) {
    win.inspect.redraw = false;
    let animating = win.app.frame(dt);
    win.idle = !animating && win.frame_anim.is_none();
    win.inspect.record_present();
}

#[test]
fn headless_inspect_pointer_leave_and_oob_move_clear_hover_and_crosshair() {
    #[derive(Default)]
    struct HoverLog {
        hover_events: Vec<bool>,
        hovered: bool,
        drag_points: Vec<[f32; 2]>,
    }

    thread_local! {
        static HOVER_LOG: RefCell<Option<Arc<Mutex<HoverLog>>>> = const { RefCell::new(None) };
    }

    struct CanvasState {
        log: Arc<Mutex<HoverLog>>,
    }

    fn init_canvas() -> CanvasState {
        CanvasState {
            log: HOVER_LOG.with(|slot| slot.borrow().clone().expect("hover log initialized")),
        }
    }

    fn canvas_view(s: &CanvasState, _: &mut Cx<CanvasState>) -> El {
        let hovered = s.log.lock().unwrap().hovered;
        let mut root = col().w_full().h_full().child(
            el().key("canvas")
                .size(200.0, 120.0)
                .fill(rgb(0.1, 0.1, 0.2))
                .on_hover_change(|st: &mut CanvasState, over, _| {
                    let mut log = st.log.lock().unwrap();
                    log.hover_events.push(over);
                    log.hovered = over;
                })
                .on_drag(|st: &mut CanvasState, d, _| {
                    st.log.lock().unwrap().drag_points.push(d.window);
                }),
        );
        if hovered {
            root = root.child(el().key("crosshair").size(10.0, 10.0));
        }
        root
    }

    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HoverLog::default()));
    HOVER_LOG.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&log)));
    let app = App::new(AppSpec::new("main", (200.0, 120.0), init_canvas, canvas_view));
    let mut win = HostedWindow::from_app(
        "main".into(),
        app,
        WindowOptions::default(),
        None,
        false,
        &args,
        true,
        true,
        1.0,
        true,
        wake.clone(),
    )
    .expect("build canvas window");
    HOVER_LOG.with(|slot| *slot.borrow_mut() = None);
    step_cpu_frame(&mut win, 0.0);

    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    // 1. Move inside canvas shows crosshair and records pointer.
    let mv = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"events":[{"type":"move","x":50,"y":40}],"awaitFrame":false}}"#,
        now,
    )
    .try_recv()
    .unwrap();
    assert_eq!(mv["result"]["dispatched"], 1);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert!(log.lock().unwrap().hovered);
    assert!(pool.windows[0].app.rt().pointer().is_some());
    assert!(pool.windows[0].app.rt().find("crosshair").is_some());

    // 2. Explicit `pointer-leave` clears hover, crosshair, and pointer position.
    let leave = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"type":"pointer-leave","awaitFrame":false}}"#,
        now,
    )
    .try_recv()
    .unwrap();
    assert_eq!(leave["result"]["dispatched"], 1);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert!(!log.lock().unwrap().hovered);
    assert_eq!(pool.windows[0].app.rt().pointer(), None);
    assert!(pool.windows[0].app.rt().find("crosshair").is_none());

    // 3. Re-enter restores hover/crosshair, then uncaptured out-of-bounds move implicitly leaves.
    let reenter = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"events":[{"type":"move","x":40,"y":30}],"awaitFrame":false}}"#,
        now,
    )
    .try_recv()
    .unwrap();
    assert_eq!(reenter["result"]["dispatched"], 1);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert!(log.lock().unwrap().hovered);
    assert!(pool.windows[0].app.rt().find("crosshair").is_some());

    let oob = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":30,"method":"input","params":{"events":[{"type":"move","x":-15,"y":30}],"awaitFrame":false}}"#,
        now,
    )
    .try_recv()
    .unwrap();
    assert_eq!(oob["result"]["dispatched"], 1);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert!(!log.lock().unwrap().hovered);
    assert_eq!(log.lock().unwrap().hover_events, vec![true, false, true, false]);
    assert_eq!(pool.windows[0].app.rt().pointer(), None);
    assert!(pool.windows[0].app.rt().find("crosshair").is_none());

    // 4. Out-of-bounds move while captured (dragging) still delivers drag coordinates.
    let drag_oob = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"events":[{"type":"down","x":50,"y":40},{"type":"move","x":-20,"y":40},{"type":"up","x":-20,"y":40}],"awaitFrame":false}}"#,
        now,
    )
    .try_recv()
    .unwrap();
    assert_eq!(drag_oob["result"]["dispatched"], 4);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert!(
        log.lock().unwrap().drag_points.iter().any(|p| p[0] < 0.0),
        "captured drag must still receive outside coordinates: {:?}",
        log.lock().unwrap().drag_points
    );
}

#[test]
fn headless_inspect_cross_window_app_drag_via_select_window() {
    let _drag_guard = DragTestGuard::acquire();
    let _opened = OpenedGuard::new();

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TabId(u32);

    #[derive(Default)]
    struct SharedLog {
        hovers: Vec<(String, PayloadHoverPhase)>,
        drops: Vec<(String, u32)>,
        ends: Vec<(String, PayloadDragOutcome)>,
    }

    thread_local! {
        static INIT_WIN: RefCell<Option<(&'static str, Arc<Mutex<SharedLog>>)>> = const { RefCell::new(None) };
    }

    struct WinState {
        name: &'static str,
        log: Arc<Mutex<SharedLog>>,
    }

    fn init_win() -> WinState {
        let (name, log) = INIT_WIN.with(|slot| slot.borrow().clone().expect("init_win set"));
        WinState { name, log }
    }

    fn view(s: &WinState, _: &mut Cx<WinState>) -> El {
        let name = s.name;
        col().size(240.0, 160.0).children([
            el().key("src")
                .size(100.0, 50.0)
                .fill(rgb(0.2, 0.4, 0.8))
                .on_drag_payload(|_: &WinState| Some(DragPayload::new(TabId(9))))
                .on_payload_drag_end(move |st: &mut WinState, outcome, _| {
                    st.log.lock().unwrap().ends.push((name.into(), outcome));
                }),
            el().key("dst")
                .size(180.0, 80.0)
                .fill(rgb(0.2, 0.6, 0.3))
                .accepts_payload(|_: &WinState, p| p.is::<TabId>())
                .on_payload_hover(move |st: &mut WinState, ev, _| {
                    st.log.lock().unwrap().hovers.push((name.into(), ev.phase()));
                })
                .on_payload_drop(move |st: &mut WinState, p, _, _| {
                    if let Some(id) = p.downcast_ref::<TabId>() {
                        st.log.lock().unwrap().drops.push((name.into(), id.0));
                    }
                }),
        ])
    }

    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(SharedLog::default()));

    let make_win = |key: &'static str, selected: bool| {
        INIT_WIN.with(|slot| *slot.borrow_mut() = Some((key, Arc::clone(&log))));
        let app = App::new(AppSpec::new(key, (240.0, 160.0), init_win, view));
        let mut w = HostedWindow::from_app(
            key.into(),
            app,
            WindowOptions::default(),
            None,
            !selected,
            &args,
            selected,
            selected,
            1.0,
            true,
            wake.clone(),
        )
        .expect("build hosted window");
        INIT_WIN.with(|slot| *slot.borrow_mut() = None);
        step_cpu_frame(&mut w, 0.0);
        w
    };

    let w_main = make_win("main", true);
    let w_sec = make_win("secondary", false);
    let mut pool = WindowPool::new(vec![w_main, w_sec], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now), FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    // One RPC call starts AppDrag on "main", switches to "secondary", hovers "dst", and releases
    // with a bare `{"type":"up"}` (resolved at the hovered pointer in "secondary").
    let rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":10,"method":"input","params":{"window":"main","awaitFrame":true,"events":[{"type":"down","key":"src"},{"type":"move","x":85,"y":25},{"window":"secondary","type":"move","key":"dst"},{"type":"up"}]}}"#,
        now,
    );
    assert!(rx.try_recv().is_err(), "awaitFrame must wait for secondary window frame");
    assert!(pool.windows[0].inspect.redraw, "source window must redraw");
    assert!(pool.windows[1].inspect.redraw, "target window must redraw");

    step_cpu_frame(&mut pool.windows[1], 1.0 / 60.0);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    bridge.poll_waits(&mut pool, now);

    let reply = rx.try_recv().expect("input reply after secondary frame");
    assert_eq!(reply["result"]["window"], "secondary");
    assert_eq!(reply["result"]["presented"], true);
    // `down` expands into [Move, Down], plus Move(main), Move(secondary), Up(secondary) = 5.
    assert_eq!(reply["result"]["dispatched"], 5);
    assert!(!pool.windows[0].app.rt().is_app_dragging());
    assert!(!pool.windows[1].app.rt().is_app_dragging());

    {
        let guard = log.lock().unwrap();
        assert_eq!(guard.drops, vec![("secondary".to_owned(), 9)]);
        assert_eq!(guard.ends, vec![("main".to_owned(), PayloadDragOutcome::Dropped)]);
    }

    // Also verify live hover feedback across windows when hovering before releasing.
    let hover_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":11,"method":"input","params":{"window":"main","awaitFrame":false,"events":[{"type":"down","key":"src"},{"type":"move","x":85,"y":25},{"window":"secondary","type":"move","key":"dst"}]}}"#,
        now,
    );
    let hover_reply = hover_rx.try_recv().expect("hover reply");
    assert_eq!(hover_reply["result"]["window"], "secondary");
    step_cpu_frame(&mut pool.windows[1], 1.0 / 60.0);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert_eq!(pool.windows[1].app.rt().app_drag_hovered().as_deref(), Some("dst"));
    assert_eq!(pool.windows[0].app.rt().app_drag_hovered(), None);
    assert!(
        log.lock()
            .unwrap()
            .hovers
            .iter()
            .any(|(w, p)| w == "secondary" && *p == PayloadHoverPhase::Enter),
        "secondary drop target must receive hover enter"
    );

    let drop_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":12,"method":"input","params":{"window":"secondary","awaitFrame":false,"events":[{"type":"up"}]}}"#,
        now,
    );
    assert_eq!(drop_rx.try_recv().unwrap()["result"]["dispatched"], 1);
    step_cpu_frame(&mut pool.windows[1], 1.0 / 60.0);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert!(!pool.windows[0].app.rt().is_app_dragging());
    assert_eq!(log.lock().unwrap().drops, vec![("secondary".to_owned(), 9), ("secondary".to_owned(), 9)]);
}

#[test]
fn headless_inspect_cross_window_drag_out_via_select_window_and_error_cleanup() {
    let _opened = OpenedGuard::new();

    #[derive(Default)]
    struct DragOutLog {
        dropped: Vec<String>,
        hovers: Vec<bool>,
        ends: Vec<DragOutcome>,
    }

    thread_local! {
        static DRAG_LOG: RefCell<Option<Arc<Mutex<DragOutLog>>>> = const { RefCell::new(None) };
    }

    struct DragWin {
        log: Arc<Mutex<DragOutLog>>,
    }

    fn init_drag_win() -> DragWin {
        DragWin {
            log: DRAG_LOG.with(|slot| slot.borrow().clone().expect("drag log initialized")),
        }
    }

    fn view(_: &DragWin, _: &mut Cx<DragWin>) -> El {
        col().size(240.0, 160.0).children([
            el().key("tab")
                .size(100.0, 40.0)
                .fill(rgb(0.3, 0.3, 0.6))
                .drag_out(|_: &DragWin| Some(DragItem::new().text("tab-alpha").allow_move()))
                .on_drag_end(|st: &mut DragWin, outcome, _| {
                    st.log.lock().unwrap().ends.push(outcome);
                }),
            el().key("drop-zone")
                .size(180.0, 80.0)
                .fill(rgb(0.2, 0.5, 0.3))
                .on_drop_hover(|st: &mut DragWin, over, _| {
                    st.log.lock().unwrap().hovers.push(over);
                })
                .on_drop_text(|st: &mut DragWin, text, _| {
                    st.log.lock().unwrap().dropped.push(text.to_owned());
                }),
        ])
    }

    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(DragOutLog::default()));

    let make_win = |key: &'static str, selected: bool| {
        DRAG_LOG.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&log)));
        let app = App::new(AppSpec::new(key, (240.0, 160.0), init_drag_win, view));
        let mut w = HostedWindow::from_app(
            key.into(),
            app,
            WindowOptions::default(),
            None,
            !selected,
            &args,
            selected,
            selected,
            1.0,
            true,
            wake.clone(),
        )
        .expect("build hosted window");
        DRAG_LOG.with(|slot| *slot.borrow_mut() = None);
        step_cpu_frame(&mut w, 0.0);
        w
    };

    let mut pool = WindowPool::new(
        vec![make_win("main", true), make_win("secondary", false)],
        &args,
        &desktop,
        1.0,
        true,
        wake,
    )
    .unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now), FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    // 1. Cross-window drag_out tear-off from "main" onto "secondary"'s drop-zone in one RPC call.
    let ok = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"window":"main","awaitFrame":false,"events":[{"type":"down","key":"tab"},{"type":"move","x":90,"y":20},{"window":"secondary","type":"move","key":"drop-zone"},{"type":"up"}]}}"#,
        now,
    )
    .try_recv()
    .unwrap();
    assert_eq!(ok["result"]["window"], "secondary");
    assert!(pool.windows[0].inspect.redraw && pool.windows[1].inspect.redraw);

    step_cpu_frame(&mut pool.windows[1], 1.0 / 60.0);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    {
        let guard = log.lock().unwrap();
        assert_eq!(guard.dropped, vec!["tab-alpha".to_owned()]);
        assert_eq!(guard.ends, vec![DragOutcome::Copied]);
        assert!(guard.hovers.contains(&true));
    }

    // 2. Switching to a nonexistent window mid-drag_out returns ERR_INPUT and cancels drag cleanly.
    let err = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"window":"main","awaitFrame":false,"events":[{"type":"down","key":"tab"},{"type":"move","x":90,"y":20},{"window":"missing","type":"up"}]}}"#,
        now,
    )
    .try_recv()
    .unwrap();
    assert_eq!(err["error"]["code"], ERR_INPUT);
    step_cpu_frame(&mut pool.windows[0], 1.0 / 60.0);
    assert_eq!(log.lock().unwrap().ends, vec![DragOutcome::Copied, DragOutcome::Cancelled]);
}