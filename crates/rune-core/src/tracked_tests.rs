use std::cell::RefCell;

use std::collections::HashSet;

use super::{Reads, Tracked, TrackedToken, tracked_reads};

#[test]
fn tracked_drop_at_thread_exit_after_version_table_destroyed_does_not_abort() {
    thread_local! {
        static HELD: Tracked<bool> = Tracked::new(false);
    }

    let handle = std::thread::spawn(|| {
        // Initialize the user's thread-local before Rune's VERSIONS table so Rust destroys
        // VERSIONS first (LIFO) at thread exit.
        HELD.with(|h| assert!(!**h));
        // Any write initializes VERSIONS after HELD.
        drop(Tracked::new(0u8));
    });
    handle.join().expect("thread with TLS Tracked exited cleanly");
}

#[test]
fn tracked_operations_during_tls_teardown_after_tables_destroyed_do_not_panic() {
    struct OnExit {
        tracked: Tracked<u32>,
        token: TrackedToken,
        reads: Reads,
    }

    impl Drop for OnExit {
        fn drop(&mut self) {
            // Both VERSIONS and READS are already destroyed on this thread.
            assert_eq!(*self.tracked, 7);
            *self.tracked = 8;
            Tracked::touch(&self.tracked);
            assert_eq!(Tracked::version(&self.tracked), 0);
            assert_eq!(self.token.id(), Tracked::id(&self.tracked));
            assert_eq!(self.token.version(), 0);
            self.token.record();
            assert!(!self.reads.changed());
            self.reads.read();
            let (value, reads) = tracked_reads(|| {
                self.token.record();
                *self.tracked
            });
            assert_eq!(value, 8);
            assert!(!reads.changed());
        }
    }

    thread_local! {
        static EXIT: RefCell<Option<OnExit>> = const { RefCell::new(None) };
    }

    let handle = std::thread::spawn(|| {
        // Initialize EXIT first so its destructor runs after VERSIONS and READS are gone.
        EXIT.with(|slot| assert!(slot.borrow().is_none()));
        let tracked = Tracked::new(7u32);
        let token = Tracked::token(&tracked);
        let (_, reads) = tracked_reads(|| *tracked);
        // Trigger VERSIONS initialization too.
        drop(Tracked::new(0u8));
        EXIT.with(|slot| *slot.borrow_mut() = Some(OnExit { tracked, token, reads }));
    });
    handle.join().expect("thread with TLS teardown Tracked operations exited cleanly");
}

#[test]
fn tracked_versions_and_reads_track_writes_and_drops() {
    let mut value = Tracked::new(10u32);
    assert_eq!(Tracked::version(&value), 0);

    let (seen, reads) = tracked_reads(|| *value);
    assert_eq!(seen, 10);
    assert!(!reads.changed());

    *value = 20;
    assert_eq!(Tracked::version(&value), 1);
    assert!(reads.changed());

    let (_, after_write) = tracked_reads(|| *value);
    assert!(!after_write.changed());

    Tracked::touch(&value);
    assert_eq!(Tracked::version(&value), 2);
    assert!(after_write.changed());

    let (_, before_drop) = tracked_reads(|| *value);
    assert!(!before_drop.changed());
    let id = Tracked::id(&value);
    drop(value);
    assert_eq!(super::version(id), 3);
    assert!(before_drop.changed());
}

#[test]
fn all_hold_checks_batches_and_detects_single_change() {
    assert!(super::all_hold(&[]));
    let mut a = Tracked::new(1u32);
    let b = Tracked::new(2u32);
    let snap = [(Tracked::id(&a), Tracked::version(&a)), (Tracked::id(&b), Tracked::version(&b))];
    assert!(super::all_hold(&snap));
    *a = 3;
    assert!(!super::all_hold(&snap));
    let updated = [(Tracked::id(&a), Tracked::version(&a)), (Tracked::id(&b), Tracked::version(&b))];
    assert!(super::all_hold(&updated));
}

