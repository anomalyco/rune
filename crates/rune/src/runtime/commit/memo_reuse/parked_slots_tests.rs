//! Residency, warm-unpark, and focus-callback eviction tests for detached `PARKED` `LayoutStore` slots.

#![forbid(unsafe_code)]

use super::MIN_PARK_LEN;
use super::tests::{TabState, step_both, tab_view};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, el, memo, text_input};

#[test]
fn parked_slots_stay_resident_across_unrelated_commits_warm_unpark_and_evict() {
    let init = |use_memo| TabState {
        use_memo,
        active_tab: 0,
        tab_outer_ver: 0,
        tick: 0,
        inert: false,
    };
    let mut rt_m = Runtime::new(init(true), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(init(false), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "init-0", |_| {});
    assert_eq!(rt_m.commit.layout.parked_count(), 0);

    // Park Tab 0 by switching to Tab 1.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "park-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    let parked_nodes = rt_m.commit.memo_reuse.parked.total_nodes();
    assert!(parked_nodes >= MIN_PARK_LEN);
    assert_eq!(rt_m.commit.layout.parked_count(), parked_nodes);
    assert_eq!(rt_m.commit.layout.staged_parked_count(), 0);
    assert!(rt_m.commit.memo_reuse.parked.all_slots_parked_in(&rt_m.commit.layout, &rt_m.tree));

    // Several unrelated commits on Tab 1 leave Tab 0's PARKED slots resident and intact.
    for i in 0..4u32 {
        step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, &format!("unrelated-{i}"), |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.tick += 1;
            });
        });
        assert_eq!(rt_m.commit.layout.parked_count(), parked_nodes);
        assert!(rt_m.commit.memo_reuse.parked.all_slots_parked_in(&rt_m.commit.layout, &rt_m.tree));
    }

    // Warm unpark Tab 0 -> splices cleanly with exact tree parity while parking Tab 1.
    let cap_before = rt_m.commit.layout.storage_stats().slot_capacity;
    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "warm-unpark-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices_before + 1);
    assert!(rt_m.commit.layout.storage_stats().slot_capacity <= cap_before);
    assert_eq!(
        rt_m.commit.layout.parked_count(),
        rt_m.commit.memo_reuse.parked.total_nodes(),
    );

    // rest() and release_hidden() release all parked LayoutStore slots with zero leak.
    rt_m.rest();
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt_m.commit.layout.parked_count(), 0);
    assert_eq!(rt_m.commit.layout.staged_parked_count(), 0);
    assert_eq!(rt_m.commit.layout.live_count(), rt_m.tree.present_count());

    rt_m.update(|s, tx| {
        tx.instant();
        s.active_tab = 1;
    });
    rt_m.frame(1.0 / 60.0);
    assert!(rt_m.commit.layout.parked_count() >= MIN_PARK_LEN);
    rt_m.core_mut().release_hidden();
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt_m.commit.layout.parked_count(), 0);
    assert_eq!(rt_m.commit.layout.resident_count(), 0);
}

#[test]
fn focus_change_evict_memos_releases_parked_layout_slots() {
    struct FocusState {
        active_tab: usize,
        edit: TextEdit,
        focus_fired: bool,
    }

    fn view(s: &FocusState, _: &mut Cx<FocusState>) -> El {
        let tab = s.active_tab;
        let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("focus-target")
            .size(160.0, 28.0)
            .on_edit(|st: &mut FocusState| &mut st.edit)
            .on_focus_change(|st: &mut FocusState, focused, tx| {
                if focused {
                    st.focus_fired = true;
                    tx.invalidate_memos_by_prefix("tab-0");
                }
            });
        let pane = memo(format!("tab-{tab}"), tab, || {
            col()
                .w_full()
                .children((0..8usize).map(|i| el().size(20.0, 12.0).key(format!("r-{i}"))))
        });
        col().key("root").w_full().h_full().children([field, pane])
    }

    let mut rt = Runtime::new(
        FocusState { active_tab: 0, edit: TextEdit::new(""), focus_fired: false },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Park Tab 0 while switching to Tab 1.
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
    assert!(rt.commit.layout.parked_count() >= MIN_PARK_LEN);
    assert_eq!(rt.commit.layout.parked_count(), rt.commit.memo_reuse.parked.total_nodes());

    // Request focus so `sync_requested_focus` fires `on_focus_change` and evicts `tab-0` while
    // `measured` holds the layout store. Must release `PARKED` slots with zero leak or assert panic.
    rt.update(|_, tx| {
        tx.instant();
        tx.focus("focus-target", false);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.focus_fired, "on_focus_change must fire during sync_requested_focus");
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.total_nodes(), 0);
    assert_eq!(rt.commit.layout.parked_count(), 0);
    assert_eq!(rt.commit.layout.staged_parked_count(), 0);
    assert_eq!(rt.commit.layout.live_count(), rt.tree.present_count());

    // Returning to Tab 0 rebuilds cleanly without stale parked slots.
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.layout.live_count(), rt.tree.present_count());
    assert_eq!(rt.commit.layout.parked_count(), rt.commit.memo_reuse.parked.total_nodes());
}

