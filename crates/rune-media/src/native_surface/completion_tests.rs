use super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw};
use super::pipeline::completion::{
    BackoffEffect, BackoffEvent, BackoffState, CompletionWorker, Parked, step_backoff,
};
use super::*;
use rune_gpu::configure::Gate;
use rune_gpu::health::PollFailed;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Generous bound on test channels that should only ever fail on a genuine deadlock.
const WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Drop witness representing the worker's `rune_gpu::Device` clone: records the instant the worker
/// releases it so tests can assert the device is dropped before `CompletionWorker::drop` returns.
#[derive(Debug)]
struct DeviceWitness(Arc<AtomicBool>);

impl Drop for DeviceWitness {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Drop witness that also notifies a channel after recording release, for event-driven tests
/// where the worker drops itself from inside its own callback.
struct SignalingWitness(Arc<AtomicBool>, mpsc::Sender<()>);

impl Drop for SignalingWitness {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        self.1.send(()).ok();
    }
}

#[test]
fn idle_worker_joins_and_releases_device_on_drop() {
    let released = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let witness = DeviceWitness(released.clone());
    let polls_for = polls.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polls_for.fetch_add(1, Ordering::SeqCst);
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });
    assert!(!released.load(Ordering::SeqCst));
    drop(worker);
    assert!(
        released.load(Ordering::SeqCst),
        "worker must release its device before drop returns"
    );
    assert_eq!(
        polls.load(Ordering::SeqCst),
        0,
        "idle worker should never poll"
    );
}

#[test]
fn drop_waits_for_in_flight_poll_then_exits_without_polling_again() {
    let released = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let polls_for = polls.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polls_for.fetch_add(1, Ordering::SeqCst);
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        // Report work still pending; shutdown must still exit without another poll.
        Ok(rune_gpu::PollStatus::Poll)
    });

    let waker = worker.waker();
    worker.wake();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered poll");

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(worker);
        dropped_tx.send(()).ok();
    });

    // Wait for `drop(worker)` to request shutdown before checking that drop blocks on the
    // in-flight poll and releasing the worker, so load-delayed thread startup cannot race `release_tx`.
    waker.wait_stopping();
    assert!(
        dropped_rx.recv_timeout(Duration::from_millis(20)).is_err(),
        "drop must wait for the in-flight poll to finish"
    );
    release_tx.send(()).ok();
    drop(release_tx);
    dropped_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("drop finishes once poll returns");
    dropper.join().expect("dropper thread");

    assert!(
        released.load(Ordering::SeqCst),
        "device witness must drop before join returns"
    );
    assert_eq!(
        polls.load(Ordering::SeqCst),
        1,
        "worker must not poll again after stop"
    );
}

#[test]
fn drop_wakes_worker_sleeping_between_polls() {
    let released = Arc::new(AtomicBool::new(false));
    let (polled_tx, polled_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polled_tx.send(()).ok();
        Ok(rune_gpu::PollStatus::Poll)
    });

    worker.wake();
    polled_rx.recv_timeout(WAIT_TIMEOUT).expect("first poll");
    drop(worker);
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn external_waker_clone_does_not_block_shutdown() {
    let released = Arc::new(AtomicBool::new(false));
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });
    // Simulates an unfired on_submitted_work_done closure still holding a waker clone.
    let lingering_waker = worker.waker();
    drop(worker);
    assert!(released.load(Ordering::SeqCst));
    // Waking after shutdown is a safe no-op.
    lingering_waker.wake();
}

