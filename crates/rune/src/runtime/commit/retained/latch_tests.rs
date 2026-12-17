#![forbid(unsafe_code)]

//! Unit tests for the monotonic `USED_RETAINED_REGION` latch, lazy `RetainedRegistry` ingress
//! allocation, `Built::retained_siblings` planning, and empty `VirtualSpliceCheckpoint` no-ops.

use crate::el::virtual_list::VirtualList;
use crate::memo::retained::{RetainedNodeFlags, RetainedRegistry};
use crate::memo::{Built, el_has_retained};
use crate::{Cx, El, Env, RetainedRegion, Runtime, col, text};

use super::*;

#[test]
fn registry_ingress_is_allocated_lazily_on_first_mount() {
    struct State {
        region: Option<RetainedRegion>,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 60.0);
        if let Some(region) = s.region.as_ref() {
            root = root.child(
                region
                    .view("r", |_: &State, _: &mut Cx<State>| text("hi").size(200.0, 24.0))
                    .size(200.0, 24.0),
            );
        }
        root
    }

    let mut reg = RetainedRegistry::default();
    assert!(!reg.has_ingress_for_test());

    let mut rt = Runtime::new(State { region: None }, view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().commit.retained.has_ingress_for_test());

    let stamp = rt.core().retained_env_stamp();
    reg.commit_staged(RetainedNodeFlags::default, rt.core().frame.live.waker(), stamp);
    assert!(!reg.has_ingress_for_test(), "empty staging pass must not allocate ingress queue");

    rt.rest();
    assert!(!rt.core().commit.retained.has_ingress_for_test());

    let region = RetainedRegion::new();
    rt.update(|s, tx| {
        s.region = Some(region);
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().commit.retained.has_ingress_for_test());
    assert!(rt.state.region.as_ref().expect("region").is_mounted());
}

#[test]
fn built_retained_siblings_plan_tracks_fixed_retained_child() {
    let plain = col().child(text("a")).child(text("b"));
    assert!(!el_has_retained(&plain));
    let (plain_built, _) = Built::new(plain, 1.0, false, None);
    assert!(!plain_built.has_retained);
    assert!(plain_built.retained_siblings.is_none());

    let region = RetainedRegion::new();
    let with_retained = col()
        .child(text("before"))
        .child(region.view("slot", |_: &(), _: &mut Cx<()>| text("inner")).size(120.0, 24.0))
        .child(text("after"));
    assert!(el_has_retained(&with_retained));
    let (ret_built, _) = Built::new(with_retained, 1.0, false, None);
    assert!(crate::el::used::retained_region_used());
    assert!(retained_region_active());
    assert!(ret_built.has_retained);
    assert!(ret_built.retained_siblings.is_some());
}

#[test]
fn empty_virtual_splice_checkpoint_methods_are_noops() {
    let mut cp = VirtualSpliceCheckpoint::empty();
    let v = VirtualList::default();
    cp.promote_full("/list", &v);
    cp.record_measured_row("/list", &v, 0);
    cp.record_no_anchor("/list", &v, 0, true);

    let mut virtuals = HashMap::default();
    let mut recent = parked_virtuals::RecentVirtuals::default();
    let mut items = virtual_items::VirtualItemsState::default();
    let mut scrolls = HashMap::default();
    let mut touch = None;
    let mut resize = measure::ResizeProportions::default();
    let mut inputs = HashMap::default();
    let mut culled = HashSet::default();
    cp.rollback(
        &mut virtuals,
        &mut recent,
        &mut items,
        &mut scrolls,
        &mut touch,
        &mut resize,
        &mut inputs,
        &mut culled,
    );
    assert!(virtuals.is_empty());
    assert!(scrolls.is_empty());
    assert!(culled.is_empty());

    drop(VirtualSpliceCheckpoint::empty());
}

