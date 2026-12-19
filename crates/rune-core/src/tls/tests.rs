use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use super::bank::{AccessError, LocalKey};

macro_rules! key_group {
    ($name:ident, $base:expr) => {
        mod $name {
            use std::cell::Cell;

            use crate::tls::bank::LocalKey;

            const B: usize = $base;
            static K00: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B));
            static K01: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 1));
            static K02: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 2));
            static K03: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 3));
            static K04: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 4));
            static K05: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 5));
            static K06: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 6));
            static K07: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 7));
            static K08: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 8));
            static K09: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 9));
            static K10: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 10));
            static K11: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 11));
            static K12: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 12));
            static K13: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 13));
            static K14: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 14));
            static K15: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 15));
            static K16: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 16));
            static K17: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 17));
            static K18: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 18));
            static K19: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 19));
            static K20: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 20));
            static K21: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 21));
            static K22: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 22));
            static K23: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 23));
            static K24: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 24));
            static K25: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 25));
            static K26: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 26));
            static K27: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 27));
            static K28: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 28));
            static K29: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 29));
            static K30: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 30));
            static K31: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(B + 31));

            pub fn all() -> [&'static LocalKey<Cell<usize>>; 32] {
                [
                    &K00, &K01, &K02, &K03, &K04, &K05, &K06, &K07, &K08, &K09, &K10, &K11, &K12,
                    &K13, &K14, &K15, &K16, &K17, &K18, &K19, &K20, &K21, &K22, &K23, &K24, &K25,
                    &K26, &K27, &K28, &K29, &K30, &K31,
                ]
            }
        }
    };
}

key_group!(g0, 0);
key_group!(g1, 32);
key_group!(g2, 64);
key_group!(g3, 96);
key_group!(g4, 128);
key_group!(g5, 160);
key_group!(g6, 192);
key_group!(g7, 224);
key_group!(g8, 256);
key_group!(g9, 288);

fn all_320_keys() -> Vec<&'static LocalKey<Cell<usize>>> {
    let mut keys = Vec::with_capacity(320);
    for group in [
        g0::all(),
        g1::all(),
        g2::all(),
        g3::all(),
        g4::all(),
        g5::all(),
        g6::all(),
        g7::all(),
        g8::all(),
        g9::all(),
    ] {
        keys.extend_from_slice(&group);
    }
    keys
}

#[test]
fn supports_over_300_distinct_slots_and_nested_reallocation() {
    static OUTER: LocalKey<String> = LocalKey::__new(|| String::from("stable-outer-value"));

    thread::spawn(|| {
        let keys = all_320_keys();
        assert_eq!(keys.len(), 320);
        OUTER.with(|outer| {
            let addr = std::ptr::from_ref(outer).addr();
            for (i, key) in keys.iter().enumerate() {
                assert_eq!(key.get(), i);
                key.set(i * 10 + 1);
            }
            for (i, key) in keys.iter().enumerate() {
                assert_eq!(key.get(), i * 10 + 1);
            }
            assert_eq!(std::ptr::from_ref(outer).addr(), addr);
            assert_eq!(outer, "stable-outer-value");
        });
    })
    .join()
    .expect("worker thread exited cleanly");

    // A second thread starts with fresh defaults for every slot.
    thread::spawn(|| {
        for (i, key) in all_320_keys().iter().enumerate() {
            assert_eq!(key.get(), i);
        }
    })
    .join()
    .expect("second worker thread exited cleanly");
}

#[test]
fn multi_thread_slot_assignment_and_isolation() {
    static SHARED_A: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(0));
    static SHARED_B: LocalKey<Cell<usize>> = LocalKey::__new(|| Cell::new(0));

    let threads = 16;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (1..=threads)
        .map(|tid| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                assert_eq!(SHARED_A.replace(tid * 100), 0);
                assert_eq!(SHARED_B.replace(tid * 1000), 0);
                barrier.wait();
                assert_eq!(SHARED_A.get(), tid * 100);
                assert_eq!(SHARED_B.get(), tid * 1000);
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("contending thread exited cleanly");
    }
}

