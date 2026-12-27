use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_objc::foundation::NSArray;

use crate::platform::{
    drain_async, make_completion, test_is_in_flight, test_next_request_id, test_reset_async_state,
    test_seed_in_flight,
};
use crate::{CheckedCache, GLOBAL_TEST_LOCK};

#[test]
fn completion_clears_in_flight_without_caching_or_waking_on_null_results() {
    let _guard = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    test_reset_async_state();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    test_seed_in_flight(7, 42);
    test_seed_in_flight(7, 43);
    assert!(test_is_in_flight(42));
    assert!(test_is_in_flight(43));

    let req_id = test_next_request_id();
    let completion = make_completion(42, 7, req_id, true, "teh", &wake);
    completion.call((0, ptr::null_mut(), ptr::null_mut(), 0));

    assert_eq!(wakes.load(Ordering::Relaxed), 0, "null results must not trigger wake");

    let mut checked = CheckedCache::default();
    drain_async(7, &mut checked);

    assert!(
        !test_is_in_flight(42),
        "null results must clear key from in_flight on drain_async so retries are not stuck"
    );
    assert!(
        test_is_in_flight(43),
        "unrelated in_flight key must remain untouched"
    );
    assert!(
        checked.get(&42).is_none(),
        "null results must not cache a false clean CheckedCache entry"
    );
    test_reset_async_state();
}

#[test]
fn drain_async_ignores_stale_generation_null_reply_for_current_in_flight_key() {
    let _guard = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    test_reset_async_state();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    test_seed_in_flight(7, 42);

    let req_id = test_next_request_id();
    let stale_completion = make_completion(42, 6, req_id, true, "teh", &wake);
    stale_completion.call((0, ptr::null_mut(), ptr::null_mut(), 0));

    let mut checked = CheckedCache::default();
    drain_async(7, &mut checked);

    assert!(
        test_is_in_flight(42),
        "late reply from prior generation must not clear current-generation in_flight key"
    );
    assert!(checked.get(&42).is_none());
    assert_eq!(wakes.load(Ordering::Relaxed), 0);
    test_reset_async_state();
}

#[test]
fn completion_catches_panic_with_null_orthography() {
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("nested drop panic from panic_any payload");
        }
    }

    let _guard = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    test_reset_async_state();

    let wake = rune_core::live::Wake::new(Arc::new(|| {
        std::panic::panic_any(PanicOnDrop);
    }));
    test_seed_in_flight(11, 99);
    let req_id = test_next_request_id();
    let completion = make_completion(99, 11, req_id, true, "hello", &wake);
    let empty = NSArray::new();

    // Must not unwind across the Objective-C block boundary even when `orthography` is null
    // and `wake.notify()` panics with a payload whose `Drop` also panics.
    completion.call((0, empty.as_ptr(), ptr::null_mut(), 0));

    let mut checked = CheckedCache::default();
    drain_async(11, &mut checked);

    assert!(!test_is_in_flight(99));
    assert_eq!(checked.get(&99).map(|r| r.as_ref()), Some(&[][..]));
    test_reset_async_state();
}
