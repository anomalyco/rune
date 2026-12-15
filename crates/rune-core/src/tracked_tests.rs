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
            // READS and LOCAL_FREE are already destroyed on this thread, while global atomic
            // slot versions remain live and accurate during TLS teardown.
            assert_eq!(*self.tracked, 7);
            *self.tracked = 8;
            Tracked::touch(&self.tracked);
            assert_eq!(Tracked::version(&self.tracked), 2);
            assert_eq!(self.token.id(), Tracked::id(&self.tracked));
            assert_eq!(self.token.version(), 2);
            self.token.record();
            assert!(self.reads.changed());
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
    let tok = Tracked::token(&value);
    drop(value);
    assert_eq!(tok.version(), 3);
    assert!(before_drop.changed());
}

#[test]
fn all_hold_generational_checks_batches_and_detects_single_change() {
    assert!(super::all_hold_generational(&[]));
    let mut a = Tracked::new(1u32);
    let b = Tracked::new(2u32);
    let snap = [
        (Tracked::packed_key(&a), Tracked::version(&a)),
        (Tracked::packed_key(&b), Tracked::version(&b)),
    ];
    assert!(super::all_hold_generational(&snap));
    *a = 3;
    assert!(!super::all_hold_generational(&snap));
    let updated = [
        (Tracked::packed_key(&a), Tracked::version(&a)),
        (Tracked::packed_key(&b), Tracked::version(&b)),
    ];
    assert!(super::all_hold_generational(&updated));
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
    assert!(!super::all_hold_generational(&[(tok.packed_key(), tok.version())]));

    // Calling record() outside a scope after drop is also a safe no-op.
    tok.record();
}

#[test]
fn tracked_token_works_with_derived_cache() {
    let cache = crate::Selector::new();
    let mut source = Tracked::new(10u32);
    let tok = Tracked::token(&source);

    let first = cache.get(|| {
        tok.record();
        *Tracked::untracked(&source) * 2
    });
    assert_eq!(*first, 20);
    let second = cache.get(|| panic!("unchanged token should hit Selector cache"));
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

    // Selector cache invalidates when either side of `==` changes.
    let cache = crate::Selector::new();
    let mut x = Tracked::new(10u32);
    let mut y = Tracked::new(10u32);
    assert!(*cache.get(|| x == y));
    assert!(*cache.get(|| panic!("unchanged operands should hit Selector cache")));
    *x = 11;
    assert!(!*cache.get(|| x == y));
    *y = 11;
    assert!(*cache.get(|| x == y));
}

#[cfg(feature = "json")]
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

    // Selector cache invalidates when a serialized Tracked value changes.
    let cache = crate::Selector::new();
    let mut count = Tracked::new(7u32);
    assert_eq!(
        cache.get(|| serde_json::to_string(&count).expect("serialize count")).as_str(),
        "7"
    );
    assert_eq!(
        cache.get(|| panic!("unchanged serialized Tracked should hit Selector cache")).as_str(),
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
        let first_slot = Tracked::slot(&seed);
        let mut prev_id = Tracked::id(&seed);
        let mut prev_tok = Tracked::token(&seed);
        drop(seed);

        for i in 0..10_000u32 {
            let mut cell = Tracked::new(i);
            assert_eq!(Tracked::slot(&cell), first_slot, "single-cell churn reuses local slab slot");
            assert_eq!(Tracked::version(&cell), 0, "recycled slot starts at version 0");
            let id = Tracked::id(&cell);
            let tok = Tracked::token(&cell);
            assert!(id > prev_id, "public Tracked::id must stay strictly monotonic and never reuse");
            assert_eq!(tok.id(), id, "TrackedToken::id must match Tracked::id");
            assert_ne!(tok.id(), prev_tok.id(), "TrackedToken::id must never reuse across drop");
            assert_ne!(tok, prev_tok, "each reuse mints a distinct generation token");
            *cell = i.wrapping_add(1);
            assert_eq!(Tracked::version(&cell), 1);
            prev_id = id;
            prev_tok = tok;
        }

        let mut batch_slots = HashSet::new();
        for round in 0..1_000u32 {
            let mut batch: Vec<_> = (0..16).map(|j| Tracked::new(round * 16 + j)).collect();
            for cell in &mut batch {
                batch_slots.insert(Tracked::slot(cell));
                **cell += 1;
            }
        }
        assert_eq!(batch_slots.len(), 16, "16-cell batch churn reuses the same 16 slab slots");
        assert!(
            super::slab::allocated_slot_buckets() <= 8,
            "global slot buckets stay bounded by peak live cells, got {}",
            super::slab::allocated_slot_buckets()
        );
    })
    .join()
    .expect("create/drop churn thread panicked");
}

