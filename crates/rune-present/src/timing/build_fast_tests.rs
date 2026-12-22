use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_core::SmallBuf;

use super::{
    BackgroundQueue, INLINE_DRAIN, INLINE_OBSERVERS, MAX_PENDING_BACKGROUND_BUILDS,
    OBSERVER_REGISTER_GEN, ObserverSession, ObserverSnapshot, ObserverState, PipelineBuildEvent,
    PresentWorkerTiming, SessionVerdict, active_observer_session, classify_session,
    drain_background_pipeline_builds_for, drain_background_present_workers_for, drain_queued,
    is_observer_session_active, push_background_pipeline_build, push_background_present_worker,
    register_observer, snapshot_observer_states, unregister_observer,
};
use crate::timing::stage::{FrameGate, any_gate_enabled};

const BASE_OBSERVER_ID: u64 = 1_u64 << 60;
static FAST_TEST_LOCK: Mutex<()> = Mutex::new(());

struct XorShift64(u64);

impl XorShift64 {
    fn next_usize(&mut self, bound: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x as usize) % bound
    }
}

fn build_ev(key: &'static str, seq: Option<u64>) -> PipelineBuildEvent {
    let duration = Duration::from_micros(10);
    PipelineBuildEvent { key, completed_at: rune_core::time::now(), duration, warm_thread: true, precompiled: false, seq }
}

fn worker_ev(seq: u64) -> PresentWorkerTiming {
    PresentWorkerTiming { seq, submit: None, present: None }
}

fn sess(observer_id: u64, epoch: u64) -> ObserverSession {
    ObserverSession { observer_id, epoch }
}

fn build_states(entries: &[(bool, u64, bool)]) -> SmallBuf<ObserverState, INLINE_OBSERVERS> {
    let mut states = SmallBuf::new();
    for (idx, &(registered, epoch, enabled)) in entries.iter().enumerate() {
        if registered {
            states.push(ObserverState { observer_id: 10_u64 + idx as u64, epoch, enabled });
        }
    }
    states
}

fn ref_active(entries: &[(bool, u64, bool)], s: ObserverSession) -> bool {
    entries.iter().enumerate().any(|(idx, &(reg, ep, en))| {
        reg && en && 10_u64 + idx as u64 == s.observer_id && ep == s.epoch
    })
}

fn ref_push(ref_vec: &mut Vec<(ObserverSession, u64)>, target: ObserverSession, val: u64) {
    if ref_vec.len() >= MAX_PENDING_BACKGROUND_BUILDS {
        ref_vec.remove(0);
    }
    ref_vec.push((target, val));
}

fn ref_partition(
    ref_vec: &mut Vec<(ObserverSession, u64)>,
    entries: &[(bool, u64, bool)],
    target: ObserverSession,
) -> Vec<u64> {
    let target_active = ref_active(entries, target);
    let (mut kept, mut out) = (Vec::new(), Vec::new());
    for (ev_session, ev) in ref_vec.drain(..) {
        if ev_session == target {
            if target_active { out.push(ev); }
        } else if ref_active(entries, ev_session) {
            kept.push((ev_session, ev));
        }
    }
    *ref_vec = kept;
    out
}

#[test]
fn fifo_sizes_eviction_and_small_buf_spill_boundaries() {
    let target = sess(42, 1);
    let mut states = SmallBuf::new();
    states.push(ObserverState { observer_id: 42, epoch: 1, enabled: true });
    let counts = [
        0_usize, 1, INLINE_DRAIN - 1, INLINE_DRAIN, INLINE_DRAIN + 1, 64, 200,
        MAX_PENDING_BACKGROUND_BUILDS - 1, MAX_PENDING_BACKGROUND_BUILDS,
        MAX_PENDING_BACKGROUND_BUILDS + 1, MAX_PENDING_BACKGROUND_BUILDS + 64,
    ];
    for n in counts {
        let (mut deque, count) = (VecDeque::new(), AtomicUsize::new(0));
        for i in 0..n {
            BackgroundQueue::push_locked(&mut deque, &count, target, i as u64);
        }
        let expected_len = n.min(MAX_PENDING_BACKGROUND_BUILDS);
        assert_eq!((count.load(Ordering::Acquire), deque.len()), (expected_len, expected_len));
        let drained = BackgroundQueue::partition_locked(&mut deque, &count, &states, target);
        assert_eq!(drained.spilled(), expected_len > INLINE_DRAIN);
        assert!(count.load(Ordering::Acquire) == 0 && deque.is_empty());
        let start = n.saturating_sub(MAX_PENDING_BACKGROUND_BUILDS) as u64;
        assert_eq!(drained.into_iter().collect::<Vec<_>>(), (start..n as u64).collect::<Vec<_>>());
    }
    for n in [INLINE_DRAIN, INLINE_DRAIN + 1] {
        let (mut builds, mut workers) = (VecDeque::new(), VecDeque::new());
        let (bc, wc) = (AtomicUsize::new(0), AtomicUsize::new(0));
        for i in 0..n {
            BackgroundQueue::push_locked(&mut builds, &bc, target, build_ev("uber", Some(i as u64)));
            BackgroundQueue::push_locked(&mut workers, &wc, target, worker_ev(i as u64));
        }
        let out_b = BackgroundQueue::partition_locked(&mut builds, &bc, &states, target);
        let out_w = BackgroundQueue::partition_locked(&mut workers, &wc, &states, target);
        assert_eq!((out_b.spilled(), out_w.spilled()), (n > INLINE_DRAIN, n > INLINE_DRAIN));
        assert_eq!(out_b.into_iter().map(|e| e.seq).collect::<Vec<_>>(), (0..n as u64).map(Some).collect::<Vec<_>>());
        assert_eq!(out_w.into_iter().map(|e| e.seq).collect::<Vec<_>>(), (0..n as u64).collect::<Vec<_>>());
    }
}

