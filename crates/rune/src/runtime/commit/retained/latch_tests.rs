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
    let mut virtual_focus = None;
    let mut culled = HashSet::default();
    cp.rollback(
        &mut virtuals,
        &mut recent,
        &mut items,
        &mut scrolls,
        &mut touch,
        &mut resize,
        &mut inputs,
        &mut virtual_focus,
        &mut culled,
    );
    assert!(virtuals.is_empty());
    assert!(scrolls.is_empty());
    assert!(virtual_focus.is_none());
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

#[test]
fn retained_splice_reuses_nested_memo_nodes_taffy_and_text_layout() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        tick: u32,
        insert_above: bool,
        region: RetainedRegion,
        root_views: Rc<Cell<usize>>,
        memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.set(s.root_views.get() + 1);
        let builds = Rc::clone(&s.memo_builds);
        let host = s
            .region
            .view("panel", move |st: &State, _| {
                let b = Rc::clone(&builds);
                let mut wrap = col().key("wrap").w_full().h_full().gap(2.0);
                if st.insert_above {
                    wrap = wrap.child(crate::el().key("extra").size(20.0, 10.0).fill(crate::Color::WHITE));
                }
                let cached = crate::memo::memo("cached-block", 1u64, move || {
                    b.set(b.get() + 1);
                    col()
                        .size(160.0, 32.0)
                        .child(crate::el().key("c-box").size(12.0, 12.0).fill(crate::Color::WHITE))
                        .child(
                            text("Static memo text")
                                .key("c-txt")
                                .size(160.0, 18.0)
                                .font(crate::TextStyle::new(13.0, 400.0))
                                .color(crate::Color::WHITE),
                        )
                });
                wrap.child(cached).child(
                    text(format!("tick {}", st.tick))
                        .key("dyn-txt")
                        .size(160.0, 18.0)
                        .font(crate::TextStyle::new(13.0, 400.0))
                        .color(crate::Color::WHITE),
                )
            })
            .size(200.0, 100.0);
        col().key("root").size(240.0, 140.0).child(host)
    }

    let root_views = Rc::new(Cell::new(0));
    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            tick: 0,
            insert_above: false,
            region: RetainedRegion::new(),
            root_views: Rc::clone(&root_views),
            memo_builds: Rc::clone(&memo_builds),
        },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    assert_eq!(root_views.get(), 1);
    assert_eq!(memo_builds.get(), 1);

    let find = |rt: &Runtime<State>, key: &str| {
        let n = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .expect("expected node");
        (n.id, n.taffy, n.rebuilt(), n.text_layout().and_then(|l| l.single()).cloned())
    };
    let (memo_id0, memo_slot0, _, _) = find(&rt, "cached-block");
    let (box_id0, box_slot0, _, _) = find(&rt, "c-box");
    let (txt_id0, txt_slot0, _, txt_layout0) = find(&rt, "c-txt");
    let txt_layout0 = txt_layout0.expect("cached text laid out on initial frame");

    // 1. In-place retained splice with a changed sibling reuses the nested memo verbatim.
    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 1);
    assert_eq!(memo_builds.get(), 1);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    // In-place retained splice leaves untouched exterior root + host in place without
    // clearing their `REBUILT` flag; only the 3 moved nested memo nodes count as reused.
    assert!(
        rt.core().commit.memo_reuse.last_reused_nodes >= 3,
        "expected 3 nested memo nodes reused (root + host stay in place), got {}",
        rt.core().commit.memo_reuse.last_reused_nodes,
    );
    let (memo_id1, memo_slot1, memo_rebuilt1, _) = find(&rt, "cached-block");
    let (box_id1, box_slot1, box_rebuilt1, _) = find(&rt, "c-box");
    let (txt_id1, txt_slot1, txt_rebuilt1, txt_layout1) = find(&rt, "c-txt");
    assert_eq!((memo_id1, memo_slot1, memo_rebuilt1), (memo_id0, memo_slot0, false));
    assert_eq!((box_id1, box_slot1, box_rebuilt1), (box_id0, box_slot0, false));
    assert_eq!((txt_id1, txt_slot1, txt_rebuilt1), (txt_id0, txt_slot0, false));
    assert!(
        Rc::ptr_eq(&txt_layout0, txt_layout1.as_ref().expect("kept text layout")),
        "nested memo text layout must stay untouched without re-laying out",
    );
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);

    // 2. Inserting a sibling above shifts the nested memo's preorder index and still reuses it;
    // a follow-up splice verifies `commit_flattened` rebased the shifted entry accurately.
    for (step, insert_above, tick) in [(2u64, true, 2u32), (3u64, true, 3u32)] {
        rt.update_retained(|s, tx| {
            s.insert_above = insert_above;
            s.tick = tick;
            tx.instant();
            s.region.invalidate();
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.retained_stats().splices, step);
        assert_eq!(rt.retained_stats().fallbacks, 0);
        assert_eq!(memo_builds.get(), 1);
        let (mid, mslot, mrebuilt, _) = find(&rt, "cached-block");
        let (tid, tslot, trebuilt, tlayout) = find(&rt, "c-txt");
        assert_eq!((mid, mslot, mrebuilt), (memo_id0, memo_slot0, false));
        assert_eq!((tid, tslot, trebuilt), (txt_id0, txt_slot0, false));
        assert!(Rc::ptr_eq(&txt_layout0, tlayout.as_ref().expect("kept text layout after shift")));
        assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    }
}

