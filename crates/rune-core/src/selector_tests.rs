use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::{Selector, Tracked, tracked_reads};

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        String::new()
    }
}

#[test]
fn computed_selector_early_cutoff_and_dynamic_edge_refresh_on_equal_branch() {
    let flag = Rc::new(Tracked::new(Cell::new(true)));
    let left = Rc::new(Tracked::new(Cell::new(10i32)));
    let right = Rc::new(Tracked::new(Cell::new(10i32)));

    let f = Rc::clone(&flag);
    let l = Rc::clone(&left);
    let r = Rc::clone(&right);
    let branch = Selector::computed_named("branch", move || {
        if f.get() { l.get() } else { r.get() }
    });

    let b = branch.clone();
    let downstream = Selector::computed_named("downstream", move || *b.read() * 10);

    let (first, outer_reads) = tracked_reads(|| downstream.read());
    assert_eq!(*first, 100);
    assert_eq!(branch.revision(), 1);
    assert_eq!(branch.evaluations(), 1);
    assert_eq!(branch.dep_count(), 2);
    assert_eq!(downstream.revision(), 1);
    assert_eq!(downstream.evaluations(), 1);

    // Switch branch from `left` (10) to `right` (10): equal result must cut off downstream
    // propagation while STILL swapping dynamic dependency edges from `{flag, left}` to `{flag, right}`.
    flag.set(false);
    Tracked::touch(&flag);
    assert!(!outer_reads.changed(), "equal branch switch must cut off outer tracked_reads");
    let second = downstream.read();
    assert!(Rc::ptr_eq(&first, &second), "downstream keeps its original Rc allocation");
    assert_eq!(branch.evaluations(), 2, "branch recomputed once to validate");
    assert_eq!(branch.cutoffs(), 1, "equal output recorded an early cutoff");
    assert_eq!(branch.revision(), 1, "validated output revision stays unchanged on equality");
    assert_eq!(branch.dep_count(), 2);
    assert_eq!(downstream.evaluations(), 1, "downstream never re-ran on equal cutoff");
    assert_eq!(downstream.revision(), 1);

    // Mutate the dropped `left` branch: MUST NOT dirty or re-evaluate `branch`.
    left.set(999);
    Tracked::touch(&left);
    assert!(!branch.is_dirty(), "dropped branch edge must not remain subscribed after equal cutoff");
    assert!(!outer_reads.changed());
    assert_eq!(*downstream.read(), 100);
    assert_eq!(branch.evaluations(), 2, "mutating obsolete branch must not re-evaluate selector");

    // Mutate the newly active `right` branch: MUST invalidate `branch` and propagate downstream.
    right.set(25);
    Tracked::touch(&right);
    assert!(branch.is_dirty(), "newly active branch edge must be tracked after equal cutoff");
    assert!(outer_reads.changed(), "changing active branch to unequal value invalidates downstream");
    assert_eq!(*downstream.read(), 250);
    assert_eq!(branch.evaluations(), 3);
    assert_eq!(branch.revision(), 2);
    assert_eq!(downstream.evaluations(), 2);
    assert_eq!(downstream.revision(), 2);
}

