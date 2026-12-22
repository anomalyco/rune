#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::Duration;

use rune_core::rest_hooks::run_thread_rest_hooks;

use super::*;

fn make_job(generation: u64, word: &str, inbox: &Arc<worker::Inbox>) -> worker::Job {
    worker::Job { generation, words: vec![word.to_owned()], inbox: Arc::clone(inbox), wake: None }
}

fn collect_words(jobs: Vec<worker::Job>) -> Vec<String> {
    jobs.into_iter().flat_map(|j| j.words).collect()
}

fn recv_2s<T>(rx: &mpsc::Receiver<T>, label: &str) -> T {
    rx.recv_timeout(Duration::from_secs(2)).expect(label)
}

#[cfg(not(target_os = "windows"))]
fn wait_until(mut pred: impl FnMut() -> bool) -> bool {
    for _ in 0..500 {
        if pred() { return true; }
        std::thread::sleep(Duration::from_millis(10));
    }
    pred()
}

#[test]
fn checked_only_rest_does_not_initialize_words() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::spawn(|| {
        let g = generation();
        CHECKED.with_borrow_mut(|c| { c.reset(g); c.insert(1, Rc::from(&[(0usize, 4usize)][..])); c.sync_gauge(); });
        assert!(CHECKED_INIT.with(Cell::get) && REST_HOOK_REGISTERED.with(Cell::get) && !WORDS_INIT.with(Cell::get));
        run_thread_rest_hooks();
        CHECKED.with_borrow(|c| {
            assert!(c.entries.is_empty() && c.entries.capacity() == 0);
            assert_eq!((c.backing_bytes(), c.gauge.bytes()), (0, 0));
        });
        assert!(!WORDS_INIT.with(Cell::get), "rest must not lazily initialize WORDS");
    })
    .join()
    .expect("checked-only rest thread panicked");
}

#[test]
fn thread_rest_hook_clears_checked_and_words_resets_gauges_and_rechecks() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::spawn(|| {
        let (g, key) = (generation(), revision::hash_str("hello"));
        let checked_bytes = CHECKED.with_borrow_mut(|c| {
            c.reset(g);
            c.insert(key, Rc::from(&[(0usize, 5usize)][..]));
            c.sync_gauge();
            c.backing_bytes()
        });
        assert_eq!(&*misspelled("hello", None), &[(0usize, 5usize)][..]);
        let (words_bytes, old_inbox) = WORDS.with_borrow_mut(|w| {
            w.reset(g);
            w.insert_known(Box::from("hello"), Box::from(&[(0u32, 5u32)][..]));
            w.insert_line(key, Box::from(&[(0u32, 5u32)][..]));
            w.insert_asked(Box::from("pending"));
            w.inbox.push_batch(g, vec![(Box::from("pending"), Box::from(&[(0u32, 7u32)][..]))]);
            w.sync_gauge();
            (w.backing_bytes(), Arc::clone(&w.inbox))
        });
        assert!(checked_bytes > 0 && words_bytes > 0);
        if procwatch::gauges_enabled() {
            CHECKED.with_borrow(|c| assert_eq!(c.gauge.bytes(), checked_bytes));
            WORDS.with_borrow(|w| assert_eq!(w.gauge.bytes(), words_bytes));
            assert!(SPELL_CACHES_GAUGE.get() >= (checked_bytes + words_bytes) as i64);
        }

        run_thread_rest_hooks();

        CHECKED.with_borrow(|c| {
            assert!(c.entries.is_empty() && c.entries.capacity() == 0 && c.get(&key).is_none());
            assert_eq!((c.backing_bytes(), c.gauge.bytes()), (0, 0));
        });
        WORDS.with_borrow(|w| {
            assert!(w.known.is_empty() && w.known.capacity() == 0);
            assert!(w.lines.is_empty() && w.lines.capacity() == 0);
            assert!(w.asked.is_empty() && w.asked.capacity() == 0);
            assert_eq!((w.backing_bytes(), w.gauge.bytes()), (0, 0));
            assert!(!Arc::ptr_eq(&w.inbox, &old_inbox));
        });
        assert!(old_inbox.take_all().is_empty() && SPELL_CACHES_GAUGE.get() >= 0);

        // Re-entrant rest while borrowed skips cleanly via try_borrow_mut without panicking.
        CHECKED.with_borrow_mut(|c| { c.insert(key, Rc::from(&[(0usize, 5usize)][..])); c.sync_gauge(); });
        WORDS.with_borrow_mut(|w| { w.insert_known(Box::from("keep"), Parts::default()); w.sync_gauge(); });
        CHECKED.with_borrow(|_| WORDS.with_borrow(|_| run_thread_rest_hooks()));
        CHECKED.with_borrow(|c| assert!(c.get(&key).is_some()));
        WORDS.with_borrow(|w| assert!(w.known.contains_key("keep")));
        run_thread_rest_hooks();
        CHECKED.with_borrow(|c| assert!(c.entries.is_empty() && c.gauge.bytes() == 0));
        WORDS.with_borrow(|w| assert!(w.known.is_empty() && w.gauge.bytes() == 0));

        // Next query after rest must not return the stale cached entry.
        #[cfg(not(target_os = "windows"))]
        assert!(misspelled("hello", None).is_empty());
        #[cfg(all(target_os = "linux", feature = "hunspell"))]
        WORDS.with_borrow(|w| assert!(w.asked.contains("hello") || w.known.contains_key("hello")));
    })
    .join()
    .expect("rest cache thread panicked");

    #[cfg(not(target_os = "windows"))]
    {
        worker::on_global_rest();
        assert!(wait_until(|| !worker::is_started()));
    }
}

