use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

/// A waker that counts its calls.
fn counter() -> (Waker, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    (Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }), wakes)
}

fn pool() -> Arc<Limiter> {
    Limiter::new(4)
}

fn latest<T: Send + 'static>() -> (Latest<T>, Arc<AtomicUsize>) {
    let (waker, wakes) = counter();
    (Latest::on(pool(), Some(waker)), wakes)
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = crate::time::now() + Duration::from_secs(5);
    while !done() {
        assert!(crate::time::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Holds a request's work, once started, until the test opens the gate.
struct Gate { open: mpsc::Sender<()>, started: Arc<AtomicUsize> }

fn gate() -> (Gate, impl FnOnce() + Send + 'static) {
    let (open, wait) = mpsc::channel();
    let started = Arc::new(AtomicUsize::new(0));
    let flag = started.clone();
    (Gate { open, started }, move || { flag.store(1, Ordering::SeqCst); wait.recv().ok(); })
}

impl Gate {
    fn wait_started(&self) {
        eventually("the work starts", || self.started.load(Ordering::SeqCst) == 1);
    }
    fn open(&self) {
        self.open.send(()).unwrap();
    }
}

/// A slot with a counting waker, and a request waiting on it that answers `n`.
fn slot() -> (Slot<u32>, Arc<AtomicUsize>) {
    let (waker, wakes) = counter();
    (Slot::new(Some(waker)), wakes)
}

fn ask(slot: &mut Slot<u32>, n: u32) {
    slot.wait(crate::time::now(), Box::new(move || Some(n)));
}

/// Starts the waiting request and returns its attempt.
fn start(slot: &mut Slot<u32>) -> Attempt {
    slot.start().expect("a waiting request").attempt
}

fn settled(slot: &Slot<u32>) -> Option<Option<u32>> {
    match &slot.request { Request::Settled(answer) => Some(*answer), _ => None }
}

#[test]
fn an_answer_lands_only_while_its_attempt_still_runs() {
    let (mut slot, _) = slot();
    ask(&mut slot, 1);
    let first = start(&mut slot);
    ask(&mut slot, 2);
    assert_eq!(slot.land(first, Ok(Some(1))).1, Some(1), "superseded returns stale answer");
    assert!(matches!(slot.request, Request::Waiting(_)), "the newer request still waits");
    let second = start(&mut slot);
    assert!(slot.land(first, Ok(Some(1))).0.is_none(), "a stale answer can't land on a newer run");
    assert!(slot.land(second, Ok(Some(2))).0.is_some(), "the newest wakes");
    assert_eq!(settled(&slot), Some(Some(2)));
    assert!(slot.land(second, Ok(Some(3))).0.is_none(), "and lands once");
    assert_eq!(settled(&slot), Some(Some(2)));
}

#[test]
fn an_answer_after_a_cancel_changes_nothing() {
    let (mut slot, _) = slot();
    ask(&mut slot, 1);
    let running = start(&mut slot);
    slot.cancel();
    assert_eq!(slot.land(running, Ok(Some(1))).1, Some(1));
    assert_eq!(settled(&slot), Some(None));
    ask(&mut slot, 2);
    slot.cancel();
    assert!(slot.start().is_none(), "a cancelled request never starts");
}

#[test]
fn a_waiting_request_starts_once_and_drops_the_untaken_answer() {
    let (mut slot, _) = slot();
    ask(&mut slot, 1);
    let first = start(&mut slot);
    assert!(slot.start().is_none(), "already running");
    drop(slot.land(first, Ok(Some(1))));
    ask(&mut slot, 2);
    assert_eq!(settled(&slot), None, "the newer request drops the untaken answer");
}

#[test]
fn nothing_or_a_panic_settles_without_a_wake() {
    let (mut slot, wakes) = slot();
    ask(&mut slot, 1);
    let a = start(&mut slot);
    assert!(slot.land(a, Ok(None)).0.is_none());
    assert_eq!(settled(&slot), Some(None));
    ask(&mut slot, 2);
    let b = start(&mut slot);
    assert!(slot.land(b, Err(())).0.is_none());
    assert_eq!(settled(&slot), Some(None));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn the_newest_answer_wins_when_an_older_one_finishes_last() {
    let (search, wakes) = latest::<String>();
    let (open_a, wait_a) = gate();
    let a_done = Arc::new(AtomicUsize::new(0));
    let done = a_done.clone();
    search.request("a", move |q| { wait_a(); done.fetch_add(1, Ordering::SeqCst); q.to_owned() });
    open_a.wait_started();
    search.request("ab", |q| q.to_owned());
    eventually("ab lands", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(search.take().as_deref(), Some("ab"));

    open_a.open();
    search.wait_landings(2);
    assert_eq!(a_done.load(Ordering::SeqCst), 1);
    assert_eq!(search.take(), None, "the older answer is dropped");
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "and wakes nothing");
}

#[test]
fn a_newer_request_drops_an_answer_not_yet_taken() {
    let (search, wakes) = latest::<&str>();
    search.request("a", |q| q);
    eventually("a lands", || wakes.load(Ordering::SeqCst) == 1);
    let (open, wait) = gate();
    search.request("ab", move |q| { wait(); q });
    assert_eq!(search.take(), None, "a is no longer the newest ask");
    assert!(search.is_pending());
    open.open();
    eventually("ab lands", || wakes.load(Ordering::SeqCst) == 2);
    assert_eq!(search.take(), Some("ab"));
    assert!(!search.is_pending());
}

#[test]
fn an_answer_is_taken_once_and_each_landing_wakes_once() {
    let (search, wakes) = latest::<usize>();
    for n in 1..=20 {
        search.request(n, |n| n * 10);
        eventually("the answer lands", || wakes.load(Ordering::SeqCst) == n);
        assert_eq!(search.take(), Some(n * 10));
        assert_eq!(search.take(), None, "taken once");
    }
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(wakes.load(Ordering::SeqCst), 20, "one wake per answer");
}

#[test]
fn debounce_runs_only_the_last_request_of_a_burst_after_a_quiet_wait() {
    let (waker, wakes) = counter();
    // Long enough that a loaded test machine can't stretch the 10 ms gaps past it.
    let quiet = Duration::from_millis(250);
    let search = Latest::on(pool(), Some(waker)).debounce(quiet);
    let ran = Arc::new(Mutex::new(Vec::new()));
    let start = crate::time::now();
    let mut last = Duration::ZERO;
    for q in ["a", "ab", "abc"] {
        let ran = ran.clone();
        last = start.elapsed();
        search.request(q, move |q| { ran.lock().unwrap().push((q, start.elapsed())); q });
        std::thread::sleep(Duration::from_millis(10));
    }
    eventually("abc lands", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(search.take(), Some("abc"));
    let ran = ran.lock().unwrap();
    assert_eq!(ran.iter().map(|(q, _)| *q).collect::<Vec<_>>(), ["abc"], "superseded requests never ran");
    // The wait restarted on each key, so it counts from the last request.
    assert!(ran[0].1 >= last + quiet, "started after the quiet wait: {:?} (last asked at {last:?})", ran[0].1);
}

#[test]
fn debounce_waits_before_a_lone_request() {
    let (waker, wakes) = counter();
    let search = Latest::on(pool(), Some(waker)).debounce(Duration::from_millis(30));
    let start = crate::time::now();
    search.request((), move |_| start.elapsed());
    assert!(search.is_pending());
    eventually("it lands", || wakes.load(Ordering::SeqCst) == 1);
    assert!(search.take().unwrap() >= Duration::from_millis(30));
}

#[test]
fn cancel_drops_pending_and_running_requests() {
    let (waker, wakes) = counter();
    let search = Latest::on(pool(), Some(waker)).debounce(Duration::from_millis(20));
    let (open, wait) = gate();
    let finished = Arc::new(AtomicUsize::new(0));
    let done = finished.clone();
    search.request((), move |_| { wait(); done.fetch_add(1, Ordering::SeqCst); 1 });
    open.wait_started();
    search.cancel();
    assert!(!search.is_pending());
    open.open();
    eventually("the running work finishes", || finished.load(Ordering::SeqCst) == 1);

    let ran = Arc::new(AtomicUsize::new(0));
    let counted = ran.clone();
    search.request((), move |_| { counted.fetch_add(1, Ordering::SeqCst); 2 });
    search.cancel();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(ran.load(Ordering::SeqCst), 0, "a debounced request cancelled before it started never runs");
    assert_eq!((search.take(), wakes.load(Ordering::SeqCst)), (None, 0), "nothing lands or wakes");
}

#[test]
fn dropping_it_cancels_and_nothing_wakes_after() {
    let (search, wakes) = latest::<u32>();
    let (open, wait) = gate();
    let finished = Arc::new(AtomicUsize::new(0));
    let done = finished.clone();
    search.request((), move |_| { wait(); done.fetch_add(1, Ordering::SeqCst); 1 });
    open.wait_started();
    let probe = search.land_probe();
    drop(search);
    open.open();
    probe.wait(1);
    assert_eq!(finished.load(Ordering::SeqCst), 1);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn a_panicking_request_settles_and_the_worker_carries_on() {
    let limiter = Limiter::new(1);
    let (waker, wakes) = counter();
    let search = Latest::on(limiter.clone(), Some(waker));
    search.request((), |_| -> u32 { panic!("search failed") });
    eventually("the panic settles it", || !search.is_pending());
    search.request((), |_| 7);
    eventually("the next lands", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(search.take(), Some(7));
    eventually("active slot drains", || limiter.active() == 0);
}

/// One request per keystroke across several lists, some slow: concurrency never grows past the
/// limiter cap, and all active slots drain to zero once idle.
#[test]
fn requests_respect_concurrency_cap_and_drain_when_idle() {
    let limiter = Limiter::new(2);
    let lists: Vec<_> = (0..3).map(|_| Latest::on(limiter.clone(), None)).collect();
    for key in 0..200u64 {
        let list = &lists[key as usize % 3];
        list.request(key, move |k| {
            if k % 50 == 0 { std::thread::sleep(Duration::from_millis(5)); }
            k
        });
        assert!(limiter.active() <= 2);
    }
    eventually("every list settles", || lists.iter().all(|l| !l.is_pending()));
    assert_eq!(lists[197 % 3].take(), Some(197));
    eventually("all active slots drain", || limiter.active() == 0);
}

/// Debounced requests wait on the shared lazy timer without occupying concurrency slots.
#[test]
fn debounced_requests_do_not_hold_concurrency_slots_while_waiting() {
    let limiter = Limiter::new(1);
    let slow = Latest::<u32>::on(limiter.clone(), None).debounce(Duration::from_secs(60));
    slow.request(1, |n| n);
    assert!(slow.is_pending());
    assert_eq!(limiter.active(), 0, "debouncing must not occupy a worker slot");

    let (waker, wakes) = counter();
    let immediate = Latest::<u32>::on(limiter.clone(), Some(waker));
    immediate.request(9, |n| n);
    eventually("immediate request runs unblocked", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(immediate.take(), Some(9));
    slow.cancel();
}

/// Cancelling a long-debounced request and switching to a zero (or shorter) debounce invalidates
/// the stale 60 s timer and executes the new request immediately.
#[test]
fn cancel_long_debounce_then_zero_debounce_runs_immediately() {
    let (waker, wakes) = counter();
    let search = Latest::<u32>::on(pool(), Some(waker)).debounce(Duration::from_secs(60));
    search.request(1, |n| n);
    assert!(search.is_pending());
    search.cancel();

    let search = search.debounce(Duration::ZERO);
    let started = crate::time::now();
    search.request(42, |n| n);
    eventually("zero-debounce request runs without waiting for stale 60 s timer", || {
        wakes.load(Ordering::SeqCst) == 1
    });
    assert_eq!(search.take(), Some(42));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "request must not wait behind stale 60 s timer: {:?}",
        started.elapsed()
    );
}

#[test]
fn set_waker_keeps_the_debounce_and_a_pending_request() {
    let quiet = Duration::from_millis(30);
    let (waker, wakes) = counter();
    let search = Latest::<(usize, Duration)>::on(pool(), None).debounce(quiet);
    let (open, wait) = gate();
    let start = crate::time::now();
    search.request(7, move |n| { wait(); (n, start.elapsed()) });
    assert!(search.is_pending());
    search.set_waker(waker);
    assert!(search.is_pending(), "the pending request survives");
    open.open();
    eventually("the request lands", || wakes.load(Ordering::SeqCst) == 1);
    let (value, waited) = search.take().unwrap();
    assert_eq!(value, 7);
    assert!(waited >= quiet, "the debounce is still waited out: {waited:?}");

    // A follow-up request after `set_waker` also waits out the preserved debounce.
    let again = crate::time::now();
    search.request(8, move |n| (n, again.elapsed()));
    eventually("the second request lands", || wakes.load(Ordering::SeqCst) == 2);
    let (value, waited) = search.take().unwrap();
    assert_eq!(value, 8);
    assert!(waited >= quiet, "debounce survives set_waker: {waited:?}");
}

#[test]
fn set_waker_replaces_the_old_waker() {
    let (old, old_wakes) = counter();
    let (new, new_wakes) = counter();
    let search = Latest::<usize>::on(pool(), Some(old));
    search.set_waker(new);
    search.request(1, |n| n);
    eventually("it lands", || new_wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(old_wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn request_if_changed_ignores_an_unchanged_key() {
    let (search, wakes) = latest::<String>();
    let runs = Arc::new(AtomicUsize::new(0));
    for _ in 0..5 {
        let runs = runs.clone();
        search.request_if_changed(&"ab".to_string(), move |q| { runs.fetch_add(1, Ordering::SeqCst); q });
    }
    eventually("it lands", || wakes.load(Ordering::SeqCst) == 1);
    let again = runs.clone();
    search.request_if_changed(&"ab".to_string(), move |q| { again.fetch_add(1, Ordering::SeqCst); q });
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(runs.load(Ordering::SeqCst), 1, "one run for one key, even after it landed");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(search.take().as_deref(), Some("ab"));

    search.request_if_changed(&"abc".to_string(), |q| q);
    eventually("the new key lands", || wakes.load(Ordering::SeqCst) == 2);
    assert_eq!(search.take().as_deref(), Some("abc"));
}

#[test]
fn request_if_changed_does_not_push_back_the_debounce() {
    let (waker, wakes) = counter();
    let search = Latest::<usize>::on(pool(), Some(waker.clone())).debounce(Duration::from_secs(60));
    let t0 = crate::time::now();
    search.request_if_changed(&1usize, |n| n);
    let first_due = search.pending_due().expect("first request waiting out debounce");
    // Wait until the monotonic clock strictly advances so a re-enqueued request would get a later due.
    while crate::time::now() <= t0 {
        std::hint::spin_loop();
    }
    for _ in 0..5 {
        search.request_if_changed(&1usize, |n| n);
        assert_eq!(search.pending_due(), Some(first_due), "unchanged key must not push back debounce");
    }
    search.cancel();

    let quick = Latest::<usize>::on(pool(), Some(waker)).debounce(Duration::from_millis(20));
    quick.request_if_changed(&1usize, |n| n);
    quick.request_if_changed(&1usize, |n| n);
    eventually("it lands", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(quick.take(), Some(1));
}

#[test]
fn cancel_and_request_forget_the_key() {
    let (search, wakes) = latest::<usize>();
    search.request_if_changed(&1usize, |n| n);
    eventually("first lands", || wakes.load(Ordering::SeqCst) == 1);
    search.cancel();
    search.request_if_changed(&1usize, |n| n + 10);
    eventually("second lands", || wakes.load(Ordering::SeqCst) == 2);
    assert_eq!(search.take(), Some(11));

    search.request(5, |n| n);
    eventually("plain request lands", || wakes.load(Ordering::SeqCst) == 3);
    assert_eq!(search.take(), Some(5));
    search.request_if_changed(&1usize, |n| n + 20);
    eventually("same key asks again", || wakes.load(Ordering::SeqCst) == 4);
    assert_eq!(search.take(), Some(21));
}

#[test]
fn request_opt_none_lands_nothing_and_wakes_nothing() {
    let (search, wakes) = latest::<usize>();
    let ran = Arc::new(AtomicUsize::new(0));
    let flag = ran.clone();
    search.request_opt(3, move |_| { flag.store(1, Ordering::SeqCst); None });
    eventually("the work ran", || ran.load(Ordering::SeqCst) == 1);
    eventually("it settles", || !search.is_pending());
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(search.take(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    search.request_opt(4, Some);
    eventually("a Some lands", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(search.take(), Some(4));
}

#[test]
fn request_opt_none_still_supersedes_older_answers() {
    let (search, wakes) = latest::<usize>();
    let (open, wait) = gate();
    search.request(1, move |n| { wait(); n });
    open.wait_started();
    search.request_opt(2, |_| None);
    eventually("it settles", || !search.is_pending());
    open.open();
    search.wait_landings(2);
    assert_eq!(search.take(), None, "the older answer stays dropped");
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn a_debounce_past_the_clock_waits_instead_of_panicking() {
    let (search, wakes) = latest::<u32>();
    let search = search.debounce(Duration::MAX);
    let started = crate::time::now();
    search.request((), |_| 5);
    let due = search.pending_due().expect("the clamped debounce is still waiting");
    assert!(due >= started, "the wait is in the future");
    assert!(search.is_pending(), "the request has not run");
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    search.cancel();
}

#[test]
fn a_refused_worker_leaves_the_request_for_the_next_submit() {
    let limiter = Limiter::new(1);
    limiter.refuse_workers(true);
    let (waker, wakes) = counter();
    let search = Latest::on(limiter.clone(), Some(waker));
    search.request((), |_| 7);
    assert!(
        !search.is_pending() && !search.has_ready() && !search.is_busy(),
        "refused worker settles the request instead of leaving it pending"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert_eq!((limiter.active(), limiter.dispatched()), (0, 0), "no task dispatched");

    limiter.refuse_workers(false);
    search.request((), |_| 8);
    eventually("the retry lands", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(search.take(), Some(8));
}

/// A key whose stored clone panics in Drop, as an app's own key type may.
#[derive(Debug)]
struct PanicKey {
    pass: u32,
    arm_clones: bool,
    deadly: bool,
    /// Shared by a key and its clones, so this test's panics never meet another run's.
    panicked: Arc<AtomicBool>,
}

impl PanicKey {
    fn new(pass: u32) -> Self {
        PanicKey { pass, arm_clones: true, deadly: false, panicked: Arc::new(AtomicBool::new(false)) }
    }

    fn benign(pass: u32) -> Self {
        PanicKey { pass, arm_clones: false, deadly: false, panicked: Arc::new(AtomicBool::new(false)) }
    }
}

impl Clone for PanicKey {
    fn clone(&self) -> Self {
        PanicKey {
            pass: self.pass,
            arm_clones: self.arm_clones,
            deadly: self.arm_clones,
            panicked: self.panicked.clone(),
        }
    }
}

impl PartialEq for PanicKey {
    fn eq(&self, other: &Self) -> bool { self.pass == other.pass }
}

impl Drop for PanicKey {
    fn drop(&mut self) {
        // Panics on the first deadly drop only, so unwinding never meets a second panicking drop.
        if self.deadly && !self.panicked.swap(true, Ordering::SeqCst) { panic!("key drop"); }
    }
}

#[test]
fn a_panicking_key_drop_leaves_the_slot_usable() {
    let (search, _) = latest::<u32>();
    // Hold the first worker's key until after the replacement below has panicked: otherwise the
    // worker may drop it first and the main thread's drop sees the panic flag already set.
    let (open, held) = mpsc::channel::<()>();
    search.request_if_changed(&PanicKey::new(1), move |key| { held.recv().ok(); drop(key); 1 });
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Replacing the stored key drops its clone, which panics. The replacement key itself is
        // benign so `search.cancel()` below cannot race with the worker to drop a second deadly
        // clone outside `catch_unwind`.
        search.request_if_changed(&PanicKey::benign(0), |_| 2);
    }));
    drop(open);
    assert!(panicked.is_err(), "the key's own panic propagates");
    // Every later call leaves the slot usable without poisoning or stranding new requests.
    search.is_pending();
    search.take();
    search.cancel();
    assert!(!search.is_pending());
    search.request((), |_| 3);
    eventually("later request settles", || !search.is_pending());
    assert_eq!(search.take(), Some(3));
    search.cancel();
}

#[test]
fn cancel_and_drop_release_slot_lock_before_dropping_panicking_key() {
    struct ProbeKey {
        inner: std::sync::Weak<Inner<u32>>,
        unlocked: Arc<AtomicBool>,
        deadly: bool,
        panicked: Arc<AtomicBool>,
    }
    impl Clone for ProbeKey {
        fn clone(&self) -> Self {
            ProbeKey {
                inner: self.inner.clone(),
                unlocked: self.unlocked.clone(),
                deadly: true,
                panicked: self.panicked.clone(),
            }
        }
    }
    impl PartialEq for ProbeKey {
        fn eq(&self, _: &Self) -> bool { false }
    }
    impl Drop for ProbeKey {
        fn drop(&mut self) {
            if self.deadly && !self.panicked.swap(true, Ordering::SeqCst) {
                let is_unlocked = self
                    .inner
                    .upgrade()
                    .is_none_or(|inner| inner.slot.try_lock().is_ok());
                self.unlocked.store(is_unlocked, Ordering::SeqCst);
                panic!("probe key drop");
            }
        }
    }

    let (search, _) = latest::<u32>();
    let unlocked = Arc::new(AtomicBool::new(false));
    let key = ProbeKey {
        inner: Arc::downgrade(&search.inner),
        unlocked: unlocked.clone(),
        deadly: false,
        panicked: Arc::new(AtomicBool::new(false)),
    };
    let (open, wait) = gate();
    search.request_if_changed(&key, move |k| { wait(); drop(k); 1 });
    open.wait_started();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| search.cancel()));
    open.open();
    assert!(panicked.is_err(), "key drop panic propagates from cancel");
    assert!(unlocked.load(Ordering::SeqCst), "key must drop outside the slot lock");
    assert!(!search.inner.slot.is_poisoned(), "slot lock must not be poisoned");
    assert!(!search.is_pending(), "cancel must still settle the pending request");

    // Same guarantee on Drop: waker and request are cleared before the key drops.
    let inner = search.inner.clone();
    let drop_unlocked = Arc::new(AtomicBool::new(false));
    let drop_key = ProbeKey {
        inner: Arc::downgrade(&inner),
        unlocked: drop_unlocked.clone(),
        deadly: false,
        panicked: Arc::new(AtomicBool::new(false)),
    };
    let (open_drop, wait_drop) = gate();
    search.request_if_changed(&drop_key, move |k| { wait_drop(); drop(k); 2 });
    open_drop.wait_started();
    let drop_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(search)));
    open_drop.open();
    assert!(drop_panicked.is_err(), "key drop panic propagates from Latest::drop");
    assert!(drop_unlocked.load(Ordering::SeqCst), "key must drop outside the slot lock on Drop");
    let slot = inner.slot.lock().expect("slot lock must not be poisoned on Drop");
    assert!(slot.waker.is_none(), "waker must be cleared before dropping a panicking key");
    assert!(matches!(slot.request, Request::Settled(None)), "request must be settled on Drop");
}

#[test]
fn superseded_answer_drops_outside_the_slot_lock() {
    struct ProbeDrop {
        inner: std::sync::Weak<Inner<Self>>,
        dropped_tx: mpsc::Sender<bool>,
    }
    impl Drop for ProbeDrop {
        fn drop(&mut self) {
            let unlocked = self
                .inner
                .upgrade()
                .is_none_or(|inner| inner.slot.try_lock().is_ok());
            self.dropped_tx.send(unlocked).ok();
        }
    }

    let (search, wakes) = latest::<ProbeDrop>();
    let weak = Arc::downgrade(&search.inner);
    let (open_a, wait_a) = gate();
    let (a_tx, a_rx) = mpsc::channel();
    let (b_tx, _b_rx) = mpsc::channel();

    let weak_a = weak.clone();
    search.request((), move |_| {
        wait_a();
        ProbeDrop { inner: weak_a, dropped_tx: a_tx }
    });
    open_a.wait_started();

    // Supersede the running request so its answer is discarded inside `Inner::land`.
    search.request((), move |_| ProbeDrop { inner: weak, dropped_tx: b_tx });
    eventually("newer lands", || wakes.load(Ordering::SeqCst) == 1);

    open_a.open();
    let unlocked = a_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("superseded answer must be dropped");
    assert!(unlocked, "superseded answer dropped while self.slot lock was held");
}

#[test]
fn panicking_waker_does_not_leak_pool_workers() {
    let limiter = Limiter::new(2);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = calls.clone();
    let waker: Waker = Arc::new(move || {
        let n = calls_c.fetch_add(1, Ordering::SeqCst);
        if n < 5 {
            panic!("waker panic {n}");
        }
    });
    let search = Latest::on(limiter.clone(), Some(waker));
    for i in 0..5u32 {
        search.request(i, |v| v);
        let deadline = crate::time::now() + Duration::from_millis(500);
        while search.take() != Some(i) {
            assert!(crate::time::now() < deadline, "limiter stalled on request {i} after panicking waker");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    search.request(99u32, |v| v);
    let deadline = crate::time::now() + Duration::from_millis(500);
    while calls.load(Ordering::SeqCst) < 6 {
        assert!(crate::time::now() < deadline, "6th non-panicking wake never fired");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(search.take(), Some(99));
    assert!(limiter.active() <= 2, "active slots stayed bounded: {}", limiter.active());
}

#[test]
fn refused_scale_up_spawn_keeps_request_queued_for_live_worker() {
    let limiter = Limiter::new(2);
    let (waker_a, _wakes_a) = counter();
    let (waker_b, wakes_b) = counter();
    let a = Latest::on(limiter.clone(), Some(waker_a));
    let b = Latest::on(limiter.clone(), Some(waker_b));

    let (open_a, wait_a) = gate();
    a.request((), move |_| {
        wait_a();
        1u32
    });
    open_a.wait_started();
    assert_eq!(limiter.active(), 1, "one active busy slot");

    // Refuse spawning a second task while slot 1 is alive and busy.
    limiter.refuse_workers(true);
    b.request((), |_| 42u32);
    assert!(b.is_pending());

    // Release slot 1; it must drain `b`'s queued request even though scale-up spawn failed.
    open_a.open();
    let deadline = crate::time::now() + Duration::from_millis(500);
    while wakes_b.load(Ordering::SeqCst) == 0 {
        assert!(
            crate::time::now() < deadline,
            "second request stranded when scale-up spawn failed while an active drainer existed"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(b.take(), Some(42));
    limiter.refuse_workers(false);
}

#[test]
fn unwinding_pool_drive_decrements_threads_and_respawns_for_queued_work() {
    struct PanicDrive;
    impl Drive for PanicDrive {
        fn drive(self: Arc<Self>, _: &Arc<Limiter>) {
            panic!("direct Drive unwind");
        }
        fn on_debounce(self: Arc<Self>, _: u64, _: &Arc<Limiter>) {}
        fn abort_queued(self: Arc<Self>) {}
    }
    struct SignalDrive(mpsc::Sender<()>);
    impl Drive for SignalDrive {
        fn drive(self: Arc<Self>, _: &Arc<Limiter>) {
            self.0.send(()).ok();
        }
        fn on_debounce(self: Arc<Self>, _: u64, _: &Arc<Limiter>) {}
        fn abort_queued(self: Arc<Self>) {}
    }

    let limiter = Limiter::new(1);
    let (tx, rx) = mpsc::channel();
    assert!(limiter.submit_now(1, Arc::new(PanicDrive)));
    assert!(limiter.submit_now(2, Arc::new(SignalDrive(tx))));
    assert!(
        rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "DrainGuard must respawn to drain queued task after Drive unwind"
    );
    eventually("active slots drain cleanly when idle", || limiter.active() == 0);
}

#[test]
fn state_predicates_distinguish_idle_pending_ready_and_taken() {
    // 1. Fresh Latest: idle.
    let (waker, wakes) = counter();
    let search = Latest::<u32>::on(pool(), Some(waker)).debounce(Duration::from_millis(20));
    assert!(!search.is_pending());
    assert!(!search.has_ready());
    assert!(!search.is_busy());

    // 2. Waiting out debounce: pending + busy, not ready.
    let (open, wait) = gate();
    search.request(42u32, move |n| { wait(); n });
    assert!(search.is_pending());
    assert!(!search.has_ready());
    assert!(search.is_busy());

    // 3. Running on worker: pending + busy, not ready.
    open.wait_started();
    assert!(search.is_pending());
    assert!(!search.has_ready());
    assert!(search.is_busy());

    // 4. Landed but untaken: not pending, ready + busy; reading predicates does not consume.
    open.open();
    eventually("answer lands", || wakes.load(Ordering::SeqCst) == 1);
    assert!(!search.is_pending());
    assert!(search.has_ready());
    assert!(search.is_busy());
    assert!(search.has_ready(), "has_ready must not consume the answer");
    assert!(search.is_busy(), "is_busy must not consume the answer");

    // 5. Taken: back to idle.
    assert_eq!(search.take(), Some(42));
    assert!(!search.is_pending());
    assert!(!search.has_ready());
    assert!(!search.is_busy());
    assert_eq!(search.take(), None);
}

#[test]
fn state_predicates_across_supersede_cancel_none_and_panic() {
    let (search, wakes) = latest::<u32>();

    // Land an answer without taking it.
    search.request(1, |n| n);
    eventually("first answer lands", || wakes.load(Ordering::SeqCst) == 1);
    assert!(!search.is_pending());
    assert!(search.has_ready());
    assert!(search.is_busy());

    // Superseding an untaken answer drops it and switches directly from ready to pending.
    let (open, wait) = gate();
    search.request(2, move |n| { wait(); n });
    assert!(search.is_pending());
    assert!(!search.has_ready());
    assert!(search.is_busy());
    assert_eq!(search.take(), None);

    // Cancelling a running request clears pending/ready/busy even after the worker finishes.
    open.wait_started();
    search.cancel();
    assert!(!search.is_pending());
    assert!(!search.has_ready());
    assert!(!search.is_busy());
    open.open();
    search.wait_landings(2);
    assert!(!search.is_pending());
    assert!(!search.has_ready());
    assert!(!search.is_busy());

    // Cancelling a landed-but-untaken answer clears ready and busy and drops the answer.
    search.request(3, |n| n);
    eventually("third answer lands", || wakes.load(Ordering::SeqCst) == 2);
    assert!(search.has_ready());
    assert!(search.is_busy());
    search.cancel();
    assert!(!search.is_pending());
    assert!(!search.has_ready());
    assert!(!search.is_busy());
    assert_eq!(search.take(), None);

    // request_if_changed with the same key preserves an untaken answer.
    search.request_if_changed(&4u32, |n| n);
    eventually("keyed answer lands", || wakes.load(Ordering::SeqCst) == 3);
    search.request_if_changed(&4u32, |n| n + 100);
    assert!(!search.is_pending());
    assert!(search.has_ready());
    assert!(search.is_busy());
    assert_eq!(search.take(), Some(4));
    assert!(!search.is_busy());

    // request_opt returning None settles directly to idle without ready.
    let (open_none, wait_none) = gate();
    search.request_opt((), move |_| { wait_none(); None });
    open_none.wait_started();
    assert!(search.is_pending() && !search.has_ready() && search.is_busy());
    open_none.open();
    eventually("None request settles", || !search.is_pending());
    assert!(!search.has_ready());
    assert!(!search.is_busy());

    // A panicking request settles directly to idle without ready.
    search.request((), |_| -> u32 { panic!("boom") });
    eventually("panicking request settles", || !search.is_pending());
    assert!(!search.has_ready());
    assert!(!search.is_busy());

    // Cancelling a debounced (Waiting) request before it starts clears pending and busy.
    let debounced = Latest::<u32>::on(pool(), None).debounce(Duration::from_secs(60));
    debounced.request(1, |n| n);
    assert!(debounced.is_pending() && !debounced.has_ready() && debounced.is_busy());
    debounced.cancel();
    assert!(!debounced.is_pending() && !debounced.has_ready() && !debounced.is_busy());
}

#[test]
fn is_busy_never_flickers_false_across_worker_landing_or_supersede() {
    let (search, wakes) = latest::<usize>();
    for i in 1..=16usize {
        let (open_a, wait_a) = gate();
        search.request(i * 2 - 1, move |n| { wait_a(); n });
        open_a.wait_started();

        let saw_false = AtomicBool::new(false);
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            struct SignalOnDrop<'a>(&'a AtomicBool);
            impl Drop for SignalOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }

            s.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    if !search.is_busy() {
                        saw_false.store(true, Ordering::SeqCst);
                    }
                    std::hint::spin_loop();
                }
            });
            let _signal_done = SignalOnDrop(&done);

            // Transition 1: Running -> Settled(Some(_)).
            open_a.open();
            eventually("first answer lands", || wakes.load(Ordering::SeqCst) == i * 2 - 1);
            assert!(search.has_ready());

            // Transition 2: Settled(Some(_)) -> Waiting -> Running -> Settled(Some(_)).
            search.request(i * 2, |n| n);
            eventually("superseding answer lands", || wakes.load(Ordering::SeqCst) == i * 2);
            assert!(search.has_ready());
        });

        assert!(
            !saw_false.load(Ordering::SeqCst),
            "is_busy flickered false before take() on iteration {i}"
        );
        assert!(!search.is_pending());
        assert!(search.has_ready());
        assert!(search.is_busy());
        assert_eq!(search.take(), Some(i * 2));
        assert!(!search.is_pending());
        assert!(!search.has_ready());
        assert!(!search.is_busy());
    }
}

#[test]
fn bounded_reaper_offloads_drops_and_falls_back_inline_when_full() {
    type Log = (&'static str, std::thread::ThreadId);
    struct Tracked { tag: &'static str, hold: bool, log: mpsc::SyncSender<Log> }
    impl Drop for Tracked {
        fn drop(&mut self) { drop(self.log.send((self.tag, std::thread::current().id()))); }
    }
    struct Reap { inner: Option<Tracked>, tx: mpsc::SyncSender<Tracked> }
    impl Drop for Reap {
        fn drop(&mut self) { if let Some(v) = self.inner.take() { drop(self.tx.try_send(v)); } }
    }

    let (main_tid, t) = (std::thread::current().id(), Duration::from_secs(5));
    let ((reap_tx, reap_rx), (drop_tx, drop_rx)) = (mpsc::sync_channel(1), mpsc::sync_channel(8));
    let ((ent_tx, ent_rx), (rel_tx, rel_rx)) = (mpsc::sync_channel(1), mpsc::sync_channel(1));
    crate::task::serve("latest-reap-test", reap_rx, move |item: Tracked| {
        if item.hold { drop(ent_tx.send(())); drop(rel_rx.recv()); }
        drop(item);
        std::ops::ControlFlow::Continue(())
    }).expect("spawn reaper");
    let mk = |tag, hold| Reap { inner: Some(Tracked { tag, hold, log: drop_tx.clone() }), tx: reap_tx.clone() };
    let off_main = |expected| {
        let (tag, tid) = drop_rx.recv_timeout(t).expect(expected);
        assert_eq!((tag, tid != main_tid), (expected, true), "{expected} dropped on caller");
    };
    let (wake_tx, wake_rx) = mpsc::sync_channel(8);
    let search = Latest::<Reap>::on(pool(), Some(Arc::new(move || drop(wake_tx.try_send(())))));

    // 1. Cancelling an unread landed answer drops off the calling thread.
    search.request(mk("unread", false), |r| r);
    wake_rx.recv_timeout(t).expect("unread lands");
    assert!(search.has_ready());
    search.cancel();
    off_main("unread");

    // 2. Superseding an already-running job drops its stale answer off the calling thread.
    let ((started_tx, started_rx), (go_tx, go_rx)) = (mpsc::sync_channel(0), mpsc::sync_channel(0));
    let stale = mk("stale", false);
    search.request((), move |_| { drop(started_tx.send(())); drop(go_rx.recv()); stale });
    started_rx.recv_timeout(t).expect("stale starts");
    search.request(mk("fresh", false), |r| r);
    wake_rx.recv_timeout(t).expect("fresh lands");
    drop(go_tx.send(()));
    off_main("stale");

    // 3. Replacing a taken wrapped answer drops the old value off the calling thread.
    let mut active = search.take().expect("fresh ready");
    assert_eq!(active.inner.as_ref().unwrap().tag, "fresh");
    active = mk("next", false);
    off_main("fresh");

    // 4. When blocked and the cap-1 buffer is full, cancel drops inline without deadlocking.
    drop(mk("hold", true));
    ent_rx.recv_timeout(t).expect("reaper blocked");
    drop(mk("queued", false));
    search.request(mk("overflow", false), |r| r);
    wake_rx.recv_timeout(t).expect("overflow lands");
    search.cancel();
    assert_eq!(drop_rx.try_recv(), Ok(("overflow", main_tid)));
    drop(rel_tx.send(()));
    for tag in ["hold", "queued"] { off_main(tag); }
    drop((active, search));
    off_main("next");
}
