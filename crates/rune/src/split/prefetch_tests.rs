use std::sync::Mutex;

use super::loader::{ChunkState, SplitEffect, SplitLoader};
use super::prefetch::{
    IdlePrefetchPolicy, IdlePrefetchQueue, idle_prefetch_policy, set_idle_prefetch_policy,
    should_skip_idle_prefetch,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::prefetch::{
    chunk_state, is_chunk_loaded, is_chunk_loaded_sync, manifest_chunks, prefetch, prefetch_idle,
    prefetch_idle_cancel, prefetch_idle_with, prefetch_idle_with_policy, sync_loads,
};

const MAIN_BUILD: &str = "0123456789abcdef";

static POLICY_TEST_LOCK: Mutex<()> = Mutex::new(());

struct PolicyResetGuard;

impl Drop for PolicyResetGuard {
    fn drop(&mut self) {
        set_idle_prefetch_policy(IdlePrefetchPolicy::RespectSaveData);
    }
}

#[test]
fn should_skip_idle_prefetch_respects_save_data_and_slow_effective_types() {
    assert_eq!(
        IdlePrefetchPolicy::default(),
        IdlePrefetchPolicy::RespectSaveData
    );

    // Default policy skips when Save-Data is enabled regardless of effectiveType.
    assert!(should_skip_idle_prefetch(
        IdlePrefetchPolicy::RespectSaveData,
        true,
        None,
    ));
    assert!(should_skip_idle_prefetch(
        IdlePrefetchPolicy::RespectSaveData,
        true,
        Some("4g"),
    ));

    // Default policy skips trimmed ASCII case-insensitive "2g" and "slow-2g".
    for slow in ["2g", "2G", " 2g ", "slow-2g", "SLOW-2G", "\tSlow-2G\n"] {
        assert!(
            should_skip_idle_prefetch(IdlePrefetchPolicy::RespectSaveData, false, Some(slow)),
            "expected slow effectiveType `{slow}` to skip idle prefetch"
        );
    }

    // Fast or unknown effectiveType without Save-Data proceeds.
    for ok in [None, Some(""), Some("   "), Some("3g"), Some("4g"), Some("5g"), Some("2g-fast")] {
        assert!(
            !should_skip_idle_prefetch(IdlePrefetchPolicy::RespectSaveData, false, ok),
            "expected effectiveType `{ok:?}` without Save-Data to allow idle prefetch"
        );
    }

    // IdlePrefetchPolicy::Always never skips regardless of hints.
    assert!(!should_skip_idle_prefetch(
        IdlePrefetchPolicy::Always,
        true,
        Some("slow-2g"),
    ));
    assert!(!should_skip_idle_prefetch(
        IdlePrefetchPolicy::Always,
        true,
        Some("2g"),
    ));
    assert!(!should_skip_idle_prefetch(
        IdlePrefetchPolicy::Always,
        false,
        None,
    ));
}

#[test]
fn idle_prefetch_queue_remove_preserves_fifo_order_and_allows_reenqueue() {
    let mut loader = SplitLoader::new(MAIN_BUILD);
    let mut queue = IdlePrefetchQueue::new();

    assert_eq!(
        queue.enqueue_all(["alpha", "beta", "gamma", "delta"], &loader),
        4
    );
    assert!(!queue.remove("missing"));
    assert!(queue.remove("beta"));
    assert!(!queue.contains("beta"));
    assert!(!queue.remove("beta"));
    assert_eq!(queue.len(), 3);

    // Removing "beta" keeps remaining FIFO order intact.
    assert_eq!(queue.pop_next(&loader).as_deref(), Some("alpha"));
    // Re-enqueuing a previously removed chunk places it at the tail.
    assert!(queue.enqueue("beta", &loader));
    assert_eq!(queue.pop_next(&loader).as_deref(), Some("gamma"));
    assert_eq!(queue.pop_next(&loader).as_deref(), Some("delta"));
    assert_eq!(queue.pop_next(&loader).as_deref(), Some("beta"));
    assert!(queue.is_empty());

    // Clear removes all pending entries cleanly.
    assert_eq!(queue.enqueue_all(["one", "two"], &loader), 2);
    queue.clear();
    assert!(queue.is_empty());
    assert!(!queue.contains("one"));
    assert_eq!(queue.pop_next(&loader), None);

    // Loaded chunks cannot be enqueued even after removal/clear.
    let fx: Vec<_> = loader.prefetch("done", 0.0).into_iter().collect();
    let attempt = fx
        .into_iter()
        .find_map(|e| match e {
            SplitEffect::StartFetch { attempt, .. } => Some(attempt),
            _ => None,
        })
        .expect("start attempt");
    let _ = loader.complete("done", attempt, MAIN_BUILD);
    assert_eq!(loader.state("done"), ChunkState::Loaded);
    assert!(!queue.enqueue("done", &loader));
}

#[test]
fn idle_prefetch_policy_global_getter_setter_and_native_helpers() {
    let _guard = POLICY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = PolicyResetGuard;

    assert_eq!(idle_prefetch_policy(), IdlePrefetchPolicy::RespectSaveData);
    set_idle_prefetch_policy(IdlePrefetchPolicy::Always);
    assert_eq!(idle_prefetch_policy(), IdlePrefetchPolicy::Always);
    set_idle_prefetch_policy(IdlePrefetchPolicy::RespectSaveData);
    assert_eq!(idle_prefetch_policy(), IdlePrefetchPolicy::RespectSaveData);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        prefetch("inspector");
        prefetch_idle();
        prefetch_idle_with(["inspector", "charts"]);
        prefetch_idle_with_policy(&["inspector", "charts"], IdlePrefetchPolicy::Always);
        prefetch_idle_cancel();
        assert!(manifest_chunks().is_empty());
        assert_eq!(chunk_state(""), ChunkState::Unloaded);
        assert!(!is_chunk_loaded(""));
        assert_eq!(chunk_state("inspector"), ChunkState::Loaded);
        assert!(is_chunk_loaded("inspector"));
        assert!(!is_chunk_loaded_sync("inspector"));
        assert!(sync_loads().is_empty());
    }
}