#[cfg(not(panic = "abort"))]
#[test]
fn panicking_initializer_recovers_to_uninit() {
    use std::sync::atomic::AtomicBool;

    static SHOULD_PANIC: AtomicBool = AtomicBool::new(true);
    static FLAKY: LocalKey<u32> = LocalKey::__new(|| {
        if SHOULD_PANIC.swap(false, Ordering::SeqCst) {
            panic!("intentional init failure");
        }
        99
    });

    thread::spawn(|| {
        let first = std::panic::catch_unwind(|| FLAKY.with(|v| *v));
        assert!(first.is_err());
        assert_eq!(FLAKY.with(|v| *v), 99);
    })
    .join()
    .expect("panic recovery thread exited cleanly");
}

#[test]
fn recursive_init_returns_access_error() {
    fn assert_clone_copy<T: Clone + Copy>(_: T) {}

    static RECURSIVE: LocalKey<Result<(), AccessError>> =
        LocalKey::__new(|| RECURSIVE.try_with(|_| ()));

    let err = thread::spawn(|| RECURSIVE.with(|res| *res))
        .join()
        .expect("recursive init thread exited cleanly")
        .expect_err("recursive self-init must return AccessError");
    assert_clone_copy(err);
    let copied = err;
    assert_eq!(err, copied);
    assert!(!format!("{err:?}").is_empty());
    assert!(!format!("{err}").is_empty());
    let dyn_err: &dyn std::error::Error = &err;
    assert!(!dyn_err.to_string().is_empty());
}

