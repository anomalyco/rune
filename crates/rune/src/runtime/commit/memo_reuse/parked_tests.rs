//! Parity, invalidation, LRU cap, and lifecycle tests for [`ParkedSubtrees`].

use super::{MAX_PARKED_NODES, MAX_PARKED_SUBTREES, MIN_PARK_LEN};
use crate::render::Instance;
use crate::{
    Color, Cx, El, Env, Runtime, Spring, TextEdit, TextStyle, col, el, memo, row, text, text_input,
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

fn assert_same_tree<S: 'static>(memo_rt: &Runtime<S>, fresh_rt: &Runtime<S>, step: &str) {
    assert_eq!(
        memo_rt.commit.layout.live_count(),
        memo_rt.tree.nodes.len(),
        "{step}: live_count must equal tree.nodes.len()"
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
        assert_eq!(a.id, b.id, "{step}: node[{idx}] ({}) id", a.path);
        assert_eq!(a.path, b.path, "{step}: node[{idx}] path");
        assert_eq!(a.key, b.key, "{step}: node[{idx}] key");
        assert_eq!(a.parent(), b.parent(), "{step}: node[{idx}] parent");
        assert_eq!(a.local, b.local, "{step}: node[{idx}] local ({})", a.path);
        assert_eq!(
            a.target, b.target,
            "{step}: node[{idx}] target ({})",
            a.path
        );
        assert_eq!(
            memo_rt.tree.tables.node_inset(a),
            fresh_rt.tree.tables.node_inset(b),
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
    assert_eq!(memo_rt.hit.hits, fresh_rt.hit.hits, "{step}: hit rects");
    let bytes_a: &[u8] = bytemuck::cast_slice::<Instance, u8>(&memo_rt.instances);
    let bytes_b: &[u8] = bytemuck::cast_slice::<Instance, u8>(&fresh_rt.instances);
    assert_eq!(bytes_a, bytes_b, "{step}: paint instances must match");
}

fn step_both<S: 'static>(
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
struct TabState {
    use_memo: bool,
    active_tab: usize,
    tab_outer_ver: u32,
    tick: u32,
    inert: bool,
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

fn tab_view(s: &TabState, _: &mut Cx<TabState>) -> El {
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
    assert_eq!(rt_m.commit.memo.parked.len(), 0);

    // Switch Tab 0 -> Tab 1: Tab 0 unmounts and parks with sentinel Taffy slots while
    // `layout.live_count() == tree.nodes.len()` stays exact.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "switch-to-tab-1", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    assert_eq!(rt_m.commit.memo.parked.len(), 1, "tab-0 parked on unmount");
    assert!(
        rt_m.commit.memo.parked.total_nodes() >= MIN_PARK_LEN,
        "parked node count reflects detached subtree"
    );
    assert!(
        rt_m.commit.memo.parked.all_taffy_sentinels(),
        "parked nodes must hold sentinel Taffy slots"
    );
    assert_eq!(rt_m.commit.memo.parked.splice_count(), 0);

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
        rt_m.commit.memo.parked.splice_count(),
        1,
        "remounting tab-0 must hit warm parked splice"
    );
    assert_eq!(
        rt_m.commit.memo.parked.len(),
        1,
        "tab-0 removed on remount while tab-1 parked"
    );

    // Follow-up commit on Tab 0 hits live `memo_reuse` directly.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "tab-0-live-reuse", |rt| {
        rt.update(|s, _| s.tick += 1);
    });
    assert!(
        rt_m.commit.memo.last_reused_nodes >= MIN_PARK_LEN,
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
        rt_m.commit.memo.last_reused_nodes >= 24,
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
    assert_eq!(rt_m.commit.memo.parked.len(), 1);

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
        rt_m.commit.memo.parked.splice_count(),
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
    assert_eq!(rt_m.commit.memo.parked.len(), 1);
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
        rt_m.commit.memo.parked.splice_count(),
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
    assert_eq!(rt_m.commit.memo.parked.len(), 1);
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
        rt_m.commit.memo.parked.splice_count(),
        0,
        "inherited flatten mismatch must invalidate parked entry"
    );
}

#[test]
fn parked_subtrees_respect_lru_cap_rest_clear_and_age_expiry() {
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

    // Cycle across more tabs than `MAX_PARKED_SUBTREES`.
    for tab in 1..=(MAX_PARKED_SUBTREES + 4) {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = tab;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.commit.layout.live_count(), rt.tree.nodes.len());
        assert!(rt.commit.memo.parked.len() <= MAX_PARKED_SUBTREES);
        assert!(rt.commit.memo.parked.total_nodes() <= MAX_PARKED_NODES);
    }
    assert_eq!(rt.commit.memo.parked.len(), MAX_PARKED_SUBTREES);
    if procwatch::gauges_enabled() {
        let lease = rt.commit.memo.parked.lease_bytes();
        assert!(lease > 0, "parked lease tracks heap bytes");
        assert!(crate::memo::cold_gauge().get() >= lease as i64);
    }

    // `rest()` flushes all parked subtrees and releases lease bytes.
    rt.rest();
    assert_eq!(rt.commit.memo.parked.len(), 0);
    assert_eq!(rt.commit.memo.parked.total_nodes(), 0);
    assert_eq!(rt.commit.memo.parked.lease_bytes(), 0);

    // Re-park one tab, then verify `clear_memo()` flushes it too.
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo.parked.len(), 1);
    rt.commit.clear_memo();
    assert_eq!(rt.commit.memo.parked.len(), 0);
    assert_eq!(rt.commit.memo.parked.total_nodes(), 0);
    assert_eq!(rt.commit.memo.parked.lease_bytes(), 0);

    // Native `MemoCache::trim_unused(now_s)` expires parked subtrees aged `>= COLD_MAX_AGE_SECS`.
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
        assert_eq!(rt.commit.memo.parked.len(), 1);
        let now_s = rt.core().memo_cold_clock();
        rt.commit
            .memo
            .trim_unused(now_s + crate::memo::MemoCache::COLD_MAX_AGE_SECS - 1.0);
        assert_eq!(
            rt.commit.memo.parked.len(),
            1,
            "entry younger than COLD_MAX_AGE_SECS stays parked"
        );
        rt.commit
            .memo
            .trim_unused(now_s + crate::memo::MemoCache::COLD_MAX_AGE_SECS + 1.0);
        assert_eq!(
            rt.commit.memo.parked.len(),
            0,
            "entry aged >= COLD_MAX_AGE_SECS expires on trim_unused"
        );
        assert_eq!(rt.commit.memo.parked.total_nodes(), 0);
        assert_eq!(rt.commit.memo.parked.lease_bytes(), 0);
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
        rt_m.commit.memo.parked.len(),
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
        rt_m.commit.memo.parked.len(),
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
    assert_eq!(rt_m.commit.memo.parked.splice_count(), 0);
}
