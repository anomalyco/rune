use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::{Derived, Selector, Tracked, tracked_reads};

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
    // propagation while still swapping dynamic dependency edges from `{flag, left}` to `{flag, right}`.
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
fn first_read_order_preserves_short_circuit_guard_even_when_guarded_id_is_lower() {
    let items = Rc::new(Tracked::new(RefCell::new(vec![100u32])));
    let idx = Rc::new(Tracked::new(Cell::new(0usize)));

    // Allocate `item` BEFORE `valid` so `item.id() < valid.id()`. Sorting dependencies by id
    // would validate `item` first and panic on out-of-bounds when `idx` becomes 1!
    let it_ref = Rc::clone(&items);
    let idx_item = Rc::clone(&idx);
    let item = Selector::computed_named("item", move || {
        let i = idx_item.get();
        it_ref.borrow()[i]
    });

    let it_len = Rc::clone(&items);
    let idx_valid = Rc::clone(&idx);
    let valid = Selector::computed_named("valid", move || idx_valid.get() < it_len.borrow().len());
    assert!(item.id() < valid.id());

    let v = valid.clone();
    let it = item.clone();
    let safe_read = Selector::computed_named("safe", move || {
        if *v.read() { Some(*it.read()) } else { None }
    });

    assert_eq!(*safe_read.read(), Some(100));

    // Move index out of bounds: `valid` MUST validate first, change `true -> false`, short-circuit
    // validation before touching `item`, and cause `safe_read` to return `None` without panicking.
    idx.set(1);
    Tracked::touch(&idx);
    assert_eq!(*safe_read.read(), None);
    assert_eq!(item.evaluations(), 1, "guarded selector must not evaluate after guard turns false");

    // Re-entering bounds evaluates `item` again cleanly.
    items.borrow_mut().push(200);
    Tracked::touch(&items);
    assert_eq!(*safe_read.read(), Some(200));
    assert_eq!(item.evaluations(), 2);
}

#[test]
fn deep_layered_diamond_validates_in_linear_not_exponential_work() {
    const DEPTH: usize = 24; // 2^24 = 16,777,216 paths without epoch memoization!
    let source = Rc::new(Tracked::new(Cell::new(2i32)));
    let s = Rc::clone(&source);
    let root = Selector::computed(move || s.get() / 2);

    let mut left = root.clone();
    let mut right = root.clone();
    let mut all = vec![root.clone()];
    for _ in 0..DEPTH {
        let (pl, pr) = (left.clone(), right.clone());
        let next_l = Selector::computed(move || (*pl.read()).wrapping_add(*pr.read()));
        let (pl2, pr2) = (left.clone(), right.clone());
        let next_r = Selector::computed(move || (*pl2.read()).wrapping_add(*pr2.read()));
        all.push(next_l.clone());
        all.push(next_r.clone());
        left = next_l;
        right = next_r;
    }
    let (fl, fr) = (left, right);
    let leaf = Selector::computed(move || (*fl.read()).wrapping_add(*fr.read()));

    let v0 = *leaf.read();
    // 2 -> 3 keeps `source / 2 == 1` (early cutoff at root): every node validates at most ONCE.
    source.set(3);
    Tracked::touch(&source);
    assert_eq!(*leaf.read(), v0);
    assert_eq!(root.evaluations(), 2);
    assert_eq!(root.cutoffs(), 1);
    for node in &all {
        assert!(
            node.validations() <= 1,
            "expected O(1) validation per node per epoch, got {}",
            node.validations()
        );
    }

    // 3 -> 4 propagates across all 24 layers: each node still validates/evaluates once per epoch.
    source.set(4);
    Tracked::touch(&source);
    let v1 = *leaf.read();
    assert_ne!(v1, v0);
    assert_eq!(root.evaluations(), 3);
    for node in &all[1..] {
        assert_eq!(node.evaluations(), 2, "each diamond node recomputes once");
        assert!(node.validations() <= 2, "no exponential validation blowup");
    }
}

