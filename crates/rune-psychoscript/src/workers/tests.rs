use super::*;
#[cfg(feature = "compiler")]
use std::cell::RefCell;
use std::collections::BTreeMap;
#[cfg(feature = "compiler")]
use std::rc::Rc;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, mpsc};
use std::time::Duration;

#[cfg(feature = "compiler")]
use rune::{Cx, Env, Runtime};

#[cfg(feature = "compiler")]
use crate::{ScriptOptions, Sources};

static POOL_TEST_LOCK: Mutex<()> = Mutex::new(());

fn http_binary_response(bytes: Vec<u8>) -> Data {
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        Data::String("application/octet-stream".to_owned()),
    );
    let mut map = BTreeMap::new();
    map.insert("ok".to_owned(), Data::Bool(true));
    map.insert("status".to_owned(), Data::Integer(200));
    map.insert("headers".to_owned(), Data::Map(headers));
    map.insert("text".to_owned(), Data::String(String::new()));
    map.insert("bytes".to_owned(), Data::Bytes(bytes));
    Data::Map(map)
}

fn http_text_response(text: &str) -> Data {
    let mut map = BTreeMap::new();
    map.insert("ok".to_owned(), Data::Bool(true));
    map.insert("status".to_owned(), Data::Integer(200));
    map.insert("headers".to_owned(), Data::Map(BTreeMap::new()));
    map.insert("text".to_owned(), Data::String(text.to_owned()));
    Data::Map(map)
}

fn http_error_response(message: &str) -> Data {
    let mut map = BTreeMap::new();
    map.insert("ok".to_owned(), Data::Bool(false));
    map.insert("status".to_owned(), Data::Integer(0));
    map.insert("headers".to_owned(), Data::Map(BTreeMap::new()));
    map.insert("text".to_owned(), Data::String(String::new()));
    map.insert("error".to_owned(), Data::String(message.to_owned()));
    Data::Map(map)
}

#[cfg(feature = "compiler")]
fn runtime_for(script: Script) -> Runtime<Script> {
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt
}

#[test]
fn panicking_jobs_never_kill_worker_concurrency_or_run_on_caller_thread() {
    let _serial = POOL_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let caller_tid = std::thread::current().id();
    let (done_tx, done_rx) = mpsc::channel();

    // More than MAX_WORKERS (4) panicking jobs: old 4-thread pool died completely after 4 panics
    // and ran subsequent jobs synchronously on the calling UI thread.
    for i in 0..10 {
        let tx = done_tx.clone();
        spawn_blocking(move || {
            struct NotifyOnUnwind(mpsc::Sender<usize>, usize);
            impl Drop for NotifyOnUnwind {
                fn drop(&mut self) {
                    self.0.send(self.1).ok();
                }
            }
            let _notify = NotifyOnUnwind(tx, i);
            panic!("worker job panic #{i}");
        });
    }
    for _ in 0..10 {
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("panicking job unwound");
    }

    // Verify all 4 worker slots remain healthy and run off the calling thread concurrently.
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (tid_tx, tid_rx) = mpsc::channel();

    for _ in 0..MAX_WORKERS {
        let ready = ready_tx.clone();
        let release = Arc::clone(&release_rx);
        let tid_out = tid_tx.clone();
        spawn_blocking(move || {
            ready.send(()).unwrap();
            release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .ok();
            tid_out.send(std::thread::current().id()).unwrap();
        });
    }
    for _ in 0..MAX_WORKERS {
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("all 4 workers should run concurrently after panics");
    }
    for _ in 0..MAX_WORKERS {
        release_tx.send(()).unwrap();
    }
    for _ in 0..MAX_WORKERS {
        let worker_tid = tid_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(
            worker_tid, caller_tid,
            "job must run off the calling thread"
        );
    }
}

