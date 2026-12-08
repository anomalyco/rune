#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{
    ClipboardSubscription, LinuxRevision, RevisionTracker, SelectionTracker, WatchHub,
    step_xfixes_selection,
};
use crate::clipboard::{ClipboardContent, ClipboardOffer, memory};

struct FakeGuard {
    stops: Arc<AtomicUsize>,
}

impl Drop for FakeGuard {
    fn drop(&mut self) {
        self.stops.fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn revision_tracker_dedups_unchanged_and_handles_wrap_around() {
    let mut tracker = RevisionTracker::default();
    tracker.seed(Some(42));
    assert!(!tracker.observe_push(Some(42)), "seeded initial revision must not fire");
    assert!(tracker.observe_push(Some(43)), "new revision fires once");
    assert!(!tracker.observe_push(Some(43)), "duplicate push with unchanged revision is deduped");

    // Simulate Windows 32-bit GetClipboardSequenceNumber wrap-around (u32::MAX -> 0).
    let max32 = u64::from(u32::MAX);
    assert!(tracker.observe_push(Some(max32)));
    assert!(!tracker.observe_push(Some(max32)));
    assert!(tracker.observe_push(Some(0)), "wrap-around 32-bit counter must count as changed");
    assert!(!tracker.observe_push(Some(0)));

    // Event-only backend (None) always reports a change and clears last revision.
    assert!(tracker.observe_push(None));
    assert!(tracker.observe_push(Some(0)), "after event-only notification, next revision fires");

    tracker.reset();
    assert!(tracker.observe_push(Some(0)), "reset clears previous revision");
}

#[test]
fn revision_tracker_poll_seeds_without_firing_and_ignores_none() {
    let mut tracker = RevisionTracker::default();
    assert!(!tracker.observe_poll(None), "unavailable pasteboard never fires");
    assert!(!tracker.observe_poll(Some(10)), "first polled sample establishes baseline only");
    assert!(!tracker.observe_poll(Some(10)), "unchanged polled revision is deduped");
    assert!(!tracker.observe_poll(None), "transient None does not fire");
    assert!(!tracker.observe_poll(Some(10)), "transient None preserves baseline");
    assert!(tracker.observe_poll(Some(11)), "changed polled revision fires");
    assert!(!tracker.observe_poll(Some(11)));
}

#[test]
fn linux_revision_is_none_when_idle_and_strictly_monotonic_across_restarts() {
    let rev = LinuxRevision::new();
    assert_eq!(rev.get(), None);

    let r1 = rev.activate();
    assert_eq!(r1, 1);
    assert_eq!(rev.get(), Some(1));
    assert_eq!(rev.bump(), 2);
    assert_eq!(rev.bump(), 3);
    assert_eq!(rev.get(), Some(3));

    // Nested activation keeps revision active until both deactivate.
    let r2 = rev.activate();
    assert!(r2 > 3);
    rev.deactivate();
    assert_eq!(rev.get(), Some(r2));
    rev.deactivate();
    assert_eq!(rev.get(), None);

    // Extra deactivate never underflows.
    rev.deactivate();
    assert_eq!(rev.get(), None);

    // Resubscribing yields a strictly higher revision so callers never collide with stale values.
    let r3 = rev.activate();
    assert!(r3 > r2, "restarted revision {r3} must exceed prior {r2}");
    assert_eq!(rev.get(), Some(r3));
    rev.deactivate();
    assert_eq!(rev.get(), None);
}

#[test]
fn wayland_selection_tracker_dedups_redundant_clears_and_tracks_seats() {
    let mut tracker = SelectionTracker::default();
    assert!(!tracker.step(1, false), "empty -> empty on seat 1 is deduped");
    assert!(tracker.step(1, true), "empty -> offer fires");
    assert!(tracker.step(1, true), "repeated new offer fires");
    assert!(tracker.step(1, false), "offer -> empty clear fires");
    assert!(!tracker.step(1, false), "redundant empty clear is deduped");

    // Seat 2 is tracked independently.
    assert!(tracker.step(2, true));
    assert!(!tracker.step(1, false));
    tracker.remove_seat(2);
    assert!(!tracker.step(2, false), "removed seat resets to empty");
    assert!(tracker.step(3, true));
    tracker.clear();
    assert!(!tracker.step(3, false), "clear resets all tracked seats");
}

#[test]
fn x11_xfixes_selection_filters_clipboard_atom_and_dedups_empty_clears() {
    const CLIPBOARD: u32 = 100;
    const PRIMARY: u32 = 1;
    let mut had_owner = false;

    assert!(!step_xfixes_selection(&mut had_owner, PRIMARY, CLIPBOARD, 55));
    assert!(!had_owner);
    assert!(!step_xfixes_selection(&mut had_owner, CLIPBOARD, CLIPBOARD, 0));
    assert!(step_xfixes_selection(&mut had_owner, CLIPBOARD, CLIPBOARD, 42));
    assert!(had_owner);
    assert!(
        step_xfixes_selection(&mut had_owner, CLIPBOARD, CLIPBOARD, 42),
        "repeated SetSelectionOwner by the same window must notify",
    );
    assert!(step_xfixes_selection(&mut had_owner, CLIPBOARD, CLIPBOARD, 0));
    assert!(!had_owner);
    assert!(!step_xfixes_selection(&mut had_owner, CLIPBOARD, CLIPBOARD, 0));
}

#[test]
fn watch_hub_subscribe_drop_lifecycle_starts_on_first_and_stops_on_last() {
    let hub = Arc::new(WatchHub::<FakeGuard>::new());
    let starts = Arc::new(AtomicUsize::new(0));
    let stops = Arc::new(AtomicUsize::new(0));
    let hits_a = Arc::new(AtomicUsize::new(0));
    let hits_b = Arc::new(AtomicUsize::new(0));

    let make_start = |starts: Arc<AtomicUsize>, stops: Arc<AtomicUsize>, seed: u64| {
        move |_: &Arc<WatchHub<FakeGuard>>| {
            starts.fetch_add(1, Ordering::AcqRel);
            Some((FakeGuard { stops }, Some(seed)))
        }
    };

    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!((starts.load(Ordering::Acquire), stops.load(Ordering::Acquire)), (0, 0));

    // Emitting with zero subscribers is a no-op.
    hub.emit_push(Some(99));

    let a_ctr = Arc::clone(&hits_a);
    let sub_a = hub.subscribe(
        Arc::new(move || { a_ctr.fetch_add(1, Ordering::AcqRel); }),
        make_start(Arc::clone(&starts), Arc::clone(&stops), 10),
    );
    assert_eq!(hub.subscriber_count(), 1);
    assert_eq!((starts.load(Ordering::Acquire), stops.load(Ordering::Acquire)), (1, 0));

    let b_ctr = Arc::clone(&hits_b);
    let sub_b = hub.subscribe(
        Arc::new(move || { b_ctr.fetch_add(1, Ordering::AcqRel); }),
        make_start(Arc::clone(&starts), Arc::clone(&stops), 10),
    );
    assert_eq!(hub.subscriber_count(), 2);
    assert_eq!((starts.load(Ordering::Acquire), stops.load(Ordering::Acquire)), (1, 0));

    // Seeded revision (10) is suppressed; 11 fans out to both; duplicate 11 is suppressed.
    hub.emit_push(Some(10));
    hub.emit_push(Some(11));
    hub.emit_push(Some(11));
    assert_eq!((hits_a.load(Ordering::Acquire), hits_b.load(Ordering::Acquire)), (1, 1));

    // Dropping one guard keeps the backend alive for the remaining subscriber.
    drop(sub_a);
    assert_eq!(hub.subscriber_count(), 1);
    assert_eq!(stops.load(Ordering::Acquire), 0);
    hub.emit_push(Some(12));
    assert_eq!((hits_a.load(Ordering::Acquire), hits_b.load(Ordering::Acquire)), (1, 2));

    // Dropping the last guard stops the backend immediately.
    drop(sub_b);
    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!(stops.load(Ordering::Acquire), 1);

    // Further events after teardown do nothing.
    hub.emit_push(Some(13));
    assert_eq!(hits_b.load(Ordering::Acquire), 2);

    // Resubscribing cleanly restarts the backend.
    let sub_c = hub.subscribe(
        Arc::new(|| {}),
        make_start(Arc::clone(&starts), Arc::clone(&stops), 20),
    );
    assert_eq!((starts.load(Ordering::Acquire), stops.load(Ordering::Acquire)), (2, 1));
    drop(sub_c);
    assert_eq!((starts.load(Ordering::Acquire), stops.load(Ordering::Acquire)), (2, 2));
}

#[test]
fn watch_hub_isolates_panicking_subscriber_during_fan_out() {
    let hub = Arc::new(WatchHub::<()>::new());
    let before = Arc::new(AtomicUsize::new(0));
    let after = Arc::new(AtomicUsize::new(0));

    let b = Arc::clone(&before);
    let _s1 = hub.subscribe(Arc::new(move || { b.fetch_add(1, Ordering::AcqRel); }), |_| Some(((), Some(1))));
    let _s2 = hub.subscribe(Arc::new(|| panic!("boom")), |_| Some(((), Some(1))));
    let a = Arc::clone(&after);
    let _s3 = hub.subscribe(Arc::new(move || { a.fetch_add(1, Ordering::AcqRel); }), |_| Some(((), Some(1))));

    hub.emit_push(Some(2));
    assert_eq!((before.load(Ordering::Acquire), after.load(Ordering::Acquire)), (1, 1));
}

#[test]
fn watch_hub_allows_dropping_subscription_inside_callback_without_deadlock() {
    let hub = Arc::new(WatchHub::<FakeGuard>::new());
    let stops = Arc::new(AtomicUsize::new(0));
    let slot: Arc<Mutex<Option<ClipboardSubscription>>> = Arc::new(Mutex::new(None));
    let slot_cb = Arc::clone(&slot);
    let fires = Arc::new(AtomicUsize::new(0));
    let fires_cb = Arc::clone(&fires);
    let stops_start = Arc::clone(&stops);

    let sub = hub.subscribe(
        Arc::new(move || {
            fires_cb.fetch_add(1, Ordering::AcqRel);
            let guard = slot_cb.lock().unwrap().take();
            drop(guard);
        }),
        move |_| Some((FakeGuard { stops: stops_start }, Some(0))),
    );
    *slot.lock().unwrap() = Some(sub);

    hub.emit_push(Some(1));
    hub.emit_push(Some(2));
    assert_eq!(fires.load(Ordering::Acquire), 1);
    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!(stops.load(Ordering::Acquire), 1);
}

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

#[cfg(target_os = "macos")]
#[test]
fn mac_clipboard_watch_polls_counter_dedups_and_stops_immediately() {
    let counter = Arc::new(AtomicU64::new(5));
    let hub = Arc::new(WatchHub::<super::macos::MacClipboardWatch>::new());
    let fires = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = std::sync::mpsc::channel();

    let fires_cb = Arc::clone(&fires);
    let counter_poll = Arc::clone(&counter);
    let sub = hub.subscribe(
        Arc::new(move || {
            fires_cb.fetch_add(1, Ordering::AcqRel);
            tx.send(()).ok();
        }),
        move |h| {
            let emit_hub = Arc::clone(h);
            super::macos::MacClipboardWatch::start_with_poll(
                Arc::new(move |rev| emit_hub.emit_poll(rev)),
                Duration::from_millis(10),
                move || Some(counter_poll.load(Ordering::Acquire)),
            )
            .map(|(w, rev)| (w, Some(rev)))
        },
    );

    // Unchanged counter must not fire.
    assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
    assert_eq!(fires.load(Ordering::Acquire), 0);

    // Advancing counter fires once and deduplicates subsequent identical ticks.
    counter.store(6, Ordering::Release);
    rx.recv_timeout(Duration::from_secs(1)).expect("macOS watcher observes changeCount bump");
    assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
    assert_eq!(fires.load(Ordering::Acquire), 1);
    drop(sub);

    // Long poll interval still tears down immediately via Condvar notification.
    let before = crate::time::now();
    let (slow, _) = super::macos::MacClipboardWatch::start_with_poll(
        Arc::new(|_| {}),
        Duration::from_secs(30),
        || Some(1),
    )
    .expect("watcher starts");
    drop(slow);
    assert!(
        crate::time::now().saturating_duration_since(before) < Duration::from_secs(1),
        "dropping MacClipboardWatch must wake immediately instead of sleeping out poll interval",
    );
}

#[cfg(target_os = "macos")]
#[test]
fn mac_clipboard_watch_live_pasteboard_probe_does_not_start_worker() {
    let has_pb = crate::clipboard::native::general_pasteboard().is_some();
    let rev = crate::clipboard::revision();
    assert_eq!(rev.is_some(), has_pb);
    assert!(!crate::clipboard::native::worker_started());
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn win32_clipboard_watch_receives_clipboard_update_and_stops_cleanly() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLIPBOARDUPDATE};

    let (tx, rx) = std::sync::mpsc::channel();
    let (watch, initial) = super::win32::Win32ClipboardWatch::start(Arc::new(move |rev| {
        tx.send(rev).ok();
    }))
    .expect("Win32ClipboardWatch starts");

    // SAFETY: `watch.hwnd()` is the live watcher window owned by `watch`.
    let posted = unsafe { PostMessageW(watch.hwnd(), WM_CLIPBOARDUPDATE, 0, 0) };
    assert_ne!(posted, 0, "PostMessageW(WM_CLIPBOARDUPDATE) must succeed");

    let seen = rx.recv_timeout(Duration::from_secs(2)).expect("WM_CLIPBOARDUPDATE delivered");
    assert!(seen.is_some(), "WM_CLIPBOARDUPDATE reports GetClipboardSequenceNumber");
    let _ = initial;
    drop(watch);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[test]
fn linux_focused_watcher_is_inactive_by_default() {
    assert!(!super::is_wayland_focused_active());
    // Calling notify while inactive is a safe, allocation-free no-op.
    super::notify_wayland_focused_selection(1, true);
    assert_eq!(super::linux_revision(), None);
}
