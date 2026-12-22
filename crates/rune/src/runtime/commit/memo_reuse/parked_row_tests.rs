//! Compact row-memo parking tests verifying `MIN_PARK_LEN == 4` for 4–8 node code/diff rows.

#![forbid(unsafe_code)]

use super::{MAX_PARKED_BYTES, MAX_PARKED_NODES, MAX_PARKED_SUBTREES, MIN_PARK_LEN};
use crate::render::Instance;
use crate::{Color, Cx, El, Env, Runtime, col, el, memo, row, text};

fn maybe_memo(
    use_memo: bool,
    id: impl Into<String>,
    ver: impl std::hash::Hash,
    build: impl FnOnce() -> El,
) -> El {
    let key = id.into();
    if use_memo {
        memo(key, ver, build)
    } else {
        build().key(key)
    }
}

fn assert_same_tree<S: 'static>(memo_rt: &Runtime<S>, fresh_rt: &Runtime<S>, step: &str) {
    assert_eq!(
        memo_rt.commit.layout.live_count(),
        memo_rt.tree.present_count(),
        "{step}: live_count must equal present_count",
    );
    assert_eq!(memo_rt.tree.live_len(), fresh_rt.tree.live_len(), "{step}: node count");
    for (idx, ((sa, a), (sb, b))) in memo_rt.tree.walk_nodes().zip(fresh_rt.tree.walk_nodes()).enumerate() {
        assert_eq!(a.path, b.path, "{step}: node[{idx}] path");
        assert_eq!(
            a.parent().and_then(|p| memo_rt.tree.get_node(p)).map(|n| n.path.as_str()),
            b.parent().and_then(|p| fresh_rt.tree.get_node(p)).map(|n| n.path.as_str()),
            "{step}: node[{idx}] parent",
        );
        assert_eq!(memo_rt.node_local(sa), fresh_rt.node_local(sb), "{step}: node[{idx}] local");
        assert_eq!(memo_rt.node_target(sa), fresh_rt.node_target(sb), "{step}: node[{idx}] target");
        assert_eq!(a.vis.fill, b.vis.fill, "{step}: node[{idx}] fill");
    }
    let bytes_a: &[u8] = bytemuck::cast_slice::<Instance, u8>(&memo_rt.instances);
    let bytes_b: &[u8] = bytemuck::cast_slice::<Instance, u8>(&fresh_rt.instances);
    assert_eq!(bytes_a, bytes_b, "{step}: paint instances must match");
}

#[test]
fn compact_four_to_eight_node_row_memos_park_and_splice_cleanly() {
    assert_eq!(MIN_PARK_LEN, 4);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(
        (MAX_PARKED_SUBTREES, MAX_PARKED_NODES, MAX_PARKED_BYTES),
        (1_024, 65_536, 12 << 20),
    );
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(
        (MAX_PARKED_SUBTREES, MAX_PARKED_NODES, MAX_PARKED_BYTES),
        (16, 16_384, 2 << 20),
    );

    #[derive(Clone)]
    struct RowTabState {
        use_memo: bool,
        tab: u8,
    }

    fn view(s: &RowTabState, _: &mut Cx<RowTabState>) -> El {
        let body = match s.tab {
            // 4-node CodeViewer-style row memo (row + gutter + indicator + code text)
            // plus 8-node DiffView-style row memo (row + old-num + new-num + marker + 4 spans).
            0 => col()
                .key("tab-rows")
                .w_full()
                .children([
                    maybe_memo(s.use_memo, "code-row-0", 1u32, || {
                        row().w_full().children([
                            text("42").key("ln"),
                            el().size(2.0, 14.0).fill(Color::WHITE).key("bar"),
                            text("let x = compute(a, b);").key("src"),
                        ])
                    }),
                    maybe_memo(s.use_memo, "diff-row-0", 1u32, || {
                        row().w_full().children([
                            text("10").key("old"),
                            text("11").key("new"),
                            text("+").key("sig"),
                            el().size(4.0, 14.0).fill(Color::WHITE).key("pad"),
                            text("fn ").key("t0"),
                            text("park").key("t1"),
                            text("()").key("t2"),
                        ])
                    }),
                ]),
            // 3-node subtree (< MIN_PARK_LEN = 4) must still skip parking.
            1 => col().key("tab-tiny").w_full().child(maybe_memo(
                s.use_memo,
                "tiny-row",
                1u32,
                || row().w_full().children([text("1").key("a"), text("2").key("b")]),
            )),
            _ => col().key("tab-empty").w_full(),
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt_m = Runtime::new(
        RowTabState { use_memo: true, tab: 0 },
        view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        RowTabState { use_memo: false, tab: 0 },
        view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_m.frame(0.0);
    rt_f.frame(0.0);
    assert_same_tree(&rt_m, &rt_f, "mount-rows");

    // Unmount tab 0 -> both the 4-node code row and 8-node diff row park cleanly (12 nodes total).
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 2;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_tree(&rt_m, &rt_f, "unmount-rows");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 2, "4-node and 8-node row memos must both park");
    assert_eq!(rt_m.commit.memo_reuse.parked.total_nodes(), 4 + 8);
    assert!(rt_m.commit.memo_reuse.parked.all_slots_parked_in(&rt_m.commit.layout, &rt_m.tree));
    assert_eq!(rt_m.commit.layout.parked_count(), 4 + 8);

    // Switch back to tab 0 -> both compact row memos splice directly from ParkedSubtrees.
    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_tree(&rt_m, &rt_f, "remount-rows");
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        splices_before + 2,
        "both 4-node and 8-node row memos must splice cleanly on warm return",
    );
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0, "live spliced rows leave parked deck");

    // Switch to tab 1 (parks tab 0's 2 rows), flush with rest() -> 0 B, then unmount tab 1
    // (3-node row < MIN_PARK_LEN = 4) -> must NOT park.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_tree(&rt_m, &rt_f, "mount-tiny");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 2);
    rt_m.rest();
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0, "rest() flushes parked subtrees");
    assert_eq!(rt_m.commit.memo_reuse.parked.lease_bytes(), 0, "rest() flushes parked lease to 0 B");

    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 2;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_tree(&rt_m, &rt_f, "unmount-tiny");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0, "3-node subtree (< MIN_PARK_LEN) must not park");
}