#[test]
fn tracked_token_is_copy_pure_and_tracks_writes_touch_and_drop() {
    let mut value = Tracked::new(42u32);
    let other = Tracked::new(99u32);

    // Calling token(), id(), and version() never allocates a new cell or records a read.
    let ((tok, id, ver), pure_reads) = tracked_reads(|| {
        let tok = Tracked::token(&value);
        (tok, tok.id(), tok.version())
    });
    let copied: TrackedToken = tok;
    assert_eq!(tok, copied);
    assert_eq!(id, Tracked::id(&value));
    assert_eq!(ver, 0);
    assert_ne!(tok, Tracked::token(&other));
    assert!(!format!("{tok:?}").is_empty());

    let mut set = HashSet::new();
    set.insert(tok);
    assert!(set.contains(&copied));

    // Calling record() outside any recording scope is a safe no-op.
    tok.record();

    *value = 43;
    assert!(!pure_reads.changed(), "token/id/version must not record a dependency");
    assert_eq!(tok.version(), 1);

    // Recording via token tracks writes, touch, and drop identically to Deref.
    let (_, reads) = tracked_reads(|| tok.record());
    assert!(!reads.changed());

    *value = 44;
    assert!(reads.changed());
    assert_eq!(tok.version(), 2);

    let (_, after_write) = tracked_reads(|| copied.record());
    assert!(!after_write.changed());
    Tracked::touch(&value);
    assert!(after_write.changed());
    assert_eq!(tok.version(), 3);

    let (_, before_drop) = tracked_reads(|| tok.record());
    assert!(!before_drop.changed());
    drop(value);
    assert_eq!(tok.version(), 4);
    assert!(before_drop.changed());

    // Recording a lingering token after its owning Tracked was dropped never panics and
    // marks the scope changed so callers cannot freeze a stale snapshot forever.
    let (_, after_drop) = tracked_reads(|| tok.record());
    assert!(after_drop.changed(), "lingering token for a dropped cell must not hold");
    assert!(!super::all_hold(&[(tok.id(), tok.version())]));

    // Calling record() outside a scope after drop is also a safe no-op.
    tok.record();
}

#[test]
fn tracked_token_works_with_derived_cache() {
    let cache = crate::Derived::new();
    let mut source = Tracked::new(10u32);
    let tok = Tracked::token(&source);

    let first = cache.get(|| {
        tok.record();
        *Tracked::untracked(&source) * 2
    });
    assert_eq!(*first, 20);
    let second = cache.get(|| panic!("unchanged token should hit Derived cache"));
    assert_eq!(*second, 20);

    *source = 15;
    let third = cache.get(|| {
        tok.record();
        *Tracked::untracked(&source) * 2
    });
    assert_eq!(*third, 30);

    drop(source);
    let fourth = cache.get(|| {
        tok.record();
        99
    });
    assert_eq!(*fourth, 99);
    // Dropped cell never stays cached on subsequent gets.
    let fifth = cache.get(|| {
        tok.record();
        100
    });
    assert_eq!(*fifth, 100);
}

