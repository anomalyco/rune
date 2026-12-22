//! Differential oracle and invariant tests for the slot-address-indexed, ordered upload LRU in
//! [`super`].

use std::sync::{Arc, Weak};
use std::time::Duration;

use rune_core::time::Instant;
use rune_image::{GpuImageUploader, GpuResidentSlot, Image};

use super::super::WorkerState;
use super::tests::TestFixture;
use super::{
    PopCandidate, ResidentRecord, SkipSet, TOUCHED_SCRATCH_MAX_CAP, drain_stale_locked,
    pop_next_over_budget_locked, reap_dead_locked, record_resident_locked, restore_record_locked,
    touch_matching_ptrs_locked,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn usize(&mut self, n: usize) -> usize { (self.next() as usize) % n }
    fn u64(&mut self, n: u64) -> u64 { self.next() % n }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefPop {
    Ready(usize, u64, Instant),
    Exhausted,
    UnderBudget,
}

struct RefLru {
    entries: Vec<(usize, u64, Instant)>,
    resident_bytes: u64,
    max_entries: usize,
    max_bytes: u64,
    stable_sort_on_pop: bool,
}

impl RefLru {
    fn new(max_entries: usize, max_bytes: u64, stable_sort_on_pop: bool) -> Self {
        Self { entries: Vec::new(), resident_bytes: 0, max_entries, max_bytes, stable_sort_on_pop }
    }

    fn reap_dead(&mut self, alive: &impl Fn(usize) -> bool) {
        let mut i = 0;
        while i < self.entries.len() {
            if !alive(self.entries[i].0) {
                let dead = self.entries.remove(i);
                self.resident_bytes = self.resident_bytes.saturating_sub(dead.1);
            } else { i += 1; }
        }
    }

    fn touch(&mut self, now: Instant, matches: impl Fn(usize) -> bool, alive: &impl Fn(usize) -> bool) {
        let (mut touched, mut i) = (Vec::new(), 0);
        while i < self.entries.len() {
            let ptr = self.entries[i].0;
            if alive(ptr) && matches(ptr) {
                let mut rec = self.entries.remove(i);
                rec.2 = now;
                touched.push(rec);
            } else { i += 1; }
        }
        self.entries.extend(touched);
    }

    fn restore(&mut self, rec: (usize, u64, Instant), alive: &impl Fn(usize) -> bool) {
        if !alive(rec.0) { return; }
        if let Some(ex) = self.entries.iter_mut().find(|r| r.0 == rec.0) { ex.2 = ex.2.max(rec.2); return; }
        self.resident_bytes = self.resident_bytes.saturating_add(rec.1);
        let pos = self.entries.iter().position(|r| r.2 > rec.2).unwrap_or(self.entries.len());
        self.entries.insert(pos, rec);
    }

    fn record(&mut self, ptr: usize, bytes: u64, now: Instant, alive: &impl Fn(usize) -> bool) {
        self.reap_dead(alive);
        if let Some(pos) = self.entries.iter().position(|r| r.0 == ptr) {
            let old = self.entries.remove(pos);
            self.resident_bytes = self.resident_bytes.saturating_sub(old.1);
        }
        self.entries.push((ptr, bytes, now));
        self.resident_bytes = self.resident_bytes.saturating_add(bytes);
    }

    fn drain_stale(&mut self, keep: &rune_core::HashSet<usize>, now: Instant, min_age: Duration, alive: &impl Fn(usize) -> bool) -> Vec<(usize, u64, Instant)> {
        let (mut out, mut i) = (Vec::new(), 0);
        while i < self.entries.len() {
            let (ptr, _, last_used) = self.entries[i];
            let live = alive(ptr);
            if live && keep.contains(&ptr) { self.entries[i].2 = now; i += 1; continue; }
            if live && now.saturating_duration_since(last_used) < min_age { i += 1; continue; }
            let old = self.entries.remove(i);
            self.resident_bytes = self.resident_bytes.saturating_sub(old.1);
            if live { out.push(old); }
        }
        out
    }

    fn pop_next(&mut self, keep: Option<usize>, skipped: &[usize], alive: &impl Fn(usize) -> bool) -> RefPop {
        self.reap_dead(alive);
        if self.stable_sort_on_pop && (self.entries.len() > self.max_entries || self.resident_bytes > self.max_bytes) {
            self.entries.sort_by_key(|r| r.2);
        }
        if self.entries.len() > self.max_entries || self.resident_bytes > self.max_bytes {
            let mut victim: Option<(usize, Instant)> = None;
            for (i, &(ptr, _, lu)) in self.entries.iter().enumerate() {
                if keep != Some(ptr) && !skipped.contains(&ptr) && victim.is_none_or(|(_, o)| lu < o) { victim = Some((i, lu)); }
            }
            let Some((idx, _)) = victim else { return RefPop::Exhausted };
            let rec = self.entries.remove(idx);
            self.resident_bytes = self.resident_bytes.saturating_sub(rec.1);
            return RefPop::Ready(rec.0, rec.1, rec.2);
        }
        RefPop::UnderBudget
    }
}

fn assert_state_eq(st: &WorkerState, model: &RefLru, require_sorted: bool) {
    assert_eq!((st.resident_bytes, st.lru.len()), (model.resident_bytes, model.entries.len()));
    assert!(st.touched_scratch.is_empty());
    assert!(st.touched_scratch.capacity() <= TOUCHED_SCRATCH_MAX_CAP);
    assert!(!require_sorted || st.lru_sorted);
    assert!(!st.lru_sorted || st.lru.iter().zip(st.lru.iter().skip(1)).all(|(a, b)| a.last_used <= b.last_used));
    for (actual, &(ptr, bytes, last_used)) in st.lru.iter().zip(model.entries.iter()) {
        assert_eq!((actual.slot_ptr, actual.bytes, actual.last_used), (ptr, bytes, last_used));
        assert_eq!(actual.slot_ptr, Weak::as_ptr(&actual.slot).addr());
    }
}

fn run_oracle(device_key: u64, seed: u64, ops: usize, adversarial: bool) {
    const N: usize = 24;
    let mut fx = TestFixture::new(device_key, N, 8, 240);
    let weaks: Vec<Weak<GpuResidentSlot>> = fx.slots.iter().map(Arc::downgrade).collect();
    let ptrs: Vec<usize> = fx.slots.iter().map(|s| Arc::as_ptr(s).addr()).collect();
    let mut opt_slots: Vec<Option<Arc<GpuResidentSlot>>> = fx.slots.drain(..).map(Some).collect();
    let mut opt_images: Vec<Option<Image>> = fx.images.drain(..).map(Some).collect();
    let idx_of = |ptr: usize| ptrs.iter().position(|p| *p == ptr);
    let alive = |ptr: usize| idx_of(ptr).is_some_and(|i| weaks[i].strong_count() > 0);

    let (mut rng, t0, mut tick) = (Rng(seed), rune_core::time::now(), 1_000u64);
    let mut model = RefLru::new(8, 240, adversarial);
    let (mut cursor, mut seen_gen): (usize, Option<u64>) = (0, None);
    let (mut skipped, mut skipped_ptrs) = (SkipSet::default(), Vec::new());
    let (mut keep_id, mut popped_pool): (Option<usize>, Vec<ResidentRecord>) = (None, Vec::new());
    if adversarial {
        // Exercise `u64::MAX -> 0` generation wrap-around right away.
        fx.worker.state.lock().unwrap_or_else(|e| e.into_inner()).lru_front_gen = u64::MAX - 2;
    }

    for _ in 0..ops {
        tick = if adversarial && rng.usize(3) == 0 { tick.saturating_sub(rng.u64(15)) } else { tick.saturating_add(rng.u64(5)) };
        let (now, choice) = (t0 + Duration::from_millis(tick), rng.usize(100));
        if (85..90).contains(&choice) {
            let id = rng.usize(N);
            if opt_slots.iter().filter(|s| s.is_some()).count() > 6 && !skipped_ptrs.contains(&ptrs[id]) {
                opt_images[id] = None;
                opt_slots[id] = None;
            }
            continue;
        }
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        if choice < 25 {
            let (id, bytes) = (rng.usize(N), rng.u64(80));
            if weaks[id].strong_count() > 0 {
                record_resident_locked(&mut st, Weak::clone(&weaks[id]), bytes, now);
                model.record(ptrs[id], bytes, now, &alive);
            }
        } else if choice < 42 {
            let mut mask = 0u32;
            for _ in 0..rng.usize(20) { mask |= 1u32 << rng.usize(N); }
            let pred = |ptr: usize| idx_of(ptr).is_some_and(|i| (mask & (1u32 << i)) != 0);
            touch_matching_ptrs_locked(&mut st, now, pred);
            model.touch(now, pred, &alive);
        } else if choice < 52 {
            (cursor, seen_gen, skipped) = (0, None, SkipSet::default());
            skipped_ptrs.clear();
            for _ in 0..rng.usize(20) {
                let id = rng.usize(N);
                if let Some(arc) = &opt_slots[id] {
                    skipped.push(Arc::clone(arc));
                    if !skipped_ptrs.contains(&ptrs[id]) { skipped_ptrs.push(ptrs[id]); }
                }
            }
            keep_id = (rng.usize(2) == 0).then(|| rng.usize(N));
        } else if choice < 76 {
            if seen_gen != Some(st.lru_front_gen) { cursor = 0; }
            let cand = pop_next_over_budget_locked(&mut st, keep_id.map(|i| &weaks[i]), &skipped, &mut cursor);
            seen_gen = Some(st.lru_front_gen);
            let (got, rec_opt, arc_opt) = match cand {
                PopCandidate::Ready(rec, arc) => {
                    assert_eq!(rec.slot_ptr, Arc::as_ptr(&arc).addr());
                    (RefPop::Ready(rec.slot_ptr, rec.bytes, rec.last_used), Some(rec), Some(arc))
                }
                PopCandidate::Exhausted => (RefPop::Exhausted, None, None),
                PopCandidate::UnderBudget => (RefPop::UnderBudget, None, None),
            };
            assert_eq!(got, model.pop_next(keep_id.map(|i| ptrs[i]), &skipped_ptrs, &alive));
            if let (Some(rec), Some(arc)) = (rec_opt, arc_opt) {
                let key = (rec.slot_ptr, rec.bytes, rec.last_used);
                if rng.usize(2) == 0 {
                    restore_record_locked(&mut st, rec);
                    model.restore(key, &alive);
                    if !skipped_ptrs.contains(&key.0) { skipped_ptrs.push(key.0); }
                    skipped.push(arc);
                } else if popped_pool.len() < 8 {
                    if !adversarial { popped_pool.retain(|p| p.slot_ptr != key.0); }
                    popped_pool.push(rec);
                }
            }
        } else if choice < 85 && !popped_pool.is_empty() {
            let mut rec = popped_pool.swap_remove(rng.usize(popped_pool.len()));
            // Only `evict_stale_for_device_cold` overwrites `last_used = now` before restoring.
            if adversarial && rng.usize(3) == 0 { rec.last_used = now; }
            let key = (rec.slot_ptr, rec.bytes, rec.last_used);
            restore_record_locked(&mut st, rec);
            model.restore(key, &alive);
        } else if choice < 95 && adversarial {
            let mut keep = rune_core::HashSet::default();
            for _ in 0..rng.usize(10) { keep.insert(ptrs[rng.usize(N)]); }
            let min_age = Duration::from_millis(rng.u64(20));
            let got: Vec<(usize, u64, Instant)> = drain_stale_locked(&mut st, &keep, now, min_age)
                .into_iter()
                .map(|(r, _)| (r.slot_ptr, r.bytes, r.last_used))
                .collect();
            assert_eq!(got, model.drain_stale(&keep, now, min_age, &alive));
        } else {
            let (me, mb) = (rng.usize(N + 1), rng.u64(360));
            (st.max_entries, st.max_bytes) = (me, mb);
            (model.max_entries, model.max_bytes) = (me, mb);
            if rng.usize(2) == 0 && !skipped_ptrs.is_empty() {
                let drop_ptr = skipped_ptrs.swap_remove(rng.usize(skipped_ptrs.len()));
                assert_eq!(skipped.retain_where(|s| Arc::as_ptr(s).addr() != drop_ptr), 1);
                (seen_gen, cursor) = (None, 0);
            }
        }
        assert_state_eq(&st, &model, !adversarial);
    }
}

#[test]
fn differential_oracle_monotonic_matches_unmodified_linear_scan() { run_oracle(0x00fe_eda2_0001, 0x9e37_79b9_7f4a_7c15, 600, false); }

#[test]
fn differential_oracle_adversarial_interleavings_and_stale() { run_oracle(0x00fe_eda2_0002, 0xd1b5_4a32_d192_ed03, 600, true); }

#[test]
fn unsorted_heavy_tie_drain_preserves_exact_fifo_order() {
    let fx = TestFixture::new(0x00fe_eda2_0003, 8, 0, 0);
    let (t0, offsets) = (rune_core::time::now(), [2u64, 0, 1, 0, 2, 0, 1, 0]);
    let mut skipped = SkipSet::default();
    skipped.push(Arc::clone(&fx.slots[3]));
    let keep = Arc::downgrade(&fx.slots[5]);
    let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
    st.lru.push_back(ResidentRecord::new(Weak::new(), 99, t0));
    for (i, &off) in offsets.iter().enumerate() {
        st.lru.push_back(ResidentRecord::new(Arc::downgrade(&fx.slots[i]), 10, t0 + Duration::from_secs(off)));
    }
    st.lru.push_back(ResidentRecord::new(Weak::new(), 77, t0));
    (st.resident_bytes, st.lru_sorted) = (99 + 80 + 77, false);
    reap_dead_locked(&mut st);
    assert_eq!(st.resident_bytes, 80);

    let (mut cursor, mut evicted) = (0usize, Vec::new());
    while let PopCandidate::Ready(_, arc) = pop_next_over_budget_locked(&mut st, Some(&keep), &skipped, &mut cursor) {
        evicted.push(fx.slots.iter().position(|s| Arc::ptr_eq(s, &arc)).expect("known slot"));
    }
    // Ties break FIFO: t0 -> [1, 7] (3 skipped, 5 kept), t1 -> [2, 6], t2 -> [0, 4].
    assert_eq!(evicted, vec![1, 7, 2, 6, 0, 4]);
    assert!(matches!(pop_next_over_budget_locked(&mut st, Some(&keep), &skipped, &mut cursor), PopCandidate::Exhausted));
}

#[test]
fn cursor_resets_on_restore_ahead_and_in_place_bump_unsorts() {
    let fx = TestFixture::new(0x00fe_eda2_0004, 4, 8, 50);
    let t0 = rune_core::time::now();
    let mut skipped = SkipSet::default();
    skipped.push(Arc::clone(&fx.slots[0]));
    skipped.push(Arc::clone(&fx.slots[1]));
    let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
    for i in 0..4usize {
        record_resident_locked(&mut st, Arc::downgrade(&fx.slots[i]), 50, t0 + Duration::from_secs(i as u64));
    }
    let mut cursor = 0usize;
    let PopCandidate::Ready(mut rec2, _) = pop_next_over_budget_locked(&mut st, None, &skipped, &mut cursor) else { panic!("expected slot 2"); };
    let gen_after_pop = st.lru_front_gen;
    assert_eq!(cursor, 2);

    // Restoring between slot 0 and slot 1 inserts ahead of `cursor` and bumps `lru_front_gen`.
    rec2.last_used = t0 + Duration::from_millis(500);
    restore_record_locked(&mut st, rec2);
    assert_ne!(st.lru_front_gen, gen_after_pop);
    assert!(st.lru_sorted);
    cursor = 0;
    let PopCandidate::Ready(_, arc_next) = pop_next_over_budget_locked(&mut st, None, &skipped, &mut cursor) else { panic!("expected slot 2"); };
    assert!(Arc::ptr_eq(&arc_next, &fx.slots[2]));

    restore_record_locked(&mut st, ResidentRecord::new(Arc::downgrade(&fx.slots[1]), 50, t0 + Duration::from_secs(10)));
    assert!(!st.lru_sorted);
    let mut skip0 = SkipSet::default();
    skip0.push(Arc::clone(&fx.slots[0]));
    let PopCandidate::Ready(_, arc_oldest) = pop_next_over_budget_locked(&mut st, None, &skip0, &mut cursor) else { panic!("expected slot 3"); };
    assert!(Arc::ptr_eq(&arc_oldest, &fx.slots[3]) && st.lru_sorted);

    // Dead entry is ignored by `touch_matching_ptrs_locked` even when the predicate matches its addr.
    let dead_weak: Weak<GpuResidentSlot> = Weak::new();
    let dead_ptr = Weak::as_ptr(&dead_weak).addr();
    st.lru.push_front(ResidentRecord::new(dead_weak, 25, t0));
    st.resident_bytes += 25;
    touch_matching_ptrs_locked(&mut st, t0 + Duration::from_secs(20), |p| p == dead_ptr);
    assert_eq!(st.lru.front().map(|r| (r.slot_ptr, r.last_used)), Some((dead_ptr, t0)));
    reap_dead_locked(&mut st);
    assert_eq!((st.resident_bytes, st.lru.len()), (100, 2));
}

#[test]
fn scratch_reuse_cap_unpin_tiers_and_stale_evict() {
    let fx = TestFixture::new(0x00fe_eda2_0005, 20, 20, 10_000);
    let t0 = rune_core::time::now();
    let mut skip = SkipSet::default();
    for slot in &fx.slots {
        skip.push(Arc::clone(slot));
        assert!(skip.contains_ptr(Arc::as_ptr(slot).addr()));
    }
    let dropped_ptr = Arc::as_ptr(&fx.slots[19]).addr();
    assert_eq!(skip.retain_where(|s| Arc::as_ptr(s).addr() != dropped_ptr), 1);
    assert!(!skip.contains_ptr(dropped_ptr) && skip.contains_ptr(Arc::as_ptr(&fx.slots[0]).addr()));

    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        for slot in &fx.slots {
            record_resident_locked(&mut st, Arc::downgrade(slot), 100, t0);
        }
        let (p0, p1) = (Arc::as_ptr(&fx.slots[0]).addr(), Arc::as_ptr(&fx.slots[1]).addr());
        touch_matching_ptrs_locked(&mut st, t0 + Duration::from_secs(1), |p| p == p0 || p == p1);
        let (cap1, ptr1) = (st.touched_scratch.capacity(), st.touched_scratch.as_ptr().addr());
        assert!(st.touched_scratch.is_empty() && cap1 >= 2);

        touch_matching_ptrs_locked(&mut st, t0 + Duration::from_secs(2), |p| p == p0);
        let cap2 = st.touched_scratch.capacity();
        assert!(st.touched_scratch.is_empty() && cap2 == cap1 && st.touched_scratch.as_ptr().addr() == ptr1);

        st.touched_scratch.reserve(1024);
        assert!(st.touched_scratch.capacity() > TOUCHED_SCRATCH_MAX_CAP);
        touch_matching_ptrs_locked(&mut st, t0 + Duration::from_secs(3), |p| p == p1);
        assert!(st.touched_scratch.is_empty() && st.touched_scratch.capacity() <= TOUCHED_SCRATCH_MAX_CAP);
    }

    let uploader: &dyn GpuImageUploader = &*fx.worker;
    uploader.on_slots_unpinned(&[]);
    uploader.on_slots_unpinned(&fx.slots[..16]);
    uploader.on_slots_unpinned(&fx.slots[..18]);
    assert_eq!(fx.resident_bytes_and_len(), (2000, 20));

    fx.slots[19].pin_for_device(fx.device_key);
    let mut keep = rune_core::HashSet::default();
    keep.insert(Arc::as_ptr(&fx.slots[0]).addr());
    let later = rune_core::time::now() + Duration::from_secs(600);
    assert!(super::super::evict_stale_for_device(fx.device_key, &keep, later, Duration::from_secs(10)));
    assert!(fx.images[0].is_resident_on(fx.device_key) && fx.images[19].is_resident_on(fx.device_key));
    assert!(!fx.images[18].is_resident_on(fx.device_key));
    assert_eq!(fx.resident_bytes_and_len(), (200, 2));

    super::super::evict_all_resident(fx.device_key);
    let st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
    assert!(st.lru.is_empty() && st.resident_bytes == 0 && st.lru_sorted && st.touched_scratch.is_empty());
    assert_eq!(st.touched_scratch.capacity(), 0);
}

