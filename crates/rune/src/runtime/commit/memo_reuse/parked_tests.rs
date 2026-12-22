//! Parity, invalidation, LRU cap, and lifecycle tests for [`ParkedSubtrees`].

#![forbid(unsafe_code)]

use super::{MAX_PARKED_NODES, MAX_PARKED_SUBTREES, MIN_PARK_LEN};
use crate::render::Instance;
use crate::{
    Color, Cx, El, Env, RetainedRegion, Runtime, Spring, TextEdit, TextStyle, col, el, memo, row,
    text, text_input,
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

pub(super) fn assert_same_tree<S: 'static>(memo_rt: &Runtime<S>, fresh_rt: &Runtime<S>, step: &str) {
    assert_eq!(
        memo_rt.commit.layout.live_count(),
        memo_rt.tree.present_count(),
        "{step}: live_count must equal present_count (tree.live_len() - exiting_count)"
    );
    assert_eq!(
        memo_rt.tree.live_len(),
        fresh_rt.tree.live_len(),
        "{step}: node count"
    );
    for (idx, ((sa, a), (sb, b))) in memo_rt
        .tree
        .walk_nodes()
        .zip(fresh_rt.tree.walk_nodes())
        .enumerate()
    {
        assert_eq!(a.path, b.path, "{step}: node[{idx}] path");
        assert_eq!(a.key, b.key, "{step}: node[{idx}] key");
        assert_eq!(
            a.parent().and_then(|p| memo_rt.tree.get_node(p)).map(|n| n.path.as_str()),
            b.parent().and_then(|p| fresh_rt.tree.get_node(p)).map(|n| n.path.as_str()),
            "{step}: node[{idx}] parent",
        );
        assert_eq!(memo_rt.node_local(sa), fresh_rt.node_local(sb), "{step}: node[{idx}] local ({})", a.path);
        assert_eq!(
            memo_rt.node_target(sa), fresh_rt.node_target(sb),
            "{step}: node[{idx}] target ({})",
            a.path
        );
        assert_eq!(
            memo_rt.node_inset(a),
            fresh_rt.node_inset(b),
            "{step}: node[{idx}] inset ({})",
            a.path
        );
        assert_eq!(
            memo_rt.tree.tables.node_motion(a),
            fresh_rt.tree.tables.node_motion(b),
            "{step}: node[{idx}] motion ({})",
            a.path
        );
        assert_eq!(
            memo_rt.tree.tables.node_hover_within(a),
            fresh_rt.tree.tables.node_hover_within(b),
            "{step}: node[{idx}] hover_within ({})",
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
    fn hit_paths<S: 'static>(rt: &Runtime<S>) -> Vec<(&str, [f32; 4])> {
        rt.hit.hits.iter().map(|&(id, r)| (rt.tree.node(rt.tree.node_index.get(&id).expect("node not indexed")).path.as_str(), r)).collect()
    }
    assert_eq!(hit_paths(memo_rt), hit_paths(fresh_rt), "{step}: hit rects");
    let bytes_a: &[u8] = bytemuck::cast_slice::<Instance, u8>(&memo_rt.instances);
    let bytes_b: &[u8] = bytemuck::cast_slice::<Instance, u8>(&fresh_rt.instances);
    assert_eq!(bytes_a, bytes_b, "{step}: paint instances must match");
}

pub(super) fn step_both<S: 'static>(
    a: &mut Runtime<S>,
    b: &mut Runtime<S>,
    dt: f64,
    label: &str,
    mut f: impl FnMut(&mut Runtime<S>),
) {
    f(a);
    f(b);
    let anim_a = a.frame(dt);
    let anim_b = b.frame(dt);
    assert_eq!(anim_a, anim_b, "{label}: animating mismatch");
    assert_same_tree(a, b, label);
}

#[derive(Clone)]
pub(super) struct TabState {
    pub(super) use_memo: bool,
    pub(super) active_tab: usize,
    pub(super) tab_outer_ver: u32,
    pub(super) tick: u32,
    pub(super) inert: bool,
}