#[test]
fn worker_pool_bounds_concurrency_to_max_workers_and_preserves_fifo_order() {
    let _serial = POOL_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let (started_tx, started_rx) = mpsc::channel::<usize>();
    let (gated_done_tx, gated_done_rx) = mpsc::channel::<usize>();
    let (order_tx, order_rx) = mpsc::channel::<usize>();

    // Occupy all MAX_WORKERS slots first, then queue 6 more jobs behind them to test FIFO order.
    let total = MAX_WORKERS + 6;
    for idx in 0..total {
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        let gate = Arc::clone(&gate_rx);
        let started = started_tx.clone();
        let gated_done = gated_done_tx.clone();
        let order = order_tx.clone();
        spawn_blocking(move || {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(cur, Ordering::SeqCst);
            if idx < MAX_WORKERS {
                started.send(idx).ok();
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .ok();
                active.fetch_sub(1, Ordering::SeqCst);
                gated_done.send(idx).ok();
            } else {
                order.send(idx).ok();
                active.fetch_sub(1, Ordering::SeqCst);
            }
        });
    }

    for _ in 0..MAX_WORKERS {
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), MAX_WORKERS);

    // Release 1 worker so it drains the 6 queued tail jobs sequentially in strict FIFO order,
    // then release and await the remaining 3 gated workers before dropping `_serial`.
    gate_tx.send(()).unwrap();
    let mut tail = Vec::with_capacity(6);
    for _ in 0..6 {
        tail.push(order_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    assert_eq!(tail, (MAX_WORKERS..total).collect::<Vec<_>>());

    for _ in 1..MAX_WORKERS {
        gate_tx.send(()).unwrap();
    }
    for _ in 0..MAX_WORKERS {
        gated_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert!(peak.load(Ordering::SeqCst) <= MAX_WORKERS);
}

#[test]
fn set_waker_drops_previous_waker_unlocked_and_recovers_from_poison() {
    let shared = Arc::new(Shared::default());
    let dropped_reentrant = Arc::new(AtomicUsize::new(0));

    struct ReentrantOnDrop {
        shared: Arc<Shared>,
        dropped: Arc<AtomicUsize>,
    }
    impl Drop for ReentrantOnDrop {
        fn drop(&mut self) {
            // Must not deadlock on `shared.waker` mutex!
            self.shared.wake();
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    let guard_obj = ReentrantOnDrop {
        shared: Arc::clone(&shared),
        dropped: Arc::clone(&dropped_reentrant),
    };
    shared.set_waker(Arc::new(move || {
        let _keep = &guard_obj;
    }));

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = Arc::clone(&wakes);
    // Replacing the waker drops `guard_obj`, which re-enters `shared.wake()` and fires the new waker.
    shared.set_waker(Arc::new(move || {
        wakes_ref.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(dropped_reentrant.load(Ordering::SeqCst), 1);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Poison both mutexes and verify `Completer` + `take_completions` + `wake` still succeed.
    let s1 = Arc::clone(&shared);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _g = s1.waker.lock().unwrap();
        panic!("poison waker");
    }))
    .ok();
    let s2 = Arc::clone(&shared);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _g = s2.completions.lock().unwrap();
        panic!("poison completions");
    }))
    .ok();

    let completer = shared.job();
    completer.complete(42);
    assert!(shared.take_dirty());
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    let completions = shared.take_completions();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].outcome, Ok(Data::from(42)));
}

#[test]
fn default_completion_limits_match_half_budget() {
    let shared = Shared::default();
    assert_eq!(shared.limits().max_entries(), 64);
    assert_eq!(shared.limits().max_bytes(), 256 << 20);
    assert_eq!(
        CompletionLimits::default(),
        CompletionLimits::new(
            CompletionLimits::DEFAULT_MAX_ENTRIES,
            CompletionLimits::DEFAULT_MAX_BYTES,
        )
    );
}