#[test]
fn concurrent_drop_between_eviction_pops_avoids_excess_live_eviction() {
    let mut fx = TestFixture::new(0x00fe_eda2_0006, 3, 8, 100);
    let (img_c, slot_c) = (fx.images.pop().expect("img c"), fx.slots.pop().expect("slot c"));
    let t0 = rune_core::time::now();
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        record_resident_locked(&mut st, Arc::downgrade(&fx.slots[0]), 100, t0);
        record_resident_locked(&mut st, Arc::downgrade(&fx.slots[1]), 100, t0 + Duration::from_secs(1));
        record_resident_locked(&mut st, Arc::downgrade(&slot_c), 100, t0 + Duration::from_secs(2));
        let gen_before = st.lru_front_gen;
        assert!(!reap_dead_locked(&mut st));
        assert_eq!(st.lru_front_gen, gen_before);
    }
    let (mut cursor, skipped) = (0usize, SkipSet::default());
    let (PopCandidate::Ready(rec_a, arc_a), gen_after_a) = ({
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        let cand = pop_next_over_budget_locked(&mut st, None, &skipped, &mut cursor);
        (cand, st.lru_front_gen)
    }) else {
        panic!("expected slot A");
    };
    assert!(fx.worker.commit_eviction_candidate(rec_a, arc_a));
    assert!(!fx.images[0].is_resident_on(fx.device_key));

    // Drop C while unlocked; next pop must reap C without a manual reset and keep B resident.
    let weak_c = Arc::downgrade(&slot_c);
    drop((slot_c, img_c));
    assert_eq!(weak_c.strong_count(), 0);
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(pop_next_over_budget_locked(&mut st, None, &skipped, &mut cursor), PopCandidate::UnderBudget));
        assert_ne!(st.lru_front_gen, gen_after_a);
        assert_eq!((st.resident_bytes, st.lru.len(), cursor), (100, 1, 0));
    }
    assert!(fx.images[1].is_resident_on(fx.device_key));
}
