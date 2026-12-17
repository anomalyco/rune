//! Unit and end-to-end tests for headless `--inspect-socket` (`rune-inspect` v2 over offscreen
//! GPU headless hosts).

use std::sync::mpsc;
use std::time::Duration;

use rune_json::Value;

use super::super::HeadlessWake;
use super::super::windows::{HostedWindow, OpenedGuard, WindowPool};
use super::dispatch::{HeadlessInspectBridge, find_window_index};
use super::input::{HeadlessInputError, dispatch_headless_input};
use super::live::{check_headless_batch_input_denied, record_dims_px};
use super::pacing::{next_paced_tick, sanitize_tick_dur};
use crate::frame::clock::FrameClock;
use crate::tooling::inspect_socket::protocol::{
    ERR_ACTION_REJECTED, ERR_CLOCK, ERR_INPUT, ERR_INPUT_DENIED, ERR_RECORDING, ERR_SHUTDOWN,
    ERR_STALE_REVISION, ERR_TIMEOUT, ERR_WINDOW, ParseOutcome, parse_line,
};
use crate::tooling::inspect_socket::transport::{IncomingRequest, ReplyHandle};
use crate::tooling::{Args, Ev, Kind, Pos, PreferPrefs, try_desktop};
use crate::{
    App, AppSpec, Color, Cx, El, FileDialogChoice, FileDialogOptions, PopupItem, PopupMenu,
    PowerEvent, Shortcut, UserPresenceError, UserPresenceOptions, WindowOptions, col, el, text,
};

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
    let mut clocks = [FrameClock::new(now), FrameClock::new(now)];
    assert!(pool.windows[0].visible());
    assert!(!pool.windows[1].visible());
    assert!(pool.windows[0].is_inspect_idle());
    assert!(!super::pacing::window_needs_immediate_work(&pool.windows[0]));
    assert!(!super::pacing::window_needs_immediate_work(&pool.windows[1]));

    // Visible AppHandle::wake sets woken across repeated drains until rendered, then settles.
    let (rtx, rrx) = mpsc::channel();
    tx_vis.send(("vis-wake", rtx)).unwrap();
    handle_vis.wake();
    pool.drain_all(&args, &desktop, 0.01, None).unwrap();
    assert!(pool.windows[0].inspect.woken);
    assert!(!pool.windows[0].is_inspect_idle());
    assert!(super::pacing::window_needs_immediate_render(&pool.windows[0]));
    assert!(super::pacing::window_should_render_now(&pool.windows[0], &clocks[0], None, now));
    pool.drain_all(&args, &desktop, 0.01, None).unwrap();
    assert!(pool.windows[0].inspect.woken, "second drain must preserve pending wake");
    step_cpu_frame(&mut pool.windows[0], 0.0);
    assert_eq!(rrx.try_recv().unwrap(), "vis-wake");
    assert_eq!(polls_vis.load(Ordering::Acquire), 2);
    assert!(pool.windows[0].is_inspect_idle());
    assert!(!super::pacing::window_needs_immediate_work(&pool.windows[0]));
    pool.drain_all(&args, &desktop, 0.01, None).unwrap();
    assert!(!pool.windows[0].inspect.woken, "drained wake must not re-arm");

    // Visible AppHandle::wake_urgent also triggers immediate render.
    let (utx, urx) = mpsc::channel();
    tx_vis.send(("vis-urgent", utx)).unwrap();
    handle_vis.wake_urgent();
    pool.drain_all(&args, &desktop, 0.02, None).unwrap();
    assert!(pool.windows[0].inspect.woken);
    assert!(super::pacing::window_needs_immediate_render(&pool.windows[0]));
    step_cpu_frame(&mut pool.windows[0], 0.0);
    assert_eq!(urx.try_recv().unwrap(), "vis-urgent");
    assert!(!super::pacing::window_needs_immediate_work(&pool.windows[0]));

    // Flush the unopened window's initial dirty commit first so the wake starts clean
    // (`poll_hidden_window` runs `hidden_timer_frame` when `rt.stale()` is already true so
    // inspect `InputAck` can settle hidden touched windows).
    super::pacing::poll_hidden_window(&mut pool.windows[1], &mut clocks[1], now);
    assert_eq!(polls_hid.load(Ordering::Acquire), 1);
    assert!(!pool.windows[1].app.rt().stale());
    let hidden_commits_before = pool.windows[1].app.rt().stats.commits;

    // Hidden AppHandle::wake schedules immediate hidden poll without rendering or committing, then settles.
    let (htx, hrx) = mpsc::channel();
    tx_hid.send(("hid-wake", htx)).unwrap();
    handle_hid.wake();
    pool.drain_all(&args, &desktop, 0.03, None).unwrap();
    assert!(pool.windows[1].inspect.woken);
    assert!(!super::pacing::window_needs_immediate_render(&pool.windows[1]));
    assert!(super::pacing::window_needs_immediate_work(&pool.windows[1]));
    assert!(std::mem::take(&mut pool.windows[1].inspect.woken));
    super::pacing::poll_hidden_window(&mut pool.windows[1], &mut clocks[1], now + Duration::from_millis(50));
    assert_eq!(hrx.try_recv().unwrap(), "hid-wake");
    assert_eq!(polls_hid.load(Ordering::Acquire), 2);
    assert_eq!(pool.windows[1].app.rt().stats.commits, hidden_commits_before);
    assert!(!super::pacing::window_needs_immediate_work(&pool.windows[1]));
    assert!(pool.windows[1].app.rt().stale());
}

