use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use super::EvalState;
use crate::{Selector, Tracked};

fn reads_stats<T>(sel: &Selector<T>) -> (usize, usize, usize, usize) {
    let inner = sel.inner.get().expect("selector initialized");
    let slot = inner.state.borrow();
    match &*slot {
        EvalState::Valid(entry) => entry.reads.buf_stats(),
        EvalState::Empty => panic!("expected Valid selector state, got Empty"),
        EvalState::Active => panic!("expected Valid selector state, got Active"),
    }
}

#[test]
fn recompute_and_equality_cutoff_reuse_prev_reads_buffers() {
    std::thread::spawn(|| {
        let a = Rc::new(Tracked::new(Cell::new(1i32)));
        let b = Rc::new(Tracked::new(Cell::new(10i32)));
        let c = Rc::new(Tracked::new(Cell::new(11i32)));
        let use_c = Rc::new(Tracked::new(Cell::new(false)));
        let u1 = Rc::new(Tracked::new(Cell::new(100i32)));
        let u2 = Rc::new(Tracked::new(Cell::new(100i32)));

        let u1_c = Rc::clone(&u1);
        let up1 = Selector::computed(move || u1_c.get());
        let u2_c = Rc::clone(&u2);
        let up2 = Selector::computed(move || u2_c.get());

        let (a_c, b_c, c_c, use_c_c, up1_c, up2_c) = (
            Rc::clone(&a),
            Rc::clone(&b),
            Rc::clone(&c),
            Rc::clone(&use_c),
            up1.clone(),
            up2.clone(),
        );
        let sel = Selector::computed(move || {
            if use_c_c.get() {
                a_c.get() + c_c.get() + *up2_c.read()
            } else {
                a_c.get() + b_c.get() + *up1_c.read()
            }
        });

        let v1 = sel.read();
        assert_eq!(*v1, 111);
        let s1 = reads_stats(&sel);
        assert!(s1.1 >= 3 && s1.3 >= 1);

        // Unequal recomputation reuses both `keys` and `deps` backing allocations.
        a.set(2);
        Tracked::touch(&a);
        let v2 = sel.read();
        assert_eq!(*v2, 112);
        let s2 = reads_stats(&sel);
        assert_eq!(s2.0, s1.0, "unequal recompute must reuse keys buffer");
        assert_eq!(s2.2, s1.2, "unequal recompute must reuse deps buffer");
        assert_eq!(sel.revision(), 2);
        assert_eq!(sel.cutoffs(), 0);

        // Equality cutoff with same dependency set reuses both buffers and keeps `Rc<T>`.
        a.set(3);
        Tracked::touch(&a);
        b.set(9);
        Tracked::touch(&b);
        let v3 = sel.read();
        assert!(Rc::ptr_eq(&v2, &v3));
        let s3 = reads_stats(&sel);
        assert_eq!(s3.0, s1.0, "cutoff recompute must reuse keys buffer");
        assert_eq!(s3.2, s1.2, "cutoff recompute must reuse deps buffer");
        assert_eq!(sel.revision(), 2);
        assert_eq!(sel.cutoffs(), 1);

        // Switching to a different equal-sized dep branch reuses buffers and drops stale edges.
        a.set(1);
        Tracked::touch(&a);
        use_c.set(true);
        Tracked::touch(&use_c);
        let v4 = sel.read();
        assert!(Rc::ptr_eq(&v2, &v4));
        let s4 = reads_stats(&sel);
        assert_eq!(s4.0, s1.0, "branch-switch cutoff must reuse keys buffer");
        assert_eq!(s4.2, s1.2, "branch-switch cutoff must reuse deps buffer");
        assert_eq!(sel.cutoffs(), 2);

        b.set(999);
        Tracked::touch(&b);
        u1.set(999);
        Tracked::touch(&u1);
        assert!(
            !sel.is_dirty(),
            "dropped branch deps must not dirty selector"
        );

        u2.set(101);
        Tracked::touch(&u2);
        assert!(
            sel.is_dirty(),
            "newly attached branch dep must dirty selector"
        );
        assert_eq!(*sel.read(), 113);
        assert_eq!(reads_stats(&sel).0, s1.0);
        assert_eq!(reads_stats(&sel).2, s1.2);
        assert!(!crate::tracked::is_recording());
    })
    .join()
    .expect("selector reads reuse test panicked");
}

