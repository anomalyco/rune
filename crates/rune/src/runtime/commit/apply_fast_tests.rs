//! Parity tests for `RuntimeCore::apply` fast paths: skipping `memo_reused` spans in `any_gone`,
//! `preserve_unchanged_epochs`, `carry_live_bindings`, `scan_new_tree`, `landing_holds`, scroll
//! viewport sync, `clean_apply_spans`, `check_unkeyed_shifts_into`, and the
//! `update_layer_paint_order` structural guard.
use super::*;
use crate::el::{Align, Side};
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el, memo, text};

#[test]
fn any_outside_old_spans_matches_full_scan_for_ordered_reordered_and_moved_modes() {
    use memo_reuse::{ReusedSpan, any_outside_old_spans};

    let old_len = 24usize;
    let new_len = 26usize;

    let collect_fast = |reused: &[ReusedSpan], only_moved: bool| -> Vec<usize> {
        let mut scratch = Vec::new();
        let mut visited = Vec::new();
        let hit = any_outside_old_spans(old_len, new_len, reused, only_moved, &mut scratch, |oi| {
            visited.push(oi);
            false
        });
        assert!(!hit);
        visited
    };

    let collect_naive = |reused: &[ReusedSpan], only_moved: bool| -> Vec<usize> {
        (0..old_len)
            .filter(|&oi| {
                !reused.iter().any(|s| {
                    let ok = if only_moved { s.moved } else { s.same_path };
                    ok && s.len > 0
                        && s.old_start.checked_add(s.len).is_some_and(|e| e <= old_len)
                        && s.new_start.checked_add(s.len).is_some_and(|e| e <= new_len)
                        && oi >= s.old_start
                        && oi < s.old_start + s.len
                })
            })
            .collect()
    };

    // Ordered spans (zero-alloc path) with mixed `moved`, `same_path: false`, and out-of-bounds.
    let ordered = [
        ReusedSpan { new_start: 1, old_start: 2, len: 4, same_path: true, moved: true },
        ReusedSpan { new_start: 6, old_start: 7, len: 3, same_path: true, moved: false },
        ReusedSpan { new_start: 10, old_start: 11, len: 3, same_path: false, moved: false },
        ReusedSpan { new_start: 15, old_start: 16, len: 4, same_path: true, moved: true },
        ReusedSpan { new_start: 24, old_start: 22, len: 5, same_path: true, moved: true },
    ];
    assert_eq!(collect_fast(&ordered, false), collect_naive(&ordered, false));
    assert_eq!(collect_fast(&ordered, true), collect_naive(&ordered, true));

    // Reordered `old_start` (sorted fallback path).
    let reordered = [
        ReusedSpan { new_start: 1, old_start: 14, len: 4, same_path: true, moved: true },
        ReusedSpan { new_start: 6, old_start: 3, len: 5, same_path: true, moved: false },
        ReusedSpan { new_start: 12, old_start: 9, len: 2, same_path: true, moved: true },
    ];
    assert_eq!(collect_fast(&reordered, false), collect_naive(&reordered, false));
    assert_eq!(collect_fast(&reordered, true), collect_naive(&reordered, true));

    // Early exit stops at the first matching un-reused index.
    let mut scratch = Vec::new();
    let mut seen = Vec::new();
    let found = any_outside_old_spans(old_len, new_len, &reordered, false, &mut scratch, |oi| {
        seen.push(oi);
        oi == 8
    });
    assert!(found);
    assert_eq!(seen, vec![0, 1, 2, 8]);
}

#[test]
fn any_gone_parity_across_streaming_memo_reuse_removal_and_revival() {
    #[derive(Clone)]
    struct State {
        use_memo: bool,
        tokens: u32,
        show_badge: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let past = |k: u32| {
            let build = move || {
                col().size(200.0, 24.0).children([
                    text(format!("row-{k}")),
                    el().size(12.0, 12.0).fill(Color::WHITE),
                ])
            };
            if s.use_memo {
                memo(format!("past-{k}"), k, build)
            } else {
                build().key(format!("past-{k}"))
            }
        };
        let mut root = col().w_full().h_full().children((0..8).map(past));
        if s.show_badge {
            root = root.child(
                el().key("badge")
                    .size(40.0, 20.0)
                    .fill(Color::BLACK)
                    .transition(rune_motion::Transition::opacity()),
            );
        }
        root.child(text(format!("stream-{}", s.tokens)).key("stream"))
    }

    let make = |use_memo| {
        Runtime::new(
            State { use_memo, tokens: 0, show_badge: true },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        )
    };
    let (mut memo_rt, mut fresh_rt) = (make(true), make(false));
    let mut t = 0.0;
    memo_rt.frame(t);
    fresh_rt.frame(t);

    let step_both = |memo_rt: &mut Runtime<State>, fresh_rt: &mut Runtime<State>, t: &mut f64, f: fn(&mut State)| {
        *t += 1.0 / 60.0;
        memo_rt.update(|s, _| f(s));
        fresh_rt.update(|s, _| f(s));
        memo_rt.frame(*t);
        fresh_rt.frame(*t);
        assert_eq!(memo_rt.core().tree.nodes.len(), fresh_rt.core().tree.nodes.len());
        assert_eq!(memo_rt.core().scene.exiting().len(), fresh_rt.core().scene.exiting().len());
        for (a, b) in memo_rt.core().tree.nodes.iter().zip(&fresh_rt.core().tree.nodes) {
            assert_eq!((a.id, a.parent(), memo_rt.core().node_local_of(a)), (b.id, b.parent(), fresh_rt.core().node_local_of(b)));
        }
    };

    // Streaming token with memo reuse (`any_gone == false`).
    step_both(&mut memo_rt, &mut fresh_rt, &mut t, |s| s.tokens += 1);
    assert!(memo_rt.core().scene.exiting().is_empty());

    // Remove badge (`any_gone == true` -> retained exit node appended).
    step_both(&mut memo_rt, &mut fresh_rt, &mut t, |s| s.show_badge = false);
    assert_eq!(memo_rt.core().scene.exiting().len(), 1);

    // Stream while badge is still exiting (exiting tail past `old_present_len` must keep `any_gone == true`).
    step_both(&mut memo_rt, &mut fresh_rt, &mut t, |s| s.tokens += 1);
    assert_eq!(memo_rt.core().scene.exiting().len(), 1);

    // Revive badge mid-exit.
    step_both(&mut memo_rt, &mut fresh_rt, &mut t, |s| s.show_badge = true);
    assert!(memo_rt.core().scene.exiting().is_empty());
}