#[test]
fn lost_device_exits_worker_and_releases_device() {
    let released = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let witness = DeviceWitness(released.clone());
    let polls_for = polls.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polls_for.fetch_add(1, Ordering::SeqCst);
        Err(PollFailed::Lost)
    });

    let waker = worker.waker();
    worker.wake();
    waker.wait_stopped();
    assert!(
        released.load(Ordering::SeqCst),
        "lost device must exit worker and release device"
    );
    // Further wakes after exit are no-ops and drop joins cleanly.
    worker.wake();
    worker.wait_polling();
    drop(worker);
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[test]
fn worker_panic_releases_device_and_drop_does_not_panic() {
    let released = Arc::new(AtomicBool::new(false));
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        panic!("simulated observer panic inside poll");
    });

    worker.wake();
    worker.wait_polling();
    drop(worker);
    assert!(
        released.load(Ordering::SeqCst),
        "panicking worker must release its device before drop returns"
    );
}

#[test]
fn caller_unwind_joins_worker_without_aborting() {
    let released = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });

    let waker = worker.waker();
    worker.wake();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered poll");
    let unblocker = std::thread::spawn(move || {
        waker.wait_stopping();
        release_tx.send(()).ok();
    });

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _keep = worker;
        panic!("simulated caller panic");
    }));
    unblocker.join().expect("unblocker thread");
    assert!(unwound.is_err());
    assert!(
        released.load(Ordering::SeqCst),
        "unwind drop must join worker and release device"
    );
}

#[test]
fn dropping_worker_from_inside_poll_callback_does_not_self_join_deadlock() {
    let released = Arc::new(AtomicBool::new(false));
    let (released_tx, released_rx) = mpsc::channel();
    let polls = Arc::new(AtomicUsize::new(0));
    let slot: Arc<Mutex<Option<CompletionWorker>>> = Arc::new(Mutex::new(None));
    let slot_for = slot.clone();
    let witness = SignalingWitness(released.clone(), released_tx);
    let polls_for = polls.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polls_for.fetch_add(1, Ordering::SeqCst);
        // Drop the worker on the worker thread itself (e.g. from a FrameObserver).
        slot_for.lock().unwrap().take();
        Ok(rune_gpu::PollStatus::Poll)
    });
    let waker = worker.waker();
    *slot.lock().unwrap() = Some(worker);
    waker.wake();

    released_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker dropped from its own callback must exit cleanly");
    assert!(
        released.load(Ordering::SeqCst),
        "worker dropped from its own callback must exit cleanly"
    );
    assert_eq!(
        polls.load(Ordering::SeqCst),
        1,
        "worker must not poll again after self-drop"
    );
}

#[test]
fn rewake_during_active_poll_runs_another_poll_before_parking() {
    let polls = Arc::new(AtomicUsize::new(0));
    let (first_tx, first_rx) = mpsc::channel();
    let (second_tx, second_rx) = mpsc::channel();
    let (continue_tx, continue_rx) = mpsc::channel();
    let polls_for = polls.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let n = polls_for.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 {
            first_tx.send(()).ok();
            continue_rx.recv().ok();
        } else if n == 2 {
            second_tx.send(()).ok();
        }
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });

    worker.wake();
    first_rx.recv_timeout(WAIT_TIMEOUT).expect("first poll");
    // A second submission arrives while the first poll is still running.
    worker.wake();
    continue_tx.send(()).ok();
    second_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("rewake must trigger second poll");
    drop(worker);
    assert_eq!(polls.load(Ordering::SeqCst), 2);
}

