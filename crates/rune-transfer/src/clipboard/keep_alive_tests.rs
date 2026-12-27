use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune_core::zeroize::Zeroizing;

use super::native::{SelectionOwnership, WorkerSlot};
use super::*;

#[derive(Default)]
struct Shared {
    text: String,
    revision: u64,
    opens: usize,
    drops: usize,
    clears: usize,
    alive: bool,
    clear_entered: Option<mpsc::Sender<()>>,
    clear_release: Option<mpsc::Receiver<()>>,
}

struct MockBoard {
    shared: Arc<Mutex<Shared>>,
    ownership: Arc<SelectionOwnership>,
    own_on_write: bool,
}

impl Backend for MockBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let mut s = self.shared.lock().unwrap();
        s.text = copy.to_string();
        s.revision += 1;
        drop(s);
        if self.own_on_write {
            self.ownership.set_active(true);
        }
        Ok(())
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, _secret: bool) -> Result<(), String> {
        let mut s = self.shared.lock().unwrap();
        s.text = offer.to_content().text().to_owned();
        s.revision += 1;
        drop(s);
        if self.own_on_write {
            self.ownership.set_active(true);
        }
        Ok(())
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        let text = self.shared.lock().unwrap().text.clone();
        (!text.is_empty()).then(|| Zeroizing::new(text))
    }

    fn revision(&self) -> Option<u64> {
        Some(self.shared.lock().unwrap().revision)
    }

    fn clear(&mut self) -> Result<(), String> {
        let (entered, release) = {
            let mut s = self.shared.lock().unwrap();
            s.text.clear();
            s.revision += 1;
            s.clears += 1;
            (s.clear_entered.take(), s.clear_release.take())
        };
        if let Some(tx) = entered {
            tx.send(()).ok();
        }
        if let Some(rx) = release {
            rx.recv_timeout(Duration::from_secs(2)).ok();
        }
        self.ownership.set_active(false);
        Ok(())
    }

    fn handles_own_lost_notice(&self) -> bool {
        self.own_on_write
    }

    fn holds_selection(&self) -> bool {
        self.ownership.is_active()
    }

    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.ownership.set_wake(wake);
    }

    fn is_alive(&self) -> bool {
        self.shared.lock().unwrap().alive
    }
}

impl Drop for MockBoard {
    fn drop(&mut self) {
        self.shared.lock().unwrap().drops += 1;
    }
}

fn make_slot(
    initial_text: &str,
    own_on_write: bool,
) -> (WorkerSlot, Arc<Mutex<Shared>>, Arc<SelectionOwnership>) {
    let shared = Arc::new(Mutex::new(Shared {
        text: initial_text.into(),
        alive: true,
        ..Shared::default()
    }));
    let ownership = Arc::new(SelectionOwnership::default());
    let shared_open = Arc::clone(&shared);
    let ownership_open = Arc::clone(&ownership);
    let slot = WorkerSlot::new(move || {
        shared_open.lock().unwrap().opens += 1;
        Some(MockBoard {
            shared: Arc::clone(&shared_open),
            ownership: Arc::clone(&ownership_open),
            own_on_write,
        })
    });
    (slot, shared, ownership)
}

fn read_text(slot: &WorkerSlot) -> Option<String> {
    let (reply, rx) = mpsc::channel();
    assert!(slot.send(Request::Read {
        purpose: Purpose::Read(1),
        reply,
        wake: Arc::new(|| {}),
    }));
    match rx.recv_timeout(Duration::from_secs(2)).expect("read reply") {
        Reply::Content { content, .. } => {
            let t = content.text().to_owned();
            (!t.is_empty()).then_some(t)
        }
        _ => panic!("unexpected reply"),
    }
}

