use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::{GrowthSpec, Selector, Tracked, col, el, memo, region, region_with};

use super::derived_tests::scope;
use super::*;

#[test]
fn region_and_nested_outer_region_stay_on_single_lookup_fast_path_for_clean_selectors() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let src = Rc::new(Tracked::new(Cell::new(10u32)));
    let mut unrelated = Tracked::new(0u32);
    let s = Rc::clone(&src);
    let leaf = Selector::computed_named("leaf", move || s.get() / 2);
    let l = leaf.clone();
    let mid = Selector::computed_named("mid", move || *l.read() + 1);

    let run = |cache: MemoCache| {
        let guard = scope(cache);
        let built = region("outer-fast", || {
            let inner = region("inner-fast", || el().w(*mid.read() as f32));
            el().child(inner)
        });
        (guard.finish().0, built)
    };

    let (mut cache, _) = run(MemoCache::default());
    assert_eq!(cache.builds, 2);
    assert_eq!(cache.dep_pull_validations, 0);

    // Same-epoch steady-state hits stay on single-lookup fast path (no pull fallback).
    for _ in 0..5 {
        let (next, _) = run(cache);
        cache = next;
    }
    assert_eq!(cache.builds, 2);
    assert_eq!(
        cache.dep_pull_validations, 0,
        "same-epoch hits must stay inline"
    );

    // Unrelated Tracked writes bump WRITE_EPOCH: chained Selector -> Selector -> Tracked still
    // validates completely inline with zero pull-validation fallbacks.
    for i in 1..=5 {
        *unrelated = i;
        let (next, _) = run(cache);
        cache = next;
    }
    assert_eq!(cache.builds, 2);
    assert_eq!(
        cache.dep_pull_validations, 0,
        "unrelated writes must validate selectors inline"
    );
    assert_eq!(leaf.evaluations(), 1);
    assert_eq!(mid.evaluations(), 1);

    // Pre-revalidated change that advances revision misses inline in a single lookup.
    src.set(20);
    Tracked::touch(&src);
    assert!(mid.revalidate());
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(
        cache.builds, 4,
        "advanced output rev invalidates outer and inner regions"
    );
    assert_eq!(
        cache.dep_pull_validations, 0,
        "already-advanced rev misses inline"
    );
    assert!(!region_warnings().iter().any(|w| w.contains("-fast")));
}

#[test]
fn equal_cutoff_pull_validation_skips_nested_outer_and_inner_and_refreshes_edges() {
    let flag = Rc::new(Tracked::new(Cell::new(true)));
    let left = Rc::new(Tracked::new(Cell::new(10u32)));
    let right = Rc::new(Tracked::new(Cell::new(10u32)));
    let (f, l, r) = (Rc::clone(&flag), Rc::clone(&left), Rc::clone(&right));
    let sel = Selector::computed_named("branch", move || if f.get() { l.get() } else { r.get() });

    let run = |cache: MemoCache| {
        let guard = scope(cache);
        let built = region("outer-cutoff", || {
            let inner = region_with("inner-cutoff", 1u32, || el().w(*sel.read() as f32));
            el().child(inner)
        });
        (guard.finish().0, built)
    };

    let (mut cache, _) = run(MemoCache::default());
    assert_eq!(cache.builds, 2);
    assert_eq!(cache.dep_pull_validations, 0);

    // Flip branch with equal output: one pull validation on outer, equal cutoff skips both builds.
    flag.set(false);
    Tracked::touch(&flag);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(
        cache.builds, 2,
        "equal output cuts off both outer and inner rebuilds"
    );
    assert_eq!(cache.dep_pull_validations, 1);
    assert_eq!(sel.evaluations(), 2);
    assert_eq!(sel.cutoffs(), 1);

    // Obsolete `left` branch mutates: inline validation proves `{flag, right}` hold with 0 pulls.
    left.set(999);
    Tracked::touch(&left);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 2);
    assert_eq!(
        cache.dep_pull_validations, 1,
        "dropped branch stays on inline fast path"
    );

    // Active `right` branch mutates to unequal value: pull detects new rev and rebuilds both.
    right.set(42);
    Tracked::touch(&right);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 4);
    assert_eq!(sel.revision(), 2);
}

