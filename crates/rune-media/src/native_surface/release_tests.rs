use super::release::{ReleaseGuard, ReleaseProbe, replace};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct LockProbe(NativeSurface, Arc<Mutex<Vec<bool>>>);
impl Drop for LockProbe {
    fn drop(&mut self) {
        self.1.lock().unwrap().push(self.0.0.try_lock().is_ok());
    }
}

#[test]
fn release_guard_fires_once_when_last_clone_drops() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = hits.clone();
    let guard = Arc::new(ReleaseGuard::new(move || {
        hits_cb.fetch_add(1, Ordering::SeqCst);
    }));
    let probe = ReleaseProbe::new(&guard);
    assert!(probe.is_pending());

    let plane0 = guard.clone();
    let plane1 = guard.clone();
    let in_flight = guard.clone();

    drop(guard);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(probe.is_pending());

    drop(plane0);
    drop(plane1);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(probe.is_pending());

    drop(in_flight);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(!probe.is_pending());
}

#[test]
fn replace_disarms_unique_callback_and_preserves_shared_clone() {
    let first_ran = Arc::new(AtomicUsize::new(0));
    let first_dropped = Arc::new(AtomicBool::new(false));
    let second_ran = Arc::new(AtomicUsize::new(0));

    let mut slot = None;
    {
        let ran = first_ran.clone();
        let flag = DropFlag(first_dropped.clone());
        replace(&mut slot, move || {
            let _keep = &flag;
            ran.fetch_add(1, Ordering::SeqCst);
        });
    }
    let first_probe = ReleaseProbe::new(slot.as_ref().unwrap());
    assert!(first_probe.is_pending());

    // Chained replacement on a uniquely held guard drops the old callback without running it.
    {
        let ran = second_ran.clone();
        replace(&mut slot, move || {
            ran.fetch_add(1, Ordering::SeqCst);
        });
    }
    assert_eq!(first_ran.load(Ordering::SeqCst), 0, "replaced unique callback must not run");
    assert!(first_dropped.load(Ordering::SeqCst), "replaced unique callback captures must drop");
    assert!(!first_probe.is_pending());

    // Cloning after attachment keeps the previous callback armed on the shared clone.
    let shared = slot.clone();
    let third_ran = Arc::new(AtomicUsize::new(0));
    {
        let ran = third_ran.clone();
        replace(&mut slot, move || {
            ran.fetch_add(1, Ordering::SeqCst);
        });
    }
    assert_eq!(second_ran.load(Ordering::SeqCst), 0, "shared clone must keep prior callback armed");
    assert_eq!(third_ran.load(Ordering::SeqCst), 0);

    drop(slot);
    assert_eq!(third_ran.load(Ordering::SeqCst), 1);
    assert_eq!(second_ran.load(Ordering::SeqCst), 0);

    drop(shared);
    assert_eq!(second_ran.load(Ordering::SeqCst), 1);
}

#[test]
fn panicking_release_callback_is_caught_even_during_unwind() {
    let ran = Arc::new(AtomicUsize::new(0));

    // Direct drop must not unwind.
    let ran_direct = ran.clone();
    drop(Arc::new(ReleaseGuard::new(move || {
        ran_direct.fetch_add(1, Ordering::SeqCst);
        panic!("direct release boom");
    })));
    assert_eq!(ran.load(Ordering::SeqCst), 1);

    // Dropping while already unwinding must not double-panic / abort.
    let ran_unwind = ran.clone();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = Arc::new(ReleaseGuard::new(move || {
            ran_unwind.fetch_add(1, Ordering::SeqCst);
            panic!("nested release boom during unwind");
        }));
        panic!("outer unwind");
    }));
    assert!(outer.is_err());
    assert_eq!(ran.load(Ordering::SeqCst), 2);
}

#[test]
fn replaced_and_fired_callbacks_run_outside_native_surface_lock() {
    let surface = NativeSurface::new();
    let lock_free = Arc::new(Mutex::new(Vec::new()));

    let mut slot = None;
    let replaced_probe = LockProbe(surface.clone(), lock_free.clone());
    replace(&mut slot, move || {
        let _keep = &replaced_probe;
    });

    let surface_cb = surface.clone();
    let free_cb = lock_free.clone();
    replace(&mut slot, move || {
        free_cb.lock().unwrap().push(surface_cb.0.try_lock().is_ok());
        assert_eq!(surface_cb.counts(), (0, 0));
        surface_cb.clear();
        drop(surface_cb);
    });
    drop(slot);

    assert_eq!(*lock_free.lock().unwrap(), [true, true]);
}

#[test]
fn resource_field_drops_before_release_callback_runs() {
    let events = Arc::new(Mutex::new(Vec::new()));
    struct Resource(Arc<Mutex<Vec<&'static str>>>);
    impl Drop for Resource {
        fn drop(&mut self) {
            self.0.lock().unwrap().push("resource");
        }
    }
    struct Holder {
        _resource: Resource,
        _release: Option<Arc<ReleaseGuard>>,
    }

    let events_cb = events.clone();
    let holder = Holder {
        _resource: Resource(events.clone()),
        _release: Some(Arc::new(ReleaseGuard::new(move || {
            events_cb.lock().unwrap().push("release");
        }))),
    };
    drop(holder);

    assert_eq!(*events.lock().unwrap(), ["resource", "release"]);
}
