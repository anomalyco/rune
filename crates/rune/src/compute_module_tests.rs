use std::any::TypeId;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use rune_core::Waker;
use rune_core::sync::{Condvar, Mutex};

use super::*;

struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self { open: Mutex::new(false), cv: Condvar::new() })
    }

    fn open(&self) {
        let mut guard = self.open.lock();
        *guard = true;
        self.cv.notify_all();
    }

    fn wait(&self, timeout: Duration) -> bool {
        let deadline = rune_core::time::now() + timeout;
        let mut guard = self.open.lock();
        while !*guard {
            let Some(remaining) = deadline.checked_duration_since(rune_core::time::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let (next, _) = self.cv.wait_timeout(guard, remaining);
            guard = next;
        }
        true
    }
}

struct DropSignal(Arc<Gate>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.open();
    }
}

fn counting_waker() -> (Waker, Arc<AtomicUsize>, Arc<Gate>) {
    let count = Arc::new(AtomicUsize::new(0));
    let gate = Gate::new();
    let count_c = Arc::clone(&count);
    let gate_c = Arc::clone(&gate);
    let waker: Waker = Arc::new(move || {
        count_c.fetch_add(1, Ordering::SeqCst);
        gate_c.open();
    });
    (waker, count, gate)
}

#[test]
fn runs_off_thread_reports_true_on_native() {
    assert!(crate::task::runs_off_thread());
    assert!(rune_core::task::runs_off_thread());
}

#[test]
fn spec_validation_rejects_bad_name_config_and_missing_backend() {
    assert_eq!(
        ComputeModuleSpec::new("").native(|b| Ok(b.to_vec())).build().unwrap_err(),
        ModuleError::InvalidConfig(
            "module name must be non-empty, <= 128 bytes, and contain no NUL",
        ),
    );
    assert!(matches!(
        ComputeModuleSpec::new("bad\0name").native(|b| Ok(b.to_vec())).build(),
        Err(ModuleError::InvalidConfig(_)),
    ));
    assert!(matches!(
        ComputeModuleSpec::new("a".repeat(129)).native(|b| Ok(b.to_vec())).build(),
        Err(ModuleError::InvalidConfig(_)),
    ));
    assert!(ComputeModuleSpec::new("a".repeat(128)).native(|b| Ok(b.to_vec())).build().is_ok());

    for bad_cfg in [
        ModuleConfig::default().with_max_input_bytes(0),
        ModuleConfig::default().with_max_output_bytes(0),
        ModuleConfig::default().with_max_queued(0),
        ModuleConfig::default().with_request_deadline_ms(0),
    ] {
        assert!(matches!(
            ComputeModuleSpec::new("cfg-bad")
                .config(bad_cfg)
                .native(|b| Ok(b.to_vec()))
                .build(),
            Err(ModuleError::InvalidConfig(_)),
        ));
    }

    assert_eq!(
        ComputeModuleSpec::new("no-backend").build().unwrap_err(),
        ModuleError::Unsupported,
    );
    assert_eq!(
        ComputeModuleSpec::new("web-only").web_wasm_url("/mod.wasm").build().unwrap_err(),
        ModuleError::Unsupported,
    );

    // Single cfg-free dual-target specs compile and build cleanly on native.
    let spec_url = ComputeModuleSpec::new("dual-url")
        .native(|b| Ok(b.to_vec()))
        .web_wasm_url("/mod.wasm");
    assert!(format!("{spec_url:?}").contains("dual-url"));
    let mod_url = spec_url.build().expect("dual url spec builds");
    assert!(format!("{mod_url:?}").contains("dual-url"));

    let mod_bytes = ComputeModuleSpec::new("dual-bytes")
        .native(|b| Ok(b.to_vec()))
        .web_wasm_bytes(vec![0, b'a', b's', b'm', 1, 0, 0, 0])
        .build()
        .expect("dual bytes spec builds");
    assert_eq!(mod_bytes.status(), ModuleStatus::Idle);
}

