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