fn make_counter_window_with_handle(
    key: &'static str,
    init: fn() -> CounterState,
    options: WindowOptions,
    args: &Args,
    wake: HeadlessWake,
) -> (HostedWindow, crate::AppHandle<CounterState>) {
    let app = App::new(AppSpec::new(key, (200.0, 120.0), init, counter_view));
    let handle = app.handle();
    let win = HostedWindow::from_app(
        key.into(),
        app,
        options,
        None,
        false,
        args,
        key == "main",
        key == "main",
        1.0,
        true,
        wake,
    )
    .expect("build hosted window");
    (win, handle)
}

#[test]
fn headless_inspect_deny_input_matches_rposition_select_window() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let (mut w_main, _) = make_counter_window_with_handle(
        "main",
        main_counter_state,
        WindowOptions::default(),
        &args,
        wake.clone(),
    );
    let (mut w_dup_ok, _) = make_counter_window_with_handle(
        "dup",
        inspector_counter_state,
        WindowOptions::default(),
        &args,
        wake.clone(),
    );
    let (mut w_dup_denied, _) = make_counter_window_with_handle(
        "dup",
        inspector_counter_state,
        WindowOptions::default().inspect_deny_input(true),
        &args,
        wake.clone(),
    );
    step_cpu_frame(&mut w_main, 0.0);
    step_cpu_frame(&mut w_dup_ok, 0.0);
    step_cpu_frame(&mut w_dup_denied, 0.0);
    let mut pool =
        WindowPool::new(vec![w_main, w_dup_ok, w_dup_denied], &args, &desktop, 1.0, true, wake)
            .unwrap();
    let now = crate::time::now();
    let mut clocks = [FrameClock::new(now), FrameClock::new(now), FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    assert_eq!(find_window_index(&pool, "dup"), Some(2));
    let raw = r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"window":"main","awaitFrame":false,"events":[{"t":0,"window":"dup"},{"t":0,"type":"tap","key":"btn"}]}}"#;
    let denied = send_rpc(&mut bridge, &mut pool, &mut clocks, raw, now, None)
        .try_recv()
        .unwrap();
    assert_eq!(denied["error"]["code"], ERR_INPUT_DENIED);
    assert_eq!(denied["error"]["data"]["window"], "dup");

    pool.windows[2].keep_running = false;
    pool.windows[2].close();
    assert!(pool.windows[2].finished());
    assert_eq!(find_window_index(&pool, "dup"), Some(1));
    let ok = send_rpc(&mut bridge, &mut pool, &mut clocks, raw, now, None)
        .try_recv()
        .unwrap();
    assert!(ok["error"].is_null(), "unexpected error: {ok}");
    assert_eq!(ok["result"]["window"], "dup");

    // Waking hidden touched windows by duplicate key targets the last live match (rposition).
    pool.windows[1].hide();
    pool.windows[1].inspect.woken = false;
    let hidden = { let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o };
    let (w_dup_tail, _) =
        make_counter_window_with_handle("dup", inspector_counter_state, hidden, &args, HeadlessWake::default());
    pool.windows.push(w_dup_tail);
    let wake_evs = [
        Ev { t: 0.0, kind: Kind::SelectWindow("dup".into()), pos: Pos::Rel(0.0, 0.0) },
        Ev { t: 0.0, kind: Kind::OpenUrl("https://example.test".into()), pos: Pos::Rel(0.0, 0.0) },
    ];
    assert!(dispatch_headless_input(&mut pool, 0, "main", &wake_evs, 1.0, 0.0).is_ok());
    assert!(!pool.windows[1].inspect.woken);
    assert!(pool.windows[3].inspect.woken);
}

