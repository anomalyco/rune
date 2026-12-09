//! Unit and end-to-end tests for headless `--inspect-socket` (`rune-inspect` v2 over offscreen
//! GPU headless hosts).

use std::sync::mpsc;
use std::time::Duration;

use serde_json::Value;

use super::super::HeadlessWake;
use super::super::windows::{HostedWindow, OpenedGuard, WindowPool};
use super::dispatch::HeadlessInspectBridge;
use crate::frame::clock::FrameClock;
use crate::tooling::inspect_socket::protocol::{
    ERR_ACTION_REJECTED, ERR_CLOCK, ERR_INPUT, ERR_SHUTDOWN, ERR_STALE_REVISION, ERR_TIMEOUT,
    ERR_WINDOW, ParseOutcome, parse_line,
};
use crate::tooling::inspect_socket::transport::{IncomingRequest, ReplyHandle};
use crate::tooling::{Args, try_desktop};
use crate::{App, AppSpec, Color, Cx, El, WindowOptions, col, el, text};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

#[derive(Default)]
struct CounterState {
    clicks: usize,
    tag: &'static str,
}

fn counter_view(s: &CounterState, _: &mut Cx<CounterState>) -> El {
    let mut root = col()
        .key(s.tag)
        .w_full()
        .h_full()
        .fill(rgb(0.1, 0.1, 0.2))
        .child(
            el().key("btn")
                .size(100.0, 40.0)
                .fill(rgb(0.2, 0.5, 0.9))
                .label(format!("clicks={}", s.clicks))
                .on_press(|st: &mut CounterState| {
                    st.clicks += 1;
                })
                .child(text(format!("Count {}", s.clicks))),
        );
    if s.clicks > 0 {
        root = root.child(
            el().key("done")
                .size(80.0, 24.0)
                .fill(rgb(0.2, 0.8, 0.3))
                .child(text("Done")),
        );
    }
    root
}

fn main_counter_state() -> CounterState {
    CounterState {
        clicks: 0,
        tag: "main-root",
    }
}

fn inspector_counter_state() -> CounterState {
    CounterState {
        clicks: 0,
        tag: "inspector-root",
    }
}

fn make_counter_window(
    key: &'static str,
    init: fn() -> CounterState,
    args: &Args,
    wake: HeadlessWake,
) -> HostedWindow {
    let spec = AppSpec::new(key, (200.0, 120.0), init, counter_view);
    HostedWindow::from_app(
        key.into(),
        App::new(spec),
        WindowOptions::default(),
        None,
        false,
        args,
        key == "main",
        key == "main",
        1.0,
        true,
        wake,
    )
    .expect("build hosted window")
}

fn send_rpc(
    bridge: &mut HeadlessInspectBridge,
    pool: &mut WindowPool,
    clocks: &mut [FrameClock],
    raw: &str,
    now: crate::time::Instant,
    writer: Option<crate::tooling::inspect_socket::transport::SnapWriter>,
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
        writer,
    );
    rx
}

fn step_cpu_frame(win: &mut HostedWindow, dt: f64) {
    win.inspect.redraw = false;
    win.inspect.woken = false;
    let animating = win.app.frame(dt);
    win.idle = !animating && win.frame_anim.is_none();
    win.inspect.record_present();
}

type WakeMsg = (&'static str, mpsc::Sender<&'static str>);

struct WakePollState {
    label: &'static str,
    polls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    rx: mpsc::Receiver<WakeMsg>,
}

fn default_wake_poll_state() -> WakePollState {
    let (_tx, rx) = mpsc::channel();
    WakePollState {
        label: "initial",
        polls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        rx,
    }
}

fn wake_poll_view(s: &WakePollState, _: &mut Cx<WakePollState>) -> El {
    el().key("wake-root")
        .size(160.0, 100.0)
        .child(el().key(s.label).size(80.0, 24.0).child(text(s.label)))
}

fn wake_poll_step(s: &mut WakePollState, _clock: f64, _tx: &mut crate::Tx) -> bool {
    s.polls.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let mut changed = false;
    while let Ok((next, reply)) = s.rx.try_recv() {
        s.label = next;
        changed = true;
        reply.send(next).ok();
    }
    changed
}

fn make_wake_poll_app(
    windowless: bool,
) -> (
    App<WakePollState>,
    crate::AppHandle<WakePollState>,
    mpsc::Sender<WakeMsg>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    let (tx, rx) = mpsc::channel();
    let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let polls_app = std::sync::Arc::clone(&polls);
    let mut spec = AppSpec::new("main", (160.0, 100.0), default_wake_poll_state, wake_poll_view);
    spec.poll = Some(wake_poll_step);
    let app = App::new(spec).init(move || WakePollState {
        label: "initial",
        polls: polls_app,
        rx,
    });
    let app = if windowless { app.windowless() } else { app };
    let handle = app.handle();
    (app, handle, tx, polls)
}

