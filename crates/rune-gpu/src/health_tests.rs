use super::{
    ErrorLog, Note, PollFailed, cached_instance, cached_instance_unlocked, poll_using,
    with_error_scopes_using,
};
#[cfg(any(
    target_os = "windows",
    all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")),
))]
use super::instance_is_current;

/// An invalid pipeline set every frame logs once, not once a frame.
#[test]
fn a_repeated_error_is_logged_once() {
    let mut log = ErrorLog::default();
    let error = "[Invalid RenderPipeline \"uber\"] is invalid due to a previous error.";
    assert_eq!(log.note(error), Note::First);
    for _ in 0..300 { assert_eq!(log.note(error), Note::Quiet); }
}

/// Different errors are each logged, up to a limit, then one line says the rest are muted.
#[test]
fn different_errors_are_logged_until_the_limit() {
    let mut log = ErrorLog::default();
    let notes: Vec<Note> = (0..8).map(|n| log.note(&format!("error {n}"))).collect();
    assert_eq!(notes, [Note::First, Note::New, Note::New, Note::New, Note::Mute, Note::Quiet, Note::Quiet, Note::Quiet]);
    assert_eq!(log.note("error 0"), Note::Quiet);
}

/// wgpu-core panics with "Mismatched pop_error_scope call: error scopes must be popped in reverse
/// order" if scopes are popped out of LIFO order, and leaks open scopes if popping short-circuits.
/// Both native and wasm32 WebGL2 share `with_error_scopes_using`, so this test guards both.
#[test]
fn error_scopes_are_pushed_and_popped_in_strict_reverse_order_without_short_circuit() {
    use std::cell::RefCell;

    let stack = RefCell::new(Vec::<(u32, crate::ErrorFilter)>::new());
    let pushed = RefCell::new(Vec::<crate::ErrorFilter>::new());
    let popped = RefCell::new(Vec::<crate::ErrorFilter>::new());
    let next_id = RefCell::new(0u32);

    let (value, errors) = with_error_scopes_using(
        |filter| {
            let mut id = next_id.borrow_mut();
            *id += 1;
            let guard = *id;
            stack.borrow_mut().push((guard, filter));
            pushed.borrow_mut().push(filter);
            guard
        },
        || {
            assert_eq!(stack.borrow().len(), 3, "all three scopes must be active during op");
            "ran"
        },
        |guard| {
            let (top_id, filter) = stack
                .borrow_mut()
                .pop()
                .expect("pop_error_scope called on empty stack");
            assert_eq!(
                top_id, guard,
                "Mismatched pop_error_scope call: error scopes must be popped in reverse order"
            );
            popped.borrow_mut().push(filter);
            // Return Some for every scope to prove popping never short-circuits.
            Some(filter)
        },
    );

    assert_eq!(value, "ran");
    assert!(stack.borrow().is_empty(), "every pushed scope must be popped");
    assert_eq!(
        *pushed.borrow(),
        [
            crate::ErrorFilter::Validation,
            crate::ErrorFilter::OutOfMemory,
            crate::ErrorFilter::Internal,
        ]
    );
    assert_eq!(
        *popped.borrow(),
        [
            crate::ErrorFilter::Internal,
            crate::ErrorFilter::OutOfMemory,
            crate::ErrorFilter::Validation,
        ]
    );
    assert_eq!(errors.internal, Some(crate::ErrorFilter::Internal));
    assert_eq!(errors.memory, Some(crate::ErrorFilter::OutOfMemory));
    assert_eq!(errors.validation, Some(crate::ErrorFilter::Validation));
}

#[test]
fn cached_instance_reuses_current_and_replaces_stale_in_place() {
    use std::cell::Cell;

    let mut cache: Vec<(u8, bool, u32)> = Vec::new();
    let next_id = Cell::new(0u32);
    let make = |is_direct: bool| {
        let id = next_id.get() + 1;
        next_id.set(id);
        (id, is_direct)
    };

    // Initial miss creates entry 1.
    let first = cached_instance(&mut cache, 1, false, |_| true, || make(true));
    assert_eq!(first, 1);
    assert_eq!(cache.len(), 1);

    // Current entry is reused without rebuilding.
    let reused = cached_instance(&mut cache, 1, false, |_| true, || make(true));
    assert_eq!(reused, 1);
    assert_eq!(next_id.get(), 1);

    // Requiring a non-direct entry misses the direct entry and appends entry 2.
    let non_direct = cached_instance(&mut cache, 1, true, |_| true, || make(false));
    assert_eq!(non_direct, 2);
    assert_eq!(cache.len(), 2);

    // When the matching entry's DXGI factory goes stale, it is replaced in place rather than
    // reused or leaked.
    let refreshed = cached_instance(&mut cache, 1, false, |&id| id != 1, || make(true));
    assert_eq!(refreshed, 3);
    assert_eq!(cache.len(), 2, "stale entry must be replaced in place");
    assert_eq!(cache[0], (1, true, 3));

    // Subsequent lookups reuse the refreshed entry.
    let after = cached_instance(&mut cache, 1, false, |&id| id == 3, || make(true));
    assert_eq!(after, 3);
    assert_eq!(next_id.get(), 3);
}