fn drop_joins_completion_thread(with_timestamps: bool) {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let surface = NativeSurface::new();
    surface.push_bytes(synthetic(16, 16, 0), 1).unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let observer_finished = Arc::new(AtomicBool::new(false));
    let observer_finished_for = observer_finished.clone();
    let release_rx = Mutex::new(release_rx);
    surface.set_observer(Arc::new(move |t| {
        if t.completed_at.is_some() {
            entered_tx.send(std::thread::current().id()).ok();
            release_rx.lock().unwrap().recv().ok();
            observer_finished_for.store(true, Ordering::SeqCst);
        }
    }));

    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
        (16, 16),
    );
    let target = Offscreen::new(&gpu.device, 16, 16);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let timestamp_writes = with_timestamps
            .then(|| renderer.timestamp_writes())
            .flatten();
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            timestamp_writes,
            ..Default::default()
        });
        renderer.draw(&mut pass, 0);
    }
    renderer.submit(&gpu.queue, encoder);

    // Wait until the completion worker is inside device.poll() running our observer.
    let worker_tid = gpu
        .wait(&entered_rx, Duration::from_secs(10))
        .expect("completion callback on worker");
    assert_ne!(
        worker_tid,
        std::thread::current().id(),
        "completion should run on the worker thread"
    );

    // Dropping the renderer must block until the worker finishes its in-flight poll and exits,
    // rather than returning while the worker is still polling the device. The renderer stays on
    // this thread (on macOS it isn't `Send`): another thread waits for `drop(renderer)` to enter
    // `CompletionWorker::stop`, then lets the observer go.
    let waker = renderer.completion.waker();
    let releaser = std::thread::spawn(move || {
        waker.wait_stopping();
        release_tx.send(()).ok();
    });
    drop(renderer);
    assert!(
        observer_finished.load(Ordering::SeqCst),
        "SurfaceRenderer::drop returned while the completion thread was still polling"
    );
    releaser.join().expect("releaser thread");
}

#[test]
fn dropping_surface_renderer_joins_completion_thread_before_returning() {
    drop_joins_completion_thread(false);
}

#[test]
fn dropping_surface_renderer_with_timestamps_joins_completion_thread_without_deadlock() {
    drop_joins_completion_thread(true);
}

#[test]
fn parked_work_is_submitted_at_once_when_no_surface_is_being_configured() {
    let (gate, parked, submitted) = (Gate::new(), Parked::default(), Mutex::new(Vec::new()));
    assert!(parked.flush(&gate, |_: Vec<u32>| panic!("nothing was parked")));
    parked.park(1);
    parked.park(2);
    assert!(parked.flush(&gate, |work| submitted.lock().unwrap().extend(work)));
    assert_eq!(*submitted.lock().unwrap(), vec![1, 2]);
    assert!(parked.flush(&gate, |_| panic!("submitted twice")));
}

#[test]
fn parked_work_waits_out_a_surface_configure() {
    let (gate, parked, submitted) = (Gate::new(), Parked::default(), Mutex::new(Vec::new()));
    // A completion callback that wgpu runs inside `Surface::configure`, on the configuring
    // thread, and one on another thread meanwhile: neither submits.
    gate.configuring(|| {
        parked.park(1);
        assert!(!parked.flush(&gate, |_| panic!("submitted inside the configure")));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                parked.park(2);
                assert!(!parked.flush(&gate, |_| panic!("submitted beside the configure")));
            });
        });
    });
    // The surface is configured: everything kept back goes, in order.
    assert!(parked.flush(&gate, |work| submitted.lock().unwrap().extend(work)));
    assert_eq!(*submitted.lock().unwrap(), vec![1, 2]);
}

/// The completion thread as `CompletionWorker::spawn` runs it, over a gate and a submit of the
/// test's own: flush what is parked, then poll.
fn worker_over(
    gate: Arc<Gate>,
    parked: Arc<Parked<u32>>,
    submitted: mpsc::Sender<u32>,
) -> CompletionWorker {
    CompletionWorker::spawn_with(move || {
        let flushed = parked.flush(&gate, |work| {
            work.into_iter().for_each(|w| submitted.send(w).unwrap())
        });
        Ok(if flushed {
            rune_gpu::PollStatus::QueueEmpty
        } else {
            rune_gpu::PollStatus::Poll
        })
    })
}