#[test]
fn compaction_with_parked_tabs_preserves_slots_and_warm_splices() {
    struct CompactState {
        use_memo: bool,
        active_tab: usize,
        filler: usize,
    }

    fn view(s: &CompactState, _: &mut Cx<CompactState>) -> El {
        let tab = s.active_tab;
        let build = || {
            col()
                .w_full()
                .children((0..8usize).map(|i| el().size(20.0, 12.0).key(format!("r-{i}"))))
        };
        let pane = if s.use_memo {
            memo(format!("ctab-{tab}"), tab, build)
        } else {
            build().key(format!("ctab-{tab}"))
        };
        let filler = (0..s.filler).map(|i| el().size(2.0, 2.0).key(format!("f-{i}")));
        col().key("root").w_full().h_full().child(pane).children(filler)
    }

    let make = |use_memo| CompactState { use_memo, active_tab: 0, filler: 400 };
    let mut rt_m = Runtime::new(make(true), view, (360.0, 240.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(make(false), view, (360.0, 240.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "compact-init", |_| {});
    let cap_before = rt_m.tree.slot_cap();

    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "compact-park-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
            s.filler = 0;
        });
    });
    rt_m.core_mut()
        .compact_layout_and_tree(crate::runtime::commit::compact::CompactMode::TrimAtRest);
    assert!(rt_m.tree.slot_cap() < cap_before, "compaction must shrink slot_cap");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    assert_eq!(rt_m.tree.parked_count(), rt_m.commit.layout.parked_count());
    assert_eq!(rt_m.tree.parked_count(), rt_m.commit.memo_reuse.parked.total_nodes());
    assert!(rt_m.commit.memo_reuse.parked.all_slots_parked_in(&rt_m.commit.layout, &rt_m.tree));

    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "compact-unpark-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices_before + 1);
    assert_eq!(rt_m.tree.parked_count(), rt_m.commit.layout.parked_count());
}