#[test]
fn entry_cap_rejects_without_leaking_charge_and_allows_non_binary_fallback() {
    let shared = Arc::new(Shared::new(CompletionLimits::new(2, 1024)));

    // Zero-length `Data::Bytes` still consumes 1 entry and 0 bytes (distinct from `Data::Nil`).
    shared
        .job()
        .try_complete(Data::Bytes(Vec::new()))
        .expect("empty bytes #1 admitted");
    shared
        .job()
        .try_complete(Data::Bytes(vec![1, 2, 3, 4]))
        .expect("bytes #2 admitted");
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 2,
            bytes: 4,
        }
    );
    assert_eq!(shared.queue_len(), 2);

    // Third binary completion hits the entry cap, drops its payload, keeps charge exact, and
    // returns the unsettled `Completer` so the caller can deliver a non-binary fallback.
    let err = shared
        .job()
        .try_complete(http_binary_response(vec![9u8; 32]))
        .expect_err("entry cap must reject 3rd binary completion");
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 2,
            bytes: 4,
        }
    );
    assert_eq!(shared.queue_len(), 2);
    match err {
        CompleteError::BudgetExceeded { completer, reason } => {
            assert_eq!(reason, BudgetExceeded::Entries { limit: 2 });
            assert!(completer.is_live());
            completer.complete(http_error_response(
                "binary response buffer budget exceeded",
            ));
        }
        CompleteError::Closed => panic!("expected BudgetExceeded, got Closed"),
    }

    // Ordinary text/scalar completion succeeds even at full binary entry budget.
    shared
        .job()
        .try_complete(http_text_response("hello"))
        .expect("text response must not be blocked by binary entry cap");
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 2,
            bytes: 4,
        }
    );
    assert_eq!(shared.queue_len(), 4);

    // Zero-entry cap rejects immediately.
    let zero_cap = Arc::new(Shared::new(CompletionLimits::new(0, 1024)));
    let err = zero_cap
        .job()
        .try_complete(Data::Bytes(Vec::new()))
        .expect_err("zero entry cap rejects");
    assert!(matches!(
        err,
        CompleteError::BudgetExceeded {
            reason: BudgetExceeded::Entries { limit: 0 },
            ..
        }
    ));
    assert_eq!(zero_cap.usage(), CompletionUsage::default());
    drop(err); // Dropping the returned `Completer` queues `Data::Nil` with 0 binary charge.
    assert_eq!(zero_cap.usage(), CompletionUsage::default());
    let drained_zero = zero_cap.take_completions();
    assert_eq!(drained_zero.len(), 1);
    assert_eq!(drained_zero[0].outcome, Ok(Data::Nil));

    // Charge stays held across `take_completions()` until the drained items are actually dropped.
    let drained = shared.take_completions();
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 2,
            bytes: 4,
        }
    );
    drop(drained);
    assert_eq!(shared.usage(), CompletionUsage::default());
}

#[test]
fn byte_cap_counts_nested_and_deep_binary_payloads_before_enqueue() {
    let shared = Arc::new(Shared::new(CompletionLimits::new(16, 100)));

    // Nested HttpResponse map (60 bytes).
    shared
        .job()
        .try_complete(http_binary_response(vec![0xAA; 60]))
        .expect("60-byte nested map fits");
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 1,
            bytes: 60,
        }
    );

    // Nested list combining multiple `Data::Bytes` (25 + 16 = 41 > remaining 40 bytes).
    let mut inner_map = BTreeMap::new();
    inner_map.insert("chunk".to_owned(), Data::Bytes(vec![0xBB; 16]));
    let nested = Data::List(vec![
        Data::String("ignored-text".to_owned()),
        Data::Bytes(vec![0xCC; 25]),
        Data::Map(inner_map),
    ]);
    let err = shared
        .job()
        .try_complete(nested)
        .expect_err("41 nested bytes exceeds remaining 40");
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 1,
            bytes: 60,
        }
    );
    assert_eq!(shared.queue_len(), 1);
    match err {
        CompleteError::BudgetExceeded { completer, reason } => {
            assert_eq!(
                reason,
                BudgetExceeded::Bytes {
                    requested: 41,
                    used: 60,
                    limit: 100,
                }
            );
            completer.complete(Data::Nil);
        }
        CompleteError::Closed => panic!("expected BudgetExceeded"),
    }

    // Deeply nested list beyond `BINARY_SCAN_INLINE_DEPTH` (64 levels) spills cleanly to the
    // iterative stack and still sums exact nested bytes without stack overflow.
    let mut deep = Data::Bytes(vec![0xDD; 40]);
    for _ in 0..256 {
        deep = Data::List(vec![deep]);
    }
    shared
        .job()
        .try_complete(deep)
        .expect("exact 40 remaining bytes at depth 256 fits");
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 2,
            bytes: 100,
        }
    );

    // Infallible `Completer::complete` drops over-budget bytes and rejects with a budget error.
    shared.job().complete(Data::Bytes(vec![0xEE; 1]));
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 2,
            bytes: 100,
        }
    );
    let items = shared.take_completions();
    assert_eq!(items.len(), 4);
    assert!(matches!(
        &items[3].outcome,
        Err(msg) if msg.contains("byte budget exceeded")
    ));
    drop(items);
    assert_eq!(shared.usage(), CompletionUsage::default());
}

