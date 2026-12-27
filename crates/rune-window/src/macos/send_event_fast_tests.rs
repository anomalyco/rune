//! Unit tests for macOS `sendEvent:` device-event mode encoding and `pending_redraw` reuse.

use std::cell::RefCell;
#[cfg(panic = "unwind")]
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::AtomicU8;

use super::super::app::{drain_pending_redraw, restore_pending_redraw};
use super::{
    DEVICE_EVENTS_DEFAULT, decode_device_events, encode_device_events, enter_scroll_dispatch,
    is_dispatching_scroll_wheel, load_device_events_in, load_device_events_mode,
    store_device_events_in,
};
use crate::event::DeviceEvents;
use crate::window::WindowId;

#[test]
fn scroll_dispatch_scope_nests_and_clears_between_events() {
    assert!(!is_dispatching_scroll_wheel());
    {
        let _outer = enter_scroll_dispatch(true);
        assert!(is_dispatching_scroll_wheel());
        {
            let _inner = enter_scroll_dispatch(false);
            assert!(!is_dispatching_scroll_wheel());
        }
        assert!(is_dispatching_scroll_wheel());
    }
    assert!(!is_dispatching_scroll_wheel());
}

#[cfg(panic = "unwind")]
#[test]
fn scroll_dispatch_scope_restores_on_unwind() {
    assert!(!is_dispatching_scroll_wheel());
    let res = catch_unwind(AssertUnwindSafe(|| {
        let _guard = enter_scroll_dispatch(true);
        assert!(is_dispatching_scroll_wheel());
        panic!("boom");
    }));
    assert!(res.is_err());
    assert!(!is_dispatching_scroll_wheel());
}

#[test]
fn device_events_mode_encoding_and_atomic_round_trip() {
    let variants = [
        DeviceEvents::Never,
        DeviceEvents::WhenFocused,
        DeviceEvents::Always,
    ];
    for (i, &a) in variants.iter().enumerate() {
        let encoded = encode_device_events(a);
        assert_eq!(decode_device_events(encoded), a);
        for (j, &b) in variants.iter().enumerate() {
            if i != j {
                assert_ne!(encoded, encode_device_events(b));
            }
        }
    }
    assert_eq!(DeviceEvents::default(), DeviceEvents::WhenFocused);
    assert_eq!(
        decode_device_events(encode_device_events(DeviceEvents::default())),
        DeviceEvents::WhenFocused,
    );

    let never = encode_device_events(DeviceEvents::Never);
    let always = encode_device_events(DeviceEvents::Always);
    for raw in 0u8..=u8::MAX {
        let expected = if raw == never {
            DeviceEvents::Never
        } else if raw == always {
            DeviceEvents::Always
        } else {
            DeviceEvents::WhenFocused
        };
        assert_eq!(decode_device_events(raw), expected);
    }

    assert_eq!(decode_device_events(DEVICE_EVENTS_DEFAULT), DeviceEvents::default());
    assert_eq!(load_device_events_mode(), DeviceEvents::default());
    let slot = AtomicU8::new(DEVICE_EVENTS_DEFAULT);
    assert_eq!(load_device_events_in(&slot), DeviceEvents::default());
    for mode in [
        DeviceEvents::Never,
        DeviceEvents::Always,
        DeviceEvents::WhenFocused,
        DeviceEvents::Never,
    ] {
        store_device_events_in(&slot, mode);
        assert_eq!(load_device_events_in(&slot), mode);
    }
}

#[test]
fn drain_pending_redraw_reuses_buffer_and_keeps_capacity_when_idle() {
    let slot: RefCell<Vec<WindowId>> = RefCell::new(Vec::new());
    let mut called = 0usize;
    drain_pending_redraw(&slot, |_| called += 1);
    assert_eq!(called, 0);
    assert!(slot.borrow().is_empty());
    assert_eq!(slot.borrow().capacity(), 0);

    slot.borrow_mut().extend([WindowId(1), WindowId(2)]);
    let ptr_before = slot.borrow().as_ptr();
    let cap_before = slot.borrow().capacity();
    let mut seen = Vec::new();
    drain_pending_redraw(&slot, |id| seen.push(id));
    assert_eq!(seen, [WindowId(1), WindowId(2)]);
    assert!(slot.borrow().is_empty());
    assert_eq!(slot.borrow().as_ptr(), ptr_before);
    assert_eq!(slot.borrow().capacity(), cap_before);

    slot.borrow_mut().push(WindowId(3));
    assert_eq!(slot.borrow().as_ptr(), ptr_before);
    seen.clear();
    drain_pending_redraw(&slot, |id| seen.push(id));
    assert_eq!(seen, [WindowId(3)]);

    seen.clear();
    drain_pending_redraw(&slot, |id| seen.push(id));
    assert!(seen.is_empty());
    assert_eq!(slot.borrow().as_ptr(), ptr_before);
    assert_eq!(slot.borrow().capacity(), cap_before);
}