#[test]
fn lazy_spawn_round_trip_and_wakers() {
    let caller_tid = std::thread::current().id();
    let started = Gate::new();
    let release = Gate::new();
    let seen_off_thread = Arc::new(AtomicBool::new(false));
    let seen_name = Arc::new(AtomicBool::new(false));

    let started_c = Arc::clone(&started);
    let release_c = Arc::clone(&release);
    let off_c = Arc::clone(&seen_off_thread);
    let name_c = Arc::clone(&seen_name);
    let module = ComputeModuleSpec::new("echo-mod")
        .config(
            ModuleConfig::default()
                .with_max_input_bytes(8)
                .with_request_deadline_ms(5_000),
        )
        .native(move |input| {
            let cur = std::thread::current();
            if cur.id() != caller_tid {
                off_c.store(true, Ordering::SeqCst);
            }
            if cur.name() == Some("echo-mod") {
                name_c.store(true, Ordering::SeqCst);
            }
            started_c.open();
            assert!(release_c.wait(Duration::from_secs(5)));
            Ok(input.iter().rev().copied().collect())
        })
        .build()
        .expect("build module");

    assert_eq!(module.name(), "echo-mod");
    assert_eq!(module.status(), ModuleStatus::Idle);
    assert_eq!(module.pending_count(), 0);

    // Oversized input is rejected at admission without spawning or waking.
    let (bad_waker, bad_wakes, _) = counting_waker();
    assert_eq!(
        module.call(vec![0u8; 9], Some(bad_waker)).unwrap_err(),
        ModuleError::InputTooLarge { len: 9, max: 8 },
    );
    assert_eq!(bad_wakes.load(Ordering::SeqCst), 0);
    assert_eq!(module.status(), ModuleStatus::Idle);

    let (waker, wakes, woke) = counting_waker();
    let mut reply = module.call(b"hello".to_vec(), Some(waker)).expect("admit call");
    assert!(started.wait(Duration::from_secs(5)));
    assert!(reply.is_pending());
    assert_eq!(reply.take(), None);
    assert_eq!(module.status(), ModuleStatus::Busy);
    assert_eq!(module.pending_count(), 1);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    release.open();
    assert!(woke.wait(Duration::from_secs(5)));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(!reply.is_pending());
    assert_eq!(reply.take(), Some(Ok(Ok(b"olleh".to_vec()))));
    assert_eq!(reply.take(), None);
    assert_eq!(module.pending_count(), 0);
    assert_eq!(module.status(), ModuleStatus::Ready);
    assert!(seen_off_thread.load(Ordering::SeqCst));
    assert!(seen_name.load(Ordering::SeqCst));

    // Module-wide waker fires when no per-call waker is passed.
    let (mod_waker, mod_wakes, mod_woke) = counting_waker();
    module.set_waker(mod_waker);
    let mut reply2 = module.call(b"ab".to_vec(), None).expect("admit second call");
    assert!(mod_woke.wait(Duration::from_secs(5)));
    assert_eq!(mod_wakes.load(Ordering::SeqCst), 1);
    assert_eq!(reply2.take(), Some(Ok(Ok(b"ba".to_vec()))));
}

#[test]
fn concurrent_calls_preserve_request_reply_pairing() {
    let module = Arc::new(
        ComputeModuleSpec::new("conc-mod")
            .config(ModuleConfig::default().with_request_deadline_ms(5_000))
            .native(|input| Ok(input.iter().rev().copied().collect()))
            .build()
            .expect("build module"),
    );

    let mut handles = Vec::new();
    for tid in 0u8..8 {
        let m = Arc::clone(&module);
        handles.push(std::thread::spawn(move || {
            for seq in 0u8..4 {
                let payload = vec![tid, seq, tid ^ seq, 0xAA];
                let expected: Vec<u8> = payload.iter().rev().copied().collect();
                let (waker, _, woke) = counting_waker();
                let mut reply = m.call(payload, Some(waker)).expect("admit concurrent call");
                assert!(woke.wait(Duration::from_secs(5)));
                assert_eq!(reply.take(), Some(Ok(Ok(expected))));
            }
        }));
    }
    for h in handles {
        h.join().expect("caller thread joined");
    }
    assert_eq!(module.pending_count(), 0);
    assert_eq!(module.status(), ModuleStatus::Ready);
}