#[test]
fn combined_concurrent_multi_service_pressure_enforces_single_budget() {
    // 8 worker threads alternating HTTP-style nested maps and Workspace-style bare bytes,
    // competing for a tight unified budget (4 entries / 100 bytes; each payload is 30 bytes,
    // so at most 3 completions = 90 bytes can be admitted simultaneously).
    let shared = Arc::new(Shared::new(CompletionLimits::new(4, 100)));
    shared.commit_generation(1);
    let barrier = Arc::new(Barrier::new(8));
    let admitted = Arc::new(AtomicUsize::new(0));
    let rejected = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for i in 0..8 {
        let done = shared.job_for(1);
        let barrier = Arc::clone(&barrier);
        let admitted = Arc::clone(&admitted);
        let rejected = Arc::clone(&rejected);
        handles.push(std::thread::spawn(move || {
            let payload = if i % 2 == 0 {
                http_binary_response(vec![i as u8; 30])
            } else {
                Data::Bytes(vec![i as u8; 30])
            };
            barrier.wait();
            match done.try_complete(payload) {
                Ok(()) => {
                    admitted.fetch_add(1, Ordering::SeqCst);
                }
                Err(CompleteError::BudgetExceeded { completer, .. }) => {
                    rejected.fetch_add(1, Ordering::SeqCst);
                    if i % 2 == 0 {
                        completer.complete(http_error_response(
                            "binary response buffer budget exceeded",
                        ));
                    } else {
                        completer.complete(Data::Nil);
                    }
                }
                Err(CompleteError::Closed) => panic!("queue should be open"),
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(admitted.load(Ordering::SeqCst), 3);
    assert_eq!(rejected.load(Ordering::SeqCst), 5);
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 3,
            bytes: 90,
        }
    );

    let drained = shared.take_completions_for(1);
    assert_eq!(drained.len(), 8);
    drop(drained);
    assert_eq!(shared.usage(), CompletionUsage::default());
}

#[test]
fn drop_and_unwind_without_settle_release_charge_to_zero() {
    let shared = Arc::new(Shared::new(CompletionLimits::new(8, 1024)));
    shared.commit_generation(7);

    // Dropping an unsettled `Completer` in flight emits `Data::Nil` with zero binary charge.
    let dropped_in_flight = shared.job_for(7);
    assert!(dropped_in_flight.is_live());
    drop(dropped_in_flight);
    assert_eq!(shared.usage(), CompletionUsage::default());

    // Enqueue 3 binary completions, take them, and unwind midway through processing.
    for _ in 0..3 {
        shared
            .job_for(7)
            .try_complete(Data::Bytes(vec![1; 128]))
            .unwrap();
    }
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 3,
            bytes: 384,
        }
    );

    let batch = shared.take_completions_for(7);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        for (idx, item) in batch.into_iter().enumerate() {
            if idx == 1 {
                panic!("simulated panic during settlement");
            }
            drop(item);
        }
    }));
    assert!(unwound.is_err());
    assert_eq!(
        shared.usage(),
        CompletionUsage::default(),
        "RAII ChargeGuard must release all entries and bytes on unwind"
    );
}