#[test]
fn retained_splice_fallback_restores_moved_nested_memo_cleanly() {
    use std::cell::Cell;
    use std::collections::HashSet as StdHashSet;
    use std::rc::Rc;

    struct State {
        sib_h: f32,
        region: RetainedRegion,
        root_views: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.set(s.root_views.get() + 1);
        // Auto-height host: growing `sib_h` forces `LayoutBoundsChanged` fallback after flattening
        // has already moved `stable-memo` from `old_nodes` into `new_nodes`.
        let host = s
            .region
            .view("auto-host", |st: &State, _| {
                col()
                    .key("body")
                    .w(180.0)
                    .child(crate::memo::memo("stable-memo", 1u64, || {
                        col()
                            .size(180.0, 24.0)
                            .child(
                                text("Preserved on rollback")
                                    .key("stable-txt")
                                    .size(180.0, 20.0)
                                    .font(crate::TextStyle::new(13.0, 400.0))
                                    .color(crate::Color::WHITE),
                            )
                    }))
                    .child(crate::el().key("grower").size(180.0, st.sib_h).fill(crate::Color::WHITE))
            })
            .w(180.0);
        col()
            .key("root")
            .size(220.0, 200.0)
            .child(host)
            .child(crate::el().key("below").size(180.0, 20.0).fill(crate::Color::WHITE))
    }

    let root_views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            sib_h: 16.0,
            region: RetainedRegion::new(),
            root_views: Rc::clone(&root_views),
        },
        view,
        (220.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(root_views.get(), 1);

    rt.update_retained(|s, tx| {
        s.sib_h = 64.0;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), 2, "bounds change must fall back to root view()");
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(crate::RetainedFallbackReason::LayoutBoundsChanged),
    );
    let tree = &rt.core().tree;
    assert_eq!(tree.node_index.len(), tree.nodes.len());
    let mut seen = StdHashSet::new();
    for (i, n) in tree.nodes.iter().enumerate() {
        assert!(!n.is_moved_stub(), "restored tree must contain no moved_stub at {i}");
        assert!(seen.insert(n.id), "duplicate NodeId {:?} after fallback rollback", n.id);
        assert_eq!(tree.node_index.get(&n.id).copied(), Some(i));
    }
    let stable_el = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("stable-txt"))
        .expect("stable-txt restored");
    assert_eq!(stable_el.text.as_deref(), Some("Preserved on rollback"));
}