#[test]
fn the_completion_thread_submits_what_a_configure_kept_back_once_it_is_done() {
    let (gate, parked) = (Arc::new(Gate::new()), Arc::new(Parked::default()));
    let (submitted_tx, submitted) = mpsc::channel();
    let worker = worker_over(gate.clone(), parked.clone(), submitted_tx);
    gate.configuring(|| {
        // The callback's part: park, try, wake the worker.
        parked.park(7);
        assert!(!parked.flush(&gate, |_| panic!("submitted inside the configure")));
        worker.wake();
        worker.wait_polling();
        // The worker keeps coming back, and keeps being refused, while the surface configures.
        assert!(
            submitted.recv_timeout(Duration::from_millis(60)).is_err(),
            "submitted while a surface was being configured"
        );
    });
    assert_eq!(
        submitted.recv_timeout(WAIT_TIMEOUT),
        Ok(7),
        "the parked work was never submitted"
    );
    drop(worker);
}

/// A frame drawn with timestamp queries, whose resolve a completion callback submits after it.
fn timed_frame_resolves(configure_meanwhile: bool) {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    if !gpu
        .device
        .features()
        .contains(rune_gpu::Features::TIMESTAMP_QUERY)
    {
        eprintln!(
            "adapter has no timestamp queries: {:?}",
            gpu.adapter.get_info()
        );
        return;
    }
    let surface = NativeSurface::new();
    surface.push_bytes(synthetic(16, 16, 0), 1).unwrap();
    let (completed_tx, completed) = mpsc::channel();
    surface.set_observer(Arc::new(move |t| {
        if t.completed_at.is_some() {
            completed_tx.send(t.gpu_end_seconds.is_some()).ok();
        }
    }));
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
        (16, 16),
    );
    let target = Offscreen::new(&gpu.device, 16, 16);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            timestamp_writes: renderer.timestamp_writes(),
            ..Default::default()
        });
        renderer.draw(&mut pass, 0);
    }
    if configure_meanwhile {
        // What `Surface::configure` does, in the window's place: it holds off other threads'
        // submissions, waits for the frame, and runs the frame's completion callback itself.
        rune_gpu::configure::configuring(|| {
            renderer.submit(&gpu.queue, encoder);
            gpu.device
                .poll(rune_gpu::PollType::wait_indefinitely())
                .unwrap();
            // The frame is done and its callback has run, here or on the completion thread: the
            // resolve it has to submit stays parked, so nothing lands in the queue wgpu is
            // about to check, and the frame isn't reported complete yet.
            assert!(
                completed.recv_timeout(Duration::from_millis(150)).is_err(),
                "the resolve was submitted while a surface was being configured"
            );
        });
    } else {
        renderer.submit(&gpu.queue, encoder);
    }
    // With no configure in the way (any more), the resolve is submitted and brings the GPU's times.
    assert_eq!(
        gpu.wait(&completed, Duration::from_secs(10)),
        Some(true),
        "the frame's times never came"
    );
}

#[test]
fn a_timestamp_resolve_is_not_submitted_while_a_surface_is_being_configured() {
    timed_frame_resolves(true);
}

#[test]
fn a_timestamp_resolve_is_submitted_at_once_with_no_configure_in_the_way() {
    timed_frame_resolves(false);
}

#[test]
fn completion_worker_degrades_cleanly_when_thread_spawn_fails() {
    let mut worker = CompletionWorker::from_spawn_result_for_test(Err(std::io::Error::other(
        "simulated thread exhaustion",
    )));
    let waker = worker.waker();
    worker.wake();
    waker.wake();
    worker.wait_polling();
    waker.wait_stopped();
    worker.stop();
    drop(worker);
}