#[test]
fn preserve_unchanged_epochs_skips_same_path_reused_spans_with_exact_parity() {
    struct State {
        streaming: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            memo("fixed-memo", 1u32, || {
                col().size(120.0, 40.0).children([
                    el().key("m-a").size(20.0, 20.0).fill(Color::WHITE),
                    text("memo-label").key("m-t"),
                ])
            }),
            el().key("rebuilt-same").size(40.0, 20.0).fill(Color::BLACK),
            text(format!("tok-{}", s.streaming)).key("rebuilt-diff"),
        ])
    }

    let mut rt = Runtime::new(State { streaming: 0 }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let find_epoch = |rt: &Runtime<State>, key: &str| {
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap();
        (n.epoch(), n.repainted())
    };
    let same_before = find_epoch(&rt, "rebuilt-same");
    let memo_before = find_epoch(&rt, "m-a");
    let diff_before = find_epoch(&rt, "rebuilt-diff");

    rt.update(|s, _| s.streaming = 1);
    rt.frame(1.0 / 60.0);

    // Rebuilt unchanged node keeps its epoch; memo-reused node keeps its epoch; changed node bumps.
    assert_eq!(find_epoch(&rt, "rebuilt-same").0, same_before.0);
    assert!(!find_epoch(&rt, "rebuilt-same").1);
    assert_eq!(find_epoch(&rt, "m-a").0, memo_before.0);
    assert_ne!(find_epoch(&rt, "rebuilt-diff").0, diff_before.0);

    // Direct call parity: `preserve_unchanged_epochs` with empty reused vs `same_path` reused span.
    let core = rt.core();
    let old_nodes = core.tree.nodes.clone();
    let mut nodes_full = core.tree.nodes.clone();
    for n in &mut nodes_full {
        n.epoch = crate::runtime::paint_keep::next_epoch();
    }
    let memo_idx = old_nodes.iter().position(|n| n.key.as_deref() == Some("fixed-memo")).unwrap();
    let mut nodes_fast = nodes_full.clone();
    // Simulate a `same_path` moved memo span whose epochs already match `old_nodes`.
    for k in 0..3 {
        nodes_full[memo_idx + k].epoch = old_nodes[memo_idx + k].epoch;
        nodes_fast[memo_idx + k].epoch = old_nodes[memo_idx + k].epoch;
    }
    let mut scratch = Vec::new();
    let span = [memo_reuse::ReusedSpan {
        new_start: memo_idx,
        old_start: memo_idx,
        len: 3,
        same_path: true,
        moved: true,
    }];
    let g = core.geom();
    keep_epoch::preserve_unchanged_epochs(&old_nodes, &mut nodes_full, g, g, &[], &mut scratch, &core.tree.node_index, &[], &core.text);
    keep_epoch::preserve_unchanged_epochs(&old_nodes, &mut nodes_fast, g, g, &span, &mut scratch, &core.tree.node_index, &[], &core.text);
    let epochs = |ns: &[Node]| ns.iter().map(|n| (n.epoch(), n.repainted())).collect::<Vec<_>>();
    assert_eq!(epochs(&nodes_fast), epochs(&nodes_full));
}