#[test]
fn cached_instance_unlocked_releases_lock_across_create_reentry_and_drop() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    type Cache = Mutex<Vec<(u8, bool, Tracked)>>;

    struct TrackedInner {
        id: u32,
        cache: Arc<Cache>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for TrackedInner {
        fn drop(&mut self) {
            assert!(
                self.cache.try_lock().is_ok(),
                "instance {} must not be dropped while the cache mutex is held",
                self.id,
            );
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[derive(Clone)]
    struct Tracked(Arc<TrackedInner>);

    impl Tracked {
        fn id(&self) -> u32 {
            self.0.id
        }
    }

    let cache: Arc<Cache> = Arc::new(Mutex::new(Vec::new()));
    let drops = Arc::new(AtomicUsize::new(0));
    let make = |id: u32| {
        Tracked(Arc::new(TrackedInner {
            id,
            cache: Arc::clone(&cache),
            drops: Arc::clone(&drops),
        }))
    };

    // 1. Cold miss: cache mutex must be unlocked during `create`.
    let first = cached_instance_unlocked(
        &cache,
        1,
        false,
        |_| true,
        0,
        || 0,
        || {
            assert!(
                cache.try_lock().is_ok(),
                "cache mutex must be released before calling create",
            );
            (make(1), false)
        },
    );
    assert_eq!(first.id(), 1);
    assert_eq!(cache.lock().unwrap().len(), 1);

    // 2. Cache hit reuses the existing entry without invoking create or current_gen.
    let reused = cached_instance_unlocked(
        &cache,
        1,
        false,
        |_| true,
        0,
        || panic!("current_gen must not run on a cache hit"),
        || panic!("create must not run on a cache hit"),
    );
    assert_eq!(reused.id(), 1);
    drop(reused);

    // 3. Re-entrant lookup/insert during `create` (e.g. from a `log` subscriber) must not
    //    deadlock; the outer call reuses the winner and drops its redundant instance unlocked.
    let raced = cached_instance_unlocked(
        &cache,
        2,
        false,
        |_| true,
        0,
        || 0,
        || {
            let inner = cached_instance_unlocked(
                &cache,
                2,
                false,
                |_| true,
                0,
                || 0,
                || (make(2), false),
            );
            assert_eq!(inner.id(), 2);
            (make(3), false)
        },
    );
    assert_eq!(raced.id(), 2, "outer caller must share the already-cached current instance");
    assert_eq!(
        drops.load(Ordering::Relaxed),
        1,
        "redundant fresh instance 3 must be dropped outside the cache lock",
    );
    assert_eq!(cache.lock().unwrap().len(), 2);
    drop(raced);

    // 4. Stale replacement updates in place and drops the retired stale entry outside the lock.
    drop(first);
    let refreshed = cached_instance_unlocked(
        &cache,
        1,
        false,
        |entry| entry.id() != 1,
        0,
        || 0,
        || {
            assert!(cache.try_lock().is_ok(), "cache mutex must stay unlocked on stale refresh");
            (make(4), false)
        },
    );
    assert_eq!(refreshed.id(), 4);
    assert_eq!(cache.lock().unwrap().len(), 2, "stale entry must be replaced in place");
    assert_eq!(
        drops.load(Ordering::Relaxed),
        2,
        "retired stale instance 1 must be dropped outside the cache lock",
    );
    drop(refreshed);

    // 5. Generation mismatch checked inside the insertion lock skips caching.
    let uncached = cached_instance_unlocked(
        &cache,
        3,
        false,
        |_| true,
        1,
        || {
            assert!(
                cache.try_lock().is_err(),
                "current_gen must be evaluated while the insertion mutex is held",
            );
            2
        },
        || (make(5), false),
    );
    assert_eq!(uncached.id(), 5);
    assert_eq!(cache.lock().unwrap().len(), 2);
    drop(uncached);
    assert_eq!(drops.load(Ordering::Relaxed), 3);

    // Drain outside Drop so `cache` is unlocked when the last cached instances drop.
    let drained: Vec<_> = cache.lock().unwrap().drain(..).collect();
    drop(drained);
    assert_eq!(drops.load(Ordering::Relaxed), 5);
}

#[test]
fn cached_instance_unlocked_skips_insert_when_generation_advances_during_create() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };

    type Cache = Mutex<Vec<((u8, u64), bool, Tracked)>>;

    struct TrackedInner {
        id: u32,
        cache: Arc<Cache>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for TrackedInner {
        fn drop(&mut self) {
            assert!(
                self.cache.try_lock().is_ok(),
                "instance {} must not be dropped while the cache mutex is held",
                self.id,
            );
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[derive(Clone)]
    struct Tracked(Arc<TrackedInner>);

    let cache: Arc<Cache> = Arc::new(Mutex::new(Vec::new()));
    let drops = Arc::new(AtomicUsize::new(0));
    let generation = Arc::new(AtomicU64::new(1));
    let checked_under_lock = Arc::new(AtomicBool::new(false));
    let make = |id: u32| {
        Tracked(Arc::new(TrackedInner {
            id,
            cache: Arc::clone(&cache),
            drops: Arc::clone(&drops),
        }))
    };

    // Pre-populate an unrelated display-bound entry from generation 1 so the teardown path
    // inside `create` also exercises evicting and dropping instances strictly unlocked.
    cache.lock().unwrap().push(((2, 1), false, make(9)));

    let expected_gen = generation.load(Ordering::Acquire);
    let stale = cached_instance_unlocked(
        &cache,
        (1, expected_gen),
        false,
        |_| true,
        expected_gen,
        || {
            assert!(
                cache.try_lock().is_err(),
                "current_gen must be evaluated strictly inside the insertion mutex",
            );
            checked_under_lock.store(true, Ordering::Release);
            generation.load(Ordering::Acquire)
        },
        || {
            // Simulate Linux display-handle teardown advancing the generation and draining
            // display-bound entries while `wgpu::Instance::new` runs unlocked.
            generation.fetch_add(1, Ordering::AcqRel);
            let evicted = {
                let mut guard = cache.lock().unwrap();
                let mut evicted = Vec::new();
                let mut i = 0;
                while i < guard.len() {
                    if guard[i].0.1 != 0 {
                        evicted.push(guard.remove(i));
                    } else {
                        i += 1;
                    }
                }
                evicted
            };
            drop(evicted);
            (make(10), false)
        },
    );

    assert!(
        checked_under_lock.load(Ordering::Acquire),
        "current_gen must run under the insertion lock before caching",
    );
    assert_eq!(stale.0.id, 10);
    assert_eq!(
        drops.load(Ordering::Relaxed),
        1,
        "evicted entry 9 must have been dropped strictly outside the cache mutex",
    );
    assert!(
        cache.lock().unwrap().is_empty(),
        "stale instance created before generation advanced must not be inserted into the cache",
    );
    drop(stale);
    assert_eq!(drops.load(Ordering::Relaxed), 2);
}

#[test]
fn poll_reports_loss_observed_before_or_during_poll() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // Already lost before polling: return `Lost` without invoking `device.poll`.
    let calls = AtomicUsize::new(0);
    let pre_lost = poll_using(
        || true,
        || {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(crate::PollStatus::QueueEmpty)
        },
    );
    assert!(matches!(pre_lost, Err(PollFailed::Lost)));
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // Loss recorded during `device.poll` (for example a Metal command-buffer hang or deferred
    // `destroy()`): backend returns `Ok(_)`, yet `health::poll` must return `Lost`.
    let lost = AtomicBool::new(false);
    let mid_lost_ok = poll_using(
        || lost.load(Ordering::Relaxed),
        || {
            lost.store(true, Ordering::Relaxed);
            Ok(crate::PollStatus::WaitSucceeded)
        },
    );
    assert!(matches!(mid_lost_ok, Err(PollFailed::Lost)));

    // Loss recorded alongside a backend `PollError` (such as `Timeout`) also maps to `Lost`.
    let lost = AtomicBool::new(false);
    let mid_lost_err = poll_using(
        || lost.load(Ordering::Relaxed),
        || {
            lost.store(true, Ordering::Relaxed);
            Err(crate::PollError::Timeout)
        },
    );
    assert!(matches!(mid_lost_err, Err(PollFailed::Lost)));

    // Healthy device preserves both `Ok(status)` and `Err(PollError)`.
    assert!(matches!(
        poll_using(|| false, || Ok(crate::PollStatus::QueueEmpty)),
        Ok(crate::PollStatus::QueueEmpty),
    ));
    assert!(matches!(
        poll_using(|| false, || Err(crate::PollError::Timeout)),
        Err(PollFailed::Wait(crate::PollError::Timeout)),
    ));
}

#[cfg(all(feature = "test-gpu-noop", not(target_arch = "wasm32")))]
#[test]
fn removed_and_poll_report_loss_after_destroy_on_noop_device() {
    use super::{poll, removed};

    let mut desc = crate::InstanceDescriptor::new_without_display_handle();
    desc.backends = crate::Backends::NOOP;
    desc.backend_options.noop.enable = true;
    let instance = crate::Instance::new(desc);
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&crate::RequestAdapterOptions::default()),
    )
    .expect("noop adapter");
    let (device, _queue) =
        rune_core::task::block_on(adapter.request_device(&crate::DeviceDescriptor::default()))
            .expect("noop device");

    assert!(!removed(&device));
    assert!(matches!(
        poll(&device, crate::PollType::Poll),
        Ok(crate::PollStatus::QueueEmpty),
    ));

    // `destroy()` defers `is_lost()` until `poll()`; the first poll completes that transition and
    // returns `Ok(_)` from the noop backend, which `health::poll` must report as `Lost`.
    device.destroy();
    assert!(!removed(&device), "destroy defers is_lost() until poll");
    assert!(matches!(
        poll(&device, crate::PollType::wait_indefinitely()),
        Err(PollFailed::Lost),
    ));
    assert!(removed(&device));
    assert!(matches!(
        poll(&device, crate::PollType::Poll),
        Err(PollFailed::Lost)
    ));
}