#[test]
fn zst_drop_runs_once_for_unit_and_aligned_types() {
    static UNIT_DROPS: AtomicUsize = AtomicUsize::new(0);
    static ALIGNED_DROPS: AtomicUsize = AtomicUsize::new(0);

    struct UnitZst;
    impl Drop for UnitZst {
        fn drop(&mut self) {
            UNIT_DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[repr(align(16))]
    struct AlignedZst;
    impl Drop for AlignedZst {
        fn drop(&mut self) {
            ALIGNED_DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    assert_eq!(std::mem::size_of::<UnitZst>(), 0);
    assert_eq!(std::mem::size_of::<AlignedZst>(), 0);
    assert_eq!(std::mem::align_of::<AlignedZst>(), 16);

    static UNIT_KEY: LocalKey<UnitZst> = LocalKey::__new(|| UnitZst);
    static ALIGNED_KEY: LocalKey<AlignedZst> = LocalKey::__new(|| AlignedZst);

    thread::spawn(|| {
        UNIT_KEY.with(|_| {});
        ALIGNED_KEY.with(|aligned| assert!(std::ptr::from_ref(aligned).is_aligned()));
    })
    .join()
    .expect("zst thread exited cleanly");

    assert_eq!(UNIT_DROPS.load(Ordering::Relaxed), 1);
    assert_eq!(ALIGNED_DROPS.load(Ordering::Relaxed), 1);
}

#[test]
fn lifo_teardown_allows_older_slot_access_and_runs_pass_two() {
    struct First {
        value: Cell<u32>,
        log: Arc<Mutex<Vec<String>>>,
    }
    impl Drop for First {
        fn drop(&mut self) {
            assert!(SECOND.try_with(|_| ()).is_err());
            assert!(FIRST.try_with(|_| ()).is_err());
            self.log
                .lock()
                .unwrap()
                .push(format!("first:{}", self.value.get()));
        }
    }

    struct Second {
        log: Arc<Mutex<Vec<String>>>,
    }
    impl Drop for Second {
        fn drop(&mut self) {
            self.log.lock().unwrap().push(String::from("second"));
            assert!(SECOND.try_with(|_| ()).is_err());
            let seen = FIRST.try_with(|cell| {
                let borrow = cell.borrow();
                let first = borrow.as_ref().expect("first initialized");
                let prev = first.value.get();
                first.value.set(42);
                prev
            });
            assert_eq!(seen, Ok(10));
            THIRD.set(Some(Third {
                log: Arc::clone(&self.log),
            }));
        }
    }

    struct Third {
        log: Arc<Mutex<Vec<String>>>,
    }
    impl Drop for Third {
        fn drop(&mut self) {
            self.log.lock().unwrap().push(String::from("third"));
        }
    }

    static FIRST: LocalKey<RefCell<Option<First>>> = LocalKey::__new(|| RefCell::new(None));
    static SECOND: LocalKey<RefCell<Option<Second>>> = LocalKey::__new(|| RefCell::new(None));
    static THIRD: LocalKey<RefCell<Option<Third>>> = LocalKey::__new(|| RefCell::new(None));

    let log = Arc::new(Mutex::new(Vec::new()));
    let worker_log = Arc::clone(&log);
    thread::spawn(move || {
        FIRST.set(Some(First {
            value: Cell::new(10),
            log: Arc::clone(&worker_log),
        }));
        SECOND.set(Some(Second { log: worker_log }));
    })
    .join()
    .expect("teardown thread exited cleanly");

    assert_eq!(*log.lock().unwrap(), vec!["second", "first:42", "third"]);
}

#[test]
fn cell_refcell_and_debug_helpers_match_std() {
    static CELL_KEY: LocalKey<Cell<i32>> = LocalKey::__new(|| Cell::new(5));
    static REF_KEY: LocalKey<RefCell<Vec<i32>>> = LocalKey::__new(|| RefCell::new(vec![1]));

    assert!(format!("{CELL_KEY:?}").contains("LocalKey"));
    assert_eq!(CELL_KEY.get(), 5);
    CELL_KEY.set(12);
    assert_eq!(CELL_KEY.replace(20), 12);
    assert_eq!(CELL_KEY.take(), 20);
    assert_eq!(CELL_KEY.get(), 0);

    assert_eq!(REF_KEY.with_borrow(Vec::len), 1);
    REF_KEY.with_borrow_mut(|items| items.push(2));
    assert_eq!(REF_KEY.replace(vec![9, 8, 7]), vec![1, 2]);
    assert_eq!(REF_KEY.take(), vec![9, 8, 7]);
    assert!(REF_KEY.with_borrow(Vec::is_empty));
    REF_KEY.set(vec![42]);
    assert_eq!(REF_KEY.with_borrow(Clone::clone), vec![42]);
}

#[test]
fn macro_supports_empty_mixed_attrs_visibility_and_parens() {
    static GAUGE_LIKE: AtomicUsize = AtomicUsize::new(7);

    mod vis_check {
        use std::cell::Cell;

        crate::tls::thread_local! {
            pub static PUB_KEY: Cell<u8> = const { Cell::new(3) };
            pub(super) static SUPER_KEY: Cell<u8> = const { Cell::new(4) };
        }
    }

    crate::tls::thread_local! {}
    crate::tls::thread_local!(static PAREN: Cell<u32> = const { Cell::new(1) });
    crate::tls::thread_local! {
        /// Documented const-initialized static borrowing a `static` atomic.
        static BORROWS_STATIC: &'static AtomicUsize = const { &GAUGE_LIKE };
        #[cfg(unix)]
        static LAZY: RefCell<String> = {
            let mut s = String::from("hi");
            s.push('!');
            RefCell::new(s)
        };
        #[allow(clippy::redundant_closure)]
        static NO_SEMI: Cell<u32> = const { Cell::new(9) }
    }

    assert_eq!(vis_check::PUB_KEY.get(), 3);
    assert_eq!(vis_check::SUPER_KEY.get(), 4);
    assert_eq!(PAREN.get(), 1);
    BORROWS_STATIC.with(|gauge| assert_eq!(gauge.load(Ordering::Relaxed), 7));
    assert_eq!(LAZY.with_borrow(Clone::clone), "hi!");
    assert_eq!(NO_SEMI.get(), 9);
}

#[test]
fn older_slot_destructor_handles_destroyed_newer_recording_and_scoped_slots() {
    static RECORDING: LocalKey<Cell<u32>> = LocalKey::__new(|| Cell::new(0));
    static SCOPED: LocalKey<Cell<u8>> = LocalKey::__new(|| Cell::new(0));

    fn is_recording() -> bool {
        RECORDING.try_with(Cell::get).unwrap_or(0) > 0
    }

    fn with_scoped<R>(value: u8, f: impl FnOnce() -> R) -> R {
        struct Restore(u8);
        impl Drop for Restore {
            fn drop(&mut self) {
                SCOPED.try_with(|c| c.set(self.0)).ok();
            }
        }
        let _restore = SCOPED.try_with(|c| c.replace(value)).ok().map(Restore);
        f()
    }

    struct Older {
        done: Arc<AtomicUsize>,
    }
    impl Drop for Older {
        fn drop(&mut self) {
            assert!(RECORDING.try_with(Cell::get).is_err());
            assert!(SCOPED.try_with(Cell::get).is_err());
            assert!(!is_recording());
            assert_eq!(with_scoped(9, || 123), 123);
            assert_eq!(SCOPED.try_with(Cell::get).unwrap_or(0), 0);
            self.done.store(1, Ordering::SeqCst);
        }
    }

    static OLDER: LocalKey<RefCell<Option<Older>>> = LocalKey::__new(|| RefCell::new(None));

    let done = Arc::new(AtomicUsize::new(0));
    let worker_done = Arc::clone(&done);
    thread::spawn(move || {
        // Initialize `OLDER` first so LIFO teardown destroys `RECORDING` and `SCOPED` before it.
        OLDER.set(Some(Older { done: worker_done }));
        RECORDING.set(2);
        assert!(is_recording());
        assert_eq!(
            with_scoped(7, || SCOPED.try_with(Cell::get).unwrap_or(0)),
            7
        );
        assert_eq!(SCOPED.try_with(Cell::get).unwrap_or(0), 0);
        RECORDING.set(0);
    })
    .join()
    .expect("teardown thread exited cleanly");

    assert_eq!(done.load(Ordering::SeqCst), 1);
}

#[test]
fn cell_and_refcell_set_skip_initializer_on_first_use() {
    static DROPS: AtomicUsize = AtomicUsize::new(0);

    struct TrackedVal(u32);
    impl Drop for TrackedVal {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    static CELL_NO_INIT: LocalKey<Cell<u32>> =
        LocalKey::__new(|| panic!("cell initializer must not run"));
    static REF_NO_INIT: LocalKey<RefCell<TrackedVal>> =
        LocalKey::__new(|| panic!("refcell initializer must not run"));

    thread::spawn(|| {
        CELL_NO_INIT.set(77);
        assert_eq!(CELL_NO_INIT.get(), 77);
        CELL_NO_INIT.set(88);
        assert_eq!(CELL_NO_INIT.get(), 88);

        REF_NO_INIT.set(TrackedVal(10));
        assert_eq!(REF_NO_INIT.with_borrow(|v| v.0), 10);
        assert_eq!(DROPS.load(Ordering::Relaxed), 0);

        REF_NO_INIT.set(TrackedVal(20));
        assert_eq!(REF_NO_INIT.with_borrow(|v| v.0), 20);
        assert_eq!(DROPS.load(Ordering::Relaxed), 1);
    })
    .join()
    .expect("set-without-init thread exited cleanly");

    assert_eq!(DROPS.load(Ordering::Relaxed), 2);
}

#[cfg(not(panic = "abort"))]
#[test]
fn set_during_initializing_panics_and_busy_sentinel_rejects_reentrancy() {
    static IN_INIT: LocalKey<Cell<u32>> = LocalKey::__new(|| {
        let nested = std::panic::catch_unwind(|| IN_INIT.set(99));
        assert!(nested.is_err());
        Cell::new(5)
    });
    static READY: LocalKey<Cell<u32>> = LocalKey::__new(|| Cell::new(11));
    static FRESH: LocalKey<Cell<u32>> = LocalKey::__new(|| Cell::new(22));

    // Before the thread allocates its bank, `busy_ptr()` rejects `try_with` and recovers on unwind.
    thread::spawn(|| {
        let unwound = std::panic::catch_unwind(|| {
            super::bank::run_while_busy(|| {
                assert!(FRESH.try_with(Cell::get).is_err());
                panic!("unwind while busy");
            });
        });
        assert!(unwound.is_err());
        assert_eq!(READY.get(), 11);

        // Once the bank exists, `busy_ptr()` rejects both ready and uninitialized slots.
        super::bank::run_while_busy(|| {
            assert!(READY.try_with(Cell::get).is_err());
            assert!(FRESH.try_with(Cell::get).is_err());
            let set_res = std::panic::catch_unwind(|| FRESH.set(33));
            assert!(set_res.is_err());
        });
        assert_eq!(READY.get(), 11);
        assert_eq!(FRESH.get(), 22);
        assert_eq!(IN_INIT.get(), 5);
    })
    .join()
    .expect("busy/reentrancy thread exited cleanly");
}