#[test]
fn preserve_unchanged_epochs_sparse_released_layouts_matches_and_rejects_wrong_id() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .child(el().key("gap").size(10.0, 10.0))
            .child(text("alpha").key("a").w(100.0))
            .child(el().key("gap2").size(10.0, 10.0))
            .child(text("beta").key("b").w(100.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let core = rt.core();
    let mut old_nodes = core.tree.nodes.clone();
    let mut nodes = core.tree.nodes.clone();
    for n in &mut nodes {
        n.epoch = crate::runtime::paint_keep::next_epoch();
    }
    let ia = old_nodes.iter().position(|n| n.key.as_deref() == Some("a")).unwrap();
    let ib = old_nodes.iter().position(|n| n.key.as_deref() == Some("b")).unwrap();
    let single_id = |n: &mut Node| match n.take_text_layout().unwrap() {
        TextLayout::Single(l) => apply_scratch::ReleasedLayoutId::Single {
            id: core.text.layout_id(&l).and_then(std::num::NonZeroU64::new),
            addr: std::ptr::from_ref(&*l).addr(),
        },
        _ => panic!("expected Single layout"),
    };
    let lid_a = single_id(&mut old_nodes[ia]);
    let lid_b = single_id(&mut old_nodes[ib]);
    let released = [(ia, old_nodes[ia].id, lid_a), (ib, old_nodes[ia].id, lid_b)];
    let mut scratch = Vec::new();
    keep_epoch::preserve_unchanged_epochs(&old_nodes, &mut nodes, core.geom(), core.geom(), &[], &mut scratch, &core.tree.node_index, &released, &core.text);
    assert_eq!(nodes[ia].epoch, old_nodes[ia].epoch, "matching sparse released layout must preserve epoch");
    assert_ne!(nodes[ib].epoch, old_nodes[ib].epoch, "mismatched NodeId in sparse entry must not preserve epoch");
}

#[test]
fn scroll_viewport_sync_parity_across_memo_reused_scroll_containers() {
    struct State {
        use_memo: bool,
        tick: u32,
        stick: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let stick = s.stick;
        let build_scroll = move || {
            let spec = if stick { ScrollSpec::stick_bottom() } else { ScrollSpec::default() };
            col()
                .size(200.0, 80.0)
                .scroll(spec)
                .children((0..10).map(|k| el().key(format!("item-{k}")).size(180.0, 24.0)))
        };
        let sc = if s.use_memo {
            memo("memo-scroll", stick, build_scroll)
        } else {
            build_scroll().key("memo-scroll")
        };
        col().w_full().h_full().children([
            sc,
            text(format!("tick-{}", s.tick)).key("ticker"),
        ])
    }

    let make = |use_memo| {
        Runtime::new(State { use_memo, tick: 0, stick: true }, view, (300.0, 200.0), Env::new(true, 1.0))
    };
    let (mut memo_rt, mut fresh_rt) = (make(true), make(false));
    memo_rt.frame(0.0);
    fresh_rt.frame(0.0);

    let scroll_state = |rt: &Runtime<State>| {
        let id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("memo-scroll")).unwrap().id;
        let st = rt.core().scroll.scrolls.get(&id).expect("scroll viewport registered");
        (st.pinned(), st.let_down, st.slack.follow, st.slack.window)
    };
    assert_eq!(scroll_state(&memo_rt), scroll_state(&fresh_rt));
    assert!(scroll_state(&memo_rt).0, "sticky viewport starts pinned");

    // Memo-reused commit with `follow_edge` set.
    memo_rt.update(|s, tx| { s.tick = 1; tx.follow_edge = true; });
    fresh_rt.update(|s, tx| { s.tick = 1; tx.follow_edge = true; });
    memo_rt.frame(1.0 / 60.0);
    fresh_rt.frame(1.0 / 60.0);
    assert_eq!(scroll_state(&memo_rt), scroll_state(&fresh_rt));

    // Unpin by disabling `stick_bottom`.
    memo_rt.update(|s, _| s.stick = false);
    fresh_rt.update(|s, _| s.stick = false);
    memo_rt.frame(2.0 / 60.0);
    fresh_rt.frame(2.0 / 60.0);
    assert_eq!(scroll_state(&memo_rt), scroll_state(&fresh_rt));
    assert!(!scroll_state(&memo_rt).0);
}

#[test]
fn landing_holds_skip_when_unchanged_and_fire_when_width_changes() {
    struct State {
        width: f32,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            col()
                .key("held-col")
                .w(s.width)
                .h(200.0)
                .hold_landing_width()
                .children([
                    memo("held-child", 0u32, || {
                        col().size(120.0, 40.0).child(text("stable"))
                    }),
                    text(format!("tok-{}", s.tick)).key("tok"),
                ]),
        ])
    }

    let mut rt = Runtime::new(State { width: 300.0, tick: 0 }, view, (500.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let held_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("held-col")).unwrap().id;
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.hold_landing.len(), 1);

    // Streaming tick at unchanged width: `landing_holds` guard skips without activating a hold.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().motion.holds_landing(held_id));

    // Animated width change: `any_landing_hold_changing` triggers `landing_holds`.
    rt.update(|s, _| s.width = 420.0);
    rt.frame(2.0 / 60.0);
    assert!(rt.core().motion.holds_landing(held_id));
}