#[test]
fn step_backoff_progresses_1_4_8_ms_and_resets_on_wakeup() {
    let mut state = BackoffState::default();
    assert_eq!(state, BackoffState::Fast1Ms);
    assert_eq!(
        step_backoff(&mut state, BackoffEvent::BusyPoll),
        BackoffEffect::Sleep(Duration::from_millis(1))
    );
    assert_eq!(state, BackoffState::Medium4Ms);
    assert_eq!(
        step_backoff(&mut state, BackoffEvent::BusyPoll),
        BackoffEffect::Sleep(Duration::from_millis(4))
    );
    assert_eq!(state, BackoffState::Slow8Ms);
    for _ in 0..3 {
        assert_eq!(
            step_backoff(&mut state, BackoffEvent::BusyPoll),
            BackoffEffect::Sleep(Duration::from_millis(8))
        );
        assert_eq!(state, BackoffState::Slow8Ms);
    }
    assert_eq!(
        step_backoff(&mut state, BackoffEvent::Reset),
        BackoffEffect::None
    );
    assert_eq!(state, BackoffState::Fast1Ms);
    assert_eq!(
        step_backoff(&mut state, BackoffEvent::BusyPoll),
        BackoffEffect::Sleep(Duration::from_millis(1))
    );
}

#[test]
fn completion_worker_backs_off_busy_polls_rewakes_promptly_and_stops() {
    let polls = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let (fourth_tx, fourth_rx) = mpsc::channel();
    let (sixth_tx, sixth_rx) = mpsc::channel();
    let polls_for = polls.clone();
    let done_for = done.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let n = polls_for.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 4 {
            fourth_tx.send(rune_core::time::now()).ok();
        } else if n == 6 {
            sixth_tx.send(rune_core::time::now()).ok();
        }
        if done_for.load(Ordering::Acquire) {
            Ok(rune_gpu::PollStatus::QueueEmpty)
        } else {
            Ok(rune_gpu::PollStatus::Poll)
        }
    });

    let started = rune_core::time::now();
    worker.wake();
    let fourth_at = fourth_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker reaches 4th busy poll");
    assert!(fourth_at.saturating_duration_since(started) >= Duration::from_millis(10));
    worker.wake();
    sixth_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("rewake reaches 6th poll");
    done.store(true, Ordering::Release);
    worker.wake();
    drop(worker);
}

#[test]
fn completion_worker_request_exit_when_idle_stops_idle_and_drains_in_flight_poll() {
    // 1. Idle worker transitions straight to Stopped and releases its device witness on drop.
    let released_idle = Arc::new(AtomicBool::new(false));
    let witness_idle = DeviceWitness(released_idle.clone());
    let mut idle_worker = CompletionWorker::spawn_with(move || {
        let _ = &witness_idle;
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });
    assert!(
        idle_worker.request_exit_when_idle(),
        "idle worker must transition to Stopped immediately"
    );
    idle_worker.stop();
    assert!(released_idle.load(Ordering::SeqCst));

    // 2. Active worker finishes its in-flight poll, then exits on QueueEmpty instead of parking.
    let released_busy = Arc::new(AtomicBool::new(false));
    let witness_busy = DeviceWitness(released_busy.clone());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let busy_worker = CompletionWorker::spawn_with(move || {
        let _ = &witness_busy;
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });
    let waker = busy_worker.waker();
    busy_worker.wake();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered poll");
    assert!(
        !busy_worker.request_exit_when_idle(),
        "in-flight worker must defer exit until QueueEmpty"
    );
    release_tx.send(()).ok();
    waker.wait_stopped();
    assert!(busy_worker.is_stopped());
    drop(busy_worker);
    assert!(
        released_busy.load(Ordering::SeqCst),
        "in-flight worker must exit and release its device once QueueEmpty arrives"
    );
}