fn build_tab_body(tab: usize, use_memo: bool) -> El {
    let custom_spring = Spring::new(0.28, 0.12);
    let hover_enter = Spring::new(0.18, 0.0);
    let hover_exit = Spring::new(0.12, 0.0);
    let mut rows = Vec::with_capacity(8);
    for i in 0..8 {
        let card = maybe_memo(use_memo, format!("sub-card-{tab}-{i}"), (tab, i), || {
            row()
                .w_full()
                .gap(6.0)
                .padding(6.0)
                .radius(4.0)
                .fill(Color {
                    r: 0.14,
                    g: 0.16,
                    b: 0.2,
                    a: 1.0,
                })
                .children([
                    el().size(12.0, 12.0)
                        .radius(6.0)
                        .fill(Color::WHITE)
                        .key("dot"),
                    text(format!("Tab {tab} item {i} body text"))
                        .w_full()
                        .wrap()
                        .key("lbl"),
                ])
        });
        rows.push(card);
    }
    col()
        .w_full()
        .gap(4.0)
        .padding(8.0)
        .motion(custom_spring)
        .hover_motion_within(hover_enter, hover_exit)
        .children(rows)
}

pub(super) fn tab_view(s: &TabState, _: &mut Cx<TabState>) -> El {
    let tab = s.active_tab;
    let body = maybe_memo(
        s.use_memo,
        format!("tab-{tab}"),
        (tab, s.tab_outer_ver),
        || build_tab_body(tab, s.use_memo),
    );
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .gap(6.0)
        .children([text(format!("tick {}", s.tick)).key("hdr"), body]);
    if s.inert {
        root = root.inert();
    }
    root
}

#[test]
fn unmount_parks_and_warm_remount_splices_with_exact_parity_and_live_count() {
    let init = |use_memo| TabState {
        use_memo,
        active_tab: 0,
        tab_outer_ver: 0,
        tick: 0,
        inert: false,
    };
    let mut rt_m = Runtime::new(init(true), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(init(false), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "mount-tab-0", |_| {});
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);

    // Switch Tab 0 -> Tab 1: Tab 0 unmounts and parks with sentinel Taffy slots while
    // `layout.live_count() == tree.present_count()` stays exact.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "switch-to-tab-1", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1, "tab-0 parked on unmount");
    assert!(
        rt_m.commit.memo_reuse.parked.total_nodes() >= MIN_PARK_LEN,
        "parked node count reflects detached subtree"
    );
    assert!(rt_m.commit.memo_reuse.parked.all_slots_parked_in(&rt_m.commit.layout, &rt_m.tree));
    assert_eq!(rt_m.commit.layout.parked_count(), rt_m.commit.memo_reuse.parked.total_nodes());
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), 0);

    // Switch back Tab 1 -> Tab 0: warm remount splices Tab 0 linearly from `ParkedSubtrees`
    // and parks Tab 1 instead, matching a fresh un-memoized build byte for byte.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "remount-tab-0-warm-splice",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = 0;
            });
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        1,
        "remounting tab-0 must hit warm parked splice"
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        1,
        "tab-0 removed on remount while tab-1 parked"
    );

    // Follow-up commit on Tab 0 hits live `memo_reuse` directly.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "tab-0-live-reuse", |rt| {
        rt.update(|s, _| s.tick += 1);
    });
    assert!(
        rt_m.commit.memo_reuse.last_reused_nodes >= MIN_PARK_LEN,
        "spliced tab re-enters live flattened cache"
    );

    // Bump Tab 0's outer version so the outer memo rebuilds while its nested `sub-card-*` memos
    // remain unchanged and reuse live via `nested_flats` re-registration.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "tab-0-nested-live-reuse",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.tab_outer_ver += 1;
            });
        },
    );
    assert!(
        rt_m.commit.memo_reuse.last_reused_nodes >= 24,
        "nested memos inside spliced tab remain live-reusable"
    );
}