#[test]
fn generation_bump_reaps_queued_payloads_even_while_old_completer_stays_alive() {
    let shared = Arc::new(Shared::new(CompletionLimits::new(2, 1024)));
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = Arc::clone(&wakes);
    shared.set_waker(Arc::new(move || {
        wakes_ref.fetch_add(1, Ordering::SeqCst);
    }));
    shared.commit_generation(1);

    // Keep an outstanding sibling `Completer` alive on a simulated slow worker thread.
    let stale_sibling = shared.job_for(1);
    let stale_drop_sibling = shared.job_for(1);
    let stale_reject_sibling = shared.job_for(1);
    assert!(stale_sibling.is_live());

    // Fill the entire budget under generation 1 without polling.
    shared
        .job_for(1)
        .try_complete(http_binary_response(vec![1; 512]))
        .unwrap();
    shared
        .job_for(1)
        .try_complete(Data::Bytes(vec![2; 512]))
        .unwrap();
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 2,
            bytes: 1024,
        }
    );
    assert_eq!(shared.queue_len(), 2);
    shared.take_dirty();
    let wakes_before_bump = wakes.load(Ordering::SeqCst);

    // Bump to generation 2 while all three generation-1 sibling `Completer`s are STILL alive.
    shared.commit_generation(2);
    assert_eq!(
        shared.usage(),
        CompletionUsage::default(),
        "queued payloads must drop immediately on generation bump"
    );
    assert_eq!(shared.queue_len(), 0);
    assert_eq!(shared.queue_capacity(), 0);
    assert!(!stale_sibling.is_live());

    // Stale `Completer` calls drop payloads immediately with 0 retained bytes, 0 wakes, 0 dirty.
    let res = stale_sibling.try_complete(http_binary_response(vec![9; 1024]));
    assert!(matches!(res, Err(CompleteError::Closed)));
    stale_reject_sibling.reject("late error");
    drop(stale_drop_sibling);

    assert_eq!(shared.usage(), CompletionUsage::default());
    assert_eq!(shared.queue_len(), 0);
    assert!(!shared.take_dirty(), "stale completers must not mark dirty");
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        wakes_before_bump,
        "stale completers must not trigger waker"
    );

    // Generation 2 immediately has the full budget available and is unaffected.
    let fresh = shared.job_for(2);
    assert!(fresh.is_live());
    fresh.try_complete(Data::Bytes(vec![7; 1024])).unwrap();
    assert_eq!(
        shared.usage(),
        CompletionUsage {
            entries: 1,
            bytes: 1024,
        }
    );
    let drained = shared.take_completions_for(2);
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].outcome, Ok(Data::Bytes(vec![7; 1024])));
    drop(drained);
    assert_eq!(shared.usage(), CompletionUsage::default());
}

#[test]
fn close_drops_payloads_and_waker_and_rejects_future_wakers_and_completions() {
    let shared = Arc::new(Shared::new(CompletionLimits::new(4, 1024)));
    let waker_dropped = Arc::new(AtomicUsize::new(0));
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let counter = DropCounter(Arc::clone(&waker_dropped));
    shared.set_waker(Arc::new(move || {
        let _keep = &counter;
    }));
    shared.commit_generation(1);

    let sibling = shared.job_for(1);
    shared
        .job_for(1)
        .try_complete(Data::Bytes(vec![5; 256]))
        .unwrap();
    assert_eq!(shared.usage().bytes, 256);

    shared.close();
    assert_eq!(shared.usage(), CompletionUsage::default());
    assert_eq!(shared.queue_len(), 0);
    assert_eq!(shared.queue_capacity(), 0);
    assert!(!shared.take_dirty());
    assert_eq!(waker_dropped.load(Ordering::SeqCst), 1);
    assert!(!sibling.is_live());

    // Setting a waker after close drops it immediately instead of retaining it.
    let late_counter = DropCounter(Arc::clone(&waker_dropped));
    shared.set_waker(Arc::new(move || {
        let _keep = &late_counter;
    }));
    assert_eq!(waker_dropped.load(Ordering::SeqCst), 2);

    assert!(matches!(
        sibling.try_complete(Data::Bytes(vec![6; 64])),
        Err(CompleteError::Closed)
    ));
    assert_eq!(shared.usage(), CompletionUsage::default());
}