#[test]
fn inline_check_clears_and_drops_miss_without_pull_fallback() {
    let src = Rc::new(Tracked::new(Cell::new(5u32)));
    let s = Rc::clone(&src);
    let mut sel = Some(Selector::computed(move || s.get()));

    let guard = scope(MemoCache::default());
    region("clear-drop", || {
        el().w(*sel.as_ref().unwrap().read() as f32)
    });
    let mut cache = guard.finish().0;
    assert_eq!(cache.builds, 1);

    // Clear evicts cached value -> inline check sees Empty -> misses without pull fallback.
    sel.as_ref().unwrap().clear();
    let guard = scope(cache);
    region("clear-drop", || {
        el().w(*sel.as_ref().unwrap().read() as f32)
    });
    cache = guard.finish().0;
    assert_eq!(cache.builds, 2);
    assert_eq!(cache.dep_pull_validations, 0);

    // Dropping the selector -> inline check sees dead Weak -> misses without pull fallback.
    drop(sel.take());
    let guard = scope(cache);
    region("clear-drop", || el().w(99.0));
    cache = guard.finish().0;
    assert_eq!(cache.builds, 3);
    assert_eq!(cache.dep_pull_validations, 0);
}

#[test]
fn inline_check_preserves_short_circuit_guard_order() {
    let items = Rc::new(Tracked::new(RefCell::new(vec![7u32])));
    let idx = Rc::new(Tracked::new(Cell::new(0usize)));

    // Allocate `item` BEFORE `valid` so `item.id() < valid.id()`.
    let (it_item, idx_item) = (Rc::clone(&items), Rc::clone(&idx));
    let item = Selector::computed_named("guard-item", move || it_item.borrow()[idx_item.get()]);
    let (it_valid, idx_valid) = (Rc::clone(&items), Rc::clone(&idx));
    let valid = Selector::computed_named("guard-valid", move || {
        idx_valid.get() < it_valid.borrow().len()
    });
    assert!(item.id() < valid.id());

    let run = |cache: MemoCache| {
        let guard = scope(cache);
        region("guard-order", || {
            if *valid.read() {
                el().w(*item.read() as f32)
            } else {
                el().w(0.0)
            }
        });
        guard.finish().0
    };

    let mut cache = run(MemoCache::default());
    assert_eq!(cache.builds, 1);
    assert_eq!(item.evaluations(), 1);

    // Moving index out of bounds must stop at `valid` and never pull `item` (no OOB panic).
    idx.set(1);
    Tracked::touch(&idx);
    cache = run(cache);
    assert_eq!(cache.builds, 2);
    assert_eq!(item.evaluations(), 1);
}

#[test]
fn overflow_dep_scratch_pool_handles_more_than_inline_cap_and_rest_trims() {
    let triggers: Vec<_> = (0..12)
        .map(|i| Rc::new(Tracked::new(Cell::new(i * 2u32))))
        .collect();
    let selectors: Vec<_> = triggers
        .iter()
        .map(|t| {
            let t = Rc::clone(t);
            Selector::computed(move || t.get() / 2)
        })
        .collect();

    let run = |cache: MemoCache| {
        let guard = scope(cache);
        region("many-deps", || {
            let sum: u32 = selectors.iter().map(|s| *s.read()).sum();
            el().w(sum as f32)
        });
        guard.finish().0
    };

    let mut cache = run(MemoCache::default());
    assert_eq!(cache.builds, 1);

    // Force several equal-cutoff pull validations with 12 deps (> INLINE_DEP_CAP = 8).
    for round in 0..4 {
        let t = &triggers[round];
        t.set((round as u32) * 2 + 1); // same quotient -> early cutoff
        Tracked::touch(t);
        cache = run(cache);
        assert_eq!(cache.builds, 1);
    }
    assert_eq!(cache.dep_pull_validations, 4);

    // Rest trims the thread-local pool cleanly and subsequent unequal change still invalidates.
    cache.rest();
    triggers[11].set(100);
    Tracked::touch(&triggers[11]);
    cache = run(cache);
    assert_eq!(cache.builds, 2);
}

