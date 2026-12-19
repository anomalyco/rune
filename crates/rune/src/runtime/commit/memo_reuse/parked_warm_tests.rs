//! Unit tests for W25 warm parked subtrees: `NodeId` retention, Taffy `CompactCache` hit/reflow
//! parity, `Arc<ParkedFlatCore>` reuse, same-path `scroll_chrome` + `scroll_x` child parking,
//! fail-closed `virtual_rows` window parking, and `rest()` cleanup of parked bytes and `path_ids`.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::present::ScrollChromeDriver;
use crate::render::Instance;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Live, Runtime, ScrollPos, ScrollSpec, Spring, TextStyle,
    Tracked, col, el, memo, region, row, text,
};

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

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..80 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn assert_parity<S: 'static>(memo_rt: &Runtime<S>, fresh_rt: &Runtime<S>, step: &str) {
    assert_eq!(
        memo_rt.commit.layout.live_count(),
        memo_rt.commit.memo.present_len,
        "{step}: live_count must equal present_len"
    );
    assert_eq!(
        memo_rt.tree.nodes.len(),
        fresh_rt.tree.nodes.len(),
        "{step}: node count"
    );
    for (idx, (a, b)) in memo_rt
        .tree
        .nodes
        .iter()
        .zip(&fresh_rt.tree.nodes)
        .enumerate()
    {
        assert_eq!(a.path, b.path, "{step}: node[{idx}] path");
        assert_eq!(a.key, b.key, "{step}: node[{idx}] key");
        assert_eq!(a.parent(), b.parent(), "{step}: node[{idx}] parent");
        assert_eq!(memo_rt.node_local(idx), fresh_rt.node_local(idx), "{step}: node[{idx}] local ({})", a.path);
        assert_eq!(memo_rt.node_target(idx), fresh_rt.node_target(idx), "{step}: node[{idx}] target ({})", a.path);
        assert_eq!(
            memo_rt.node_inset(a),
            fresh_rt.node_inset(b),
            "{step}: node[{idx}] inset ({})",
            a.path
        );
        assert_eq!(a.vis.fill, b.vis.fill, "{step}: node[{idx}] fill");
        assert_eq!(
            a.text().map(|t| (&t.content, t.color, t.shape())),
            b.text().map(|t| (&t.content, t.color, t.shape())),
            "{step}: node[{idx}] text ({})",
            a.path
        );
        if a.has_text() {
            assert!(
                a.text_layout().is_some(),
                "{step}: parked text node ({}) must have non-None text_layout after solve",
                a.path
            );
        }
    }
    let bytes_a: &[u8] = bytemuck::cast_slice::<Instance, u8>(&memo_rt.instances);
    let bytes_b: &[u8] = bytemuck::cast_slice::<Instance, u8>(&fresh_rt.instances);
    assert_eq!(bytes_a, bytes_b, "{step}: paint instances must match");
}

fn snapshot_ids<S: 'static>(rt: &Runtime<S>, needle: &str) -> HashMap<String, u64> {
    rt.tree
        .nodes
        .iter()
        .filter(|n| n.path.as_str().contains(needle))
        .map(|n| (n.path.as_str().to_owned(), n.id.0))
        .collect()
}

