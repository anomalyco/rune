//! Regression tests for `MemoReuseCache::commit_flattened_with_frozen`:
//! - Rebasing empty 1-node virtual lists (`len == 1`) when rows remount on `CommitKind::Remount`
//!   so subsequent memo reuse renders every visible row identically to a fresh build.
//! - Excluding newly remounted non-reusable rows (`aspect_fit`, `modal`) and actively frozen
//!   selection text (`freeze_while_selected`) from `flattened` / `flattened_lists` (matching
//!   `flatten.rs`).

#![forbid(unsafe_code)]

use std::borrow::Cow;

use crate::render::Instance;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, Tracked, col, el, region, row,
    text,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    settle_step(rt);
}

fn settle_step<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..80 {
        if !rt.frame(1.0 / 60.0) {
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
    }
    let bytes_a: &[u8] = bytemuck::cast_slice::<Instance, u8>(&memo_rt.instances);
    let bytes_b: &[u8] = bytemuck::cast_slice::<Instance, u8>(&fresh_rt.instances);
    assert_eq!(bytes_a, bytes_b, "{step}: paint instances must match");
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn byte_x<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> f32 {
    let i = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = &rt.core().tree.nodes[i];
    let left = rt.core().node_target(i)[0] + rt.core().node_inset(n)[0];
    if byte == 0 {
        return left + 0.5;
    }
    let scale = rt.core().env.scale;
    let flow = n.text_layout().expect("laid-out text").view();
    let max_x = flow
        .range_boxes(0, byte, true)
        .into_iter()
        .map(|(bb, _)| bb.x1 / scale)
        .fold(0.0f32, f32::max);
    left + max_x
}

fn drag_select_pair<S: 'static>(
    a: &mut Runtime<S>,
    b: &mut Runtime<S>,
    key: &str,
    from: usize,
    to: usize,
) {
    let r = rect_of(a, key);
    let y = r[1] + r[3] * 0.5;
    let x0 = byte_x(a, key, from);
    let x1 = byte_x(a, key, to);
    for rt in [a, b] {
        rt.pointer_move(x0, y);
        rt.pointer_down(x0, y);
        rt.pointer_move(x1, y);
        rt.pointer_up(x1, y);
        rt.frame(1.0 / 60.0);
    }
}