#[test]
fn scale_and_text_epoch_mismatch_invalidate_parked_splice() {
    let init = |use_memo| TabState {
        use_memo,
        active_tab: 0,
        tab_outer_ver: 0,
        tick: 0,
        inert: false,
    };
    let mut rt_m = Runtime::new(init(true), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(init(false), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "init", |_| {});

    // Park Tab 0.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "park-tab-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);

    // Bump `text_epoch` while Tab 0 is parked.
    let (orig_sans, orig_mono) = {
        let (s, m) = rt_m.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" {
        "sans-serif"
    } else {
        "monospace"
    };
    assert!(rt_m.core_mut().text.set_families(next_sans, &orig_mono));
    assert!(rt_f.core_mut().text.set_families(next_sans, &orig_mono));

    // Switch back to Tab 0: `text_epoch` mismatch must bypass parked splice cleanly.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "remount-after-text-epoch-bump",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = 0;
            });
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        0,
        "text_epoch mismatch must invalidate parked entry"
    );

    // Park Tab 0 again, then change scale (`1.0 -> 2.0`) before switching back.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "re-park-tab-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "scale-2x-on-tab-1",
        |rt| {
            rt.set_viewport((480.0, 360.0), 2.0);
        },
    );
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "remount-after-scale-change",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = 0;
            });
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        0,
        "scale change must invalidate parked entry"
    );

    // Park Tab 0 at 2x scale, then toggle ancestor `inert` (same `Built::id`, different
    // `InheritedFlatten`) before remounting Tab 0: must bypass parked splice cleanly.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "re-park-tab-0-for-inert",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = 1;
            });
        },
    );
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    let splices_before_inert = rt_m.commit.memo_reuse.parked.splice_count();
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "remount-after-inert-toggle",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.inert = true;
                s.active_tab = 0;
            });
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        splices_before_inert,
        "inherited flatten mismatch must invalidate parked entry"
    );
}

#[test]
fn parked_subtrees_respect_lru_cap_rest_clear_and_age_expiry() {
    #[derive(Clone)]
    struct MultiTabState {
        active_tab: usize,
        blocks_per_tab: usize,
    }
    fn multi_tab_view(s: &MultiTabState, _: &mut Cx<MultiTabState>) -> El {
        let tab = s.active_tab;
        let blocks = (0..s.blocks_per_tab).map(|b| {
            memo(format!("cap-t{tab}-b{b}"), (tab, b), || {
                col()
                    .w_full()
                    .children((0..15usize).map(|k| el().size(4.0, 4.0).key(format!("n-{k}"))))
            })
        });
        col()
            .key("root")
            .w_full()
            .h_full()
            .children(blocks)
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!((MAX_PARKED_SUBTREES, MAX_PARKED_NODES, super::MAX_PARKED_BYTES), (1_024, 65_536, 12 << 20));
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!((MAX_PARKED_SUBTREES, MAX_PARKED_NODES, super::MAX_PARKED_BYTES), (16, 16_384, 2 << 20));

    // Use 64 lightweight 16-node memos per tab on desktop (4 on mobile) so tab switches exceed
    // `MAX_PARKED_SUBTREES` while staying under `COLD_GRACE_COMMITS`, `MAX_PARKED_NODES`, and `MAX_PARKED_BYTES`.
    let blocks_per_tab = if MAX_PARKED_SUBTREES > 32 { 64 } else { 4 };
    let total_tabs = MAX_PARKED_SUBTREES / blocks_per_tab + 2;
    let mut rt = Runtime::new(
        MultiTabState {
            active_tab: 0,
            blocks_per_tab,
        },
        multi_tab_view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Cycle across more subtrees than `MAX_PARKED_SUBTREES`.
    for tab in 1..=total_tabs {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = tab;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.commit.layout.live_count(), rt.tree.live_len());
        assert!(rt.commit.memo_reuse.parked.len() <= MAX_PARKED_SUBTREES);
        assert!(rt.commit.memo_reuse.parked.total_nodes() <= MAX_PARKED_NODES);
        assert!(rt.commit.memo_reuse.parked.accounted_bytes() <= super::MAX_PARKED_BYTES);
        assert!(rt.commit.memo_reuse.parked.lease_bytes() <= super::MAX_PARKED_BYTES);
    }
    assert_eq!(rt.commit.memo_reuse.parked.len(), MAX_PARKED_SUBTREES);
    if procwatch::gauges_enabled() {
        let lease = rt.commit.memo_reuse.parked.lease_bytes();
        assert!(lease > 0, "parked lease tracks heap bytes");
        assert!(crate::memo::cold_gauge().get() >= lease as i64);
    }

    // `rest()` flushes all parked subtrees and releases lease bytes.
    rt.rest();
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.total_nodes(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.lease_bytes(), 0);

    // Re-park one tab, then verify `clear_memo()` flushes it too.
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), blocks_per_tab);
    rt.commit.clear_memo(&mut rt.tree, &mut rt.scene);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.total_nodes(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.lease_bytes(), 0);

    // Native `CommitState::trim_unused(now_s)` expires parked subtrees aged `>= COLD_MAX_AGE_SECS`.
    #[cfg(not(target_arch = "wasm32"))]
    {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 2;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.commit.memo_reuse.parked.len(), blocks_per_tab);
        let now_s = rt.core().memo_cold_clock();
        rt.commit
            .trim_unused(now_s + crate::memo::MemoCache::COLD_MAX_AGE_SECS - 1.0, &mut rt.tree, &mut rt.scene);
        assert_eq!(
            rt.commit.memo_reuse.parked.len(),
            blocks_per_tab,
            "entry younger than COLD_MAX_AGE_SECS stays parked"
        );
        rt.commit
            .trim_unused(now_s + crate::memo::MemoCache::COLD_MAX_AGE_SECS + 1.0, &mut rt.tree, &mut rt.scene);
        assert_eq!(
            rt.commit.memo_reuse.parked.len(),
            0,
            "entry aged >= COLD_MAX_AGE_SECS expires on trim_unused"
        );
        assert_eq!(rt.commit.memo_reuse.parked.total_nodes(), 0);
        assert_eq!(rt.commit.memo_reuse.parked.lease_bytes(), 0);
    }
}

