use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use super::{DisplayPool, DrainTracker};

struct FakeGlobals {
    key: usize,
    id: usize,
    alive: AtomicBool,
    pool: Arc<DisplayPool<FakeGlobals>>,
    drops: Arc<AtomicUsize>,
}

impl Drop for FakeGlobals {
    fn drop(&mut self) {
        self.pool.release(self.key, self);
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn display_pool_reuses_live_entry_across_show_hide_cycles_and_drops_with_last_holder() {
    let pool = Arc::new(DisplayPool::<FakeGlobals>::new());
    let created = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));

    let make = |key: usize| {
        let pool_ref = pool.clone();
        let created_ref = created.clone();
        let dropped_ref = dropped.clone();
        pool.acquire(
            key,
            |g| g.alive.load(Ordering::Acquire),
            || {
                let id = created_ref.fetch_add(1, Ordering::SeqCst) + 1;
                Some(FakeGlobals {
                    key,
                    id,
                    alive: AtomicBool::new(true),
                    pool: pool_ref,
                    drops: dropped_ref,
                })
            },
            |g| g.alive.store(false, Ordering::Release),
        )
        .expect("created")
    };

    // First overlay shows and retains a persistent handle across hides.
    assert!(pool.get(0x1000).is_none());
    let persistent_holder = make(0x1000);
    assert_eq!(persistent_holder.id, 1);
    assert_eq!(created.load(Ordering::SeqCst), 1);
    assert_eq!(pool.len(), 1);
    assert!(pool.get(0x1000).is_some_and(|g| Arc::ptr_eq(&g, &persistent_holder)));

    // Repeated transient show/hide cycles reuse the exact same entry without re-creating.
    for _ in 0..10 {
        let transient = make(0x1000);
        assert_eq!(transient.id, 1);
        assert!(Arc::ptr_eq(&persistent_holder, &transient));
        drop(transient);
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
    }
    assert_eq!(created.load(Ordering::SeqCst), 1);

    // Distinct display pointer gets its own isolated entry.
    let other_display = make(0x2000);
    assert_eq!(other_display.id, 2);
    assert_eq!(pool.len(), 2);
    drop(other_display);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(pool.len(), 1);

    // Dropping the last holder tears down the entry and removes its key from the pool.
    drop(persistent_holder);
    assert_eq!(dropped.load(Ordering::SeqCst), 2);
    assert_eq!(pool.len(), 0);

    // A later connection reusing the same display pointer address starts fresh cleanly.
    let fresh = make(0x1000);
    assert_eq!(fresh.id, 3);
    assert_eq!(pool.len(), 1);
    drop(fresh);
    assert_eq!(pool.len(), 0);
}

#[test]
fn display_pool_evicts_dead_entry_and_late_drop_does_not_remove_replacement() {
    let pool = Arc::new(DisplayPool::<FakeGlobals>::new());
    let created = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));

    let make = |key: usize| {
        let pool_ref = pool.clone();
        let created_ref = created.clone();
        let dropped_ref = dropped.clone();
        pool.acquire(
            key,
            |g| g.alive.load(Ordering::Acquire),
            || {
                let id = created_ref.fetch_add(1, Ordering::SeqCst) + 1;
                Some(FakeGlobals {
                    key,
                    id,
                    alive: AtomicBool::new(true),
                    pool: pool_ref,
                    drops: dropped_ref,
                })
            },
            |g| g.alive.store(false, Ordering::Release),
        )
        .expect("created")
    };

    let dead = make(0x3000);
    assert_eq!(dead.id, 1);
    dead.alive.store(false, Ordering::Release);

    // Acquiring while the dead entry is still held evicts it and creates a fresh replacement.
    let live = make(0x3000);
    assert_eq!(live.id, 2);
    assert_eq!(pool.len(), 1);

    // Dropping the dead entry later must NOT evict the live replacement at the same key.
    drop(dead);
    assert_eq!(pool.len(), 1);
    let reused = make(0x3000);
    assert_eq!(reused.id, 2);
    assert!(Arc::ptr_eq(&live, &reused));

    drop(reused);
    drop(live);
    assert_eq!(pool.len(), 0);
}

#[test]
fn display_pool_failed_create_leaves_no_entry() {
    let pool = DisplayPool::<usize>::new();
    let res = pool.acquire(0x4000, |_| true, || None, |_| {});
    assert!(res.is_none());
    assert_eq!(pool.len(), 0);
}