#[test]
fn warm_parked_splice_preserves_node_ids_hits_compact_cache_and_reflows_on_resize_or_scale() {
    #[derive(Clone)]
    struct TabState {
        use_memo: bool,
        active_tab: usize,
    }

    fn tab_view(s: &TabState, _: &mut Cx<TabState>) -> El {
        let tab = s.active_tab;
        let body = maybe_memo(s.use_memo, format!("warm-tab-{tab}"), tab, || {
            let mut cards = Vec::with_capacity(12);
            for i in 0..12 {
                cards.push(
                    row()
                        .key(format!("card-{i}"))
                        .w_full()
                        .gap(6.0)
                        .padding(6.0)
                        .fill(Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 })
                        .children([
                            el().size(12.0, 12.0).fill(Color::WHITE).key("dot"),
                            text(format!(
                                "Tab {tab} card {i} wrapping paragraph content for layout cache verification"
                            ))
                            .w_full()
                            .wrap()
                            .key("txt"),
                        ]),
                );
            }
            col().w_full().gap(4.0).padding(8.0).children(cards)
        });
        col()
            .key("root")
            .w_full()
            .h_full()
            .children([text(format!("active={tab}")).key("hdr"), body])
    }

    let mut rt_m = Runtime::new(
        TabState { use_memo: true, active_tab: 0 },
        tab_view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        TabState { use_memo: false, active_tab: 0 },
        tab_view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt_m.frame(0.0);
    rt_f.frame(0.0);
    assert_parity(&rt_m, &rt_f, "init-tab-0");
    let tab0_ids = snapshot_ids(&rt_m, "warm-tab-0");
    assert!(tab0_ids.len() >= 36);

    // Unmount Tab 0 -> Tab 1: Tab 0 parks and retains its NodeIds in path_ids.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_parity(&rt_m, &rt_f, "switch-to-tab-1");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    assert_eq!(rt_m.commit.memo_reuse.parked.retained_text_layout_count(), 0);
    for (path, id) in &tab0_ids {
        assert_eq!(
            rt_m.tree.path_ids.get(path.as_str()).map(|n| n.0),
            Some(*id),
            "parked path {path} must keep its NodeId in path_ids"
        );
    }

    // Warm return Tab 1 -> Tab 0 at identical width: preserves exact NodeIds and hits Taffy
    // CompactCache (0 interior computes; far fewer solver visits than cold fresh build).
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_parity(&rt_m, &rt_f, "warm-return-tab-0");
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), 1);
    assert_eq!(
        snapshot_ids(&rt_m, "warm-tab-0"),
        tab0_ids,
        "warm parked restore must preserve every NodeId"
    );
    assert!(
        rt_m.stats.layout_solver_visits < rt_f.stats.layout_solver_visits / 2,
        "warm parked splice must hit CompactCache (memo visits={} vs fresh visits={})",
        rt_m.stats.layout_solver_visits,
        rt_f.stats.layout_solver_visits
    );

    // Clean re-departure Tab 0 -> Tab 1 reuses Arc<ParkedFlatCore> in O(1).
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_parity(&rt_m, &rt_f, "re-depart-tab-0");
    assert!(
        rt_m.commit.memo_reuse.parked.core_reuse_count() >= 1,
        "clean re-departure must reuse Arc<ParkedFlatCore>"
    );

    // Resize viewport width while Tab 0 is parked, then switch back: Taffy misses CacheKey and
    // reflows every wrapped text node identically to the fresh build.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.set_viewport((220.0, 360.0), 1.0);
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_parity(&rt_m, &rt_f, "return-after-width-resize");
    assert_eq!(snapshot_ids(&rt_m, "warm-tab-0"), tab0_ids);

    // Change scale_factor while Tab 0 is parked -> warm cache invalidated cleanly, exact parity.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
        rt.frame(1.0 / 60.0);
    }
    let splices_before_scale = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.set_viewport((220.0, 360.0), 2.0);
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_parity(&rt_m, &rt_f, "return-after-scale-change");
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        splices_before_scale,
        "scale change must bypass stale parked snapshot"
    );
}

#[test]
fn scroll_chrome_and_scroll_x_children_park_and_splice_cleanly() {
    struct NoopChrome;
    impl ScrollChromeDriver for NoopChrome {
        fn on_normal_scroll(&self, _at: ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {}
        fn snapshot_vertical_native(&self, _now: f64) -> Option<crate::present::VerticalNativeBarSnapshot> {
            None
        }
        fn commit_pose_scroll(
            &self,
            _at: ScrollPos,
            _slot_local_rect: [f32; 4],
            _thumb_local_rect: [f32; 4],
            _overlay: bool,
            _now: f64,
        ) {
        }
    }

    struct State {
        use_memo: bool,
        tab: usize,
        bar_op: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let op = s.bar_op.clone();
        // Direct memoized child of a horizontal scroll viewport (`parent_sx = Some(Single)`).
        let sx_child = maybe_memo(s.use_memo, format!("sx-inner-{tab}"), tab, || {
            row()
                .w_full()
                .gap(6.0)
                .children((0..6).map(|i| {
                    text(format!("Wide column {tab}-{i}"))
                        .key(format!("c-{i}"))
                        .padding(4.0)
                }))
        });
        let hscroll = col()
            .key("hscroll")
            .w_full()
            .h(48.0)
            .scroll_x()
            .child(sx_child);
        // Same-path `bind_path` + `native_scroll_chrome` + non-size `live_opacity`.
        let vscroll = maybe_memo(s.use_memo, format!("chrome-tab-{tab}"), tab, || {
            col()
                .w_full()
                .h(120.0)
                .scroll(ScrollSpec::default())
                .bind_path(move |_, patch| {
                    patch.native_scroll_chrome(Rc::new(NoopChrome));
                    patch.child(
                        el().key("bar")
                            .absolute(0.0, 0.0)
                            .size(6.0, 40.0)
                            .fill(Color::WHITE)
                            .live_opacity(op.smooth(Spring::NONE)),
                    );
                })
                .children((0..6).map(|i| text(format!("Line {tab}-{i}")).key(format!("l-{i}"))))
        });
        col().key("root").w_full().h_full().gap(6.0).children([hscroll, vscroll])
    }

    let make = |use_memo| State {
        use_memo,
        tab: 0,
        bar_op: Live::new(0.6),
    };
    let mut rt_m = Runtime::new(make(true), view, (420.0, 260.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(make(false), view, (420.0, 260.0), Env::new(true, 1.0));
    rt_m.frame(0.0);
    rt_f.frame(0.0);
    assert_parity(&rt_m, &rt_f, "chrome-init");
    let ids0 = snapshot_ids(&rt_m, "chrome-tab-0");

    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_parity(&rt_m, &rt_f, "chrome-switch-1");
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        2,
        "both scroll_x direct child memo and same-path scroll_chrome memo must park"
    );

    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_parity(&rt_m, &rt_f, "chrome-return-0");
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), 2);
    assert_eq!(snapshot_ids(&rt_m, "chrome-tab-0"), ids0);
}