fn click_blank<S: 'static>(rt: &mut Runtime<S>) {
    let b = rect_of(rt, "blank");
    let (x, y) = (b[0] + b[2] * 0.5, b[1] + b[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle_step(rt);
}

#[test]
fn virtual_list_scrolled_empty_then_remounted_rebases_span_for_subsequent_memo_reuse() {
    struct State {
        use_region: bool,
        hdr_tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let build_list = || {
            col()
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_overscan(0.5, 0.25)
                .virtual_rows(
                    20,
                    24.0,
                    |_: &State, i| Cow::Owned(format!("er-{i}")),
                    |_: &State, i| {
                        row()
                            .w_full()
                            .h(24.0)
                            .fill(Color { r: 0.14, g: 0.16, b: 0.2, a: 1.0 })
                            .child(
                                text(format!("Empty-remount row {i}"))
                                    .font(TextStyle::new(12.0, 400.0))
                                    .color(Color::WHITE)
                                    .key("lbl"),
                            )
                    },
                )
        };
        let list = if s.use_region {
            region("empty-vlist", build_list)
        } else {
            build_list().key("empty-vlist")
        };
        let vp = col()
            .key("vp")
            .w_full()
            .h(120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children([
                el().key("top-spacer").w_full().h(800.0),
                list,
                el().key("bot-spacer").w_full().h(800.0),
            ]);
        col()
            .key("root")
            .w_full()
            .h_full()
            .children([text(format!("tick={}", s.hdr_tick)).key("hdr"), vp])
    }

    let mut rt_m = Runtime::new(
        State { use_region: true, hdr_tick: 0 },
        view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        State { use_region: false, hdr_tick: 0 },
        view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_m);
    settle(&mut rt_f);

    // Scroll past the list and its trailing overscan so the list shrinks to a 1-node span.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update_if(|_, tx| {
            tx.instant();
            tx.scroll_to_y("vp", 1960.0);
            false
        });
        settle_step(rt);
    }
    let list_path = rt_m
        .commit
        .virtuals()
        .keys()
        .next()
        .expect("empty virtual_rows path")
        .clone();
    assert!(
        rt_m.commit.virtuals()[&list_path].range.is_empty(),
        "list past overscan must start empty (len == 1)"
    );
    assert_eq!(
        rt_m.commit.memo_reuse.flattened.values().next().expect("empty region cached").len,
        1
    );
    assert_eq!(
        rt_m.commit.memo_reuse.flattened_lists.values().next().expect("empty list cached").len,
        1
    );
    assert_parity(&rt_m, &rt_f, "initial-empty-vlist");

    // Scroll onto the list via `CommitKind::Remount`: the cached 1-node span must rebase to cover
    // every newly mounted row rather than staying stuck at `len == 1`.
    let (rebuilds0, remounts0) = (rt_m.stats.rebuilds, rt_m.stats.remounts);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update_if(|_, tx| {
            tx.instant();
            tx.scroll_to_y("vp", 820.0);
            false
        });
        settle_step(rt);
    }
    assert_eq!(rt_m.stats.rebuilds, rebuilds0, "scroll onto list must stay on Remount");
    assert!(rt_m.stats.remounts > remounts0, "scroll onto list must execute Remount");
    let mounted = rt_m.commit.virtuals()[&list_path].range.len();
    assert!(mounted >= 5, "visible rows must mount (got {mounted})");
    let expected_len = 1 + mounted * 2;
    assert_eq!(
        rt_m.commit.memo_reuse.flattened.values().next().expect("rebased region").len,
        expected_len
    );
    assert_eq!(
        rt_m.commit.memo_reuse.flattened_lists.values().next().expect("rebased list").len,
        expected_len
    );
    assert_parity(&rt_m, &rt_f, "remounted-from-empty");

    // Subsequent unrelated Rebuild reuses the cached memo: every visible row must survive reuse.
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.hdr_tick = 1;
        });
        settle_step(rt);
    }
    assert!(
        rt_m.commit.memo_reuse.last_reused_nodes >= expected_len,
        "subsequent Rebuild must reuse full rebased span ({} >= {expected_len})",
        rt_m.commit.memo_reuse.last_reused_nodes
    );
    assert_parity(&rt_m, &rt_f, "rebuild-memo-reuse-after-empty-remount");

    // Scroll completely off-screen past trailing overscan (`len == 1`) and back onto screen (`len > 1`), then reuse again.
    for y in [1960.0_f32, 860.0_f32] {
        for rt in [&mut rt_m, &mut rt_f] {
            rt.update_if(|_, tx| {
                tx.instant();
                tx.scroll_to_y("vp", y);
                false
            });
            settle_step(rt);
        }
    }
    let mounted2 = rt_m.commit.virtuals()[&list_path].range.len();
    assert!(mounted2 >= 5);
    assert_eq!(
        rt_m.commit.memo_reuse.flattened.values().next().expect("rebased region 2").len,
        1 + mounted2 * 2
    );
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.hdr_tick = 2;
        });
        settle_step(rt);
    }
    assert_parity(&rt_m, &rt_f, "roundtrip-empty-to-mounted-memo-reuse");
}