#[test]
fn error_propagation_caps_panic_and_recovery() {
    let module = ComputeModuleSpec::new("err-mod")
        .config(
            ModuleConfig::default()
                .with_max_output_bytes(8)
                .with_request_deadline_ms(5_000),
        )
        .native(|input| match input {
            b"fail" => Err(b"guest error".to_vec()),
            b"big" => Ok(vec![1u8; 9]),
            b"panic" => panic!("intentional test panic"),
            other => Ok(other.to_vec()),
        })
        .build()
        .expect("build module");

    let run = |payload: &[u8]| {
        let (waker, _, woke) = counting_waker();
        let mut reply = module.call(payload.to_vec(), Some(waker)).expect("admit");
        assert!(woke.wait(Duration::from_secs(5)));
        reply.take().expect("reply ready").expect("not disconnected")
    };

    assert_eq!(run(b"fail"), Err(ModuleError::GuestFailed));
    assert_eq!(run(b"big"), Err(ModuleError::OutputTooLarge { len: 9, max: 8 }));
    assert_eq!(run(b"panic"), Err(ModuleError::WorkerCrashed));
    assert_eq!(run(b"ok"), Ok(b"ok".to_vec()));
    assert_eq!(module.status(), ModuleStatus::Ready);
}

#[test]
fn queue_full_rejects_without_waking() {
    let started = Gate::new();
    let release = Gate::new();
    let started_c = Arc::clone(&started);
    let release_c = Arc::clone(&release);
    let module = ComputeModuleSpec::new("queue-mod")
        .config(
            ModuleConfig::default()
                .with_max_queued(2)
                .with_request_deadline_ms(5_000),
        )
        .native(move |input| {
            started_c.open();
            assert!(release_c.wait(Duration::from_secs(5)));
            Ok(input.to_vec())
        })
        .build()
        .expect("build module");

    let (w1, _, woke1) = counting_waker();
    let mut r1 = module.call(b"1".to_vec(), Some(w1)).expect("job 1");
    assert!(started.wait(Duration::from_secs(5)));

    let (w2, _, woke2) = counting_waker();
    let mut r2 = module.call(b"2".to_vec(), Some(w2)).expect("job 2");
    let (w3, _, woke3) = counting_waker();
    let mut r3 = module.call(b"3".to_vec(), Some(w3)).expect("job 3");
    assert_eq!(module.pending_count(), 3);

    let (w4, wakes4, _) = counting_waker();
    assert_eq!(
        module.call(b"4".to_vec(), Some(w4)).unwrap_err(),
        ModuleError::QueueFull { capacity: 2 },
    );
    assert_eq!(wakes4.load(Ordering::SeqCst), 0);

    release.open();
    assert!(woke1.wait(Duration::from_secs(5)));
    assert!(woke2.wait(Duration::from_secs(5)));
    assert!(woke3.wait(Duration::from_secs(5)));
    assert_eq!(r1.take(), Some(Ok(Ok(b"1".to_vec()))));
    assert_eq!(r2.take(), Some(Ok(Ok(b"2".to_vec()))));
    assert_eq!(r3.take(), Some(Ok(Ok(b"3".to_vec()))));
}

#[test]
fn request_timeout_delivers_once_and_drops_late_result() {
    let release = Gate::new();
    let release_c = Arc::clone(&release);
    let module = ComputeModuleSpec::new("timeout-mod")
        .config(ModuleConfig::default().with_request_deadline_ms(120))
        .native(move |input| {
            if input == b"slow" {
                assert!(release_c.wait(Duration::from_secs(5)));
            }
            Ok(input.to_vec())
        })
        .build()
        .expect("build module");

    let (w1, wakes1, woke1) = counting_waker();
    let mut r1 = module.call(b"slow".to_vec(), Some(w1)).expect("admit slow");
    assert!(woke1.wait(Duration::from_secs(5)));
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);
    assert_eq!(r1.take(), Some(Ok(Err(ModuleError::RequestTimedOut))));
    assert_eq!(module.pending_count(), 0);
    assert_eq!(module.status(), ModuleStatus::Idle);

    release.open();
    // Subsequent fast call lazily spawns a fresh serve thread because the timed-out one retired.
    let (w2, _, woke2) = counting_waker();
    let mut r2 = module.call(b"fast".to_vec(), Some(w2)).expect("admit fast");
    assert!(woke2.wait(Duration::from_secs(5)));
    assert_eq!(r2.take(), Some(Ok(Ok(b"fast".to_vec()))));
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);
}