#[test]
fn vecdeque_wraparound_and_random_oracle_parity() {
    let mut entries = [(true, 1_u64, true); 4];
    let (mut deque, count) = (VecDeque::new(), AtomicUsize::new(0));
    let (mut ref_vec, mut next_val) = (Vec::new(), 0_u64);

    // Force `VecDeque` head wraparound and eviction across the ring boundary before fuzzing.
    let (s0, s1) = (sess(10, 1), sess(11, 1));
    for round in 0..4 {
        for i in 0..180 {
            let target = if (i + round) % 3 == 0 { s0 } else { s1 };
            BackgroundQueue::push_locked(&mut deque, &count, target, next_val);
            ref_push(&mut ref_vec, target, next_val);
            next_val += 1;
        }
        let states = build_states(&entries);
        let drained = BackgroundQueue::partition_locked(&mut deque, &count, &states, s0);
        let ref_out = ref_partition(&mut ref_vec, &entries, s0);
        assert_eq!(drained.spilled(), ref_out.len() > INLINE_DRAIN);
        assert_eq!(drained.into_iter().collect::<Vec<_>>(), ref_out);
        assert_eq!(deque.iter().copied().collect::<Vec<_>>(), ref_vec);
        assert_eq!(count.load(Ordering::Acquire), ref_vec.len());
    }

    let mut rng = XorShift64(0x9e37_79b9_7f4a_7c15);
    for step in 0..2_000 {
        let (op, slot) = (rng.next_usize(10), rng.next_usize(4));
        let obs_id = 10_u64 + slot as u64;
        let (reg, ep, en) = entries[slot];
        if op <= 5 {
            let push_ep = if reg && ep > 0 && rng.next_usize(5) == 0 { ep - 1 } else { ep };
            let target = sess(obs_id, push_ep);
            BackgroundQueue::push_locked(&mut deque, &count, target, next_val);
            ref_push(&mut ref_vec, target, next_val);
            next_val += 1;
        } else if op == 6 {
            entries[slot] = (true, ep + 1, !reg || !en);
        } else if op <= 8 {
            let target_ep = if reg && ep > 0 && rng.next_usize(4) == 0 { ep - 1 } else { ep };
            let target = sess(obs_id, target_ep);
            let states = build_states(&entries);
            let drained = BackgroundQueue::partition_locked(&mut deque, &count, &states, target);
            let ref_out = ref_partition(&mut ref_vec, &entries, target);
            assert_eq!(drained.spilled(), ref_out.len() > INLINE_DRAIN);
            assert_eq!(drained.into_iter().collect::<Vec<_>>(), ref_out, "step {step}");
        } else if reg {
            entries[slot] = (false, ep, false);
            deque.retain(|(s, _)| s.observer_id != obs_id);
            count.store(deque.len(), Ordering::Release);
            ref_vec.retain(|(s, _)| s.observer_id != obs_id);
        } else {
            deque = VecDeque::new();
            count.store(0, Ordering::Release);
            ref_vec.clear();
        }
        assert_eq!(count.load(Ordering::Acquire), ref_vec.len(), "count at {step}");
        assert_eq!(deque.iter().copied().collect::<Vec<_>>(), ref_vec, "queue at {step}");
    }
}