#[test]
fn tracked_untouched_drop_and_high_slot_stay_bounded() {
    std::thread::spawn(|| {
        let seed = Tracked::new(0u32);
        let first_slot = Tracked::slot(&seed);
        drop(seed);
        for i in 0..10_000u32 {
            let cell = Tracked::new(i);
            assert_eq!(Tracked::slot(&cell), first_slot);
            assert_eq!(Tracked::version(&cell), 0);
        }

        let mut held = Vec::with_capacity(2_048);
        let mut high = loop {
            let cell = Tracked::new(0u32);
            if Tracked::slot(&cell) >= 2_048 {
                break cell;
            }
            held.push(cell);
        };
        let high_slot = Tracked::slot(&high);
        assert_eq!(Tracked::version(&high), 0);
        *high = 42;
        assert_eq!(Tracked::version(&high), 1);
        drop(high);

        let reused = Tracked::new(7u32);
        assert_eq!(Tracked::slot(&reused), high_slot);
        assert_eq!(Tracked::version(&reused), 0);
        drop(reused);
        drop(held);
    })
    .join()
    .expect("high-slot thread panicked");
}

#[test]
fn tracked_slot_reuse_aba_invalidates_stale_reads_tokens_and_derived() {
    std::thread::spawn(|| {
        let mut a = Tracked::new(10u32);
        let slot_a = Tracked::slot(&a);
        let id_a = Tracked::id(&a);
        let tok_a = Tracked::token(&a);
        let (_, reads_v0) = tracked_reads(|| *a);
        *a = 20;
        *a = 30;
        assert_eq!(Tracked::version(&a), 2);
        let (_, reads_v2) = tracked_reads(|| *a);
        let derived_a = crate::Selector::new();
        assert_eq!(*derived_a.get(|| *a), 30);
        let derived_tok = crate::Selector::new();
        assert_eq!(*derived_tok.get(|| { tok_a.record(); 30 }), 30);

        drop(a);
        assert_eq!(tok_a.version(), 3, "drop advances lingering token version past last write");
        assert!(reads_v0.changed());
        assert!(reads_v2.changed());

        // Immediate allocation on the same thread pops `slot_a` from `LOCAL_FREE` while issuing a
        // fresh never-reused public `id`.
        let mut b = Tracked::new(100u32);
        assert_eq!(Tracked::slot(&b), slot_a, "expected immediate local slab slot reuse");
        assert_eq!(
            tok_a.version(),
            u64::MAX,
            "recycled slot must report monotonic u64::MAX sentinel for stale token"
        );
        assert_ne!(Tracked::id(&b), id_a, "Tracked::id must never be reused on slot recycling");
        let tok_b = Tracked::token(&b);
        assert_ne!(tok_a.id(), tok_b.id(), "TrackedToken::id must never be reused");
        assert_ne!(tok_a, tok_b, "recycled slot must have a distinct TrackedToken");
        assert_eq!(Tracked::version(&b), 0);
        assert_ne!((id_a, 0u64), (Tracked::id(&b), Tracked::version(&b)));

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

        // Selector caches observing dropped `a` or lingering `tok_a` must recompute.
        assert_eq!(*derived_a.get(|| *b), 300);
        assert_eq!(*derived_a.get(|| panic!("derived on live b should hit")), 300);
        assert_eq!(*derived_tok.get(|| { tok_a.record(); 1 }), 1);
        assert_eq!(*derived_tok.get(|| { tok_a.record(); 2 }), 2);
        drop(b);

        // Mid-scope drop-and-reuse inside a single recording scope keeps distinct generations
        // and invalidates the snapshot.
        let scope = super::ReadScope::new();
        let first = Tracked::new(1u32);
        let reused_slot = Tracked::slot(&first);
        let first_id = Tracked::id(&first);
        let _ = *first;
        drop(first);
        let second = Tracked::new(2u32);
        assert_eq!(Tracked::slot(&second), reused_slot);
        assert_ne!(Tracked::id(&second), first_id);
        let _ = *second;
        let gen_states = scope.finish_generational();
        assert_eq!(gen_states.len(), 2, "distinct generations must not collapse");
        assert!(!super::all_hold_generational(&gen_states));
        drop(second);
    })
    .join()
    .expect("ABA test thread panicked");
}