#[test]
fn revealed_summary_detects_conceal_across_memo_reuse_and_clean_spans_keep_scale_track() {
    struct State {
        revealed: bool,
        tick: u32,
        show_entering: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full().children([
            memo("scaled-memo", 1u32, || {
                col().size(100.0, 40.0).child(
                    el().key("scaled-box").size(30.0, 30.0).scale(1.25).fill(Color::WHITE),
                )
            }),
            text("top-secret")
                .key("secret")
                .secure()
                .revealed(s.revealed),
            text(format!("tick-{}", s.tick)).key("tick"),
        ]);
        if s.show_entering {
            root = root.child(
                el().key("entering-box")
                    .size(20.0, 20.0)
                    .fill(Color::BLACK)
                    .transition(rune_motion::Transition::opacity()),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { revealed: true, tick: 0, show_entering: false },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().commit.apply_scratch.has_revealed);
    assert!(!rt.core().commit.apply_scratch.prev_summary.revealed.is_empty());
    let scaled_track = |rt: &Runtime<State>| {
        rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("scaled-box")).unwrap().scale_track()
    };
    assert!(scaled_track(&rt));

    // Streaming commit while revealed: memo-reused `scaled-box` preserves `scale_track` via
    // `sync_scale_tracks_for_span`, and `has_revealed` stays true.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().commit.apply_scratch.has_revealed);
    assert!(scaled_track(&rt));

    // Mount an entering node -> recorded in `entering_ids` until it settles to `Present`.
    rt.update(|s, _| s.show_entering = true);
    rt.frame(2.0 / 60.0);
    let entering_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("entering-box")).unwrap().id;
    assert!(rt.core().commit.apply_scratch.entering_ids.contains(&entering_id));

    // Once settled, `entering_ids` drains cleanly on the next commit.
    rt.frame(3.0);
    rt.update(|s, _| s.tick = 2);
    rt.frame(3.1);
    assert!(!rt.core().commit.apply_scratch.entering_ids.contains(&entering_id));
    assert!(scaled_track(&rt));

    // Conceal the revealed secure text -> `has_revealed` drops to false cleanly.
    rt.update(|s, _| s.revealed = false);
    rt.frame(3.2);
    assert!(!rt.core().commit.apply_scratch.has_revealed);
    assert!(rt.core().commit.apply_scratch.prev_summary.revealed.is_empty());
}

#[test]
fn entering_ids_prunes_unmounted_entering_nodes_without_leaking() {
    struct State {
        show: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full().child(text(format!("t-{}", s.tick)).key("t"));
        if s.show {
            root = root.child(
                el().key("ephemeral")
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .transition(rune_motion::Transition::opacity()),
            );
        }
        root
    }

    let mut rt = Runtime::new(State { show: false, tick: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.show = true);
    rt.frame(1.0 / 60.0);
    let eph_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("ephemeral")).unwrap().id;
    assert!(rt.core().commit.apply_scratch.entering_ids.contains(&eph_id));

    // Remove the node immediately with `tx.instant()` so it unmounts (`phase == None`) while
    // still recorded in `entering_ids`.
    rt.update(|s, tx| {
        s.show = false;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    assert!(rt.scene.phase(eph_id).is_none());

    // Next commit must prune the `None`-phase ID instead of leaking it in `entering_ids`.
    rt.update(|s, _| s.tick = 1);
    rt.frame(3.0 / 60.0);
    assert!(rt.core().commit.apply_scratch.entering_ids.is_empty());
}

#[test]
fn external_scene_mutation_disables_assume_old_present_and_reconciles_safely() {
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            memo("stable-memo", 1u32, || {
                col().size(120.0, 40.0).children([
                    el().key("memo-a").size(20.0, 20.0).fill(Color::WHITE),
                    el().key("memo-b").size(20.0, 20.0).fill(Color::BLACK),
                ])
            }),
            text(format!("tok-{}", s.tick)).key("stream"),
        ])
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let victim = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("memo-b")).unwrap().id;
    assert!(rt.scene.contains(victim));

    // Externally unmount a settled memoized child AND insert an unrelated node so
    // `scene.len() >= old_present_len` and `exiting().is_empty()` both still hold.
    let gen_before = rt.scene.mutation_gen();
    let pres_before = rt.scene.presence_gen();
    rt.scene.insert(
        victim,
        rune_motion::NodeSpec::new(MRect::new(0.0, 0.0, 20.0, 20.0)),
        rune_motion::Mount::Initial,
    );
    assert_eq!(rt.scene.presence_gen(), pres_before, "re-inserting a present node must keep presence_gen");
    rt.scene.unmount(victim);
    rt.scene.insert(
        NodeId(999_999),
        rune_motion::NodeSpec::new(MRect::new(0.0, 0.0, 10.0, 10.0)),
        rune_motion::Mount::Initial,
    );
    assert_ne!(rt.scene.mutation_gen(), gen_before);
    assert_ne!(rt.scene.presence_gen(), pres_before);
    assert!(!rt.scene.contains(victim));

    // Next streaming commit detects `mutation_gen` mismatch, skips `assume_old_present`,
    // and safely re-inserts the unmounted memoized node without tripping debug assertions.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.scene.contains(victim));
}

#[test]
fn prune_exited_invalidates_prev_summary_and_rebuilds_cleanly() {
    struct State {
        show_badge: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full().children([
            memo("scroll-memo", 1u32, || {
                col()
                    .size(160.0, 60.0)
                    .scroll(ScrollSpec::stick_bottom())
                    .child(el().key("sc-item").size(140.0, 24.0))
            }),
            text(format!("tok-{}", s.tick)).key("tok"),
        ]);
        if s.show_badge {
            root = root.child(
                el().key("exit-badge")
                    .size(30.0, 20.0)
                    .fill(Color::BLACK)
                    .transition(rune_motion::Transition::opacity()),
            );
        }
        root
    }

    let mut rt = Runtime::new(State { show_badge: true, tick: 0 }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.scroll.len(), 1);

    rt.update(|s, _| s.show_badge = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scene.exiting().len(), 1);

    // Advance until exit finishes, then compact via `prune_exited`.
    rt.frame(5.0);
    rt.prune_exited();
    assert!(rt.scene.exiting().is_empty());

    // Commit after `prune_exited`: invalidated summary falls back cleanly and rebuilds exact indices.
    rt.update(|s, _| s.tick = 1);
    rt.frame(5.1);
    let scroll_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("scroll-memo")).unwrap();
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.scroll, vec![scroll_idx]);

    // Follow-up streaming commit reuses the rebuilt summary cleanly.
    rt.update(|s, _| s.tick = 2);
    rt.frame(5.2);
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.scroll, vec![scroll_idx]);
}