#[test]
fn selector_reentry_panic_and_cycle_during_memo_validation_leave_scopes_intact() {
    // 1. Re-entrancy: selector reads `memo::layout` and enters a nested `memo` during validation.
    let tick = Rc::new(Tracked::new(Cell::new(0u32)));
    let t = Rc::clone(&tick);
    let reentrant = Selector::computed_named("reentrant-memo", move || {
        let _ = crate::memo::layout("probe");
        let _ = memo("side-memo", t.get(), el);
        t.get() / 2
    });

    let guard = scope(MemoCache::default());
    region("reentrant-owner", || el().w(*reentrant.read() as f32));
    let mut cache = guard.finish().0;
    assert_eq!(cache.builds, 2);

    tick.set(1); // equal cutoff while re-entering SCOPES
    Tracked::touch(&tick);
    let guard = scope(cache);
    region("reentrant-owner", || el().w(*reentrant.read() as f32));
    cache = guard.finish().0;
    assert_eq!(
        cache.builds, 3,
        "side-memo rebuilt while reentrant-owner hit via equal cutoff"
    );

    // 2. Panic inside selector compute during memo validation restores SCOPES and prior entry.
    let mode = Rc::new(Tracked::new(Cell::new(0u32)));
    let m = Rc::clone(&mode);
    let flaky = Selector::computed_named("flaky", move || {
        if m.get() == 1 {
            panic!("selector boom");
        }
        m.get() * 10
    });
    let guard = scope(cache);
    region("flaky-owner", || el().w(*flaky.read() as f32));
    cache = guard.finish().0;
    let builds_before = cache.builds;

    mode.set(1);
    Tracked::touch(&mode);
    let guard = scope(cache);
    let err = catch_unwind(AssertUnwindSafe(|| {
        region("flaky-owner", || el().w(*flaky.read() as f32))
    }));
    assert!(err.is_err());
    // Scope itself must remain unborrowed and usable right after catching the unwind.
    let _ = region("after-panic-sibling", || el().w(1.0));
    cache = guard.finish().0;
    assert_eq!(cache.builds, builds_before + 1);
    assert_eq!(*flaky.peek().expect("prior selector value preserved"), 0);

    mode.set(2);
    Tracked::touch(&mode);
    let guard = scope(cache);
    region("flaky-owner", || el().w(*flaky.read() as f32));
    cache = guard.finish().0;
    assert_eq!(*flaky.peek().expect("recovered value"), 20);

    // 3. Dynamic cycle detected during memo validation (no RefCell BorrowMutError on SCOPES).
    let loop_on = Rc::new(Tracked::new(Cell::new(false)));
    let slot_b: Rc<RefCell<Option<Selector<u32>>>> = Rc::new(RefCell::new(None));
    let (lf, sb) = (Rc::clone(&loop_on), Rc::clone(&slot_b));
    let cyc_a = Selector::computed_named("memo-cyc-a", move || {
        if lf.get() {
            *sb.borrow().as_ref().unwrap().read() + 1
        } else {
            5
        }
    });
    let ca = cyc_a.clone();
    let cyc_b = Selector::computed_named("memo-cyc-b", move || *ca.read() + 1);
    *slot_b.borrow_mut() = Some(cyc_b);

    let guard = scope(cache);
    region("cycle-owner", || el().w(*cyc_a.read() as f32));
    cache = guard.finish().0;

    loop_on.set(true);
    Tracked::touch(&loop_on);
    let guard = scope(cache);
    let err = catch_unwind(AssertUnwindSafe(|| {
        let _ = region("cycle-owner", || el().w(*cyc_a.read() as f32));
    }))
    .unwrap_err();
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(msg.contains("Selector cycle detected"), "got: {msg}");
    cache = guard.finish().0;

    loop_on.set(false);
    Tracked::touch(&loop_on);
    let guard = scope(cache);
    region("cycle-owner", || el().w(*cyc_a.read() as f32));
    let _ = guard.finish().0;
    *slot_b.borrow_mut() = None;
}