#[test]
fn headless_inspect_deny_input_blocks_probed_dialogs_and_pool_wide_events() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let (mut w_main, main_handle) = make_counter_window_with_handle(
        "main",
        main_counter_state,
        WindowOptions::default(),
        &args,
        wake.clone(),
    );
    let (mut w_vault, vault_handle) = make_counter_window_with_handle(
        "vault",
        inspector_counter_state,
        WindowOptions::default().inspect_deny_input(true),
        &args,
        wake.clone(),
    );
    step_cpu_frame(&mut w_main, 0.0);
    step_cpu_frame(&mut w_vault, 0.0);
    let mut pool =
        WindowPool::new(vec![w_main, w_vault], &args, &desktop, 1.0, true, wake).unwrap();
    assert_eq!(pool.probe_order(), vec![0, 1]);
    let now = crate::time::now();
    let mut clocks = [FrameClock::new(now), FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    let make_ev = |kind: Kind| Ev { t: 0.0, kind, pos: Pos::Rel(0.0, 0.0) };
    let shortcut: Shortcut = "cmd+k".parse().expect("parse shortcut");
    let pool_wide = [
        Kind::Reopen,
        Kind::Power(PowerEvent::WillSleep),
        Kind::ClipboardChange,
        Kind::QuitRequest(None),
        Kind::Prefer(PreferPrefs::default()),
        Kind::TextScale(1.25),
        Kind::Shortcut(shortcut),
        Kind::Menu("save".into()),
    ];
    for kind in &pool_wide {
        let batch = [make_ev(kind.clone())];
        assert_eq!(check_headless_batch_input_denied(&pool, 0, &batch), Some("vault".into()));
        assert_eq!(
            dispatch_headless_input(&mut pool, 0, "main", &batch, 1.0, 0.0).err(),
            Some(HeadlessInputError::Denied("vault".into())),
        );
    }
    assert!(!pool.quitting() && !pool.exited());
    let reopen = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"window":"main","events":[{"t":0,"reopen":true}]}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(reopen["error"]["code"], ERR_INPUT_DENIED);
    assert_eq!(reopen["error"]["data"]["window"], "vault");

    main_handle.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |_: &mut CounterState, _, _| {});
    });
    vault_handle.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |_: &mut CounterState, _, _| {});
        let menu = PopupMenu::new().item(PopupItem::new("ok", "OK"));
        tx.popup_menu(menu, "btn", |_: &mut CounterState, _, _| {});
        tx.request_user_presence(
            UserPresenceOptions::new("Unlock vault"),
            |_: &mut CounterState, _, _| {},
        );
    });
    for w in &mut pool.windows {
        w.app.drain_updates(&mut w.menus);
        step_cpu_frame(w, 0.0);
    }

    // Batch event 0 resolves main's dialog; event 1 probes vault and must be denied at runtime.
    let batch_resp = send_rpc(
        &mut bridge,
        &mut pool,
        &mut clocks,
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"window":"main","events":[{"t":0,"type":"file-dialog-cancel"},{"t":0,"type":"file-dialog-cancel"}]}}"#,
        now,
        None,
    )
    .try_recv()
    .unwrap();
    assert_eq!(batch_resp["error"]["code"], ERR_INPUT_DENIED);
    assert_eq!(batch_resp["error"]["data"]["window"], "vault");
    assert!(pool.windows[0].app.rt().file_dialog().is_none());
    assert!(pool.windows[1].app.rt().file_dialog().is_some());

    let probed = [
        Kind::PopupMenu(None),
        Kind::FileDialog(None),
        Kind::FileDialogFiles(Vec::new()),
        Kind::FileDialogChoice(FileDialogChoice::new(Vec::new(), None, Vec::new())),
        Kind::UserPresence(Err(UserPresenceError::Cancelled)),
    ];
    for kind in &probed {
        let batch = [make_ev(kind.clone())];
        assert_eq!(check_headless_batch_input_denied(&pool, 0, &batch), Some("vault".into()));
        assert_eq!(
            dispatch_headless_input(&mut pool, 0, "main", &batch, 1.0, 0.0).err(),
            Some(HeadlessInputError::Denied("vault".into())),
        );
    }
    assert!(pool.windows[1].app.rt().popup_menu().is_some());
    assert!(pool.windows[1].app.rt().file_dialog().is_some());
    assert!(pool.windows[1].app.rt().user_presence().is_some());

    pool.windows[1].keep_running = false;
    pool.windows[1].close();
    assert!(pool.windows[1].finished());
    for kind in pool_wide.iter().chain(probed.iter()) {
        assert_eq!(check_headless_batch_input_denied(&pool, 0, &[make_ev(kind.clone())]), None);
    }
}