#[test]
fn classify_session_handles_active_stale_and_newer_epochs() {
    let mut states = SmallBuf::new();
    states.push(ObserverState { observer_id: 1, epoch: 5, enabled: true });
    states.push(ObserverState { observer_id: 2, epoch: 3, enabled: false });
    let cases = [
        (sess(1, 5), SessionVerdict::Active),
        (sess(1, 4), SessionVerdict::Stale),
        (sess(1, 6), SessionVerdict::NewerThanSnapshot),
        (sess(2, 3), SessionVerdict::Stale),
        (sess(2, 2), SessionVerdict::Stale),
        (sess(2, 4), SessionVerdict::NewerThanSnapshot),
        (sess(99, 0), SessionVerdict::Stale),
    ];
    for (s, expected) in cases {
        assert_eq!(classify_session(&states, s), expected, "session {s:?}");
    }
}

#[test]
fn generation_bumps_clear_capacity_and_none_enabled_prune() {
    let _lock = FAST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let queue = BackgroundQueue::<u64>::new();
    let g0 = queue.invalidation_gen.load(Ordering::Acquire);
    queue.clear();
    assert_eq!(queue.invalidation_gen.load(Ordering::Acquire), g0.wrapping_add(1));
    queue.retain_other_observer(BASE_OBSERVER_ID);
    assert_eq!(queue.invalidation_gen.load(Ordering::Acquire), g0.wrapping_add(2));

    let target = sess(BASE_OBSERVER_ID + 1, 0);
    {
        let mut guard = queue.items.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..MAX_PENDING_BACKGROUND_BUILDS as u64 {
            BackgroundQueue::push_locked(&mut guard, &queue.count, target, i);
        }
        assert!(guard.capacity() >= MAX_PENDING_BACKGROUND_BUILDS);
    }
    queue.clear();
    assert!(!queue.has_queued());
    assert_eq!(queue.items.lock().unwrap_or_else(|e| e.into_inner()).capacity(), 0);

    let r0 = OBSERVER_REGISTER_GEN.load(Ordering::Acquire);
    let (id, gate) = (BASE_OBSERVER_ID + 2, FrameGate::new(false));
    register_observer(id, gate.downgrade());
    assert!(OBSERVER_REGISTER_GEN.load(Ordering::Acquire) > r0);
    unregister_observer(id);

    if !any_gate_enabled() {
        assert!(matches!(snapshot_observer_states(), ObserverSnapshot::NoneEnabled));
        BackgroundQueue::push_locked(&mut queue.items.lock().unwrap_or_else(|e| e.into_inner()), &queue.count, target, 7);
        let g_before = queue.invalidation_gen.load(Ordering::Acquire);
        let drained = queue.take_for(target);
        assert!(drained.is_empty() && !drained.spilled() && !queue.has_queued());
        assert_eq!(queue.invalidation_gen.load(Ordering::Acquire), g_before.wrapping_add(1));
        assert_eq!(queue.items.lock().unwrap_or_else(|e| e.into_inner()).capacity(), 0);
    }
}

#[test]
fn snapshot_observer_states_inline_spill_and_disabled_entries() {
    let _lock = FAST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for total in [1_usize, INLINE_OBSERVERS - 1, INLINE_OBSERVERS, INLINE_OBSERVERS + 1, 16] {
        let mut gates = Vec::with_capacity(total);
        for i in 0..total {
            let id = BASE_OBSERVER_ID + 20_000 + (total as u64) * 100 + i as u64;
            let enabled = i == 0 || i % 2 == 1;
            let gate = FrameGate::new(enabled);
            register_observer(id, gate.downgrade());
            gates.push((id, gate, enabled));
        }
        let ObserverSnapshot::Live { states, .. } = snapshot_observer_states() else {
            panic!("enabled gate must yield Live snapshot");
        };
        assert!(states.len() >= total);
        assert_eq!(states.spilled(), states.len() > INLINE_OBSERVERS);
        for (id, gate, expected_enabled) in &gates {
            let (enabled, epoch) = gate.state();
            assert_eq!(enabled, *expected_enabled);
            let found = states.iter().find(|s| s.observer_id == *id).copied();
            assert_eq!(found, Some(ObserverState { observer_id: *id, epoch, enabled }));
        }
        for (id, _, _) in &gates {
            unregister_observer(*id);
        }
    }
}