#[test]
fn parked_flat_core_deduplicates_memo_closures_and_charges_unmemoized_list_closures() {
    use std::borrow::Cow;

    use crate::{GrowthSpec, ScrollSpec};

    struct ClosureTab {
        active: usize,
        large_capture: bool,
    }
    fn memo_view(s: &ClosureTab, _: &mut Cx<ClosureTab>) -> El {
        let body = if s.active == 0 {
            let large = s.large_capture;
            memo("closure-tab", large, move || {
                let mut rows = Vec::with_capacity(6);
                for i in 0..6 {
                    let row_el = if large {
                        let payload = [i as u8; 512];
                        let rare_payload = [i as u8; 512];
                        el().size(40.0, 20.0)
                            .key(format!("r-{i}"))
                            .on_press(move |_: &mut ClosureTab| {
                                std::hint::black_box(payload);
                            })
                            .on_double_press(move |_: &mut ClosureTab| {
                                std::hint::black_box(rare_payload);
                            })
                    } else {
                        el().size(40.0, 20.0)
                            .key(format!("r-{i}"))
                            .on_press(|_: &mut ClosureTab| {})
                            .on_double_press(|_: &mut ClosureTab| {})
                    };
                    rows.push(row_el);
                }
                col().w_full().h(200.0).children(rows)
            })
        } else {
            memo("other-tab", 1u32, || col().w_full().h(200.0).child(text("Other").key("o")))
        };
        col().key("root").w_full().h_full().child(body)
    }

    // 1. Memo-backed parked subtree: MemoCache::cold_bytes() already accounts the shared handler
    // closures on `rune.runtime.memo.cold`, so ParkedHeader must NOT double-charge them.
    let measure_memo = |large_capture: bool| -> (usize, u64) {
        let mut rt = Runtime::new(
            ClosureTab { active: 0, large_capture },
            memo_view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| {
            tx.instant();
            s.active = 1;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.commit.memo_reuse.parked.len(), 1, "closure tab must park on unmount");
        (rt.commit.memo_reuse.parked.total_bytes(), rt.commit.memo.cold_bytes())
    };
    let (memo_parked_small, memo_cold_small) = measure_memo(false);
    let (memo_parked_large, memo_cold_large) = measure_memo(true);
    assert!(
        memo_cold_large >= memo_cold_small + 5 * 1024,
        "MemoCache cold entry must account captured closures (small={memo_cold_small}, large={memo_cold_large})",
    );
    assert!(
        memo_parked_large < memo_parked_small + 1024,
        "ParkedHeader must not double-count closures already accounted by MemoCache (small={memo_parked_small}, large={memo_parked_large})",
    );

    // 2. Unmemoized `ParkedKey::List` (`virtual_rows` inside a `memo::region`, outside `memo(...)`):
    // its row closures are NOT in `MemoCache`, so `ParkedHeader` must include their captured bytes.
    fn list_view(s: &ClosureTab, _: &mut Cx<ClosureTab>) -> El {
        let body = if s.active == 0 {
            crate::memo::region("list-tab", || {
                col()
                    .key("scroll-host")
                    .w_full()
                    .h(200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                        6,
                        20.0,
                        |_: &ClosureTab, i| Cow::Owned(format!("vr-{i}")),
                        |st: &ClosureTab, i| {
                            if st.large_capture {
                                let payload = [i as u8; 512];
                                let rare_payload = [i as u8; 512];
                                el().size(40.0, 20.0)
                                    .on_press(move |_: &mut ClosureTab| {
                                        std::hint::black_box(payload);
                                    })
                                    .on_double_press(move |_: &mut ClosureTab| {
                                        std::hint::black_box(rare_payload);
                                    })
                            } else {
                                el().size(40.0, 20.0)
                                    .on_press(|_: &mut ClosureTab| {})
                                    .on_double_press(|_: &mut ClosureTab| {})
                            }
                        },
                    ))
            })
        } else {
            el().key("other").w_full().h(200.0).child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let measure_list = |large_capture: bool| -> (usize, u64) {
        let mut rt = Runtime::new(
            ClosureTab { active: 0, large_capture },
            list_view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| {
            tx.instant();
            s.active = 1;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.commit.memo_reuse.parked.len(), 1, "virtual_rows list must park on unmount");
        (rt.commit.memo_reuse.parked.total_bytes(), rt.commit.memo.cold_bytes())
    };
    let (list_small, list_cold_small) = measure_list(false);
    let (list_large, list_cold_large) = measure_list(true);
    assert_eq!(
        list_cold_large, list_cold_small,
        "region-wrapped list must not account row closures in MemoCache cold bytes",
    );
    assert!(
        list_large >= list_small + 6 * 1024,
        "unmemoized ParkedKey::List must include captured inline & rare closure heap bytes (small={list_small}, large={list_large})",
    );
}

#[test]
fn live_virtual_list_skips_individual_row_parking_while_unmounted_tab_and_list_still_park() {
    use std::borrow::Cow;

    use crate::{GrowthSpec, ScrollSpec, VirtualFill};

    struct ListTabState {
        tab: u8,
        tick: u32,
    }

    fn view(s: &ListTabState, _: &mut Cx<ListTabState>) -> El {
        let _ = s.tick;
        let body = if s.tab == 0 {
            crate::memo::region("list-tab", || {
                col()
                    .w_full()
                    .h(200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_overscan(0.5, 0.25)
                            .virtual_rows(
                                120,
                                24.0,
                                |_: &ListTabState, i| Cow::Owned(format!("r-{i}")),
                                |_: &ListTabState, i| {
                                    // 5-node row memo (>= MIN_PARK_LEN = 4) inside a live virtual list.
                                    memo(format!("vrow-{i}"), 1u32, || {
                                        row().w_full().h(24.0).children([
                                            text(format!("{i}")).key("n"),
                                            el().size(2.0, 14.0).fill(Color::WHITE).key("bar"),
                                            text("item").key("lbl"),
                                            text("meta").key("meta"),
                                        ])
                                    })
                                },
                            ),
                    )
            })
        } else {
            col().key("other-tab").w_full().h(200.0).child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt = Runtime::new(
        ListTabState { tab: 0, tick: 0 },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), 0);

    // Scroll far enough to unmount top row memos while `rows` virtual list stays mounted:
    // individual scrolled-out `ParkedKey::Memo` rows must NOT park into `ParkedSubtrees`.
    for _ in 0..8 {
        rt.wheel(180.0, 100.0, -300.0);
        rt.update(|s, tx| {
            tx.instant();
            s.tick += 1;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt.commit.memo_reuse.parked.len(),
        0,
        "scrolled-out row memos under a still-mounted virtual list must not park",
    );
    assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), 0);

    // Scroll back to y = 0.0 before leaving Tab 0 so the parked snapshot captures the top window
    // and warm-splices cleanly on Tab 0 return (a scroll request during return disqualifies splice).
    rt.update(|s, tx| {
        tx.instant();
        tx.scroll_to_y("list-tab", 0.0);
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), 0);

    // Switch to Tab 1 (unmounting the whole virtual list): `FlatTarget::List` must still park.
    rt.update(|s, tx| {
        tx.instant();
        s.tab = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_reuse.parked.len(),
        1,
        "whole unmounted virtual list must still park cleanly for warm tab return",
    );
    assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), 1);

    // Switch back to Tab 0: warm splice hits via O(1) entry_index and clears the parked entry.
    let splices_before = rt.commit.memo_reuse.parked.splice_count();
    rt.update(|s, tx| {
        tx.instant();
        s.tab = 0;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.commit.memo_reuse.parked.splice_count() > splices_before,
        "returning to Tab 0 must splice the parked virtual list",
    );
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), 0);
}

#[test]
fn parked_subtrees_entry_index_stays_exact_across_churn_eviction_and_rest() {
    struct MultiTab {
        tab: usize,
    }

    fn view(s: &MultiTab, _: &mut Cx<MultiTab>) -> El {
        let t = s.tab;
        col().key("root").w_full().h_full().child(memo(format!("mt-{t}"), 1u32, || {
            col().w_full().h(120.0).children([
                text(format!("Title {t}")).key("a"),
                text("Subtitle").key("b"),
                text("Body").key("c"),
                text("Footer").key("d"),
            ])
        }))
    }

    let mut rt = Runtime::new(MultiTab { tab: 0 }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for next_tab in 1..=6 {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = next_tab;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), rt.commit.memo_reuse.parked.len());
    }
    assert_eq!(rt.commit.memo_reuse.parked.len(), 6);

    // Jump back to a middle parked tab (tab 2) -> O(1) splice hit and index stays synchronized.
    let splices_before = rt.commit.memo_reuse.parked.splice_count();
    rt.update(|s, tx| {
        tx.instant();
        s.tab = 2;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.splice_count(), splices_before + 1);
    assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), rt.commit.memo_reuse.parked.len());

    rt.rest();
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.entry_index_len(), 0);
}