#[test]
fn queue_shrinks_backing_capacity_with_hysteresis_after_burst() {
    let shared = Arc::new(Shared::new(CompletionLimits::new(64, 1024)));
    shared.commit_generation(1);
    let staging = shared.begin_staging(2);

    // Push a burst of 200 scalar completions on gen 1 and 2 completions on gen 2.
    for i in 0..200 {
        shared.job_for(1).complete(i as i64);
    }
    shared.job_for(2).complete(1001);
    shared.job_for(2).complete(1002);
    let peak_cap = shared.queue_capacity();
    assert!(peak_cap >= 202);

    // Committing gen 2 evicts 200 items, preserves FIFO order of gen 2's 2 items, and shrinks cap.
    staging.commit();
    assert_eq!(shared.queue_len(), 2);
    assert!(
        shared.queue_capacity() <= QUEUE_MIN_CAPACITY * 2,
        "expected shrunk capacity after burst eviction, got {}",
        shared.queue_capacity()
    );

    let drained = shared.take_completions_for(2);
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].outcome, Ok(Data::Integer(1001)));
    assert_eq!(drained[1].outcome, Ok(Data::Integer(1002)));
    assert_eq!(shared.queue_capacity(), 0);

    // Small retained capacity trims to 0 at rest via `trim()`.
    {
        let mut q = shared.completions.lock().unwrap();
        q.items.reserve(4);
    }
    assert!(shared.queue_capacity() >= 4);
    shared.trim();
    assert_eq!(shared.queue_capacity(), 0);
}

