use super::{
    CompletionWorker, VULKAN_WAIT_TIMEOUT, completion_poll_type, supports_blocking_completion_wait,
};
use rune_gpu::health::PollFailed;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const TEST_TIMEOUT: Duration = Duration::from_secs(30);

struct DeviceWitness(Arc<AtomicBool>);

impl Drop for DeviceWitness {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn completion_poll_type_waits_on_vulkan_unless_resolves_are_parked() {
    match completion_poll_type(true, true) {
        rune_gpu::PollType::Wait {
            submission_index: None,
            timeout: Some(timeout),
        } => assert_eq!(timeout, VULKAN_WAIT_TIMEOUT),
        other => panic!("expected blocking Wait with VULKAN_WAIT_TIMEOUT, got {other:?}"),
    }
    assert!(matches!(
        completion_poll_type(true, false),
        rune_gpu::PollType::Poll
    ));
    assert!(matches!(
        completion_poll_type(false, true),
        rune_gpu::PollType::Poll
    ));
    assert!(matches!(
        completion_poll_type(false, false),
        rune_gpu::PollType::Poll
    ));
}

#[test]
fn blocking_wait_matches_device_backend() {
    if let Some(gpu) = crate::native_surface::gpu_tests::Gpu::headless_wgpu() {
        let expect_blocking = cfg!(any(target_os = "linux", target_os = "android"))
            && gpu.adapter.get_info().backend == rune_gpu::Backend::Vulkan;
        assert_eq!(
            supports_blocking_completion_wait(&gpu.device),
            expect_blocking
        );
    }

    // Under `test-gpu-noop`, `NoopDevice` reports `Backend::Noop` (`try_raw_vk_device() == None`)
    // and must stay on non-blocking `PollType::Poll` so `CompletionWorker::spawn` reaches
    // `QueueEmpty` cleanly instead of looping on `NoopDevice::poll`'s `WaitSucceeded`.
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::NOOP;
    desc.backend_options.noop.enable = true;
    let instance = rune_gpu::Instance::new(desc);
    if let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
    ) && let Ok((device, _queue)) = rune_core::task::block_on(
        adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
    ) {
        assert!(!supports_blocking_completion_wait(&device));
        let worker = CompletionWorker::spawn(device, Arc::new(super::Parked::default()));
        worker.wake();
        worker.wait_polling();
        drop(worker);
    }
}

#[test]
fn wait_succeeded_re_waits_immediately_without_backoff_sleep() {
    // 30 consecutive `WaitSucceeded` results would sleep 1 + 4 + 28 * 8 = 229 ms if treated
    // like non-blocking `PollStatus::Poll`; with immediate re-wait they finish in < 1 ms.
    const WAIT_STEPS: usize = 30;
    let polls = Arc::new(AtomicUsize::new(0));
    let (done_tx, done_rx) = mpsc::channel();
    let polls_for = polls.clone();
    let worker = CompletionWorker::spawn_with(move || {
        let n = polls_for.fetch_add(1, Ordering::SeqCst) + 1;
        if n <= WAIT_STEPS {
            Ok(rune_gpu::PollStatus::WaitSucceeded)
        } else {
            done_tx.send(rune_core::time::now()).ok();
            Ok(rune_gpu::PollStatus::QueueEmpty)
        }
    });

    let started = rune_core::time::now();
    worker.wake();
    let finished = done_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("worker drained all WaitSucceeded steps");
    let elapsed = finished.saturating_duration_since(started);
    assert!(
        elapsed < Duration::from_millis(100),
        "WaitSucceeded must re-wait immediately without 1/4/8 ms backoff sleep (took {elapsed:?})"
    );
    assert_eq!(polls.load(Ordering::SeqCst), WAIT_STEPS + 1);
    drop(worker);
}

#[test]
fn wait_timeout_keeps_waiting_while_live_and_exits_cleanly_on_stop() {
    let released = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let (second_entered_tx, second_entered_rx) = mpsc::channel();
    let (release_second_tx, release_second_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let polls_for = polls.clone();

    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        match polls_for.fetch_add(1, Ordering::SeqCst) + 1 {
            1 => Err(PollFailed::Wait(rune_gpu::PollError::Timeout)),
            2 => {
                second_entered_tx.send(()).ok();
                release_second_rx.recv().ok();
                Err(PollFailed::Wait(rune_gpu::PollError::Timeout))
            }
            _ => Ok(rune_gpu::PollStatus::QueueEmpty),
        }
    });

    let waker = worker.waker();
    worker.wake();
    second_entered_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("first Timeout while live must retry instead of stopping the worker");

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(worker);
        dropped_tx.send(()).ok();
    });

    waker.wait_stopping();
    assert!(
        dropped_rx.recv_timeout(Duration::from_millis(20)).is_err(),
        "drop must wait for the in-flight timed wait to return"
    );
    release_second_tx.send(()).ok();
    dropped_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("drop finishes once timed wait returns");
    dropper.join().expect("dropper thread");

    assert!(
        released.load(Ordering::SeqCst),
        "device witness must drop before stop returns"
    );
    assert_eq!(
        polls.load(Ordering::SeqCst),
        2,
        "worker must exit after Timeout when stop was requested"
    );
}

#[test]
fn wait_succeeded_honors_stop_requested_without_polling_again() {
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
        Ok(rune_gpu::PollStatus::WaitSucceeded)
    });

    let waker = worker.waker();
    worker.wake();
    entered_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("worker entered wait");

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(worker);
        dropped_tx.send(()).ok();
    });
    waker.wait_stopping();
    release_tx.send(()).ok();
    dropped_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("drop finishes once wait returns");
    dropper.join().expect("dropper thread");

    assert!(released.load(Ordering::SeqCst));
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[test]
fn non_timeout_wait_error_stops_worker_and_releases_device() {
    let released = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let witness = DeviceWitness(released.clone());
    let polls_for = polls.clone();

    let worker = CompletionWorker::spawn_with(move || {
        let _ = &witness;
        polls_for.fetch_add(1, Ordering::SeqCst);
        Err(PollFailed::Wait(rune_gpu::PollError::WrongSubmissionIndex(
            2, 1,
        )))
    });

    let waker = worker.waker();
    worker.wake();
    waker.wait_stopped();
    drop(worker);

    assert!(released.load(Ordering::SeqCst));
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}