#[test]
fn finish_update_retained_only_splices_owned_and_falls_back_when_dirtied() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        count: u32,
        ext: u32,
        region: RetainedRegion,
        region2: RetainedRegion,
        unmounted: RetainedRegion,
        root_views: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.set(s.root_views.get() + 1);
        col()
            .size(200.0, 80.0)
            .child(text(format!("ext={}", s.ext)).key("ext").size(200.0, 20.0))
            .child(
                s.region
                    .view("r", |s: &State, _| {
                        text(format!("c={}", s.count)).key("cnt").size(200.0, 24.0)
                    })
                    .size(200.0, 24.0),
            )
            .child(
                s.region2
                    .view("r2", |_: &State, _| text("r2").key("cnt2").size(200.0, 20.0))
                    .size(200.0, 20.0),
            )
    }

    let make = || {
        let root_views = Rc::new(Cell::new(0));
        let rt = Runtime::new(
            State {
                count: 0,
                ext: 0,
                region: RetainedRegion::new(),
                region2: RetainedRegion::new(),
                unmounted: RetainedRegion::new(),
                root_views: Rc::clone(&root_views),
            },
            view,
            (200.0, 80.0),
            Env::new(true, 1.0),
        );
        (rt, root_views)
    };

    let (mut rt, root_views) = make();
    let (mut rt2, _) = make();
    rt.frame(0.0);
    rt2.frame(0.0);
    assert_eq!(root_views.get(), 1);
    assert!(!rt.core().commit.dirty);

    // 1. Owned retained-only update keeps root clean and splices on the next frame.
    rt.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.retained_only(s.region.token());
    });
    assert!(!rt.core().commit.dirty, "owned retained_only must not dirty root commit");
    assert!(rt.stale());
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 1, "owned retained_only must skip root view()");
    assert_eq!(rt.retained_stats().splices, 1);

    // 2. Unmounted token alone falls back to dirtying root.
    rt.update(|s, tx| {
        s.ext += 1;
        tx.instant();
        tx.retained_only(s.unmounted.token());
    });
    assert!(rt.core().commit.dirty, "unmounted token must dirty root commit");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 2);

    // 3. Owned + unmounted token falls back to dirtying root.
    rt.update(|s, tx| {
        s.ext += 1;
        tx.instant();
        tx.retained_only(s.region.token());
        tx.invalidate_region(s.unmounted.token());
    });
    assert!(rt.core().commit.dirty, "mixed owned + unmounted tokens must dirty root commit");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 3);

    // 4. Owned + foreign-window token falls back to dirtying root.
    let foreign = rt2.state.region.token();
    rt.update(|s, tx| {
        s.ext += 1;
        tx.instant();
        tx.retained_only(s.region.token());
        tx.invalidate_region(foreign);
    });
    assert!(rt.core().commit.dirty, "foreign-window token must dirty root commit");
    rt.frame(1.0 / 60.0);
    rt2.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 4);

    // 5. Pick read callback without `live_only` dirties root (`picks_dirtied`).
    rt.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.retained_only(s.region.token());
        tx.element_at(10.0, 10.0, |st: &mut State, _, _| {
            st.ext += 1;
        });
    });
    assert!(rt.core().commit.dirty, "non-live pick read must dirty root commit");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 5);

    // 6. `live_only` pick read queueing a foreign token dirties during `latch_after_picks`.
    let foreign2 = rt2.state.region.token();
    rt.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.retained_only(s.region.token());
        tx.element_at(10.0, 10.0, move |_: &mut State, _, tx| {
            tx.live_only();
            tx.invalidate_region(foreign2);
        });
    });
    assert!(rt.core().commit.dirty, "latch-dirtied foreign token must dirty root commit");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 6);

    // 7. `live_only` + owned `retained_only` still keeps root clean and splices.
    rt.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.live_only();
        tx.retained_only(s.region.token());
    });
    assert!(!rt.core().commit.dirty);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 6);

    // 8. `live_only` pick read replacing `tx` and dropping `retained_invalidations` dirties root.
    rt.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.retained_only(s.region.token());
        tx.element_at(10.0, 10.0, |_: &mut State, _, tx| {
            *tx = crate::Tx::default();
            tx.live_only();
        });
    });
    assert!(rt.core().commit.dirty, "pick read dropping retained_invalidations must dirty root");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 7);

    // 9. `live_only` pick read swapping `retained_invalidations` to a different owned region dirties root.
    let other_owned = rt.state.region2.token();
    rt.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.retained_only(s.region.token());
        tx.element_at(10.0, 10.0, move |_: &mut State, _, tx| {
            *tx = crate::Tx::default();
            tx.live_only();
            tx.invalidate_region(other_owned);
        });
    });
    assert!(rt.core().commit.dirty, "pick read swapping retained_invalidations must dirty root");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 8);

    // 10. `live_only` pick read keeping the requested owned invalidation stays retained-only.
    rt.update(|s, tx| {
        s.count += 1;
        tx.instant();
        tx.retained_only(s.region.token());
        tx.element_at(10.0, 10.0, |_: &mut State, _, tx| {
            tx.live_only();
        });
    });
    assert!(!rt.core().commit.dirty, "live_only pick read keeping token stays retained-only");
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 8);
}