#[test]
fn ineligible_small_and_input_subtrees_do_not_park() {
    #[derive(Clone)]
    struct State {
        use_memo: bool,
        show_input_tab: bool,
        show_small_tab: bool,
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = if s.show_input_tab {
            maybe_memo(s.use_memo, "input-tab", s.edit.clone(), || {
                let mut kids: Vec<El> = (0..20)
                    .map(|i| el().size(16.0, 10.0).key(format!("p-{i}")))
                    .collect();
                kids.push(text_input(&s.edit, TextStyle::new(13.0, 400.0)).key("fld"));
                col().w_full().children(kids)
            })
        } else if s.show_small_tab {
            maybe_memo(s.use_memo, "small-tab", 0u32, || {
                col()
                    .w_full()
                    .children([text("a").key("a"), text("b").key("b")])
            })
        } else {
            col().key("empty").w_full()
        };
        col().key("root").w_full().h_full().child(body)
    }

    let make = |use_memo| State {
        use_memo,
        show_input_tab: true,
        show_small_tab: false,
        edit: TextEdit::new("hello"),
    };
    let mut rt_m = Runtime::new(make(true), view, (320.0, 240.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(make(false), view, (320.0, 240.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "mount-input-tab", |_| {});

    // Unmount input-bearing tab: must NOT park.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "unmount-input-tab",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.show_input_tab = false;
                s.show_small_tab = true;
            });
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        0,
        "input subtree must not park"
    );

    // Unmount small (< MIN_PARK_LEN) tab: must NOT park.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "unmount-small-tab",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.show_small_tab = false;
            });
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        0,
        "small subtree must not park"
    );

    // Remount input tab: matches fresh build cleanly.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "remount-input-tab",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.show_input_tab = true;
            });
        },
    );
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), 0);
}

