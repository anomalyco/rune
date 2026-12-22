//! Fast lifecycle tests for `PARAGRAPH_VEC_POOL` trim, rest, and `CacheLease` accounting.

#![forbid(unsafe_code)]

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::*;

fn snapshot() -> (Vec<usize>, usize) {
    PARAGRAPH_VEC_POOL.with(|cell| {
        let pool = cell.borrow();
        let mut caps: Vec<usize> = pool.slots.iter().map(Vec::capacity).filter(|&c| c > 0).collect();
        caps.sort_unstable();
        (caps, pool.lease.bytes())
    })
}

fn assert_lease_synced(caps: &[usize], bytes: usize, label: &str) {
    let want: usize = caps.iter().map(|&c| c.saturating_mul(size_of::<Paragraph>())).sum();
    assert_eq!(bytes, want, "{label}: lease mismatch for caps={caps:?}");
}

fn run_pool_trim_and_rest_lifecycle() {
    run_thread_rest_hooks();
    assert_eq!(snapshot(), (Vec::new(), 0));

    // Below min and above max are rejected without polluting the pool or lease.
    recycle_paragraph_vec(Vec::with_capacity(PARAGRAPH_POOL_MIN_CAP - 1));
    recycle_paragraph_vec(Vec::with_capacity(PARAGRAPH_POOL_MAX_CAP + 1));
    assert_eq!(snapshot(), (Vec::new(), 0));

    // Fill all four slots and verify eviction of the smallest when a larger buffer arrives.
    for cap in [64usize, 128, 256, 512, 2048] {
        recycle_paragraph_vec(Vec::with_capacity(cap));
    }
    let (caps, bytes) = snapshot();
    assert_eq!(caps.len(), PARAGRAPH_POOL_SLOTS);
    assert!(caps[0] >= 128 && caps[3] >= 2048);
    assert_lease_synced(&caps, bytes, "four warm slots");

    // Trim keeps at most one warm slot, capped at `PARAGRAPH_POOL_TRIM_CAP`, with synced lease.
    run_thread_trim_hooks();
    let trimmed = snapshot();
    assert_eq!(trimmed.0.len(), 1);
    assert!(trimmed.0[0] > 0 && trimmed.0[0] <= PARAGRAPH_POOL_TRIM_CAP);
    assert_lease_synced(&trimmed.0, trimmed.1, "after trim");

    // Repeated trim is idempotent.
    run_thread_trim_hooks();
    assert_eq!(snapshot(), trimmed);

    // Taking the remaining warm slot drains the lease to 0.
    let reused = take_paragraph_vec(512);
    assert_eq!(reused.capacity(), trimmed.0[0]);
    assert_eq!(snapshot(), (Vec::new(), 0));

    // Trimming multiple slots already below the cap keeps the largest one intact.
    recycle_paragraph_vec(Vec::with_capacity(128));
    recycle_paragraph_vec(Vec::with_capacity(512));
    run_thread_trim_hooks();
    let (kept_caps, kept_bytes) = snapshot();
    assert_eq!(kept_caps.len(), 1);
    assert!(kept_caps[0] >= 512 && kept_caps[0] <= PARAGRAPH_POOL_TRIM_CAP);
    assert_lease_synced(&kept_caps, kept_bytes, "below-cap trim");

    // Borrow contention skips cleanly without panicking.
    PARAGRAPH_VEC_POOL.with(|cell| {
        let _held = cell.borrow_mut();
        recycle_paragraph_vec(Vec::with_capacity(256));
        trim_paragraph_vec_pool();
        clear_paragraph_vec_pool();
    });
    assert_eq!(snapshot(), (kept_caps, kept_bytes));

    // Rest hook drops every slot and zeroes the lease.
    run_thread_rest_hooks();
    assert_eq!(snapshot(), (Vec::new(), 0));

    // Pool remains usable after rest and re-clears cleanly.
    recycle_paragraph_vec(Vec::with_capacity(256));
    let (after_caps, after_bytes) = snapshot();
    assert_eq!(after_caps.len(), 1);
    assert_lease_synced(&after_caps, after_bytes, "post-rest recycle");
    run_thread_rest_hooks();
    assert_eq!(snapshot(), (Vec::new(), 0));
}

#[test]
fn pool_trim_rest_and_lease_sync() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(run_pool_trim_and_rest_lifecycle).join().expect("thread joined");
    #[cfg(target_arch = "wasm32")]
    run_pool_trim_and_rest_lifecycle();
}