#[test]
fn selection_ownership_wakes_only_on_true_to_false_transition() {
    let ownership = SelectionOwnership::default();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    ownership.set_wake(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    assert!(!ownership.is_active());
    ownership.set_active(false);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    ownership.set_active(true);
    assert!(ownership.is_active());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    ownership.set_active(true);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    ownership.set_active(false);
    assert!(!ownership.is_active());
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    ownership.set_active(false);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn keep_alive_none_keeps_worker_and_backend_alive_after_paste() {
    let (slot, shared, _) = make_slot("hello", false);
    assert_eq!(slot.keep_alive(), None);

    assert_eq!(read_text(&slot).as_deref(), Some("hello"));
    std::thread::sleep(Duration::from_millis(60));
    assert!(slot.is_running());
    assert_eq!(slot.active_threads(), 1);
    assert_eq!(shared.lock().unwrap().drops, 0);

    shared.lock().unwrap().text = "still open".into();
    assert_eq!(read_text(&slot).as_deref(), Some("still open"));
    assert_eq!(slot.spawn_count(), 1);
    assert_eq!(shared.lock().unwrap().opens, 1);

    slot.shutdown();
    assert!(!slot.is_running());
    assert_eq!(shared.lock().unwrap().drops, 1);
}

#[test]
fn keep_alive_retires_worker_after_paste_and_restarts_on_second_paste() {
    let (slot, shared, _) = make_slot("first", false);
    slot.set_keep_alive(Some(Duration::from_millis(30)));

    assert_eq!(read_text(&slot).as_deref(), Some("first"));
    assert!(slot.wait_idle(Duration::from_secs(2)), "idle worker should retire");
    assert!(!slot.is_running());
    assert_eq!(slot.active_threads(), 0);
    assert_eq!(shared.lock().unwrap().drops, 1);

    shared.lock().unwrap().text = "second".into();
    assert_eq!(read_text(&slot).as_deref(), Some("second"));
    assert_eq!(slot.spawn_count(), 2);
    assert_eq!(shared.lock().unwrap().opens, 2);
    assert!(slot.wait_idle(Duration::from_secs(2)), "restarted worker should retire again");
    assert_eq!(shared.lock().unwrap().drops, 2);
}

#[test]
fn owned_selection_keeps_worker_alive_until_ownership_lost_then_retires() {
    let (slot, shared, ownership) = make_slot("", true);
    slot.set_keep_alive(Some(Duration::from_millis(25)));

    let (reply, rx) = mpsc::channel();
    assert!(slot.send_write_direct(ClipboardOffer::new().text("owned"), crate::clipboard::ClipboardOfferToken::next(), reply));
    rx.recv_timeout(Duration::from_secs(2)).expect("write reply").expect("write ok");
    assert!(ownership.is_active());

    // Selection is owned: worker must stay alive well past keep_alive.
    std::thread::sleep(Duration::from_millis(90));
    assert!(slot.is_running());
    assert_eq!(slot.active_threads(), 1);
    assert_eq!(shared.lock().unwrap().drops, 0);

    // Compositor/X11 revokes ownership asynchronously.
    ownership.set_active(false);
    assert!(slot.wait_idle(Duration::from_secs(2)), "worker should retire after ownership loss");
    assert!(!slot.is_running());
    assert_eq!(shared.lock().unwrap().drops, 1);
}

#[test]
fn pending_secret_hold_keeps_worker_alive_until_expiry() {
    let (slot, shared, _) = make_slot("", false);
    slot.set_keep_alive(Some(Duration::from_millis(20)));

    let (write, handle) = ClipboardWrite::secret("top-secret".into(), Duration::from_millis(90));
    let (woke_tx, woke_rx) = mpsc::channel();
    let notify = Notify {
        changed: Arc::default(),
        wake: Arc::new(move || { woke_tx.send(()).ok(); }),
    };
    slot.send_write(write, Some(notify), None);
    woke_rx.recv_timeout(Duration::from_secs(2)).expect("secret written");
    assert!(handle.holds());

    // Past keep_alive, but the secret hold is still active.
    std::thread::sleep(Duration::from_millis(45));
    assert!(slot.is_running());
    assert_eq!(shared.lock().unwrap().drops, 0);

    // Wait for the secret to expire and clear, then the worker retires.
    woke_rx.recv_timeout(Duration::from_secs(2)).expect("secret cleared");
    assert_eq!(handle.state(), SecretState::Cleared);
    assert!(slot.wait_idle(Duration::from_secs(2)), "worker should retire after secret expires");
    let s = shared.lock().unwrap();
    assert_eq!(s.clears, 1);
    assert_eq!(s.drops, 1);
}

#[test]
fn secret_clear_now_releases_hold_and_allows_idle_retirement() {
    let (slot, shared, _) = make_slot("", false);
    slot.set_keep_alive(Some(Duration::from_millis(20)));

    let (write, handle) = ClipboardWrite::secret("ephemeral".into(), Duration::from_secs(3600));
    let (woke_tx, woke_rx) = mpsc::channel();
    let notify = Notify {
        changed: Arc::default(),
        wake: Arc::new(move || { woke_tx.send(()).ok(); }),
    };
    slot.send_write(write, Some(notify), None);
    woke_rx.recv_timeout(Duration::from_secs(2)).expect("secret written");
    assert!(handle.holds());

    std::thread::sleep(Duration::from_millis(50));
    assert!(slot.is_running());

    handle.clear_now();
    woke_rx.recv_timeout(Duration::from_secs(2)).expect("secret cleared");
    assert_eq!(handle.state(), SecretState::Cleared);
    assert!(slot.wait_idle(Duration::from_secs(2)), "worker should retire after clear_now");
    assert_eq!(shared.lock().unwrap().drops, 1);
}

#[test]
fn enabling_keep_alive_while_parked_retires_existing_idle_worker() {
    let (slot, shared, _) = make_slot("parked", false);
    assert_eq!(read_text(&slot).as_deref(), Some("parked"));
    std::thread::sleep(Duration::from_millis(40));
    assert!(slot.is_running());

    // Worker has already been idle > 20 ms, so enabling a 20 ms keep-alive wakes and retires it.
    slot.set_keep_alive(Some(Duration::from_millis(20)));
    assert!(slot.wait_idle(Duration::from_secs(2)), "parked worker should wake and retire");
    assert_eq!(shared.lock().unwrap().drops, 1);
}

#[test]
fn zero_keep_alive_never_drops_requests_racing_retirement() {
    let (slot, shared, _) = make_slot("race", false);
    slot.set_keep_alive(Some(Duration::ZERO));

    for i in 0..25 {
        let expected = format!("val-{i}");
        shared.lock().unwrap().text = expected.clone();
        assert_eq!(read_text(&slot).as_deref(), Some(expected.as_str()));
        if i % 3 == 0 {
            std::thread::yield_now();
        }
    }
    assert!(slot.wait_idle(Duration::from_secs(2)), "worker should retire after burst");
    assert_eq!(slot.active_threads(), 0);
}

#[test]
fn duration_max_keep_alive_does_not_overflow_or_retire_early() {
    let (slot, shared, _) = make_slot("max", false);
    slot.set_keep_alive(Some(Duration::MAX));

    assert_eq!(read_text(&slot).as_deref(), Some("max"));
    std::thread::sleep(Duration::from_millis(40));
    assert!(slot.is_running());
    assert_eq!(shared.lock().unwrap().drops, 0);
}

#[test]
fn dead_backend_reopens_transparently_on_next_request() {
    let (slot, shared, _) = make_slot("before-crash", false);
    assert_eq!(read_text(&slot).as_deref(), Some("before-crash"));
    assert_eq!(shared.lock().unwrap().opens, 1);

    // Simulate compositor disconnect killing the backend while worker is alive.
    {
        let mut s = shared.lock().unwrap();
        s.alive = false;
        s.text = "after-reconnect".into();
    }
    // Next open succeeds with a live backend.
    let reopened = Arc::new(AtomicBool::new(false));
    let reopened_cb = Arc::clone(&reopened);
    let shared_open = Arc::clone(&shared);
    let slot2 = WorkerSlot::new(move || {
        let mut s = shared_open.lock().unwrap();
        s.opens += 1;
        if s.opens > 2 {
            s.alive = true;
            reopened_cb.store(true, Ordering::SeqCst);
        }
        Some(MockBoard {
            shared: Arc::clone(&shared_open),
            ownership: Arc::new(SelectionOwnership::default()),
            own_on_write: false,
        })
    });
    assert_eq!(read_text(&slot2).as_deref(), Some("after-reconnect"));
    shared.lock().unwrap().alive = false;
    assert_eq!(read_text(&slot2).as_deref(), Some("after-reconnect"));
    assert!(reopened.load(Ordering::SeqCst));
}

#[test]
fn secret_clear_now_during_teardown_and_dropped_receiver_keep_in_flight_writes_zero() {
    // 1. Tracked mutating requests left unconsumed in a dropped receiver—or sent after drop—
    //    release their RAII in_flight_writes guard without leaking.
    let (tx, rx) = mpsc::channel();
    let in_flight = Arc::new(AtomicU64::new(0));
    let mutation_gen = Arc::new(AtomicU64::new(0));
    let route = Route::SystemTracked {
        sender: tx,
        in_flight_writes: Arc::clone(&in_flight),
        mutation_gen: Arc::clone(&mutation_gen),
    };
    route.send(Request::Clear(None));
    assert_eq!(in_flight.load(Ordering::Acquire), 1);
    assert_eq!(mutation_gen.load(Ordering::Acquire), 1);
    drop(rx);
    assert_eq!(in_flight.load(Ordering::Acquire), 0);
    route.send(Request::Clear(None));
    assert_eq!(in_flight.load(Ordering::Acquire), 0);
    assert_eq!(mutation_gen.load(Ordering::Acquire), 2);

    // 2. Calling SecretCopy::clear_now() inside the teardown window (while backend clear runs
    //    after the worker exits its loop) never leaves in_flight_writes elevated.
    let (slot, shared, _) = make_slot("", false);
    let (write, handle) = ClipboardWrite::secret("ephemeral".into(), Duration::from_secs(3600));
    let (woke_tx, woke_rx) = mpsc::channel();
    let notify = Notify {
        changed: Arc::default(),
        wake: Arc::new(move || { woke_tx.send(()).ok(); }),
    };
    slot.send_write(write, Some(notify), None);
    woke_rx.recv_timeout(Duration::from_secs(2)).expect("secret written");
    assert!(handle.holds());
    // Wait for the worker loop iteration to drop its write guard before asserting the snapshot.
    assert_eq!(read_text(&slot).as_deref(), Some("ephemeral"));
    assert_eq!(slot.ios_write_snapshot(), (0, 1));

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    {
        let mut s = shared.lock().unwrap();
        s.clear_entered = Some(entered_tx);
        s.clear_release = Some(release_rx);
    }

    std::thread::scope(|s| {
        let shutdown = s.spawn(|| slot.shutdown());
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("teardown entered clear");
        handle.clear_now();
        assert_eq!(
            slot.ios_write_snapshot().1,
            2,
            "clear_now during teardown should dispatch through Route::SystemTracked",
        );
        release_tx.send(()).ok();
        shutdown.join().unwrap();
    });

    assert!(slot.wait_idle(Duration::from_secs(2)), "worker should finish teardown");
    assert_eq!(slot.ios_write_snapshot(), (0, 2));

    // A restarted worker must still retire once idle (a leaked counter would pin it alive).
    slot.set_keep_alive(Some(Duration::from_millis(20)));
    shared.lock().unwrap().text = "after-teardown".into();
    assert_eq!(read_text(&slot).as_deref(), Some("after-teardown"));
    assert!(slot.wait_idle(Duration::from_secs(2)), "restarted worker should retire");
    assert_eq!(slot.ios_write_snapshot().0, 0);
}