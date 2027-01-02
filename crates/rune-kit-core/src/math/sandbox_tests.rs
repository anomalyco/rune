use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::*;

#[test]
fn idle_state_machine_releases_instance_at_2s_and_hibernates_at_30s() {
    let policy = IdlePolicy::DEFAULT;
    let mut state = IdleState::InstanceWarm;

    // 2 s quiet: release guest linear memory and wait remaining 28 s.
    let fx = step_idle(&mut state, IdleEvent::Timeout, policy);
    assert_eq!(state, IdleState::ModuleWarm);
    assert_eq!(
        fx,
        Effects::two(
            IdleEffect::ReleaseInstance,
            IdleEffect::Wait(Duration::from_secs(28)),
        )
    );

    // Job arrives while ModuleWarm: returns to InstanceWarm and resets 2 s wait.
    let fx = step_idle(&mut state, IdleEvent::JobHandled, policy);
    assert_eq!(state, IdleState::InstanceWarm);
    assert_eq!(fx, Effects::one(IdleEffect::Wait(Duration::from_secs(2))));

    // Full 2 s + 28 s quiet: enters TryHibernate, commits to Stopped.
    assert_eq!(
        step_idle(&mut state, IdleEvent::Timeout, policy),
        Effects::two(
            IdleEffect::ReleaseInstance,
            IdleEffect::Wait(Duration::from_secs(28)),
        )
    );
    assert_eq!(state, IdleState::ModuleWarm);
    let fx = step_idle(&mut state, IdleEvent::Timeout, policy);
    assert_eq!(state, IdleState::ModuleWarm);
    assert_eq!(fx, Effects::one(IdleEffect::TryHibernate));
    let fx = step_idle(&mut state, IdleEvent::HibernateCommitted, policy);
    assert_eq!(state, IdleState::Stopped);
    assert_eq!(fx, Effects::none());
    // Further events in Stopped are no-ops.
    assert_eq!(
        step_idle(&mut state, IdleEvent::Timeout, policy),
        Effects::none()
    );
}

#[test]
fn idle_state_machine_handles_rest_disconnect_and_short_worker_idle() {
    let policy = IdlePolicy::DEFAULT;
    let mut state = IdleState::InstanceWarm;
    assert_eq!(
        step_idle(&mut state, IdleEvent::Rest, policy),
        Effects::one(IdleEffect::TryHibernate)
    );
    // Raced job aborts hibernate and re-arms InstanceWarm.
    assert_eq!(
        step_idle(&mut state, IdleEvent::JobHandled, policy),
        Effects::one(IdleEffect::Wait(Duration::from_secs(2)))
    );
    assert_eq!(state, IdleState::InstanceWarm);

    // Disconnect transitions directly to Stopped with DropAndExit.
    assert_eq!(
        step_idle(&mut state, IdleEvent::Disconnected, policy),
        Effects::one(IdleEffect::DropAndExit)
    );
    assert_eq!(state, IdleState::Stopped);

    // When instance_idle >= worker_idle, first timeout attempts hibernate directly.
    let equal = IdlePolicy {
        instance_idle: Duration::from_millis(20),
        worker_idle: Duration::from_millis(20),
    };
    let mut s2 = IdleState::InstanceWarm;
    assert_eq!(
        step_idle(&mut s2, IdleEvent::Timeout, equal),
        Effects::one(IdleEffect::TryHibernate)
    );
}

