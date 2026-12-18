//! A device that died while it waited for a surface (Windows' Modern Standby, a driver reset) is
//! not handed to the next one: a lost device configures nothing, and wgpu panics on the drawable
//! its surface is asked for.

#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
mod lost {
    use crate::render::prewarm::{PARKED, discard, park, take};
    use crate::render::{Gpu, Renderer};

    #[test]
    fn a_parked_device_that_died_is_not_handed_to_the_next_surface() {
        let _prewarm = crate::render::lock_prewarm_for_test();
        discard();
        let gpu = Gpu::test_noop();
        let renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
        assert!(!gpu.is_lost());
        gpu.device.destroy();
        // wgpu loses a destroyed device once its queues drain, when the device next maintains itself.
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
        assert!(gpu.is_lost(), "the device's lost callback marks it");
        park(gpu, renderer, PARKED);
        assert!(take().is_none(), "a lost device waits for no surface");
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod warm_renderer {
    use crate::render::{Gpu, Renderer};

    #[test]
    fn warm_renderer_transfers_across_threads_and_rejects_surfaces() {
        let Some(gpu) = Gpu::test_headless_or_noop() else { return };
        let device = gpu.device.clone();
        let warm = std::thread::spawn(move || Renderer::new_warm(&device, rune_gpu::TextureFormat::Bgra8Unorm))
            .join()
            .expect("warm thread");
        let renderer = Renderer::from_warm(warm);
        assert_eq!(renderer.format(), rune_gpu::TextureFormat::Bgra8Unorm);

        #[cfg(not(target_os = "macos"))]
        {
            let warm = renderer.into_warm().expect("new renderer has no native surface renderer");
            #[cfg_attr(not(feature = "native-surface"), allow(unused_mut))]
            let mut renderer = std::thread::spawn(move || Renderer::from_warm(warm)).join().expect("attach thread");
            #[cfg(feature = "native-surface")]
            {
                use crate::native_surface::{ByteFrame, ColorInfo, Format, ImageFilter, NativeSurface, SurfaceDraw, SurfaceFit, SurfacePlace};
                let surface = NativeSurface::new();
                let draw = SurfaceDraw {
                    surface: surface.clone(), fit: SurfaceFit::Fill, place: SurfacePlace::CENTRED,
                    filter: ImageFilter::Linear, before_instance: 0, rect: [0.0, 0.0, 16.0, 16.0],
                    radii: [0.0; 4], clip: crate::render::NO_CLIP, fade: [0; 4], opacity: 1.0,
                };
                renderer.prepare_surfaces(&gpu.device, &gpu.queue, std::slice::from_ref(&draw), (16, 16));
                surface
                    .push_bytes(
                        ByteFrame::new(1, 1, Format::Bgra, ColorInfo::default(), [vec![255; 4], Vec::new()]),
                        1,
                    )
                    .unwrap();
                renderer.prepare_surfaces(&gpu.device, &gpu.queue, &[draw], (16, 16));
                assert!(renderer.into_warm().is_none(), "renderer with native surfaces must not convert to WarmRenderer");
                let mut direct = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                assert!(direct.surface_texture(&gpu.device, &gpu.queue, &NativeSurface::new()).unwrap().is_none());
                assert!(direct.into_warm().is_none(), "renderer with surface_importer must not convert to WarmRenderer");
            }
            #[cfg(not(feature = "native-surface"))]
            assert!(renderer.into_warm().is_some(), "renderer without media stays convertible to WarmRenderer");
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod shutdown_machine {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use crate::render::warm_machine::{
        Clock, Effect, Event, SHUTDOWN_TIMEOUT, ShutdownOutcome, State, SystemClock, WarmSlot, step,
    };
    use crate::time::Instant;

    struct FakeClock(Mutex<Instant>);
    impl FakeClock {
        fn new(at: Instant) -> Self { Self(Mutex::new(at)) }
        fn advance(&self, by: Duration) { *self.0.lock().unwrap() += by; }
    }
    impl Clock for FakeClock {
        fn now(&self) -> Instant { *self.0.lock().unwrap() }
    }

    #[test]
    fn state_machine_table_covers_all_five_states_with_injected_clock() {
        let t0 = crate::time::now();
        let t1 = t0 + Duration::from_secs(1);
        let t2 = t0 + Duration::from_secs(2);
        let t20 = t0 + Duration::from_secs(20);
        let t30 = t0 + Duration::from_secs(30);
        let t40 = t0 + Duration::from_secs(40);
        let s30 = Duration::from_secs(30);
        let s40 = Duration::from_secs(40);

        let cases: [(&str, State, Event, State, Vec<Effect>); 31] = [
            (
                "not started -> running on start",
                State::NotStarted { draining: 0 },
                Event::Start { linger: s30, now: t0 },
                State::Running { linger: s30, discarded: false, workers: 1 },
                vec![Effect::SpawnWorker],
            ),
            (
                "running extends linger duration without respawning",
                State::Running { linger: s30, discarded: false, workers: 1 },
                Event::Start { linger: s40, now: t1 },
                State::Running { linger: s40, discarded: false, workers: 1 },
                vec![],
            ),
            (
                "running does not shorten linger duration",
                State::Running { linger: s40, discarded: false, workers: 1 },
                Event::Start { linger: s30, now: t1 },
                State::Running { linger: s40, discarded: false, workers: 1 },
                vec![],
            ),
            (
                "discard while running marks discarded without dropping yet",
                State::Running { linger: s30, discarded: false, workers: 1 },
                Event::Discard,
                State::Running { linger: s30, discarded: true, workers: 1 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "start while discarded keeps discarded sticky",
                State::Running { linger: s30, discarded: true, workers: 1 },
                Event::Start { linger: s40, now: t1 },
                State::Running { linger: s30, discarded: true, workers: 1 },
                vec![],
            ),
            (
                "parked extends deadline from now + linger",
                State::Parked { until: t30, workers: 1 },
                Event::Start { linger: s30, now: t20 },
                State::Parked { until: t20 + s30, workers: 1 },
                vec![],
            ),
            (
                "build finished ok parks with linger measured from completion",
                State::Running { linger: s30, discarded: false, workers: 1 },
                Event::BuildFinished { ok: true, now: t40 },
                State::Parked { until: t40 + s30, workers: 1 },
                vec![Effect::StorePayload, Effect::NotifyWaiters],
            ),
            (
                "build finished after explicit discard -> drops payload",
                State::Running { linger: s30, discarded: true, workers: 1 },
                Event::BuildFinished { ok: true, now: t2 },
                State::NotStarted { draining: 1 },
                vec![Effect::DropPayload, Effect::NotifyWaiters],
            ),
            (
                "build finished error -> drops payload",
                State::Running { linger: s30, discarded: false, workers: 1 },
                Event::BuildFinished { ok: false, now: t40 },
                State::NotStarted { draining: 1 },
                vec![Effect::DropPayload, Effect::NotifyWaiters],
            ),
            (
                "parked -> running during warm frame",
                State::Parked { until: t30, workers: 2 },
                Event::BeginWarmFrame { linger: s30 },
                State::Running { linger: s30, discarded: false, workers: 2 },
                vec![Effect::TakePayload, Effect::NotifyWaiters],
            ),
            (
                "finish warm frame ok past initial linger -> re-parks from completion and notifies done",
                State::Running { linger: s30, discarded: false, workers: 1 },
                Event::FinishWarmFrame { ok: true, now: t40 },
                State::Parked { until: t40 + s30, workers: 1 },
                vec![Effect::StorePayload, Effect::NotifyWaiters, Effect::NotifyDone],
            ),
            (
                "finish warm frame after discard -> drops payload and notifies done",
                State::Running { linger: s30, discarded: true, workers: 1 },
                Event::FinishWarmFrame { ok: true, now: t2 },
                State::NotStarted { draining: 1 },
                vec![Effect::DropPayload, Effect::NotifyWaiters, Effect::NotifyDone],
            ),
            (
                "finish warm frame error -> drops payload and notifies done",
                State::Running { linger: s30, discarded: false, workers: 1 },
                Event::FinishWarmFrame { ok: false, now: t2 },
                State::NotStarted { draining: 1 },
                vec![Effect::DropPayload, Effect::NotifyWaiters, Effect::NotifyDone],
            ),
            (
                "finish warm frame while cancelled -> drops payload and skips done",
                State::Cancelled { deadline: Some(t2), workers: 1 },
                Event::FinishWarmFrame { ok: true, now: t1 },
                State::Cancelled { deadline: Some(t2), workers: 1 },
                vec![Effect::DropPayload],
            ),
            (
                "take from parked claims payload",
                State::Parked { until: t30, workers: 1 },
                Event::Take,
                State::NotStarted { draining: 1 },
                vec![Effect::TakePayload, Effect::NotifyWaiters],
            ),
            (
                "parked tick past deadline expires and drops payload",
                State::Parked { until: t30, workers: 1 },
                Event::Tick { now: t30 },
                State::NotStarted { draining: 1 },
                vec![Effect::DropPayload, Effect::NotifyWaiters],
            ),
            (
                "shutdown when idle with zero workers -> done immediately",
                State::NotStarted { draining: 0 },
                Event::Shutdown { deadline: t2 },
                State::Done { timed_out_workers: 0 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "early cancel while idle with zero workers -> done immediately",
                State::NotStarted { draining: 0 },
                Event::Cancel,
                State::Done { timed_out_workers: 0 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "early cancel while running -> cancelled with no bound yet",
                State::Running { linger: s30, discarded: false, workers: 2 },
                Event::Cancel,
                State::Cancelled { deadline: None, workers: 2 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "early cancel while parked -> drops payload with no bound yet",
                State::Parked { until: t30, workers: 1 },
                Event::Cancel,
                State::Cancelled { deadline: None, workers: 1 },
                vec![Effect::DropPayload, Effect::NotifyWaiters],
            ),
            (
                "tick while early-cancelled (no deadline yet) does not time out",
                State::Cancelled { deadline: None, workers: 1 },
                Event::Tick { now: t40 },
                State::Cancelled { deadline: None, workers: 1 },
                vec![],
            ),
            (
                "shutdown installs bound on early-cancelled state",
                State::Cancelled { deadline: None, workers: 1 },
                Event::Shutdown { deadline: t30 },
                State::Cancelled { deadline: Some(t30), workers: 1 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "shutdown when idle with draining worker -> cancelled",
                State::NotStarted { draining: 1 },
                Event::Shutdown { deadline: t2 },
                State::Cancelled { deadline: Some(t2), workers: 1 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "shutdown while running -> cancelled waiting on workers",
                State::Running { linger: s30, discarded: false, workers: 2 },
                Event::Shutdown { deadline: t2 },
                State::Cancelled { deadline: Some(t2), workers: 2 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "shutdown while parked -> drops payload and cancels worker",
                State::Parked { until: t30, workers: 1 },
                Event::Shutdown { deadline: t2 },
                State::Cancelled { deadline: Some(t2), workers: 1 },
                vec![Effect::DropPayload, Effect::NotifyWaiters],
            ),
            (
                "worker exit in cancelled decrements count",
                State::Cancelled { deadline: Some(t2), workers: 2 },
                Event::WorkerExited,
                State::Cancelled { deadline: Some(t2), workers: 1 },
                vec![],
            ),
            (
                "last worker exit in cancelled -> done drained",
                State::Cancelled { deadline: Some(t2), workers: 1 },
                Event::WorkerExited,
                State::Done { timed_out_workers: 0 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "shutdown bound expires with wedged worker -> done timed out",
                State::Cancelled { deadline: Some(t2), workers: 1 },
                Event::Tick { now: t2 },
                State::Done { timed_out_workers: 1 },
                vec![Effect::NotifyWaiters],
            ),
            (
                "start rejected while cancelled",
                State::Cancelled { deadline: Some(t2), workers: 1 },
                Event::Start { linger: s30, now: t0 },
                State::Cancelled { deadline: Some(t2), workers: 1 },
                vec![],
            ),
            (
                "attach worker rejected while done",
                State::Done { timed_out_workers: 0 },
                Event::AttachWorker,
                State::Done { timed_out_workers: 0 },
                vec![],
            ),
            (
                "reopen cleanly drained slot -> not started",
                State::Done { timed_out_workers: 0 },
                Event::Reopen,
                State::NotStarted { draining: 0 },
                vec![],
            ),
        ];

        for (name, initial, event, expected_state, expected_fx) in cases {
            let mut state = initial;
            let fx: Vec<Effect> = step(&mut state, event).into_iter().collect();
            assert_eq!(state, expected_state, "state mismatch in case: {name}");
            assert_eq!(fx, expected_fx, "effects mismatch in case: {name}");
        }

        // Verify FakeClock drives WarmSlot::discard / shutdown with zero wall-clock wait.
        let clock = Arc::new(FakeClock::new(t0));
        struct SharedClock(Arc<FakeClock>);
        impl Clock for SharedClock {
            fn now(&self) -> Instant { self.0.now() }
        }
        let slot = WarmSlot::<u32, SharedClock>::new(SharedClock(Arc::clone(&clock)));
        assert_eq!(slot.shutdown(Duration::from_secs(2)), ShutdownOutcome::Drained);
        assert_eq!(slot.state(), State::Done { timed_out_workers: 0 });
        clock.advance(Duration::from_secs(5));
        slot.reopen();
        assert_eq!(slot.state(), State::NotStarted { draining: 0 });
    }

    struct Gate {
        state: Mutex<(bool, bool)>, // (entered, released)
        cv: Condvar,
    }
    impl Gate {
        fn new() -> Arc<Self> {
            Arc::new(Self { state: Mutex::new((false, false)), cv: Condvar::new() })
        }
        fn enter_and_wait(&self) {
            let mut s = self.state.lock().unwrap();
            s.0 = true;
            self.cv.notify_all();
            while !s.1 {
                s = self.cv.wait(s).unwrap();
            }
        }
        fn wait_entered(&self) {
            let mut s = self.state.lock().unwrap();
            while !s.0 {
                s = self.cv.wait(s).unwrap();
            }
        }
        fn release(&self) {
            let mut s = self.state.lock().unwrap();
            s.1 = true;
            self.cv.notify_all();
        }
    }

    #[test]
    fn shutdown_waits_for_blocking_warm_job_skips_callbacks_and_leaves_zero_threads() {
        let slot = Arc::new(WarmSlot::<u32, SystemClock>::new(SystemClock));
        let gate = Gate::new();
        let gate_worker = Arc::clone(&gate);
        let frame_called = Arc::new(AtomicBool::new(false));
        let done_called = Arc::new(AtomicBool::new(false));
        let frame_flag = Arc::clone(&frame_called);
        let done_flag = Arc::clone(&done_called);

        WarmSlot::warm_then(
            Arc::clone(&slot),
            Duration::from_secs(30),
            move || {
                gate_worker.enter_and_wait();
                Some(42u32)
            },
            move |v| {
                frame_flag.store(true, Ordering::SeqCst);
                Some(v)
            },
            move || {
                done_flag.store(true, Ordering::SeqCst);
            },
        )
        .expect("spawn warm_then");

        gate.wait_entered();
        assert!(slot.live_workers() >= 1, "warm-up worker must be tracked as live");

        // Start shutdown on another thread and confirm it enters Cancelled and does NOT return
        // while the job is blocked.
        let shutdown_done = Arc::new(AtomicBool::new(false));
        let shutdown_done_bg = Arc::clone(&shutdown_done);
        let slot_bg = Arc::clone(&slot);
        let join = std::thread::spawn(move || {
            let out = slot_bg.shutdown(Duration::from_secs(10));
            shutdown_done_bg.store(true, Ordering::SeqCst);
            out
        });

        let stopped = slot.wait_until_stopped();
        assert!(
            matches!(stopped, State::Cancelled { workers, .. } if workers >= 1),
            "shutdown must stay in Cancelled while warm job is blocked, got {stopped:?}",
        );
        std::thread::sleep(Duration::from_millis(20));
        assert!(!shutdown_done.load(Ordering::SeqCst), "shutdown must wait while warm job is running");

        // Release the blocked warm job; shutdown must now drain cleanly with zero live workers.
        gate.release();
        let outcome = join.join().expect("shutdown thread");
        assert_eq!(outcome, ShutdownOutcome::Drained);
        assert_eq!(slot.live_workers(), 0, "no warm-up thread may outlive drained shutdown");
        assert!(!frame_called.load(Ordering::SeqCst), "cancelled warm_then must skip frame callback");
        assert!(!done_called.load(Ordering::SeqCst), "cancelled warm_then must skip done callback");
    }

    #[test]
    fn shutdown_cancelling_during_warm_frame_skips_done_and_waits_for_exit() {
        let slot = Arc::new(WarmSlot::<u32, SystemClock>::new(SystemClock));
        let gate = Gate::new();
        let gate_frame = Arc::clone(&gate);
        let done_called = Arc::new(AtomicBool::new(false));
        let done_flag = Arc::clone(&done_called);

        WarmSlot::warm_then(
            Arc::clone(&slot),
            Duration::from_secs(30),
            || Some(7u32),
            move |v| {
                gate_frame.enter_and_wait();
                Some(v + 1)
            },
            move || {
                done_flag.store(true, Ordering::SeqCst);
            },
        )
        .expect("spawn warm_then");

        gate.wait_entered();
        let slot_bg = Arc::clone(&slot);
        let join = std::thread::spawn(move || slot_bg.shutdown(Duration::from_secs(10)));
        let stopped = slot.wait_until_stopped();
        assert!(
            matches!(stopped, State::Cancelled { workers, .. } if workers >= 1),
            "shutdown must enter Cancelled while warm frame is blocked, got {stopped:?}",
        );
        gate.release();
        assert_eq!(join.join().expect("shutdown"), ShutdownOutcome::Drained);
        assert_eq!(slot.live_workers(), 0);
        assert!(!done_called.load(Ordering::SeqCst), "done must not run after cancellation during frame");
    }

    #[test]
    fn shutdown_bounds_wait_when_driver_call_never_returns() {
        let slot = Arc::new(WarmSlot::<u32, SystemClock>::new(SystemClock));
        let gate = Gate::new();
        let gate_worker = Arc::clone(&gate);

        WarmSlot::start_warm(
            Arc::clone(&slot),
            Duration::from_secs(30),
            move || {
                gate_worker.enter_and_wait();
                Some(1u32)
            },
            None,
        );

        gate.wait_entered();
        let started = crate::time::now();
        let outcome = slot.shutdown(Duration::from_millis(60));
        assert!(started.elapsed() >= Duration::from_millis(50), "must wait up to the bound");
        assert_eq!(outcome, ShutdownOutcome::TimedOut { remaining: 1 });

        // Release the fake wedged worker so the test process leaks no thread.
        gate.release();
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
    }

    #[test]
    fn shutdown_drains_parked_linger_thread_and_drops_payload_and_normal_launch_works() {
        let drops = Arc::new(AtomicUsize::new(0));
        struct Tracked(Arc<AtomicUsize>);
        impl Drop for Tracked {
            fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
        }

        let slot = Arc::new(WarmSlot::<Tracked, SystemClock>::new(SystemClock));
        slot.park(Arc::clone(&slot), Tracked(Arc::clone(&drops)), Duration::from_secs(300));
        assert!(slot.has_ready());
        assert_eq!(slot.live_workers(), 1);

        assert_eq!(slot.shutdown(Duration::from_secs(10)), ShutdownOutcome::Drained);
        assert_eq!(slot.live_workers(), 0, "parked linger thread must exit on shutdown");
        assert_eq!(drops.load(Ordering::SeqCst), 1, "parked payload must be dropped");

        // Re-opening after a clean drain allows a subsequent launch cycle.
        slot.reopen();
        WarmSlot::start_warm(
            Arc::clone(&slot),
            Duration::from_secs(30),
            {
                let drops = Arc::clone(&drops);
                move || Some(Tracked(drops))
            },
            None,
        );
        let taken = slot.take().expect("normal launch claims warmed payload immediately");
        drop(taken);
        assert_eq!(slot.shutdown(Duration::from_secs(10)), ShutdownOutcome::Drained);
        assert_eq!(slot.live_workers(), 0);
    }

    /// A [`FakeClock`] that also says when someone has read the time since it last moved.
    struct WatchedClock {
        at: Mutex<(Instant, bool)>, // (now, read since the last advance)
        read: Condvar,
    }
    impl WatchedClock {
        fn advance(&self, by: Duration) {
            let mut at = self.at.lock().unwrap();
            *at = (at.0 + by, false);
        }
        /// Blocks until the time has been read since the last `advance`.
        fn wait_read(&self) {
            let mut at = self.at.lock().unwrap();
            while !at.1 {
                at = self.read.wait(at).unwrap();
            }
        }
    }
    impl Clock for WatchedClock {
        fn now(&self) -> Instant {
            let mut at = self.at.lock().unwrap();
            at.1 = true;
            self.read.notify_all();
            at.0
        }
    }

    /// Proves #2067 at the shutdown/exit seam with no GPU: an ordinary slow warm-up (2.5 s,
    /// e.g. parallel cold Vulkan/llvmpipe startup) must drain cleanly under `SHUTDOWN_TIMEOUT`
    /// so `orderly_exit()` chooses `ExitAction::Return` and post-`run()` code executes, instead
    /// of hitting `_exit(0)` at 2 s. The 2.5 s pass on a fake clock while `shutdown` waits:
    /// with a bound of 2.5 s or less, `shutdown` times out when it next looks at the time.
    #[test]
    fn orderly_exit_slow_warmup_beyond_two_seconds_drains_and_runs_post_run_code() {
        let clock = Arc::new(WatchedClock { at: Mutex::new((crate::time::now(), false)), read: Condvar::new() });
        let slot = Arc::new(WarmSlot::<u32, Arc<WatchedClock>>::new(Arc::clone(&clock)));
        let gate = Gate::new();
        let gate_worker = Arc::clone(&gate);
        let frame_called = Arc::new(AtomicBool::new(false));
        let done_called = Arc::new(AtomicBool::new(false));
        let frame_flag = Arc::clone(&frame_called);
        let done_flag = Arc::clone(&done_called);

        WarmSlot::warm_then(
            Arc::clone(&slot),
            Duration::from_secs(30),
            move || {
                // An ordinary slow cold Vulkan/shader-cache startup, held until the clock has
                // moved past 2 s.
                gate_worker.enter_and_wait();
                Some(42u32)
            },
            move |v| {
                frame_flag.store(true, Ordering::SeqCst);
                Some(v)
            },
            move || {
                done_flag.store(true, Ordering::SeqCst);
            },
        )
        .expect("spawn warm_then");

        gate.wait_entered();
        let shutdown = std::thread::spawn({
            let slot = Arc::clone(&slot);
            move || slot.shutdown(SHUTDOWN_TIMEOUT)
        });
        // `shutdown` holds the slot's lock from cancelling until it waits, so once the state reads
        // cancelled with a deadline it is waiting. The window thread leaves on its own once
        // cancelled; the warm-up's worker stays.
        let state = slot.wait_until_stopped();
        assert!(matches!(state, State::Cancelled { deadline: Some(_), workers } if workers >= 1), "{state:?}");
        clock.advance(Duration::from_millis(2500));
        slot.wake_waiters();
        clock.wait_read();
        // Taking the lock waits until `shutdown` has acted on that time and is waiting again.
        let state = slot.state();
        assert!(
            matches!(state, State::Cancelled { deadline: Some(_), workers } if workers >= 1),
            "2.5 s in, shutdown still waits for the slow warm-up: {state:?}"
        );
        assert!(!shutdown.is_finished(), "shutdown has not given up on the warm-up");
        gate.release();
        let outcome = shutdown.join().expect("shutdown thread");
        let action = crate::window::exit_action(outcome, false, None, false);
        let mut post_run_code_ran = false;
        if action == crate::window::ExitAction::Return {
            post_run_code_ran = true;
        }
        // Ensure the background worker finishes before asserting so no thread leaks if the test fails.
        let remaining = slot.wait_until_zero_workers(Duration::from_secs(10));
        assert_eq!(outcome, ShutdownOutcome::Drained, "2.5 s slow warm-up must not hit last-resort timeout");
        assert_eq!(action, crate::window::ExitAction::Return, "orderly_exit must return from run()");
        assert!(post_run_code_ran, "code after App::run() must execute");
        assert_eq!(remaining, 0);
        assert!(!frame_called.load(Ordering::SeqCst), "cancelled warm_then must skip frame");
        assert!(!done_called.load(Ordering::SeqCst), "cancelled warm_then must skip done");
    }

    /// Early non-blocking `cancel()` (called when `Windows::exiting` starts) tells in-flight
    /// `warm_then` to skip `frame` and `done` immediately while teardown runs, so `shutdown()`
    /// drains cleanly once `make` finishes.
    #[test]
    fn early_cancel_during_exiting_skips_follow_up_work_and_drains_before_shutdown() {
        let slot = Arc::new(WarmSlot::<u32, SystemClock>::new(SystemClock));
        let gate = Gate::new();
        let gate_worker = Arc::clone(&gate);
        let frame_called = Arc::new(AtomicBool::new(false));
        let done_called = Arc::new(AtomicBool::new(false));
        let frame_flag = Arc::clone(&frame_called);
        let done_flag = Arc::clone(&done_called);

        WarmSlot::warm_then(
            Arc::clone(&slot),
            Duration::from_secs(30),
            move || {
                gate_worker.enter_and_wait();
                Some(9u32)
            },
            move |v| {
                frame_flag.store(true, Ordering::SeqCst);
                Some(v)
            },
            move || {
                done_flag.store(true, Ordering::SeqCst);
            },
        )
        .expect("spawn warm_then");

        gate.wait_entered();
        // Non-blocking early cancel as Windows::exiting begins.
        slot.cancel();
        assert!(matches!(slot.state(), State::Cancelled { deadline: None, workers } if workers >= 1));

        // Worker finishes during exiting teardown before shutdown() is even called.
        gate.release();
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(5)), 0);
        assert_eq!(slot.state(), State::Done { timed_out_workers: 0 });
        assert_eq!(slot.shutdown(SHUTDOWN_TIMEOUT), ShutdownOutcome::Drained);
        assert!(!frame_called.load(Ordering::SeqCst), "early cancel must skip frame");
        assert!(!done_called.load(Ordering::SeqCst), "early cancel must skip done");
    }

    struct Signal(Mutex<bool>, Condvar);
    impl Signal {
        fn new() -> Arc<Self> { Arc::new(Self(Mutex::new(false), Condvar::new())) }
        fn fire(&self) { *self.0.lock().unwrap() = true; self.1.notify_all(); }
        fn wait(&self) {
            let mut done = self.0.lock().unwrap();
            while !*done { done = self.1.wait(done).unwrap(); }
        }
    }

    struct TrackedValue { id: u32, drops: Arc<AtomicUsize> }
    impl Drop for TrackedValue {
        fn drop(&mut self) { self.drops.fetch_add(1, Ordering::SeqCst); }
    }

    fn watched_slot<T: Send + 'static>(t0: Instant) -> (Arc<WatchedClock>, Arc<WarmSlot<T, Arc<WatchedClock>>>) {
        let clock = Arc::new(WatchedClock { at: Mutex::new((t0, false)), read: Condvar::new() });
        let slot = Arc::new(WarmSlot::new(Arc::clone(&clock)));
        (clock, slot)
    }

    /// Regression for #4323: a cold first build (e.g. 31.7 s on Raspberry Pi 5 V3DV) and a slow
    /// offscreen warm frame both exceeding `LINGER` (30 s) must park from completion and hand the
    /// built device to the waiting window rather than dropping it.
    #[test]
    fn slow_handover_build_and_warm_frame_past_linger_are_adopted() {
        let t0 = crate::time::now();
        let (linger, build_dur, frame_dur) = (Duration::from_secs(30), Duration::from_millis(31_700), Duration::from_secs(35));
        let (clock, slot) = watched_slot::<TrackedValue>(t0);
        let (make_gate, frame_gate, done_sig) = (Gate::new(), Gate::new(), Signal::new());
        let (drops, frame_saw, ready_at_done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));

        let (mg, dp, fg, fs, sl, rd, ds) = (
            Arc::clone(&make_gate), Arc::clone(&drops), Arc::clone(&frame_gate),
            Arc::clone(&frame_saw), Arc::clone(&slot), Arc::clone(&ready_at_done), Arc::clone(&done_sig),
        );
        WarmSlot::warm_then(
            Arc::clone(&slot),
            linger,
            move || { mg.enter_and_wait(); Some(TrackedValue { id: 42, drops: dp }) },
            move |mut v| { fs.store(v.id as usize, Ordering::SeqCst); fg.enter_and_wait(); v.id = 43; Some(v) },
            move || { rd.store(sl.has_ready(), Ordering::SeqCst); ds.fire(); },
        ).expect("spawn warm_then");

        make_gate.wait_entered();
        clock.advance(build_dur);
        make_gate.release();

        frame_gate.wait_entered();
        assert_eq!(frame_saw.load(Ordering::SeqCst), 42, "slow build must feed warm frame");
        assert_eq!(drops.load(Ordering::SeqCst), 0, "built device must not be dropped past LINGER");
        clock.advance(frame_dur);
        frame_gate.release();

        done_sig.wait();
        assert!(ready_at_done.load(Ordering::SeqCst), "warm_gpu_made must be true on slow handover");
        let expected_until = t0 + build_dur + frame_dur + linger;
        assert!(
            matches!(slot.state(), State::Parked { until, .. } if until == expected_until),
            "linger deadline must start from warm-frame completion, got {:?}",
            slot.state(),
        );
        let taken = slot.take().expect("waiting window must adopt the slow-built device");
        assert_eq!(taken.id, 43);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(taken);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
    }

    /// When a window closes mid-build without exiting the app (so nobody calls `take()`), the
    /// finished device stays parked for a full `LINGER` after completion and then drops cleanly.
    #[test]
    fn slow_handover_unclaimed_after_window_close_expires_after_linger_from_completion() {
        let t0 = crate::time::now();
        let linger = Duration::from_secs(30);
        let (clock, slot) = watched_slot::<TrackedValue>(t0);
        let (make_gate, frame_gate, done_sig) = (Gate::new(), Gate::new(), Signal::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let (mg, dp, fg, ds) = (Arc::clone(&make_gate), Arc::clone(&drops), Arc::clone(&frame_gate), Arc::clone(&done_sig));

        WarmSlot::warm_then(
            Arc::clone(&slot),
            linger,
            move || { mg.enter_and_wait(); Some(TrackedValue { id: 1, drops: dp }) },
            move |v| { fg.enter_and_wait(); Some(v) },
            move || ds.fire(),
        ).expect("spawn warm_then");

        make_gate.wait_entered();
        clock.advance(Duration::from_millis(31_700));
        make_gate.release();

        frame_gate.wait_entered();
        clock.advance(Duration::from_millis(300));
        frame_gate.release();

        done_sig.wait();
        // Just before LINGER elapses after completion (29.9 s): device is still parked.
        clock.advance(linger - Duration::from_millis(100));
        slot.wake_waiters();
        clock.wait_read();
        assert!(slot.has_ready(), "unclaimed device must stay parked until LINGER after completion");
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        // At LINGER after completion (30.0 s): unclaimed device expires and worker exits.
        clock.advance(Duration::from_millis(100));
        slot.wake_waiters();
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
        assert!(!slot.has_ready());
        assert_eq!(drops.load(Ordering::SeqCst), 1, "expired unclaimed device must be dropped");
        assert_eq!(slot.state(), State::NotStarted { draining: 0 });
    }

    /// Cancelling warm-up during a slow build past `LINGER` (e.g. window/app teardown) skips
    /// `frame` and `done`, drops the late payload immediately, and drains with zero workers.
    #[test]
    fn slow_handover_cancelled_mid_build_past_linger_tears_down_and_drops_payload() {
        let (clock, slot) = watched_slot::<TrackedValue>(crate::time::now());
        let make_gate = Gate::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let (frame_called, done_called) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (mg, dp, fc, dc) = (Arc::clone(&make_gate), Arc::clone(&drops), Arc::clone(&frame_called), Arc::clone(&done_called));

        WarmSlot::warm_then(
            Arc::clone(&slot),
            Duration::from_secs(30),
            move || { mg.enter_and_wait(); Some(TrackedValue { id: 7, drops: dp }) },
            move |v| { fc.store(true, Ordering::SeqCst); Some(v) },
            move || dc.store(true, Ordering::SeqCst),
        ).expect("spawn warm_then");

        make_gate.wait_entered();
        clock.advance(Duration::from_secs(35));
        slot.cancel();
        make_gate.release();

        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1, "cancelled slow build must drop its payload");
        assert!(!frame_called.load(Ordering::SeqCst), "cancelled handover must skip warm frame");
        assert!(!done_called.load(Ordering::SeqCst), "cancelled handover must skip done wake");
        assert!(!slot.has_ready());
        assert_eq!(slot.shutdown(SHUTDOWN_TIMEOUT), ShutdownOutcome::Drained);
    }

    /// A genuine device creation failure (`make() -> None`) after `LINGER` still wakes `done()`
    /// with an empty slot so the window falls back to CPU rendering and schedules a retry.
    #[test]
    fn slow_handover_make_error_past_linger_notifies_fallback_without_device() {
        let (clock, slot) = watched_slot::<u32>(crate::time::now());
        let (make_gate, done_sig) = (Gate::new(), Signal::new());
        let (frame_called, ready_at_done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(true)));
        let (mg, fc, sl, rd, ds) = (Arc::clone(&make_gate), Arc::clone(&frame_called), Arc::clone(&slot), Arc::clone(&ready_at_done), Arc::clone(&done_sig));

        WarmSlot::warm_then(
            Arc::clone(&slot),
            Duration::from_secs(30),
            move || { mg.enter_and_wait(); None },
            move |v| { fc.store(true, Ordering::SeqCst); Some(v) },
            move || { rd.store(sl.has_ready(), Ordering::SeqCst); ds.fire(); },
        ).expect("spawn warm_then");

        make_gate.wait_entered();
        clock.advance(Duration::from_secs(35));
        make_gate.release();

        done_sig.wait();
        assert!(!frame_called.load(Ordering::SeqCst), "failed build must skip warm frame");
        assert!(!ready_at_done.load(Ordering::SeqCst), "failed build must leave slot empty");
        assert!(!slot.has_ready());
        assert!(slot.take().is_none());
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
    }

    /// An explicit `discard()` mid-build (policy change or launch `discard_prewarm`) drops the
    /// stale build on completion even if a speculative `start_warm` arrives, while `warm_then`
    /// waits for the discarded build to drain and runs its fresh build cleanly.
    #[test]
    fn handover_waits_for_discarded_build_and_runs_fresh_build() {
        let linger = Duration::from_secs(30);
        let (clock, slot) = watched_slot::<TrackedValue>(crate::time::now());
        let (old_gate, new_gate, done_sig) = (Gate::new(), Gate::new(), Signal::new());
        let (old_drops, new_drops, frame_saw) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));

        let (og, od) = (Arc::clone(&old_gate), Arc::clone(&old_drops));
        WarmSlot::start_warm(
            Arc::clone(&slot),
            linger,
            move || { og.enter_and_wait(); Some(TrackedValue { id: 1, drops: od }) },
            None,
        );
        old_gate.wait_entered();

        slot.discard();
        assert_eq!(slot.state(), State::Running { linger, discarded: true, workers: 1 });

        // Speculative start_warm must not revive the discarded build or spawn a second builder.
        WarmSlot::start_warm(
            Arc::clone(&slot),
            Duration::from_secs(60),
            || panic!("must not spawn while discarded build is draining"),
            None,
        );
        assert_eq!(slot.state(), State::Running { linger, discarded: true, workers: 1 });

        let (ng, nd, fs, ds) = (Arc::clone(&new_gate), Arc::clone(&new_drops), Arc::clone(&frame_saw), Arc::clone(&done_sig));
        WarmSlot::warm_then(
            Arc::clone(&slot),
            linger,
            move || { ng.enter_and_wait(); Some(TrackedValue { id: 99, drops: nd }) },
            move |v| { fs.store(v.id as usize, Ordering::SeqCst); Some(v) },
            move || ds.fire(),
        ).expect("spawn warm_then");

        old_gate.release();
        new_gate.wait_entered();
        clock.advance(Duration::from_secs(35));
        new_gate.release();

        done_sig.wait();
        assert_eq!(frame_saw.load(Ordering::SeqCst), 99, "stale discarded device must never be reused");
        let taken = slot.take().expect("fresh slow build must be adopted");
        assert_eq!(taken.id, 99);
        assert_eq!(new_drops.load(Ordering::SeqCst), 0);
        drop(taken);
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
        assert_eq!(old_drops.load(Ordering::SeqCst), 1, "discarded build payload must be dropped");
        assert_eq!(new_drops.load(Ordering::SeqCst), 1);
    }

    /// An already-parked overlay device with a longer TTL (`PARKED = 5 min`) keeps at least its
    /// remaining TTL when `warm_then` runs with a shorter `LINGER`.
    #[test]
    fn handover_warm_frame_preserves_longer_parked_ttl() {
        let t0 = crate::time::now();
        let parked_ttl = Duration::from_secs(300);
        let (clock, slot) = watched_slot::<u32>(t0);
        let done_sig = Signal::new();

        slot.park(Arc::clone(&slot), 55, parked_ttl);
        clock.advance(Duration::from_secs(10));
        let ds = Arc::clone(&done_sig);
        WarmSlot::warm_then(
            Arc::clone(&slot),
            Duration::from_secs(30),
            || panic!("must reuse parked device"),
            Some,
            move || ds.fire(),
        ).expect("spawn warm_then");

        done_sig.wait();
        assert!(
            matches!(slot.state(), State::Parked { until, .. } if until == t0 + parked_ttl),
            "remaining parked TTL must not shrink, got {:?}",
            slot.state(),
        );
        assert_eq!(slot.take(), Some(55));
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
    }

    /// A worker panic inside `make()` must transition `Running -> NotStarted` and wake `take()`
    /// cleanly without deadlocking, and `start_warm_outcome` preserves `NoHardwareAdapter`.
    #[test]
    fn worker_panic_unwinds_cleanly_and_start_warm_outcome_preserves_no_hardware_adapter() {
        let t0 = crate::time::now();
        let (_clock, slot) = watched_slot::<u32>(t0);
        let started = Signal::new();
        let started_w = Arc::clone(&started);
        WarmSlot::start_warm_outcome(Arc::clone(&slot), Duration::from_secs(30), true, move || {
            started_w.fire();
            panic!("simulated driver panic during prewarm");
        });
        started.wait();
        assert_eq!(slot.take(), None, "take() must wake and return None after worker panic");
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
        assert!(matches!(slot.state(), State::NotStarted { draining: 0 }));

        // Hardware-only prewarm reporting NoHardwareAdapter leaves slot clean for software retry.
        let (_clock2, slot2) = watched_slot::<u32>(t0);
        let done_hw = Signal::new();
        let done_hw_w = Arc::clone(&done_hw);
        let hw_outcome = Arc::new(std::sync::Mutex::new(None));
        let hw_outcome_w = Arc::clone(&hw_outcome);
        WarmSlot::start_warm_outcome(Arc::clone(&slot2), Duration::from_secs(30), true, || {
            crate::render::warm_machine::BuildOutcome::NoHardwareAdapter
        });
        WarmSlot::warm_then_checked(
            Arc::clone(&slot2),
            Duration::from_secs(30),
            true,
            || crate::render::warm_machine::BuildOutcome::NoHardwareAdapter,
            Some,
            move |outcome| {
                *hw_outcome_w.lock().unwrap() = Some(outcome);
                done_hw_w.fire();
            },
        )
        .expect("spawn hardware_only warm_then_checked");
        done_hw.wait();
        assert_eq!(
            *hw_outcome.lock().unwrap(),
            Some(crate::render::warm_machine::WarmOutcome::NoHardwareAdapter),
        );
        assert_eq!(slot2.wait_until_zero_workers(Duration::from_secs(10)), 0);
    }
}