#[test]
fn cached_and_deferred_reads_use_inline_fast_path_and_cutoff() {
    let src = Rc::new(Tracked::new(Cell::new(4u32)));
    let mut unrelated = Tracked::new(0u32);
    let s = Rc::clone(&src);
    let bucket = Selector::computed(move || s.get() / 2);

    // Pure `cached` enclosing a `region` reading `Selector`.
    let digest = super::digest(&"cached-sel");
    let run_cached = |cache: MemoCache| {
        let guard = scope(cache);
        let built = super::cached(digest, || {
            region("under-cached", || el().w(*bucket.read() as f32))
        });
        (guard.finish().0, built)
    };
    let (mut cache, _) = run_cached(MemoCache::default());
    assert_eq!(cache.builds, 2);
    *unrelated = 1;
    cache = run_cached(cache).0;
    assert_eq!(cache.builds, 2);
    assert_eq!(
        cache.dep_pull_validations, 0,
        "cached hits validate selector inline"
    );
    src.set(5); // same quotient 2 -> early cutoff
    Tracked::touch(&src);
    cache = run_cached(cache).0;
    assert_eq!(cache.builds, 2);
    assert_eq!(cache.dep_pull_validations, 1);
    src.set(6); // new quotient 3 -> rebuild
    Tracked::touch(&src);
    cache = run_cached(cache).0;
    assert_eq!(cache.builds, 4);

    // Deferred virtual-row reads containing a `Selector`.
    let guard = scope(cache);
    let mut tree = region("deferred-sel", || {
        col().growth(GrowthSpec::default()).virtual_rows(
            1,
            20.0,
            |_: &Selector<u32>, _| "r0".into(),
            |sel: &Selector<u32>, _| el().w(*sel.read() as f32).h(20.0),
        )
    });
    cache = guard.finish().0;
    tree.expand_memo();
    tree.cold
        .virtual_rows
        .as_ref()
        .unwrap()
        .build_row(crate::states::StatesRef::one(&bucket), 0);
    assert!(cache.entries["deferred-sel"].reads.hold());
    *unrelated = 2;
    assert!(cache.entries["deferred-sel"].reads.hold());
    let pulls_before = cache.dep_pull_validations;
    let guard = scope(cache);
    region("deferred-sel", col);
    cache = guard.finish().0;
    assert_eq!(
        cache.dep_pull_validations, pulls_before,
        "deferred selector validates inline"
    );
    src.set(7); // same quotient 3 -> cutoff via Reads::hold()
    Tracked::touch(&src);
    assert!(cache.entries["deferred-sel"].reads.hold());
    src.set(8); // new quotient 4 -> invalidates
    Tracked::touch(&src);
    assert!(!cache.entries["deferred-sel"].reads.hold());
}

#[test]
fn adhoc_selector_inline_miss_and_pre_revalidated_region_cutoff() {
    let mut input = Tracked::new(2u32);
    let mut unrelated = Tracked::new(0u32);
    let parity = Selector::<bool>::new();

    let run = |cache: MemoCache, input: &Tracked<u32>| {
        let guard = scope(cache);
        region("adhoc-cutoff", || {
            let even = parity.get_eq(|| (**input).is_multiple_of(2));
            el().w(if *even { 10.0 } else { 20.0 })
        });
        guard.finish().0
    };

    let mut cache = run(MemoCache::default(), &input);
    assert_eq!(cache.builds, 1);

    // Unrelated write validates ad-hoc selector inline (0 pulls, 0 rebuilds).
    *unrelated = 1;
    cache = run(cache, &input);
    assert_eq!(cache.builds, 1);
    assert_eq!(cache.dep_pull_validations, 0);

    // Pre-revalidated equal output cuts off the region on the inline fast path!
    *input = 4;
    let _ = parity.get_eq(|| (*input).is_multiple_of(2));
    cache = run(cache, &input);
    assert_eq!(
        cache.builds, 1,
        "pre-revalidated equal ad-hoc output skips region rebuild"
    );
    assert_eq!(cache.dep_pull_validations, 0);

    // Un-revalidated input mutation misses inline immediately (no pull fallback needed for AdHoc).
    *input = 6;
    cache = run(cache, &input);
    assert_eq!(
        cache.builds, 2,
        "un-revalidated ad-hoc change conservatively rebuilds region"
    );
    assert_eq!(
        cache.dep_pull_validations, 0,
        "dirty ad-hoc selector misses inline in one lookup"
    );
}