#[test]
fn surface_renderer_spawns_completion_lazily_and_stops_on_idle_trim_and_drop() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    assert!(
        !renderer.completion.is_spawned(),
        "SurfaceRenderer::new must not spawn a completion thread before first submit"
    );

    let surface = NativeSurface::new();
    surface.push_bytes(synthetic(16, 16, 0), 1).unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    surface.set_observer(Arc::new(move |t| {
        if t.completed_at.is_some() {
            done_tx.send(t.frame_id).ok();
        }
    }));

    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
        (16, 16),
    );
    assert!(
        !renderer.completion.is_spawned(),
        "preparing a CPU byte surface must not spawn a completion thread before submit"
    );

    let target = Offscreen::new(&gpu.device, 16, 16);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.draw(&mut pass, 0);
    }
    renderer.submit(&gpu.queue, encoder);
    assert!(
        renderer.completion.is_spawned(),
        "first submit must spawn the completion thread"
    );
    assert_eq!(
        gpu.wait(&done_rx, Duration::from_secs(10)),
        Some(1),
        "first frame completion callback must fire"
    );

    // Clear all surfaces and trim: once idle, the completion thread must exit cleanly.
    let waker = renderer.completion.waker();
    renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 16));
    renderer.trim_unused();
    waker.wait_stopped();
    assert!(
        !renderer.completion.is_spawned(),
        "trim_unused with zero live surfaces must retire the idle completion thread"
    );

    // A subsequent submit cleanly re-spawns the completion thread and joins on drop.
    surface.push_bytes(synthetic(16, 16, 1), 2).unwrap();
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
        (16, 16),
    );
    let mut encoder2 = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder2.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.draw(&mut pass, 0);
    }
    renderer.submit(&gpu.queue, encoder2);
    assert!(renderer.completion.is_spawned());
    assert_eq!(
        gpu.wait(&done_rx, Duration::from_secs(10)),
        Some(2),
        "respawned completion thread must deliver second frame completion"
    );
    drop(renderer);
}

#[test]
fn callback_wake_after_retire_when_idle_drains_rewake_then_exits() {
    let released = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let polls_for = polls.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        let n = polls_for.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 {
            entered_tx.send(()).ok();
            release_rx.recv().ok();
        }
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });

    let waker = worker.waker();
    worker.wake();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered first poll");

    // Idle retirement requested while a GPU poll is still in flight.
    assert!(!worker.request_exit_when_idle());

    // A late timestamp callback wakes the worker while retirement is pending: it must drain the
    // callback's follow-up poll WITHOUT cancelling `exit_when_idle`, then exit cleanly.
    waker.wake_for_callback();
    release_tx.send(()).ok();

    waker.wait_stopped();
    assert!(worker.is_stopped());
    drop(worker);
    assert!(
        released.load(Ordering::SeqCst),
        "worker must exit and release device after draining callback rewake"
    );
    assert_eq!(
        polls.load(Ordering::SeqCst),
        2,
        "callback rewake must still run its follow-up poll before exiting"
    );
}