#[test]
fn headless_dispatch_hello_windows_tree_and_tree_diff() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let mut w1 = make_counter_window("main", main_counter_state, &args, wake.clone());
    let mut w2 = make_counter_window("inspector", inspector_counter_state, &args, wake.clone());
    step_cpu_frame(&mut w1, 0.0);
    step_cpu_frame(&mut w2, 0.0);

    let mut pool = WindowPool::new(vec![w1, w2], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now), FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    let hello = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":1,"method":"hello"}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(hello["result"]["protocol"], "rune-inspect");
    assert_eq!(hello["result"]["version"], 2);
    assert_eq!(hello["result"]["defaultWindow"], "main");
    assert_eq!(hello["result"]["windows"].as_array().unwrap().len(), 2);

    let wins = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":2,"method":"windows"}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(wins["result"]["windows"][0]["key"], "main");
    assert_eq!(wins["result"]["windows"][1]["key"], "inspector");
    assert_eq!(wins["result"]["windows"][0]["shown"], true);

    let tree_main = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":3,"method":"tree"}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(tree_main["result"]["window"], "main");
    assert_eq!(tree_main["result"]["frame"], 1);
    assert!(tree_main["result"]["tree"].to_string().contains("main-root"));

    let tree_insp = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":4,"method":"tree","params":{"window":"inspector"}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(tree_insp["result"]["window"], "inspector");
    assert!(
        tree_insp["result"]["tree"]
            .to_string()
            .contains("inspector-root")
    );

    let missing = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":5,"method":"tree","params":{"window":"nope"}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(missing["error"]["code"], ERR_WINDOW);

    let diff_full = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":6,"method":"tree.diff","params":{"allowKeys":["btn"]}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(diff_full["result"]["full"], true);
    let rev0 = diff_full["result"]["revision"].as_u64().unwrap();

    // Mutate state via semantic action and verify incremental tree.diff against rev0.
    let act = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"action","params":{{"revision":{rev0},"key":"btn","action":"click","awaitFrame":false}}}}"#
        ),
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(act["result"]["dispatched"], true);
    step_cpu_frame(&mut pool.windows[0], 0.0);

    let diff_inc = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tree.diff","params":{{"sinceRevision":{rev0},"allowKeys":["btn"]}}}}"#
        ),
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(diff_inc["result"]["full"], false);
    assert_eq!(diff_inc["result"]["baseRevision"], rev0);
    assert!(diff_inc["result"]["revision"].as_u64().unwrap() > rev0);
}

#[test]
fn headless_dispatch_action_revision_fence_and_rejection() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let mut win = make_counter_window("main", main_counter_state, &args, wake.clone());
    step_cpu_frame(&mut win, 0.0);
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    let rev = pool.windows[0].app.rt().commit_generation();

    // Stale revision fails with ERR_STALE_REVISION.
    let stale = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"action","params":{{"revision":{},"key":"btn","action":"click"}}}}"#,
            rev + 99
        ),
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(stale["error"]["code"], ERR_STALE_REVISION);

    // Unknown element key fails with ERR_ACTION_REJECTED.
    let missing = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"action","params":{{"revision":{rev},"key":"no-such-btn","action":"click"}}}}"#
        ),
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(missing["error"]["code"], ERR_ACTION_REJECTED);

    // Matching revision with awaitFrame: true completes on next presented frame.
    let rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"action","params":{{"revision":{rev},"key":"btn","action":"click","awaitFrame":true}}}}"#
        ),
        now,
        None,
    );
    assert!(
        rx.try_recv().is_err(),
        "must wait for next frame before replying"
    );
    assert!(pool.windows[0].inspect.redraw);
    step_cpu_frame(&mut pool.windows[0], 0.0);
    bridge.poll_waits(&mut pool, now);
    let ok = rx.try_recv().unwrap();
    assert_eq!(ok["result"]["presented"], true);
    assert_eq!(ok["result"]["action"], "click");
    assert!(ok["result"]["newRevision"].as_u64().unwrap() > rev);
}