#[test]
#[cfg(feature = "compiler")]
fn script_end_to_end_binary_settlement_reload_reap_and_rollback() {
    let pending: Rc<RefCell<Vec<(u64, String, Completer)>>> = Rc::default();
    let pending_setup = Rc::clone(&pending);

    let options = ScriptOptions::new()
        .with_ui(false)
        .completion_limits(CompletionLimits::new(2, 64))
        .setup(move |host| {
            let p_http = Rc::clone(&pending_setup);
            let p_ws = Rc::clone(&pending_setup);
            let ctx = host.ctx();
            let svc = ctx.new_object(3);
            let fetch = ctx.async_fn("fetchBytes", move |ctx, _args, done| {
                p_http
                    .borrow_mut()
                    .push((ctx.vm_id(), "http".to_owned(), done));
                Ok(())
            });
            let read = ctx.async_fn("readBytes", move |ctx, _args, done| {
                p_ws.borrow_mut().push((ctx.vm_id(), "ws".to_owned(), done));
                Ok(())
            });
            let boot_ping = ctx.async_fn("bootPing", move |_ctx, _args, done| {
                // Synchronous completion during top-level module evaluation (staging phase).
                done.try_complete(Data::Bytes(vec![42, 43]))
                    .expect("staging completion must be accepted");
                Ok(())
            });
            ctx.obj_set_str(svc, "fetchBytes", fetch);
            ctx.obj_set_str(svc, "readBytes", read);
            ctx.obj_set_str(svc, "bootPing", boot_ping);
            host.register_module("@test/io", svc);
            Ok(())
        });

    let src_v1 = r#"
const io = require("@test/io");
const results = [];
module.exports = {
    version: 1,
    kick() {
        io.fetchBytes().then(r => {
            if (r.error) results.push("http-err:" + r.error);
            else results.push("http:" + r.status + ":" + (r.bytes instanceof Uint8Array) + ":" + r.bytes.length + ":" + r.bytes[0]);
        });
        io.readBytes().then(b => {
            if (b === null) results.push("ws:null");
            else results.push("ws:u8:" + (b instanceof Uint8Array) + ":" + b.length);
        });
        io.fetchBytes().then(r => {
            if (r.error) results.push("http2-err:" + r.error);
            else results.push("http2:" + r.bytes.length);
        });
    },
    kickOne() {
        io.readBytes().then(b => {
            results.push(b === null ? "late:null" : "late:" + b.length);
        });
    },
    results() { return results; },
};
"#;

    let script = Script::with_options("bounded_io", Sources::single(src_v1), options);
    assert!(script.error().is_none(), "boot: {:?}", script.error());
    let mut rt = runtime_for(script);
    rt.frame(0.0);

    // Exercise native Uint8Array settlement, zero-length Uint8Array vs null, and HTTP quota error.
    rt.state.call("kick", []).expect("kick");
    let mut batch: Vec<_> = pending.borrow_mut().drain(..).collect();
    assert_eq!(batch.len(), 3);
    let (_, _, c_http1) = batch.remove(0);
    let (_, _, c_ws_empty) = batch.remove(0);
    let (_, _, c_http2_over) = batch.remove(0);

    c_http1
        .try_complete(http_binary_response(vec![7, 8, 9]))
        .expect("http1 fits");
    c_ws_empty
        .try_complete(Data::Bytes(Vec::new()))
        .expect("zero-length ws fits as 2nd entry");
    assert_eq!(
        rt.state.completion_usage(),
        CompletionUsage {
            entries: 2,
            bytes: 3,
        }
    );

    // 3rd binary completion exceeds entry cap (2); fallback sends exact HTTP quota error text.
    match c_http2_over.try_complete(http_binary_response(vec![1; 4])) {
        Err(CompleteError::BudgetExceeded { completer, reason }) => {
            assert_eq!(reason, BudgetExceeded::Entries { limit: 2 });
            completer.complete(http_error_response(
                "binary response buffer budget exceeded",
            ));
        }
        other => panic!("expected BudgetExceeded, got {other:?}"),
    }

    // Poll settles Promises and releases exact charge to 0.
    rt.frame(0.016);
    assert_eq!(rt.state.completion_usage(), CompletionUsage::default());
    assert_eq!(
        rt.state.query("results", []).expect("results"),
        Data::List(vec![
            Data::from("http:200:true:3:7"),
            Data::from("ws:u8:true:0"),
            Data::from("http2-err:binary response buffer budget exceeded"),
        ])
    );

    // Failed reload while VM 1 holds a queued binary payload + VM 2 queues a staged payload then
    // throws: VM 2's staged payload is reaped and VM 1's payload stays intact.
    rt.state.call("kickOne", []).expect("kickOne");
    let (vm1_id, _, c_vm1_queued) = pending.borrow_mut().remove(0);
    c_vm1_queued
        .try_complete(Data::Bytes(vec![11; 32]))
        .expect("vm1 32 bytes fits");
    assert_eq!(
        rt.state.completion_usage(),
        CompletionUsage {
            entries: 1,
            bytes: 32,
        }
    );

    let bad_src = r#"
const io = require("@test/io");
io.bootPing();
throw new Error("boom during boot");
"#;
    assert!(rt.state.reload(Sources::single(bad_src)).is_err());
    assert_eq!(rt.state.vm_id(), Some(vm1_id));
    assert_eq!(
        rt.state.completion_usage(),
        CompletionUsage {
            entries: 1,
            bytes: 32,
        },
        "failed reload must drop staging bytes without touching live VM 1 bytes"
    );

    // Hold an unsettled sibling VM 1 `Completer` across a SUCCESSFUL reload whose entry module
    // synchronously completes a staged binary payload during `Reloading`.
    rt.state.call("kickOne", []).expect("kickOne sibling");
    let (_, _, stale_vm1) = pending.borrow_mut().remove(0);

    let src_v2 = r#"
const io = require("@test/io");
let bootLen = -1;
io.bootPing().then(b => { bootLen = b instanceof Uint8Array ? b.length : -2; });
module.exports = {
    bootLen() { return bootLen; },
};
"#;
    rt.state
        .reload(Sources::single(src_v2))
        .expect("v2 reload succeeds");
    // VM 1's 32-byte payload is immediately evicted; only VM 2's 2-byte `bootPing` remains!
    assert_eq!(
        rt.state.completion_usage(),
        CompletionUsage {
            entries: 1,
            bytes: 2,
        }
    );
    assert!(!stale_vm1.is_live());
    assert!(matches!(
        stale_vm1.try_complete(Data::Bytes(vec![99; 64])),
        Err(CompleteError::Closed)
    ));
    assert_eq!(
        rt.state.completion_usage(),
        CompletionUsage {
            entries: 1,
            bytes: 2,
        }
    );

    rt.frame(0.032);
    assert_eq!(rt.state.completion_usage(), CompletionUsage::default());
    assert_eq!(
        rt.state.query("bootLen", []).expect("bootLen"),
        Data::Integer(2)
    );
}