#[test]
fn ad_hoc_selector_is_conservative_when_unvalidated_and_cuts_off_when_validated() {
    let sel = Selector::new();
    let mut flag = Tracked::new(true);
    let mut left = Tracked::new(42i32);
    let mut right = Tracked::new(42i32);

    let (first, outer_reads) = tracked_reads(|| {
        sel.get(|| if *flag { *left } else { *right })
    });
    assert_eq!(*first, 42);
    assert_eq!(sel.revision(), 1);
    assert!(!outer_reads.changed());

    // Without pre-validation, mutating `flag` makes an ad-hoc selector conservatively report dirty
    // so downstream pull observers never pin to a stale output.
    *flag = false;
    assert!(outer_reads.changed(), "unvalidated ad-hoc selector must not hide upstream changes");

    // Validating `sel` evaluates the new branch (`right == 42`), cuts off output revision, and
    // swaps dependency edges to `{flag, right}` so `outer_reads` now holds cleanly.
    assert!(!sel.validate(|| if *flag { *left } else { *right }));
    assert_eq!(sel.revision(), 1);
    assert_eq!(sel.cutoffs(), 1);
    assert!(!outer_reads.changed(), "validated equal output cuts off downstream");

    // Obsolete `left` branch no longer invalidates.
    *left = 777;
    assert!(!sel.is_dirty());
    assert!(!outer_reads.changed());

    // Active `right` branch invalidates.
    *right = 50;
    assert!(sel.is_dirty());
    assert!(outer_reads.changed());
    assert!(sel.validate(|| if *flag { *left } else { *right }));
    assert_eq!(sel.revision(), 2);
    assert!(outer_reads.changed(), "revision bump keeps old outer_reads invalidated");
    assert_eq!(*sel.peek().unwrap(), 50);
}

#[test]
fn ad_hoc_selector_shared_across_keys_does_not_pin_stale_key_observer() {
    let sel = Selector::new();
    let a = Tracked::new(10u32);
    let b = Tracked::new(10u32);

    let (_, reads_a) = tracked_reads(|| sel.get_or_compute("a", || *a));
    assert!(!reads_a.changed());

    // Overwriting the single-entry slot with a different key returning an equal value still
    // invalidates the observer pinned to key `"a"`.
    let vb = sel.get_or_compute("b", || *b);
    assert_eq!(*vb, 10);
    assert_eq!(sel.revision(), 1);
    assert!(reads_a.changed(), "key mismatch must invalidate observer of evicted key");
}

#[test]
fn diamond_graph_evaluates_shared_upstream_once_and_cuts_off() {
    let source = Rc::new(Tracked::new(Cell::new(2i32)));
    let s = Rc::clone(&source);
    let shared = Selector::computed_named("shared", move || s.get() / 2);

    let sh_l = shared.clone();
    let left = Selector::computed_named("left", move || *sh_l.read() + 1);
    let sh_r = shared.clone();
    let right = Selector::computed_named("right", move || *sh_r.read() * 2);

    let l = left.clone();
    let r = right.clone();
    let leaf = Selector::computed_named("leaf", move || *l.read() + *r.read());

    assert_eq!(*leaf.read(), 4);
    assert_eq!(shared.evaluations(), 1);
    assert_eq!(left.evaluations(), 1);
    assert_eq!(right.evaluations(), 1);
    assert_eq!(leaf.evaluations(), 1);

    // 2 -> 3: `3 / 2 == 1 == 2 / 2`, so `shared` evaluates ONCE and cuts off the entire diamond.
    source.set(3);
    Tracked::touch(&source);
    assert_eq!(*leaf.read(), 4);
    assert_eq!(shared.evaluations(), 2);
    assert_eq!(shared.cutoffs(), 1);
    assert_eq!(left.evaluations(), 1);
    assert_eq!(right.evaluations(), 1);
    assert_eq!(leaf.evaluations(), 1);

    // 3 -> 4: `4 / 2 == 2`, `shared` still evaluates ONCE even though both `left` and `right` read it.
    source.set(4);
    Tracked::touch(&source);
    assert_eq!(*leaf.read(), 7);
    assert_eq!(shared.evaluations(), 3);
    assert_eq!(left.evaluations(), 2);
    assert_eq!(right.evaluations(), 2);
    assert_eq!(leaf.evaluations(), 2);
}