#[test]
fn explicit_invalidation_revalidate_clear_and_weak_invalidator_lifecycle() {
    let external = Rc::new(Cell::new(5i32));
    let ext = Rc::clone(&external);
    let sel = Selector::computed(move || ext.get());
    let inv = sel.invalidator();
    assert!(inv.is_alive());
    assert_eq!(inv.id(), sel.id());

    let (first, reads) = tracked_reads(|| sel.read());
    assert_eq!(*first, 5);
    assert!(!reads.changed());

    // Explicit invalidation forces recomputation, yet still cuts off when output is unchanged.
    assert!(inv.invalidate());
    assert!(sel.is_dirty());
    assert!(!sel.revalidate(), "equal output after explicit invalidate cuts off");
    assert!(!reads.changed());
    assert_eq!(sel.evaluations(), 2);
    assert_eq!(sel.revision(), 1);
    assert_eq!(sel.cutoffs(), 1);

    // Changing the untracked source + explicit invalidation advances revision.
    external.set(9);
    sel.invalidate();
    assert!(sel.revalidate());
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
    // Direct recursion.
    let self_slot: Rc<RefCell<Option<Selector<u32>>>> = Rc::new(RefCell::new(None));
    let ss = Rc::clone(&self_slot);
    let direct = Selector::computed_named("alpha", move || {
        let me = ss.borrow().as_ref().unwrap().clone();
        *me.read() + 1
    });
    *self_slot.borrow_mut() = Some(direct.clone());
    let err = catch_unwind(AssertUnwindSafe(|| direct.read())).unwrap_err();
    let msg = panic_text(err);
    assert!(msg.contains("Selector cycle detected"), "got: {msg}");
    assert!(msg.contains("alpha"), "got: {msg}");
    *self_slot.borrow_mut() = None;

    // Mutual dynamic cycle introduced during pull-validation (`reads.changed()`).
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

    let mut after = Tracked::new(4u32);
    assert_eq!(*dyn_b.read(), 11);
    cycle_on.set(true);
    Tracked::touch(&cycle_on);
    let (_, reads) = tracked_reads(|| {
        let err = catch_unwind(AssertUnwindSafe(|| dyn_b.read())).unwrap_err();
        let msg = panic_text(err);
        assert!(msg.contains("Selector cycle detected"), "got: {msg}");
        assert!(msg.contains("dyn_a") && msg.contains("dyn_b"), "got: {msg}");
        *after
    });
    assert_eq!(*dyn_b.peek().unwrap(), 11, "previous valid entry restored after unwind");
    *after = 5;
    assert!(reads.changed(), "enclosing read recorder survives cycle unwind");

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

    let mode = Rc::new(Cell::new(0u8));
    let m = Rc::clone(&mode);
    let sel = Selector::computed(move || match m.get() {
        0 => FlakyEq { val: 1, panic_eq: false },
        1 => panic!("compute boom"),
        2 => FlakyEq { val: 2, panic_eq: true },
        _ => FlakyEq { val: 2, panic_eq: false },
    });

    let first = sel.read();
    mode.set(1);
    sel.invalidate();
    assert!(catch_unwind(AssertUnwindSafe(|| sel.read())).is_err());
    assert!(sel.is_dirty(), "dirty flag must be restored when compute unwinds");
    assert!(Rc::ptr_eq(&first, &sel.peek().unwrap()));

    mode.set(2);
    assert!(catch_unwind(AssertUnwindSafe(|| sel.read())).is_err());
    assert!(sel.is_dirty(), "dirty flag must be restored when eq unwinds");
    assert_eq!(sel.peek().unwrap().val, 1);

    mode.set(3);
    let updated = sel.read();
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

    let step = Rc::new(Cell::new(0u8));
    let hits = Rc::new(Cell::new(0usize));
    let holder: Rc<RefCell<Option<Selector<ReenterOnDrop>>>> = Rc::new(RefCell::new(None));

    let st = Rc::clone(&step);
    let h = Rc::clone(&hits);
    let hld = Rc::clone(&holder);
    let sel: Selector<ReenterOnDrop> = Selector::computed(move || match st.get() {
        0 => {
            let h2 = Rc::clone(&h);
            let s2 = Rc::clone(&hld);
            ReenterOnDrop {
                val: 1,
                hook: Some(Box::new(move || {
                    assert_eq!(s2.borrow().as_ref().unwrap().peek().unwrap().val, 2);
                    h2.set(h2.get() + 1);
                })),
            }
        }
        1 => ReenterOnDrop { val: 2, hook: None },
        _ => {
            let h2 = Rc::clone(&h);
            let s2 = Rc::clone(&hld);
            ReenterOnDrop {
                val: 2,
                hook: Some(Box::new(move || {
                    assert_eq!(s2.borrow().as_ref().unwrap().peek().unwrap().val, 2);
                    h2.set(h2.get() + 1);
                })),
            }
        }
    });
    *holder.borrow_mut() = Some(sel.clone());

    drop(sel.read());
    step.set(1);
    sel.invalidate();
    let kept = sel.read();
    assert_eq!(hits.get(), 1);

    step.set(2);
    sel.invalidate();
    let same = sel.read();
    assert!(Rc::ptr_eq(&kept, &same));
    assert_eq!(hits.get(), 2);
    *holder.borrow_mut() = None;
}