#[test]
fn build_parked_subtree_preserves_cold_and_rare_rc_when_live_empty_and_detaches_when_non_empty() {
    struct State {
        tab: usize,
        alpha: crate::Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = if s.tab == 0 {
            let alpha = s.alpha.clone();
            memo("park-rare-tab-0", 1u32, move || {
                col().w_full().h(120.0).children([
                    el().key("cold-only").size(20.0, 20.0).help("Hint"),
                    el().key("rare-empty").size(20.0, 20.0).role("custom-tab"),
                    el().key("rare-live").size(20.0, 20.0).fill(Color::WHITE).live_opacity(&alpha),
                    el().key("plain").size(20.0, 20.0),
                ])
            })
        } else {
            el().key("tab-1").size(20.0, 20.0)
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt = Runtime::new(
        State { tab: 0, alpha: crate::Live::new(0.5_f32) },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find_parked = |tree: &crate::runtime::types::TreeState, slots: &[rune_layout::SlotId], key: &str| {
        slots
            .iter()
            .map(|s| tree.parked_node(s.0 as usize))
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing parked node {key}"))
            .clone()
    };
    let find_tree = |key: &str| {
        rt.tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"))
            .clone()
    };
    let old_cold = find_tree("cold-only");
    let old_rare_empty = find_tree("rare-empty");
    let old_rare_live = find_tree("rare-live");
    assert!(old_cold.cold.get().is_some_and(|c| c.rare.get().is_none()));
    assert!(old_rare_empty.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.live.is_empty()));
    assert!(
        old_rare_live
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .is_some_and(|r| !r.live.is_empty() && r.live.iter().all(|b| b.seen.is_some()))
    );
    let (&memo_id, _) = rt.commit.memo_reuse.flattened.iter().next().expect("tab 0 memo flattened");

    rt.update(|s, tx| {
        tx.instant();
        s.tab = 1;
    });
    rt.frame(1.0 / 60.0);

    let parked = rt
        .commit
        .memo_reuse
        .parked
        .get(super::ParkedKey::Memo(memo_id))
        .expect("tab 0 memo must park");
    let mut parked_slots = Vec::new();
    assert!(parked.collect_slots(&rt.tree, &mut parked_slots));
    let parked_cold = find_parked(&rt.tree, &parked_slots, "cold-only");
    let parked_rare_empty = find_parked(&rt.tree, &parked_slots, "rare-empty");
    let parked_rare_live = find_parked(&rt.tree, &parked_slots, "rare-live");

    assert!(crate::runtime::types::NodeColdSlot::cold_ptr_eq(&old_cold.cold, &parked_cold.cold));
    assert!(crate::runtime::types::NodeColdSlot::cold_ptr_eq(
        &old_rare_empty.cold,
        &parked_rare_empty.cold,
    ));
    assert!(crate::cold::Cold::ptr_eq(
        &old_rare_empty.cold.get().unwrap().rare,
        &parked_rare_empty.cold.get().unwrap().rare,
    ));
    assert!(!crate::runtime::types::NodeColdSlot::cold_ptr_eq(
        &old_rare_live.cold,
        &parked_rare_live.cold,
    ));
    assert!(!crate::cold::Cold::ptr_eq(
        &old_rare_live.cold.get().unwrap().rare,
        &parked_rare_live.cold.get().unwrap().rare,
    ));
    assert!(
        parked_rare_live
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .is_some_and(|r| !r.live.is_empty() && r.live.iter().all(|b| b.seen.is_none()))
    );
    assert!(
        old_rare_live
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .is_some_and(|r| r.live.iter().all(|b| b.seen.is_some()))
    );
}

#[test]
fn tx_cold_scroll_affects_path_matches_target_and_fails_closed() {
    use crate::{ScrollAnchor, Tx};

    type Ask = fn(&mut Tx);
    let affects = |path: &str, apply: Ask| {
        let mut tx = Tx::default();
        apply(&mut tx);
        tx.cold().is_some_and(|c| c.scroll_affects_path(path))
    };

    let target = "root/session/scroll-ses_123";
    assert!(!affects(target, |tx| tx.set_title("no-scroll")));
    let unrelated: [(&str, Ask); 12] = [
        ("scroll_to_y", |tx| tx.scroll_to_y("sidebar-scroll", 40.0)),
        ("scroll_to_x", |tx| tx.scroll_to_x("tab-strip", 40.0)),
        ("scroll_to", |tx| tx.scroll_to("sidebar-scroll", 0.0, 40.0)),
        ("scroll_to_bottom", |tx| tx.scroll_to_bottom("sidebar-scroll")),
        ("scroll_page", |tx| tx.scroll_page("sidebar-scroll", 1)),
        ("fling", |tx| tx.fling("sidebar-scroll", [0.0, -400.0])),
        ("stop_scroll", |tx| tx.stop_scroll("sidebar-scroll")),
        ("release_stick_bottom", |tx| tx.release_stick_bottom("sidebar-scroll")),
        ("suffix_collision_tail", |tx| tx.scroll_to_y("scroll-ses_123-other", 10.0)),
        ("suffix_collision_head", |tx| tx.scroll_to_y("other-scroll-ses_123", 10.0)),
        ("scoped_into_view", |tx| tx.scroll_into_view_in("tab-strip", "tab-0")),
        ("scoped_center", |tx| tx.scroll_center_in("sidebar-scroll", "side-0")),
    ];
    for (name, ask) in unrelated {
        assert!(!affects(target, ask), "{name} should not affect {target}");
    }
    assert!(!affects("root/pane-a/scroll", |tx| tx.scroll_to_y("pane-b/scroll", 10.0)));
    assert!(!affects("root/pane-a/scroll", |tx| tx.scroll_to_y("pane-b/scroll/child", 10.0)));
    assert!(!affects("root/#0", |tx| tx.scroll_to_y("root/sidebar", 10.0)));

    let affecting: [(&str, Ask); 18] = [
        ("key_y", |tx| tx.scroll_to_y("scroll-ses_123", 0.0)),
        ("keyed_suffix_y", |tx| tx.scroll_to_y("session/scroll-ses_123", 10.0)),
        ("full_path_y", |tx| tx.scroll_to_y("root/session/scroll-ses_123", 10.0)),
        ("descendant_keyed", |tx| tx.scroll_to_y("scroll-ses_123/rows/r-1", 10.0)),
        ("descendant_full", |tx| tx.scroll_to_y("root/session/scroll-ses_123/rows/r-1", 10.0)),
        ("scroll_to_bottom", |tx| tx.scroll_to_bottom("scroll-ses_123")),
        ("scroll_page", |tx| tx.scroll_page("scroll-ses_123", 1)),
        ("fling", |tx| tx.fling("scroll-ses_123", [0.0, -400.0])),
        ("stop_scroll", |tx| tx.stop_scroll("scroll-ses_123")),
        ("release_stick_bottom", |tx| tx.release_stick_bottom("scroll-ses_123")),
        ("scoped_ancestor", |tx| tx.scroll_into_view_in("session", "r-1")),
        ("scoped_self", |tx| tx.scroll_into_view_in("scroll-ses_123", "r-1")),
        ("unscoped_into_view", |tx| tx.scroll_into_view("tab-0")),
        ("unscoped_center", |tx| tx.scroll_center("tab-0")),
        ("scroll_key_to", |tx| tx.scroll_key_to("side-0", 0.0)),
        ("scroll_key_center_at", |tx| tx.scroll_key_center_at("side-0", 0.0)),
        ("scroll_to_anchor", |tx| tx.scroll_to_anchor(ScrollAnchor::new("side-0", 0.0))),
        ("empty_selector", |tx| tx.scroll_to_y("", 0.0)),
    ];
    for (name, ask) in affecting {
        assert!(affects(target, ask), "{name} must affect {target}");
    }
    assert!(affects("root/session/#0/scroll-ses_123", |tx| tx.scroll_to_y("session/scroll-ses_123", 10.0)));
    assert!(affects("root/#!a%2Fb", |tx| tx.scroll_to_y("a/b", 10.0)));
    assert!(affects("root/#0", |tx| tx.scroll_to_y("root/#0/child", 10.0)));
    assert!(affects("", |tx| tx.scroll_to_y("sidebar-scroll", 10.0)));
    assert!(affects("", |tx| tx.scroll_into_view_in("sidebar-scroll", "side-0")));
    let affects_no_anchor = |path: &str, apply: Ask| {
        let mut tx = Tx::default();
        apply(&mut tx);
        tx.cold().is_some_and(|c| c.scroll_affects_path_ignoring_anchored(path))
    };
    assert!(!affects_no_anchor(target, |tx| tx.scroll_key_to("side-0", 0.0)));
    assert!(!affects_no_anchor(target, |tx| tx.scroll_key_center_at("side-0", 0.0)));
    assert!(!affects_no_anchor(target, |tx| tx.scroll_to_anchor(ScrollAnchor::new("side-0", 0.0))));
    assert!(affects_no_anchor(target, |tx| tx.scroll_to_y("scroll-ses_123", 0.0)));
    assert!(affects_no_anchor("", |tx| tx.scroll_key_to("side-0", 0.0)));
}

#[test]
fn parked_virtual_window_reuses_on_unrelated_scroll_and_blocks_on_target_or_unscoped_reveal() {
    use std::borrow::Cow;
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::{GrowthSpec, ScrollSpec, TextStyle, Tx};

    struct State {
        use_region: bool,
        tab: u8,
        builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let sidebar = col()
            .key("sidebar-scroll")
            .w_full()
            .h(60.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                text(format!("Side {i}"))
                    .key(format!("side-{i}"))
                    .h(28.0)
                    .font(TextStyle::new(12.0, 400.0))
            }));
        let tabs = col()
            .key("tab-strip")
            .w_full()
            .h(32.0)
            .scroll_x()
            .child(row().gap(6.0).children((0..12).map(|i| {
                text(format!("Tab {i}"))
                    .key(format!("tab-btn-{i}"))
                    .padding(4.0)
                    .font(TextStyle::new(12.0, 400.0))
            })));
        let body = if s.tab == 0 {
            let build_pane = || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                60,
                                28.0,
                                |_: &State, i| Cow::Owned(format!("r-{i}")),
                                |st: &State, i| {
                                    st.builds.set(st.builds.get() + 1);
                                    row().w_full().h(28.0).padding(4.0).child(
                                        text(format!("Row {i}"))
                                            .font(TextStyle::new(12.0, 400.0))
                                            .key("lbl"),
                                    )
                                },
                            ),
                    )
            };
            if s.use_region {
                crate::memo::region("vtab-0", build_pane)
            } else {
                build_pane().key("vtab-0")
            }
        } else {
            col().key("other-tab").w_full().grow(1.0).child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().children([sidebar, tabs, body])
    }

    let settle = |rt: &mut Runtime<State>| {
        rt.frame(0.0);
        for _ in 0..80 {
            if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
                break;
            }
        }
    };

    let run = |label: &str, expect_reuse: bool, apply: fn(&mut Tx)| {
        let builds_m = Rc::new(Cell::new(0usize));
        let mut rt_m = Runtime::new(
            State { use_region: true, tab: 0, builds: Rc::clone(&builds_m) },
            view,
            (420.0, 320.0),
            Env::new(true, 1.0),
        );
        let mut rt_f = Runtime::new(
            State { use_region: false, tab: 0, builds: Rc::new(Cell::new(0)) },
            view,
            (420.0, 320.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt_m);
        settle(&mut rt_f);
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                s.tab = 1;
            });
            settle(rt);
        }
        assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1, "{label}: vtab-0 must park");
        let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
        builds_m.set(0);
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                apply(tx);
                s.tab = 0;
            });
            settle(rt);
        }
        assert_same_tree(&rt_m, &rt_f, label);
        let spliced = rt_m.commit.memo_reuse.parked.splice_count() > splices_before;
        if expect_reuse {
            assert!(spliced, "{label}: unrelated scroll must allow warm parked splice");
            assert_eq!(builds_m.get(), 0, "{label}: warm splice must skip row builds");
        } else {
            assert!(!spliced, "{label}: matching or unscoped scroll must block warm parked splice");
            assert!(builds_m.get() > 0, "{label}: blocked splice must rebuild rows");
        }
    };

    run("unrelated-scroll-y", true, |tx| tx.scroll_to_y("sidebar-scroll", 40.0));
    run("unrelated-scroll-x", true, |tx| tx.scroll_to_x("tab-strip", 40.0));
    run("unrelated-scoped-reveal", true, |tx| tx.scroll_into_view_in("sidebar-scroll", "side-12"));
    run("target-scrollport-y", false, |tx| tx.scroll_to_y("vtab-0", 0.0));
    run("target-list-key-y", false, |tx| tx.scroll_to_y("rows", 120.0));
    run("target-scoped-reveal", false, |tx| tx.scroll_into_view_in("vtab-0", "r-40"));
    run("unscoped-reveal", false, |tx| tx.scroll_into_view("side-12"));
    run("unscoped-key-anchor", false, |tx| tx.scroll_key_to("side-12", 0.0));
}