#[test]
fn check_unkeyed_shifts_into_resets_touched_counters_across_repeated_commits() {
    fn view(extra: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().size(300.0, 200.0).child(
            el().absolute(10.0, if *extra { 60.0 } else { 10.0 }).size(40.0, 20.0),
        );
        if *extra {
            root = root.child(el().absolute(100.0, 10.0).size(20.0, 20.0));
        }
        root
    }

    let mut rt = Runtime::new(false, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let old_nodes = rt.core().tree.nodes.clone();
    let old_layout = rt.core().commit.layout.clone();
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    let core = rt.core();

    let mut old_u = Vec::new();
    let mut new_u = Vec::new();
    let mut touched = Vec::new();
    let mut snap = Vec::new();
    let mut warnings = Some(Vec::new());

    for _ in 0..3 {
        unkeyed::check_unkeyed_shifts_into(
            &old_nodes,
            &core.tree.nodes,
            &[],
            &core.tree.node_index,
            &old_layout,
            &core.commit.layout,
            &mut warnings,
            &mut old_u,
            &mut new_u,
            &mut touched,
            &mut snap,
        );
        assert!(snap.iter().any(|&s| s), "absolute unkeyed sibling must snap on shift");
        assert!(old_u.iter().all(|&c| c == 0), "old_unkeyed must be reset to zero");
        assert!(new_u.iter().all(|&c| c == 0), "new_unkeyed must be reset to zero");
        assert!(touched.is_empty());
    }
}

#[test]
fn update_layer_paint_order_guard_skips_streaming_and_rebuilds_on_structural_changes() {
    #[derive(Clone)]
    struct State {
        tokens: u32,
        sticky: bool,
        raised: bool,
        order: i16,
        prefix_before_memo: bool,
        swap_siblings: bool,
        extra_child: bool,
        show_above: bool,
        above_target_extra: bool,
        show_backdrop: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut header = el().key("header").size(200.0, 30.0).fill(Color::BLACK);
        if s.sticky {
            header = header.sticky_top(0.0);
        }
        let mut badge = el().key("badge").size(40.0, 20.0).paint_order(s.order);
        if s.raised {
            badge = badge.raise();
        }
        let body = memo("body-memo", 1u32, || {
            col().size(200.0, 80.0).children([
                el().key("row-1").size(180.0, 20.0),
                el().key("row-2").size(180.0, 20.0),
            ])
        });
        let stream = text(format!("stream-{}", s.tokens)).key("stream");
        let mut root = col().w_full().h_full().child(header);
        if s.prefix_before_memo {
            root = root.child(el().key("prefix").size(10.0, 10.0));
        }
        if s.swap_siblings {
            root = root.children([badge, body, stream]);
        } else {
            root = root.children([body, badge, stream]);
        }
        if s.extra_child {
            root = root.child(el().key("extra").size(20.0, 20.0));
        }
        if s.show_above {
            let target = if s.above_target_extra { "extra" } else { "badge" };
            root = root.child(
                el().key("tip")
                    .size(40.0, 20.0)
                    .anchored(target, Side::Bottom, Align::Start, 4.0),
            );
        }
        if s.show_backdrop {
            root = root.child(el().key("tip-bg").anchored_backdrop("badge"));
        }
        root
    }

    let reference_order = |state: &State| -> (Vec<u32>, bool) {
        let mut ref_rt = Runtime::new(state.clone(), view, (300.0, 300.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        (
            ref_rt.core().paint.layer_paint_order().to_vec(),
            ref_rt.core().paint.has_lifted_anchors(),
        )
    };

    let init = State {
        tokens: 0,
        sticky: true,
        raised: false,
        order: 0,
        prefix_before_memo: false,
        swap_siblings: false,
        extra_child: false,
        show_above: false,
        above_target_extra: false,
        show_backdrop: false,
    };
    let mut cur = init.clone();
    let mut rt = Runtime::new(init.clone(), view, (300.0, 300.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);
    assert!(!rt.core().paint.layer_paint_order().is_empty(), "sticky header populates layer_paint_order");
    let (exp_order, exp_lifted) = reference_order(&cur);
    assert_eq!(rt.core().paint.layer_paint_order(), exp_order.as_slice());
    assert_eq!(rt.core().paint.has_lifted_anchors(), exp_lifted);

    // Streaming token update (same structure, memo reused in place): guard SKIPS rebuild.
    let gen_before_stream = rt.core().paint.layer_order_gen();
    t += 1.0 / 60.0;
    cur.tokens += 1;
    rt.update(|s, _| s.tokens += 1);
    rt.frame(t);
    assert_eq!(rt.core().paint.layer_order_gen(), gen_before_stream, "streaming commit must skip layer_paint_order rebuild");
    assert_eq!(rt.core().paint.layer_paint_order(), exp_order.as_slice());

    // Never call `rt.core_mut().update_layer_paint_order()` on `rt` between steps: compare against
    // a separate fresh `Runtime` so `rt`'s structural guard stays armed across every transition.
    let assert_rebuilds_and_matches = |rt: &mut Runtime<State>, cur: &mut State, t: &mut f64, label: &str, expect_rearm: bool, f: fn(&mut State)| {
        let prev_gen = rt.core().paint.layer_order_gen();
        *t += 1.0 / 60.0;
        f(cur);
        rt.update(|s, _| f(s));
        rt.frame(*t);
        assert_ne!(rt.core().paint.layer_order_gen(), prev_gen, "{label}: must rebuild layer_paint_order");
        let (exp, exp_lift) = reference_order(cur);
        assert_eq!(rt.core().paint.layer_paint_order(), exp.as_slice(), "{label}: order parity");
        assert_eq!(rt.core().paint.has_lifted_anchors(), exp_lift, "{label}: lifted_anchors parity");

        if expect_rearm {
            let armed_gen = rt.core().paint.layer_order_gen();
            *t += 1.0 / 60.0;
            cur.tokens += 1;
            rt.update(|s, _| s.tokens += 1);
            rt.frame(*t);
            assert_eq!(rt.core().paint.layer_order_gen(), armed_gen, "{label}: follow-up streaming commit must skip rebuild");
            assert_eq!(rt.core().paint.layer_paint_order(), exp.as_slice(), "{label}: follow-up order parity");
        }
    };

    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "toggle raise", true, |s| s.raised = true);
    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "change paint_order", true, |s| s.order = 3);
    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "shift memo span before body", true, |s| s.prefix_before_memo = true);
    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "reorder siblings", true, |s| s.swap_siblings = true);
    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "append child", true, |s| s.extra_child = true);
    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "add anchored overlay", true, |s| s.show_above = true);
    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "retarget anchored overlay", true, |s| s.above_target_extra = true);
    assert_rebuilds_and_matches(&mut rt, &mut cur, &mut t, "add anchored backdrop", true, |s| s.show_backdrop = true);

    // Disabling all ordering features clears `layer_paint_order`.
    t += 1.0 / 60.0;
    rt.update(|s, _| {
        s.sticky = false;
        s.raised = false;
        s.order = 0;
        s.show_above = false;
        s.show_backdrop = false;
    });
    rt.frame(t);
    assert!(rt.core().paint.layer_paint_order().is_empty());
}

