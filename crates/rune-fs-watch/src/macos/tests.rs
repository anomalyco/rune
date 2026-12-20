use std::sync::atomic::AtomicUsize;

use super::*;

fn dir_filter(recursive: bool) -> WatchFilter {
    WatchFilter {
        canonical_dir: PathBuf::from("/private/var/root"),
        scope: WatchScope::Directory {
            logical_dir: PathBuf::from("/var/root"),
            recursive,
        },
    }
}

fn file_filter() -> WatchFilter {
    WatchFilter {
        canonical_dir: PathBuf::from("/private/var/root"),
        scope: WatchScope::SingleFile {
            watched_path: PathBuf::from("/var/root/target.txt"),
            file_name: OsString::from("target.txt"),
        },
    }
}

#[test]
fn resolve_event_path_maps_logical_prefix_and_filters_scope() {
    let rec = dir_filter(true);
    assert_eq!(
        resolve_event_path(&rec, Path::new("/private/var/root")),
        Some((PathBuf::from("/var/root"), true))
    );
    assert_eq!(
        resolve_event_path(&rec, Path::new("/private/var/root/a/b.txt")),
        Some((PathBuf::from("/var/root/a/b.txt"), false))
    );
    assert_eq!(
        resolve_event_path(&rec, Path::new("/private/var/root-other/a.txt")),
        None
    );

    let flat = dir_filter(false);
    assert_eq!(
        resolve_event_path(&flat, Path::new("/private/var/root/direct.txt")),
        Some((PathBuf::from("/var/root/direct.txt"), false))
    );
    assert_eq!(
        resolve_event_path(&flat, Path::new("/private/var/root/sub/deep.txt")),
        None
    );

    let single = file_filter();
    assert_eq!(
        resolve_event_path(&single, Path::new("/private/var/root/target.txt")),
        Some((PathBuf::from("/var/root/target.txt"), false))
    );
    assert_eq!(
        resolve_event_path(&single, Path::new("/private/var/root/other.txt")),
        None
    );
    assert_eq!(
        resolve_event_path(&single, Path::new("/private/var/root/sub/target.txt")),
        None
    );
    assert_eq!(
        resolve_event_path(&single, Path::new("/private/var/root")),
        None
    );
}

#[test]
fn push_event_for_flags_handles_coalesced_bits_and_rescans() {
    let rec = dir_filter(true);
    let mut events = Vec::new();
    let mut rescan = false;

    push_event_for_flags(
        &rec,
        Path::new("/private/var/root/a.txt"),
        EVENT_FLAG_ITEM_CREATED | EVENT_FLAG_ITEM_MODIFIED,
        &mut events,
        &mut rescan,
        || unreachable!("exists check not needed without ItemRemoved"),
    );
    assert!(!rescan);
    assert_eq!(
        events,
        vec![
            WatchEvent::new(EventKind::Create, vec![PathBuf::from("/var/root/a.txt")]),
            WatchEvent::new(EventKind::Modify, vec![PathBuf::from("/var/root/a.txt")]),
        ]
    );

    events.clear();
    push_event_for_flags(
        &rec,
        Path::new("/private/var/root/a.txt"),
        EVENT_FLAG_ITEM_CREATED | EVENT_FLAG_ITEM_MODIFIED | EVENT_FLAG_ITEM_REMOVED,
        &mut events,
        &mut rescan,
        || false,
    );
    assert_eq!(
        events,
        vec![WatchEvent::new(
            EventKind::Remove,
            vec![PathBuf::from("/var/root/a.txt")],
        )]
    );

    events.clear();
    push_event_for_flags(
        &rec,
        Path::new("/private/var/root/a.txt"),
        EVENT_FLAG_ITEM_CREATED | EVENT_FLAG_ITEM_REMOVED,
        &mut events,
        &mut rescan,
        || true,
    );
    assert_eq!(
        events,
        vec![
            WatchEvent::new(EventKind::Remove, vec![PathBuf::from("/var/root/a.txt")]),
            WatchEvent::new(EventKind::Create, vec![PathBuf::from("/var/root/a.txt")]),
        ]
    );

    events.clear();
    push_event_for_flags(
        &rec,
        Path::new("/private/var/root"),
        EVENT_FLAG_ITEM_CREATED | EVENT_FLAG_ITEM_IS_DIR,
        &mut events,
        &mut rescan,
        || true,
    );
    assert!(events.is_empty());

    push_event_for_flags(
        &rec,
        Path::new("/private/var/root"),
        EVENT_FLAG_ITEM_REMOVED | EVENT_FLAG_ITEM_IS_DIR,
        &mut events,
        &mut rescan,
        || unreachable!("exists check not needed for clean ItemRemoved"),
    );
    assert_eq!(
        events,
        vec![WatchEvent::new(
            EventKind::Remove,
            vec![PathBuf::from("/var/root")],
        )]
    );

    events.clear();
    push_event_for_flags(
        &rec,
        Path::new("/private/var/root/a.txt"),
        EVENT_FLAG_HISTORY_DONE,
        &mut events,
        &mut rescan,
        || unreachable!(),
    );
    assert!(events.is_empty());
    assert!(!rescan);

    push_event_for_flags(
        &dir_filter(false),
        Path::new("/private/var/root/sub/deep"),
        EVENT_FLAG_MUST_SCAN_SUBDIRS,
        &mut events,
        &mut rescan,
        || unreachable!(),
    );
    assert!(!rescan);

    push_event_for_flags(
        &file_filter(),
        Path::new("/"),
        EVENT_FLAG_USER_DROPPED,
        &mut events,
        &mut rescan,
        || unreachable!(),
    );
    assert!(rescan);
}