#[test]
fn compact_alive_preserves_parked_node_table_indices() {
    use crate::Spring;
    let tab0_spring = Spring::new(0.77, 0.23);

    struct TableState {
        use_memo: bool,
        active_tab: usize,
    }

    fn view(s: &TableState, _: &mut Cx<TableState>) -> El {
        let body = if s.active_tab == 0 {
            let build = || {
                col()
                    .motion(Spring::new(0.77, 0.23))
                    .children((0..6usize).map(|i| el().size(12.0, 12.0).key(format!("t-{i}"))))
            };
            if s.use_memo { memo("tab0-box", 0u32, build) } else { build().key("tab0-box") }
        } else {
            el().key("plain-tab-1").size(12.0, 12.0)
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt_m = Runtime::new(
        TableState { use_memo: true, active_tab: 0 },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        TableState { use_memo: false, active_tab: 0 },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    for i in 0..140u32 {
        let _ = rt_m.tree.tables.intern_motion(Spring::new(0.30 + i as f32 * 0.002, 0.1));
    }
    step_both(&mut rt_m, &mut rt_f, 0.0, "tbl-init", |_| {});
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "tbl-park-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    assert!(rt_m.tree.tables.needs_compact());
    rt_m.tree.maybe_compact_tables();
    assert!(!rt_m.tree.tables.needs_compact());
    assert!(rt_m.tree.tables.table_lens().0 < 10);

    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "tbl-unpark-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices_before + 1);
    let slot = rt_m
        .tree
        .find_present_slot(|n| n.key.as_deref() == Some("tab0-box"))
        .expect("tab0-box present");
    assert_eq!(rt_m.tree.tables.node_motion(rt_m.tree.node(slot)), tab0_spring);
}

#[test]
fn partial_adoption_frees_parked_descendants_without_leak() {
    struct AdoptState {
        mode: u8,
    }

    fn view(s: &AdoptState, _: &mut Cx<AdoptState>) -> El {
        let body = match s.mode {
            0 => memo("adopt-tab", 0u32, || {
                col()
                    .key("adopt-tab")
                    .children((0..8usize).map(|i| el().size(10.0, 10.0).key(format!("c-{i}"))))
            }),
            1 => el().key("other-tab").size(10.0, 10.0),
            _ => el().key("adopt-tab").size(10.0, 10.0),
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt = Runtime::new(AdoptState { mode: 0 }, view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let root_id = rt
        .tree
        .find_present_slot(|n| n.key.as_deref() == Some("adopt-tab"))
        .map(|s| rt.tree.node(s).id)
        .expect("adopt-tab mounted");

    rt.update(|s, tx| {
        tx.instant();
        s.mode = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
    assert_eq!(rt.tree.parked_count(), 9);
    assert_eq!(rt.commit.layout.parked_count(), 9);

    // Replace with an unmemoized node sharing the exact same key/path, adopting the parked root
    // slot without splicing; evict_invalid_slots must release all 8 parked descendants too.
    rt.update(|s, tx| {
        tx.instant();
        s.mode = 2;
    });
    rt.frame(1.0 / 60.0);
    let adopted_slot = rt
        .tree
        .find_present_slot(|n| n.key.as_deref() == Some("adopt-tab"))
        .expect("adopt-tab remounted");
    assert_eq!(rt.tree.node(adopted_slot).id, root_id);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.total_nodes(), 0);
    assert_eq!(rt.commit.layout.parked_count(), 0);
    assert_eq!(rt.tree.parked_count(), 0);
    assert_eq!(rt.commit.layout.live_count(), rt.tree.present_count());
}

#[test]
fn warm_tab_switch_reuses_slots_and_headers_without_slot_growth() {
    let init = |use_memo| TabState {
        use_memo,
        active_tab: 0,
        tab_outer_ver: 0,
        tick: 0,
        inert: false,
    };
    let mut rt_m = Runtime::new(init(true), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(init(false), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "warm-init", |_| {});
    for (step, tab) in [(1, 1), (2, 0), (3, 1)] {
        step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, &format!("warmup-{step}"), |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = tab;
            });
        });
    }

    let slot_cap = rt_m.tree.slot_cap();
    let slots_buf_cap = rt_m.tree.slots_capacity_for_test();
    let layout_cap = rt_m.commit.layout.storage_stats().slot_capacity;
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    let reuses0 = rt_m.commit.memo_reuse.parked.core_reuse_count();

    for (step, tab) in [(0, 0), (1, 1), (2, 0), (3, 1)] {
        step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, &format!("steady-{step}"), |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = tab;
            });
        });
        assert_eq!(rt_m.tree.slot_cap(), slot_cap, "steady switch must not grow slot_cap");
        assert_eq!(
            rt_m.tree.slots_capacity_for_test(),
            slots_buf_cap,
            "steady switch must not reallocate TreeState::slots"
        );
        assert_eq!(
            rt_m.commit.layout.storage_stats().slot_capacity,
            layout_cap,
            "steady switch must not reallocate LayoutStore slots"
        );
        assert_eq!(rt_m.tree.parked_count(), rt_m.commit.layout.parked_count());
        assert_eq!(rt_m.tree.parked_count(), rt_m.commit.memo_reuse.parked.total_nodes());
        assert_eq!(rt_m.commit.memo_reuse.parked.retained_text_layout_count(&rt_m.tree), 0);
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0 + 4);
    assert_eq!(rt_m.commit.memo_reuse.parked.core_reuse_count(), reuses0 + 4);
}