#[test]
fn by_line_paragraph_layout_preserves_epoch_when_unchanged_and_invalidates_on_change() {
    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

    struct State {
        tick: u32,
        code: String,
        width: f32,
        size: f32,
        ink: Color,
        span_ink: Color,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = crate::TextStyle::new(s.size, 400.0).mono();
        let spans = vec![crate::text::Span::new(0, 2).color(s.span_ink)];
        col().key("root").w_full().h_full().children([
            col().key("code-card").w(s.width).child(
                text(s.code.clone())
                    .key("code")
                    .font(style)
                    .color(s.ink)
                    .spans(spans)
                    .w_full()
                    .wrap()
                    .by_line(),
            ),
            text(format!("tick-{}", s.tick)).key("sibling"),
        ])
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        State {
            tick: 0,
            code: "fn alpha() {\n    let x = 1;\n    x + 2\n}".to_owned(),
            width: 260.0,
            size: 13.0,
            ink: Color::WHITE,
            span_ink: Color { r: 0.4, g: 0.7, b: 1.0, a: 1.0 },
        },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.set_paint_keep_strict(true);
    let mut t = 0.0;
    rt.frame(t);

    let find = |rt: &Runtime<State>, key: &str| {
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap();
        (n.epoch(), n.repainted())
    };
    let code_node = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("code")).unwrap();
    let TextLayout::Paragraphs(pl0) = code_node.text_layout().expect("code layout") else {
        panic!("by_line multi-line text must use TextLayout::Paragraphs");
    };
    assert!(!pl0.waiting());

    // 1. Sibling rebuild with unchanged by_line text preserves epoch on text and parent container.
    let code_e0 = find(&rt, "code").0;
    let card_e0 = find(&rt, "code-card").0;
    t += 1.0 / 60.0;
    rt.update(|s, _| s.tick += 1);
    rt.frame(t);
    assert_eq!(find(&rt, "code"), (code_e0, false), "unchanged by_line text must keep epoch");
    assert_eq!(find(&rt, "code-card"), (card_e0, false), "parent of unchanged by_line text must keep epoch");

    // 2. Text change invalidates immediately.
    t += 1.0 / 60.0;
    rt.update(|s, _| s.code = "fn beta() {\n    let x = 2;\n    x + 3\n}".to_owned());
    rt.frame(t);
    let code_e1 = find(&rt, "code").0;
    assert_ne!(code_e1, code_e0, "text change must invalidate by_line epoch");

    // 3. Width change invalidates immediately.
    t += 1.0 / 60.0;
    rt.update(|s, _| s.width = 140.0);
    rt.frame(t);
    let code_e2 = find(&rt, "code").0;
    assert_ne!(code_e2, code_e1, "width change must invalidate by_line epoch");

    // 4. Font style change invalidates immediately.
    t += 1.0 / 60.0;
    rt.update(|s, _| s.size = 16.0);
    rt.frame(t);
    let code_e3 = find(&rt, "code").0;
    assert_ne!(code_e3, code_e2, "font size change must invalidate by_line epoch");

    // 5. Base ink color change invalidates immediately.
    t += 1.0 / 60.0;
    rt.update(|s, _| s.ink = Color { r: 0.9, g: 0.8, b: 0.5, a: 1.0 });
    rt.frame(t);
    let code_e4 = find(&rt, "code").0;
    assert_ne!(code_e4, code_e3, "ink color change must invalidate by_line epoch");

    // 6. Paint-only span color change invalidates even though ParagraphLayout cache hits.
    t += 1.0 / 60.0;
    rt.update(|s, _| s.span_ink = Color { r: 1.0, g: 0.3, b: 0.3, a: 1.0 });
    rt.frame(t);
    let code_e5 = find(&rt, "code").0;
    assert_ne!(code_e5, code_e4, "paint-only span change must invalidate by_line epoch");

    // 7. Subsequent sibling tick preserves epoch again.
    t += 1.0 / 60.0;
    rt.update(|s, _| s.tick += 1);
    rt.frame(t);
    assert_eq!(find(&rt, "code"), (code_e5, false), "unchanged by_line text must keep epoch after changes settle");
}