#[test]
fn headless_dispatch_clock_virtual_and_wall_modes() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let mut win = make_counter_window("main", main_counter_state, &args, wake.clone());
    step_cpu_frame(&mut win, 0.0);
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    let q = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":1,"method":"clock"}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(q["result"]["mode"], "wall");

    // Advancing in wall mode fails with ERR_CLOCK.
    let err = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":2,"method":"clock","params":{"advance":0.1}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(err["error"]["code"], ERR_CLOCK);

    // Switch to virtual mode and advance 0.25s awaiting frame.
    let rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":3,"method":"clock","params":{"mode":"virtual","advance":0.25,"awaitFrame":true}}"#,
        now,
        None,
    );
    assert!(pool.windows[0].inspect.host.virtual_clock_enabled());
    let vdt = pool.windows[0].inspect.host.take_virtual_dt().unwrap();
    assert!((vdt - 0.25).abs() < 1e-9);
    step_cpu_frame(&mut pool.windows[0], vdt);
    bridge.poll_waits(&mut pool, now);
    let ok = rx.try_recv().unwrap();
    assert_eq!(ok["result"]["mode"], "virtual");
    assert_eq!(ok["result"]["presented"], true);
    assert!((ok["result"]["t"].as_f64().unwrap() - 0.25).abs() < 1e-6);

    // Switch back to wall mode.
    let back = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":4,"method":"clock","params":{"mode":"wall"}}"#,
        now + Duration::from_secs(2),
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(back["result"]["mode"], "wall");
    assert!(!pool.windows[0].inspect.host.virtual_clock_enabled());
}

#[test]
fn headless_dispatch_input_wait_quit_and_shutdown() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let mut win = make_counter_window("main", main_counter_state, &args, wake.clone());
    step_cpu_frame(&mut win, 0.0);
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    // Unknown target window in SelectWindow inside input fails with ERR_INPUT.
    let bad = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"window":"main","events":[{"t":0,"window":"other"}]}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(bad["error"]["code"], ERR_INPUT);

    // Wait with timeout=0 fails immediately when condition is unmet.
    let miss = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":2,"method":"wait","params":{"key":"done","timeout":0}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(miss["error"]["code"], ERR_TIMEOUT);

    // Pending wait resolves once pointer tap mounts "done".
    let wait_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":3,"method":"wait","params":{"key":"done","timeout":5}}"#,
        now,
        None,
    );
    let tap_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"type":"tap","key":"btn","awaitFrame":true}}"#,
        now,
        None,
    );
    step_cpu_frame(&mut pool.windows[0], 0.0);
    bridge.poll_waits(&mut pool, now);
    assert_eq!(tap_rx.try_recv().unwrap()["result"]["presented"], true);
    assert_eq!(wait_rx.try_recv().unwrap()["result"]["matched"], true);

    // Pending wait expires when deadline passes.
    let timeout_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":5,"method":"wait","params":{"key":"never-appears","timeout":0.1}}"#,
        now,
        None,
    );
    bridge.poll_waits(&mut pool, now + Duration::from_secs(1));
    assert_eq!(timeout_rx.try_recv().unwrap()["error"]["code"], ERR_TIMEOUT);

    // Pending wait cancels cleanly with ERR_SHUTDOWN when bridge shuts down.
    let cancel_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":6,"method":"wait","params":{"key":"never-appears","timeout":10}}"#,
        now,
        None,
    );
    bridge.shutdown();
    assert_eq!(cancel_rx.try_recv().unwrap()["error"]["code"], ERR_SHUTDOWN);

    // QuitRequest exits the headless pool and replies cleanly.
    let quit_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":7,"method":"input","params":{"quit_request":true}}"#,
        now,
        None,
    );
    assert!(pool.exited());
    assert_eq!(quit_rx.try_recv().unwrap()["result"]["dispatched"], 1);
}

#[test]
fn headless_dispatch_close_request_finishes_window_cleanly() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let mut win = make_counter_window("main", main_counter_state, &args, wake.clone());
    step_cpu_frame(&mut win, 0.0);
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    let close_rx = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"close_request":true}}"#,
        now,
        None,
    );
    assert!(pool.windows[0].finished());
    let resp = close_rx.try_recv().unwrap();
    assert_eq!(resp["result"]["dispatched"], 1);
    assert_eq!(resp["result"]["presented"], false);
}