#[test]
#[cfg(feature = "compiler")]
fn script_drop_and_close_completions_immediately_reap_while_completer_is_alive() {
    let held: Rc<RefCell<Vec<Completer>>> = Rc::default();
    let held_setup = Rc::clone(&held);
    let options = ScriptOptions::new()
        .with_ui(false)
        .completion_limits(CompletionLimits::new(4, 1024))
        .setup(move |host| {
            let held = Rc::clone(&held_setup);
            let ctx = host.ctx();
            let fn_val = ctx.async_fn("pending", move |_ctx, _args, done| {
                held.borrow_mut().push(done);
                Ok(())
            });
            ctx.set_global("pending", fn_val);
            Ok(())
        });

    let src = "module.exports = { go() { pending(); pending(); } };";
    let script = Script::with_options("drop_reap", Sources::single(src), options);
    script.call("go", []).expect("go");
    let mut cs: Vec<_> = held.borrow_mut().drain(..).collect();
    let c1 = cs.remove(0);
    let c_alive = cs.remove(0);

    c1.try_complete(Data::Bytes(vec![0xAB; 512])).unwrap();
    assert_eq!(
        script.completion_usage(),
        CompletionUsage {
            entries: 1,
            bytes: 512,
        }
    );

    // Keep a handle to `Shared` via `c_alive`, drop `Script`, and confirm queue/bytes vanish.
    // Verify explicit pre-drop teardown via `close_completions()` first on a second script.
    let c_close_held: Rc<RefCell<Option<Completer>>> = Rc::default();
    let c_close_setup = Rc::clone(&c_close_held);
    let close_script = Script::with_options(
        "explicit_close",
        Sources::single("module.exports = { go() { p(); } };"),
        ScriptOptions::new()
            .with_ui(false)
            .completion_limits(CompletionLimits::new(2, 512))
            .setup(move |host| {
                let slot = Rc::clone(&c_close_setup);
                let ctx = host.ctx();
                let f = ctx.async_fn("p", move |_ctx, _args, done| {
                    *slot.borrow_mut() = Some(done);
                    Ok(())
                });
                ctx.set_global("p", f);
                Ok(())
            }),
    );
    close_script.call("go", []).unwrap();
    let c_close_a = c_close_held.borrow_mut().take().unwrap();
    close_script.call("go", []).unwrap();
    let c_close_b = c_close_held.borrow_mut().take().unwrap();
    c_close_a.try_complete(Data::Bytes(vec![1; 128])).unwrap();
    assert_eq!(close_script.completion_usage().bytes, 128);
    close_script.close_completions();
    assert_eq!(close_script.completion_usage(), CompletionUsage::default());
    assert!(!c_close_b.is_live());
    assert!(matches!(
        c_close_b.try_complete(Data::Bytes(vec![2; 128])),
        Err(CompleteError::Closed)
    ));

    // Keep a handle to `Shared` via `c_alive`, drop `Script`, and confirm queue/bytes vanish.
    let shared_probe = Arc::clone(&script.inner.shared);
    drop(script);
    assert_eq!(shared_probe.usage(), CompletionUsage::default());
    assert_eq!(shared_probe.queue_len(), 0);
    assert!(!c_alive.is_live());
    assert!(matches!(
        c_alive.try_complete(Data::Bytes(vec![0xCD; 512])),
        Err(CompleteError::Closed)
    ));
    assert_eq!(shared_probe.usage(), CompletionUsage::default());
}