#[test]
fn tracked_partial_eq_records_reads_on_both_sides() {
    let mut a = Tracked::new(1u32);
    let mut b = Tracked::new(1u32);
    let mut unrelated = Tracked::new(99u32);

    // Equal comparison records both `a` and `b`.
    let (same, reads_eq) = tracked_reads(|| a == b);
    assert!(same);
    *unrelated = 100;
    assert!(!reads_eq.changed(), "unrelated cell must not invalidate a == b");
    *a = 2;
    assert!(reads_eq.changed(), "mutating lhs must invalidate a == b");

    // Unequal comparison still records both `a` and `b`.
    let (same_after, reads_lhs) = tracked_reads(|| a == b);
    assert!(!same_after);
    *b = 2;
    assert!(reads_lhs.changed(), "mutating rhs must invalidate a == b");

    // `!=` delegates to `eq` and records both cells.
    let (diff, reads_ne) = tracked_reads(|| a != b);
    assert!(!diff);
    *b = 3;
    assert!(reads_ne.changed(), "mutating rhs must invalidate a != b");

    // Struct with derived PartialEq records reads on compared Tracked fields.
    #[derive(PartialEq)]
    struct Pair {
        first: Tracked<u32>,
        second: Tracked<u32>,
    }
    let left = Pair { first: Tracked::new(5), second: Tracked::new(6) };
    let mut right = Pair { first: Tracked::new(5), second: Tracked::new(6) };
    let (pairs_equal, pair_reads) = tracked_reads(|| left == right);
    assert!(pairs_equal);
    assert!(!pair_reads.changed());
    *right.second = 7;
    assert!(pair_reads.changed(), "derived PartialEq must record compared Tracked fields");

    // Derived cache invalidates when either side of `==` changes.
    let cache = crate::Derived::new();
    let mut x = Tracked::new(10u32);
    let mut y = Tracked::new(10u32);
    assert!(*cache.get(|| x == y));
    assert!(*cache.get(|| panic!("unchanged operands should hit Derived cache")));
    *x = 11;
    assert!(!*cache.get(|| x == y));
    *y = 11;
    assert!(*cache.get(|| x == y));
}

#[test]
fn tracked_serialize_records_read() {
    let mut label = Tracked::new(String::from("alpha"));
    let mut unrelated = Tracked::new(0u32);

    let (json, reads) = tracked_reads(|| serde_json::to_string(&label).expect("serialize string"));
    assert_eq!(json, "\"alpha\"");
    *unrelated = 1;
    assert!(!reads.changed(), "unrelated cell must not invalidate Serialize read");
    *label = String::from("beta");
    assert!(reads.changed(), "mutating serialized Tracked must invalidate recorded reads");

    // Compound serialization records every serialized Tracked cell.
    let a = Tracked::new(3u32);
    let mut b = Tracked::new(4u32);
    let (pair_json, pair_reads) =
        tracked_reads(|| serde_json::to_string(&(&a, &b)).expect("serialize tuple"));
    assert_eq!(pair_json, "[3,4]");
    assert!(!pair_reads.changed());
    *b = 5;
    assert!(pair_reads.changed(), "mutating second serialized element must invalidate reads");

    // Derived cache invalidates when a serialized Tracked value changes.
    let cache = crate::Derived::new();
    let mut count = Tracked::new(7u32);
    assert_eq!(
        cache.get(|| serde_json::to_string(&count).expect("serialize count")).as_str(),
        "7"
    );
    assert_eq!(
        cache.get(|| panic!("unchanged serialized Tracked should hit Derived cache")).as_str(),
        "7"
    );
    *count = 8;
    assert_eq!(
        cache.get(|| serde_json::to_string(&count).expect("serialize updated count")).as_str(),
        "8"
    );
}
#[test]
fn tracked_create_drop_10k_cycles_bounds_tls_versions_and_reuses_slots() {
    std::thread::spawn(|| {
        let seed = Tracked::new(0u32);
        let first_slot = Tracked::id(&seed);
        let mut prev_tok = Tracked::token(&seed);
        drop(seed);
        assert_eq!(super::tls_allocated_pages(), 0, "dropping untouched seed allocates no TLS page");

        for i in 0..10_000u32 {
            let mut cell = Tracked::new(i);
            assert_eq!(Tracked::id(&cell), first_slot, "single-cell churn reuses local slot");
            assert_eq!(Tracked::version(&cell), 0, "recycled slot starts at version 0");
            let tok = Tracked::token(&cell);
            assert_ne!(tok, prev_tok, "each reuse mints a distinct generation token");
            *cell = i.wrapping_add(1);
            assert_eq!(Tracked::version(&cell), 1);
            prev_tok = tok;
        }
        assert_eq!(
            super::tls_allocated_pages(),
            1,
            "10k sequential create/write/drop cycles must stay on a single TLS page"
        );

        let mut batch_slots = HashSet::new();
        for round in 0..1_000u32 {
            let mut batch: Vec<_> = (0..16).map(|j| Tracked::new(round * 16 + j)).collect();
            for cell in &mut batch {
                batch_slots.insert(Tracked::id(cell));
                **cell += 1;
            }
        }
        assert_eq!(batch_slots.len(), 16, "16-cell batch churn reuses the same 16 slots");
        assert!(
            super::tls_allocated_pages() <= 16,
            "TLS pages stay bounded by peak live cells, got {}",
            super::tls_allocated_pages()
        );
    })
    .join()
    .expect("create/drop churn thread panicked");
}