#[test]
fn virtual_window_region_parks_splices_with_zero_row_builds_and_fails_closed() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        use_region: bool,
        tab: usize,
        note: Tracked<u32>,
        row_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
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
                            move |_: &State, i| Cow::Owned(format!("t{tab}-r{i}")),
                            move |st: &State, i| {
                                st.row_builds.set(st.row_builds.get() + 1);
                                let note = *st.note;
                                row()
                                    .w_full()
                                    .h(28.0)
                                    .padding(4.0)
                                    .child(
                                        text(format!("Tab {tab} row {i} note={note}"))
                                            .font(TextStyle::new(12.0, 400.0))
                                            .key("lbl"),
                                    )
                            },
                        ),
                )
        };
        let body = if s.use_region {
            region(format!("vtab-{tab}"), build_pane)
        } else {
            build_pane().key(format!("vtab-{tab}"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let builds_m = Rc::new(Cell::new(0usize));
    let builds_f = Rc::new(Cell::new(0usize));
    let mut rt_m = Runtime::new(
        State {
            use_region: true,
            tab: 0,
            note: Tracked::new(1),
            row_builds: Rc::clone(&builds_m),
        },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        State {
            use_region: false,
            tab: 0,
            note: Tracked::new(1),
            row_builds: Rc::clone(&builds_f),
        },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_m);
    settle(&mut rt_f);
    assert_parity(&rt_m, &rt_f, "vtab-init-0");
    let row_ids0 = snapshot_ids(&rt_m, "vtab-0");
    assert!(row_ids0.len() >= 10);

    // Switch Tab 0 -> Tab 1 (settle so Tab 0 parks).
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        settle(rt);
    }
    assert_parity(&rt_m, &rt_f, "vtab-switch-1");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1, "settled virtual region must park");

    // Warm return Tab 1 -> Tab 0 at identical state/viewport: ZERO build_row() calls!
    builds_m.set(0);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        settle(rt);
    }
    assert_parity(&rt_m, &rt_f, "vtab-warm-return-0");
    assert_eq!(builds_m.get(), 0, "warm parked virtual region must skip build_row()");
    assert!(rt_m.commit.memo_reuse.parked.splice_count() >= 1);
    assert_eq!(snapshot_ids(&rt_m, "vtab-0"), row_ids0);

    // Fail-closed: mutate Tracked read by rows while Tab 0 is parked -> must rebuild cleanly.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        settle(rt);
    }
    builds_m.set(0);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            *s.note = 2;
            s.tab = 0;
        });
        settle(rt);
    }
    assert_parity(&rt_m, &rt_f, "vtab-fail-closed-tracked-change");
    assert!(
        builds_m.get() > 0,
        "invalidated row_reads must fail closed and rebuild rows"
    );

    // Fail-closed: viewport height change while Tab 0 is parked -> must rebuild cleanly.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        settle(rt);
    }
    builds_m.set(0);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.set_viewport((420.0, 420.0), 1.0);
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        settle(rt);
    }
    assert_parity(&rt_m, &rt_f, "vtab-fail-closed-viewport-change");
    assert!(
        builds_m.get() > 0,
        "viewport height change must fail closed and rebuild rows"
    );
}

