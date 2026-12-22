use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_core::SmallBuf;

use super::{
    BackgroundQueue, INLINE_DRAIN, INLINE_OBSERVERS, MAX_PENDING_BACKGROUND_BUILDS,
    OBSERVER_REGISTER_GEN, ObserverSession, ObserverSnapshot, ObserverState, PipelineBuildEvent,
    PresentWorkerTiming, QueuedEvent, SessionVerdict, active_observer_session, classify_session,
    drain_background_pipeline_builds_for, drain_background_present_workers_for, drain_queued,
    is_observer_session_active, push_background_pipeline_build, push_background_present_worker,
    register_observer, snapshot_observer_states, unregister_observer, upgrade_observer_gate,
};
use crate::timing::build_tests::GATE_TEST_LOCK;
use crate::timing::stage::{FrameGate, any_gate_enabled};

const BASE_OBSERVER_ID: u64 = 1_u64 << 60;

struct XorShift64(u64);

impl XorShift64 {
    fn next_usize(&mut self, bound: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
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

fn qev<T>(session: ObserverSession, reg_id: u64, event: T) -> QueuedEvent<T> {
    QueuedEvent { session, reg_id, event }
}

fn build_states(entries: &[(bool, u64, u64, bool)]) -> SmallBuf<ObserverState, INLINE_OBSERVERS> {
    let mut states = SmallBuf::new();
    for (idx, &(reg, reg_id, epoch, enabled)) in entries.iter().enumerate() {
        if reg { states.push(ObserverState { observer_id: 10_u64 + idx as u64, reg_id, epoch, enabled }); }
    }
    states
}

fn ref_active(entries: &[(bool, u64, u64, bool)], s: ObserverSession, reg_id: u64) -> bool {
    entries.iter().enumerate().any(|(idx, &(reg, rid, ep, en))| {
        reg && en && rid == reg_id && 10_u64 + idx as u64 == s.observer_id && ep == s.epoch
    })
}

fn ref_push(ref_vec: &mut Vec<QueuedEvent<u64>>, entry: QueuedEvent<u64>) {
    if ref_vec.len() >= MAX_PENDING_BACKGROUND_BUILDS { ref_vec.remove(0); }
    ref_vec.push(entry);
}

fn ref_partition(ref_vec: &mut Vec<QueuedEvent<u64>>, entries: &[(bool, u64, u64, bool)], target: ObserverSession) -> Vec<u64> {
    let (mut kept, mut out) = (Vec::new(), Vec::new());
    for entry in ref_vec.drain(..) {
        if entry.session == target {
            if ref_active(entries, entry.session, entry.reg_id) { out.push(entry.event); }
        } else if ref_active(entries, entry.session, entry.reg_id) {
            kept.push(entry);
        }
    }
    *ref_vec = kept;
    out
}

#[test]
fn fifo_sizes_eviction_and_small_buf_spill_boundaries() {
    let target = sess(42, 1);
    let mut states = SmallBuf::new();
    states.push(ObserverState { observer_id: 42, reg_id: 1, epoch: 1, enabled: true });
    let counts = [
        0_usize, 1, INLINE_DRAIN - 1, INLINE_DRAIN, INLINE_DRAIN + 1, 64, 200,
        MAX_PENDING_BACKGROUND_BUILDS - 1, MAX_PENDING_BACKGROUND_BUILDS,
        MAX_PENDING_BACKGROUND_BUILDS + 1, MAX_PENDING_BACKGROUND_BUILDS + 64,
    ];
    for n in counts {
        let (mut deque, count) = (VecDeque::new(), AtomicUsize::new(0));
        for i in 0..n { BackgroundQueue::push_locked(&mut deque, &count, qev(target, 1, i as u64)); }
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
            BackgroundQueue::push_locked(&mut builds, &bc, qev(target, 1, build_ev("uber", Some(i as u64))));
            BackgroundQueue::push_locked(&mut workers, &wc, qev(target, 1, worker_ev(i as u64)));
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
    let mut entries = [(true, 1_u64, 1_u64, true); 4];
    let (mut deque, count) = (VecDeque::new(), AtomicUsize::new(0));
    let (mut ref_vec, mut next_val, mut next_reg) = (Vec::new(), 0_u64, 2_u64);

    // Force `VecDeque` head wraparound and eviction across the ring boundary before fuzzing.
    let (s0, s1) = (sess(10, 1), sess(11, 1));
    for round in 0..4 {
        for i in 0..180 {
            let entry = qev(if (i + round) % 3 == 0 { s0 } else { s1 }, 1, next_val);
            BackgroundQueue::push_locked(&mut deque, &count, entry);
            ref_push(&mut ref_vec, entry);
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
        let (reg, rid, ep, en) = entries[slot];
        if op <= 5 {
            let push_ep = if reg && ep > 0 && rng.next_usize(5) == 0 { ep - 1 } else { ep };
            let entry = qev(sess(obs_id, push_ep), rid, next_val);
            BackgroundQueue::push_locked(&mut deque, &count, entry);
            ref_push(&mut ref_vec, entry);
            next_val += 1;
        } else if op == 6 && reg && rng.next_usize(4) == 0 {
            entries[slot] = (true, next_reg, 0, true);
            next_reg += 1;
        } else if op == 6 {
            entries[slot] = (true, rid, ep + 1, !reg || !en);
        } else if op <= 8 {
            let target_ep = if reg && ep > 0 && rng.next_usize(4) == 0 { ep - 1 } else { ep };
            let target = sess(obs_id, target_ep);
            let states = build_states(&entries);
            let drained = BackgroundQueue::partition_locked(&mut deque, &count, &states, target);
            let ref_out = ref_partition(&mut ref_vec, &entries, target);
            assert_eq!(drained.spilled(), ref_out.len() > INLINE_DRAIN);
            assert_eq!(drained.into_iter().collect::<Vec<_>>(), ref_out, "step {step}");
        } else if reg {
            entries[slot] = (false, rid, ep, false);
            deque.retain(|e| e.session.observer_id != obs_id);
            count.store(deque.len(), Ordering::Release);
            ref_vec.retain(|e| e.session.observer_id != obs_id);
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
fn classify_session_handles_active_stale_superseded_and_newer_epochs() {
    let mut states = SmallBuf::new();
    states.push(ObserverState { observer_id: 1, reg_id: 2, epoch: 5, enabled: true });
    states.push(ObserverState { observer_id: 2, reg_id: 3, epoch: 3, enabled: false });
    let (a, st, nw) = (SessionVerdict::Active, SessionVerdict::Stale, SessionVerdict::NewerThanSnapshot);
    let cases = [
        (1, 5, 2, a), (1, 4, 2, st), (1, 6, 2, nw), (1, 5, 1, st), (1, 9, 1, st),
        (2, 3, 3, st), (2, 2, 3, st), (2, 4, 3, nw), (99, 0, 1, st),
    ];
    for (id, ep, rid, expected) in cases {
        assert_eq!(classify_session(&states, sess(id, ep), rid), expected, "id={id} ep={ep} reg={rid}");
    }
}

#[test]
fn generation_bumps_clear_capacity_and_none_enabled_prune() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let queue = BackgroundQueue::<u64>::new();
    let g0 = queue.invalidation_gen.load(Ordering::Acquire);
    queue.clear();
    assert_eq!(queue.invalidation_gen.load(Ordering::Acquire), g0.wrapping_add(1));
    queue.purge_observer(BASE_OBSERVER_ID, None);
    assert_eq!(queue.invalidation_gen.load(Ordering::Acquire), g0.wrapping_add(2));

    let target = sess(BASE_OBSERVER_ID + 1, 0);
    {
        let mut g = queue.items.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..MAX_PENDING_BACKGROUND_BUILDS as u64 { BackgroundQueue::push_locked(&mut g, &queue.count, qev(target, 1, i)); }
        assert!(g.capacity() >= MAX_PENDING_BACKGROUND_BUILDS);
    }
    queue.clear();
    assert!(!queue.has_queued() && queue.items.lock().unwrap_or_else(|e| e.into_inner()).capacity() == 0);
    let (r0, id, gate) = (OBSERVER_REGISTER_GEN.load(Ordering::Acquire), BASE_OBSERVER_ID + 2, FrameGate::new(false));
    register_observer(id, gate.downgrade());
    assert!(OBSERVER_REGISTER_GEN.load(Ordering::Acquire) > r0);
    let (_, held) = upgrade_observer_gate(id).expect("live disabled gate upgrades");
    drop((gate, held));
    assert!(upgrade_observer_gate(id).is_none());
    unregister_observer(id);
    if !any_gate_enabled() {
        assert!(matches!(snapshot_observer_states(), ObserverSnapshot::NoneEnabled));
        BackgroundQueue::push_locked(&mut queue.items.lock().unwrap_or_else(|e| e.into_inner()), &queue.count, qev(target, 1, 7));
        let g_before = queue.invalidation_gen.load(Ordering::Acquire);
        let drained = queue.take_for(target);
        assert!(drained.is_empty() && !drained.spilled() && !queue.has_queued());
        assert_eq!(queue.invalidation_gen.load(Ordering::Acquire), g_before.wrapping_add(1));
        assert_eq!(queue.items.lock().unwrap_or_else(|e| e.into_inner()).capacity(), 0);
    }
}

#[test]
fn stale_push_after_disable_or_reenable_does_not_evict_valid_events() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (id_a, id_b) = (BASE_OBSERVER_ID + 10_001, BASE_OBSERVER_ID + 10_002);
    let (gate_a, gate_b) = (FrameGate::new(true), FrameGate::new(true));
    register_observer(id_a, gate_a.downgrade());
    register_observer(id_b, gate_b.downgrade());
    let session_a = active_observer_session(Some(id_a)).expect("session A");
    let session_b = active_observer_session(Some(id_b)).expect("session B");
    let queue = BackgroundQueue::<u64>::new();

    let inv_gen = queue.invalidation_gen.load(Ordering::Acquire);
    let (reg_a, held_a) = upgrade_observer_gate(id_a).expect("upgrade A");
    let (reg_b, held_b) = upgrade_observer_gate(id_b).expect("upgrade B");

    // Disable A while B remains enabled so neither queue clears and `invalidation_gen` stays flat.
    gate_a.set_enabled(false);
    assert_eq!(queue.invalidation_gen.load(Ordering::Acquire), inv_gen);
    for seq in 0..MAX_PENDING_BACKGROUND_BUILDS as u64 { queue.push(session_b, seq); }
    {
        let mut g = queue.items.lock().unwrap_or_else(|e| e.into_inner());
        let r1 = BackgroundQueue::try_push_locked(&mut g, &queue.count, &queue.invalidation_gen, inv_gen, &held_a, qev(session_a, reg_a, 9_999));
        assert_eq!(r1, None, "disabled gate must drop stale push without eviction");
    }
    gate_a.set_enabled(true);
    {
        let mut g = queue.items.lock().unwrap_or_else(|e| e.into_inner());
        let r2 = BackgroundQueue::try_push_locked(&mut g, &queue.count, &queue.invalidation_gen, inv_gen, &held_a, qev(session_a, reg_a, 9_998));
        assert_eq!(r2, None, "re-enabled gate with older epoch must drop stale push");
    }
    queue.purge_observer(BASE_OBSERVER_ID + 99_999, None);
    {
        let mut g = queue.items.lock().unwrap_or_else(|e| e.into_inner());
        let r3 = BackgroundQueue::try_push_locked(&mut g, &queue.count, &queue.invalidation_gen, inv_gen, &held_b, qev(session_b, reg_b, 8_888));
        assert_eq!(r3, Some(8_888), "stale invalidation_gen must retry without evicting");
    }
    drop((held_a, held_b));
    assert_eq!(queue.take_for(session_b).into_iter().collect::<Vec<_>>(), (0..MAX_PENDING_BACKGROUND_BUILDS as u64).collect::<Vec<_>>());
    assert!(!queue.has_queued());
    unregister_observer(id_a);
    unregister_observer(id_b);
}

#[test]
fn same_id_replacement_purges_old_epoch_without_infinite_retry() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let id = BASE_OBSERVER_ID + 15_001;
    let gate_old = FrameGate::new(true);
    for _ in 0..3 { gate_old.set_enabled(false); gate_old.set_enabled(true); }
    register_observer(id, gate_old.downgrade());
    let old_session = active_observer_session(Some(id)).expect("old session");
    assert!(old_session.epoch >= 5, "expected high epoch before replace, got {}", old_session.epoch);

    let local_q = BackgroundQueue::<u64>::new();
    local_q.push(old_session, 42);
    push_background_pipeline_build(old_session, build_ev("old_ep", Some(1)));

    // Replace with a fresh gate starting at epoch 0 (`old_session.epoch > 0`).
    let gate_new = FrameGate::new(true);
    register_observer(id, gate_new.downgrade());
    let new_session = active_observer_session(Some(id)).expect("new session");
    assert_eq!(new_session.epoch, 0);

    let mut global_seen = Vec::new();
    drain_background_pipeline_builds_for(new_session, |ev| global_seen.push(ev.key));
    drain_background_pipeline_builds_for(old_session, |ev| global_seen.push(ev.key));
    assert!(global_seen.is_empty());
    assert!(local_q.take_for(new_session).is_empty() && !local_q.has_queued());

    // Replacing epoch 0 with a second epoch-0 gate also suppresses stale `reg_id` delivery.
    local_q.push(new_session, 77);
    let gate_third = FrameGate::new(true);
    register_observer(id, gate_third.downgrade());
    let third_session = active_observer_session(Some(id)).expect("third session");
    assert_eq!(third_session.epoch, 0);
    local_q.push(third_session, 88);
    assert_eq!(local_q.take_for(third_session).into_iter().collect::<Vec<_>>(), vec![88]);
    assert!(!local_q.has_queued());
    unregister_observer(id);
}

#[test]
fn delayed_purge_preserves_newer_registration_events() {
    let queue = BackgroundQueue::<u64>::new();
    let (id, other) = (BASE_OBSERVER_ID + 16_001, BASE_OBSERVER_ID + 16_002);
    {
        let mut g = queue.items.lock().unwrap_or_else(|e| e.into_inner());
        BackgroundQueue::push_locked(&mut g, &queue.count, qev(sess(id, 0), 1, 10));
        BackgroundQueue::push_locked(&mut g, &queue.count, qev(sess(id, 0), 2, 20));
        BackgroundQueue::push_locked(&mut g, &queue.count, qev(sess(id, 0), 3, 30));
        BackgroundQueue::push_locked(&mut g, &queue.count, qev(sess(other, 0), 1, 99));
    }
    queue.purge_observer(id, Some(2));
    assert_eq!(queue.count.load(Ordering::Acquire), 3);
    assert_eq!(queue.items.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|e| e.event).collect::<Vec<_>>(), vec![20, 30, 99]);
    queue.purge_observer(id, None);
    assert_eq!(queue.count.load(Ordering::Acquire), 1);
    assert_eq!(queue.items.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|e| e.event).collect::<Vec<_>>(), vec![99]);
}

#[test]
fn snapshot_observer_states_inline_spill_and_disabled_entries() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        assert!(states.len() >= total && states.spilled() == (states.len() > INLINE_OBSERVERS));
        for (id, gate, expected_enabled) in &gates {
            let (enabled, epoch) = gate.state();
            let found = states.iter().find(|s| s.observer_id == *id).copied().expect("present");
            assert!(found.reg_id > 0);
            assert_eq!((found.enabled, found.epoch), (*expected_enabled, epoch));
            assert_eq!(enabled, *expected_enabled);
        }
        for (id, _, _) in &gates { unregister_observer(*id); }
    }
}