#[test]
fn waiting_paragraph_layout_never_preserves_epoch_until_settled() {
    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

    struct State {
        tick: u32,
        doc: String,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = crate::TextStyle::new(13.0, 400.0).lh(20.0).mono();
        col().key("root").size(480.0, 160.0).children([
            text(s.doc.clone()).key("long-code").font(style).w(460.0).wrap().by_line(),
            text(format!("tick-{}", s.tick)).key("sibling"),
        ])
    }

    let doc: String = (0..240).map(|i| format!("let row_{i:03} = {i};")).collect::<Vec<_>>().join("\n");
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        State { tick: 0, doc },
        view,
        (480.0, 160.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.set_paint_keep_strict(true);
    let mut t = 0.0;
    rt.frame(t);

    let inspect = |rt: &Runtime<State>| {
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("long-code")).unwrap();
        let TextLayout::Paragraphs(pl) = n.text_layout().expect("long-code layout") else {
            panic!("expected ParagraphLayout");
        };
        (n.epoch(), n.repainted(), pl.waiting(), pl.id(), pl.clone())
    };

    let (e0, _, waiting0, id0, _) = inspect(&rt);
    assert!(waiting0, "240-line mono by_line layout should remain waiting after first clipped frame");

    // While waiting, a sibling commit must NOT preserve the old epoch.
    t += 1.0 / 60.0;
    rt.update(|s, _| s.tick += 1);
    rt.frame(t);
    let (e1, _, waiting1, _, pl1) = inspect(&rt);
    assert!(waiting1, "still waiting off-screen lines");
    assert_ne!(e1, e0, "waiting ParagraphLayout must never preserve paint epoch");

    // Settle all remaining waiting paragraphs in the text cache, then commit twice:
    // the first commit adopts the settled layout (new id, new epoch); the next keeps its epoch.
    let (filled, _) = rt
        .core_mut()
        .text
        .fill_paragraphs(&pl1, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("fill remaining waiting lines");
    assert!(!filled.waiting());
    assert!(filled.id() > id0);

    t += 1.0 / 60.0;
    rt.update(|s, _| s.tick += 1);
    rt.frame(t);
    let (e2, _, waiting2, id2, _) = inspect(&rt);
    assert!(!waiting2, "commit should pick up settled ParagraphLayout");
    assert_eq!(id2, filled.id());
    assert_ne!(e2, e1, "transitioning from waiting to settled must invalidate epoch");

    t += 1.0 / 60.0;
    rt.update(|s, _| s.tick += 1);
    rt.frame(t);
    let (e3, repainted3, waiting3, id3, _) = inspect(&rt);
    assert!(!waiting3);
    assert_eq!(id3, id2);
    assert_eq!((e3, repainted3), (e2, false), "settled ParagraphLayout must preserve epoch across unchanged rebuilds");
}

#[test]
fn preserve_unchanged_epochs_handles_same_index_shifted_index_and_ptr_eq_single_layout() {
    #[derive(Clone)]
    struct State {
        insert_before: bool,
        tick: u32,
        change_text: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").size(240.0, 120.0);
        if s.insert_before {
            root = root.child(el().key("prefix").size(20.0, 10.0));
        }
        root = root
            .child(el().key(format!("t{}", s.tick)).size(10.0, 10.0))
            .child(text(if s.change_text { "changed" } else { "steady" }).key("steady").w(120.0));
        root
    }

    let mut rt = Runtime::new(
        State { insert_before: false, tick: 0, change_text: false },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let steady0 = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("steady")).unwrap();
    let e0 = steady0.epoch;
    let layout0 = steady0.text_layout().and_then(TextLayout::single).unwrap().clone();

    // Evict the layout's `LayoutIds` stamp (simulating > 8,192 live layouts): same-index rebuild
    // with pointer-equal `Rc<BrokenParagraph>` still preserves epoch without probing `LayoutIds`.
    rt.core_mut().text.forget_stamp_for_test(&layout0);
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    let steady1 = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("steady")).unwrap();
    assert_eq!(steady1.epoch, e0, "pointer-equal Single layout must preserve epoch even without LayoutId stamp");
    assert!(!steady1.repainted());

    // Inserting a sibling shifts `"steady"` to a different index (`oi != ni`), exercising the
    // `node_index` fallback path in `preserve_unchanged_epochs`.
    rt.update(|s, _| {
        s.insert_before = true;
        s.tick = 2;
    });
    rt.frame(2.0 / 60.0);
    let steady2 = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("steady")).unwrap();
    assert_eq!(steady2.epoch, e0, "shifted-index unchanged node must still preserve epoch via node_index");

    // Changing text produces a new layout and must NOT preserve the old epoch.
    rt.update(|s, _| s.change_text = true);
    rt.frame(3.0 / 60.0);
    let steady3 = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("steady")).unwrap();
    assert_ne!(steady3.epoch, e0, "changed text must get a fresh epoch");
}