#[test]
fn animated_exit_and_rapid_remount_keep_parity_and_live_count() {
    let init = |use_memo| TabState {
        use_memo,
        active_tab: 0,
        tab_outer_ver: 0,
        tick: 0,
        inert: false,
    };
    let mut rt_m = Runtime::new(init(true), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(init(false), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "init-animated", |_| {});

    // Animated switch Tab 0 -> Tab 1 (no `tx.instant()`): Tab 0 nodes enter `Exiting` in
    // `tree.exiting_slots()` while `layout.live_count() == tree.present_count()` (zero parked Taffy
    // slots) and Tab 0 still parks cleanly.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "animated-switch-tab-1",
        |rt| {
            rt.update(|s, _| s.active_tab = 1);
        },
    );
    assert!(
        rt_m.tree.has_exiting(),
        "animated unmount must retain exiting nodes in TreeState"
    );
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);

    // Step two frames mid-exit, then rapidly switch back to Tab 0 before exits finish.
    for f in 0..2 {
        step_both(
            &mut rt_m,
            &mut rt_f,
            1.0 / 60.0,
            &format!("mid-exit-{f}"),
            |_| {},
        );
    }
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "rapid-remount-tab-0",
        |rt| {
            rt.update(|s, _| s.active_tab = 0);
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        1,
        "rapid remount mid-exit must warm-splice from ParkedSubtrees"
    );
    for f in 0..45 {
        step_both(
            &mut rt_m,
            &mut rt_f,
            1.0 / 60.0,
            &format!("settle-{f}"),
            |_| {},
        );
    }
    assert_eq!(rt_m.commit.layout.live_count(), rt_m.tree.live_len());
}

#[test]
fn measurement_retry_preserves_parking_and_pass2_parked_splice() {
    #[derive(Clone)]
    struct RetryState {
        use_memo: bool,
        active_tab: usize,
    }

    fn retry_view(s: &RetryState, cx: &mut Cx<RetryState>) -> El {
        // Changing `probe`'s height on tab switch forces `settle_layout_reads` to discard Pass 1
        // and run Pass 2 within the same commit.
        let probe_h = if s.active_tab == 0 { 24.0 } else { 44.0 };
        let seen_h = cx.layout("probe").map_or(probe_h, |r| r[3]);
        let tab = s.active_tab;
        let body = maybe_memo(s.use_memo, format!("retry-tab-{tab}"), tab, || {
            build_tab_body(tab, s.use_memo)
        });
        col().key("root").w_full().h_full().gap(4.0).children([
            el().key("probe").size(160.0, probe_h).fill(Color::WHITE),
            text(format!("seen_h={seen_h:.0}")).key("seen"),
            body,
        ])
    }

    let make = |use_memo| RetryState {
        use_memo,
        active_tab: 0,
    };
    let mut rt_m = Runtime::new(make(true), retry_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(make(false), retry_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "retry-mount-tab-0", |_| {});

    // Switch Tab 0 -> Tab 1 triggers Pass 1 -> Pass 2 retry; Tab 0 must STILL park.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "retry-switch-to-tab-1",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = 1;
            });
        },
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        1,
        "Pass 1 -> Pass 2 retry must preserve staged parked snapshot for Tab 0"
    );

    // Switch back Tab 1 -> Tab 0 also triggers Pass 1 -> Pass 2 retry; Pass 2 must STILL splice
    // Tab 0 cleanly (giving >= 2 splices across Pass 1 + Pass 2) and park Tab 1.
    step_both(
        &mut rt_m,
        &mut rt_f,
        1.0 / 60.0,
        "retry-remount-tab-0",
        |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.active_tab = 0;
            });
        },
    );
    assert!(
        rt_m.commit.memo_reuse.parked.splice_count() >= 2,
        "Pass 2 retry must still warm-splice parked Tab 0 (got {})",
        rt_m.commit.memo_reuse.parked.splice_count()
    );
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        1,
        "Tab 1 parked on retry switch"
    );
    assert_eq!(rt_m.commit.layout.live_count(), rt_m.tree.live_len());
}