#[test]
fn candidate_scoped_park_seeding_reuses_scratch_and_promotes_parked_text() {
    use std::borrow::Cow;

    use crate::{GrowthSpec, ScrollSpec, Tx, TxHandler, VirtualFill};

    struct ScopedState {
        active: usize,
        wrap_row_memo: bool,
        shared: TxHandler,
        tick: u32,
    }

    fn view(s: &ScopedState, _: &mut Cx<ScopedState>) -> El {
        let holder_handler = s.shared.clone();
        let unrelated = memo("unrelated-holder", 1u32, move || {
            el().key("unrelated").size(10.0, 10.0).on_press(holder_handler)
        });
        let body = if s.active == 0 {
            crate::memo::region("list-tab", || {
                col()
                    .key("scroll-host")
                    .w_full()
                    .h(200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows(
                                6,
                                20.0,
                                |_: &ScopedState, i| Cow::Owned(format!("vr-{i}")),
                                |st: &ScopedState, i| {
                                    let h = st.shared.clone();
                                    if st.wrap_row_memo {
                                        memo(format!("vr-m-{i}"), 1u32, move || {
                                            el().size(40.0, 20.0).on_press(h)
                                        })
                                    } else {
                                        el().size(40.0, 20.0).on_press(h)
                                    }
                                },
                            ),
                    )
            })
        } else {
            memo("text-tab", 1u32, || {
                col().key("tt").w_full().h(200.0).children([
                    text("parked-tab-alpha").key("t0"),
                    text("parked-tab-beta").key("t1"),
                    text("parked-tab-gamma").key("t2"),
                    el().size(4.0, 4.0).key("pad"),
                ])
            })
        };
        let pulse = el()
            .key("pulse")
            .size(10.0, 10.0)
            .opacity(if s.tick.is_multiple_of(2) { 1.0 } else { 0.9 });
        col().key("root").w_full().h_full().children([unrelated, pulse, body])
    }

    let make_rt = |wrap_row_memo: bool, large: bool| -> Runtime<ScopedState> {
        let shared = if large {
            let payload = [0x5Au8; 4096];
            TxHandler::new(move |_: &mut ScopedState, _: &mut Tx| {
                std::hint::black_box(payload);
            })
        } else {
            TxHandler::new(|_: &mut ScopedState, _: &mut Tx| {})
        };
        let mut rt = Runtime::new(
            ScopedState { active: 0, wrap_row_memo, shared, tick: 0 },
            view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| {
            tx.instant();
            s.active = 1;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
        assert!(rt.commit.memo_reuse.park_scratch.is_empty());
        rt
    };

    // 1. Unmemoized virtual rows sharing a `TxHandler` with an unrelated mounted memo are counted
    // conservatively (once across rows via `local_seen`) because unrelated memos are not seeded.
    let unmemo_small = make_rt(false, false).commit.memo_reuse.parked.total_bytes();
    let unmemo_large = make_rt(false, true).commit.memo_reuse.parked.total_bytes();
    assert!(
        unmemo_large >= unmemo_small + 4096 && unmemo_large < unmemo_small + 8192,
        "unrelated mounted memo must not suppress shared closure bytes (small={unmemo_small}, large={unmemo_large})",
    );

    // 2. Nested `FlatTarget::Memo` rows inside the parked region are seeded and excluded.
    let nested_small = make_rt(true, false).commit.memo_reuse.parked.total_bytes();
    let mut rt = make_rt(true, true);
    let nested_large = rt.commit.memo_reuse.parked.total_bytes();
    assert!(
        nested_large < nested_small + 1024,
        "nested FlatTarget::Memo closures must be deduplicated (small={nested_small}, large={nested_large})",
    );

    // 3. `ParkStageScratch` stays cleared yet retains capacity across repeated staging passes, and
    // parking `text-tab` promotes its single-hit layouts past `PROB_MAX_AGE_COMMITS`.
    let cap_after_first = rt.commit.memo_reuse.park_scratch.capacity_bytes();
    assert!(cap_after_first > 0, "park_scratch must retain scratch capacity after staging");

    // Switch back to tab 0 (parking `text-tab`), then advance 3 unrelated commits.
    rt.update(|s, tx| {
        tx.instant();
        s.active = 0;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.memo_reuse.park_scratch.is_empty());
    assert!(rt.commit.memo_reuse.park_scratch.capacity_bytes() >= cap_after_first);
    assert_eq!(rt.commit.memo_reuse.parked.retained_text_layout_count(&rt.tree), 0);

    for _ in 0..3 {
        rt.update(|s, tx| {
            tx.instant();
            s.tick += 1;
        });
        rt.frame(1.0 / 60.0);
    }

    let splices_before = rt.commit.memo_reuse.parked.splice_count();
    #[cfg(feature = "text-full")]
    let shaped_before = rt.text.shaped;
    rt.update(|s, tx| {
        tx.instant();
        s.active = 1;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.memo_reuse.parked.splice_count() > splices_before);
    #[cfg(feature = "text-full")]
    {
        assert!(
            rt.tree.find_slot(|n| n.key.as_deref() == Some("t0") && n.text_layout().is_some()).is_some(),
            "spliced tab text must re-link its cached TextLayout",
        );
        assert_eq!(
            rt.text.shaped,
            shaped_before,
            "promoted single-hit parked tab text must not reshape after 3 commits",
        );
    }

    rt.rest();
    assert_eq!(rt.commit.memo_reuse.park_scratch.capacity_bytes(), 0);
}

#[test]
fn parked_stick_bottom_splices_on_matching_instant_scroll_key_to() {
    use std::borrow::Cow;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use crate::runtime::CommitWhy;
    use crate::{GrowthSpec, ScrollPos, ScrollSource, ScrollSpec, TextStyle, Tx};

    type ScrollLog = Rc<RefCell<Vec<(f32, ScrollSource)>>>;
    struct State { use_region: bool, tab: u8, builds: Rc<Cell<usize>>, log: ScrollLog }
    const SPACER_H: f32 = 120.0;
    const ROW_H: f32 = 28.0;

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = if s.tab == 0 {
            let log = Rc::clone(&s.log);
            let build_pane = move || {
                col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true })
                    .on_scroll_offset(move |pos: ScrollPos| log.borrow_mut().push((pos.offset[1], pos.source)))
                    .child(el().key("top-spacer").w_full().h(SPACER_H).min_h(SPACER_H))
                    .child(col().key("rows").w_full().growth(GrowthSpec::default())
                        .virtual_overscan(0.5, 0.25)
                        .virtual_rows(120, ROW_H, |_: &State, i| Cow::Owned(format!("r-{i}")), |st: &State, i| {
                            st.builds.set(st.builds.get() + 1);
                            row().w_full().h(ROW_H).child(
                                text(format!("Row {i}")).font(TextStyle::new(12.0, 400.0)).key("mark"),
                            )
                        }))
            };
            if s.use_region { crate::memo::region("vtab-0", build_pane) } else { build_pane().key("vtab-0") }
        } else {
            col().key("other-tab").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let settle = |rt: &mut Runtime<State>| {
        rt.frame(0.0);
        for _ in 0..80 { if !rt.frame(1.0 / 60.0) { break; } }
    };
    let make_rt = |use_region: bool| {
        let builds = Rc::new(Cell::new(0usize));
        let log: ScrollLog = Rc::new(RefCell::new(Vec::new()));
        let rt = Runtime::new(
            State { use_region, tab: 0, builds: Rc::clone(&builds), log: Rc::clone(&log) },
            view, (420.0, 300.0), Env::new(true, 1.0),
        );
        (rt, builds, log)
    };
    let run = |label: &str, expect_splice: bool, expect_y: f64, apply: fn(&mut Tx)| {
        let (mut rt_m, builds_m, log_m) = make_rt(true);
        let (mut rt_f, _, log_f) = make_rt(false);
        for rt in [&mut rt_m, &mut rt_f] {
            settle(rt);
            rt.update(|_, tx| { tx.instant(); tx.scroll_key_to("r-50", 12.0); });
            settle(rt);
        }
        assert_eq!(rt_m.commit.virtuals["root/vtab-0/rows"].top, f64::from(SPACER_H), "{label}: v.top");
        assert_eq!(rt_m.scroll_offset_f64("vtab-0"), Some((0.0, 1508.0)), "{label}: initial offset");
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| { tx.instant(); s.tab = 1; });
            settle(rt);
        }
        assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1, "{label}: vtab-0 must park");
        let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
        let commits_before = rt_m.commit.commits;
        rt_m.commit.clear_commit_why();
        builds_m.set(0);
        log_m.borrow_mut().clear();
        log_f.borrow_mut().clear();
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| { tx.instant(); apply(tx); s.tab = 0; });
            rt.frame(1.0 / 60.0);
        }
        if expect_splice {
            let sid_m = rt_m.tree.path_ids["root/vtab-0"];
            let sid_f = rt_f.tree.path_ids["root/vtab-0"];
            assert!(rt_m.scroll.scrolls[&sid_m].hold_at(rt_m.clock), "{label}: nudge hold must arm");
            assert_eq!(
                rt_m.scroll.scrolls[&sid_m].nudge.due().is_some(),
                rt_f.scroll.scrolls[&sid_f].nudge.due().is_some(),
                "{label}: nudge due parity"
            );
            assert_eq!(
                log_m.borrow().last().copied(),
                Some((1508.0, ScrollSource::Programmatic)),
                "{label}: must report ScrollSource::Programmatic"
            );
            assert_eq!(
                log_f.borrow().last().copied(),
                Some((1508.0, ScrollSource::Programmatic)),
                "{label}: fresh reference must report ScrollSource::Programmatic"
            );
        }
        for rt in [&mut rt_m, &mut rt_f] {
            for _ in 0..80 { if !rt.frame(1.0 / 60.0) { break; } }
        }
        assert_eq!(rt_m.scroll_offset_f64("vtab-0"), Some((0.0, expect_y)), "{label}: landed offset");
        assert_same_tree(&rt_m, &rt_f, label);
        let splices = rt_m.commit.memo_reuse.parked.splice_count() - splices_before;
        if expect_splice {
            assert_eq!(splices, 1, "{label}: expected 1 parked splice");
            assert_eq!(rt_m.commit.commit_why() & CommitWhy::VIRTUAL, 0, "{label}: no VIRTUAL commit");
            assert_eq!(rt_m.commit.commits - commits_before, 1, "{label}: expected 1 commit");
            assert_eq!(builds_m.get(), 0, "{label}: warm splice must skip row builds");
        } else {
            assert_eq!(splices, 0, "{label}: must fail closed without splicing");
            assert!(builds_m.get() > 0, "{label}: fail-closed return must rebuild rows");
        }
    };

    run("matching-dup", true, 1508.0, |tx| { tx.scroll_key_to("r-50", 12.0); tx.scroll_key_to("r-50", 12.0); });
    run("outside-window", false, 248.0, |tx| tx.scroll_key_to("r-5", 12.0));
    run("sub-key-mark", false, 1508.0, |tx| tx.scroll_key_to("r-50/mark", 12.0));

    // Discarding a measured pass after an admitted anchored probe must not leak into live scrolls or path_ids.
    let (mut rt, _, _) = make_rt(true);
    settle(&mut rt);
    rt.update(|_, tx| { tx.instant(); tx.scroll_key_to("r-50", 12.0); });
    settle(&mut rt);
    rt.update(|s, tx| { tx.instant(); s.tab = 1; });
    settle(&mut rt);
    assert!(rt.scroll.scrolls.is_empty());
    let path_ids_before = rt.tree.path_ids.len();
    let splices_before = rt.commit.memo_reuse.parked.splice_count();
    rt.update(|s, tx| { tx.instant(); s.tab = 0; });
    let mut tx = rt.transaction();
    tx.instant();
    tx.scroll_key_to("r-50", 12.0);
    let measured = rt.measure(&tx);
    assert_eq!(rt.commit.memo_reuse.parked.splice_count() - splices_before, 1);
    assert!(rt.scroll.scrolls.is_empty(), "measure must not mutate live scrolls");
    rt.core_mut().discard_measured(measured);
    assert!(rt.scroll.scrolls.is_empty(), "discard_measured must leave scrolls empty");
    assert_eq!(rt.tree.path_ids.len(), path_ids_before, "measure must not insert path_ids");
}