#[test]
fn explicit_invalidation_and_weak_invalidator_lifecycle() {
    let external = Rc::new(Cell::new(5i32));
    let ext = Rc::clone(&external);
    let sel = Selector::computed(move || ext.get());
    let inv = sel.invalidator();
    assert!(inv.is_alive());
    assert_eq!(inv.id(), sel.id());

    let (first, reads) = tracked_reads(|| sel.read());
    assert_eq!(*first, 5);
    assert!(!reads.changed());

    // Explicit invalidation forces recomputation, yet still cuts off when the output is unchanged.
    assert!(inv.invalidate());
    assert!(sel.is_dirty());
    assert!(!reads.changed(), "equal output after explicit invalidate still cuts off");
    assert_eq!(sel.evaluations(), 2);
    assert_eq!(sel.revision(), 1);
    assert_eq!(sel.cutoffs(), 1);

    // Changing the untracked source + explicit invalidation advances the revision.
    external.set(9);
    sel.invalidate();
    assert!(reads.changed());
    assert_eq!(*sel.read(), 9);
    assert_eq!(sel.revision(), 2);

    // `clear()` drops the value and increments revision.
    let (_, reads_after) = tracked_reads(|| sel.read());
    sel.clear();
    assert!(sel.peek().is_none());
    assert_eq!(sel.revision(), 3);
    assert!(reads_after.changed());

    // Dropping the owning `Selector` must NOT be prevented by `SelectorInvalidator` or `Reads`.
    drop(sel);
    assert!(!inv.is_alive());
    assert!(!inv.invalidate());
    assert!(reads_after.changed());
}

#[test]
fn direct_mutual_and_dynamic_cycles_panic_with_clear_diagnostic_and_recover() {
    let a = Selector::<u32>::named("alpha");
    let b = Selector::<u32>::named("beta");
    let mut input = Tracked::new(7u32);
    assert_eq!(*a.get(|| *input), 7);

    // Direct and mutual recursion.
    let (_, reads) = tracked_reads(|| {
        let err = catch_unwind(AssertUnwindSafe(|| {
            a.get_or_compute(1, || *a.get(|| 0))
        }))
        .unwrap_err();
        let msg = panic_text(err);
        assert!(msg.contains("Selector cycle detected"), "got: {msg}");
        assert!(msg.contains("alpha"), "got: {msg}");

        let err = catch_unwind(AssertUnwindSafe(|| {
            a.get_or_compute(2, || *b.get(|| *a.get(|| 0)))
        }))
        .unwrap_err();
        let msg = panic_text(err);
        assert!(msg.contains("Selector cycle detected"), "got: {msg}");
        assert!(msg.contains("alpha") && msg.contains("beta"), "got: {msg}");

        a.get(|| *input)
    });
    assert_eq!(*a.peek().unwrap(), 7, "previous valid entry restored after cycle unwind");
    *input = 8;
    assert!(reads.changed(), "enclosing read recorder survives cycle panics");
    assert_eq!(*a.get(|| *input), 8);

    // Dynamic branch introducing a cycle during pull-validation (`reads.changed()`).
    let cycle_on = Rc::new(Tracked::new(Cell::new(false)));
    let slot_b: Rc<RefCell<Option<Selector<u32>>>> = Rc::new(RefCell::new(None));
    let c_flag = Rc::clone(&cycle_on);
    let sb = Rc::clone(&slot_b);
    let dyn_a = Selector::computed_named("dyn_a", move || {
        if c_flag.get() {
            let b_ref = sb.borrow().as_ref().unwrap().clone();
            *b_ref.read() + 1
        } else {
            1
        }
    });
    let da = dyn_a.clone();
    let dyn_b = Selector::computed_named("dyn_b", move || *da.read() + 10);
    *slot_b.borrow_mut() = Some(dyn_b.clone());

    assert_eq!(*dyn_b.read(), 11);
    cycle_on.set(true);
    Tracked::touch(&cycle_on);
    let err = catch_unwind(AssertUnwindSafe(|| dyn_b.read())).unwrap_err();
    let msg = panic_text(err);
    assert!(msg.contains("Selector cycle detected"), "got: {msg}");
    assert!(msg.contains("dyn_a") && msg.contains("dyn_b"), "got: {msg}");

    // Turning the cycle back off recovers cleanly with no poisoned borrow.
    cycle_on.set(false);
    Tracked::touch(&cycle_on);
    assert_eq!(*dyn_b.read(), 11);
    *slot_b.borrow_mut() = None;
}