#[test]
fn blocked_request_timeout_retires_worker_and_runs_queued_on_fresh_worker() {
    let first_started = Gate::new();
    let release_first = Gate::new();
    let first_finished = Gate::new();
    let first_tid = Arc::new(Mutex::new(None));
    let second_tid = Arc::new(Mutex::new(None));
    let third_tid = Arc::new(Mutex::new(None));

    let first_started_c = Arc::clone(&first_started);
    let release_first_c = Arc::clone(&release_first);
    let first_finished_c = Arc::clone(&first_finished);
    let first_tid_c = Arc::clone(&first_tid);
    let second_tid_c = Arc::clone(&second_tid);
    let third_tid_c = Arc::clone(&third_tid);

    let module = ComputeModuleSpec::new("blocked-mod")
        .config(ModuleConfig::default().with_request_deadline_ms(150))
        .native(move |input| match input {
            b"block" => {
                *first_tid_c.lock() = Some(std::thread::current().id());
                first_started_c.open();
                assert!(release_first_c.wait(Duration::from_secs(5)));
                first_finished_c.open();
                Ok(b"late".to_vec())
            }
            b"second" => {
                *second_tid_c.lock() = Some(std::thread::current().id());
                Ok(b"second-ok".to_vec())
            }
            b"third" => {
                *third_tid_c.lock() = Some(std::thread::current().id());
                Ok(b"third-ok".to_vec())
            }
            other => Ok(other.to_vec()),
        })
        .build()
        .expect("build module");
    let _release_guard = DropSignal(Arc::clone(&release_first));

    let (w1, wakes1, woke1) = counting_waker();
    let mut r1 = module.call(b"block".to_vec(), Some(w1)).expect("admit block");
    assert!(first_started.wait(Duration::from_secs(5)));

    let (w2, _, woke2) = counting_waker();
    let mut r2 = module.call(b"second".to_vec(), Some(w2)).expect("admit queued second");

    // While the first worker remains wedged on `release_first`, `r1` times out and `r2` still
    // completes on a fresh replacement worker thread.
    assert!(woke1.wait(Duration::from_secs(5)));
    assert_eq!(r1.take(), Some(Ok(Err(ModuleError::RequestTimedOut))));
    assert!(woke2.wait(Duration::from_secs(5)));
    assert_eq!(r2.take(), Some(Ok(Ok(b"second-ok".to_vec()))));
    assert_eq!(module.pending_count(), 0);
    assert_eq!(module.status(), ModuleStatus::Ready);

    let t1 = *first_tid.lock();
    let t2 = *second_tid.lock();
    assert!(t1.is_some());
    assert!(t2.is_some());
    assert_ne!(t1, t2);

    // Once the retired worker eventually returns, it exits without consuming later work.
    release_first.open();
    assert!(first_finished.wait(Duration::from_secs(5)));

    let (w3, _, woke3) = counting_waker();
    let mut r3 = module.call(b"third".to_vec(), Some(w3)).expect("admit third");
    assert!(woke3.wait(Duration::from_secs(5)));
    assert_eq!(r3.take(), Some(Ok(Ok(b"third-ok".to_vec()))));
    let t3 = *third_tid.lock();
    assert_eq!(t3, t2);
    assert_ne!(t3, t1);
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);
}

#[test]
fn overdue_completion_before_late_timer_settles_as_timeout() {
    let started = Gate::new();
    let release = Gate::new();
    let started_c = Arc::clone(&started);
    let release_c = Arc::clone(&release);
    let module = ComputeModuleSpec::new("overdue-mod")
        .config(ModuleConfig::default().with_request_deadline_ms(60_000))
        .native(move |input| {
            if input == b"slow" {
                started_c.open();
                assert!(release_c.wait(Duration::from_secs(5)));
            }
            Ok(input.to_vec())
        })
        .build()
        .expect("build module");

    let (w1, wakes1, woke1) = counting_waker();
    let mut r1 = module.call(b"slow".to_vec(), Some(w1)).expect("admit slow");
    assert!(started.wait(Duration::from_secs(5)));

    // Simulate a late timer callback: the deadline has already been reached while the scheduled
    // 60 s timer has not fired yet.
    {
        let mut state = module.shared.state.lock();
        let active = state.active.as_mut().expect("active job");
        active.deadline = rune_core::time::now();
    }
    release.open();

    assert!(woke1.wait(Duration::from_secs(5)));
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);
    assert_eq!(r1.take(), Some(Ok(Err(ModuleError::RequestTimedOut))));
    assert_eq!(module.pending_count(), 0);
    assert_eq!(module.status(), ModuleStatus::Ready);

    let (w2, _, woke2) = counting_waker();
    let mut r2 = module.call(b"fast".to_vec(), Some(w2)).expect("admit fast");
    assert!(woke2.wait(Duration::from_secs(5)));
    assert_eq!(r2.take(), Some(Ok(Ok(b"fast".to_vec()))));
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);
}