#[test]
fn panicking_eq_restores_prev_reads_and_caps_oversized_buffers() {
    struct FlakyEq {
        val: i32,
        panic_on_eq: bool,
        extra: Rc<Tracked<Cell<i32>>>,
    }
    impl PartialEq for FlakyEq {
        fn eq(&self, other: &Self) -> bool {
            let _ = self.extra.get();
            assert!(!self.panic_on_eq && !other.panic_on_eq, "eq boom");
            self.val == other.val
        }
    }

    std::thread::spawn(|| {
        let a = Rc::new(Tracked::new(Cell::new(1i32)));
        let b = Rc::new(Tracked::new(Cell::new(2i32)));
        let c = Rc::new(Tracked::new(Cell::new(3i32)));
        let extra = Rc::new(Tracked::new(Cell::new(0i32)));
        let mode = Rc::new(Cell::new(0u8));

        let (a_c, b_c, c_c, e_c, m_c) = (
            Rc::clone(&a),
            Rc::clone(&b),
            Rc::clone(&c),
            Rc::clone(&extra),
            Rc::clone(&mode),
        );
        let sel = Selector::computed(move || match m_c.get() {
            0 => FlakyEq {
                val: a_c.get(),
                panic_on_eq: false,
                extra: Rc::clone(&e_c),
            },
            1 => {
                let sum = a_c.get() + b_c.get() + c_c.get();
                FlakyEq {
                    val: sum,
                    panic_on_eq: true,
                    extra: Rc::clone(&e_c),
                }
            }
            _ => FlakyEq {
                val: a_c.get(),
                panic_on_eq: false,
                extra: Rc::clone(&e_c),
            },
        });

        let v1 = sel.read();
        let before = reads_stats(&sel);
        assert_eq!(sel.dep_count(), 1);

        // `eq` unwinds after `compute` reads 3 cells: `prev.reads` stays untouched (`{a}`).
        mode.set(1);
        sel.invalidate();
        assert!(catch_unwind(AssertUnwindSafe(|| sel.read())).is_err());
        assert!(!crate::tracked::is_recording());
        assert!(sel.is_dirty());
        assert_eq!(sel.dep_count(), 1);
        assert_eq!(reads_stats(&sel), before);
        assert!(Rc::ptr_eq(&v1, &sel.peek().expect("prev value restored")));

        let prev_changed = || {
            let inner = sel.inner.get().expect("selector initialized");
            match &*inner.state.borrow() {
                EvalState::Valid(entry) => entry.reads.changed(),
                EvalState::Empty | EvalState::Active => panic!("expected Valid"),
            }
        };
        assert!(!prev_changed());
        Tracked::touch(&b);
        Tracked::touch(&c);
        assert!(
            !prev_changed(),
            "aborted recompute deps must not leak into prev.reads"
        );
        Tracked::touch(&a);
        assert!(
            prev_changed(),
            "original dep must remain recorded in prev.reads"
        );

        // Subsequent non-panicking `eq` runs under `Paused`, so `extra` is never recorded.
        mode.set(2);
        let v2 = sel.read();
        assert!(Rc::ptr_eq(&v1, &v2));
        assert_eq!(sel.dep_count(), 1);
        assert_eq!(reads_stats(&sel).0, before.0);
        Tracked::touch(&extra);
        assert!(!sel.is_dirty(), "reads inside eq_fn must stay paused");
        assert!(!crate::tracked::is_recording());

        // Oversized `reads.keys` buffer shrinks back down to `MAX_POOLED_FRAME_CAP` (64).
        let cells: Rc<Vec<Tracked<u32>>> = Rc::new((0..80u32).map(Tracked::new).collect());
        let wide_flag = Rc::new(Cell::new(true));
        let (cells_c, wf_c) = (Rc::clone(&cells), Rc::clone(&wide_flag));
        let wide = Selector::computed(move || {
            let n = if wf_c.get() { cells_c.len() } else { 2 };
            cells_c[..n].iter().fold(0u32, |acc, cell| acc + **cell)
        });
        let _ = wide.read();
        assert!(reads_stats(&wide).1 >= 80);
        wide_flag.set(false);
        wide.invalidate();
        let _ = wide.read();
        assert!(reads_stats(&wide).1 <= 64);
    })
    .join()
    .expect("selector unwind reuse test panicked");
}