#[test]
fn sparse_mount_unmount_growth_scroll_and_live_binding_parity() {
    use crate::runtime::AnimSource;
    use crate::{GrowthSpec, Live, Spring};

    struct State {
        tick: u32,
        insert_prefix: bool,
        show_panel: bool,
        instant_growth: bool,
        bound: bool,
        live_op: Live<f32>,
        mounts: usize,
        unmounts: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full();
        if s.insert_prefix {
            root = root.child(el().key("prefix").size(10.0, 10.0));
        }
        if s.show_panel {
            root = root.child(memo("panel-memo", 0u32, || {
                el().size(40.0, 20.0)
                    .on_mount(|st: &mut State, _| st.mounts += 1)
                    .on_unmount(|st: &mut State, _| st.unmounts += 1)
            }));
        }
        let plain_scroll = col()
            .key("sc-plain")
            .size(100.0, 60.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(el().key("plain-child").size(80.0, 120.0));
        let mut growth_col = col()
            .key("g-stack")
            .w(80.0)
            .growth(GrowthSpec::default())
            .child(el().key("g-row").size(80.0, 20.0));
        if s.instant_growth {
            growth_col = growth_col.instant_changes();
        }
        let growth_scroll = col()
            .key("sc-growth")
            .size(100.0, 60.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(growth_col);
        let mut live_card = el().key("live-card").size(40.0, 20.0).opacity(0.9);
        if s.bound {
            live_card = live_card.live_opacity(s.live_op.smooth(Spring::new(0.3, 0.0)));
        }
        root.children([
            plain_scroll,
            growth_scroll,
            live_card,
            text(format!("t-{}", s.tick)).key("ticker"),
        ])
    }

    let live_op = Live::new(0.2);
    let mut rt = Runtime::new(
        State {
            tick: 0,
            insert_prefix: false,
            show_panel: true,
            instant_growth: false,
            bound: true,
            live_op: live_op.clone(),
            mounts: 0,
            unmounts: 0,
        },
        view,
        (300.0, 240.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert_eq!((rt.state.mounts, rt.state.unmounts), (1, 0));
    let panel_idx0 = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("panel-memo")).unwrap();
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.flags.mount_nodes, vec![panel_idx0]);
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.flags.unmount_nodes, vec![panel_idx0]);

    // Shift the memoized panel and start a live opacity spring.
    live_op.set(0.5);
    rt.update(|s, tx| {
        s.tick = 1;
        s.insert_prefix = true;
        tx.follow_edge = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.mounts, rt.state.unmounts), (1, 0));
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.flags.mount_nodes, vec![panel_idx0 + 1]);
    assert_eq!(rt.core().commit.apply_scratch.prev_summary.flags.unmount_nodes, vec![panel_idx0 + 1]);

    let check_scroll_follow = |rt: &Runtime<State>, expect_growth_follow: bool| {
        let c = rt.core();
        let mut nodes_copy = c.tree.nodes.clone();
        let mut sum = scan::TreeScanSummary::default();
        scan::scan_new_tree(&mut nodes_copy, &c.scene, &[], None, false, &mut sum);
        let tx = Tx { follow_edge: true, ..Tx::default() };
        let (mut fast, mut legacy) = (HashMap::default(), HashMap::default());
        scan::sync_scroll_viewports(&mut fast, &c.tree.nodes, &sum.scroll, &sum.growth, false, &[], (300.0, 240.0), &tx);
        scan::sync_scroll_viewports(&mut legacy, &c.tree.nodes, &sum.scroll, &sum.growth, true, &[], (300.0, 240.0), &tx);
        for (key, expect) in [("sc-plain", true), ("sc-growth", expect_growth_follow)] {
            let id = c.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id;
            assert_eq!(fast[&id].slack.follow, expect, "{key}: unexpected slack.follow");
            assert_eq!(fast[&id].slack.follow, legacy[&id].slack.follow, "{key}: parity vs subtree scan");
        }
    };
    check_scroll_follow(&rt, true);

    // Flip the direct `.growth()` child to `instant_changes()`: only `sc-growth` stops following.
    rt.update(|s, _| {
        s.tick = 2;
        s.instant_growth = true;
    });
    rt.frame(1.0 / 60.0);
    check_scroll_follow(&rt, false);

    // Stale `prev_summary` falls back cleanly during unmount sync and unmount fires once.
    rt.core_mut().commit.apply_scratch.prev_summary.invalidate();
    rt.core_mut().sync_unmount_lifecycle_on_commit();
    assert!(!rt.core().mounts_pending());
    assert_eq!(rt.state.unmounts, 0);

    // Landing commit clears `seen` via `next_live`; unbinding snaps `live-card` opacity back to 0.9.
    let live_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("live-card")).unwrap().id;
    assert!(rt.scene.store().is_animating(live_id, rune_motion::prop::OPACITY));
    rt.update(|s, tx| {
        s.tick = 3;
        tx.commit = Commit::Settle;
    });
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        s.bound = false;
        s.show_panel = false;
        tx.commit = Commit::Instant;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.unmounts, 1);
    assert_eq!(rt.scene.get(live_id, rune_motion::prop::OPACITY), Some(0.9));
}