#[test]
fn reentrant_drain_allows_push_nested_drain_and_observer_mutations() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (id_a, id_b) = (BASE_OBSERVER_ID + 30_001, BASE_OBSERVER_ID + 30_002);
    let gate_a = FrameGate::new(true);
    register_observer(id_a, gate_a.downgrade());
    let session_a = active_observer_session(Some(id_a)).expect("session A");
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
            let session_b = active_observer_session(Some(id_b)).expect("session B");
            queue.push(session_b, build_ev("reentrant_b", None));
            unregister_observer(id_b);
            queue.purge_observer(id_b, None);
            drain_queued(&queue, session_a, |inner| nested.push(inner.key));
        }
    });
    assert_eq!((outer, nested), (vec!["first", "second"], vec!["reentrant_child"]));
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
fn concurrent_push_drain_and_teardown_no_deadlock_or_leak() {
    use std::sync::atomic::AtomicBool;

    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (id_a, id_b) = (BASE_OBSERVER_ID + 40_001, BASE_OBSERVER_ID + 40_002);
    let (gate_a, gate_b) = (FrameGate::new(true), FrameGate::new(true));
    register_observer(id_a, gate_a.downgrade());
    register_observer(id_b, gate_b.downgrade());
    let session_a = active_observer_session(Some(id_a)).expect("session A");
    let (queue, done) = (BackgroundQueue::<u64>::new(), AtomicBool::new(false));
    let (q, done_ref, gb) = (&queue, &done, &gate_b);
    let seen_a = std::thread::scope(|s| {
        s.spawn(move || { for seq in 0_u64..200 { q.push(session_a, seq); } done_ref.store(true, Ordering::Release); });
        s.spawn(move || { for seq in 0_u64..200 { if let Some(sb) = active_observer_session(Some(id_b)) { q.push(sb, 10_000 + seq); } } });
        s.spawn(move || {
            for step in 0_u64..40 {
                gb.set_enabled(step % 2 == 0);
                let (tid, tg) = (BASE_OBSERVER_ID + 41_000 + step, FrameGate::new(true));
                register_observer(tid, tg.downgrade());
                unregister_observer(tid);
                q.purge_observer(tid, None);
            }
        });
        let consumer = s.spawn(move || {
            let mut seen = Vec::new();
            while !done_ref.load(Ordering::Acquire) { drain_queued(q, session_a, |v| seen.push(v)); std::thread::yield_now(); }
            drain_queued(q, session_a, |v| seen.push(v));
            seen
        });
        consumer.join().expect("consumer thread join")
    });
    assert!(seen_a.len() <= 200 && seen_a.windows(2).all(|p| p[0] < p[1]));
    unregister_observer(id_a);
    unregister_observer(id_b);
    queue.purge_observer(id_a, None);
    queue.purge_observer(id_b, None);
    assert!(!queue.has_queued());
    drop((gate_a, gate_b));

    for round in 0_u64..24 {
        let (id, gate) = (BASE_OBSERVER_ID + 50_000 + round, FrameGate::new(true));
        register_observer(id, gate.downgrade());
        let target = active_observer_session(Some(id)).expect("active observer session");
        std::thread::scope(|s| {
            s.spawn(move || { for seq in 0_u64..32 { q.push(target, seq); } });
            s.spawn(move || { for _ in 0..8 { assert!(q.take_for(target).len() <= 32); } });
            if round % 2 == 0 { drop(gate); unregister_observer(id); queue.purge_observer(id, None); }
            else { unregister_observer(id); queue.purge_observer(id, None); drop(gate); }
        });
        assert!(!queue.has_queued() && queue.take_for(target).is_empty(), "round {round} leaked");
    }
}