#[test]
fn idle_prefetch_queue_preserves_per_chunk_policy_and_promotes_only_same_chunk() {
    let loader = SplitLoader::new(MAIN_BUILD);
    let mut queue = IdlePrefetchQueue::new();

    // Enqueue chunk A under RespectSaveData, then chunk B under Always.
    assert!(queue.enqueue_with_policy("chunk_a", IdlePrefetchPolicy::RespectSaveData, &loader));
    assert!(queue.enqueue_with_policy("chunk_b", IdlePrefetchPolicy::Always, &loader));
    assert_eq!(queue.len(), 2);

    // Re-enqueuing chunk B with RespectSaveData must NEVER downgrade its Always policy.
    assert!(!queue.enqueue_with_policy("chunk_b", IdlePrefetchPolicy::RespectSaveData, &loader));

    // Under Save-Data (or 2G), chunk A is skipped while chunk B still drains!
    assert_eq!(
        queue.pop_next_eligible(&loader, true, Some("4g")).as_deref(),
        Some("chunk_b")
    );
    assert_eq!(queue.pop_next_eligible(&loader, true, Some("4g")), None);
    assert!(queue.is_empty());

    // Re-enqueuing the SAME chunk with Always promotes that entry in place without affecting siblings.
    assert_eq!(
        queue.enqueue_all_with_policy(
            ["first", "second", "third"],
            IdlePrefetchPolicy::RespectSaveData,
            &loader,
        ),
        3
    );
    assert!(!queue.enqueue_with_policy("first", IdlePrefetchPolicy::Always, &loader));
    assert_eq!(queue.len(), 3);

    // Verify per-entry policies and FIFO order directly.
    assert_eq!(
        queue.pop_next_with_policy(&loader),
        Some((Box::from("first"), IdlePrefetchPolicy::Always))
    );
    assert_eq!(
        queue.pop_next_with_policy(&loader),
        Some((Box::from("second"), IdlePrefetchPolicy::RespectSaveData))
    );
    // On slow-2g, remaining "third" (RespectSaveData) is skipped.
    assert_eq!(queue.pop_next_eligible(&loader, false, Some("slow-2g")), None);
    assert!(queue.is_empty());
}

#[test]
fn mark_loaded_sync_updates_state_resolves_waiters_and_preserves_async_provenance() {
    let mut loader = SplitLoader::new(MAIN_BUILD);
    assert!(loader.mark_loaded_sync("").is_empty());
    assert_eq!(loader.state(""), ChunkState::Unloaded);

    // Unloaded -> Loaded (sync).
    assert!(loader.mark_loaded_sync("cold-0").is_empty());
    assert_eq!(loader.state("cold-0"), ChunkState::Loaded);
    assert!(loader.is_loaded("cold-0"));
    assert!(loader.is_loaded_sync("cold-0"));
    let mut queue = IdlePrefetchQueue::new();
    assert!(!queue.enqueue("cold-0", &loader));

    // In-flight async load overtaken by a synchronous early call resolves waiters with Ok(()).
    let c1 = loader.next_caller();
    let c2 = loader.next_caller();
    let started = loader.request(c1, "cold-1", 1.0);
    let attempt = started
        .into_iter()
        .find_map(|e| match e {
            SplitEffect::StartFetch { attempt, .. } => Some(attempt),
            _ => None,
        })
        .expect("start fetch");
    assert!(loader.request(c2, "cold-1", 1.1).is_empty());
    let resolved: Vec<_> = loader.mark_loaded_sync("cold-1").into_iter().collect();
    assert_eq!(
        resolved,
        vec![
            SplitEffect::Resolve { caller: c1, chunk: Box::from("cold-1"), result: Ok(()) },
            SplitEffect::Resolve { caller: c2, chunk: Box::from("cold-1"), result: Ok(()) },
        ]
    );
    assert!(loader.is_loaded_sync("cold-1"));
    // Late async completion for the superseded attempt is a no-op.
    assert!(loader.complete("cold-1", attempt, MAIN_BUILD).is_empty());

    // Already async-loaded chunk keeps sync == false.
    let c3 = loader.next_caller();
    let async_attempt = loader
        .request(c3, "settings", 2.0)
        .into_iter()
        .find_map(|e| match e {
            SplitEffect::StartFetch { attempt, .. } => Some(attempt),
            _ => None,
        })
        .expect("start fetch");
    assert!(!loader.complete("settings", async_attempt, MAIN_BUILD).is_empty());
    assert!(loader.is_loaded("settings"));
    assert!(!loader.is_loaded_sync("settings"));
    assert!(loader.mark_loaded_sync("settings").is_empty());
    assert!(!loader.is_loaded_sync("settings"));
}