#[test]
fn tracked_ids_are_unique_across_all_constructors_even_when_slots_recycle() {
    std::thread::spawn(|| {
        let a = Tracked::new(1u32);
        let slot = Tracked::slot(&a);
        let id_new = Tracked::id(&a);
        let tok_new = Tracked::token(&a);
        let c = a.clone();
        let id_clone = Tracked::id(&c);
        drop(c);
        drop(a);

        let b: Tracked<u32> = Tracked::default();
        assert_eq!(Tracked::slot(&b), slot, "default() reuses freed slab slot");
        let id_default = Tracked::id(&b);
        let tok_default = Tracked::token(&b);
        drop(b);

        let d = Tracked::from(9u32);
        assert_eq!(Tracked::slot(&d), slot, "from() reuses freed slab slot");
        let id_from = Tracked::id(&d);
        let tok_from = Tracked::token(&d);

        let ids: HashSet<u64> = [id_new, id_clone, id_default, id_from].into_iter().collect();
        assert_eq!(ids.len(), 4, "all constructors must issue distinct never-reused ids");
        assert_ne!((tok_new.id(), 0u64), (tok_default.id(), Tracked::version(&d)));
        assert_ne!(tok_default.id(), tok_from.id());
        drop(d);
    })
    .join()
    .expect("unique id constructor test thread panicked");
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

    // Drop on a different thread while keeping its LOCAL_FREE alive until we inspect the
    // exact pre-recycle post-drop version (avoiding parallel test threads recycling the slot).
    let (dropped_tx, dropped_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (exit_tx, exit_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let dropper = std::thread::spawn(move || {
        drop(cell);
        dropped_tx.send(()).expect("signal cross-thread drop");
        exit_rx.recv().expect("wait to release local free slot");
    });
    dropped_rx.recv().expect("await cross-thread drop");

    assert!(reads.changed(), "cross-thread drop must invalidate recorded reads");
    assert_eq!(tok.version(), 3, "cross-thread drop advances reported version past local writes");
    let (_, after_drop) = tracked_reads(|| tok.record());
    assert!(after_drop.changed(), "lingering token after cross-thread drop must not hold");
    exit_tx.send(()).expect("release dropper thread");
    dropper.join().expect("cross-thread drop panicked");

    // Producer-consumer handoff across two threads stays bounded via LOCAL_FREE flush.
    let (tx, rx) = std::sync::mpsc::sync_channel::<Tracked<u32>>(1);
    let consumer = std::thread::spawn(move || {
        while let Ok(item) = rx.recv() {
            drop(item);
        }
    });
    const HANDOFFS: u32 = 2_000;
    let mut seen_slots = HashSet::new();
    let mut seen_ids = HashSet::with_capacity(HANDOFFS as usize);
    for i in 0..HANDOFFS {
        let item = Tracked::new(i);
        seen_slots.insert(Tracked::slot(&item));
        seen_ids.insert(Tracked::id(&item));
        tx.send(item).expect("send tracked item");
    }
    drop(tx);
    consumer.join().expect("consumer thread panicked");
    assert_eq!(seen_ids.len(), HANDOFFS as usize, "every Tracked::id must be unique");
    assert!(
        seen_slots.len() < (HANDOFFS as usize) / 2,
        "producer-consumer handoff must recycle slots across threads, saw {} distinct slots out of {HANDOFFS}",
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

    // Nested Tracked comparison inside Tracked::set runs paused so neither equal nor unequal
    // updates attach reads of the soon-to-be-dropped inner Tracked cell.
    #[derive(PartialEq)]
    struct Nested(Tracked<u32>);
    let mut nested = Tracked::new(Nested(Tracked::new(1)));
    let (eq_changed, eq_reads) = tracked_reads(|| Tracked::set(&mut nested, Nested(Tracked::new(1))));
    assert!(!eq_changed);
    assert!(!eq_reads.changed(), "equal nested Tracked::set must not record dropped operand");
    let (neq_changed, neq_reads) = tracked_reads(|| Tracked::set(&mut nested, Nested(Tracked::new(2))));
    assert!(neq_changed);
    assert!(!neq_reads.changed(), "unequal nested Tracked::set must not record replaced operand");
}

#[test]
fn derived_get_eq_reuses_rc_forwards_reads_and_is_panic_and_drop_safe() {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    let mut input = Tracked::new(2u32);
    let cache = crate::Selector::new();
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
    let drop_cache = Rc::new(crate::Selector::new());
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
    let wrap_cache = crate::Selector::new();
    let _ = wrap_cache.get_or_compute_eq(0, || Wrapped(Tracked::new(9)));
    let (_, wrap_reads) = tracked_reads(|| {
        let _ = wrap_cache.get_or_compute_eq(1, || Wrapped(Tracked::new(9)));
    });
    assert!(!wrap_reads.changed(), "equality check must pause tracking on discarded nested Tracked");

    // A panic inside PartialEq::eq runs with RefCell unborrowed so dropping the new value during
    // unwind can safely inspect the cache without double-panic abort, and keeps the old entry.
    struct PanicOnEq {
        val: u32,
        panic_eq: bool,
        on_drop: Option<Box<dyn FnOnce()>>,
    }
    impl PartialEq for PanicOnEq {
        fn eq(&self, other: &Self) -> bool {
            if self.panic_eq || other.panic_eq {
                panic!("eq failed");
            }
            self.val == other.val
        }
    }
    impl Drop for PanicOnEq {
        fn drop(&mut self) {
            if let Some(f) = self.on_drop.take() {
                f();
            }
        }
    }
    let eq_cache = Rc::new(crate::Selector::new());
    let eq_weak = Rc::downgrade(&eq_cache);
    let drop_saw_old = Rc::new(Cell::new(false));
    let drop_flag = drop_saw_old.clone();
    let initial = eq_cache.get_or_compute_eq(0, || PanicOnEq { val: 42, panic_eq: false, on_drop: None });
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        eq_cache.get_or_compute_eq(1, || PanicOnEq {
            val: 42,
            panic_eq: true,
            on_drop: Some(Box::new(move || {
                let c = eq_weak.upgrade().unwrap();
                let hit = c.get_or_compute_eq(0, || panic!("old entry must remain intact"));
                assert_eq!(hit.val, 42);
                drop_flag.set(true);
            })),
        })
    }));
    assert!(unwound.is_err(), "PartialEq panic must unwind cleanly");
    assert!(drop_saw_old.get(), "Drop during eq unwind saw unborrowed cache with intact old entry");
    assert!(Rc::ptr_eq(&initial, &eq_cache.get_or_compute_eq(0, || panic!("still cached"))));
}