#[test]
fn retained_splice_cannot_steal_flattened_memo_from_sibling_region() {
    use std::cell::RefCell;
    use std::collections::HashSet as StdHashSet;

    struct State {
        phase: u8,
        left: RetainedRegion,
        right: RetainedRegion,
        left_captured: RefCell<Option<El>>,
        right_captured: RefCell<Option<El>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let left_el = s
            .left
            .view("left", |st: &State, _| match st.phase {
                0 => {
                    let m = crate::memo::memo("shared", 1u64, || {
                        col()
                            .size(80.0, 20.0)
                            .child(text("LEFT").key("l-txt").size(80.0, 20.0))
                    });
                    *st.left_captured.borrow_mut() = Some(m.clone());
                    col().key("l-wrap").w_full().h_full().child(m)
                }
                1 => {
                    let stolen = st.right_captured.borrow().clone().expect("right captured");
                    col().key("l-wrap").w_full().h_full().child(stolen)
                }
                _ => col()
                    .key("l-wrap")
                    .w_full()
                    .h_full()
                    .child(crate::el().key("l-empty").size(40.0, 10.0)),
            })
            .size(120.0, 60.0);
        let right_el = s
            .right
            .view("right", |st: &State, _| {
                if st.phase == 2 {
                    let stolen = st.left_captured.borrow().clone().expect("left captured");
                    col().key("r-wrap").w_full().h_full().child(stolen)
                } else {
                    let m = crate::memo::memo("shared", 1u64, || {
                        col()
                            .size(80.0, 20.0)
                            .child(text("RIGHT").key("r-txt").size(80.0, 20.0))
                    });
                    *st.right_captured.borrow_mut() = Some(m.clone());
                    col().key("r-wrap").w_full().h_full().child(m)
                }
            })
            .size(120.0, 60.0);
        crate::row().key("root").size(260.0, 80.0).child(left_el).child(right_el)
    }

    let mut rt = Runtime::new(
        State {
            phase: 0,
            left: RetainedRegion::new(),
            right: RetainedRegion::new(),
            left_captured: RefCell::new(None),
            right_captured: RefCell::new(None),
        },
        view,
        (260.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find_under = |rt: &Runtime<State>, prefix: &str, key: &str| {
        let n = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.path.as_str().contains(prefix) && n.key.as_deref() == Some(key))
            .expect("expected node");
        (n.id, n.taffy)
    };
    let (left_id0, _) = find_under(&rt, "left", "shared");
    let (right_id0, right_slot0) = find_under(&rt, "right", "shared");

    // 1. Dirty `left` renders a clone of untouched `right`'s memo `Built`: must not steal `right`.
    rt.update_retained(|s, tx| {
        s.phase = 1;
        tx.instant();
        s.left.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    let (left_id1, left_slot1) = find_under(&rt, "left", "shared");
    let (right_id1, right_slot1) = find_under(&rt, "right", "shared");
    assert_eq!((right_id1, right_slot1), (right_id0, right_slot0));
    assert_ne!(left_id1, right_id0);
    assert_ne!(left_slot1, right_slot0);
    let ids: StdHashSet<_> = rt.core().tree.nodes.iter().map(|n| n.id).collect();
    assert_eq!(ids.len(), rt.core().tree.nodes.len());

    // 2. Restore phase 0 via full rebuild so `left` owns `left_captured`'s `FlattenedMemo`, then
    // dirty BOTH regions in one splice where `left` drops it and `right` renders a clone of it.
    rt.update(|s, tx| {
        s.phase = 0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let (left_id2, left_slot2) = find_under(&rt, "left", "shared");
    assert_eq!(left_id2, left_id0);

    rt.update_retained(|s, tx| {
        s.phase = 2;
        tx.instant();
        s.left.invalidate();
        s.right.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    let (right_id2, right_slot2) = find_under(&rt, "right", "shared");
    assert_ne!(right_id2, left_id2);
    assert_ne!(right_slot2, left_slot2);
    let ids: StdHashSet<_> = rt.core().tree.nodes.iter().map(|n| n.id).collect();
    assert_eq!(ids.len(), rt.core().tree.nodes.len());
}

#[test]
fn exterior_above_and_span_y_targeting_exterior_anchor_keep_subtree_layout() {
    struct State {
        tick: u32,
        region: RetainedRegion,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host = s
            .region
            .view("island", |st: &State, _| {
                text(format!("v={}", st.tick))
                    .key("lbl")
                    .size(160.0, 20.0)
                    .font(crate::TextStyle::new(13.0, 400.0))
                    .color(crate::Color::WHITE)
            })
            .size(180.0, 32.0);
        let mut root = col()
            .key("root")
            .size(400.0, 400.0)
            .child(host)
            .child(crate::el().key("ext-anchor").size(80.0, 24.0).fill(crate::Color::WHITE))
            .child(
                crate::el()
                    .key("ext-tip")
                    .size(48.0, 16.0)
                    .fill(crate::Color::WHITE)
                    .above("ext-anchor", 4.0),
            )
            .child(
                crate::el()
                    .key("ext-band")
                    .pin(Some(0.0), Some(0.0), Some(0.0), None)
                    .span_y_of("ext-anchor")
                    .fill(crate::Color::WHITE),
            );
        for i in 0..80 {
            root = root.child(
                crate::el()
                    .key(format!("filler-{i}"))
                    .size(100.0, 4.0)
                    .fill(crate::Color::WHITE),
            );
        }
        root
    }

    let make = || {
        let mut rt = Runtime::new(
            State {
                tick: 0,
                region: RetainedRegion::new(),
            },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };
    let mut rt_iso = make();
    let mut rt_full = make();

    rt_iso.stats.layout_nodes = 0;
    rt_iso.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt_iso.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);

    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    if rt_iso.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 16,
            "unrelated exterior above/span_y_of must keep subtree layout, got {} of {}",
            rt_iso.stats.layout_nodes,
            rt_iso.core().tree.nodes.len(),
        );
    }
    let iso_nodes = &rt_iso.core().tree.nodes;
    let full_nodes = &rt_full.core().tree.nodes;
    assert_eq!(iso_nodes.len(), full_nodes.len());
    for i in 0..iso_nodes.len() {
        assert_eq!(rt_iso.node_target(i).map(f32::to_bits), rt_full.node_target(i).map(f32::to_bits));
    }
}

#[test]
fn retained_memo_cache_index_skips_global_scan_and_tracks_unmounts() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        tick: u32,
        show_tab_a: bool,
        show_inner: bool,
        region: RetainedRegion,
        tab_a_builds: Rc<Cell<usize>>,
        always_builds: Rc<Cell<usize>>,
        keep_builds: Rc<Cell<usize>>,
        drop_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").size(240.0, 120.0);
        if s.show_tab_a {
            let b = Rc::clone(&s.tab_a_builds);
            root = root.child(crate::memo::memo("tab-a", 0u32, move || {
                b.set(b.get() + 1);
                text("tab-a").size(60.0, 16.0)
            }));
        }
        let ab = Rc::clone(&s.always_builds);
        root = root.child(crate::memo::memo("always", 0u32, move || {
            ab.set(ab.get() + 1);
            text("always").size(60.0, 16.0)
        }));
        let kb = Rc::clone(&s.keep_builds);
        let db = Rc::clone(&s.drop_builds);
        root.child(
            s.region
                .view("reg", move |st: &State, _| {
                    let kb = Rc::clone(&kb);
                    let mut c = col().key("reg-body").w_full().h_full().child(
                        crate::memo::memo("keep", 0u32, move || {
                            kb.set(kb.get() + 1);
                            text("keep").size(60.0, 16.0)
                        }),
                    );
                    if st.show_inner {
                        let db = Rc::clone(&db);
                        c = c.child(crate::memo::memo("drop-me", 0u32, move || {
                            db.set(db.get() + 1);
                            text("drop-me").size(60.0, 16.0)
                        }));
                    }
                    c.child(text(format!("{}", st.tick)).key("cnt").size(40.0, 16.0))
                })
                .size(200.0, 80.0),
        )
    }

    let (tab_a_builds, always_builds, keep_builds, drop_builds) = (
        Rc::new(Cell::new(0)),
        Rc::new(Cell::new(0)),
        Rc::new(Cell::new(0)),
        Rc::new(Cell::new(0)),
    );
    let mut rt = Runtime::new(
        State {
            tick: 0,
            show_tab_a: true,
            show_inner: true,
            region: RetainedRegion::new(),
            tab_a_builds: Rc::clone(&tab_a_builds),
            always_builds: Rc::clone(&always_builds),
            keep_builds: Rc::clone(&keep_builds),
            drop_builds: Rc::clone(&drop_builds),
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo.live_len(), 4);

    // Move `tab-a` cold on a full commit.
    rt.update(|s, tx| {
        s.show_tab_a = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.memo.live_len(), 3);
    assert_ne!(rt.core().commit.memo.entries["tab-a"].cold.cold_since, 0);
    let since_before = rt.core().commit.memo.last_since;

    // Steady retained splice keeps all nested memos live, leaves `tab-a` cold, and preserves
    // `last_since` without scanning exterior entries.
    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.memo.last_since, since_before);
    assert_eq!(rt.core().commit.memo.live_len(), 3);
    assert_ne!(rt.core().commit.memo.entries["tab-a"].cold.cold_since, 0);
    assert_eq!(rt.core().commit.memo.entries["always"].cold.cold_since, 0);
    if procwatch::gauges_enabled() {
        assert_eq!(
            rt.core().commit.memo.gauges.cold_bytes(),
            rt.core().commit.memo.cold_bytes() as usize,
        );
    }

    // Removing a conditional nested memo inside the dirty region transitions it to cold while
    // keeping exterior live memos alive; `rest()` flushes both cold entries only.
    rt.update_retained(|s, tx| {
        s.show_inner = false;
        s.tick = 2;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.memo.live_len(), 2);
    assert_eq!(rt.core().commit.memo.entries["always"].cold.cold_since, 0);
    rt.rest();
    assert_eq!(rt.core().commit.memo.len(), 2);

    rt.update(|s, tx| {
        s.show_tab_a = true;
        s.show_inner = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(tab_a_builds.get(), 2);
    assert_eq!(drop_builds.get(), 2);
    assert_eq!(always_builds.get(), 1);
    assert_eq!(keep_builds.get(), 1);
}

#[test]
fn enter_before_enter_retained_does_not_skip_full_keep_since() {
    use crate::memo::{MemoCache, enter, enter_retained, in_retained_region, memo};

    let enter_full = |cache: MemoCache| {
        enter(
            cache,
            Env::new(true, 1.0),
            crate::SystemAccent::DEFAULT,
            false,
            false,
            false,
            0,
            true,
            [0; 6],
            (200.0, 200.0),
            crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)),
            false,
            false,
            None,
            crate::runtime::layout_read::LayoutRects::default(),
        )
    };
    let enter_ret = |cache: MemoCache, dirty: &HashSet<u64>| {
        enter_retained(
            cache,
            dirty,
            Env::new(true, 1.0),
            crate::SystemAccent::DEFAULT,
            false,
            false,
            false,
            0,
            true,
            [0; 6],
            (200.0, 200.0),
            crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)),
            false,
            false,
            None,
            crate::runtime::layout_read::LayoutRects::default(),
        )
    };

    let mut cache = MemoCache::default();
    let since1 = cache.next_pass();
    let g = enter_full(cache);
    drop(memo("ext-keep", 0u32, crate::el));
    drop(memo("ext-drop", 0u32, crate::el));
    drop(in_retained_region(7, || memo("reg-keep", 0u32, crate::el)));
    cache = g.finish().0;
    cache.keep_since(since1, 1.0);
    assert_eq!(cache.live_len(), 3);

    // Full `enter()` at `since2` omits `ext-drop`; a subsequent `enter_retained()` at `since2 + 1`
    // before `keep_since(since2)` must not bypass the full retention scan.
    let since2 = cache.next_pass();
    let g = enter_full(cache);
    drop(memo("ext-keep", 0u32, crate::el));
    drop(in_retained_region(7, || memo("reg-keep", 0u32, crate::el)));
    cache = g.finish().0;

    let mut dirty = HashSet::default();
    dirty.insert(7u64);
    let g = enter_ret(cache, &dirty);
    drop(in_retained_region(7, || memo("reg-keep", 0u32, crate::el)));
    cache = g.finish().0;

    cache.keep_since(since2, 2.0);
    assert_eq!(cache.live_len(), 2);
    assert_eq!(cache.entries["ext-keep"].cold.cold_since, 0);
    assert_ne!(
        cache.entries["ext-drop"].cold.cold_since, 0,
        "memo unmounted by earlier enter() must move to cold when retained_keep_pass > since",
    );
    assert!(cache.flush_cold());
    assert!(!cache.entries.contains_key("ext-drop"));
}
