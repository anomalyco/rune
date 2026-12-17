use std::sync::mpsc;
use std::time::Duration;

use super::OnDemandWorker;

fn run_boxed(job: Box<dyn FnOnce() + Send>) {
    job();
}

#[test]
fn concurrent_enqueue_is_never_dropped_when_startup_spawn_fails() {
    static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> =
        OnDemandWorker::new("rune-fb-spawn-fail");
    let (in_spawn_tx, in_spawn_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (ran_tx, ran_rx) = mpsc::channel();

    let failing = std::thread::spawn(move || {
        WORKER.enqueue_with(
            Box::new(|| unreachable!("failed startup job must never run")),
            run_boxed,
            drop,
            move |_, _task| {
                in_spawn_tx.send(()).ok();
                release_rx.recv_timeout(Duration::from_secs(2)).ok();
                false
            },
        )
    });

    in_spawn_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first caller must enter startup spawn");

    let concurrent = std::thread::spawn(move || {
        WORKER.enqueue(
            Box::new(move || {
                ran_tx.send(()).ok();
            }),
            run_boxed,
            drop,
        )
    });

    std::thread::sleep(Duration::from_millis(20));
    release_tx.send(()).ok();

    assert!(
        !failing.join().expect("failing thread must not panic"),
        "failed startup spawn must return false"
    );
    assert!(
        concurrent.join().expect("concurrent thread must not panic"),
        "concurrent caller must spawn its own worker after the first startup fails"
    );
    ran_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("acknowledged concurrent job must execute and never be dropped");
}

#[test]
fn concurrent_enqueue_returns_false_when_its_own_spawn_also_fails() {
    static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> =
        OnDemandWorker::new("rune-fb-spawn-fail2");
    let (in_spawn_tx, in_spawn_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let first = std::thread::spawn(move || {
        WORKER.enqueue_with(
            Box::new(|| unreachable!("first failed job must never run")),
            run_boxed,
            drop,
            move |_, _task| {
                in_spawn_tx.send(()).ok();
                release_rx.recv_timeout(Duration::from_secs(2)).ok();
                false
            },
        )
    });

    in_spawn_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first caller must enter startup spawn");

    let second = std::thread::spawn(move || {
        WORKER.enqueue_with(
            Box::new(|| unreachable!("second failed job must never run")),
            run_boxed,
            drop,
            |_, _task| false,
        )
    });

    std::thread::sleep(Duration::from_millis(20));
    release_tx.send(()).ok();

    assert!(!first.join().expect("first thread must not panic"));
    assert!(!second.join().expect("second thread must not panic"));
    assert!(!WORKER.is_running());
}

#[test]
fn panic_with_failed_respawn_drains_and_notifies_all_queued_jobs() {
    struct Job {
        id: usize,
        run: Box<dyn FnOnce() + Send>,
        on_abort: mpsc::Sender<usize>,
    }

    fn run_job(job: Job) {
        (job.run)();
    }

    fn abort_job(job: Job) {
        job.on_abort.send(job.id).ok();
    }

    static WORKER: OnDemandWorker<Job> = OnDemandWorker::new("rune-fb-respawn-fail");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (aborted_tx, aborted_rx) = mpsc::channel();
    let (after_tx, after_rx) = mpsc::channel();

    assert!(WORKER.enqueue_with(
        Job {
            id: 1,
            run: Box::new(move || {
                started_tx.send(()).ok();
                release_rx.recv_timeout(Duration::from_secs(2)).ok();
                panic!("simulated panic before failed respawn");
            }),
            on_abort: aborted_tx.clone(),
        },
        run_job,
        abort_job,
        |name, task| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    task.worker.worker_loop_with(task.run, task.on_abort, |_, _| false);
                })
                .is_ok()
        },
    ));

    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first job must start");

    for id in [2usize, 3usize] {
        assert!(WORKER.enqueue(
            Job {
                id,
                run: Box::new(|| unreachable!("abandoned queued job must not execute")),
                on_abort: aborted_tx.clone(),
            },
            run_job,
            abort_job,
        ));
    }
    release_tx.send(()).ok();

    let first_aborted = aborted_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first queued job must receive abort notification");
    let second_aborted = aborted_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("second queued job must receive abort notification");
    assert_eq!([first_aborted, second_aborted], [2, 3]);
    assert!(
        aborted_rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "only queued jobs behind the panicking job must be aborted"
    );
    assert!(!WORKER.is_running());

    assert!(WORKER.enqueue(
        Job {
            id: 4,
            run: Box::new(move || {
                after_tx.send(4usize).ok();
            }),
            on_abort: aborted_tx,
        },
        run_job,
        abort_job,
    ));
    assert_eq!(
        after_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("new job after drain must run"),
        4
    );
}