#[test]
fn tracked_untouched_drop_and_high_slot_avoid_tls_gap_allocations() {
    std::thread::spawn(|| {
        for i in 0..10_000u32 {
            drop(Tracked::new(i));
        }
        assert_eq!(super::tls_allocated_pages(), 0, "untouched cells allocate zero TLS pages");

        let mut held = Vec::with_capacity(2_048);
        let mut high = loop {
            let cell = Tracked::new(0u32);
            if Tracked::id(&cell) >= 2_048 {
                break cell;
            }
            held.push(cell);
        };
        assert_eq!(super::tls_allocated_pages(), 0, "allocating 2048+ untouched cells allocates no pages");
        *high = 42;
        assert_eq!(
            super::tls_allocated_pages(),
            1,
            "writing a high slot allocates only its own page without filling the gap"
        );
        drop(high);
        drop(held);
        assert_eq!(super::tls_allocated_pages(), 1);
    })
    .join()
    .expect("high-slot sparse TLS thread panicked");
}

#[test]
fn tracked_slot_reuse_aba_invalidates_stale_reads_tokens_and_derived() {
    std::thread::spawn(|| {
        let mut a = Tracked::new(10u32);
        let id_a = Tracked::id(&a);
        let tok_a = Tracked::token(&a);
        let (_, reads_v0) = tracked_reads(|| *a);
        *a = 20;
        *a = 30;
        assert_eq!(Tracked::version(&a), 2);
        let (_, reads_v2) = tracked_reads(|| *a);
        let derived_a = crate::Derived::new();
        assert_eq!(*derived_a.get(|| *a), 30);
        let derived_tok = crate::Derived::new();
        assert_eq!(*derived_tok.get(|| { tok_a.record(); 30 }), 30);

        drop(a);
        assert!(reads_v0.changed());
        assert!(reads_v2.changed());

        // Immediate allocation on the same thread pops `id_a` from `LOCAL_FREE`.
        let mut b = Tracked::new(100u32);
        assert_eq!(Tracked::id(&b), id_a, "expected immediate local slot reuse");
        let tok_b = Tracked::token(&b);
        assert_ne!(tok_a, tok_b, "recycled slot must have a distinct TrackedToken");
        assert_eq!(Tracked::version(&b), 0);

        // Stale reads stay invalidated at both v0 and matching write count v2.
        assert!(reads_v0.changed(), "ABA at v0 must invalidate stale reads");
        assert!(reads_v2.changed(), "ABA before writes must invalidate stale reads");
        let (_, reads_b0) = tracked_reads(|| *b);
        assert!(!reads_b0.changed());
        *b = 200;
        *b = 300;
        assert_eq!(Tracked::version(&b), 2);
        assert!(reads_v2.changed(), "ABA with matching slot and write count must still invalidate");
        assert!(reads_b0.changed());

        // Fresh token/reads on `b` hold cleanly, while lingering `tok_a` stays dirty.
        let (_, reads_b2) = tracked_reads(|| tok_b.record());
        assert!(!reads_b2.changed());
        let (_, stale_tok_reads) = tracked_reads(|| tok_a.record());
        assert!(stale_tok_reads.changed(), "lingering token must not alias recycled slot");

        // Derived caches observing dropped `a` or lingering `tok_a` must recompute.
        assert_eq!(*derived_a.get(|| *b), 300);
        assert_eq!(*derived_a.get(|| panic!("derived on live b should hit")), 300);
        assert_eq!(*derived_tok.get(|| { tok_a.record(); 1 }), 1);
        assert_eq!(*derived_tok.get(|| { tok_a.record(); 2 }), 2);
        drop(b);

        // Mid-scope drop-and-reuse inside a single recording scope must invalidate both
        // generational and legacy snapshots.
        let scope = super::ReadScope::new();
        let first = Tracked::new(1u32);
        let reused_slot = Tracked::id(&first);
        let _ = *first;
        drop(first);
        let second = Tracked::new(2u32);
        assert_eq!(Tracked::id(&second), reused_slot);
        let _ = *second;
        let gen_states = scope.finish_generational();
        assert_eq!(gen_states.len(), 2, "distinct generations must not collapse");
        assert!(!super::all_hold_generational(&gen_states));

        let legacy_scope = super::ReadScope::new();
        let old = second;
        let _ = *old;
        drop(old);
        let newer = Tracked::new(3u32);
        assert_eq!(Tracked::id(&newer), reused_slot);
        let _ = *newer;
        let legacy_states = legacy_scope.finish();
        assert!(!super::all_hold(&legacy_states), "DEAD read must win slot dedup");
        drop(newer);
    })
    .join()
    .expect("ABA test thread panicked");
}

