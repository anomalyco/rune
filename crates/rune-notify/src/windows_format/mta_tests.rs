use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use super::*;

struct TestApartmentGuard {
    uninit_count: Arc<AtomicUsize>,
    uninit_tx: mpsc::SyncSender<()>,
    _not_send: PhantomData<*const ()>,
}

impl Drop for TestApartmentGuard {
    fn drop(&mut self) {
        self.uninit_count.fetch_add(1, Ordering::SeqCst);
        self.uninit_tx.send(()).ok();
    }
}

#[test]
fn mta_dispatcher_reuses_single_background_thread_and_keeps_apartment_alive() {
    let dispatcher = Arc::new(MtaDispatcher::new());
    let init_count = Arc::new(AtomicUsize::new(0));
    let uninit_count = Arc::new(AtomicUsize::new(0));
    let (uninit_tx, uninit_rx) = mpsc::sync_channel::<()>(1);

    let make_enter = || {
        let inits = Arc::clone(&init_count);
        let uninits = Arc::clone(&uninit_count);
        let tx = uninit_tx.clone();
        move || {
            inits.fetch_add(1, Ordering::SeqCst);
            Some(TestApartmentGuard {
                uninit_count: uninits,
                uninit_tx: tx,
                _not_send: PhantomData,
            })
        }
    };

    let caller_tid = std::thread::current().id();
    let tid1 = dispatcher
        .run_sync("test-mta-worker", make_enter(), || {
            std::thread::current().id()
        })
        .expect("first sync task succeeds");
    assert_ne!(tid1, caller_tid);
    assert_eq!(init_count.load(Ordering::SeqCst), 1);
    assert_eq!(uninit_count.load(Ordering::SeqCst), 0);

    let dispatcher_clone = Arc::clone(&dispatcher);
    let enter_second = make_enter();
    let tid2 = std::thread::spawn(move || {
        let other_caller = std::thread::current().id();
        let worker_tid = dispatcher_clone
            .run_sync("test-mta-worker", enter_second, || {
                std::thread::current().id()
            })
            .expect("second sync task succeeds");
        assert_ne!(worker_tid, other_caller);
        worker_tid
    })
    .join()
    .expect("helper thread panicked");

    assert_eq!(tid1, tid2);
    assert_eq!(init_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        uninit_count.load(Ordering::SeqCst),
        0,
        "apartment must stay initialized across calls"
    );

    drop(dispatcher);
    assert_eq!(
        uninit_rx.recv_timeout(Duration::from_secs(5)),
        Ok(()),
        "apartment guard drops cleanly once dispatcher is dropped"
    );
    assert_eq!(uninit_count.load(Ordering::SeqCst), 1);
}

#[test]
fn mta_dispatcher_handles_spawn_failure_gracefully_and_recovers() {
    let dispatcher = MtaDispatcher::new();
    let failing_spawn =
        |_: &'static str, _: Box<dyn FnOnce() + Send + 'static>| -> std::io::Result<()> {
            Err(std::io::Error::other("simulated OS thread limit"))
        };

    assert_eq!(
        dispatcher.run_sync_with("test-mta-spawn-fail", || Some(()), failing_spawn, || 42),
        None
    );

    let ran = Arc::new(AtomicUsize::new(0));
    let ran_async = Arc::clone(&ran);
    let err_async = dispatcher.try_run_async_with(
        "test-mta-spawn-fail",
        || Some(()),
        failing_spawn,
        Box::new(move || {
            ran_async.fetch_add(1, Ordering::SeqCst);
        }),
    );
    assert!(err_async.is_err());

    let ran_sync = Arc::clone(&ran);
    let err_sync = dispatcher.try_run_sync_unit_with(
        "test-mta-spawn-fail",
        || Some(()),
        failing_spawn,
        Box::new(move || {
            ran_sync.fetch_add(1, Ordering::SeqCst);
        }),
    );
    assert!(err_sync.is_err());
    assert_eq!(ran.load(Ordering::SeqCst), 0);

    // Transient spawn failure leaves the slot `Unstarted`, so a later call recovers cleanly.
    assert_eq!(
        dispatcher.run_sync("test-mta-recover", || Some(()), || 99),
        Some(99)
    );
}

