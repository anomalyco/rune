//! These lean on the wall clock, so each interval is long enough that a busy machine (a full
//! workspace build beside the tests) can't eat the margins: a wake has hundreds of milliseconds
//! to arrive, and a bug (waiting out the tick, restarting it, ending it early) shows up as a gap
//! of a whole interval.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{HeadlessWake, try_headless, wait_realtime_tick};
use crate::{App, AppSpec, Color, Cx, El, col, el};

#[test]
fn wait_realtime_tick_wakes_before_deadline_and_finishes_at_deadline() {
    let wake = HeadlessWake::default();
    let waker = wake.waker();
    let start = crate::time::now();
    let deadline = start + Duration::from_millis(800);

    let sent_at = Arc::new(Mutex::new(None::<Instant>));
    let sent_worker = Arc::clone(&sent_at);
    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        *sent_worker.lock().unwrap() = Some(crate::time::now());
        waker();
    });

    let mut received_at = None;
    wait_realtime_tick(&wake, deadline, || {
        received_at = Some(crate::time::now());
    });
    let finished_at = crate::time::now();
    worker.join().unwrap();

    let sent = sent_at.lock().unwrap().expect("worker sent wake");
    let received = received_at.expect("on_wake ran on early notification");
    let wake_latency = received.saturating_duration_since(sent);
    let margin_before_deadline = deadline.saturating_duration_since(received);

    assert!(
        wake_latency < Duration::from_millis(300),
        "expected prompt wake on notification, got {wake_latency:?}"
    );
    assert!(
        margin_before_deadline >= Duration::from_millis(200),
        "expected wake well before tick deadline, margin was {margin_before_deadline:?}"
    );
    assert!(
        finished_at >= deadline,
        "tick wait must still hold until deadline (short by {:?})",
        deadline.saturating_duration_since(finished_at)
    );
}

#[test]
fn wait_realtime_tick_drains_pre_notified_wake_before_sleeping() {
    let wake = HeadlessWake::default();
    wake.waker()();

    let start = crate::time::now();
    let deadline = start + Duration::from_millis(400);
    let mut received_at = None;
    wait_realtime_tick(&wake, deadline, || {
        received_at = Some(crate::time::now());
    });
    let finished_at = crate::time::now();

    let received = received_at.expect("pending notification must drain immediately");
    assert!(
        received.saturating_duration_since(start) < Duration::from_millis(200),
        "pending notification should drain before sleeping, took {:?}",
        received.saturating_duration_since(start)
    );
    assert!(finished_at >= deadline, "tick wait must still finish at deadline");
}

#[test]
fn wait_realtime_tick_handles_multiple_wakes_without_drifting_deadline() {
    let wake = HeadlessWake::default();
    let waker = wake.waker();
    let start = crate::time::now();
    let deadline = start + Duration::from_millis(800);

    // Wakes at about 100, 200 and 300 ms: restarting the interval after each would overshoot
    // the deadline by about 300 ms. A busy machine oversleeps these, so each wake is measured
    // from when it was sent, not from when it was meant to be.
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_worker = Arc::clone(&sent);
    let worker = std::thread::spawn(move || {
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(100));
            sent_worker.lock().unwrap().push(crate::time::now());
            waker();
        }
    });

    let mut wakes = Vec::new();
    wait_realtime_tick(&wake, deadline, || {
        wakes.push(crate::time::now());
    });
    let finished_at = crate::time::now();
    worker.join().unwrap();

    let sent = std::mem::take(&mut *sent.lock().unwrap());
    assert!(
        !wakes.is_empty(),
        "expected at least one early wake during the tick interval"
    );
    // Every wake sent with time to spare is handled before the deadline, promptly.
    for &at in sent.iter().filter(|&&at| at + Duration::from_millis(300) <= deadline) {
        let handled = wakes.iter().find(|&&w| w >= at).copied();
        let latency = handled.map(|w| w.saturating_duration_since(at));
        assert!(
            latency.is_some_and(|l| l < Duration::from_millis(250)),
            "a wake sent {:?} before the deadline must be handled promptly (latency {latency:?})",
            deadline.saturating_duration_since(at)
        );
    }
    assert!(finished_at >= deadline, "tick wait must reach deadline");
    let overshoot = finished_at.saturating_duration_since(deadline);
    assert!(
        overshoot < Duration::from_millis(200),
        "repeated wakes must not restart or drift the deadline (overshoot {overshoot:?})"
    );
}