#[test]
fn eq_mutating_read_input_marks_selector_dirty_for_next_read() {
    struct MutatingEq {
        val: i32,
        input: Rc<Tracked<Cell<i32>>>,
        mutate_to: Rc<Cell<Option<i32>>>,
        return_eq: bool,
    }
    impl PartialEq for MutatingEq {
        fn eq(&self, other: &Self) -> bool {
            if let Some(next) = self.mutate_to.take() {
                self.input.set(next);
                Tracked::touch(&self.input);
                self.return_eq
            } else {
                self.val == other.val
            }
        }
    }

    std::thread::spawn(|| {
        for return_eq in [true, false] {
            let input = Rc::new(Tracked::new(Cell::new(1)));
            let mutate_to = Rc::new(Cell::new(None));
            let (in_c, mut_c) = (Rc::clone(&input), Rc::clone(&mutate_to));
            let sel = Selector::computed(move || MutatingEq {
                val: in_c.get(),
                input: Rc::clone(&in_c),
                mutate_to: Rc::clone(&mut_c),
                return_eq,
            });
            let sel_c = sel.clone();
            let outer = Selector::computed(move || sel_c.read().val);

            assert_eq!(*outer.read(), 1);
            let keys_ptr = reads_stats(&sel).0;

            input.set(2);
            Tracked::touch(&input);
            mutate_to.set(Some(99));
            let mid = sel.read();
            assert_eq!(mid.val, if return_eq { 1 } else { 2 });
            assert!(
                sel.is_dirty(),
                "eq_fn mutation must mark selector dirty (return_eq={return_eq})"
            );
            assert_eq!(reads_stats(&sel).0, keys_ptr);

            // Next pull must recompute and observe `99` instead of the stale snapshot.
            assert_eq!(*outer.read(), 99);
            assert_eq!(sel.read().val, 99);
            assert!(!sel.is_dirty());
            assert_eq!(reads_stats(&sel).0, keys_ptr);
        }

        // Also cover `DerefMut` mutation of a read `Tracked` cell via `RefCell`.
        struct DerefMutEq {
            val: i32,
            input: Rc<std::cell::RefCell<Tracked<i32>>>,
            mutate_to: Rc<Cell<Option<i32>>>,
        }
        impl PartialEq for DerefMutEq {
            fn eq(&self, other: &Self) -> bool {
                if let Some(next) = self.mutate_to.take() {
                    **self.input.borrow_mut() = next;
                }
                self.val == other.val
            }
        }
        let input = Rc::new(std::cell::RefCell::new(Tracked::new(10)));
        let mutate_to = Rc::new(Cell::new(None));
        let (in_c, mut_c) = (Rc::clone(&input), Rc::clone(&mutate_to));
        let sel = Selector::computed(move || DerefMutEq {
            val: **in_c.borrow(),
            input: Rc::clone(&in_c),
            mutate_to: Rc::clone(&mut_c),
        });
        assert_eq!(sel.read().val, 10);
        **input.borrow_mut() = 20;
        mutate_to.set(Some(30));
        assert_eq!(sel.read().val, 20);
        assert!(sel.is_dirty());
        assert_eq!(sel.read().val, 30);
        assert!(!sel.is_dirty());
    })
    .join()
    .expect("eq_fn mutation test panicked");
}