#[test]
fn mta_dispatcher_disables_after_apartment_init_failure() {
    let dispatcher = MtaDispatcher::new();
    let spawn_attempts = Arc::new(AtomicUsize::new(0));

    let counting_spawn = |name: &'static str, body: Box<dyn FnOnce() + Send + 'static>| {
        spawn_attempts.fetch_add(1, Ordering::SeqCst);
        spawn_os_thread(name, body)
    };

    assert_eq!(
        dispatcher.run_sync_with("test-mta-apt-fail", || None::<()>, counting_spawn, || 1),
        None
    );
    assert_eq!(spawn_attempts.load(Ordering::SeqCst), 1);

    // Subsequent calls return `None`/`Err` immediately without spawning additional doomed
    // threads.
    assert_eq!(
        dispatcher.run_sync_with("test-mta-apt-fail", || Some(()), counting_spawn, || 2),
        None
    );
    assert!(
        dispatcher
            .try_run_async_with(
                "test-mta-apt-fail",
                || Some(()),
                counting_spawn,
                Box::new(|| {}),
            )
            .is_err()
    );
    assert_eq!(spawn_attempts.load(Ordering::SeqCst), 1);
}

#[test]
fn mta_dispatcher_catches_task_panic_and_keeps_worker_alive() {
    let dispatcher = MtaDispatcher::new();
    let uninit_count = Arc::new(AtomicUsize::new(0));
    let (uninit_tx, _uninit_rx) = mpsc::sync_channel::<()>(1);
    let uninits = Arc::clone(&uninit_count);

    let tid_before = dispatcher
        .run_sync(
            "test-mta-panic",
            move || {
                Some(TestApartmentGuard {
                    uninit_count: uninits,
                    uninit_tx,
                    _not_send: PhantomData,
                })
            },
            || std::thread::current().id(),
        )
        .expect("initial task succeeds");

    let panicked: Option<usize> = dispatcher.run_sync("test-mta-panic", || Some(()), || {
        panic!("simulated WinRT task panic");
    });
    assert_eq!(panicked, None);

    let tid_after = dispatcher
        .run_sync("test-mta-panic", || Some(()), || std::thread::current().id())
        .expect("worker must remain alive after catching panic");
    assert_eq!(tid_before, tid_after);
    assert_eq!(uninit_count.load(Ordering::SeqCst), 0);
}

#[test]
fn mta_dispatcher_supports_same_thread_reentrancy_and_async_tasks() {
    let dispatcher = Arc::new(MtaDispatcher::new());
    let nested_dispatcher = Arc::clone(&dispatcher);

    let (outer_tid, inner_val, unit_ran) = dispatcher
        .run_sync("test-mta-reentrant", || Some(()), move || {
            let outer_tid = std::thread::current().id();
            let inner_val = nested_dispatcher
                .run_sync("test-mta-reentrant", || Some(()), move || {
                    assert_eq!(std::thread::current().id(), outer_tid);
                    7usize
                })
                .expect("nested run_sync must execute inline without deadlocking");
            let flag = Arc::new(AtomicUsize::new(0));
            let flag_inner = Arc::clone(&flag);
            assert!(
                nested_dispatcher
                    .try_run_sync_unit(
                        "test-mta-reentrant",
                        || Some(()),
                        Box::new(move || {
                            assert_eq!(std::thread::current().id(), outer_tid);
                            flag_inner.store(1, Ordering::SeqCst);
                        }),
                    )
                    .is_ok()
            );
            (outer_tid, inner_val, flag.load(Ordering::SeqCst))
        })
        .expect("outer task succeeds");

    assert_eq!(inner_val, 7);
    assert_eq!(unit_ran, 1);

    let (done_tx, done_rx) = mpsc::sync_channel(1);
    assert!(
        dispatcher
            .try_run_async(
                "test-mta-reentrant",
                || Some(()),
                Box::new(move || {
                    done_tx.send(std::thread::current().id()).ok();
                }),
            )
            .is_ok()
    );
    assert_eq!(
        done_rx.recv_timeout(Duration::from_secs(5)),
        Ok(outer_tid)
    );
}