#[test]
fn retained_sibling_range_parks_and_splices_across_tab_restore() {
    struct SibTabState {
        use_memo: bool,
        active_tab: usize,
        status_step: u32,
        status_region: RetainedRegion,
    }

    fn sib_tab_view(s: &SibTabState, _: &mut Cx<SibTabState>) -> El {
        let body =
            if s.active_tab == 0 {
                maybe_memo(s.use_memo, "sib-tab-0", 0u32, || {
                    let status =
                        s.status_region
                            .view("status", |st: &SibTabState, _| {
                                row().key("status-inner").w_full().h(28.0).child(
                                    text(format!("step={}", st.status_step)).key("status-lbl"),
                                )
                            })
                            .w_full()
                            .h(28.0);
                    let mut rows = Vec::with_capacity(8);
                    for i in 0..8 {
                        rows.push(
                            row()
                                .key(format!("sib-row-{i}"))
                                .w_full()
                                .h(22.0)
                                .children([
                                    el().size(10.0, 10.0).fill(Color::WHITE).key("dot"),
                                    text(format!("Sibling row {i}")).key("txt"),
                                ]),
                        );
                    }
                    let mut container = col().w_full().h(260.0).gap(2.0);
                    for r in rows {
                        container = container.child(r);
                    }
                    container.child(status).child(text("Footer").key("footer"))
                })
            } else {
                maybe_memo(s.use_memo, "sib-tab-1", 1u32, || {
                    col()
                        .w_full()
                        .h(260.0)
                        .child(text("Other tab").key("other"))
                })
            };
        col().key("root").w_full().h_full().child(body)
    }

    let make = |use_memo| SibTabState {
        use_memo,
        active_tab: 0,
        status_step: 1,
        status_region: RetainedRegion::new(),
    };
    let mut rt_m = Runtime::new(
        make(true),
        sib_tab_view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        make(false),
        sib_tab_view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    step_both(&mut rt_m, &mut rt_f, 0.0, "sib-mount-0", |_| {});

    // Unmount Tab 0: its 24-node sibling range around `RetainedRegion` must park.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "sib-switch-1", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert_eq!(
        rt_m.commit.memo_reuse.parked.len(),
        1,
        "retained-sibling span must park on unmount"
    );

    // Restore Tab 0: retained region is not in `mounted` from the previous commit, yet parked
    // sibling splice must still fire and match a fresh build byte for byte.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "sib-restore-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
            s.status_step = 2;
        });
    });
    assert_eq!(
        rt_m.commit.memo_reuse.parked.splice_count(),
        1,
        "restoring tab with RetainedRegion must warm-splice parked sibling range"
    );
    assert_eq!(rt_m.commit.layout.live_count(), rt_m.tree.live_len());
}