#[test]
fn eq_comparison_pauses_tracked_reads_and_custom_eq_works() {
    struct WithTracked(Rc<Tracked<Cell<u32>>>);
    impl PartialEq for WithTracked {
        fn eq(&self, other: &Self) -> bool {
            self.0.get() == other.0.get()
        }
    }

    let side = Rc::new(Tracked::new(Cell::new(1)));
    let trigger = Rc::new(Tracked::new(Cell::new(0)));
    let s = Rc::clone(&side);
    let t = Rc::clone(&trigger);
    let sel = Selector::computed(move || {
        let _ = t.get();
        WithTracked(Rc::clone(&s))
    });
    let _ = sel.read();
    trigger.set(1);
    Tracked::touch(&trigger);
    let (_, outer_reads) = tracked_reads(|| sel.read());
    assert_eq!(sel.dep_count(), 1, "side Tracked read inside PartialEq must not attach");
    side.set(99);
    Tracked::touch(&side);
    assert!(!sel.is_dirty());
    assert!(!outer_reads.changed());

    let raw = Rc::new(Tracked::new(Cell::new(1.0f32)));
    let r = Rc::clone(&raw);
    let custom = Selector::computed_with_eq(move || r.get(), |a, b| (a - b).abs() < 0.5);
    assert_eq!(*custom.read(), 1.0);
    raw.set(1.2);
    Tracked::touch(&raw);
    assert!(!custom.revalidate());
    assert_eq!(custom.revision(), 1);
    raw.set(2.0);
    Tracked::touch(&raw);
    assert!(custom.revalidate());
    assert_eq!(custom.revision(), 2);
}

#[test]
fn derived_reading_selector_avoids_refcell_collision_and_detects_reentry() {
    let derived = Rc::new(Derived::<u32>::new());
    let flag = Rc::new(Tracked::new(Cell::new(false)));
    let d_ref = Rc::clone(&derived);
    let f_ref = Rc::clone(&flag);
    let sel = Selector::computed_named("reenter-derived", move || {
        if f_ref.get() {
            *d_ref.get(|| 0) + 1
        } else {
            10
        }
    });

    assert_eq!(*derived.get(|| *sel.read() * 2), 20);
    flag.set(true);
    Tracked::touch(&flag);
    let err = catch_unwind(AssertUnwindSafe(|| derived.get(|| *sel.read() * 2))).unwrap_err();
    let msg = panic_text(err);
    assert!(msg.contains("Derived re-entered while computing"), "got: {msg}");

    // Recovers cleanly once recursion flag clears.
    flag.set(false);
    Tracked::touch(&flag);
    assert_eq!(*derived.get(|| *sel.read() * 2), 20);
}