use std::cell::Cell;

use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};

use super::{
    ACTIVE_TRIM_CAP, Built, MAX_RETAINED_CAP, SEAL_REST_EPOCH, SEAL_SCRATCH, SealScratch,
    park_scratch, with_seal_scratch,
};
use crate::el::{El, col, el, text};

fn scratch_stats() -> Option<[(usize, usize); 2]> {
    SEAL_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some([
                (s.closure_seen.len(), s.closure_seen.capacity()),
                (s.shared_extra_seen.len(), s.shared_extra_seen.capacity()),
            ])
        })
        .ok()
        .flatten()
}

fn rest_epoch() -> u64 {
    SEAL_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

#[test]
fn plain_leaf_skips_parking_while_handlers_and_shared_extras_warm_and_clear_pool() {
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());

    // Plain memos never insert into either dedup table, so the TLS slot stays `None`.
    let (leaf, _) = Built::new(el(), 1.0, false, None);
    assert!(leaf.children.children.is_empty());
    assert!(scratch_stats().is_none());
    let (single, _) = Built::new(col().child(text("hello")), 1.0, false, None);
    assert_eq!(single.children.children.len(), 1);
    assert!(scratch_stats().is_none());

    // A capturing handler warms `closure_seen` and returns it cleared.
    let payload = [1u8; 64];
    let (with_handler, _) = Built::new(
        el().on_press(move |_: &mut ()| {
            std::hint::black_box(payload);
        }),
        1.0,
        false,
        None,
    );
    assert!(with_handler.own_bytes > 0);
    let after_handler = scratch_stats().expect("handler warms closure_seen");
    assert_eq!(after_handler[0].0, 0);
    assert!(after_handler[0].1 > 0);
    assert_eq!(after_handler[1], (0, 0));

    // Shared `a11y.more` cold tail warms `shared_extra_seen` and returns both tables cleared.
    let base = el().description("shared accessibility details");
    let (with_shared, _) = Built::new(
        col()
            .child(base.clone().key("a").label_static("a"))
            .child(base.key("b").label_static("b")),
        1.0,
        false,
        None,
    );
    assert_eq!(with_shared.children.children.len(), 2);
    let after_shared = scratch_stats().expect("shared extra warms pool");
    assert_eq!(after_shared.map(|(len, _)| len), [0, 0]);
    assert!(after_shared[0].1 > 0);
    assert!(after_shared[1].1 > 0);

    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());
}

#[test]
fn reentrant_built_new_and_borrow_contention_use_fresh_scratch() {
    run_thread_rest_hooks();

    with_seal_scratch(|outer| {
        assert!(scratch_stats().is_none());
        outer.closure_seen.insert(0x10);
        outer.shared_extra_seen.insert(0x20, 128);

        with_seal_scratch(|inner| {
            assert!(inner.closure_seen.is_empty());
            assert!(inner.shared_extra_seen.is_empty());
            inner.closure_seen.insert(0x30);
            inner.shared_extra_seen.insert(0x40, 64);
        });

        let nested_payload = [7u8; 256];
        let (nested, _) = Built::new(
            el().on_press(move |_: &mut ()| {
                std::hint::black_box(nested_payload);
            }),
            1.0,
            false,
            None,
        );
        assert!(nested.closure_extra_bytes > 0);
        assert_eq!(outer.closure_seen.len(), 1);
        assert!(outer.closure_seen.contains(&0x10));
        assert_eq!(outer.shared_extra_seen.get(&0x20), Some(&128));

        let after_inner = scratch_stats().expect("inner parked cleared scratch");
        assert_eq!(after_inner.map(|(len, _)| len), [0, 0]);
        assert!(after_inner[0].1 > 0);
        assert!(after_inner[1].1 > 0);
    });
    let after_outer = scratch_stats().expect("slot retains cleared scratch");
    assert_eq!(after_outer.map(|(len, _)| len), [0, 0]);

    // Holding a `RefMut` on the TLS slot triggers the fresh fallback without panicking.
    SEAL_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            let busy_payload = [3u8; 128];
            let (built, _) = Built::new(
                el().on_press(move |_: &mut ()| {
                    std::hint::black_box(busy_payload);
                }),
                1.0,
                false,
                None,
            );
            assert!(built.closure_extra_bytes > 0);
        })
        .expect("TLS available");

    // Unwinding inside `with_seal_scratch` still clears both tables before parking.
    #[cfg(not(target_arch = "wasm32"))]
    {
        run_thread_rest_hooks();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_seal_scratch(|s| {
                s.closure_seen.insert(0x99);
                s.shared_extra_seen.insert(0xaa, 12);
                panic!("seal scratch unwind");
            });
        }))
        .is_err();
        assert!(panicked);
        let after_unwind = scratch_stats().expect("cleared scratch parked after unwind");
        assert_eq!(after_unwind.map(|(len, _)| len), [0, 0]);
    }

    run_thread_rest_hooks();
}