#[test]
fn retired_worker_skips_queue_and_deadline_schedule_failure_settles_reply() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let module = ComputeModuleSpec::new("retire-unit-mod")
        .config(ModuleConfig::default().with_request_deadline_ms(5_000))
        .native(move |input| {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(input.to_vec())
        })
        .build()
        .expect("build module");

    let retired = Arc::new(AtomicBool::new(true));
    let (queued_tx, mut queued_reply) = rune_core::task::reply_channel(None);
    {
        let mut state = module.shared.state.lock();
        state.queue.push_back(NativeJob { id: 1, input: b"queued".to_vec(), reply: queued_tx });
    }
    queued_reply.mark_submitted();

    let weak = Arc::downgrade(&module.shared);
    assert!(matches!(run_native_worker(&weak, &retired), ControlFlow::Break(())));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(module.pending_count(), 1);
    assert!(queued_reply.is_pending());

    let popped = module.shared.state.lock().queue.pop_front();
    drop(popped);
    assert_eq!(queued_reply.take(), Some(Err(rune_core::task::ReplyError::Disconnected)));

    let live = Arc::new(AtomicBool::new(false));
    let (waker, wakes, woke) = counting_waker();
    let (active_tx, mut active_reply) = rune_core::task::reply_channel(Some(waker));
    {
        let mut state = module.shared.state.lock();
        state.active = Some(ActiveJob {
            id: 2,
            deadline: rune_core::time::now() + Duration::from_secs(5),
            reply: active_tx,
            worker_retired: Arc::clone(&live),
        });
    }
    active_reply.mark_submitted();

    assert!(fail_active_native_job(&module.shared, &retired, 2, ModuleError::WorkerCrashed));
    assert!(active_reply.is_pending());
    assert!(!fail_active_native_job(&module.shared, &live, 2, ModuleError::WorkerCrashed));
    assert!(woke.wait(Duration::from_secs(5)));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(active_reply.take(), Some(Ok(Err(ModuleError::WorkerCrashed))));
    assert_eq!(module.pending_count(), 0);
}