#[test]
fn wait_realtime_tick_returns_immediately_when_deadline_already_passed() {
    let wake = HeadlessWake::default();
    let deadline = crate::time::now();
    let mut called = false;
    wait_realtime_tick(&wake, deadline, || called = true);
    assert!(!called, "already-reached deadline must not sleep or invoke on_wake");
}

#[test]
fn wait_realtime_tick_multi_frame_cadence_stays_anchored_to_wall_clock() {
    let wake = HeadlessWake::default();
    let wall = crate::time::now();
    let dt = Duration::from_millis(400);
    let frames = 4u32;

    // Each frame's worker wakes the loop a quarter of the way through it, leaving 300 ms before
    // the deadline: a saturated machine has overslept a 125 ms sleep past its frame's end, so the
    // wake comes early and any wake that ran before its deadline counts. A late wake (past its
    // frame's deadline) stays pending and drains at the start of the next frame. Restarting the
    // interval on a wake would add the wake's offset, dt / 4, per frame: 400 ms over four frames,
    // past the 300 ms drift bound.
    let mut early_margins = Vec::new();
    for k in 1..=frames {
        let deadline = wall + dt * k;
        let waker = wake.waker();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(dt / 4);
            waker();
        });
        let mut woken_at = None;
        wait_realtime_tick(&wake, deadline, || {
            woken_at = Some(crate::time::now());
        });
        worker.join().unwrap();
        if let Some(woken) = woken_at {
            early_margins.push(deadline.saturating_duration_since(woken));
        }
    }

    let elapsed = wall.elapsed();
    let target = dt * frames;
    assert!(
        elapsed >= target,
        "anchored cadence must not finish before target {target:?} (elapsed {elapsed:?})"
    );
    assert!(
        elapsed < target + Duration::from_millis(300),
        "anchored cadence must not drift across frames (target {target:?}, elapsed {elapsed:?})"
    );
    assert!(
        early_margins.iter().any(|m| *m >= Duration::from_millis(10)),
        "expected wakes before frame deadlines, got margins {early_margins:?}"
    );
}

/// One `--realtime` run at 2 fps (dt = 500 ms) to `--at 1.0`: frames k = 0 (0 ms), k = 1
/// (500 ms, runs `on_ready`) and k = 2 (1000 ms). A worker started from `on_ready` sends an
/// `update_if` about 10 ms later, leaving about 490 ms before the k = 2 tick.
struct RealtimeWakeRun {
    sent: Instant,
    received: Instant,
    rendered_delivered: bool,
    /// When each frame started, by its `FrameEncoded::seq`, which is its k.
    starts: Vec<(u64, Instant)>,
}

const REALTIME_WAKE_DT: Duration = Duration::from_millis(500);