#[test]
fn tracked_id_is_u64_and_crosses_u32_max_without_panicking() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicU64, Ordering};

    let cell = Tracked::new(1u8);
    let id: u64 = Tracked::id(&cell);
    let tok_id: u64 = Tracked::token(&cell).id();
    assert_eq!(id, tok_id);

    // Crossing u32::MAX stays strictly monotonic and never panics.
    let boundary = u64::from(u32::MAX);
    let counter = AtomicU64::new(boundary - 1);
    assert_eq!(super::slab::alloc_id_from(&counter), boundary - 1);
    assert_eq!(super::slab::alloc_id_from(&counter), boundary);
    assert_eq!(super::slab::alloc_id_from(&counter), boundary + 1);
    assert_eq!(super::slab::alloc_id_from(&counter), boundary + 2);
    assert_eq!(counter.load(Ordering::Relaxed), boundary + 3);

    // True u64::MAX exhaustion still panics instead of wrapping silently to 0.
    let exhausted = AtomicU64::new(u64::MAX);
    let panicked = catch_unwind(AssertUnwindSafe(|| super::slab::alloc_id_from(&exhausted)));
    assert!(panicked.is_err(), "u64::MAX exhaustion must not wrap silently");
    assert_eq!(exhausted.load(Ordering::Relaxed), u64::MAX);

    // Per-slot version increments wrap across the 63-bit boundary without leaving `DEAD` set.
    let version = AtomicU64::new(super::slab::DEAD - 1);
    super::slab::bump_version_atomic(&version);
    assert_eq!(version.load(Ordering::Relaxed), 0);
    super::slab::bump_version_atomic(&version);
    assert_eq!(version.load(Ordering::Relaxed), 1);
}