#[test]
fn rest_flushes_parked_bytes_live_cores_and_parked_path_ids() {
    #[derive(Clone)]
    struct State {
        tab: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let body = memo(format!("rest-tab-{tab}"), tab, || {
            col()
                .w_full()
                .children((0..10).map(|i| text(format!("T{tab}-{i}")).key(format!("r-{i}"))))
        });
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt = Runtime::new(State { tab: 0 }, view, (360.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tab0_paths: Vec<String> = rt
        .tree
        .nodes
        .iter()
        .filter(|n| n.path.as_str().contains("rest-tab-0"))
        .map(|n| n.path.as_str().to_owned())
        .collect();
    assert!(tab0_paths.len() >= 11);

    // Switch 0 -> 1 -> 0 -> 1 so both `entries` and `live_cores` are exercised before `rest()`.
    for tab in [1, 0, 1] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = tab;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
    assert!(rt.commit.memo_reuse.parked.parked_id_count() >= tab0_paths.len());
    for p in &tab0_paths {
        assert!(
            rt.tree.path_ids.contains_key(p.as_str()),
            "parked path {p} should stay in path_ids prior to rest()"
        );
    }

    rt.rest();
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0, "rest() drops cold parked entries");
    assert_eq!(rt.commit.memo_reuse.parked.live_core_len(), 0, "rest() drops live cores");
    assert_eq!(rt.commit.memo_reuse.parked.total_nodes(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.total_bytes(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.lease_bytes(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.parked_id_count(), 0);
    for p in &tab0_paths {
        assert!(
            !rt.tree.path_ids.contains_key(p.as_str()),
            "rest() must prune parked path {p} from path_ids"
        );
    }
}
#[test]
fn same_size_edit_on_mounted_virtual_tab_never_resurrects_stale_text() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        use_region: bool,
        tab: usize,
        note: Tracked<u32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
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
                            40,
                            28.0,
                            move |_: &State, i| Cow::Owned(format!("t{tab}-r{i}")),
                            move |st: &State, i| {
                                let note = *st.note;
                                row().w_full().h(28.0).padding(4.0).child(
                                    text(format!("Row {i:02} note={note:02}"))
                                        .font(TextStyle::new(12.0, 400.0))
                                        .key("lbl"),
                                )
                            },
                        ),
                )
        };
        let body = if s.use_region {
            region(format!("edit-vtab-{tab}"), build_pane)
        } else {
            build_pane().key(format!("edit-vtab-{tab}"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt_m = Runtime::new(
        State { use_region: true, tab: 0, note: Tracked::new(11) },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        State { use_region: false, tab: 0, note: Tracked::new(11) },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_m);
    settle(&mut rt_f);

    // Unmount Tab 0 -> remount Tab 0 via warm splice (promotes `live_cores` for Tab 0).
    for tab in [1usize, 0] {
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                s.tab = tab;
            });
            settle(rt);
        }
    }
    assert_parity(&rt_m, &rt_f, "same-size-edit-after-splice");
    assert_eq!(rt_m.commit.memo_reuse.parked.live_core_len(), 1);

    // Same-size text edit while Tab 0 is live (`11` -> `22`, identical width/height/layout).
    // Must evict stale `live_cores` so switching away and back NEVER resurrects `note=11`.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            *s.note = 22;
        });
        settle(rt);
    }
    assert_parity(&rt_m, &rt_f, "same-size-edit-live");
    assert_eq!(
        rt_m.commit.memo_reuse.parked.live_core_len(),
        0,
        "rebuilt same-size virtual tab must evict stale live_core"
    );

    for tab in [1usize, 0] {
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                s.tab = tab;
            });
            settle(rt);
        }
    }
    assert_parity(&rt_m, &rt_f, "same-size-edit-remount-after-unmount");
    assert!(
        rt_m.tree
            .nodes
            .iter()
            .filter_map(|n| n.text())
            .any(|t| t.content.contains("note=22")),
        "remounted tab must show edited note=22"
    );
    assert!(
        !rt_m
            .tree
            .nodes
            .iter()
            .filter_map(|n| n.text())
            .any(|t| t.content.contains("note=11")),
        "remounted tab must never resurrect stale note=11"
    );
}