#[test]
fn tracked_slot_bucket_mapping_and_generation_retirement_are_exact() {
    assert_eq!(super::slab::bucket_of(0), (0, 0));
    assert_eq!(super::slab::bucket_of(255), (0, 255));
    assert_eq!(super::slab::bucket_of(256), (1, 0));
    assert_eq!(super::slab::bucket_of(767), (1, 511));
    assert_eq!(super::slab::bucket_of(768), (2, 0));
    assert_eq!(super::slab::bucket_of(u32::MAX), (24, 255));

    assert_eq!(super::slab::next_dead_generation(1), (2, true));
    assert_eq!(super::slab::next_dead_generation(3), (4, true));
    assert_eq!(super::slab::next_dead_generation(u32::MAX - 4), (u32::MAX - 3, true));
    assert_eq!(
        super::slab::next_dead_generation(u32::MAX - 2),
        (super::slab::RETIRED_GEN, false),
        "slot must retire before generation can wrap"
    );
    assert_eq!(super::slab::next_dead_generation(u32::MAX), (super::slab::RETIRED_GEN, false));
}

#[test]
fn tracked_cross_thread_drop_invalidates_and_bounds_producer_consumer() {
    let mut cell = Tracked::new(10u32);
    *cell = 11;
    *cell = 12;
    let tok = Tracked::token(&cell);
    let (_, reads) = tracked_reads(|| *cell);
    assert!(!reads.changed());

    // Drop on a different thread; observer on this thread must still see invalidation.
    std::thread::spawn(move || drop(cell))
        .join()
        .expect("cross-thread drop panicked");

    assert!(reads.changed(), "cross-thread drop must invalidate recorded reads");
    assert_eq!(tok.version(), 3, "cross-thread drop advances reported version past local writes");
    let (_, after_drop) = tracked_reads(|| tok.record());
    assert!(after_drop.changed(), "lingering token after cross-thread drop must not hold");

    // Producer-consumer handoff across two threads stays bounded via LOCAL_FREE flush.
    let (tx, rx) = std::sync::mpsc::sync_channel::<Tracked<u32>>(1);
    let consumer = std::thread::spawn(move || {
        while let Ok(item) = rx.recv() {
            drop(item);
        }
        assert_eq!(super::tls_allocated_pages(), 0, "consumer dropping untouched cells allocates 0 pages");
    });
    let mut seen_slots = HashSet::new();
    for i in 0..1_000u32 {
        let item = Tracked::new(i);
        seen_slots.insert(Tracked::id(&item));
        tx.send(item).expect("send tracked item");
    }
    drop(tx);
    consumer.join().expect("consumer thread panicked");
    assert!(
        seen_slots.len() < 300,
        "producer-consumer handoff must recycle slots across threads, saw {} distinct slots",
        seen_slots.len()
    );
}