#[test]
fn tracked_cross_thread_writes_invalidate_reads_tokens_derived_and_selector() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Tracked<u32>>();
    assert_send_sync::<TrackedToken>();

    // 1. Cross-thread DerefMut and Tracked::set invalidate Reads, TrackedToken, ad-hoc Selector, and computed Selector.
    let shared = Arc::new(Mutex::new(Tracked::new(10u32)));
    let tok = Tracked::token(&shared.lock().expect("lock"));
    let derived = crate::Selector::new();
    let sel_source = Arc::clone(&shared);
    let selector = crate::Selector::computed(move || **sel_source.lock().expect("lock"));

    let (initial, reads_v0) = tracked_reads(|| **shared.lock().expect("lock"));
    assert_eq!(initial, 10);
    assert_eq!(*derived.get(|| **shared.lock().expect("lock")), 10);
    assert_eq!(*selector.read(), 10);
    assert_eq!(selector.evaluations(), 1);
    assert!(!reads_v0.changed());
    assert!(!selector.is_dirty());

    let w1 = Arc::clone(&shared);
    std::thread::spawn(move || {
        **w1.lock().expect("lock") = 20;
    })
    .join()
    .expect("DerefMut worker panicked");

    assert_eq!(tok.version(), 1);
    assert_eq!(Tracked::version(&shared.lock().expect("lock")), 1);
    assert!(reads_v0.changed(), "cross-thread DerefMut must invalidate Reads");
    assert!(selector.is_dirty(), "cross-thread DerefMut must advance selector global epoch");
    assert_eq!(*derived.get(|| **shared.lock().expect("lock")), 20);
    assert_eq!(*selector.read(), 20);
    assert_eq!(selector.evaluations(), 2);

    // Equal Tracked::set on another thread does not bump version or invalidate readers.
    let (_, reads_v1) = tracked_reads(|| **shared.lock().expect("lock"));
    let w2 = Arc::clone(&shared);
    std::thread::spawn(move || {
        let mut guard = w2.lock().expect("lock");
        let target: &mut Tracked<u32> = &mut guard;
        assert!(!Tracked::set(target, 20));
    })
    .join()
    .expect("equal set worker panicked");
    assert_eq!(tok.version(), 1);
    assert!(!reads_v1.changed(), "equal cross-thread Tracked::set must not invalidate");
    assert!(!selector.is_dirty());

    // Distinct Tracked::set on another thread bumps version and invalidates all readers.
    let w3 = Arc::clone(&shared);
    std::thread::spawn(move || {
        let mut guard = w3.lock().expect("lock");
        let target: &mut Tracked<u32> = &mut guard;
        assert!(Tracked::set(target, 30));
    })
    .join()
    .expect("distinct set worker panicked");
    assert_eq!(tok.version(), 2);
    assert!(reads_v1.changed(), "cross-thread Tracked::set must invalidate Reads");
    assert!(selector.is_dirty(), "cross-thread Tracked::set must dirty Selector");
    assert_eq!(*derived.get(|| **shared.lock().expect("lock")), 30);
    assert_eq!(*selector.read(), 30);
    assert_eq!(selector.evaluations(), 3);

    // 2. Concurrent cross-thread Tracked::touch (&Tracked<T>: Sync) loses zero increments and invalidates.
    let cell = Arc::new(Tracked::new(AtomicU32::new(1)));
    let cell_tok = Tracked::token(&cell);
    let cell_derived = crate::Selector::new();
    let sel_cell = Arc::clone(&cell);
    let cell_selector = crate::Selector::computed(move || sel_cell.load(Ordering::Acquire));

    let (seen, touch_reads) = tracked_reads(|| cell.load(Ordering::Acquire));
    assert_eq!(seen, 1);
    assert_eq!(*cell_derived.get(|| cell.load(Ordering::Acquire)), 1);
    assert_eq!(*cell_selector.read(), 1);
    assert!(!touch_reads.changed());

    const THREADS: u64 = 4;
    const TOUCHES_PER_THREAD: u64 = 64;
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let c = Arc::clone(&cell);
            std::thread::spawn(move || {
                for _ in 0..TOUCHES_PER_THREAD {
                    c.fetch_add(1, Ordering::Release);
                    Tracked::touch(&c);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("touch worker panicked");
    }

    let expected_bumps = THREADS * TOUCHES_PER_THREAD;
    let expected_val = 1 + expected_bumps as u32;
    assert_eq!(Tracked::version(&cell), expected_bumps);
    assert_eq!(cell_tok.version(), expected_bumps);
    assert!(touch_reads.changed(), "cross-thread Tracked::touch must invalidate Reads");
    assert!(cell_selector.is_dirty(), "cross-thread Tracked::touch must dirty Selector");
    assert_eq!(*cell_derived.get(|| cell.load(Ordering::Acquire)), expected_val);
    assert_eq!(*cell_selector.read(), expected_val);

    // 3. Cell created on a worker thread, read by a Selector on this thread (promoting owner_tag
    //    to shared), then mutated back on its creator worker thread still invalidates the Selector.
    let (created_tx, created_rx) = std::sync::mpsc::sync_channel::<Arc<Mutex<Tracked<u32>>>>(1);
    let (mutate_tx, mutate_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let creator = std::thread::spawn(move || {
        let remote = Arc::new(Mutex::new(Tracked::new(100u32)));
        created_tx.send(Arc::clone(&remote)).expect("send remote cell");
        mutate_rx.recv().expect("wait for mutate signal");
        **remote.lock().expect("lock remote") = 200;
        done_tx.send(()).expect("signal remote write");
    });
    let remote = created_rx.recv().expect("recv remote cell");
    let remote_sel_src = Arc::clone(&remote);
    let remote_selector = crate::Selector::computed(move || **remote_sel_src.lock().expect("lock"));
    assert_eq!(*remote_selector.read(), 100);
    assert!(!remote_selector.is_dirty());
    mutate_tx.send(()).expect("request creator write");
    done_rx.recv().expect("await creator write");
    assert!(
        remote_selector.is_dirty(),
        "write on creator worker thread after cross-thread read must invalidate Selector"
    );
    assert_eq!(*remote_selector.read(), 200);
    creator.join().expect("creator worker panicked");
}