#[test]
fn remount_excludes_non_reusable_and_frozen_rows_from_flattened_cache() {
    // Parts A & B: newly mounted `aspect_fit` (fitted layout) and `modal` handler rows during
    // `CommitKind::Remount` must fail `nodes_reusable` and drop enclosing cached spans.
    for use_modal in [false, true] {
        struct NrState {
            use_region: bool,
            use_modal: bool,
            hdr_tick: u32,
        }

        fn nr_view(s: &NrState, _: &mut Cx<NrState>) -> El {
            let build_pane = || {
                col()
                    .w_full()
                    .h(120.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_overscan(0.5, 0.25)
                            .virtual_rows(
                                40,
                                24.0,
                                |_: &NrState, i| Cow::Owned(format!("nr-{i}")),
                                |st: &NrState, i| {
                                    if i == 25 {
                                        let special = if st.use_modal {
                                            el().key("row-modal")
                                                .size(48.0, 24.0)
                                                .fill(Color::WHITE)
                                                .modal(false, |_: &mut NrState| {})
                                        } else {
                                            el().key("row-fit")
                                                .w(48.0)
                                                .h(24.0)
                                                .aspect_fit(2.0)
                                                .fill(Color::WHITE)
                                        };
                                        row().w_full().h(24.0).child(special)
                                    } else {
                                        row().w_full().h(24.0).child(
                                            text(format!("Plain {i}"))
                                                .font(TextStyle::new(12.0, 400.0))
                                                .color(Color::WHITE)
                                                .key("lbl"),
                                        )
                                    }
                                },
                            ),
                    )
            };
            let pane = if s.use_region {
                region("nr-pane", build_pane)
            } else {
                build_pane().key("nr-pane")
            };
            col()
                .key("root")
                .w_full()
                .h_full()
                .children([text(format!("tick={}", s.hdr_tick)).key("hdr"), pane])
        }

        let mut rt_m = Runtime::new(
            NrState { use_region: true, use_modal, hdr_tick: 0 },
            nr_view,
            (320.0, 160.0),
            Env::new(true, 1.0),
        );
        let mut rt_f = Runtime::new(
            NrState { use_region: false, use_modal, hdr_tick: 0 },
            nr_view,
            (320.0, 160.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt_m);
        settle(&mut rt_f);
        assert!(!rt_m.commit.memo_reuse.flattened.is_empty());
        assert!(!rt_m.commit.memo_reuse.flattened_lists.is_empty());

        for rt in [&mut rt_m, &mut rt_f] {
            rt.update_if(|_, tx| {
                tx.instant();
                tx.scroll_to_y("nr-pane", 600.0);
                false
            });
            settle_step(rt);
        }
        assert!(
            rt_m.commit.memo_reuse.flattened.is_empty(),
            "use_modal={use_modal}: non-reusable remounted row must evict enclosing region span"
        );
        assert!(
            rt_m.commit.memo_reuse.flattened_lists.is_empty(),
            "use_modal={use_modal}: non-reusable remounted row must evict list span"
        );
        assert_parity(&rt_m, &rt_f, "remount-non-reusable-row");

        for rt in [&mut rt_m, &mut rt_f] {
            rt.update(|s, tx| {
                tx.instant();
                s.hdr_tick = 1;
            });
            settle_step(rt);
        }
        assert_parity(&rt_m, &rt_f, "rebuild-after-non-reusable-row");
    }

    // Part C: actively frozen selection text (`freeze_while_selected`) in a newly remounted row
    // must exclude the remounted subtree from `flattened` and `flattened_lists`.
    struct FrozenState {
        use_region: bool,
        ver: Tracked<u32>,
        hdr_tick: u32,
    }

    fn frozen_view(s: &FrozenState, _: &mut Cx<FrozenState>) -> El {
        let build_pane = || {
            col()
                .w_full()
                .h(120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .freeze_while_selected(true)
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_overscan(0.5, 0.25)
                        .virtual_rows(
                            40,
                            24.0,
                            |_: &FrozenState, i| Cow::Owned(format!("fr-{i}")),
                            |st: &FrozenState, i| {
                                let v = *st.ver;
                                row().w_full().h(24.0).child(
                                    text(format!("Item {i} v{v}"))
                                        .key(format!("t-{i}"))
                                        .selectable(true)
                                        .font(TextStyle::new(13.0, 400.0))
                                        .color(Color::WHITE),
                                )
                            },
                        ),
                )
        };
        let pane = if s.use_region {
            region("fr-pane", build_pane)
        } else {
            build_pane().key("fr-pane")
        };
        col().key("root").w_full().h_full().children([
            el().key("blank").w_full().h(30.0),
            text(format!("tick={}", s.hdr_tick)).key("hdr").h(20.0),
            pane,
        ])
    }

    let mut rt_m = Runtime::new(
        FrozenState { use_region: true, ver: Tracked::new(1), hdr_tick: 0 },
        frozen_view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        FrozenState { use_region: false, ver: Tracked::new(1), hdr_tick: 0 },
        frozen_view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_m);
    settle(&mut rt_f);

    // Freeze row 0 via selection, scroll far away, rebuild so the clean offscreen window caches
    // `fr-pane` and `rows`, then scroll back via `CommitKind::Remount` so frozen row 0 remounts.
    drag_select_pair(&mut rt_m, &mut rt_f, "t-0", 0, 6);
    assert_eq!(rt_m.selected_text().as_deref(), Some("Item 0"));
    assert!(!rt_m.core().edit.selectable.frozen_texts.is_empty());

    for rt in [&mut rt_m, &mut rt_f] {
        rt.update_if(|_, tx| {
            tx.instant();
            tx.scroll_to_y("fr-pane", 600.0);
            false
        });
        settle_step(rt);
        rt.update(|s, tx| {
            tx.instant();
            s.hdr_tick = 1;
        });
        settle_step(rt);
    }
    assert!(!rt_m.commit.memo_reuse.flattened.is_empty());
    assert!(!rt_m.commit.memo_reuse.flattened_lists.is_empty());

    for rt in [&mut rt_m, &mut rt_f] {
        rt.update_if(|_, tx| {
            tx.instant();
            tx.scroll_to_y("fr-pane", 0.0);
            false
        });
        settle_step(rt);
    }
    assert!(
        rt_m.commit.memo_reuse.flattened.is_empty(),
        "remounted frozen-text row must evict enclosing region span"
    );
    assert!(
        rt_m.commit.memo_reuse.flattened_lists.is_empty(),
        "remounted frozen-text row must evict list span"
    );
    assert_parity(&rt_m, &rt_f, "remount-frozen-row");

    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            *s.ver = 2;
        });
        settle_step(rt);
    }
    assert_parity(&rt_m, &rt_f, "rebuild-while-frozen");

    click_blank(&mut rt_m);
    click_blank(&mut rt_f);
    assert!(rt_m.core().edit.selectable.frozen_texts.is_empty());
    assert_parity(&rt_m, &rt_f, "rebuild-after-unfreeze");
    assert!(
        rt_m.tree
            .nodes
            .iter()
            .filter_map(|n| n.text())
            .any(|t| t.content.contains("Item 0 v2")),
        "unfrozen row 0 must reflect live version v2 without stale cached frozen text"
    );
}