#[test]
fn display_pool_close_marks_current_and_retired_entries_dead_for_matching_key_only() {
    let pool = Arc::new(DisplayPool::<FakeGlobals>::new());
    let created = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));

    let make = |key: usize| {
        let pool_ref = pool.clone();
        let created_ref = created.clone();
        let dropped_ref = dropped.clone();
        pool.acquire(
            key,
            |g| g.alive.load(Ordering::Acquire),
            || {
                let id = created_ref.fetch_add(1, Ordering::SeqCst) + 1;
                Some(FakeGlobals {
                    key,
                    id,
                    alive: AtomicBool::new(true),
                    pool: pool_ref,
                    drops: dropped_ref,
                })
            },
            |g| g.alive.store(false, Ordering::Release),
        )
        .expect("created")
    };

    // Create first entry, temporarily fail is_alive so a second entry replaces it, then restore
    // alive=true on the evicted first entry (simulating a long-lived caller holding a retired
    // SharedGlobals that pool.get(key) no longer returns).
    let retired = make(0x5000);
    retired.alive.store(false, Ordering::Release);
    let current = make(0x5000);
    retired.alive.store(true, Ordering::Release);
    let other_display = make(0x6000);

    assert!(!Arc::ptr_eq(&retired, &current));
    assert!(pool.get(0x5000).is_some_and(|g| Arc::ptr_eq(&g, &current)));

    let marked = AtomicUsize::new(0);
    pool.close(0x5000, |g| {
        g.alive.store(false, Ordering::Release);
        marked.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(marked.load(Ordering::SeqCst), 2, "close must visit both current and retired entries");
    assert!(!current.alive.load(Ordering::Acquire), "current entry must be marked dead");
    assert!(!retired.alive.load(Ordering::Acquire), "evicted/retired entry must also be marked dead");
    assert!(other_display.alive.load(Ordering::Acquire), "other display key must remain alive");

    // Reusing the closed display pointer address after close starts fresh and alive.
    let reused_addr = make(0x5000);
    assert!(reused_addr.alive.load(Ordering::Acquire));
    assert_eq!(reused_addr.id, 4);

    drop(retired);
    drop(current);
    assert!(pool.get(0x5000).is_some_and(|g| Arc::ptr_eq(&g, &reused_addr)));
    drop(reused_addr);
    drop(other_display);
    assert_eq!(pool.len(), 0, "all closed and replaced entries prune once dropped");
}

#[test]
fn display_pool_close_during_inflight_create_invokes_on_closed_and_returns_none() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let on_closed_called = Arc::new(AtomicBool::new(false));
    let alive_at_drop = Arc::new(AtomicBool::new(true));

    struct DropCheck {
        key: usize,
        alive: AtomicBool,
        pool: Arc<DisplayPool<DropCheck>>,
        drops: Arc<AtomicUsize>,
        alive_at_drop: Arc<AtomicBool>,
    }
    impl Drop for DropCheck {
        fn drop(&mut self) {
            self.alive_at_drop.store(self.alive.load(Ordering::Acquire), Ordering::SeqCst);
            self.pool.release(self.key, self);
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    let check_pool = Arc::new(DisplayPool::<DropCheck>::new());
    let res = check_pool.acquire(
        0x7000,
        |g| g.alive.load(Ordering::Acquire),
        || {
            // Simulate display closing while create() runs outside the pool lock.
            check_pool.close(0x7000, |g| g.alive.store(false, Ordering::Release));
            Some(DropCheck {
                key: 0x7000,
                alive: AtomicBool::new(true),
                pool: Arc::clone(&check_pool),
                drops: Arc::clone(&dropped),
                alive_at_drop: Arc::clone(&alive_at_drop),
            })
        },
        |g| {
            on_closed_called.store(true, Ordering::SeqCst);
            g.alive.store(false, Ordering::Release);
        },
    );

    assert!(res.is_none(), "acquire must discard value created across a display close");
    assert!(on_closed_called.load(Ordering::SeqCst), "on_closed must run before Drop");
    assert!(!alive_at_drop.load(Ordering::SeqCst), "value must already be marked dead when Drop runs");
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(check_pool.len(), 0);
}

#[test]
fn display_pool_panicking_create_clears_inflight_slot() {
    let pool = Arc::new(DisplayPool::<usize>::new());
    let pool_clone = Arc::clone(&pool);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        pool_clone.acquire(0x8000, |_| true, || -> Option<usize> { panic!("boom") }, |_| {})
    }));
    assert!(caught.is_err());
    assert_eq!(pool.len(), 0, "inflight guard must prune empty slot after panic");
}

#[test]
fn drain_tracker_flags_peer_queues_when_sibling_drains_shared_inner_queue() {
    let tracker = DrainTracker::new();
    let mut surface_a_gen = tracker.generation();
    let mut surface_b_gen = tracker.generation();

    // Idle: neither surface has pending events.
    assert!(!tracker.has_pending(surface_a_gen, false));
    assert!(!tracker.has_pending(surface_b_gen, false));

    // Zero-event inner drain does not trigger false pending flags.
    tracker.note_inner_drain(0);
    assert!(!tracker.has_pending(surface_a_gen, false));
    assert!(!tracker.has_pending(surface_b_gen, false));

    // Unread event sitting in C queue reports pending on both until drained.
    assert!(tracker.has_pending(surface_a_gen, true));
    assert!(tracker.has_pending(surface_b_gen, true));

    // Surface A drains the shared C queue (moving B's event into B's Rust buffer) and updates A's gen.
    tracker.note_inner_drain(1);
    surface_a_gen = tracker.generation();
    assert!(!tracker.has_pending(surface_a_gen, false));
    assert!(tracker.has_pending(surface_b_gen, false), "peer B must see pending even after C queue is empty");

    // Once B dispatches its own Rust buffer and records the generation, it settles cleanly.
    tracker.note_inner_drain(0);
    surface_b_gen = tracker.generation();
    assert!(!tracker.has_pending(surface_b_gen, false));
}