fn realtime_wake_run() -> RealtimeWakeRun {
    struct State {
        delivered: bool,
        rendered_delivered: Arc<AtomicBool>,
    }

    let rendered_delivered = Arc::new(AtomicBool::new(false));
    let rendered_in_view = Arc::clone(&rendered_delivered);

    let spec = AppSpec::new(
        "realtime-wake",
        (80.0, 80.0),
        || State {
            delivered: false,
            rendered_delivered: Arc::new(AtomicBool::new(false)),
        },
        |s: &State, _: &mut Cx<State>| -> El {
            if s.delivered {
                s.rendered_delivered.store(true, Ordering::Release);
            }
            col().w_full().h_full().fill(Color::BLACK).child(
                el().key(if s.delivered { "delivered" } else { "pending" })
                    .size(40.0, 40.0)
                    .fill(Color::WHITE),
            )
        },
    );

    let sent_at = Arc::new(Mutex::new(None::<Instant>));
    let received_at = Arc::new(Mutex::new(None::<Instant>));
    let starts = Arc::new(Mutex::new(Vec::new()));
    let worker_handle = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));

    let starts_hook = Arc::clone(&starts);
    let app = App::new(spec)
        .init(move || State {
            delivered: false,
            rendered_delivered: Arc::clone(&rendered_in_view),
        })
        .on_frame_encoded(move |f| {
            if let Some(started) = f.started() {
                starts_hook.lock().unwrap().push((f.seq(), started));
            }
        });
    let handle = app.handle();
    let sent_hook = Arc::clone(&sent_at);
    let recv_hook = Arc::clone(&received_at);
    let worker_slot = Arc::clone(&worker_handle);
    let app = app.on_ready(move |_| {
        let handle = handle.clone();
        let sent_worker = Arc::clone(&sent_hook);
        let recv_worker = Arc::clone(&recv_hook);
        *worker_slot.lock().unwrap() = Some(std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            *sent_worker.lock().unwrap() = Some(crate::time::now());
            handle.update_if(move |s, _| {
                *recv_worker.lock().unwrap() = Some(crate::time::now());
                s.delivered = true;
                true
            });
        }));
    });

    let args = crate::tooling::Args::parse_from(vec![
        "--realtime".into(),
        "--fps".into(),
        "2".into(),
        "--at".into(),
        "1.0".into(),
        "--scale".into(),
        "1".into(),
    ]);
    try_headless(app, args)
        .map_err(|e| e.message())
        .expect("realtime headless run succeeds");
    if let Some(worker) = worker_handle.lock().unwrap().take() {
        worker.join().unwrap();
    }

    let sent = sent_at.lock().unwrap().expect("worker sent update_if (on_ready ran in --realtime mode)");
    let received = received_at.lock().unwrap().expect("update_if ran on UI thread");
    let starts = std::mem::take(&mut *starts.lock().unwrap());
    RealtimeWakeRun { sent, received, rendered_delivered: rendered_delivered.load(Ordering::Acquire), starts }
}

#[test]
fn headless_realtime_update_if_wakes_mid_frame_before_tick_deadline() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();
    let dt = REALTIME_WAKE_DT;

    // Frame k = 0 starts right at the run's wall-clock origin, so the k = 2 tick is
    // `starts[0] + 2 dt`. On a busy machine frame 0 (pipelines, first layout) can run so long
    // that `on_ready` comes too close to that tick to tell a wake from the tick; such a run
    // measures nothing and is retried.
    for attempt in 1..=3 {
        let run = realtime_wake_run();
        let start = |k: u64| run.starts.iter().find(|(seq, _)| *seq == k).map(|&(_, at)| at)
            .unwrap_or_else(|| panic!("frame k = {k} reported its start: {:?}", run.starts));
        let (s0, s2) = (start(0), start(2));
        let tick2 = s0 + 2 * dt;
        if run.sent + dt / 2 > tick2 {
            eprintln!(
                "attempt {attempt}: update_if sent only {:?} before the k = 2 tick; frame 0 ran late, retrying",
                tick2.saturating_duration_since(run.sent)
            );
            continue;
        }

        let delivery_latency = run.received.saturating_duration_since(run.sent);
        assert!(run.rendered_delivered, "updated state must be rendered on frame k = 2");
        assert!(
            delivery_latency < Duration::from_millis(150),
            "update_if must wake --realtime promptly instead of waiting for the 500 ms tick (latency {delivery_latency:?})"
        );
        assert!(
            run.received + Duration::from_millis(100) <= s2,
            "update_if must drain mid-interval well before frame k = 2 starts (drained {:?} before it)",
            s2.saturating_duration_since(run.received)
        );
        assert!(
            s2.saturating_duration_since(s0) + Duration::from_millis(20) >= 2 * dt,
            "frame k = 2 must still hold until its wall-clock tick ({:?} after frame 0)",
            s2.saturating_duration_since(s0)
        );
        return;
    }
    panic!("frame 0 ran too long in all three runs to measure a mid-interval wake");
}