#[test]
fn memo_reuse_cache_tables_gauge_tracks_capacity_rest_and_clear() {
    use crate::runtime::memo_reuse::{FlattenedMemo, MemoReuseCache, ParkedFlatSubtree};

    let memo = crate::memo::MemoCache::default();
    let mut reuse = MemoReuseCache::default();
    reuse.flattened.reserve(64);
    reuse.flattened_lists.reserve(32);
    reuse.flattened_siblings.reserve(32);
    reuse.split_scratch.reserve(256);
    reuse.park_staging.reserve(64);
    reuse.sync_tables_gauge();
    if procwatch::gauges_enabled() {
        let flat_entry = std::mem::size_of::<(u64, FlattenedMemo)>();
        let staging_cap_bytes =
            reuse.park_staging.capacity() * std::mem::size_of::<ParkedFlatSubtree>();
        let tables_before = reuse.table_bytes();
        assert!(tables_before >= 64 * flat_entry);
        assert!(tables_before >= staging_cap_bytes);
        assert!(crate::memo::live_gauge().get() >= tables_before as i64);
    }
    reuse.rest(&memo, false, None);
    assert_eq!(reuse.park_staging.capacity(), 0, "rest() must release park_staging capacity");
    assert!(reuse.split_scratch.capacity() <= 64);
    reuse.clear(None);
    if procwatch::gauges_enabled() {
        assert_eq!(reuse.table_bytes(), 0, "clear() must zero reuse table_bytes()");
    }
}

#[test]
fn matched_crop_alignment_is_part_of_same_visual() {
    let leading = el().matched_crop();
    let centered = el().matched_crop_centered();
    assert!(!crate::runtime::memo_reuse::same_visual(&el().vis, &centered.vis));
    assert!(!crate::runtime::memo_reuse::same_visual(&leading.vis, &centered.vis));
    assert!(crate::runtime::memo_reuse::same_visual(
        &leading.matched_crop_centered().vis,
        &centered.vis,
    ));
}