#[test]
fn headless_drain_requests_propagates_wake_and_urgent_for_visible_and_hidden() {
    use std::sync::atomic::Ordering;

    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();

    let (app_vis, handle_vis, tx_vis, polls_vis) = make_wake_poll_app(false);
    let mut w_vis = HostedWindow::from_app(
        "main".into(),
        app_vis,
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
    .expect("build visible wake window");
    step_cpu_frame(&mut w_vis, 0.0);

    let (app_hid, handle_hid, tx_hid, polls_hid) = make_wake_poll_app(true);
    let w_hid = HostedWindow::from_app(
        "hidden".into(),
        app_hid,
        WindowOptions::default(),
        None,
        true,
        &args,
        false,
        false,
        1.0,
        true,
        wake.clone(),
    )
    .expect("build hidden wake window");

    let mut pool = WindowPool::new(vec![w_vis, w_hid], &args, &desktop, 1.0, true, wake).unwrap();
    let now = crate::time::now();
    let mut clocks = vec![FrameClock::new(now), FrameClock::new(now)];
    assert!(pool.windows[0].visible());
    assert!(!pool.windows[1].visible());
    assert!(pool.windows[0].is_inspect_idle());
    assert!(!super::window_needs_immediate_work(&pool.windows[0]));
    assert!(!super::window_needs_immediate_work(&pool.windows[1]));

    // Visible AppHandle::wake sets woken across repeated drains until rendered, then settles.
    let (rtx, rrx) = mpsc::channel();
    tx_vis.send(("vis-wake", rtx)).unwrap();
    handle_vis.wake();
    pool.drain_all(&args, &desktop, 0.01, None).unwrap();
    assert!(pool.windows[0].inspect.woken);
    assert!(!pool.windows[0].is_inspect_idle());
    assert!(super::window_needs_immediate_render(&pool.windows[0]));
    assert!(super::window_should_render_now(&pool.windows[0], &clocks[0], None, now));
    pool.drain_all(&args, &desktop, 0.01, None).unwrap();
    assert!(pool.windows[0].inspect.woken, "second drain must preserve pending wake");
    step_cpu_frame(&mut pool.windows[0], 0.0);
    assert_eq!(rrx.try_recv().unwrap(), "vis-wake");
    assert_eq!(polls_vis.load(Ordering::Acquire), 2);
    assert!(pool.windows[0].is_inspect_idle());
    assert!(!super::window_needs_immediate_work(&pool.windows[0]));
    pool.drain_all(&args, &desktop, 0.01, None).unwrap();
    assert!(!pool.windows[0].inspect.woken, "drained wake must not re-arm");

    // Visible AppHandle::wake_urgent also triggers immediate render.
    let (utx, urx) = mpsc::channel();
    tx_vis.send(("vis-urgent", utx)).unwrap();
    handle_vis.wake_urgent();
    pool.drain_all(&args, &desktop, 0.02, None).unwrap();
    assert!(pool.windows[0].inspect.woken);
    assert!(super::window_needs_immediate_render(&pool.windows[0]));
    step_cpu_frame(&mut pool.windows[0], 0.0);
    assert_eq!(urx.try_recv().unwrap(), "vis-urgent");
    assert!(!super::window_needs_immediate_work(&pool.windows[0]));

    // Hidden AppHandle::wake schedules immediate hidden poll without rendering, then settles.
    let (htx, hrx) = mpsc::channel();
    tx_hid.send(("hid-wake", htx)).unwrap();
    handle_hid.wake();
    pool.drain_all(&args, &desktop, 0.03, None).unwrap();
    assert!(pool.windows[1].inspect.woken);
    assert!(!super::window_needs_immediate_render(&pool.windows[1]));
    assert!(super::window_needs_immediate_work(&pool.windows[1]));
    assert!(std::mem::take(&mut pool.windows[1].inspect.woken));
    super::poll_hidden_window(&mut pool.windows[1], &mut clocks[1], now + Duration::from_millis(50));
    assert_eq!(hrx.try_recv().unwrap(), "hid-wake");
    assert_eq!(polls_hid.load(Ordering::Acquire), 1);
    assert!(!super::window_needs_immediate_work(&pool.windows[1]));
    assert!(pool.windows[1].app.rt().stale());
}

#[cfg(any(unix, windows))]
mod e2e_gpu {
    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use serde_json::json;

    use super::super::super::try_headless;
    use super::*;
    use crate::compose::{Compositor, Frame};
    use crate::tooling::headless_run;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_socket_path(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        #[cfg(unix)]
        {
            PathBuf::from(format!(
                "/tmp/rune-hl-insp-{tag}-{}-{n}.sock",
                std::process::id()
            ))
        }
        #[cfg(windows)]
        {
            PathBuf::from(format!(
                r"\\.\pipe\rune-hl-insp-{tag}-{}-{n}",
                std::process::id()
            ))
        }
    }

    fn temp_file(tag: &str, ext: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "rune-hl-insp-{tag}-{}-{n}.{ext}",
            std::process::id()
        ))
    }

    struct CleanFile(PathBuf);
    impl Drop for CleanFile {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    struct SocketClient {
        #[cfg(unix)]
        writer: std::os::unix::net::UnixStream,
        #[cfg(unix)]
        reader: BufReader<std::os::unix::net::UnixStream>,
        #[cfg(windows)]
        writer: std::fs::File,
        #[cfg(windows)]
        reader: BufReader<std::fs::File>,
    }

    impl SocketClient {
        fn connect(path: &std::path::Path, timeout: Duration) -> Self {
            let deadline = crate::time::now() + timeout;
            loop {
                #[cfg(unix)]
                let attempt = std::os::unix::net::UnixStream::connect(path).map(|stream| {
                    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
                    stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
                    let reader = BufReader::new(stream.try_clone().unwrap());
                    Self {
                        writer: stream,
                        reader,
                    }
                });
                #[cfg(windows)]
                let attempt = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .map(|file| {
                        let reader = BufReader::new(file.try_clone().unwrap());
                        Self {
                            writer: file,
                            reader,
                        }
                    });
                match attempt {
                    Ok(client) => return client,
                    Err(_) if crate::time::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("failed to connect to {}: {err}", path.display()),
                }
            }
        }

        fn call(&mut self, req: &Value) -> Value {
            let mut bytes = serde_json::to_vec(req).unwrap();
            bytes.push(b'\n');
            self.writer.write_all(&bytes).unwrap();
            self.writer.flush().unwrap();
            let mut line = String::new();
            self.reader.read_line(&mut line).unwrap();
            serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("invalid JSON reply {line:?}: {e}"))
        }
    }

    #[test]
    fn headless_gpu_realtime_inspect_socket_full_v2_roundtrip() {
        if !crate::render::Gpu::test_adapter_available() {
            return;
        }
        let _turn = headless_run::test_turn();
        let sock = temp_socket_path("full");
        let png_full = temp_file("full", "png");
        let png_crop = temp_file("crop", "png");
        let runecap = temp_file("cap", "runecap");
        let _c1 = CleanFile(png_full.clone());
        let _c2 = CleanFile(png_crop.clone());
        let _c3 = CleanFile(runecap.clone());

        let ready_ran = Arc::new(AtomicBool::new(false));
        let ready_hook = Arc::clone(&ready_ran);

        let sock_arg = sock.to_string_lossy().into_owned();
        let host_thread = std::thread::spawn(move || {
            let spec = AppSpec::new(
                "main",
                (200.0, 120.0),
                || CounterState {
                    clicks: 0,
                    tag: "main-root",
                },
                counter_view,
            );
            let app = App::new(spec).on_ready(move |_| {
                ready_hook.store(true, Ordering::Release);
            });
            let args = Args::parse_from(vec![
                "--realtime".into(),
                "--inspect-socket".into(),
                sock_arg,
                "--size".into(),
                "200x120".into(),
                "--scale".into(),
                "1".into(),
                "--theme".into(),
                "dark".into(),
                "--max-duration".into(),
                "15".into(),
            ]);
            try_headless(app, args)
        });

        let mut client = SocketClient::connect(&sock, Duration::from_secs(10));

        // 1. hello + on_ready verified.
        let hello = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"hello"}));
        assert_eq!(hello["result"]["protocol"], "rune-inspect");
        assert_eq!(hello["result"]["version"], 2);
        assert!(hello["result"]["frame"].as_u64().unwrap() >= 1);
        assert!(
            ready_ran.load(Ordering::Acquire),
            "on_ready must run in headless --inspect-socket"
        );

        // 2. tree + tree.diff.
        let tree = client.call(&json!({"jsonrpc":"2.0","id":2,"method":"tree"}));
        assert_eq!(tree["result"]["window"], "main");
        assert!(tree["result"]["tree"].to_string().contains("btn"));

        let diff0 = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"tree.diff"}));
        assert_eq!(diff0["result"]["full"], true);
        let rev0 = diff0["result"]["revision"].as_u64().unwrap();

        // 3. action + incremental tree.diff + wait.
        let act = client.call(&json!({
            "jsonrpc":"2.0","id":4,"method":"action",
            "params":{"revision":rev0,"key":"btn","action":"click","awaitFrame":true}
        }));
        assert_eq!(act["result"]["presented"], true);
        let diff1 = client.call(&json!({
            "jsonrpc":"2.0","id":5,"method":"tree.diff",
            "params":{"sinceRevision":rev0}
        }));
        assert_eq!(diff1["result"]["full"], false);
        let waited = client.call(&json!({
            "jsonrpc":"2.0","id":6,"method":"wait",
            "params":{"key":"done","timeout":5}
        }));
        assert_eq!(waited["result"]["matched"], true);

        // 4. virtual clock stepping.
        let clk_on = client.call(&json!({
            "jsonrpc":"2.0","id":7,"method":"clock",
            "params":{"mode":"virtual"}
        }));
        assert_eq!(clk_on["result"]["mode"], "virtual");
        let t0 = clk_on["result"]["t"].as_f64().unwrap();
        let clk_step = client.call(&json!({
            "jsonrpc":"2.0","id":8,"method":"clock",
            "params":{"advance":0.25,"awaitFrame":true}
        }));
        assert_eq!(clk_step["result"]["presented"], true);
        assert!(clk_step["result"]["t"].as_f64().unwrap() >= t0 + 0.249);

        // 5. snap (full and cropped rect).
        let snap = client.call(&json!({
            "jsonrpc":"2.0","id":9,"method":"snap",
            "params":{"path":png_full.to_string_lossy()}
        }));
        assert_eq!(snap["result"]["width"], 200);
        assert_eq!(snap["result"]["height"], 120);
        let bytes = std::fs::read(&png_full).expect("png written");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");

        let snap_crop = client.call(&json!({
            "jsonrpc":"2.0","id":10,"method":"snap",
            "params":{"path":png_crop.to_string_lossy(),"rect":[0,0,50,40]}
        }));
        assert_eq!(snap_crop["result"]["width"], 50);
        assert_eq!(snap_crop["result"]["height"], 40);

        // 6. capture.save.
        let cap = client.call(&json!({
            "jsonrpc":"2.0","id":11,"method":"capture.save",
            "params":{"path":runecap.to_string_lossy()}
        }));
        assert!(cap["result"]["bytes"].as_u64().unwrap() > 0);
        assert!(runecap.exists());

        // 7. QuitRequest shuts down cleanly and cleans up socket.
        let quit = client.call(&json!({
            "jsonrpc":"2.0","id":12,"method":"input",
            "params":{"quit_request":true}
        }));
        assert_eq!(quit["result"]["dispatched"], 1);
        drop(client);

        host_thread
            .join()
            .unwrap()
            .map_err(|e| e.message())
            .expect("headless inspect host exited cleanly");
        #[cfg(unix)]
        assert!(!sock.exists(), "Unix socket must be unlinked on exit");
    }

    #[test]
    fn headless_gpu_inspect_socket_captures_custom_compositor_output() {
        if !crate::render::Gpu::test_adapter_available() {
            return;
        }
        let _turn = headless_run::test_turn();
        let sock = temp_socket_path("comp");
        let png_path = temp_file("comp", "png");
        let _clean = CleanFile(png_path.clone());

        struct SolidGreenCompositor;
        impl Compositor<()> for SolidGreenCompositor {
            fn render(&mut self, f: &mut Frame<'_, ()>) {
                let _pass = f.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("solid-green-inspect-test"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: f.target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.0,
                                g: 1.0,
                                b: 0.0,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
        }

        let sock_arg = sock.to_string_lossy().into_owned();
        let host_thread = std::thread::spawn(move || {
            let spec = AppSpec::new("main", (64.0, 64.0), || (), |_, _| el().w_full().h_full());
            let app = App::new(spec).compositor(SolidGreenCompositor);
            let args = Args::parse_from(vec![
                "--realtime".into(),
                "--inspect-socket".into(),
                sock_arg,
                "--size".into(),
                "64x64".into(),
                "--scale".into(),
                "1".into(),
                "--max-duration".into(),
                "15".into(),
            ]);
            try_headless(app, args)
        });

        let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
        let snap = client.call(&json!({
            "jsonrpc":"2.0","id":1,"method":"snap",
            "params":{"path":png_path.to_string_lossy()}
        }));
        assert_eq!(snap["result"]["width"], 64);
        assert_eq!(snap["result"]["height"], 64);

        let img = ::image::open(&png_path).expect("decode snap png").to_rgba8();
        let px = img.get_pixel(32, 32).0;
        assert!(
            px[0] <= 2 && px[1] >= 250 && px[2] <= 2 && px[3] == 255,
            "expected compositor green pixel, got {px:?}"
        );

        let quit = client.call(&json!({
            "jsonrpc":"2.0","id":2,"method":"input",
            "params":{"quit_request":true}
        }));
        assert_eq!(quit["result"]["dispatched"], 1);
        drop(client);
        host_thread
            .join()
            .unwrap()
            .map_err(|e| e.message())
            .expect("clean compositor exit");
    }

    #[test]
    fn headless_gpu_inspect_socket_multi_window_and_duration_exit() {
        if !crate::render::Gpu::test_adapter_available() {
            return;
        }
        let _turn = headless_run::test_turn();
        let sock = temp_socket_path("multi");
        let png_sec = temp_file("multi-sec", "png");
        let _clean = CleanFile(png_sec.clone());

        let sock_arg = sock.to_string_lossy().into_owned();
        let host_thread = std::thread::spawn(move || {
            let main_spec = AppSpec::new(
                "main",
                (160.0, 100.0),
                || CounterState {
                    clicks: 0,
                    tag: "main-root",
                },
                counter_view,
            );
            let sec_spec = AppSpec::new(
                "inspector",
                (120.0, 80.0),
                || CounterState {
                    clicks: 0,
                    tag: "inspector-root",
                },
                counter_view,
            );
            let mut app = App::new(main_spec);
            let _inspector = app.window(crate::WindowSpec::new("inspector", sec_spec));
            let args = Args::parse_from(vec![
                "--realtime".into(),
                "--inspect-socket".into(),
                sock_arg,
                "--scale".into(),
                "1".into(),
                "--duration".into(),
                "15".into(),
            ]);
            try_headless(app, args)
        });

        let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
        let wins = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"windows"}));
        let list = wins["result"]["windows"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|w| w["key"] == "main"));
        assert!(list.iter().any(|w| w["key"] == "inspector"));

        let tree_sec = client.call(&json!({
            "jsonrpc":"2.0","id":2,"method":"tree",
            "params":{"window":"inspector"}
        }));
        assert_eq!(tree_sec["result"]["window"], "inspector");
        assert!(
            tree_sec["result"]["tree"]
                .to_string()
                .contains("inspector-root")
        );

        let snap_sec = client.call(&json!({
            "jsonrpc":"2.0","id":3,"method":"snap",
            "params":{"window":"inspector","path":png_sec.to_string_lossy()}
        }));
        assert_eq!(snap_sec["result"]["window"], "inspector");
        assert_eq!(snap_sec["result"]["width"], 120);
        assert_eq!(snap_sec["result"]["height"], 80);
        assert!(png_sec.exists());

        let quit = client.call(&json!({
            "jsonrpc":"2.0","id":4,"method":"input",
            "params":{"quit_request":true}
        }));
        assert_eq!(quit["result"]["dispatched"], 1);
        drop(client);
        host_thread
            .join()
            .unwrap()
            .map_err(|e| e.message())
            .expect("clean multi-window exit");
    }

    #[test]
    fn headless_gpu_inspect_socket_exits_on_duration_and_cleans_up_socket() {
        if !crate::render::Gpu::test_adapter_available() {
            return;
        }
        let _turn = headless_run::test_turn();
        let sock = temp_socket_path("dur");
        let spec = AppSpec::new(
            "main",
            (80.0, 80.0),
            || (),
            |_, _| el().key("root").w_full().h_full(),
        );
        let args = Args::parse_from(vec![
            "--inspect-socket".into(),
            sock.to_string_lossy().into_owned(),
            "--duration".into(),
            "0.15".into(),
            "--scale".into(),
            "1".into(),
        ]);
        try_headless(App::new(spec), args)
            .map_err(|e| e.message())
            .expect("duration-bounded headless inspect exits cleanly");
        #[cfg(unix)]
        assert!(
            !sock.exists(),
            "Unix socket must be unlinked after duration exit"
        );
    }

    #[test]
    fn headless_gpu_inspect_socket_app_handle_wake_polls_visible_and_hidden() {
        if !crate::render::Gpu::test_adapter_available() {
            return;
        }
        let _turn = headless_run::test_turn();

        // 1. Visible window: background AppHandle::wake / wake_urgent runs poll and updates tree
        // with no incoming input/action/snap RPC, and rests without busy-spinning once drained.
        {
            let sock = temp_socket_path("wake-vis");
            let sock_arg = sock.to_string_lossy().into_owned();
            let (ready_tx, ready_rx) = mpsc::channel();
            let host_thread = std::thread::spawn(move || {
                let (app, handle, tx, polls) = make_wake_poll_app(false);
                ready_tx.send((handle, tx, polls)).unwrap();
                let args = Args::parse_from(vec![
                    "--realtime".into(),
                    "--inspect-socket".into(),
                    sock_arg,
                    "--size".into(),
                    "160x100".into(),
                    "--scale".into(),
                    "1".into(),
                    "--max-duration".into(),
                    "15".into(),
                ]);
                try_headless(app, args)
            });

            let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
            let (handle, tx, polls) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

            let tree0 = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"tree"}));
            let frame0 = tree0["result"]["frame"].as_u64().unwrap();
            assert!(tree0["result"]["tree"].to_string().contains("initial"));

            let (rtx, rrx) = mpsc::channel();
            let h_bg = handle.clone();
            let tx_bg = tx.clone();
            let bg = std::thread::spawn(move || {
                tx_bg.send(("bg-woken", rtx)).unwrap();
                h_bg.wake();
            });
            bg.join().unwrap();
            assert_eq!(
                rrx.recv_timeout(Duration::from_secs(3))
                    .expect("AppHandle::wake must run AppSpec::poll without socket input"),
                "bg-woken"
            );

            let tree1 = client.call(&json!({"jsonrpc":"2.0","id":2,"method":"tree"}));
            assert!(tree1["result"]["frame"].as_u64().unwrap() > frame0);
            assert!(tree1["result"]["tree"].to_string().contains("bg-woken"));

            let polls_settled = polls.load(Ordering::Acquire);
            std::thread::sleep(Duration::from_millis(80));
            assert_eq!(
                polls.load(Ordering::Acquire),
                polls_settled,
                "host must rest without busy-spinning once wake is drained"
            );

            let (utx, urx) = mpsc::channel();
            tx.send(("bg-urgent", utx)).unwrap();
            handle.wake_urgent();
            assert_eq!(urx.recv_timeout(Duration::from_secs(3)).unwrap(), "bg-urgent");
            let tree2 = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"tree"}));
            assert!(tree2["result"]["tree"].to_string().contains("bg-urgent"));

            let quit = client.call(&json!({
                "jsonrpc":"2.0","id":4,"method":"input","params":{"quit_request":true}
            }));
            assert_eq!(quit["result"]["dispatched"], 1);
            drop(client);
            host_thread
                .join()
                .unwrap()
                .map_err(|e| e.message())
                .expect("visible wake host exited cleanly");
        }

        // 2. Hidden (windowless) window: AppHandle::wake runs AppSpec::poll while hidden with no
        // socket traffic, does not spin, and showing later renders the state updated while hidden.
        {
            let sock = temp_socket_path("wake-hid");
            let sock_arg = sock.to_string_lossy().into_owned();
            let (ready_tx, ready_rx) = mpsc::channel();
            let host_thread = std::thread::spawn(move || {
                let (app, handle, tx, polls) = make_wake_poll_app(true);
                ready_tx.send((handle, tx, polls)).unwrap();
                let args = Args::parse_from(vec![
                    "--realtime".into(),
                    "--inspect-socket".into(),
                    sock_arg,
                    "--scale".into(),
                    "1".into(),
                    "--max-duration".into(),
                    "15".into(),
                ]);
                try_headless(app, args)
            });

            let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
            let (handle, tx, polls) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

            let wins = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"windows"}));
            assert_eq!(wins["result"]["windows"][0]["shown"], false);
            assert_eq!(polls.load(Ordering::Acquire), 0);

            let (htx, hrx) = mpsc::channel();
            let h_bg = handle.clone();
            let bg = std::thread::spawn(move || {
                tx.send(("hidden-woken", htx)).unwrap();
                h_bg.wake();
            });
            bg.join().unwrap();
            assert_eq!(
                hrx.recv_timeout(Duration::from_secs(3))
                    .expect("AppHandle::wake must run AppSpec::poll on hidden windows"),
                "hidden-woken"
            );
            assert_eq!(polls.load(Ordering::Acquire), 1);

            std::thread::sleep(Duration::from_millis(80));
            assert_eq!(
                polls.load(Ordering::Acquire),
                1,
                "hidden window must not busy-spin once wake is drained"
            );

            handle.show();
            let waited = client.call(&json!({
                "jsonrpc":"2.0","id":2,"method":"wait",
                "params":{"key":"hidden-woken","timeout":5}
            }));
            assert_eq!(waited["result"]["matched"], true);
            let tree = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"tree"}));
            assert!(tree["result"]["tree"].to_string().contains("hidden-woken"));

            let quit = client.call(&json!({
                "jsonrpc":"2.0","id":4,"method":"input","params":{"quit_request":true}
            }));
            assert_eq!(quit["result"]["dispatched"], 1);
            drop(client);
            host_thread
                .join()
                .unwrap()
                .map_err(|e| e.message())
                .expect("hidden wake host exited cleanly");
        }
    }
}