#[cfg(target_os = "windows")]
#[test]
fn dxgi_instance_is_current_reports_true_for_fresh_dx12_instance() {
    let mut desc = crate::InstanceDescriptor::new_without_display_handle();
    desc.backends = crate::Backends::DX12;
    let instance = crate::Instance::new(desc);
    assert!(
        instance_is_current(&instance),
        "a freshly created DX12 instance must have a current DXGI factory"
    );
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
#[test]
fn vulkan_instance_with_transient_init_error_is_stale_and_replaced_on_retry() {
    use std::sync::Mutex;

    let failed = crate::Instance::with_init_error_for_test("Vulkan out of memory");
    let mut empty_desc = crate::InstanceDescriptor::new_without_display_handle();
    empty_desc.backends = crate::Backends::empty();
    let clean = crate::Instance::new(empty_desc);

    assert!(!instance_is_current(&failed), "transient Vulkan init error must be reported stale");
    assert!(instance_is_current(&clean), "permanent-absence/clean Vulkan instance stays current");

    let opts = crate::RequestAdapterOptions {
        power_preference: crate::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    };
    assert!(matches!(
        rune_core::task::block_on(failed.request_adapter(&opts)),
        Err(crate::RequestAdapterError::ProbeFailed { backend: crate::Backend::Vulkan, .. })
    ));
    assert!(matches!(
        rune_core::task::block_on(clean.request_adapter(&opts)),
        Err(crate::RequestAdapterError::NotFound { .. })
    ));

    let cache: Mutex<Vec<((crate::Backends, u64), bool, crate::Instance)>> = Mutex::new(Vec::new());
    let key = (crate::Backends::VULKAN, 0u64);
    let mut creates = 0usize;
    let first = cached_instance_unlocked(&cache, key, false, instance_is_current, 0, || 0, || {
        creates += 1;
        (failed.clone(), false)
    });
    assert_eq!(creates, 1);
    assert!(!instance_is_current(&first));

    // Retry replaces the stale transient-error entry in place.
    let second = cached_instance_unlocked(&cache, key, false, instance_is_current, 0, || 0, || {
        creates += 1;
        (clean.clone(), false)
    });
    assert_eq!(creates, 2);
    assert_eq!(second, clean);
    assert!(instance_is_current(&second));

    // Subsequent lookup reuses the current entry without recreating.
    let third = cached_instance_unlocked(&cache, key, false, instance_is_current, 0, || 0, || {
        creates += 1;
        (failed.clone(), false)
    });
    assert_eq!(creates, 2);
    assert_eq!(third, clean);
    assert_eq!(cache.lock().unwrap().len(), 1);
}