#[test]
fn different_virtual_list_same_path_and_geometry_fails_closed_on_row_key_mismatch() {
    struct State {
        use_region: bool,
        show_list: bool,
        dataset: u8,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = if s.show_list {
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
                                |st: &State, i| {
                                    let tag = if st.dataset == 0 { "alpha" } else { "beta" };
                                    Cow::Owned(format!("{tag}-{i}"))
                                },
                                |st: &State, i| {
                                    let tag = if st.dataset == 0 { "alpha" } else { "beta" };
                                    row().w_full().h(28.0).padding(4.0).child(
                                        text(format!("{tag} item {i}"))
                                            .font(TextStyle::new(12.0, 400.0))
                                            .key("lbl"),
                                    )
                                },
                            ),
                    )
            };
            if s.use_region {
                region("shared-vtab", build_pane)
            } else {
                build_pane().key("shared-vtab")
            }
        } else {
            col()
                .key("other-tab")
                .w_full()
                .child(text("other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt_m = Runtime::new(
        State { use_region: true, show_list: true, dataset: 0 },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        State { use_region: false, show_list: true, dataset: 0 },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_m);
    settle(&mut rt_f);
    assert_parity(&rt_m, &rt_f, "same-path-vlist-alpha");

    // Unmount `shared-vtab` (parks alpha-0.. rows), switch dataset to `beta` (same path, same
    // row count 60, same height 28), then remount `shared-vtab`.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.show_list = false;
        });
        settle(rt);
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.dataset = 1;
            s.show_list = true;
        });
        settle(rt);
    }
    assert_parity(&rt_m, &rt_f, "same-path-vlist-beta");
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        splices_before,
        "different row keys at the same path/geometry must fail closed"
    );
    assert!(
        rt_m.tree
            .nodes
            .iter()
            .filter_map(|n| n.text())
            .any(|t| t.content.contains("beta item")),
        "remounted list must show beta rows"
    );
}

#[test]
fn selected_row_reveal_fails_closed_on_warm_virtual_list_return() {
    struct State {
        use_region: bool,
        tab: usize,
        selected: Tracked<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let sel_key = format!("t{tab}-r{}", *s.selected);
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
                        .reveal_selected(true)
                        .virtual_selected_row(Some(sel_key.as_str()))
                        .virtual_rows(
                            60,
                            28.0,
                            move |_: &State, i| Cow::Owned(format!("t{tab}-r{i}")),
                            move |_: &State, i| {
                                row().w_full().h(28.0).padding(4.0).child(
                                    text(format!("Sel {tab}-{i}"))
                                        .font(TextStyle::new(12.0, 400.0))
                                        .key("lbl"),
                                )
                            },
                        ),
                )
        };
        let body = if s.use_region {
            region(format!("sel-vtab-{tab}"), build_pane)
        } else {
            build_pane().key(format!("sel-vtab-{tab}"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt_m = Runtime::new(
        State { use_region: true, tab: 0, selected: Tracked::new(40) },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        State { use_region: false, tab: 0, selected: Tracked::new(40) },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_m);
    settle(&mut rt_f);
    assert_parity(&rt_m, &rt_f, "sel-reveal-init");

    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        settle(rt);
    }
    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        settle(rt);
    }
    assert_parity(&rt_m, &rt_f, "sel-reveal-return-0");
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        splices_before,
        "reveal_selected virtual list must fail closed so note_selected_row runs"
    );
}

#[test]
fn overflowing_scroll_panel_preserves_cold_final_compact_cache_across_park_and_splice() {
    struct State {
        use_memo: bool,
        tab: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let pane = maybe_memo(s.use_memo, format!("cold-final-tab-{tab}"), tab, || {
            let cards = (0..18).map(|i| {
                row()
                    .key(format!("row-{i}"))
                    .w_full()
                    .h(48.0)
                    .padding(6.0)
                    .child(text(format!("Overflow tab {tab} row {i}")).key("lbl"))
            });
            col()
                .w_full()
                .h(180.0)
                .scroll(ScrollSpec::default())
                .children(cards)
        });
        col().key("root").w_full().h_full().child(pane)
    }

    let mut rt_m = Runtime::new(
        State { use_memo: true, tab: 0 },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        State { use_memo: false, tab: 0 },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_m.frame(0.0);
    rt_f.frame(0.0);
    assert_parity(&rt_m, &rt_f, "cold-final-init");

    for next_tab in [1usize, 0usize] {
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                s.tab = next_tab;
            });
            rt.frame(1.0 / 60.0);
        }
    }
    assert_parity(&rt_m, &rt_f, "cold-final-return");
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), 1);
    assert!(
        rt_m.stats.layout_solver_visits < rt_f.stats.layout_solver_visits / 2,
        "overflowing scroll panel must retain cold_final CompactCache (memo={} vs fresh={})",
        rt_m.stats.layout_solver_visits,
        rt_f.stats.layout_solver_visits
    );
}