#[test]
fn deep_diamond_selector_validates_inline_in_linear_work() {
    const DEPTH: usize = 24;
    let source = Rc::new(Tracked::new(Cell::new(2i32)));
    let mut unrelated = Tracked::new(0u32);
    let s = Rc::clone(&source);
    let root = Selector::computed(move || s.get() / 2);
    let mut left = root.clone();
    let mut right = root.clone();
    let mut all = vec![root.clone()];
    for _ in 0..DEPTH {
        let (pl, pr) = (left.clone(), right.clone());
        let nl = Selector::computed(move || (*pl.read()).wrapping_add(*pr.read()));
        let (pl2, pr2) = (left.clone(), right.clone());
        let nr = Selector::computed(move || (*pl2.read()).wrapping_add(*pr2.read()));
        all.push(nl.clone());
        all.push(nr.clone());
        left = nl;
        right = nr;
    }
    let leaf = Selector::computed(move || (*left.read()).wrapping_add(*right.read()));

    let run = |cache: MemoCache| {
        let guard = scope(cache);
        region("diamond-inline", || el().w((*leaf.read() & 0xff) as f32));
        guard.finish().0
    };

    let mut cache = run(MemoCache::default());
    assert_eq!(cache.builds, 1);
    let base: Vec<u64> = all.iter().map(Selector::validations).collect();
    let drops_before = crate::tracked::current_mutation_epoch().1;
    *unrelated = 1;
    cache = run(cache);
    let drop_bumps = crate::tracked::current_mutation_epoch()
        .1
        .saturating_sub(drops_before);
    assert_eq!(cache.builds, 1);
    assert_eq!(
        cache.dep_pull_validations, 0,
        "24-layer diamond validates completely inline"
    );
    for (node, prev) in all.iter().zip(&base) {
        let delta = node.validations() - prev;
        assert!(
            (1..=1 + drop_bumps).contains(&delta),
            "each node verified O(1) times per epoch, got {delta} (drop_bumps={drop_bumps})"
        );
    }
}
#[test]
fn region_invalidates_on_inner_adhoc_key_switch_without_tracked_writes() {
    let inner = Selector::<u32>::new();
    let i_comp = inner.clone();
    let outer_sel = Selector::computed(move || *i_comp.get_or_compute_eq("k1", || 10));

    let run = |cache: MemoCache| {
        let guard = scope(cache);
        region("key-switch-region", || {
            let v = *inner.get_or_compute_eq("k1", || 10);
            let o = *outer_sel.read();
            el().w((v + o) as f32)
        });
        guard.finish().0
    };

    let mut cache = run(MemoCache::default());
    assert_eq!(cache.builds, 1);

    // Equal-value key switch with zero Tracked writes must invalidate both `region` and `outer_sel`.
    let _ = inner.get_or_compute_eq("k2", || 10);
    assert!(outer_sel.is_dirty());
    cache = run(cache);
    assert_eq!(
        cache.builds, 2,
        "equal-value key switch must rebuild observing region"
    );

    // Unequal-value key switch with zero Tracked writes must also rebuild observing region.
    let _ = inner.get_or_compute("k3", || 99);
    assert!(outer_sel.is_dirty());
    cache = run(cache);
    assert_eq!(
        cache.builds, 3,
        "unequal-value key switch must rebuild observing region"
    );

    // Indirect path: `region` observes ONLY `outer`, which observes `inner` (no `is_dirty()`
    // pre-check, zero `Tracked` writes).
    let mode = Rc::new(Cell::new("k1"));
    let (i_ind, m_ind) = (inner.clone(), Rc::clone(&mode));
    let indirect = Selector::computed(move || {
        let k = m_ind.get();
        *i_ind.get_or_compute(k, || if k == "k1" { 10 } else { 99 })
    });
    let run_ind = |cache: MemoCache| {
        let guard = scope(cache);
        region("key-switch-indirect", || el().w(*indirect.read() as f32));
        guard.finish().0
    };
    cache = run_ind(cache);
    let before_ind = cache.builds;
    mode.set("k3");
    let _ = inner.get_or_compute("k3", || 99);
    cache = run_ind(cache);
    assert_eq!(
        cache.builds,
        before_ind + 1,
        "indirect region -> outer selector must invalidate on inner ad-hoc key switch"
    );
}