#[test]
fn cold_eviction_byte_budget_and_unmount_epoch_drift_prune_parked() {
    let mut rt = Runtime::new(
        TabState {
            use_memo: true,
            active_tab: 0,
            tab_outer_ver: 0,
            tick: 0,
            inert: false,
        },
        tab_view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Park Tab 0, then verify `evict_memo_prefix` and direct `CommitState::rest()` prune it.
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
    let single_accounted = rt.commit.memo_reuse.parked.accounted_bytes();
    assert!(single_accounted > rt.commit.memo_reuse.parked.total_bytes());
    rt.commit.evict_memo_prefix("tab-0", &mut rt.tree, &mut rt.scene);
    assert_eq!(
        rt.commit.memo_reuse.parked.len(),
        0,
        "evict_prefix prunes parked snapshot"
    );

    // Enforce tight byte budget including deque capacity: allows one tab, evicts oldest when
    // second tab parks, keeps lease_bytes() <= budget, and rejects oversized snapshots outright.
    let tight_budget = single_accounted.saturating_add(256);
    rt.commit.memo_reuse.parked.set_max_bytes_for_test(Some(tight_budget));
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 2;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
    assert!(rt.commit.memo_reuse.parked.lease_bytes() <= tight_budget);
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 3;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_reuse.parked.len(),
        1,
        "byte budget must evict oldest parked subtree"
    );
    assert!(rt.commit.memo_reuse.parked.accounted_bytes() <= tight_budget);
    assert!(rt.commit.memo_reuse.parked.lease_bytes() <= tight_budget);

    // Direct `CommitState::rest()` flushes parked subtrees even without calling `Runtime::rest()`.
    rt.commit.rest(&mut rt.tree, &mut rt.scene);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.total_bytes(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.lease_bytes(), 0);

    // Oversized snapshot (> byte budget) is rejected outright.
    rt.commit.memo_reuse.parked.set_max_bytes_for_test(Some(1));
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 4;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_reuse.parked.len(),
        0,
        "oversized subtree must not park"
    );
    rt.commit.memo_reuse.parked.set_max_bytes_for_test(None);

    // Font/text epoch drift coinciding with unmount must refuse to snapshot stale outgoing nodes.
    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" {
        "sans-serif"
    } else {
        "monospace"
    };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 5;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_reuse.parked.len(),
        0,
        "stale outgoing text_epoch coinciding with unmount must not park"
    );
}
#[test]
fn warm_nine_tab_switching_drops_text_layouts_on_park_and_splices_cleanly() {
    let init = |use_memo| TabState { use_memo, active_tab: 0, tab_outer_ver: 0, tick: 0, inert: false };
    let mut rt_m = Runtime::new(init(true), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(init(false), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "warm9-init-0", |_| {});

    for tab in 1..9 {
        step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, &format!("warm9-visit-{tab}"), |rt| {
            rt.update(|s, tx| { tx.instant(); s.active_tab = tab; });
        });
    }
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 8);
    assert_eq!(
        rt_m.commit.memo_reuse.parked.retained_text_layout_count(&rt_m.tree),
        0,
        "parked subtrees must drop Rc<BrokenParagraph> clones so TextSystem::trim_unused is never pinned"
    );
    assert!(rt_m.commit.memo_reuse.parked.accounted_bytes() <= super::MAX_PARKED_BYTES);
    assert!(rt_m.commit.memo_reuse.parked.lease_bytes() <= super::MAX_PARKED_BYTES);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "warm9-return-0", |rt| {
        rt.update(|s, tx| { tx.instant(); s.active_tab = 0; });
    });
    assert!(rt_m.commit.memo_reuse.parked.splice_count() > splices0);

    // Single-line `CustomTextLayout` also drops its layout on park while parking cleanly.
    use crate::text::{CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, TextMeasureRequest, TextMeasurer, VisualCluster};
    struct HeavyClusterMeasurer;
    impl TextMeasurer for HeavyClusterMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            let clusters = (0..2500usize).map(|k| VisualCluster { bytes: 0..1, x: (k as f32)..(k as f32 + 1.0) }).collect();
            let carets = (0..2500usize).map(|k| CaretStop { byte: 0, side: CaretSide::Downstream, x: k as f32 }).collect();
            Some(MeasuredText {
                lines: vec![MeasuredLine {
                    bytes: 0..req.display.len(), end: LineEnd::EndOfText, top: 0.0, height: 16.0,
                    baseline: 12.0, advance: 40.0, full_advance: 40.0, clusters, carets,
                }],
            })
        }
    }
    let ts = crate::text::TextSystem::with_config(
        crate::text::FontConfig::new().measurer(std::rc::Rc::new(HeavyClusterMeasurer)),
    );
    let view = |tab: &usize, _: &mut Cx<usize>| {
        let t = *tab;
        col().key("root").w_full().h_full().child(memo(format!("ct-{t}"), t, || {
            col().w_full().child(text("x").key("heavy")).children((0..15usize).map(|k| el().size(4.0, 4.0).key(format!("p-{k}"))))
        }))
    };
    let mut rt_c = Runtime::with_text(0usize, view, (240.0, 120.0), Env::new(true, 1.0), ts);
    rt_c.frame(0.0);
    rt_c.update(|t, tx| { tx.instant(); *t = 1; });
    rt_c.frame(1.0 / 60.0);
    assert_eq!(rt_c.commit.memo_reuse.parked.len(), 1, "subtree still parks after dropping oversized custom layout");
    assert_eq!(rt_c.commit.memo_reuse.parked.retained_text_layout_count(&rt_c.tree), 0, "multi-cluster CustomTextLayout > 64 KiB must drop");
}