#[test]
fn drain_pending_redraw_preserves_reentrant_pushes_and_nested_drains() {
    let slot = RefCell::new(Vec::with_capacity(4));
    slot.borrow_mut().extend([WindowId(1), WindowId(2)]);
    let mut seen = Vec::new();
    drain_pending_redraw(&slot, |id| {
        seen.push(id);
        if id == WindowId(1) {
            slot.borrow_mut().push(WindowId(10));
        }
    });
    assert_eq!(seen, [WindowId(1), WindowId(2)]);
    assert_eq!(*slot.borrow(), [WindowId(10)]);

    seen.clear();
    drain_pending_redraw(&slot, |id| seen.push(id));
    assert_eq!(seen, [WindowId(10)]);
    assert!(slot.borrow().is_empty());

    let nested_slot = RefCell::new(Vec::with_capacity(4));
    nested_slot.borrow_mut().push(WindowId(1));
    let outer_cap = nested_slot.borrow().capacity();
    let mut inner_cap = 0usize;
    seen.clear();
    drain_pending_redraw(&nested_slot, |id| {
        seen.push(id);
        if id == WindowId(1) {
            let mut inner = Vec::with_capacity(12);
            inner.push(WindowId(2));
            inner_cap = inner.capacity();
            *nested_slot.borrow_mut() = inner;
            drain_pending_redraw(&nested_slot, |nested| seen.push(nested));
        }
    });
    assert_eq!(seen, [WindowId(1), WindowId(2)]);
    assert!(nested_slot.borrow().is_empty());
    assert!(inner_cap >= 12);
    assert_eq!(nested_slot.borrow().capacity(), outer_cap.max(inner_cap));

    let outer_larger = RefCell::new(Vec::with_capacity(12));
    outer_larger.borrow_mut().push(WindowId(3));
    let outer_large_cap = outer_larger.borrow().capacity();
    let mut inner_small_cap = 0usize;
    seen.clear();
    drain_pending_redraw(&outer_larger, |id| {
        seen.push(id);
        if id == WindowId(3) {
            let mut inner = Vec::with_capacity(4);
            inner.push(WindowId(4));
            inner_small_cap = inner.capacity();
            *outer_larger.borrow_mut() = inner;
            drain_pending_redraw(&outer_larger, |nested| seen.push(nested));
        }
    });
    assert_eq!(seen, [WindowId(3), WindowId(4)]);
    assert!(outer_larger.borrow().is_empty());
    assert!(outer_large_cap >= 12);
    assert_eq!(outer_larger.borrow().capacity(), outer_large_cap.max(inner_small_cap));
}

#[test]
fn drain_pending_redraw_shrinks_only_above_cap_limit() {
    let exact = RefCell::new(Vec::with_capacity(64));
    for i in 0u64..64 {
        exact.borrow_mut().push(WindowId(i));
    }
    let (exact_ptr, exact_cap) = (exact.borrow().as_ptr(), exact.borrow().capacity());
    let mut count = 0u64;
    drain_pending_redraw(&exact, |id| {
        assert_eq!(id, WindowId(count));
        count += 1;
    });
    assert_eq!(count, 64);
    assert!(exact.borrow().is_empty());
    assert!(exact_cap >= 64);
    if exact_cap <= 64 {
        assert_eq!(exact.borrow().as_ptr(), exact_ptr);
        assert_eq!(exact.borrow().capacity(), exact_cap);
    }

    let burst = RefCell::new(Vec::with_capacity(128));
    for i in 0u64..128 {
        burst.borrow_mut().push(WindowId(i));
    }
    let burst_cap = burst.borrow().capacity();
    count = 0;
    drain_pending_redraw(&burst, |id| {
        assert_eq!(id, WindowId(count));
        count += 1;
    });
    assert_eq!(count, 128);
    assert!(burst.borrow().is_empty());
    assert!(burst_cap >= 128);
    assert!((16..=burst_cap).contains(&burst.borrow().capacity()));
}

#[cfg(panic = "unwind")]
#[test]
fn drain_pending_redraw_unwind_clears_and_restores_or_preserves_reentrant() {
    let slot = RefCell::new(Vec::with_capacity(8));
    slot.borrow_mut().extend([WindowId(1), WindowId(2)]);
    let (ptr, cap) = (slot.borrow().as_ptr(), slot.borrow().capacity());
    let res = catch_unwind(AssertUnwindSafe(|| {
        drain_pending_redraw(&slot, |id| if id == WindowId(1) { panic!("boom"); });
    }));
    assert!(res.is_err());
    assert!(slot.borrow().is_empty());
    assert!(cap >= 8);
    assert_eq!(slot.borrow().as_ptr(), ptr);
    assert_eq!(slot.borrow().capacity(), cap);

    slot.borrow_mut().extend([WindowId(3), WindowId(4)]);
    let res2 = catch_unwind(AssertUnwindSafe(|| {
        drain_pending_redraw(&slot, |id| {
            if id == WindowId(3) {
                slot.borrow_mut().push(WindowId(99));
                panic!("boom-reentrant");
            }
        });
    }));
    assert!(res2.is_err());
    assert_eq!(*slot.borrow(), [WindowId(99)]);
}

#[test]
fn restore_pending_redraw_clears_and_skips_when_borrowed_or_smaller() {
    let slot = RefCell::new(Vec::new());
    let mut dirty = Vec::with_capacity(6);
    dirty.extend([WindowId(10), WindowId(20)]);
    let (dirty_ptr, dirty_cap) = (dirty.as_ptr(), dirty.capacity());
    assert!(dirty_cap >= 6);
    restore_pending_redraw(&slot, dirty);
    assert!(slot.borrow().is_empty());
    assert_eq!(slot.borrow().as_ptr(), dirty_ptr);
    assert_eq!(slot.borrow().capacity(), dirty_cap);

    restore_pending_redraw(&slot, Vec::new());
    assert_eq!(slot.borrow().as_ptr(), dirty_ptr);
    assert_eq!(slot.borrow().capacity(), dirty_cap);

    let smaller = Vec::with_capacity(2);
    if smaller.capacity() <= dirty_cap {
        restore_pending_redraw(&slot, smaller);
        assert_eq!(slot.borrow().as_ptr(), dirty_ptr);
        assert_eq!(slot.borrow().capacity(), dirty_cap);
    }

    let held = slot.borrow();
    restore_pending_redraw(&slot, Vec::with_capacity(dirty_cap + 16));
    assert_eq!(held.as_ptr(), dirty_ptr);
    assert_eq!(held.capacity(), dirty_cap);
    drop(held);
}