fn assert_trim_rest_and_stale_epoch_lifecycle() {
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());

    let max_bound = hash_usable_cap(MAX_RETAINED_CAP);
    let trim_bound = hash_usable_cap(ACTIVE_TRIM_CAP);

    with_seal_scratch(|s| {
        s.closure_seen.reserve(max_bound + 64);
        s.shared_extra_seen.reserve(max_bound + 64);
        s.closure_seen.insert(1);
        s.shared_extra_seen.insert(2, 3);
    });
    let warm = scratch_stats().expect("warm scratch parked");
    for (len, cap) in warm {
        assert_eq!(len, 0);
        assert!(cap >= MAX_RETAINED_CAP && cap <= max_bound, "warm cap={cap} bound={max_bound}");
        assert!(cap > trim_bound, "warm cap={cap} must exceed trim bound={trim_bound}");
    }

    let epoch = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), epoch.wrapping_add(1));
    let trimmed = scratch_stats().expect("trimmed scratch stays parked");
    for (len, cap) in trimmed {
        assert_eq!(len, 0);
        assert!(cap > 0 && cap <= trim_bound, "trimmed cap={cap} bound={trim_bound}");
    }
    // Repeated active trims stay idempotent at the same bucket capacity.
    run_thread_trim_hooks();
    assert_eq!(scratch_stats(), Some(trimmed));

    let before_rest = rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), before_rest.wrapping_add(1));
    assert!(scratch_stats().is_none());

    // In-flight trim/rest bumps `SEAL_REST_EPOCH` so the returning guard discards stale scratch.
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_seal_scratch(|s| {
            s.closure_seen.reserve(16);
            s.shared_extra_seen.reserve(16);
            hook();
        });
        assert!(scratch_stats().is_none());
    }

    // Direct under-borrow `SEAL_REST_EPOCH` recheck in `park_scratch` rejects stale epochs.
    let mut stale = SealScratch::default();
    stale.closure_seen.reserve(8);
    park_scratch(stale, rest_epoch().wrapping_sub(1));
    assert!(scratch_stats().is_none());

    run_thread_rest_hooks();
}

#[test]
fn trim_rest_hooks_and_stale_epoch_rejection() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(assert_trim_rest_and_stale_epoch_lifecycle)
        .join()
        .expect("fresh thread completed");
    #[cfg(target_arch = "wasm32")]
    assert_trim_rest_and_stale_epoch_lifecycle();
}

#[test]
fn duplicate_keys_checked_across_zero_one_multi_and_extended_memo_children() {
    let dup = |root: El| {
        let (built, _) = Built::new(root, 1.0, false, None);
        (built.children.duplicate_keys, built.reusable)
    };

    assert!(!dup(col()).0);
    assert!(!dup(col().child(el().key("only"))).0);
    assert!(!dup(col().child(el().key(""))).0);
    assert!(!dup(col().child(el().key("a")).child(el().key("b"))).0);
    assert_eq!(dup(col().child(el().key("a")).child(el().key("a"))), (true, false));

    let mut virt = col().child(el().key("a")).child(el().key("a"));
    virt.cold_mut().virtual_estimate = Some(20.0);
    assert!(!dup(virt).0);

    // Nested `seal_memo_node` paths: 0/1 child skips, 2 duplicate children detected.
    assert!(!dup(col().child(col()).child(col().child(el().key("x")))).0);
    assert!(dup(col().child(col().child(el().key("d")).child(el().key("d")))).0);

    // Extended memo placeholder: `shared_kids` + `own_children` (`0 + 1` and `1 + 1` boundary).
    let (empty_inner, _) = Built::new(col(), 1.0, false, None);
    assert!(!dup(col().child(empty_inner.placeholder(None).child(el().key("a")))).0);

    let (one_inner, _) = Built::new(col().child(el().key("a")), 1.0, false, None);
    assert!(!dup(col().child(one_inner.placeholder(None).child(el().key("b")))).0);
    assert!(dup(col().child(one_inner.placeholder(None).child(el().key("a")))).0);
    assert!(dup(one_inner.placeholder(None).child(el().key("a"))).0);

    // Spine deeper than the 16-frame inline `SealWorkStack` spills cleanly to the heap.
    let mut deep_dup = col().child(el().key("k")).child(el().key("k"));
    let mut deep_ok = col().child(el().key("k1")).child(el().key("k2"));
    for _ in 0..24 {
        deep_dup = col().child(deep_dup).child(el());
        deep_ok = col().child(deep_ok).child(el());
    }
    assert!(dup(deep_dup).0);
    assert!(!dup(deep_ok).0);
}