#[test]
fn panic_in_compute_or_eq_preserves_dirty_flag_and_previous_entry() {
    struct FlakyEq {
        val: u32,
        panic_eq: bool,
    }
    impl PartialEq for FlakyEq {
        fn eq(&self, other: &Self) -> bool {
            assert!(!self.panic_eq && !other.panic_eq, "eq boom");
            self.val == other.val
        }
    }

    let sel = Selector::new();
    let first = sel.get(|| FlakyEq { val: 1, panic_eq: false });
    sel.invalidate();
    assert!(catch_unwind(AssertUnwindSafe(|| sel.get(|| panic!("compute boom")))).is_err());
    assert!(sel.is_dirty(), "dirty flag must be restored when compute unwinds");
    assert!(Rc::ptr_eq(&first, &sel.peek().unwrap()));

    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            sel.get(|| FlakyEq { val: 2, panic_eq: true })
        }))
        .is_err()
    );
    assert!(sel.is_dirty(), "dirty flag must be restored when eq unwinds");
    assert_eq!(sel.peek().unwrap().val, 1);

    let updated = sel.get(|| FlakyEq { val: 2, panic_eq: false });
    assert_eq!(updated.val, 2);
    assert!(!sel.is_dirty());
}

#[test]
fn drop_of_replaced_and_discarded_values_runs_without_active_borrow() {
    struct ReenterOnDrop {
        val: u32,
        hook: Option<Box<dyn FnOnce()>>,
    }
    impl PartialEq for ReenterOnDrop {
        fn eq(&self, other: &Self) -> bool {
            self.val == other.val
        }
    }
    impl Drop for ReenterOnDrop {
        fn drop(&mut self) {
            if let Some(f) = self.hook.take() {
                f();
            }
        }
    }

    let sel: Selector<ReenterOnDrop> = Selector::new();
    let hits = Rc::new(Cell::new(0usize));

    let s1 = sel.clone();
    let h1 = Rc::clone(&hits);
    drop(sel.get(|| ReenterOnDrop {
        val: 1,
        hook: Some(Box::new(move || {
            assert_eq!(s1.peek().unwrap().val, 2);
            h1.set(h1.get() + 1);
        })),
    }));

    sel.invalidate();
    let s2 = sel.clone();
    let h2 = Rc::clone(&hits);
    let kept = sel.get(|| ReenterOnDrop { val: 2, hook: None });
    assert_eq!(hits.get(), 1);

    sel.invalidate();
    let same = sel.get(|| ReenterOnDrop {
        val: 2,
        hook: Some(Box::new(move || {
            assert_eq!(s2.peek().unwrap().val, 2);
            h2.set(h2.get() + 1);
        })),
    });
    assert!(Rc::ptr_eq(&kept, &same));
    assert_eq!(hits.get(), 2);
}

#[test]
fn eq_comparison_pauses_tracked_reads() {
    struct WithTracked(Rc<Tracked<Cell<u32>>>);
    impl PartialEq for WithTracked {
        fn eq(&self, other: &Self) -> bool {
            self.0.get() == other.0.get()
        }
    }

    let side = Rc::new(Tracked::new(Cell::new(1)));
    let trigger = Rc::new(Tracked::new(Cell::new(0)));
    let sel = Selector::new();
    let _ = sel.get(|| {
        let _ = trigger.get();
        WithTracked(Rc::clone(&side))
    });
    trigger.set(1);
    Tracked::touch(&trigger);
    let (_, outer_reads) = tracked_reads(|| {
        sel.get(|| {
            let _ = trigger.get();
            WithTracked(Rc::clone(&side))
        })
    });
    assert_eq!(sel.dep_count(), 1, "side Tracked read inside PartialEq must not attach");
    side.set(99);
    Tracked::touch(&side);
    assert!(!sel.is_dirty());
    assert!(!outer_reads.changed());
}