#[test]
fn sandbox_and_font_store_report_honest_heap_gauge_bytes() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(MATH_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut sb = Sandbox::new().expect("sandbox initializes");
    let mod_bytes = sb.module_bytes();
    assert!(mod_bytes > 100_000, "module_bytes={mod_bytes}");
    assert_eq!(sb.live_bytes(), mod_bytes);
    if procwatch::gauges_enabled() {
        assert!(MATH_GAUGE.get() >= mod_bytes as i64);
    }

    let wire = sb.eval_wire("x^2 + y^2 = z^2").expect("eval_wire succeeds");
    let active_bytes = sb.live_bytes();
    assert!(
        active_bytes > mod_bytes,
        "guest linear memory must be counted: active={active_bytes} module={mod_bytes}"
    );
    if procwatch::gauges_enabled() {
        assert!(MATH_GAUGE.get() >= active_bytes as i64);
    }

    let dl = wire::decode(&wire).expect("wire decodes");
    assert!(raster::rasterize(&dl, 14.0, Color::WHITE, 2.0).is_some());
    let font_bytes = raster::font_store_bytes();
    assert!(font_bytes > 200_000, "font_bytes={font_bytes}");
    let peak_gauge = MATH_GAUGE.get();
    if procwatch::gauges_enabled() {
        assert!(peak_gauge >= (active_bytes + font_bytes) as i64);
    }

    // Releasing guest instance drops linear memory while keeping module warm.
    sb.release_instance();
    assert_eq!(sb.live_bytes(), mod_bytes);

    // Dropping Sandbox and clearing FontStore returns both leases to 0.
    drop(sb);
    raster::clear_font_store();
    assert_eq!(raster::font_store_bytes(), 0);
    if procwatch::gauges_enabled() {
        let released_bytes = (active_bytes + font_bytes) as i64;
        assert!(
            MATH_GAUGE.get() <= peak_gauge - released_bytes + 65_536,
            "MATH_GAUGE did not drop after sandbox+font teardown: peak={peak_gauge} now={} released={released_bytes}",
            MATH_GAUGE.get()
        );
    }

    // FontStore reloads lazily on next rasterization.
    assert!(raster::rasterize(&dl, 14.0, Color::WHITE, 2.0).is_some());
    assert!(raster::font_store_bytes() > 200_000);
    raster::clear_font_store();
    assert_eq!(raster::font_store_bytes(), 0);
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = rune::time::now() + timeout;
    while rune::time::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

#[test]
fn worker_hibernates_releases_instance_then_exits_and_respawns_lazily() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static HIB_DONE: Mutex<usize> = Mutex::new(0);
    static HIB_CV: Condvar = Condvar::new();
    static HIB_OK: AtomicUsize = AtomicUsize::new(0);
    static HIB_LAST_ACTIVE: AtomicUsize = AtomicUsize::new(0);
    static HIB_SLOT: Mutex<WorkerSlot> = Mutex::new(WorkerSlot::new(IdlePolicy {
        instance_idle: Duration::from_millis(80),
        worker_idle: Duration::from_millis(500),
    }));

    fn on_done(_key: MathKey, rendered: Option<Rasterized>) {
        if rendered.is_some() {
            HIB_OK.fetch_add(1, Ordering::Relaxed);
        }
        let sb_bytes = HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner()).sandbox_bytes;
        HIB_LAST_ACTIVE.store(sb_bytes, Ordering::Relaxed);
        let mut count = HIB_DONE.lock().unwrap_or_else(|e| e.into_inner());
        *count += 1;
        HIB_CV.notify_all();
    }

    let wait_done = |target: usize| {
        let mut guard = HIB_DONE.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = rune::time::now() + Duration::from_secs(5);
        while *guard < target {
            let rem = deadline.saturating_duration_since(rune::time::now());
            if rem.is_zero() {
                break;
            }
            let (g, _) = HIB_CV.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        assert_eq!(*guard, target, "expected {target} completed math jobs");
    };

    {
        let mut guard = HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        guard.on_finish = Some(on_done);
    }

    // 1. First job spawns worker_id 1, activates wasmi::Memory and FontStore.
    let key1 = MathKey::new("e^{i\\pi} + 1 = 0", 14.0, Color::WHITE, 2.0);
    assert!(enqueue_with(
        &HIB_SLOT,
        Job { key: key1, em_pt: 14.0, ink: Color::WHITE, scale: 2.0, retries: 0 }
    ));
    wait_done(1);
    let active_bytes = HIB_LAST_ACTIVE.load(Ordering::Relaxed);
    assert_eq!(HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner()).next_id, 1);
    assert!(active_bytes > 500_000, "active_bytes={active_bytes}");
    let font_bytes = raster::font_store_bytes();
    assert!(font_bytes > 0);
    let active_gauge = MATH_GAUGE.get();
    if procwatch::gauges_enabled() {
        assert!(active_gauge >= (active_bytes + font_bytes) as i64);
    }

    // 2. After instance_idle (80 ms) and before worker_idle (500 ms), linear memory drops while
    //    Engine/Module stay warm on worker_id 1.
    let released = wait_until(Duration::from_millis(400), || {
        let g = HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        matches!(g.state, WorkerState::Running { .. }) && g.sandbox_bytes < active_bytes && g.sandbox_bytes > 0
    });
    assert!(released, "guest instance should drop after instance_idle while worker stays warm");

    // 3. Second job while ModuleWarm reuses worker_id 1 without spawning a new thread.
    let key2 = MathKey::new("\\frac{1}{2}", 14.0, Color::WHITE, 2.0);
    assert!(enqueue_with(
        &HIB_SLOT,
        Job { key: key2, em_pt: 14.0, ink: Color::WHITE, scale: 2.0, retries: 0 }
    ));
    wait_done(2);
    assert_eq!(
        HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner()).next_id,
        1,
        "ModuleWarm job must reuse existing worker"
    );

    // 4. After full worker_idle (500 ms), worker hibernates to Stopped, drops Sandbox, and clears FontStore.
    let hibernated = wait_until(Duration::from_secs(3), || {
        let g = HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        matches!(g.state, WorkerState::Stopped) && g.sandbox_bytes == 0
    });
    assert!(hibernated, "worker should hibernate cleanly after worker_idle");
    assert_eq!(raster::font_store_bytes(), 0);
    if procwatch::gauges_enabled() {
        let released_bytes = (active_bytes + font_bytes) as i64;
        assert!(
            MATH_GAUGE.get() <= active_gauge - released_bytes + 65_536,
            "MATH_GAUGE did not drop on worker hibernate: active={active_gauge} now={} released={released_bytes}",
            MATH_GAUGE.get()
        );
    }

    // 5. Next uncached equation lazily respawns worker_id 2.
    let key3 = MathKey::new("\\sum_{k=1}^{n} k", 14.0, Color::WHITE, 2.0);
    assert!(enqueue_with(
        &HIB_SLOT,
        Job { key: key3, em_pt: 14.0, ink: Color::WHITE, scale: 2.0, retries: 0 }
    ));
    wait_done(3);
    assert_eq!(
        HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner()).next_id,
        2,
        "hibernated worker must respawn lazily on next job"
    );

    // 6. Explicit rest signal hibernates immediately and zeroes Sandbox + FontStore leases.
    request_rest_with(&HIB_SLOT);
    let rested = wait_until(Duration::from_secs(2), || {
        let g = HIB_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        matches!(g.state, WorkerState::Stopped) && g.sandbox_bytes == 0
    });
    assert!(rested, "explicit rest signal must hibernate worker");
    assert_eq!(raster::font_store_bytes(), 0);
    assert_eq!(HIB_OK.load(Ordering::Relaxed), 3);
}