#[test]
fn run_with_keep_alive_clears_once_and_parks_without_periodic_wakeups() {
    let inbox = worker::Inbox::new();
    let ((tx, rx), (batch_tx, batch_rx), (rest_tx, rest_rx)) = (mpsc::channel(), mpsc::channel(), mpsc::channel());
    let handle = std::thread::spawn(move || {
        worker::run_with(
            rx, Duration::from_millis(20), true,
            |jobs| { batch_tx.send(collect_words(jobs)).ok(); },
            || { rest_tx.send(()).ok(); },
            |_| worker::ExitOutcome::Exit,
        );
    });
    tx.send(worker::Cmd::Job(make_job(1, "first", &inbox))).expect("send first");
    assert_eq!(recv_2s(&batch_rx, "first batch"), vec!["first"]);
    recv_2s(&rest_rx, "idle timeout clear");
    assert_eq!(rest_rx.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout));
    tx.send(worker::Cmd::Job(make_job(1, "second", &inbox))).expect("send second");
    assert_eq!(recv_2s(&batch_rx, "second batch"), vec!["second"]);
    tx.send(worker::Cmd::Rest).expect("send rest");
    recv_2s(&rest_rx, "explicit rest clear");
    tx.send(worker::Cmd::Rest).expect("send duplicate rest");
    assert_eq!(rest_rx.recv_timeout(Duration::from_millis(60)), Err(mpsc::RecvTimeoutError::Timeout));
    drop(tx);
    handle.join().expect("keep-alive worker panicked");
}

#[test]
fn run_with_recovers_concurrent_job_and_exits_on_rest() {
    let inbox = worker::Inbox::new();
    let ((tx, rx), (batch_tx, batch_rx)) = (mpsc::channel(), mpsc::channel());
    let (rest_calls, exit_calls) = (Arc::new(AtomicUsize::new(0)), AtomicUsize::new(0));
    let (rest_seen, tx_race, inbox_race) = (Arc::clone(&rest_calls), tx.clone(), Arc::clone(&inbox));
    tx.send(worker::Cmd::Rest).expect("send rest");
    tx.send(worker::Cmd::Job(make_job(1, "woke", &inbox))).expect("send woke");
    let handle = std::thread::spawn(move || {
        worker::run_with(
            rx, Duration::from_millis(15), false,
            |jobs| { batch_tx.send(collect_words(jobs)).ok(); },
            || { rest_seen.fetch_add(1, Ordering::AcqRel); },
            |rx| {
                if exit_calls.fetch_add(1, Ordering::AcqRel) == 0 {
                    tx_race.send(worker::Cmd::Rest).ok();
                    tx_race.send(worker::Cmd::Job(make_job(1, "raced", &inbox_race))).ok();
                }
                loop {
                    match rx.try_recv() {
                        Ok(worker::Cmd::Job(job)) => return worker::ExitOutcome::Continue(job),
                        Ok(worker::Cmd::Rest) => continue,
                        Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => return worker::ExitOutcome::Exit,
                    }
                }
            },
        );
    });
    assert_eq!(recv_2s(&batch_rx, "woke batch"), vec!["woke"]);
    assert_eq!(recv_2s(&batch_rx, "raced batch"), vec!["raced"]);
    handle.join().expect("exit worker panicked");
    assert_eq!(rest_calls.load(Ordering::Acquire), 0);

    let ((tx2, rx2), (batch_tx2, batch_rx2), rest_seen2) = (mpsc::channel(), mpsc::channel(), Arc::clone(&rest_calls));
    tx2.send(worker::Cmd::Job(make_job(1, "last", &inbox))).expect("send last");
    tx2.send(worker::Cmd::Rest).expect("send rest");
    std::thread::spawn(move || {
        worker::run_with(
            rx2, Duration::from_secs(60), false,
            |jobs| { batch_tx2.send(collect_words(jobs)).ok(); },
            || { rest_seen2.fetch_add(1, Ordering::AcqRel); },
            |_| worker::ExitOutcome::Exit,
        );
    })
    .join()
    .expect("rest-exit worker panicked");
    assert_eq!(recv_2s(&batch_rx2, "last batch"), vec!["last"]);
    assert_eq!(rest_calls.load(Ordering::Acquire), 1);
}