#[test]
fn in_flight_retire_when_idle_detaches_fences_stop_and_rewake_cancels_exit() {
    // 1. Detaching an in-flight worker drops its JoinHandle, while stop() still waits for the
    //    in-flight poll and DeviceWitness drop via worker_tid + Signal::Stopped.
    let released = Arc::new(AtomicBool::new(false));
    let witness = DeviceWitness(released.clone());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        Ok(rune_gpu::PollStatus::Poll)
    });
    let waker = worker.waker();
    worker.wake();
    entered_rx.recv_timeout(WAIT_TIMEOUT).expect("entered poll");
    assert!(!worker.request_exit_when_idle());
    worker.detach_handle();
    assert!(!worker.has_join_handle());

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(worker);
        dropped_tx.send(()).ok();
    });
    waker.wait_stopping();
    assert!(
        dropped_rx.recv_timeout(Duration::from_millis(20)).is_err(),
        "stop() on a detached worker must still wait for the in-flight poll"
    );
    assert!(!released.load(Ordering::SeqCst));
    release_tx.send(()).ok();
    dropped_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("detached stop() finishes once poll returns");
    dropper.join().expect("dropper thread");
    assert!(
        released.load(Ordering::SeqCst),
        "DeviceWitness must drop before detached stop() returns"
    );

    // 2. Re-waking a detached worker before QueueEmpty cancels exit_when_idle cleanly.
    let released2 = Arc::new(AtomicBool::new(false));
    let witness2 = DeviceWitness(released2.clone());
    let polls = Arc::new(AtomicUsize::new(0));
    let polls_for = polls.clone();
    let (p1_tx, p1_rx) = mpsc::channel();
    let (go1_tx, go1_rx) = mpsc::channel();
    let (p2_tx, p2_rx) = mpsc::channel();
    let (p3_tx, p3_rx) = mpsc::channel();
    let mut worker2 = CompletionWorker::spawn_with(move || {
        let _ = &witness2;
        match polls_for.fetch_add(1, Ordering::SeqCst) + 1 {
            1 => {
                p1_tx.send(()).ok();
                go1_rx.recv().ok();
            }
            2 => {
                p2_tx.send(()).ok();
            }
            3 => {
                p3_tx.send(()).ok();
            }
            _ => {}
        }
        Ok(rune_gpu::PollStatus::QueueEmpty)
    });
    worker2.wake();
    p1_rx.recv_timeout(WAIT_TIMEOUT).expect("poll 1");
    assert!(!worker2.request_exit_when_idle());
    worker2.detach_handle();
    assert!(
        worker2.try_wake(),
        "re-wake before QueueEmpty must cancel pending exit"
    );
    go1_tx.send(()).ok();
    p2_rx.recv_timeout(WAIT_TIMEOUT).expect("poll 2 after re-wake");
    assert!(
        worker2.try_wake(),
        "worker must remain live after cancelled exit"
    );
    p3_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("poll 3 proves worker parked instead of exiting");
    drop(worker2);
    assert!(released2.load(Ordering::SeqCst));
}

#[test]
fn empty_frame_submit_retires_completion_without_trim_or_second_frame() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    surface.push_bytes(synthetic(16, 16, 0), 1).unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    surface.set_observer(Arc::new(move |t| {
        if t.completed_at.is_some() {
            done_tx.send(t.frame_id).ok();
        }
    }));

    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
        (16, 16),
    );
    let target = Offscreen::new(&gpu.device, 16, 16);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.draw(&mut pass, 0);
    }
    renderer.submit(&gpu.queue, encoder);
    assert_eq!(gpu.wait(&done_rx, Duration::from_secs(10)), Some(1));

    let waker = renderer.completion.waker();
    renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 16));
    let empty_enc = gpu.device.create_command_encoder(&Default::default());
    renderer.submit(&gpu.queue, empty_enc);
    waker.wait_stopped();
    assert!(
        !renderer.completion.is_spawned(),
        "empty frame submit must retire completion without trim_unused() or a second frame"
    );
}

#[test]
fn empty_frame_with_parked_resolve_drains_resolve_and_retires_completion() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let queue_arc = Arc::new(gpu.queue.clone());
    let (resolved_tx, resolved_rx) = mpsc::channel();
    let mut resolve_enc = gpu.device.create_command_encoder(&Default::default());
    resolve_enc.on_submitted_work_done(move || {
        resolved_tx.send(()).ok();
    });
    let resolve_cb = resolve_enc.finish();

    let waker = rune_gpu::configure::configuring(|| {
        renderer.resolves.park((Arc::downgrade(&queue_arc), resolve_cb));
        renderer.completion.wake();
        renderer.completion.wait_polling();
        let waker = renderer.completion.waker();
        renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 16));
        let empty_enc = gpu.device.create_command_encoder(&Default::default());
        renderer.submit(&gpu.queue, empty_enc);
        assert!(!renderer.resolves.is_empty(), "resolve stays parked during configure");
        assert!(renderer.completion.is_spawned(), "worker stays live until resolve drains");
        waker
    });

    assert_eq!(gpu.wait(&resolved_rx, Duration::from_secs(10)), Some(()));
    waker.wait_stopped();
    assert!(renderer.resolves.is_empty());
    assert!(!renderer.completion.is_spawned());
    drop(queue_arc);
}
