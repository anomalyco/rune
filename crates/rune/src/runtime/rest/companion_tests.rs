#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::{Cx, El, Env, Runtime, el};

#[test]
fn runtime_slot_with_trim_and_thread_trim_hooks_isolate_and_soft_trim() {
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

#[test]
fn trim_unused_releases_spare_nodes_after_zero_commit_window_and_keeps_warm_during_commits() {
    use crate::{Color, LoopSpec, col, text};

    struct AnimState {
        tick: u32,
    }

    fn anim_view(s: &AnimState, _: &mut Cx<AnimState>) -> El {
        col()
            .key("root")
            .size(800.0, 600.0)
            .child(
                el().key("spinner")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0)),
            )
            .children((0..512).map(|i| {
                el().key(format!("item-{i}"))
                    .h(12.0)
                    .child(text(format!("Row {i} ({})", s.tick)))
            }))
    }

    let mut rt = Runtime::new(
        AnimState { tick: 0 },
        anim_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    // Two commits populate `spare_nodes` with ping-pong capacity matching the live tree.
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let live_nodes = rt.tree.nodes.len();
    assert!(live_nodes >= 1000, "expected >= 1000 nodes, got {live_nodes}");
    assert!(
        rt.tree.spare_nodes.capacity() >= live_nodes,
        "second commit must populate spare_nodes ping-pong capacity: {}",
        rt.tree.spare_nodes.capacity()
    );

    // 1. First sustained-trim pass after commits happened keeps `spare_nodes` warm.
    rt.core_mut().trim_unused();
    assert!(
        rt.tree.spare_nodes.capacity() >= live_nodes,
        "trim_unused after recent commits must keep spare_nodes warm: {}",
        rt.tree.spare_nodes.capacity()
    );

    // 2. Another commit before the next trim keeps `spare_nodes` warm across active editing.
    rt.update(|s, tx| {
        s.tick = 2;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.core_mut().trim_unused();
    assert!(
        rt.tree.spare_nodes.capacity() >= live_nodes,
        "active commit between trims must keep spare_nodes warm: {}",
        rt.tree.spare_nodes.capacity()
    );

    // 3. Pure animation/loop frames with zero commits followed by a 30 s sustained-trim pass
    //    must release `spare_nodes` completely and reduce `TreeState::retained_bytes` (`NODES_GAUGE`).
    let commits_before = rt.stats.commits;
    for _ in 0..10 {
        assert!(rt.frame(1.0 / 60.0), "spinner loop keeps animating");
    }
    assert_eq!(rt.stats.commits, commits_before, "loop frames run zero commits");
    let spare_cap_before = rt.tree.spare_nodes.capacity();
    let retained_before = rt.tree.retained_bytes(!rt.commit.memo.is_empty());
    assert!(spare_cap_before >= live_nodes);

    rt.core_mut().trim_unused();
    assert_eq!(
        rt.tree.spare_nodes.capacity(),
        0,
        "zero commits in the last 30 s window must drop spare_nodes backing buffer"
    );
    let retained_after = rt.tree.retained_bytes(!rt.commit.memo.is_empty());
    assert!(
        retained_before.saturating_sub(retained_after)
            >= spare_cap_before * std::mem::size_of::<crate::runtime::Node>(),
        "TreeState::retained_bytes must drop by freed spare_nodes bytes ({retained_before} -> {retained_after})"
    );

    // Pure animation continues smoothly with zero rebuilds after dropping spare_nodes.
    assert!(rt.frame(1.0 / 60.0), "spinner loop keeps animating after dropping spare_nodes");
    assert_eq!(rt.stats.commits, commits_before);
    assert_eq!(rt.tree.spare_nodes.capacity(), 0);

    // Subsequent state change commits and paints cleanly, re-warming spare_nodes for active commits.
    rt.update(|s, tx| {
        s.tick = 3;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before + 1);
    assert!(!rt.instances.is_empty());
    rt.core_mut().trim_unused();
    assert!(rt.tree.spare_nodes.capacity() >= live_nodes);
}

#[test]
fn drop_hidden_masks_clears_cached_text_quads_and_repaints_cleanly() {
    use crate::{Color, TextStyle, col, text};

    fn text_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(320.0, 120.0)
            .child(
                text("Hidden tab glyph mask release")
                    .key("label")
                    .font(TextStyle::new(13.0, 400.0))
                    .color(Color::WHITE),
            )
    }

    let mut rt = Runtime::new((), text_view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_ne!(rt.paint.text_quads.or_init().len(), 0);

    rt.core_mut().drop_hidden_masks();
    assert_eq!(rt.paint.text_quads.or_init().len(), 0);
    assert_eq!(rt.paint.gradient_glyphs.or_init().len(), 0);

    rt.core_mut().invalidate();
    rt.frame(1.0 / 60.0);
    assert!(!rt.instances.is_empty());
}

#[test]
fn crate_root_companion_api_isolates_runtimes_and_detached_fallback() {
    use crate::{
        commit_generation, is_live_commit, register_thread_rest_hook, register_thread_trim_hook,
        runtime_commit_generation, runtime_slot, runtime_slot_with_trim,
    };

    #[derive(Default)]
    struct FallbackSlot {
        tag: u64,
        rest_count: usize,
        last_rest_gen: Option<u64>,
        trim_count: usize,
        last_trim_gen: Option<u64>,
    }

    fn rest_initial(slot: &mut FallbackSlot, commit_gen: u64) {
        slot.rest_count += 1;
        slot.last_rest_gen = Some(commit_gen);
    }

    fn trim_initial(slot: &mut FallbackSlot, commit_gen: u64) {
        slot.trim_count += 1;
        slot.last_trim_gen = Some(commit_gen);
    }

    fn rest_ignored(slot: &mut FallbackSlot, _: u64) {
        slot.rest_count += 100;
    }

    fn trim_ignored(slot: &mut FallbackSlot, _: u64) {
        slot.trim_count += 100;
    }

    #[derive(Default)]
    struct RestOnlySlot {
        tag: u64,
        rest_count: usize,
        last_rest_gen: Option<u64>,
    }

    fn rest_only(slot: &mut RestOnlySlot, commit_gen: u64) {
        slot.rest_count += 1;
        slot.last_rest_gen = Some(commit_gen);
    }

    thread_local! {
        static THREAD_RESTS: Cell<usize> = const { Cell::new(0) };
        static THREAD_TRIMS: Cell<usize> = const { Cell::new(0) };
    }

    fn on_thread_rest() {
        THREAD_RESTS.set(THREAD_RESTS.get() + 1);
    }

    fn on_thread_trim() {
        THREAD_TRIMS.set(THREAD_TRIMS.get() + 1);
    }

    struct Capture {
        fallback: Weak<RefCell<FallbackSlot>>,
        rest_only: Weak<RefCell<RestOnlySlot>>,
        rt_gen: u64,
        global_gen: u64,
    }

    struct ViewState {
        tag: u64,
        out: Rc<RefCell<Option<Capture>>>,
    }

    fn view(s: &ViewState, _: &mut Cx<ViewState>) -> El {
        let slot_a = runtime_slot_with_trim(FallbackSlot::default, Some(rest_initial), Some(trim_initial));
        let slot_b = runtime_slot_with_trim(FallbackSlot::default, Some(rest_ignored), Some(trim_ignored));
        assert!(Rc::ptr_eq(&slot_a, &slot_b));
        slot_a.borrow_mut().tag = s.tag;

        let simple = runtime_slot(RestOnlySlot::default, Some(rest_only));
        simple.borrow_mut().tag = s.tag * 10;

        *s.out.borrow_mut() = Some(Capture {
            fallback: Rc::downgrade(&slot_a),
            rest_only: Rc::downgrade(&simple),
            rt_gen: runtime_commit_generation(),
            global_gen: commit_generation(),
        });
        el()
    }

    std::thread::spawn(|| {
        register_thread_rest_hook(on_thread_rest);
        register_thread_rest_hook(on_thread_rest);
        register_thread_trim_hook(on_thread_trim);
        register_thread_trim_hook(on_thread_trim);
        THREAD_RESTS.set(0);
        THREAD_TRIMS.set(0);

        // Outside an active Runtime view build: detached fallback store and global generation.
        assert_eq!(runtime_commit_generation(), commit_generation());
        assert!(!is_live_commit(0));

        let detached = runtime_slot_with_trim(FallbackSlot::default, Some(rest_initial), Some(trim_initial));
        detached.borrow_mut().tag = 999;
        let detached_again = runtime_slot_with_trim(FallbackSlot::default, Some(rest_ignored), Some(trim_ignored));
        assert!(Rc::ptr_eq(&detached, &detached_again));

        let detached_simple = runtime_slot(RestOnlySlot::default, Some(rest_only));
        detached_simple.borrow_mut().tag = 888;

        let cap_a: Rc<RefCell<Option<Capture>>> = Rc::new(RefCell::new(None));
        let cap_b: Rc<RefCell<Option<Capture>>> = Rc::new(RefCell::new(None));

        let mut rt_a = Runtime::new(
            ViewState { tag: 1, out: Rc::clone(&cap_a) },
            view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        let mut rt_b = Runtime::new(
            ViewState { tag: 2, out: Rc::clone(&cap_b) },
            view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );

        rt_a.frame(0.0);
        rt_b.frame(0.0);
        let global_b1 = cap_b.borrow().as_ref().unwrap().global_gen;
        rt_b.update(|s, _| s.tag = 22);
        rt_b.frame(0.0);

        // Detached fallback remains completely isolated from live runtimes.
        assert_eq!(runtime_commit_generation(), commit_generation());
        let cap_a_ref = cap_a.borrow();
        let cap_b_ref = cap_b.borrow();
        let a = cap_a_ref.as_ref().unwrap();
        let b = cap_b_ref.as_ref().unwrap();
        let a_slot = a.fallback.upgrade().unwrap();
        let b_slot = b.fallback.upgrade().unwrap();
        let a_simple = a.rest_only.upgrade().unwrap();
        let b_simple = b.rest_only.upgrade().unwrap();

        assert!(!Rc::ptr_eq(&detached, &a_slot));
        assert!(!Rc::ptr_eq(&detached, &b_slot));
        assert!(!Rc::ptr_eq(&a_slot, &b_slot));
        assert!(!Rc::ptr_eq(&detached_simple, &a_simple));
        assert!(!Rc::ptr_eq(&a_simple, &b_simple));

        assert_eq!(a.rt_gen, 1);
        assert_eq!(b.rt_gen, 2);
        assert!(is_live_commit(a.global_gen));
        assert!(is_live_commit(b.global_gen));
        assert!(!is_live_commit(global_b1));
        assert_eq!(a_slot.borrow().tag, 1);
        assert_eq!(b_slot.borrow().tag, 22);
        assert_eq!(a_simple.borrow().tag, 10);
        assert_eq!(b_simple.borrow().tag, 220);
        assert_eq!(detached.borrow().tag, 999);
        assert_eq!(detached_simple.borrow().tag, 888);

        let a_global = a.global_gen;
        let b_global = b.global_gen;
        drop(a_slot);
        drop(b_slot);
        drop(a_simple);
        drop(b_simple);
        let a_weak = a.fallback.clone();
        let b_weak = b.fallback.clone();
        let a_simple_weak = a.rest_only.clone();
        let b_simple_weak = b.rest_only.clone();
        drop(cap_a_ref);
        drop(cap_b_ref);

        // Trim fires only the initial trim callback on rt_b plus the deduplicated thread trim hook.
        rt_b.core_mut().trim_unused();
        assert_eq!(b_weak.upgrade().unwrap().borrow().trim_count, 1);
        assert_eq!(b_weak.upgrade().unwrap().borrow().last_trim_gen, Some(2));
        assert_eq!(a_weak.upgrade().unwrap().borrow().trim_count, 0);
        assert_eq!(detached.borrow().trim_count, 0);
        assert_eq!(THREAD_TRIMS.get(), 1);
        assert_eq!(THREAD_RESTS.get(), 0);

        // Resting rt_b while rt_a stays active runs rt_b's initial rest callbacks + thread trim hook.
        rt_b.rest();
        assert_eq!(b_weak.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(b_weak.upgrade().unwrap().borrow().last_rest_gen, Some(2));
        assert_eq!(b_simple_weak.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(b_simple_weak.upgrade().unwrap().borrow().last_rest_gen, Some(2));
        assert_eq!(a_weak.upgrade().unwrap().borrow().rest_count, 0);
        assert_eq!(detached.borrow().rest_count, 0);
        assert_eq!(THREAD_TRIMS.get(), 2);
        assert_eq!(THREAD_RESTS.get(), 0);

        // Resting rt_a puts every live runtime at rest, firing rt_a's rest callbacks + thread rest hook.
        rt_a.rest();
        assert_eq!(a_weak.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(a_weak.upgrade().unwrap().borrow().last_rest_gen, Some(1));
        assert_eq!(a_simple_weak.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(a_simple_weak.upgrade().unwrap().borrow().last_rest_gen, Some(1));
        assert_eq!(detached.borrow().rest_count, 0);
        assert_eq!(detached_simple.borrow().rest_count, 0);
        assert_eq!(THREAD_TRIMS.get(), 2);
        assert_eq!(THREAD_RESTS.get(), 1);

        // Dropping both runtimes releases their slots while detached slots survive untouched.
        drop(rt_a);
        drop(rt_b);
        assert!(a_weak.upgrade().is_none());
        assert!(b_weak.upgrade().is_none());
        assert!(a_simple_weak.upgrade().is_none());
        assert!(b_simple_weak.upgrade().is_none());
        assert_eq!(detached.borrow().tag, 999);
        assert_eq!(detached_simple.borrow().tag, 888);
        assert!(is_live_commit(b_global));
        assert!(!is_live_commit(a_global));
    })
    .join()
    .unwrap();
}