#[test]
fn tracked_set_equality_cutoff_does_not_record_read_or_shadow_inner_set() {
    let mut count = Tracked::new(5u32);
    let (_, reads) = tracked_reads(|| *count);
    assert!(!reads.changed());

    assert!(!Tracked::set(&mut count, 5), "equal value must return false");
    assert_eq!(Tracked::version(&count), 0, "equal set must not bump version");
    assert!(!reads.changed(), "equal set must not invalidate reads");

    // Calling Tracked::set inside tracked_reads must not record a read dependency.
    let (changed, write_only_reads) = tracked_reads(|| Tracked::set(&mut count, 6));
    assert!(changed, "distinct value must return true");
    assert_eq!(*Tracked::untracked(&count), 6);
    assert_eq!(Tracked::version(&count), 1);
    assert!(reads.changed());
    *count = 7;
    assert!(!write_only_reads.changed(), "Tracked::set must not record a read");

    // Non-PartialEq types remain fully usable.
    struct NoEq(u32);
    let mut opaque = Tracked::new(NoEq(1));
    opaque.0 = 2;
    assert_eq!(Tracked::version(&opaque), 1);
    assert_eq!(Tracked::untracked(&opaque).0, 2);

    // Associated-function form never shadows inner `.set(...)` (e.g. `Cell::set`).
    let flag = Tracked::new(std::cell::Cell::new(false));
    flag.set(true);
    assert!(flag.get());

    // Version is bumped before the replaced value's Drop runs.
    struct CheckOnDrop {
        val: u32,
        tok: Option<TrackedToken>,
        saw_version: std::rc::Rc<std::cell::Cell<Option<u64>>>,
    }
    impl PartialEq for CheckOnDrop {
        fn eq(&self, other: &Self) -> bool {
            self.val == other.val
        }
    }
    impl Drop for CheckOnDrop {
        fn drop(&mut self) {
            if let Some(tok) = self.tok.take() {
                self.saw_version.set(Some(tok.version()));
            }
        }
    }
    let saw_version = std::rc::Rc::new(std::cell::Cell::new(None));
    let mut guarded = Tracked::new(CheckOnDrop {
        val: 1,
        tok: None,
        saw_version: saw_version.clone(),
    });
    let tok = Tracked::token(&guarded);
    guarded.tok = Some(tok); // version becomes 1
    assert!(Tracked::set(
        &mut guarded,
        CheckOnDrop { val: 2, tok: None, saw_version: saw_version.clone() }
    ));
    assert_eq!(saw_version.get(), Some(2), "version must bump before old value drops");
}