#[test]
fn terminate_and_drop_fail_pending_and_release_handler() {
    let started = Gate::new();
    let release = Gate::new();
    let handler_dropped = Gate::new();
    let started_c = Arc::clone(&started);
    let release_c = Arc::clone(&release);
    let signal = DropSignal(Arc::clone(&handler_dropped));

    let module = ComputeModuleSpec::new("term-mod")
        .config(ModuleConfig::default().with_request_deadline_ms(5_000))
        .native(move |input| {
            let _ = &signal;
            started_c.open();
            assert!(release_c.wait(Duration::from_secs(5)));
            Ok(input.to_vec())
        })
        .build()
        .expect("build module");

    let (w1, wakes1, _) = counting_waker();
    let (w2, wakes2, _) = counting_waker();
    let (w3, wakes3, _) = counting_waker();
    let mut r1 = module.call(b"1".to_vec(), Some(w1)).expect("job 1");
    assert!(started.wait(Duration::from_secs(5)));
    let mut r2 = module.call(b"2".to_vec(), Some(w2)).expect("job 2");
    let mut r3 = module.call(b"3".to_vec(), Some(w3)).expect("job 3");

    module.terminate();
    assert_eq!(module.status(), ModuleStatus::Disposed);
    assert_eq!(module.pending_count(), 0);
    assert_eq!(r1.take(), Some(Ok(Err(ModuleError::Disposed))));
    assert_eq!(r2.take(), Some(Ok(Err(ModuleError::Disposed))));
    assert_eq!(r3.take(), Some(Ok(Err(ModuleError::Disposed))));
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);
    assert_eq!(wakes2.load(Ordering::SeqCst), 1);
    assert_eq!(wakes3.load(Ordering::SeqCst), 1);

    // Idempotent second terminate and disposed admission rejection.
    module.terminate();
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);

    let (w4, wakes4, _) = counting_waker();
    assert_eq!(module.call(b"4".to_vec(), Some(w4)).unwrap_err(), ModuleError::Disposed);
    assert_eq!(wakes4.load(Ordering::SeqCst), 0);

    // set_waker on a disposed module does not retain the closure.
    let waker_dropped = Gate::new();
    let waker_signal = DropSignal(Arc::clone(&waker_dropped));
    module.set_waker(Arc::new(move || {
        let _ = &waker_signal;
    }));
    assert!(waker_dropped.wait(Duration::from_millis(200)));

    release.open();
    drop(module);
    assert!(handler_dropped.wait(Duration::from_secs(5)));

    // Dropping directly without calling terminate() also fails pending replies and drops handler.
    let s2 = Gate::new();
    let rel2 = Gate::new();
    let drop2 = Gate::new();
    let s2_c = Arc::clone(&s2);
    let rel2_c = Arc::clone(&rel2);
    let sig2 = DropSignal(Arc::clone(&drop2));
    let m2 = ComputeModuleSpec::new("drop-mod")
        .config(ModuleConfig::default().with_request_deadline_ms(5_000))
        .native(move |input| {
            let _ = &sig2;
            s2_c.open();
            assert!(rel2_c.wait(Duration::from_secs(5)));
            Ok(input.to_vec())
        })
        .build()
        .expect("build m2");

    let (wd, _, woked) = counting_waker();
    let mut rd = m2.call(b"x".to_vec(), Some(wd)).expect("admit drop test");
    assert!(s2.wait(Duration::from_secs(5)));
    drop(m2);
    assert!(woked.wait(Duration::from_secs(5)));
    assert_eq!(rd.take(), Some(Ok(Err(ModuleError::Disposed))));
    rel2.open();
    assert!(drop2.wait(Duration::from_secs(5)));
}

#[test]
fn dropped_reply_does_not_wake_or_stall_worker() {
    let started = Gate::new();
    let release = Gate::new();
    let started_c = Arc::clone(&started);
    let release_c = Arc::clone(&release);
    let module = ComputeModuleSpec::new("cancel-mod")
        .config(ModuleConfig::default().with_request_deadline_ms(5_000))
        .native(move |input| {
            if input == b"first" {
                started_c.open();
                assert!(release_c.wait(Duration::from_secs(5)));
            }
            Ok(input.to_vec())
        })
        .build()
        .expect("build module");

    let (w1, wakes1, _) = counting_waker();
    let r1 = module.call(b"first".to_vec(), Some(w1)).expect("admit first");
    assert!(started.wait(Duration::from_secs(5)));
    drop(r1);
    release.open();

    let (w2, _, woke2) = counting_waker();
    let mut r2 = module.call(b"second".to_vec(), Some(w2)).expect("admit second");
    assert!(woke2.wait(Duration::from_secs(5)));
    assert_eq!(r2.take(), Some(Ok(Ok(b"second".to_vec()))));
    assert_eq!(wakes1.load(Ordering::SeqCst), 0);
}

#[test]
fn root_and_task_reexports_share_identical_types() {
    assert_eq!(TypeId::of::<crate::ComputeModule>(), TypeId::of::<crate::task::ComputeModule>());
    assert_eq!(
        TypeId::of::<crate::ComputeModuleSpec>(),
        TypeId::of::<crate::task::ComputeModuleSpec>(),
    );
    assert_eq!(TypeId::of::<crate::ModuleConfig>(), TypeId::of::<crate::task::ModuleConfig>());
    assert_eq!(TypeId::of::<crate::ModuleError>(), TypeId::of::<crate::task::ModuleError>());
    assert_eq!(TypeId::of::<crate::ModuleExports>(), TypeId::of::<crate::task::ModuleExports>());
    assert_eq!(TypeId::of::<crate::ModuleStatus>(), TypeId::of::<crate::task::ModuleStatus>());
    let _: crate::task::WireError = crate::task::WireError::BadMagic;
    let _: ModuleExports = ModuleExports::default();
}