#[test]
fn reentrant_drain_allows_push_nested_drain_and_observer_mutations() {
    let _lock = FAST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (id_a, id_b) = (BASE_OBSERVER_ID + 30_001, BASE_OBSERVER_ID + 30_002);
    let gate_a = FrameGate::new(true);
    register_observer(id_a, gate_a.downgrade());
    let session_a = active_observer_session(Some(id_a)).expect("session A must be active");

    let queue = BackgroundQueue::new();
    queue.push(session_a, build_ev("first", Some(1)));
    queue.push(session_a, build_ev("second", Some(2)));
    let (mut outer, mut nested, mut fired) = (Vec::new(), Vec::new(), false);
    drain_queued(&queue, session_a, |ev| {
        outer.push(ev.key);
        if !fired {
            fired = true;
            queue.push(session_a, build_ev("reentrant_child", Some(99)));
            assert!(queue.has_queued() && is_observer_session_active(session_a));
            let gate_b = FrameGate::new(true);
            register_observer(id_b, gate_b.downgrade());
            let session_b = active_observer_session(Some(id_b)).expect("session B must be active");
            queue.push(session_b, build_ev("reentrant_b", None));
            unregister_observer(id_b);
            queue.retain_other_observer(id_b);
            drain_queued(&queue, session_a, |inner| nested.push(inner.key));
        }
    });
    assert_eq!(outer, vec!["first", "second"]);
    assert_eq!(nested, vec!["reentrant_child"]);
    assert!(!queue.has_queued());

    push_background_pipeline_build(session_a, build_ev("pub_outer", Some(3)));
    let mut pub_seen = Vec::new();
    drain_background_pipeline_builds_for(session_a, |ev| {
        pub_seen.push(ev.key);
        if ev.key == "pub_outer" {
            push_background_pipeline_build(session_a, build_ev("pub_inner", Some(4)));
            push_background_present_worker(session_a, worker_ev(7));
            let mut w_seqs = Vec::new();
            drain_background_present_workers_for(session_a, |w| w_seqs.push(w.seq));
            assert_eq!(w_seqs, vec![7]);
        }
    });
    drain_background_pipeline_builds_for(session_a, |ev| pub_seen.push(ev.key));
    assert_eq!(pub_seen, vec!["pub_outer", "pub_inner"]);
    unregister_observer(id_a);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_push_drain_and_observer_churn_no_deadlock() {
    use std::sync::atomic::AtomicBool;

    let _lock = FAST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (id_a, id_b) = (BASE_OBSERVER_ID + 40_001, BASE_OBSERVER_ID + 40_002);
    let (gate_a, gate_b) = (FrameGate::new(true), FrameGate::new(true));
    register_observer(id_a, gate_a.downgrade());
    register_observer(id_b, gate_b.downgrade());
    let session_a = active_observer_session(Some(id_a)).expect("session A");
    let (queue, done) = (BackgroundQueue::<u64>::new(), AtomicBool::new(false));
    let (q, done_ref, gb) = (&queue, &done, &gate_b);

    let seen_a = std::thread::scope(|s| {
        s.spawn(move || {
            for seq in 0_u64..200 { q.push(session_a, seq); }
            done_ref.store(true, Ordering::Release);
        });
        s.spawn(move || {
            for seq in 0_u64..200 {
                if let Some(sb) = active_observer_session(Some(id_b)) { q.push(sb, 10_000 + seq); }
            }
        });
        s.spawn(move || {
            for step in 0_u64..40 {
                gb.set_enabled(step % 2 == 0);
                let (tid, tg) = (BASE_OBSERVER_ID + 41_000 + step, FrameGate::new(true));
                register_observer(tid, tg.downgrade());
                unregister_observer(tid);
                q.retain_other_observer(tid);
            }
        });
        let consumer = s.spawn(move || {
            let mut seen = Vec::new();
            while !done_ref.load(Ordering::Acquire) {
                drain_queued(q, session_a, |v| seen.push(v));
                std::thread::yield_now();
            }
            drain_queued(q, session_a, |v| seen.push(v));
            seen
        });
        consumer.join().expect("consumer thread join")
    });
    assert!(seen_a.len() <= 200 && seen_a.windows(2).all(|p| p[0] < p[1]));
    unregister_observer(id_a);
    unregister_observer(id_b);
    queue.retain_other_observer(id_a);
    queue.retain_other_observer(id_b);
    assert!(!queue.has_queued());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn last_gate_drop_and_unregister_race_leaves_no_deadlock_or_leak() {
    let _lock = FAST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let queue = BackgroundQueue::<u64>::new();
    for round in 0_u64..24 {
        let (id, gate) = (BASE_OBSERVER_ID + 50_000 + round, FrameGate::new(true));
        register_observer(id, gate.downgrade());
        let target = active_observer_session(Some(id)).expect("active observer session");
        let q = &queue;
        std::thread::scope(|s| {
            s.spawn(move || { for seq in 0_u64..32 { q.push(target, seq); } });
            s.spawn(move || { for _ in 0..8 { assert!(q.take_for(target).len() <= 32); } });
            if round % 2 == 0 {
                drop(gate);
                unregister_observer(id);
                queue.retain_other_observer(id);
            } else {
                unregister_observer(id);
                queue.retain_other_observer(id);
                drop(gate);
            }
        });
        assert!(!queue.has_queued(), "round {round} leaked events after teardown");
        assert!(queue.take_for(target).is_empty());
    }
}