#[test]
fn rebuild_reused_span_preserves_geometry_across_reuse_and_discard_rollback() {
    use crate::memo;

    struct State {
        use_memo: bool,
        header_h: f32,
        tick: u32,
    }
    fn build_card() -> El {
        col()
            .w(240.0)
            .padding(8.0)
            .gap(4.0)
            .child(text("Header").key("hdr"))
            .child(
                col()
                    .key("inner")
                    .w_full()
                    .padding(6.0)
                    .gap(2.0)
                    .child(text("Body copy inside padded memo").key("body"))
                    .child(text("Footer").key("ftr")),
            )
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = if s.use_memo { memo("card", 0u32, build_card) } else { build_card().key("card") };
        // Keyed plain memo directly before a keyed plain non-memo sibling exercises coalescing
        // a zeroed plain-reused slot onto a preserved moved memo span.
        let plain_memo = if s.use_memo {
            memo("plain-memo", 0u32, || el().size(40.0, 20.0))
        } else {
            el().key("plain-memo").size(40.0, 20.0)
        };
        col()
            .key("root")
            .w_full()
            .h_full()
            .gap(4.0)
            .child(el().key("spacer").w_full().h(s.header_h))
            .child(card)
            .child(
                row()
                    .key("plain-row")
                    .gap(4.0)
                    .child(plain_memo)
                    .child(el().key("plain-sib").size(40.0, 20.0)),
            )
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let snap = |rt: &Runtime<State>, key: &str| {
        let idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect(key);
        let n = &rt.tree.nodes[idx];
        (idx, n.parent(), rt.node_local(idx), rt.node_target(idx), rt.node_inset(n))
    };

    let init = |use_memo| State { use_memo, header_h: 20.0, tick: 0 };
    let mut rt = Runtime::new(init(true), view, (320.0, 240.0), Env::new(true, 1.0));
    let mut ref_rt = Runtime::new(init(false), view, (320.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    settle(&mut ref_rt);
    assert_parity(&rt, &ref_rt, "init");

    let card0 = snap(&rt, "card");
    let inner0 = snap(&rt, "inner");
    let body0 = snap(&rt, "body");
    assert_ne!(card0.4, [0.0; 4], "card must carry non-zero padding inset");
    assert_ne!(inner0.4, [0.0; 4], "inner must carry non-zero padding inset");
    let builds0 = rt.commit.memo_builds();

    // 1. Steady rebuild moves `card` intact while its `moved_stub`s retain parent/local/target/inset,
    //    and `discard_measured` restores the original nodes and kept text layouts.
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    assert!(
        measured.memo_reused.iter().any(|s| s.same_path && s.moved && s.len >= 5),
        "card memo must reuse as a moved same_path span: {:?}",
        measured.memo_reused.iter().map(|s| (s.len, s.same_path, s.moved)).collect::<Vec<_>>()
    );
    let prev_g = rt.tree.prev_geom(if measured.owns_layout { &measured.layout } else { &rt.commit.layout });
    for (label, orig) in [("card", card0), ("inner", inner0), ("body", body0)] {
        let stub = &rt.tree.nodes[orig.0];
        assert!(stub.is_moved_stub(), "{label} must leave a moved_stub while measured");
        assert_eq!(
            (stub.parent(), prev_g.local(&rt.tree.nodes, orig.0), prev_g.target(&rt.tree.nodes, orig.0), prev_g.inset(stub)),
            (orig.1, orig.2, orig.3, orig.4),
            "{label} moved_stub must retain original parent/local/target/inset"
        );
    }
    rt.core_mut().discard_measured(measured);
    assert!(rt.tree.nodes.iter().all(|n| !n.is_moved_stub()));
    assert_eq!(snap(&rt, "card"), card0);
    assert_eq!(snap(&rt, "inner"), inner0);
    assert_eq!(snap(&rt, "body"), body0);
    assert!(
        rt.tree.nodes[body0.0].text_layout().is_some(),
        "discard_measured rollback must keep text_layout when preserved box matches stub"
    );

    // 2. Committed steady rebuild matches fresh reference (including coalesced plain sibling).
    for r in [&mut rt, &mut ref_rt] {
        r.update(|s, tx| {
            tx.instant();
            s.tick = 2;
        });
        settle_step(r);
    }
    assert_eq!(rt.commit.memo_builds(), builds0, "memo must remain reused");
    assert_parity(&rt, &ref_rt, "steady-rebuild");

    // 3. Shifting the reused memo root downward overwrites preserved pre-pass coordinates.
    for r in [&mut rt, &mut ref_rt] {
        r.update(|s, tx| {
            tx.instant();
            s.header_h = 48.0;
        });
        settle_step(r);
    }
    assert_ne!(snap(&rt, "body").3[1], body0.3[1], "shifted body target.y must update");
    assert_parity(&rt, &ref_rt, "shifted-rebuild");
}

#[test]
fn rebuild_text_epoch_skip_fails_closed_on_epoch_bump_and_parked_stale_epoch() {
    use crate::memo;

    struct State {
        use_memo: bool,
        active_tab: usize,
        tick: u32,
    }
    fn build_tab(tab: usize) -> El {
        col()
            .w_full()
            .padding(4.0)
            .gap(2.0)
            .children((0..4).map(|i| text(format!("tab {tab} row {i}")).key(format!("r-{i}"))))
    }
    fn build_live() -> El {
        col().w(260.0).padding(4.0).child(text("Persistent reused text").key("live-txt"))
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let live_card =
            if s.use_memo { memo("live-card", 0u32, build_live) } else { build_live().key("live-card") };
        let tab = s.active_tab;
        let tab_key = format!("tab-{tab}");
        let panel = if s.use_memo {
            memo(tab_key, tab, || build_tab(tab))
        } else {
            build_tab(tab).key(tab_key)
        };
        col()
            .key("root")
            .w_full()
            .h_full()
            .gap(4.0)
            .child(text(format!("tick {}", s.tick)).key("tick"))
            .child(live_card)
            .child(panel)
    }

    let init = |use_memo| State { use_memo, active_tab: 0, tick: 0 };
    let mut rt = Runtime::new(init(true), view, (320.0, 240.0), Env::new(true, 1.0));
    let mut ref_rt = Runtime::new(init(false), view, (320.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    settle(&mut ref_rt);
    let epoch0 = rt.text.text_epoch();
    assert_eq!(rt.commit.memo_reuse.committed_text_epoch, epoch0);

    // Steady rebuild and same-epoch parked-subtree splice share `committed_text_epoch`.
    for (tab, tick, label) in [
        (0, 1, "steady"),
        (1, 2, "park-tab-0"),
        (0, 3, "splice-tab-0"),
        (1, 4, "repark-tab-0"),
    ] {
        for r in [&mut rt, &mut ref_rt] {
            r.update(|s, tx| {
                tx.instant();
                s.active_tab = tab;
                s.tick = tick;
            });
            settle_step(r);
        }
        assert_parity(&rt, &ref_rt, label);
    }
    let splices_before_bump = rt.commit.memo_reuse.parked.splice_count();
    assert!(splices_before_bump >= 1, "tab-0 must have spliced at matching epoch");
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);

    // Bump `text_epoch` while `tab-0` is parked and advance `commit.text_epoch` (as an in-place
    // `live_size` / `materialize` bump does) without advancing `memo_reuse.committed_text_epoch`.
    rt.core_mut().text.invalidate_measurements();
    ref_rt.core_mut().text.invalidate_measurements();
    let bumped = rt.text.text_epoch();
    assert_ne!(bumped, epoch0);
    rt.core_mut().commit.text_epoch = bumped;
    assert_eq!(rt.commit.memo_reuse.committed_text_epoch, epoch0);

    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 0;
        s.tick = 5;
    });
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    assert!(
        measured.memo_reused.iter().any(|s| s.same_path && s.moved),
        "live-card must still be reused on the post-bump rebuild"
    );
    rt.apply(measured, &tx);
    settle_step(&mut rt);

    ref_rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 0;
        s.tick = 5;
    });
    settle_step(&mut ref_rt);

    assert_eq!(
        rt.commit.memo_reuse.parked.splice_count(),
        splices_before_bump,
        "stale parked tab-0 must not splice after text_epoch bump"
    );
    assert_eq!(rt.commit.memo_reuse.committed_text_epoch, bumped);
    assert!(
        rt.tree
            .nodes
            .iter()
            .filter(|n| !n.deferred_offscreen() && n.has_text())
            .all(|n| n.text_epoch() == bumped),
        "every live non-deferred text node (including reused live-card) must refresh to bumped epoch"
    );
    assert_parity(&rt, &ref_rt, "after-epoch-bump");

    // Subsequent steady rebuild runs at the updated `committed_text_epoch`.
    for r in [&mut rt, &mut ref_rt] {
        r.update(|s, tx| {
            tx.instant();
            s.tick = 6;
        });
        settle_step(r);
    }
    assert_parity(&rt, &ref_rt, "steady-after-epoch-bump");
}