#[test]
fn parked_anchored_seed_fails_closed_on_second_region_with_shared_key() {
    use std::borrow::Cow;

    use crate::{GrowthSpec, ScrollSpec, TextStyle};

    struct State { use_region: bool, tab: u8 }
    fn pane(use_region: bool, key: &'static str) -> El {
        let build = move || {
            col().size(200.0, 300.0).scroll(ScrollSpec { stick_bottom: true })
                .child(el().key("top-spacer").w_full().h(120.0).min_h(120.0))
                .child(col().key("rows").w_full().growth(GrowthSpec::default())
                    .virtual_overscan(0.5, 0.25)
                    .virtual_rows(120, 28.0, |_: &State, i| Cow::Owned(format!("r-{i}")), |_: &State, i| {
                        row().w_full().h(28.0).child(text(format!("Row {i}")).font(TextStyle::new(12.0, 400.0)))
                    }))
        };
        if use_region { crate::memo::region(key, build) } else { build().key(key) }
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = if s.tab == 0 {
            row().key("split").w_full().h_full().children([pane(s.use_region, "vtab-a"), pane(s.use_region, "vtab-b")])
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }
    let settle = |rt: &mut Runtime<State>| {
        rt.frame(0.0);
        for _ in 0..80 { if !rt.frame(1.0 / 60.0) { break; } }
    };
    let mut rt_m = Runtime::new(State { use_region: true, tab: 0 }, view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(State { use_region: false, tab: 0 }, view, (400.0, 300.0), Env::new(true, 1.0));
    for rt in [&mut rt_m, &mut rt_f] {
        settle(rt);
        rt.update(|_, tx| {
            tx.instant();
            tx.scroll_to_instant("vtab-a", 0.0, 1508.0);
            tx.scroll_to_instant("vtab-b", 0.0, 1508.0);
        });
        settle(rt);
        rt.update(|s, tx| { tx.instant(); s.tab = 1; });
        settle(rt);
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 2);
    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| { tx.instant(); tx.scroll_key_to("r-50", 12.0); s.tab = 0; });
        settle(rt);
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count() - splices_before, 1);
    assert_eq!(rt_m.scroll_offset_f64("vtab-a"), Some((0.0, 1508.0)));
    assert_eq!(rt_m.scroll_offset_f64("vtab-b"), Some((0.0, 3180.0)));
    for path in ["root/split/vtab-a", "root/split/vtab-b"] {
        let sm = &rt_m.scroll.scrolls[&rt_m.tree.path_ids[path]];
        let sf = &rt_f.scroll.scrolls[&rt_f.tree.path_ids[path]];
        assert_eq!((sm.offset, sm.max, sm.mode, sm.let_down), (sf.offset, sf.max, sf.mode, sf.let_down), "{path}");
    }
    assert_same_tree(&rt_m, &rt_f, "two-parked-shared-key");
}