#[test]
fn active_queue_guard_tracks_nesting_and_barrier_skips_current_queue() {
    let q1 = DispatchQueue::new_serial(c"dev.rune.fs-watch.test-q1").expect("q1");
    let q2 = DispatchQueue::new_serial(c"dev.rune.fs-watch.test-q2").expect("q2");
    assert!(!q1.is_current());
    assert!(!q2.is_current());

    let g1 = ActiveQueueGuard::enter(&q1);
    assert!(q1.is_current());
    assert!(!q2.is_current());
    // Must skip `dispatch_sync_f` on `q1` (no self-deadlock) while still syncing `q2`.
    q1.barrier();
    q2.barrier();

    let g2 = ActiveQueueGuard::enter(&q2);
    assert!(!q1.is_current());
    assert!(q2.is_current());
    drop(g2);

    assert!(q1.is_current());
    assert!(!q2.is_current());
    drop(g1);
    assert!(!q1.is_current());
}

#[test]
fn dispatch_batch_survives_callback_panic_without_poisoning() {
    let queue = Arc::new(DispatchQueue::new_serial(c"dev.rune.fs-watch.test-panic").expect("q"));
    let panicked = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let cb_panicked = Arc::clone(&panicked);
    let cb_seen = Arc::clone(&seen);
    let callback = Arc::new(Mutex::new(CallbackSlot {
        cb: Some(Box::new(move |ev| {
            let ev = ev.expect("ok event");
            if !cb_panicked.swap(true, Ordering::SeqCst) {
                panic!("boom");
            }
            cb_seen.lock().expect("lock seen").push(ev.paths);
        })),
        dropped: false,
    }));
    let ctx = StreamContext {
        active: AtomicBool::new(true),
        filter: dir_filter(true),
        queue,
        callback: Arc::clone(&callback),
    };

    let paths = [
        c"/private/var/root/a.txt".as_ptr(),
        c"/private/var/root/b.txt".as_ptr(),
    ];
    let flags = [EVENT_FLAG_ITEM_MODIFIED, EVENT_FLAG_ITEM_MODIFIED];
    dispatch_batch(&ctx, &paths, &flags);

    let next_paths = [c"/private/var/root/c.txt".as_ptr()];
    let next_flags = [EVENT_FLAG_ITEM_MODIFIED];
    dispatch_batch(&ctx, &next_paths, &next_flags);

    assert!(panicked.load(Ordering::SeqCst));
    assert_eq!(
        *seen.lock().expect("lock seen"),
        vec![
            vec![PathBuf::from("/var/root/b.txt")],
            vec![PathBuf::from("/var/root/c.txt")],
        ]
    );
    let slot = callback.lock().expect("callback mutex must not be poisoned");
    assert!(slot.cb.is_some());
}

#[test]
fn dispatch_batch_reentrant_drop_releases_callback_outside_lock() {
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let queue = Arc::new(DispatchQueue::new_serial(c"dev.rune.fs-watch.test-drop").expect("q"));
    let dropped_flag = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let callback = Arc::new(Mutex::new(CallbackSlot {
        cb: None,
        dropped: false,
    }));
    let cb_slot = Arc::clone(&callback);
    let cb_calls = Arc::clone(&calls);
    let guard_flag = DropFlag(Arc::clone(&dropped_flag));
    callback.lock().expect("lock slot").cb = Some(Box::new(move |_| {
        assert!(!guard_flag.0.load(Ordering::SeqCst));
        cb_calls.fetch_add(1, Ordering::SeqCst);
        let mut slot = cb_slot.lock().expect("reentrant lock must not deadlock");
        slot.dropped = true;
        assert!(slot.cb.is_none());
    }));
    let ctx = StreamContext {
        active: AtomicBool::new(true),
        filter: dir_filter(true),
        queue,
        callback: Arc::clone(&callback),
    };

    let paths = [c"/private/var/root/a.txt".as_ptr()];
    let flags = [EVENT_FLAG_ITEM_MODIFIED];
    dispatch_batch(&ctx, &paths, &flags);

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(dropped_flag.load(Ordering::SeqCst));
    let slot = callback.lock().expect("lock slot");
    assert!(slot.dropped);
    assert!(slot.cb.is_none());
}
