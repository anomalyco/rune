use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::ClipboardSubscription;
use crate::clipboard::{ClipboardContent, ClipboardOffer, memory};

#[test]
fn memory_clipboard_on_changed_tracks_writes_offers_clears_failures_and_expiry() {
    use crate::{Cx, El, Env, Runtime, col};
    fn view(_: &u8, _: &mut Cx<u8>) -> El { col() }

    let board = memory();
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_b = Arc::new(AtomicUsize::new(0));

    let board_cb = board.clone();
    let seen_a_cb = Arc::clone(&seen_a);
    let sub_a = board.on_changed(move || {
        // Calling revision() from inside the callback must not deadlock even while holding a lock.
        seen_a_cb.lock().unwrap().push(board_cb.revision());
    });
    let seen_b_cb = Arc::clone(&seen_b);
    let sub_b = board.on_changed(move || {
        seen_b_cb.fetch_add(1, Ordering::AcqRel);
    });

    // Reads and PRIMARY selection changes do not fire clipboard notifications.
    assert_eq!(board.text(), None);
    board.set_primary_text("selected");
    assert!(seen_a.lock().unwrap().is_empty());

    // External writes advance revision monotonically and fan out to all subscribers.
    board.set_text("alpha");
    board.set_content(ClipboardContent::new("beta").with_html("<b>beta</b>"));
    board.set_offer(ClipboardOffer::new().text("gamma"));
    assert_eq!(*seen_a.lock().unwrap(), vec![1, 2, 3]);
    assert_eq!(seen_b.load(Ordering::Acquire), 3);

    // Runtime writes notify too.
    let mut rt = Runtime::new(0, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);
    rt.update(|_, tx| tx.copy("from-ui"));
    assert_eq!(*seen_a.lock().unwrap(), vec![1, 2, 3, 4]);

    // Failed writes leave revision unchanged and do not fire.
    board.fail_writes(Some("denied"));
    rt.update(|_, tx| tx.copy("blocked"));
    assert_eq!(*seen_a.lock().unwrap(), vec![1, 2, 3, 4]);
    board.fail_writes(None);

    // Long-lived secret copy + explicit clear fires twice; idempotent repeat clear does not.
    let mut held_secret = None;
    rt.update(|_, tx| { held_secret = Some(tx.copy_secret("tok-held", Duration::from_secs(60))); });
    let held_secret = held_secret.unwrap();
    held_secret.clear_now();
    held_secret.clear_now();
    assert_eq!(*seen_a.lock().unwrap(), vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(seen_b.load(Ordering::Acquire), 6);

    // Zero-duration secret copy + immediate expiry sweep fires on write and on expiry without
    // deadlocking even though `sub_a` calls `board.revision()` inside the callback.
    let mut zero_secret = None;
    rt.update(|_, tx| { zero_secret = Some(tx.copy_secret("tok-zero", Duration::ZERO)); });
    let _zero_secret = zero_secret.unwrap();
    assert_eq!(board.revision(), 8);
    assert_eq!(seen_a.lock().unwrap().len(), 8);
    assert_eq!(seen_b.load(Ordering::Acquire), 8);

    // Dropping one subscription stops only that listener; dropping self inside callback works.
    drop(sub_a);
    let self_slot: Arc<Mutex<Option<ClipboardSubscription>>> = Arc::new(Mutex::new(None));
    let self_cb = Arc::clone(&self_slot);
    *self_slot.lock().unwrap() = Some(board.on_changed(move || {
        drop(self_cb.lock().unwrap().take());
    }));
    board.set_text("after-drop");
    assert_eq!(seen_a.lock().unwrap().len(), 8);
    assert_eq!(seen_b.load(Ordering::Acquire), 9);
    assert!(self_slot.lock().unwrap().is_none());

    drop(sub_b);
    board.set_text("silent");
    assert_eq!(seen_b.load(Ordering::Acquire), 9);
}

#[test]
fn memory_clipboard_on_changed_serializes_reentrant_expiry_and_writes_without_deadlock() {
    use crate::{Cx, El, Env, Runtime, col};
    fn view(_: &u8, _: &mut Cx<u8>) -> El { col() }

    let board = memory();
    let log = Arc::new(Mutex::new(Vec::new()));
    let triggered_nested = Arc::new(AtomicUsize::new(0));

    let board_cb = board.clone();
    let log_cb = Arc::clone(&log);
    let nested_cb = Arc::clone(&triggered_nested);
    let _sub = board.on_changed(move || {
        // Deliberately hold a non-reentrant `Mutex` while calling both `revision()` (which sweeps
        // expired zero-duration secrets) and a nested `set_text()`. Because `MemoryClipboard`
        // queues notifications iteratively instead of recursing, this must never deadlock.
        let mut guard = log_cb.lock().unwrap();
        let rev = board_cb.revision();
        guard.push(rev);
        if rev == 1 && nested_cb.swap(1, Ordering::AcqRel) == 0 {
            board_cb.set_text("nested");
        }
    });

    // Nested write inside callback serializes as a follow-up delivery (rev 1 then rev 2).
    board.set_text("outer");
    assert_eq!(*log.lock().unwrap(), vec![1, 2]);

    // Zero-duration secret expiry triggered inside the write callback serializes without deadlock.
    let mut rt = Runtime::new(0, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);
    let mut secret = None;
    rt.update(|_, tx| { secret = Some(tx.copy_secret("ephemeral", Duration::ZERO)); });
    let _secret = secret.unwrap();
    assert_eq!(board.revision(), 4);
    assert_eq!(log.lock().unwrap().len(), 4);
}