#[test]
fn derived_get_eq_reuses_rc_forwards_reads_and_is_panic_and_drop_safe() {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    let mut input = Tracked::new(2u32);
    let cache = crate::Derived::new();
    let calls = Cell::new(0u32);

    let first = cache.get_eq(|| {
        calls.set(calls.get() + 1);
        (*input).is_multiple_of(2)
    });
    assert!(*first);
    assert_eq!(calls.get(), 1);

    // Warm hit skips recomputation and returns same Rc.
    let warm = cache.get_eq(|| panic!("warm hit should not recompute"));
    assert!(Rc::ptr_eq(&first, &warm));

    // Upstream changes to another even number: recomputes, reuses existing Rc, and forwards new
    // upstream version to an enclosing recording scope.
    *input = 4;
    let (reused, outer_reads) = tracked_reads(|| {
        cache.get_eq(|| {
            calls.set(calls.get() + 1);
            (*input).is_multiple_of(2)
        })
    });
    assert_eq!(calls.get(), 2);
    assert!(Rc::ptr_eq(&first, &reused), "equal recompute must reuse existing Rc");
    assert!(!outer_reads.changed());

    // Stored reads updated to latest version -> next call hits warm cache.
    let warm_after_eq = cache.get_eq(|| panic!("updated reads should hit cache"));
    assert!(Rc::ptr_eq(&first, &warm_after_eq));

    // Subsequent upstream change that flips output MUST invalidate outer_reads (never pin stale).
    *input = 5;
    assert!(outer_reads.changed(), "get_eq must forward upstream reads to outer scope");
    let flipped = cache.get_eq(|| {
        calls.set(calls.get() + 1);
        (*input).is_multiple_of(2)
    });
    assert_eq!(calls.get(), 3);
    assert!(!*flipped);
    assert!(!Rc::ptr_eq(&first, &flipped), "unequal recompute allocates a fresh Rc");
    assert!(*first, "retained snapshot keeps prior value");

    // Key change producing equal value also updates stored key and reuses Rc.
    let keyed_a = cache.get_or_compute_eq("k1", || (*input).is_multiple_of(2));
    assert!(Rc::ptr_eq(&flipped, &keyed_a));
    let keyed_hit = cache.get_or_compute_eq("k1", || panic!("updated key should hit"));
    assert!(Rc::ptr_eq(&flipped, &keyed_hit));

    // Panic during get_or_compute_eq preserves previous entry and restores enclosing recorder.
    let mut failed = Tracked::new(0u32);
    let (_, after_panic_reads) = tracked_reads(|| {
        assert!(catch_unwind(AssertUnwindSafe(|| {
            cache.get_or_compute_eq("k2", || {
                let _ = *failed;
                panic!("boom");
            })
        }))
        .is_err());
    });
    *failed = 1;
    assert!(!after_panic_reads.changed(), "failed get_or_compute_eq frame was discarded");
    assert!(Rc::ptr_eq(&flipped, &cache.get_or_compute_eq("k1", || panic!("entry intact"))));

    // Re-entrancy unwinds cleanly.
    assert!(catch_unwind(AssertUnwindSafe(|| cache.get_eq(|| *cache.get_eq(|| true)))).is_err());

    // Discarded equal value's Drop runs after RefCell borrow is released.
    struct ReenterOnDrop {
        val: u32,
        on_drop: Option<Box<dyn FnOnce()>>,
    }
    impl PartialEq for ReenterOnDrop {
        fn eq(&self, other: &Self) -> bool {
            self.val == other.val
        }
    }
    impl Drop for ReenterOnDrop {
        fn drop(&mut self) {
            if let Some(f) = self.on_drop.take() {
                f();
            }
        }
    }
    let drop_cache = Rc::new(crate::Derived::new());
    let weak = Rc::downgrade(&drop_cache);
    let reentered = Rc::new(Cell::new(false));
    let flag = reentered.clone();
    let keep = drop_cache.get_or_compute_eq(0, || ReenterOnDrop { val: 7, on_drop: None });
    let same = drop_cache.get_or_compute_eq(1, || ReenterOnDrop {
        val: 7,
        on_drop: Some(Box::new(move || {
            let c = weak.upgrade().unwrap();
            let hit = c.get_or_compute_eq(1, || panic!("updated key must already be installed"));
            assert_eq!(hit.val, 7);
            flag.set(true);
        })),
    });
    assert!(Rc::ptr_eq(&keep, &same));
    assert!(reentered.get(), "discarded value Drop re-entered safely after borrow release");

    // Comparing outputs that contain nested Tracked fields does not attach reads of the discarded
    // Tracked cell to an enclosing scope.
    #[derive(PartialEq)]
    struct Wrapped(Tracked<u32>);
    let wrap_cache = crate::Derived::new();
    let _ = wrap_cache.get_or_compute_eq(0, || Wrapped(Tracked::new(9)));
    let (_, wrap_reads) = tracked_reads(|| {
        let _ = wrap_cache.get_or_compute_eq(1, || Wrapped(Tracked::new(9)));
    });
    assert!(!wrap_reads.changed(), "equality check must pause tracking on discarded nested Tracked");
}