#[cfg(not(target_os = "windows"))]
#[test]
fn worker_exits_on_rest_ignores_stale_id_and_respawns() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    worker::on_global_rest();
    assert!(wait_until(|| !worker::is_started()));
    let (inbox1, mut got1) = (worker::Inbox::new(), Vec::new());
    assert!(!worker::ask(generation(), Vec::new(), &inbox1, None) && !worker::is_started());
    assert!(worker::ask(generation(), vec!["hello".into()], &inbox1, None));
    assert!(wait_until(|| { got1.extend(inbox1.take_all()); !got1.is_empty() }));
    assert_eq!(&*got1[0].1, "hello");
    assert!(worker::is_started());

    let (_tx_empty, rx_empty) = mpsc::channel();
    assert!(matches!(worker::try_claim_exit(0, &rx_empty), worker::ExitOutcome::Exit));
    assert!(worker::is_started(), "stale worker id must not clear active handle");
    let (tx_race, rx_race) = mpsc::channel();
    tx_race.send(worker::Cmd::Rest).expect("send rest");
    tx_race.send(worker::Cmd::Job(make_job(1, "race", &inbox1))).expect("send race");
    match worker::try_claim_exit(0, &rx_race) {
        worker::ExitOutcome::Continue(job) => assert_eq!(job.words, vec!["race"]),
        worker::ExitOutcome::Exit => panic!("expected queued job to prevent exit"),
    }

    worker::on_global_rest();
    assert!(wait_until(|| !worker::is_started()), "worker must exit on global rest");
    let (inbox2, mut got2) = (worker::Inbox::new(), Vec::new());
    assert!(worker::ask(generation(), vec!["world".into()], &inbox2, None));
    assert!(wait_until(|| { got2.extend(inbox2.take_all()); !got2.is_empty() }));
    assert_eq!(&*got2[0].1, "world");
    worker::on_global_rest();
    assert!(wait_until(|| !worker::is_started()));
}

#[test]
fn linux_rest_clear_drops_dicts_and_preserves_learned() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Guard(std::path::PathBuf);
    impl Drop for Guard { fn drop(&mut self) { std::fs::remove_dir_all(&self.0).ok(); } }
    let dir = Guard(std::env::temp_dir().join(format!("rune-spell-rest-test-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).expect("create temp dir");
    std::fs::write(dir.0.join("en_US.aff"), b"SET UTF-8\nTRY esianrtolcdugmphbyfvkwz'\nSFX S Y 1\nSFX S 0 s .\n").expect("write aff");
    std::fs::write(dir.0.join("en_US.dic"), b"5\nhello\nworld\ncat/S\ndon't\nspelling\n").expect("write dic");
    let (backend, active) = (linux::LinuxBackend::with_dirs(vec![dir.0.clone()], vec!["en-US".into()]), vec!["en-US".to_owned()]);
    assert_eq!(backend.misspelled(1, &active, "hello helo", || 1), vec![(6, 10)]);
    assert_eq!(backend.loaded_tags(), vec!["en-US"]);
    backend.learn("helo");
    backend.rest_clear();
    assert!(backend.loaded_tags().is_empty(), "rest_clear must drop loaded dictionaries");
    assert!(backend.misspelled(1, &active, "hello helo", || 1).is_empty());
    assert_eq!(backend.misspelled(1, &active, "hello wrld", || 1), vec![(6, 10)]);
    assert_eq!(backend.loaded_tags(), vec!["en-US"]);
    #[cfg(all(target_os = "linux", feature = "hunspell"))]
    linux::clear_dicts_on_rest();
}