#[test]
fn scene_park_and_unpark_preserves_materialized_root_and_unmounts_on_eviction() {
    use rune_motion::{SCENE_NONE, Transition};

    struct ParkSceneState {
        use_memo: bool,
        active_tab: usize,
        tab_a_ver: u32,
    }

    fn view(s: &ParkSceneState, _: &mut Cx<ParkSceneState>) -> El {
        let body = if s.active_tab == 0 {
            let build = || {
                col()
                    .transition(Transition::opacity())
                    .children((0..MIN_PARK_LEN + 2).map(|i| el().size(10.0, 10.0).key(format!("m-{i}"))))
            };
            if s.use_memo { memo("scene-tab-a", s.tab_a_ver, build) } else { build().key("scene-tab-a") }
        } else {
            let build = || {
                col()
                    .children((0..MIN_PARK_LEN + 2).map(|i| el().size(10.0, 10.0).key(format!("p-{i}"))))
            };
            if s.use_memo { memo("scene-tab-b", 0u32, build) } else { build().key("scene-tab-b") }
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt_m = Runtime::new(
        ParkSceneState { use_memo: true, active_tab: 0, tab_a_ver: 0 },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        ParkSceneState { use_memo: false, active_tab: 0, tab_a_ver: 0 },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    step_both(&mut rt_m, &mut rt_f, 0.0, "ps-init", |_| {});
    let slot_a = rt_m.tree.find_present_slot(|n| n.key.as_deref() == Some("scene-tab-a")).expect("scene-tab-a");
    let id_a = rt_m.tree.node(slot_a).id;
    let scene_slot_a = rt_m.scene.slot_of(id_a).expect("custom transition root is materialized in Scene");
    assert_ne!(rt_m.scene.slot_raw(slot_a as u32), SCENE_NONE);
    assert!(!rt_m.scene.is_parked_slot(slot_a as u32));

    // Park materialized Tab A by switching to implicit-static Tab B.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "ps-park-a", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert!(rt_m.scene.is_parked_slot(slot_a as u32), "materialized root must stay parked in Scene");
    assert!(rt_m.scene.contains(id_a));
    assert_eq!(rt_m.scene.slot_of(id_a), Some(scene_slot_a), "parking must not unmount/remount");
    let slot_b = rt_m.tree.find_present_slot(|n| n.key.as_deref() == Some("scene-tab-b")).expect("scene-tab-b");
    assert!(rt_m.tree.is_implicit_static(slot_b));
    assert_eq!(rt_m.scene.slot_raw(slot_b as u32), SCENE_NONE);

    // Warm switch back to Tab A unparks the exact same Scene node and leaves implicit Tab B unmaterialized.
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "ps-unpark-a", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0 + 1);
    assert!(!rt_m.scene.is_parked_slot(slot_a as u32));
    assert_eq!(rt_m.scene.slot_of(id_a), Some(scene_slot_a), "warm unpark must keep same Scene slot");
    assert_eq!(rt_m.scene.slot_raw(slot_b as u32), SCENE_NONE, "parking implicit-static tab must not materialize it");
    assert!(!rt_m.scene.is_parked_slot(slot_b as u32));

    // Park Tab A again, then evict by memo cache clear -> Scene node is cleanly unmounted.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "ps-park-a-2", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert!(rt_m.scene.is_parked_slot(slot_a as u32));
    {
        let core = rt_m.core_mut();
        core.commit.evict_memo_prefix("scene-tab-a", &mut core.tree, &mut core.scene);
    }
    assert!(!rt_m.scene.is_parked_slot(slot_a as u32));
    assert!(!rt_m.scene.contains(id_a), "evicted parked root must be unmounted from Scene");
    assert!(!rt_m.scene.has_parked());
}

#[test]
fn exiting_child_under_parked_memo_unmounts_and_does_not_return_on_unpark() {
    use crate::{Color, Spring, SpringPair, Transition};

    struct State {
        wrapped: bool,
        moved: bool,
        away: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let root = col().key("root").w_full().h_full();
        if s.away {
            return root.child(el().key("other").size(40.0, 40.0));
        }
        let moved = s.moved;
        let body = memo("page.memo", moved, move || {
            let tile = |key: &str| {
                el().key(key.to_owned())
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .children((0..MIN_PARK_LEN).map(|i| el().key(format!("part.{i}")).size(1.0, 1.0)))
            };
            let host = el().w_full().h_full();
            if moved {
                host.child(tile("second")).child_exit(
                    Transition::offset(-200.0, 0.0).fade_last(0.01).springs(SpringPair {
                        enter: Spring::new(0.4, 0.0),
                        exit: Spring::new(0.4, 0.0),
                    }),
                )
            } else {
                host.child(tile("first"))
            }
        });
        if s.wrapped {
            root.child(col().key("page").w_full().h_full().child(body))
        } else {
            root.child(body)
        }
    }

    for (wrapped, instant) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut rt = Runtime::new(
            State { wrapped, moved: false, away: false },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().enable_motion_needs_cause();
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt.frame(1.0);
        let first_slot = rt
            .tree
            .find_present_slot(|n| n.key.as_deref() == Some("first"))
            .expect("first mounted");
        let first_id = rt.tree.node(first_slot).id;

        // Start `first` leaving while the memo stays mounted; confirm it actively moves.
        rt.update_if(|s, tx| {
            s.moved = true;
            tx.animated();
            true
        });
        rt.frame(0.0);
        rt.frame(0.05);
        let x1 = rt.presented("first").map(|(r, _)| r[0]).expect("first still exiting");
        assert!(x1 < 0.0, "wrapped={wrapped}: expected first moving left, got {x1}");
        rt.frame(0.05);
        let x2 = rt.presented("first").map(|(r, _)| r[0]).expect("first keeps exiting");
        assert!(x2 < x1, "wrapped={wrapped}: expected first to keep moving ({x2} < {x1})");
        assert!(rt.tree.has_exiting());

        // Unmount the memo at once (unprompted or explicit `tx.instant()`) while `first` is mid-exit.
        rt.update_if(|s, tx| {
            if instant {
                tx.instant();
            }
            s.away = true;
            true
        });
        rt.frame(0.0);
        assert!(
            rt.commit.memo_reuse.parked.total_nodes() >= MIN_PARK_LEN,
            "wrapped={wrapped}: memo should be parked for reuse",
        );
        assert!(rt.scene.has_parked(), "wrapped={wrapped}: memo scene subtree should be parked");
        assert_eq!(rt.presented("first"), None, "wrapped={wrapped}: exiting child must unmount");
        assert!(!rt.scene.contains(first_id), "wrapped={wrapped}: exiting child left in Scene");
        assert!(!rt.tree.has_exiting(), "wrapped={wrapped}: no exiting slots should remain");
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.presented("first"), None);
        assert_eq!(rt.paint_keep_mismatches(), 0, "wrapped={wrapped}: PaintKeep mismatch on unmount");

        // Warm-unpark the memo; `second` returns and `first` does not.
        let splices_before = rt.commit.memo_reuse.parked.splice_count();
        rt.update_if(|s, _| {
            s.away = false;
            true
        });
        rt.frame(0.0);
        assert_eq!(
            rt.commit.memo_reuse.parked.splice_count(),
            splices_before + 1,
            "wrapped={wrapped}: expected warm unpark",
        );
        assert!(rt.presented("second").is_some(), "wrapped={wrapped}: second should return");
        assert_eq!(rt.presented("first"), None, "wrapped={wrapped}: first must not return");
        assert!(!rt.scene.contains(first_id));
        assert!(!rt.tree.has_exiting());
        assert_eq!(rt.paint_keep_mismatches(), 0, "wrapped={wrapped}: PaintKeep mismatch on unpark");

        // Remount `first` and leave again to confirm its clock was not left frozen at 0.
        rt.update_if(|s, _| {
            s.moved = false;
            true
        });
        rt.frame(0.0);
        rt.frame(1.0);
        assert!(rt.presented("first").is_some());
        rt.update_if(|s, tx| {
            s.moved = true;
            tx.animated();
            true
        });
        rt.frame(0.0);
        rt.frame(0.05);
        assert!(
            rt.presented("first").is_some_and(|(r, _)| r[0] < 0.0),
            "wrapped={wrapped}: remounted first should exit normally",
        );
        for _ in 0..180 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.presented("first"), None, "wrapped={wrapped}: exit should settle while mounted");
    }
}