#[test]
fn worker_hibernate_and_respawn_never_drops_enqueued_jobs() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static RACE_DONE: Mutex<usize> = Mutex::new(0);
    static RACE_CV: Condvar = Condvar::new();
    static RACE_SLOT: Mutex<WorkerSlot> = Mutex::new(WorkerSlot::new(IdlePolicy {
        instance_idle: Duration::from_millis(2),
        worker_idle: Duration::from_millis(6),
    }));

    fn on_done(_key: MathKey, _rendered: Option<Rasterized>) {
        let mut count = RACE_DONE.lock().unwrap_or_else(|e| e.into_inner());
        *count += 1;
        RACE_CV.notify_all();
    }

    {
        let mut guard = RACE_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        guard.on_finish = Some(on_done);
    }

    let accepted = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for tid in 0..3usize {
        let accepted = Arc::clone(&accepted);
        handles.push(std::thread::spawn(move || {
            for i in 0..10usize {
                let src = format!("x_{{{tid}}} + {i}");
                let key = MathKey::new(&src, 14.0, Color::WHITE, 1.0);
                if enqueue_with(
                    &RACE_SLOT,
                    Job { key, em_pt: 14.0, ink: Color::WHITE, scale: 1.0, retries: 0 },
                ) {
                    accepted.fetch_add(1, Ordering::Relaxed);
                }
                if i % 3 == 0 {
                    request_rest_with(&RACE_SLOT);
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        }));
    }
    for h in handles {
        h.join().expect("producer joined");
    }

    let expected = accepted.load(Ordering::Relaxed);
    assert!(expected > 0);
    {
        let mut guard = RACE_DONE.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = rune::time::now() + Duration::from_secs(10);
        while *guard < expected {
            let rem = deadline.saturating_duration_since(rune::time::now());
            if rem.is_zero() {
                break;
            }
            let (g, _) = RACE_CV.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        assert_eq!(
            *guard, expected,
            "every accepted job must complete across hibernate/respawn races"
        );
    }

    let settled = wait_until(Duration::from_secs(2), || {
        let g = RACE_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        matches!(g.state, WorkerState::Stopped) && g.sandbox_bytes == 0
    });
    assert!(settled, "race worker must cleanly hibernate after burst");
    assert_eq!(raster::font_store_bytes(), 0);
}

#[test]
fn pending_rest_is_preserved_when_job_queue_is_full() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static FULL_DONE: Mutex<usize> = Mutex::new(0);
    static FULL_CV: Condvar = Condvar::new();
    static FULL_SLOT: Mutex<WorkerSlot> = Mutex::new(WorkerSlot::new(IdlePolicy {
        instance_idle: Duration::from_secs(30),
        worker_idle: Duration::from_secs(60),
    }));

    fn on_done(_key: MathKey, _rendered: Option<Rasterized>) {
        let mut count = FULL_DONE.lock().unwrap_or_else(|e| e.into_inner());
        *count += 1;
        FULL_CV.notify_all();
    }

    {
        let mut guard = FULL_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        guard.on_finish = Some(on_done);
    }

    // Saturate the bounded channel with lightweight invalid/short inputs, then request rest while
    // `try_send(WorkerMsg::Rest)` may hit `Full`: `RestFlag::Pending` must hibernate the worker
    // immediately after the queued jobs drain (without waiting 30 s / 60 s).
    let mut accepted = 0usize;
    for i in 0..(MAX_QUEUED_JOBS + 4) {
        let src = format!("x_{i}");
        let key = MathKey::new(&src, 14.0, Color::WHITE, 1.0);
        if enqueue_with(
            &FULL_SLOT,
            Job { key, em_pt: 14.0, ink: Color::WHITE, scale: 1.0, retries: 0 },
        ) {
            accepted += 1;
        }
    }
    assert!(accepted >= MAX_QUEUED_JOBS);
    request_rest_with(&FULL_SLOT);

    {
        let mut guard = FULL_DONE.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = rune::time::now() + Duration::from_secs(10);
        while *guard < accepted {
            let rem = deadline.saturating_duration_since(rune::time::now());
            if rem.is_zero() {
                break;
            }
            let (g, _) = FULL_CV
                .wait_timeout(guard, rem)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        assert_eq!(*guard, accepted, "all queued jobs must finish before rest hibernation");
    }

    let hibernated = wait_until(Duration::from_secs(3), || {
        let g = FULL_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        matches!(g.state, WorkerState::Stopped) && g.sandbox_bytes == 0
    });
    assert!(
        hibernated,
        "pending rest sent while queue was full must hibernate worker as soon as queue drains"
    );
    assert_eq!(raster::font_store_bytes(), 0);
}

#[test]
fn eval_and_decode_distinguishes_timeout_from_invalid_tex_and_uses_thread_cpu_budget() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    raster::clear_font_store();
    let mut sb = Sandbox::new().expect("sandbox initializes");

    // Invalid TeX returns deterministic Failed even with a zero deadline.
    let invalid = sb.eval_and_decode_with_deadline(r"\notacommand{x}", Duration::ZERO, |dl| {
        raster::rasterize(dl, 14.0, Color::WHITE, 2.0)
    });
    assert!(matches!(invalid, EvalOutcome::Failed));

    // Valid TeX that exceeds the formula deadline returns TimedOut (not Failed).
    let timed_out = sb.eval_and_decode_with_deadline("x^2 + 1", Duration::ZERO, |dl| {
        raster::rasterize(dl, 14.0, Color::WHITE, 2.0)
    });
    assert!(matches!(timed_out, EvalOutcome::TimedOut));

    // Cold instance + cold KaTeX FontStore inflation are excluded from the formula budget.
    sb.release_instance();
    raster::clear_font_store();
    let ok = sb.eval_and_decode_with_deadline("x^2 + 1", FORMULA_DEADLINE, |dl| {
        raster::rasterize(dl, 14.0, Color::WHITE, 2.0)
    });
    assert!(matches!(ok, EvalOutcome::Ok(_)));
    assert!(raster::font_store_bytes() > 0);

    // When the platform exposes a thread CPU clock, OS scheduling sleep/wait time does not count
    // against FormulaBudget even when wall-clock duration far exceeds the deadline.
    if rune::thread_cpu_mark().and_then(rune::thread_cpu_since).is_some() {
        let mut budget = FormulaBudget::start(Duration::from_millis(10));
        let phase = budget.begin_phase();
        std::thread::sleep(Duration::from_millis(25));
        assert!(!budget.phase_exceeded(&phase), "thread sleep must not trip thread-CPU budget");
        budget.end_phase(phase);
        assert!(!budget.exceeded(), "accumulated thread-CPU budget must ignore sleep time");
    }

    drop(sb);
    raster::clear_font_store();
}