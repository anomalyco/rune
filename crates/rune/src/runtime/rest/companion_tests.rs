use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::{Cx, El, Env, Runtime, el};

#[test]
fn runtime_slot_with_trim_and_thread_trim_hooks_isolate_and_soft_trim() {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[derive(Default)]
    struct ProbeSlot {
        tag: u64,
        rest_count: usize,
        last_rest_gen: Option<u64>,
        trim_count: usize,
        last_trim_gen: Option<u64>,
    }

    fn rest_probe(slot: &mut ProbeSlot, commit_gen: u64) {
        slot.rest_count += 1;
        slot.last_rest_gen = Some(commit_gen);
    }

    fn trim_probe(slot: &mut ProbeSlot, commit_gen: u64) {
        slot.trim_count += 1;
        slot.last_trim_gen = Some(commit_gen);
    }

    thread_local! {
        static SHARED_RESTS: Cell<usize> = const { Cell::new(0) };
        static SHARED_TRIMS: Cell<usize> = const { Cell::new(0) };
    }
    fn shared_rest_hook() {
        SHARED_RESTS.set(SHARED_RESTS.get() + 1);
    }
    fn shared_trim_hook() {
        SHARED_TRIMS.set(SHARED_TRIMS.get() + 1);
    }

    type Captured = Option<Weak<RefCell<ProbeSlot>>>;

    struct ProbeState {
        tag: u64,
        out: Rc<RefCell<Captured>>,
    }

    fn probe_view(s: &ProbeState, _: &mut Cx<ProbeState>) -> El {
        let rc = crate::runtime_slot_with_trim(ProbeSlot::default, Some(rest_probe), Some(trim_probe));
        rc.borrow_mut().tag = s.tag;
        *s.out.borrow_mut() = Some(Rc::downgrade(&rc));
        el()
    }

    std::thread::spawn(|| {
        crate::register_thread_rest_hook(shared_rest_hook);
        // Duplicate registrations must deduplicate by function pointer.
        crate::register_thread_trim_hook(shared_trim_hook);
        crate::register_thread_trim_hook(shared_trim_hook);
        SHARED_RESTS.set(0);
        SHARED_TRIMS.set(0);

        let cap_a: Rc<RefCell<Captured>> = Rc::new(RefCell::new(None));
        let cap_b: Rc<RefCell<Captured>> = Rc::new(RefCell::new(None));

        let mut rt_a = Runtime::new(
            ProbeState { tag: 1, out: Rc::clone(&cap_a) },
            probe_view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        let mut rt_b = Runtime::new(
            ProbeState { tag: 2, out: Rc::clone(&cap_b) },
            probe_view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );

        rt_a.frame(0.0);
        rt_b.frame(0.0);
        rt_b.update(|s, _| s.tag = 22);
        rt_b.frame(0.0);

        let weak_a = cap_a.borrow().clone().unwrap();
        let weak_b = cap_b.borrow().clone().unwrap();
        assert_eq!(weak_a.upgrade().unwrap().borrow().tag, 1);
        assert_eq!(weak_b.upgrade().unwrap().borrow().tag, 22);

        #[cfg(not(target_arch = "wasm32"))]
        {
            // Active trim_unused on rt_b invokes ONLY rt_b's trim callback + thread trim hooks.
            rt_b.core_mut().trim_unused();
            {
                let sb = weak_b.upgrade().unwrap();
                let sb = sb.borrow();
                assert_eq!(sb.trim_count, 1);
                assert_eq!(sb.last_trim_gen, Some(2));
                assert_eq!(sb.rest_count, 0);
            }
            {
                let sa = weak_a.upgrade().unwrap();
                let sa = sa.borrow();
                assert_eq!(sa.trim_count, 0);
                assert_eq!(sa.rest_count, 0);
            }
            assert_eq!(SHARED_TRIMS.get(), 1, "deduplicated thread trim hook runs once");
            assert_eq!(SHARED_RESTS.get(), 0, "active trim_unused never fires thread rest hooks");

            // Re-entrancy safety: an already-borrowed companion slot is skipped without panicking.
            {
                let sb_rc = weak_b.upgrade().unwrap();
                let _held = sb_rc.borrow_mut();
                rt_b.core_mut().trim_unused();
            }
            assert_eq!(weak_b.upgrade().unwrap().borrow().trim_count, 1);
            assert_eq!(SHARED_TRIMS.get(), 2);
        }

        let trims_before_partial_rest = SHARED_TRIMS.get();
        // Resting rt_b while rt_a stays active runs rt_b's rest callback and soft-trims thread
        // caches instead of firing full thread rest hooks.
        rt_b.rest();
        assert_eq!(weak_b.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(weak_b.upgrade().unwrap().borrow().last_rest_gen, Some(2));
        assert_eq!(weak_a.upgrade().unwrap().borrow().rest_count, 0);
        assert_eq!(SHARED_RESTS.get(), 0, "sibling window A stays active");
        assert_eq!(
            SHARED_TRIMS.get(),
            trims_before_partial_rest + 1,
            "resting one window while a sibling is active must run thread trim hooks"
        );

        // Resting rt_a now puts every live runtime at rest: full thread rest hooks run instead.
        let trims_before_full_rest = SHARED_TRIMS.get();
        rt_a.rest();
        assert_eq!(weak_a.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(weak_a.upgrade().unwrap().borrow().last_rest_gen, Some(1));
        assert_eq!(SHARED_RESTS.get(), 1);
        assert_eq!(
            SHARED_TRIMS.get(),
            trims_before_full_rest,
            "full rest runs thread rest hooks, not redundant trim hooks"
        );

        drop(rt_a);
        drop(rt_b);
        assert!(weak_a.upgrade().is_none());
        assert!(weak_b.upgrade().is_none());
    })
    .join()
    .unwrap();
}

#[test]
fn thread_trim_hooks_guard_reentrancy_so_each_hook_runs_once() {
    thread_local! {
        static FIRST_COUNT: Cell<usize> = const { Cell::new(0) };
        static REENTRANT_COUNT: Cell<usize> = const { Cell::new(0) };
        static LAST_COUNT: Cell<usize> = const { Cell::new(0) };
        static NESTED_RT: RefCell<Option<Runtime<()>>> = const { RefCell::new(None) };
    }

    fn hook_first() {
        FIRST_COUNT.set(FIRST_COUNT.get() + 1);
    }

    fn hook_reentrant() {
        REENTRANT_COUNT.set(REENTRANT_COUNT.get() + 1);
        NESTED_RT.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(rt) = guard.as_mut()
            {
                // Resting a sibling while rt_a stays active attempts to re-enter run_thread_trim_hooks.
                rt.rest();
            }
        });
    }

    fn hook_last() {
        LAST_COUNT.set(LAST_COUNT.get() + 1);
    }

    std::thread::spawn(|| {
        FIRST_COUNT.set(0);
        REENTRANT_COUNT.set(0);
        LAST_COUNT.set(0);

        crate::register_thread_trim_hook(hook_first);
        crate::register_thread_trim_hook(hook_reentrant);
        crate::register_thread_trim_hook(hook_last);

        let mut rt_a = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::new(true, 1.0));
        let mut rt_b = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::new(true, 1.0));
        let mut rt_c = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::new(true, 1.0));

        rt_a.frame(0.0);
        rt_b.frame(0.0);
        rt_c.frame(0.0);
        NESTED_RT.with(|cell| *cell.borrow_mut() = Some(rt_c));

        // Resting rt_b while rt_a is active triggers run_thread_trim_hooks; hook_reentrant nests
        // rt_c.rest(), which must be ignored by the re-entrancy guard so every hook runs once.
        rt_b.rest();
        assert_eq!(FIRST_COUNT.get(), 1, "first hook must not re-run on nested rest");
        assert_eq!(REENTRANT_COUNT.get(), 1);
        assert_eq!(LAST_COUNT.get(), 1, "remaining hooks after guarded re-entry must still run");

        // After the outer pass finishes, the guard resets so subsequent trim passes run normally.
        rt_b.invalidate();
        rt_b.frame(0.0);
        rt_b.rest();
        assert_eq!(FIRST_COUNT.get(), 2);
        assert_eq!(REENTRANT_COUNT.get(), 2);
        assert_eq!(LAST_COUNT.get(), 2);

        NESTED_RT.with(|cell| *cell.borrow_mut() = None);
        drop(rt_b);
        drop(rt_a);
    })
    .join()
    .unwrap();
}