#[test]
fn headless_inspect_pacing_and_record_start_scale() {
    let default_tick = Duration::from_secs_f64(1.0 / 60.0);
    for bad in [0.0, -0.0, -60.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(sanitize_tick_dur(bad), default_tick);
    }
    assert_eq!(sanitize_tick_dur(60.0), default_tick);
    assert_eq!(sanitize_tick_dur(120.0), Duration::from_secs_f64(1.0 / 120.0));
    assert_eq!(sanitize_tick_dur(1_000_000.0), Duration::from_micros(100));
    assert_eq!(sanitize_tick_dur(f64::MAX), Duration::from_micros(100));
    assert_eq!(sanitize_tick_dur(1e-6), Duration::from_secs(3600));
    assert_eq!(sanitize_tick_dur(f64::MIN_POSITIVE), Duration::from_secs(3600));
    assert_eq!(sanitize_tick_dur(f64::from_bits(1)), Duration::from_secs(3600));

    let now = crate::time::now();
    let step = Duration::from_millis(16);
    assert_eq!(next_paced_tick(None, now, step), now + step);
    assert_eq!(next_paced_tick(Some(now), now + Duration::from_millis(5), step), now + step);
    assert_eq!(
        next_paced_tick(Some(now), now + Duration::from_millis(20), step),
        now + Duration::from_millis(36),
    );
    assert_eq!(next_paced_tick(None, now, Duration::MAX), now);
    assert_eq!(next_paced_tick(Some(now), now, Duration::MAX), now);
    assert_eq!(next_paced_tick(Some(now + Duration::from_secs(1)), now, Duration::MAX), now);

    assert_eq!(record_dims_px((800.0, 600.0), 0.5, 8192), (400, 300));
    assert_eq!(record_dims_px((12_000.0, 500.0), 1.0, 8192), (8192, 500));
    assert_eq!(record_dims_px((f32::INFINITY, 5000.0), 2.0, 4096), (4096, 4096));
    assert_eq!(record_dims_px((121.0, 61.0), 1.5, 8192), (182, 92));
    assert_eq!(record_dims_px((1.0, 1.0), 0.25, 8192), (1, 1));
    for bad in [0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(record_dims_px((200.0, 100.0), bad, 8192), (200, 100));
    }

    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let mut win = make_counter_window("main", main_counter_state, &args, wake.clone());
    step_cpu_frame(&mut win, 0.0);
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    pool.windows[0].size = (10_000.0, 10_000.0);
    let mut clocks = vec![FrameClock::new(now)];
    let mut bridge = HeadlessInspectBridge::for_test(None);

    let start_at = |bridge: &mut HeadlessInspectBridge,
                    pool: &mut WindowPool,
                    clocks: &mut [FrameClock],
                    scale: f32| {
        let raw = r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"out.mp4"}}"#;
        let ParseOutcome::Request(request) = parse_line(raw) else {
            panic!("expected record.start request");
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let reply = ReplyHandle::new(request.id.clone(), tx);
        bridge.dispatch_one(IncomingRequest { request, reply }, pool, scale, now, 0.0, clocks, None);
        rx.try_recv().unwrap()
    };
    let half = start_at(&mut bridge, &mut pool, &mut clocks, 0.5);
    assert_eq!(half["error"]["code"], ERR_RECORDING);
    assert!(half["error"]["message"].as_str().unwrap_or("").contains("5000x5000"));
    let nan = start_at(&mut bridge, &mut pool, &mut clocks, f32::NAN);
    assert_eq!(nan["error"]["code"], ERR_RECORDING);
    assert!(nan["error"]["message"].as_str().unwrap_or("").contains("10000x10000"));
    bridge.max_texture_dim = 8192;
    let capped = start_at(&mut bridge, &mut pool, &mut clocks, 1.0);
    assert_eq!(capped["error"]["code"], ERR_RECORDING);
    assert!(capped["error"]["message"].as_str().unwrap_or("").contains("8192x8192"));
    assert!(bridge.recordings.is_empty());
}

#[cfg(any(unix, windows))]
#[path = "inspect_gpu_tests.rs"]
mod e2e_gpu;
