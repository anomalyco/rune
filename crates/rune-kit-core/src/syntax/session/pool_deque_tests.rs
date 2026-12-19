//! Regression tests covering wrapped `VecDeque` ring-buffer behavior and predicate-panic safety
//! in [`SyntaxSessionPool`].

use super::super::{SyntaxSession, SyntaxSessionPool};

#[test]
fn wrapped_deque_preserves_lru_order_promotion_and_eviction() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_deque_wrap");

    let mut pool = SyntaxSessionPool::new(4, 16 << 20);
    let mut evicted = Vec::new();
    for k in 0..4usize {
        assert_eq!(pool.put_session(k, SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted), 0);
    }

    // Advance `head` by `cap - 1` so the 4 live slots span the ring-buffer wrap boundary.
    let next = 4 + pool.capacity().saturating_sub(1);
    for k in 4..next {
        assert_eq!(pool.put_session(k, SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted), 1);
    }
    evicted.clear();

    let (k0, k1, k2, k3) = (next - 4, next - 3, next - 2, next - 1);
    assert_eq!(pool.oldest_key(), Some(&k0));
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![k0, k1, k2, k3]);
    assert_eq!(pool.keys().rev().copied().collect::<Vec<_>>(), vec![k3, k2, k1, k0]);

    // Promote front (LRU), middle, and back (already MRU) across the wrap boundary.
    assert!(pool.get_mut(&k0).is_some());
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![k1, k2, k3, k0]);
    assert!(pool.get_mut(&k2).is_some());
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![k1, k3, k0, k2]);
    assert!(pool.get_mut(&k2).is_some());
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![k1, k3, k0, k2]);

    // Replace an interior entry: old session goes to `evicted`, new one moves to back.
    assert_eq!(pool.put_session(k3, SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted), 1);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![k3]);
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![k1, k0, k2, k3]);
    evicted.clear();

    // Remove an interior entry, then filter out front and back via `remove_matching_into`.
    assert!(pool.remove(&k0).is_some());
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![k1, k2, k3]);
    assert_eq!(pool.remove_matching_into(|&k| k == k1 || k == k3, &mut evicted), 2);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![k1, k3]);
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![k2]);
    evicted.clear();

    // `pop_oldest` drains the final entry cleanly.
    let (popped, session) = pool.pop_oldest().unwrap();
    assert_eq!(popped, k2);
    drop(session);
    assert!(pool.is_empty());
    assert_eq!(pool.oldest_key(), None);
    assert!(pool.pop_oldest().is_none());

    // `clear_into` appends wrapped entries in LRU-to-MRU order behind existing items and shrinks.
    for k in 100..104usize {
        pool.put_session(k, SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted);
    }
    let wrap_end = 104 + pool.capacity().max(4) - 1;
    for k in 104..wrap_end {
        pool.put_session(k, SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted);
    }
    let expected_tail: Vec<usize> = pool.keys().copied().collect();
    evicted.truncate(1);
    let prefix = evicted[0].0;
    assert_eq!(pool.clear_into(&mut evicted), 4);
    assert!(pool.is_empty());
    assert_eq!(pool.capacity(), 0);
    let mut expected = vec![prefix];
    expected.extend(expected_tail);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), expected);
}

#[test]
fn evict_over_budget_into_pops_lone_oversized_entry() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_deque_lone");

    let mut pool = SyntaxSessionPool::new(4, 0);
    let mut evicted = Vec::new();
    let session = SyntaxSession::with_test_gauge(Some("rust"), "fn main() {}\n", &GAUGE);
    assert!(session.memory_bytes() > 0);
    assert_eq!(pool.put_session("only.rs", session, &mut evicted), 0);
    assert_eq!(pool.len(), 1);

    assert_eq!(pool.evict_over_budget_into(&mut evicted), 1);
    assert!(pool.is_empty());
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["only.rs"]);
}

#[cfg(panic = "unwind")]
#[test]
fn remove_matching_into_preserves_order_and_entries_on_panic() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_deque_panic");

    let mut pool = SyntaxSessionPool::new(4, 16 << 20);
    let mut evicted = Vec::new();
    for k in 0..4usize {
        pool.put_session(k, SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted);
    }
    assert!(evicted.is_empty());

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pool.remove_matching_into(
            |&k| match k {
                0 => true,
                1 => false,
                2 => panic!("predicate panic"),
                _ => true,
            },
            &mut evicted,
        );
    }));
    assert!(res.is_err());
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![0]);
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
}
