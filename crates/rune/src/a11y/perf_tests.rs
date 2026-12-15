//! Deterministic unit tests for AccessKit performance optimizations:
//! - Lazy `KeyIndex` / `Relations` exact parity with linear ancestor/subtree scans.
//! - `scrolled_only` incremental fast path with sticky headers (including unlabelled wrappers,
//!   horizontal `sticky_left`, `sticky_bottom`, selectable text/links, nested scrollers, and
//!   anchored popups).
//! - Desktop `throttle` motion-pacing state machine and `AccessibilityLink::update_paced`
//!   immediate flushes on focus, commit, announcement, activation, and settle.
//! - `a11y_stamp` watched-node cache scoping and invalidation across commits/pruning.

use std::time::Duration;

use rune_a11y::Role;

use super::AccessibilityLink;
use super::key_index::Relations;
use super::tests_support::ak_node;
use super::throttle::{self, Effect, Event, MOTION_MAX_DEFER, SYNC_INTERVAL, State};
use crate::edit::TextEdit;
use crate::{Align, Cx, El, Env, Link, LiveRegion, Runtime, ScrollSpec, Side, TextStyle, TouchPhase, Transition, col, el, rich, row, text, text_input};

/// Scrolls `key` to `(x, y)` without triggering a commit, exercising the `scrolled_only` and
/// non-urgent desktop pacing paths (unlike `Action::SetScrollOffset`, which marks the view dirty).
fn scroll_without_commit<S: 'static>(rt: &mut Runtime<S>, key: &str, x: f32, y: f32) {
    let commits_before = rt.core().commit.commits;
    let _ = rt.update_if(|_, tx| {
        tx.scroll_to_instant(key, x, y);
        false
    });
    rt.frame(0.0);
    assert_eq!(
        rt.core().commit.commits,
        commits_before,
        "instant scroll via update_if(..., false) must not trigger a commit",
    );
}

#[test]
fn relations_stays_unbuilt_when_no_node_declares_relations() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().w(300.0).h(200.0);
        for i in 0..40 {
            root = root.child(
                row()
                    .key(format!("row-{i}"))
                    .role("button")
                    .label(format!("Item {i}"))
                    .size(200.0, 20.0),
            );
        }
        root
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        !rt.core().a11y_walk_builds_key_index(),
        "KeyIndex must stay lazy when no node has relation attributes",
    );
}

#[test]
fn key_index_matches_linear_scans_across_duplicate_nested_exiting_and_special_keys() {
    #[derive(Default)]
    struct S {
        show_inner_exiting: bool,
        open_modal: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(400.0, 400.0)
            .child(text("Outer Title").key("title"))
            .child(text("Outer Desc").key("desc"))
            .child(col().key("panel").role("tabpanel").label("Root Panel").size(40.0, 20.0))
            .child(col().key("row/0").role("region").label("Slash Key").size(40.0, 20.0))
            .child(col().key("#7").role("region").label("Hash Key").size(40.0, 20.0))
            .child(
                col().key("overlay").child(
                    col().key("list").role("listbox").label("Overlay List").size(60.0, 20.0)
                        .child(row().key("opt").role("option").label("Overlay Opt").size(40.0, 16.0)),
                ),
            );

        // Many duplicate sibling scopes with `title`, `desc`, `panel`, and hidden shadows.
        for k in 0..32 {
            let mut card = col().key(format!("card-{k}")).size(100.0, 30.0)
                .child(text(format!("Card Title {k}")).key("title"))
                .child(text(format!("Card Desc {k}")).key("desc"))
                .child(
                    row()
                        .key(format!("btn-{k}"))
                        .role("button")
                        .focusable(true)
                        .labelled_by("title")
                        .described_by("desc")
                        .controls("panel")
                        .owns("panel")
                        .size(60.0, 20.0),
                );
            if k % 3 == 0 {
                // Hidden/omitted duplicates must never shadow the outer live Root Panel.
                card = card
                    .child(col().key("panel").role("tabpanel").label("Hidden Panel").a11y_hidden().size(20.0, 10.0))
                    .child(col().key("panel").role("none").size(20.0, 10.0));
            } else {
                card = card.child(
                    col().key("panel").role("tabpanel").label(format!("Panel {k}")).size(20.0, 10.0),
                );
            }
            root = root.child(card);
        }

        // Nested scope whose inner `title` and `opt` can transition out.
        let mut inner = col().key("inner").size(120.0, 60.0)
            .child(
                row()
                    .key("nested-btn")
                    .role("button")
                    .focusable(true)
                    .labelled_by("title")
                    .controls("panel")
                    .size(80.0, 20.0),
            );
        if s.show_inner_exiting {
            inner = inner.child(text("Inner Exiting Title").key("title").transition(Transition::opacity()));
        }
        let mut listbox = col()
            .key("lb")
            .role("listbox")
            .focusable(true)
            .active_descendant("opt")
            .size(100.0, 40.0);
        if s.show_inner_exiting {
            listbox = listbox.child(
                row().key("opt").role("option").label("Exiting Opt").size(40.0, 16.0).transition(Transition::opacity()),
            );
        }
        // Self-subtree controls target takes precedence over sibling `panel`.
        let owner = col()
            .key("owner")
            .role("region")
            .label("Owner")
            .controls("panel")
            .child(col().key("panel").role("tabpanel").label("Own Subtree Panel").size(30.0, 12.0));

        // Self-named button verifying self-exclusion.
        let self_btn = row()
            .key("self-key")
            .role("button")
            .label("Self")
            .labelled_by("self-key")
            .controls("self-key")
            .size(40.0, 20.0);

        root = root.child(inner).child(listbox).child(owner).child(self_btn);
        if s.open_modal {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label("Modal")
                    .size(200.0, 100.0)
                    .modal(true, |s: &mut S| s.open_modal = false)
                    .child(row().key("dlg-btn").role("button").label("Ask").controls("panel").size(60.0, 20.0))
                    .child(col().key("panel").role("tabpanel").label("Modal Panel").size(40.0, 20.0)),
            );
        }
        root
    }

    let mut rt = Runtime::new(S { show_inner_exiting: true, open_modal: false }, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let probes: &[&str] = &[
        "",
        "missing",
        "title",
        "desc",
        "panel",
        "opt",
        "self-key",
        "root",
        "row/0",
        "#7",
        "overlay/list",
        "overlay/opt",
        "root/overlay/list",
        "root/#0",
        "#!row%2F0",
    ];

    let check_parity = |rt: &Runtime<S>, phase: &str| {
        let core = rt.core();
        let view = core.semantic_view();
        let mask = core.a11y_modal_mask();
        let rels_known = Relations::with_modal_mask(mask.as_ref());
        let rels_lazy = Relations::lazy();
        for i in 0..core.tree.nodes.len() {
            assert_eq!(
                rels_known.active_descendant(view, i),
                core.a11y_active_descendant(i),
                "{phase}: active_descendant mismatch at node {i} ({:?})",
                core.tree.nodes[i].path,
            );
            assert_eq!(
                rels_lazy.active_descendant(view, i),
                core.a11y_active_descendant(i),
                "{phase}: lazy active_descendant mismatch at node {i}",
            );
            for &k in probes {
                assert_eq!(
                    rels_known.keyed(view, i, k),
                    core.a11y_keyed(i, k),
                    "{phase}: keyed({k:?}) mismatch at node {i} ({:?})",
                    core.tree.nodes[i].path,
                );
                assert_eq!(
                    rels_known.related_target(view, i, k),
                    core.a11y_related_target(i, k),
                    "{phase}: related_target({k:?}) mismatch at node {i} ({:?})",
                    core.tree.nodes[i].path,
                );
                assert_eq!(
                    rels_lazy.related_target(view, i, k),
                    core.a11y_related_target(i, k),
                    "{phase}: lazy related_target({k:?}) mismatch at node {i}",
                );
            }
        }
    };

    check_parity(&rt, "initial");
    // Verify expected scoped precedence directly in the built AccessKit tree.
    let tree = rt.accessibility_tree();
    assert_eq!(ak_node(&tree, "btn-1").1.label(), Some("Card Title 1"));
    assert_eq!(ak_node(&tree, "btn-1").1.description(), Some("Card Desc 1"));
    let root_panel_id = tree.nodes.iter().find(|(_, n)| n.label() == Some("Root Panel")).unwrap().0;
    let panel_1_id = tree.nodes.iter().find(|(_, n)| n.label() == Some("Panel 1")).unwrap().0;
    let own_panel_id = tree.nodes.iter().find(|(_, n)| n.label() == Some("Own Subtree Panel")).unwrap().0;
    assert_eq!(ak_node(&tree, "btn-0").1.controls(), &[root_panel_id], "hidden duplicates fall back to outer live panel");
    assert_eq!(ak_node(&tree, "btn-1").1.controls(), &[panel_1_id], "sibling panel wins in own scope");
    assert_eq!(ak_node(&tree, "owner").1.controls(), &[own_panel_id], "own subtree wins before enclosing ancestor");
    assert_eq!(ak_node(&tree, "nested-btn").1.label(), Some("Inner Exiting Title"));

    // Start exiting transition on inner `title` and `opt`: exiting nodes must not shadow live outer ones.
    rt.update(|s, _| s.show_inner_exiting = false);
    rt.frame(1.0 / 60.0);
    check_parity(&rt, "exiting");
    let tree = rt.accessibility_tree();
    assert_eq!(ak_node(&tree, "nested-btn").1.label(), Some("Outer Title"));
    let overlay_opt_id = tree.nodes.iter().find(|(_, n)| n.label() == Some("Overlay Opt")).unwrap().0;
    assert_eq!(ak_node(&tree, "lb").1.active_descendant(), Some(overlay_opt_id));

    // Open a modal: background targets become modal-occluded while modal-local targets stay visible.
    rt.update(|s, _| s.open_modal = true);
    rt.frame(1.0 / 60.0);
    check_parity(&rt, "modal-open");
    let tree = rt.accessibility_tree();
    let modal_panel_id = tree.nodes.iter().find(|(_, n)| n.label() == Some("Modal Panel")).unwrap().0;
    assert_eq!(ak_node(&tree, "dlg-btn").1.controls(), &[modal_panel_id]);
}

#[test]
fn scrolled_only_updates_sticky_top_bottom_and_text_subnodes_without_touching_regular_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut sec_a = col().key("sec-a").w_full()
            // Unlabelled sticky wrapper whose children (selectable label + inline link) still shift.
            .child(
                row().w_full().h(32.0).sticky_top(0.0)
                    .child(text("Section A").key("hdr-a").h(32.0).selectable(true))
                    .child(
                        rich("See docs", vec![])
                            .key("hdr-link-host")
                            .h(32.0)
                            .link(Link::new(4..8, "https://example.com/docs"))
                            .on_link(|_: &mut (), _, _| {}),
                    ),
            );
        for i in 0..20 {
            sec_a = sec_a.child(text(format!("Row A{i}")).key(format!("ra-{i}")).w_full().h(30.0));
        }

        let mut sec_b = col().key("sec-b").w_full()
            .child(
                row().key("hdr-b-wrap").role("region").label("Header B").w_full().h(30.0).sticky_top(0.0)
                    .child(text("Section B").key("hdr-b").h(30.0)),
            );
        for i in 0..20 {
            sec_b = sec_b.child(text(format!("Row B{i}")).key(format!("rb-{i}")).w_full().h(30.0));
        }
        sec_b = sec_b.child(
            row().key("footer").role("region").label("Sticky Footer").w_full().h(24.0).sticky_bottom(0.0)
                .child(text("End").key("footer-text").h(24.0)),
        );

        col().size(320.0, 200.0).child(
            col().key("scroller").size(320.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
                .child(sec_a)
                .child(sec_b),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().tree.has_sticky());
    rt.a11y_activate("StickyList");
    let _init = rt.a11y_update().expect("initial full tree");

    // Scroll down 150 pt: Section A sticks, Section B is still below viewport and not stuck.
    scroll_without_commit(&mut rt, "scroller", 0.0, 150.0);
    // `a11y_update` runs `a11y_check_sent()` internally, asserting bit-for-bit equality with `accessibility_tree()`.
    let u1 = rt.a11y_update().expect("scroll down update");
    let emitted_keys: Vec<&str> = u1.nodes.iter().filter_map(|(_, n)| n.author_id()).collect();
    assert!(emitted_keys.contains(&"scroller"), "scroller updated: {emitted_keys:?}");
    assert!(emitted_keys.contains(&"hdr-a"), "stuck header text updated: {emitted_keys:?}");
    assert!(emitted_keys.contains(&"https://example.com/docs"), "inline link inside stuck header updated: {emitted_keys:?}");
    assert!(u1.nodes.iter().any(|(_, n)| n.role() == Role::TextRun), "selectable sticky header TextRun updated");
    assert!(
        emitted_keys.iter().all(|k| !k.starts_with("ra-") && !k.starts_with("rb-")),
        "regular scrolling rows must stay untouched: {emitted_keys:?}",
    );
    // Confirm header A screen-space top stays pinned at 0 after applying scroller's transform.
    let full1 = rt.accessibility_tree();
    let (_, sc1) = ak_node(&full1, "scroller");
    let (_, ha1) = ak_node(&full1, "hdr-a");
    let ty = sc1.transform().expect("scroll transform").as_coeffs()[5];
    let screen_top = ha1.bounds().expect("hdr-a bounds").y0 + ty;
    assert!(screen_top.abs() <= 0.1, "hdr-a pinned at y=0, got {screen_top}");

    // Scroll further down into Section B (700 pt): Section B sticks and footer moves cleanly.
    scroll_without_commit(&mut rt, "scroller", 0.0, 700.0);
    let u2 = rt.a11y_update().expect("scroll into sec-b update");
    let keys2: Vec<&str> = u2.nodes.iter().filter_map(|(_, n)| n.author_id()).collect();
    assert!(keys2.contains(&"hdr-b"), "hdr-b stuck: {keys2:?}");
    assert!(keys2.iter().all(|k| !k.starts_with("ra-") && !k.starts_with("rb-")), "{keys2:?}");

    // Scroll all the way back to top (0 pt): headers un-stick and match full walk exactly.
    scroll_without_commit(&mut rt, "scroller", 0.0, 0.0);
    let u3 = rt.a11y_update().expect("scroll back to top update");
    assert!(u3.nodes.iter().any(|(_, n)| n.author_id() == Some("hdr-a")));
}

#[test]
fn scrolled_only_updates_sticky_left_nested_scroller_and_anchored_popup() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0)
            .child(
                col().key("outer").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).scroll_xy()
                    .child(
                        col().min_w(900.0)
                            .child(
                                row().key("h-hdr").w(300.0).h(32.0).sticky_left(0.0)
                                    .child(el().key("h-act").role("button").label("Act").size(40.0, 20.0).focusable(true)),
                            )
                            .child(
                                col().key("inner").size(260.0, 80.0).scroll(ScrollSpec { stick_bottom: false })
                                    .child(el().w_full().h(300.0).role("region").label("Inner Body")),
                            )
                            .child(el().w_full().h(500.0)),
                    ),
            )
            .child(
                el().key("pop").role("tooltip").label("Pop").size(60.0, 20.0)
                    .anchored("h-act", Side::Bottom, Align::Start, 0.0),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("StickyLeft");
    let _ = rt.a11y_update().expect("initial full tree");

    // Scroll horizontally & vertically in outer viewport; `a11y_check_sent()` verifies exact parity
    // for `h-act`, nested `inner` scroller, and anchored `pop`.
    scroll_without_commit(&mut rt, "outer", 200.0, 60.0);
    let u = rt.a11y_update().expect("outer scrolled");
    let keys: Vec<&str> = u.nodes.iter().filter_map(|(_, n)| n.author_id()).collect();
    assert!(keys.contains(&"outer"), "{keys:?}");
    assert!(keys.contains(&"h-act"), "{keys:?}");
}

#[test]
fn scrolled_only_updates_anchored_popup_in_non_sticky_viewport() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full()
            .child(el().key("row-0").role("region").label("Lead").w_full().h(100.0))
            .child(el().key("trigger").role("button").label("Menu").size(80.0, 24.0).focusable(true));
        for i in 1..15 {
            list = list.child(text(format!("Item {i}")).key(format!("item-{i}")).w_full().h(30.0));
        }
        col().size(300.0, 200.0)
            .child(
                col().key("scroller").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
                    .child(list),
            )
            .child(
                el().key("pop").role("tooltip").label("Anchored").size(70.0, 20.0)
                    .anchored("trigger", Side::Bottom, Align::Start, 0.0),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().tree.has_sticky(), "regression requires a non-sticky tree");
    rt.a11y_activate("AnchoredScroll");
    let init = rt.a11y_update().expect("initial full tree");
    let before_y = ak_node(&init, "pop").1.bounds().expect("initial pop bounds").y0;

    scroll_without_commit(&mut rt, "scroller", 0.0, 60.0);
    // `a11y_update()` runs `a11y_check_sent()` internally against `accessibility_tree()`.
    let u = rt.a11y_update().expect("scroll update");
    let keys: Vec<&str> = u.nodes.iter().filter_map(|(_, n)| n.author_id()).collect();
    assert!(keys.contains(&"scroller"), "{keys:?}");
    assert!(keys.contains(&"pop"), "anchored popup must update on non-sticky scroll: {keys:?}");
    assert!(keys.iter().all(|k| !k.starts_with("item-")), "regular rows stay untouched: {keys:?}");
    let after_y = ak_node(&u, "pop").1.bounds().expect("updated pop bounds").y0;
    assert!(((before_y - after_y) - 60.0).abs() <= 0.1, "expected pop to move up 60 pt ({before_y} -> {after_y})");
}

#[test]
fn desktop_throttle_state_machine_paces_motion_and_flushes_urgent_and_settle() {
    let t0 = crate::time::now();
    let mut state = State::default();
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);

    // At rest: always syncs immediately.
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: t0, motion: false, streaming: false, urgent: false }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);

    // First non-urgent motion frame defers without firing Frame-0 SyncNow or an 80 ms timer;
    // deadline() exposes strictly the 1000 ms safety cap.
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: t0, motion: true, streaming: false, urgent: false }).into_iter().collect();
    assert!(fx.is_empty());
    assert_eq!(state, State::Defer { cap_due: t0 + MOTION_MAX_DEFER });
    assert_eq!(state.deadline(), Some(t0 + MOTION_MAX_DEFER));

    // Follow-up non-urgent frames past 80 ms stay in Defer with the original 1000 ms cap deadline.
    let t1 = t0 + Duration::from_millis(16);
    assert!(throttle::step(&mut state, Event::Turn { now: t1, motion: true, streaming: false, urgent: false }).is_empty());
    assert_eq!(state, State::Defer { cap_due: t0 + MOTION_MAX_DEFER });
    assert_eq!(state.deadline(), Some(t0 + MOTION_MAX_DEFER));

    let t2 = t0 + SYNC_INTERVAL + Duration::from_millis(20);
    assert!(throttle::step(&mut state, Event::Turn { now: t2, motion: true, streaming: false, urgent: false }).is_empty());
    assert_eq!(state, State::Defer { cap_due: t0 + MOTION_MAX_DEFER });
    assert_eq!(state.deadline(), Some(t0 + MOTION_MAX_DEFER));

    // Urgent frame inside Defer flushes immediately and pushes the 1000 ms cap forward.
    let t3 = t0 + Duration::from_millis(120);
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: t3, motion: true, streaming: false, urgent: true }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Defer { cap_due: t3 + MOTION_MAX_DEFER });
    assert_eq!(state.deadline(), Some(t3 + MOTION_MAX_DEFER));

    // Perpetual motion stays deferred until MOTION_MAX_DEFER (1000 ms), then flushes once.
    let t4 = t3 + Duration::from_millis(999);
    assert!(throttle::step(&mut state, Event::Turn { now: t4, motion: true, streaming: false, urgent: false }).is_empty());
    let cap = t3 + MOTION_MAX_DEFER;
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: cap, motion: true, streaming: false, urgent: false }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Defer { cap_due: cap + MOTION_MAX_DEFER });
    assert_eq!(state.deadline(), Some(cap + MOTION_MAX_DEFER));

    // Settling (`motion == false`) out of Defer flushes immediately and returns to Rest.
    let t5 = cap + Duration::from_millis(10);
    assert!(throttle::step(&mut state, Event::Turn { now: t5, motion: true, streaming: false, urgent: false }).is_empty());
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: t5 + Duration::from_millis(8), motion: false, streaming: false, urgent: false }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);

    // Reset clears Defer cleanly.
    assert!(throttle::step(&mut state, Event::Turn { now: t5, motion: true, streaming: false, urgent: false }).is_empty());
    assert!(state.is_deferred());
    state.reset();
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);
}

#[test]
fn paced_link_throttles_active_scroll_flushes_focus_announce_commit_and_keeps_headless_sync() {
    #[derive(Default)]
    struct S {
        tag: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col().w(300.0);
        for i in 0..30 {
            list = list.child(
                el().key(format!("r-{i}"))
                    .role("button")
                    .label(format!("Row {i} ({})", s.tag))
                    .size(280.0, 50.0)
                    .focusable(true)
                    .on_press(|_: &mut S| {}),
            );
        }
        col().size(300.0, 200.0)
            .child(
                col().key("scroller").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();

    // Inactive runtime returns None and keeps throttle at Rest.
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_none());
    assert_eq!(throttle.deadline(), None);

    // Activate and deliver initial full tree.
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Paced");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());

    // Begin touch scroll so `a11y_scroll_active()` is true.
    rt.touch(1, TouchPhase::Started, 150.0, 160.0, 0.0);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 110.0, 0.016);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_scroll_active());

    // Geometry-only scroll frames hold in Defer without Frame-0 sync or an 80 ms wake timer;
    // deadline() exposes strictly the 1000 ms safety cap.
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_none());
    assert_eq!(throttle, State::Defer { cap_due: t0 + MOTION_MAX_DEFER });
    assert_eq!(throttle.deadline(), Some(t0 + MOTION_MAX_DEFER));

    // Follow-up scroll frames past 80 ms stay deferred until MOTION_MAX_DEFER.
    rt.touch(1, TouchPhase::Moved, 150.0, 70.0, 0.032);
    rt.frame(1.0 / 60.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(16)).is_none());
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0 + SYNC_INTERVAL).is_none());
    assert_eq!(throttle.deadline(), Some(t0 + MOTION_MAX_DEFER));

    // Reaching the 1000 ms perpetual-motion safety cap flushes the deferred scroll update.
    let t_base = t0 + MOTION_MAX_DEFER;
    let flushed = link.update_paced(rt.core_mut(), &mut throttle, t_base);
    assert!(flushed.is_some(), "1000 ms safety cap must flush deferred scroll offset");
    assert_eq!(throttle, State::Defer { cap_due: t_base + MOTION_MAX_DEFER });
    assert_eq!(throttle.deadline(), Some(t_base + MOTION_MAX_DEFER));

    // Defer another scroll frame, then move focus during motion: must flush at once.
    rt.touch(1, TouchPhase::Moved, 150.0, 40.0, 0.096);
    rt.frame(1.0 / 60.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_base + Duration::from_millis(16)).is_none());
    let _ = rt.update_if(|_, tx| { tx.focus("r-1", true); false });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_scroll_active());
    let focus_flush = link.update_paced(rt.core_mut(), &mut throttle, t_base + Duration::from_millis(24));
    assert!(focus_flush.is_some(), "focus change must flush immediately during active scroll");
    assert_eq!(throttle.deadline(), Some(t_base + Duration::from_millis(24) + MOTION_MAX_DEFER));

    // Live-region announcement during active scroll must flush immediately (without a commit).
    let t_focus = t_base + Duration::from_millis(24);
    let _ = rt.update_if(|_, tx| { tx.announce("Loaded more items", LiveRegion::Polite); false });
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_focus + Duration::from_millis(10)).is_some(),
        "Tx::announce must flush immediately during active scroll",
    );

    // Non-urgent commit stays deferred during active scroll until MOTION_MAX_DEFER or settle.
    let t_ann = t_focus + Duration::from_millis(10);
    rt.update(|s, _| s.tag += 1);
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_ann + Duration::from_millis(10)).is_none(),
        "non-urgent commit during active scroll must stay deferred",
    );
    assert_eq!(throttle.deadline(), Some(t_ann + MOTION_MAX_DEFER));
    let t_commit = t_ann + MOTION_MAX_DEFER;
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_commit).is_some(),
        "1000 ms safety cap must flush deferred commit during active scroll",
    );
    assert_eq!(throttle.deadline(), Some(t_commit + MOTION_MAX_DEFER));

    // Headless `Runtime::a11y_update()` stays synchronous even while scroll is active.
    rt.touch(1, TouchPhase::Moved, 150.0, 20.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_scroll_active());
    assert!(rt.a11y_update().is_some(), "headless a11y_update must remain synchronous");

    // End touch scroll and let momentum settle; next paced turn returns to Rest.
    rt.touch(1, TouchPhase::Ended, 150.0, 20.0, 0.16);
    // SCROLL_DECAY = 2.002 s^-1 decays a ~1000 pt/s swipe below 1 pt/s in ~3.5 s (~210 frames);
    // allow up to 360 frames (6 s) so even higher fling velocities settle naturally.
    for _ in 0..360 {
        rt.frame(1.0 / 60.0);
        if !rt.core().a11y_motion_active() {
            break;
        }
    }
    assert!(!rt.core().a11y_scroll_active());
    assert!(!rt.core().a11y_motion_active());
    let _ = link.update_paced(rt.core_mut(), &mut throttle, t_commit + Duration::from_millis(16));
    assert_eq!(throttle, State::Rest);
    assert_eq!(throttle.deadline(), None);
}

#[test]
fn paced_link_throttles_while_pointer_captured_and_flushes_on_release() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0)
            .child(
                col().key("scroller").size(200.0, 120.0).scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(400.0)),
            )
            .child(
                el().key("handle").role("button").label("Drag").size(80.0, 40.0)
                    .on_press(|_: &mut ()| {}),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Drag");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());

    // Capture pointer on the handle button.
    rt.pointer_move(20.0, 140.0);
    rt.pointer_down(20.0, 140.0);
    rt.frame(0.0);
    assert!(rt.pointer_captured());

    // First turn while pointer is captured defers without firing Frame-0 SyncNow or an 80 ms timer.
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_none());
    assert_eq!(throttle, State::Defer { cap_due: t0 + MOTION_MAX_DEFER });
    assert_eq!(throttle.deadline(), Some(t0 + MOTION_MAX_DEFER));

    // A non-urgent scroll change 16 ms later while pointer stays captured stays deferred.
    scroll_without_commit(&mut rt, "scroller", 0.0, 60.0);
    assert!(rt.pointer_captured());
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(16)).is_none());
    assert_eq!(throttle.deadline(), Some(t0 + MOTION_MAX_DEFER));

    // Releasing the pointer settles motion and flushes the deferred update immediately.
    rt.pointer_up(20.0, 140.0);
    rt.frame(0.0);
    assert!(!rt.pointer_captured());
    let flushed = link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(24));
    assert!(flushed.is_some(), "pointer release must flush deferred update immediately");
    assert_eq!(throttle, State::Rest);
    assert_eq!(throttle.deadline(), None);
}

#[test]
fn stamp_watches_only_inputs_paragraphs_and_positioned_text() {
    #[derive(Default)]
    struct S {
        with_input: bool,
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(300.0, 200.0);
        for i in 0..80 {
            root = root.child(text(format!("Static {i}")).h(16.0));
        }
        if s.with_input {
            root = root.child(
                text_input(&s.edit, crate::tok::type_::BODY)
                    .key("note")
                    .w(200.0)
                    .on_edit(|s: &mut S| &mut s.edit),
            );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("Stamp");
    let _ = rt.a11y_update().expect("initial update");
    assert_eq!(rt.core().a11y_stamp_nodes_len(), 0, "plain static labels should not be scanned by a11y_stamp");

    // Repeated idle turn reuses the empty cache and emits nothing.
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
    assert_eq!(rt.core().a11y_stamp_nodes_len(), 0);

    // Adding a single text input invalidates StampKey and watches only that 1 input out of 80+ nodes.
    rt.update(|s, _| s.with_input = true);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    assert_eq!(rt.core().a11y_stamp_nodes_len(), 1);
}

#[test]
fn desktop_throttle_streaming_paces_to_80ms_and_flushes_urgent_input_modal_announce_and_settle() {
    let t0 = crate::time::now();
    let mut state = State::default();

    // Streaming without scroll/drag motion enters Cooldown on the first frame, holds inside 80 ms,
    // bypasses immediately on urgent input, flushes at deadline, and settles immediately.
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: t0, motion: false, streaming: true, urgent: false }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Cooldown { last_sync: t0 });

    let t1 = t0 + Duration::from_millis(6);
    assert!(throttle::step(&mut state, Event::Turn { now: t1, motion: false, streaming: true, urgent: false }).is_empty());
    assert_eq!(state.deadline(), Some(t0 + SYNC_INTERVAL));

    let t2 = t0 + Duration::from_millis(18);
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: t2, motion: false, streaming: true, urgent: true }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Cooldown { last_sync: t2 });
    assert_eq!(state.deadline(), None);

    let t3 = t2 + Duration::from_millis(6);
    assert!(throttle::step(&mut state, Event::Turn { now: t3, motion: false, streaming: true, urgent: false }).is_empty());
    let due = state.deadline().expect("streaming holding deadline");
    assert_eq!(due, t2 + SYNC_INTERVAL);
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: due, motion: false, streaming: true, urgent: false }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state.deadline(), None);

    let t4 = due + Duration::from_millis(6);
    assert!(throttle::step(&mut state, Event::Turn { now: t4, motion: false, streaming: true, urgent: false }).is_empty());
    assert!(state.deadline().is_some());
    let fx: Vec<_> = throttle::step(&mut state, Event::Turn { now: t4 + Duration::from_millis(6), motion: false, streaming: false, urgent: false }).into_iter().collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);

    // End-to-end runtime verification with streaming text reveal, input, focus, announce, modal, and settle.
    struct StreamApp {
        content: String,
        clicks: u32,
        modal_open: bool,
    }
    fn view(s: &StreamApp, _: &mut Cx<StreamApp>) -> El {
        let mut root = col().key("root").size(320.0, 240.0)
            .child(
                text(s.content.clone())
                    .key("stream")
                    .w_full()
                    .h(56.0)
                    .wrap()
                    .font(TextStyle::new(14.0, 400.0))
                    .reveal(0.25),
            )
            .child(
                el().key("stop-btn")
                    .role("button")
                    .label(format!("Stop {}", s.clicks))
                    .size(120.0, 32.0)
                    .focusable(true)
                    .on_press(|s: &mut StreamApp| s.clicks += 1),
            )
            .child(
                el().key("other-btn")
                    .role("button")
                    .label("Other")
                    .size(120.0, 32.0)
                    .focusable(true)
                    .on_press(|_: &mut StreamApp| {}),
            );
        if s.modal_open {
            root = root.child(
                el().key("sheet")
                    .role("dialog")
                    .label("Confirm")
                    .size(200.0, 120.0)
                    .modal(true, |s: &mut StreamApp| s.modal_open = false),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        StreamApp { content: "start".to_owned(), clicks: 0, modal_open: false },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Stream");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());

    // First streaming token commits with DIRTY + AnimSource::REVEAL: syncs immediately (Rest -> Cooldown).
    rt.update(|s, _| s.content.push_str(" alpha beta"));
    rt.frame(1.0 / 120.0);
    assert!(rt.core().a11y_streaming_active(), "reveal must arm streaming pacing");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());
    assert_eq!(throttle.deadline(), None);

    // Follow-up streaming commits within 80 ms coalesce in Holding with deadline = t0 + SYNC_INTERVAL.
    rt.update(|s, _| s.content.push_str(" gamma delta"));
    rt.frame(1.0 / 120.0);
    assert!(rt.core().a11y_streaming_active());
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(12)).is_none());
    assert_eq!(throttle.deadline(), Some(t0 + SYNC_INTERVAL));

    rt.update(|s, _| s.content.push_str(" epsilon zeta"));
    rt.frame(1.0 / 120.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(24)).is_none());
    assert_eq!(throttle.deadline(), Some(t0 + SYNC_INTERVAL));

    // Reaching the 80 ms deadline flushes the coalesced tokens and clears the deadline.
    let t_due = t0 + SYNC_INTERVAL;
    let flushed = link.update_paced(rt.core_mut(), &mut throttle, t_due).expect("deadline flushes trailing tokens");
    assert!(ak_node(&flushed, "stream").1.value().unwrap_or("").contains("zeta"));
    assert_eq!(throttle.deadline(), None);

    // Urgent user input (CommitWhy::INPUT) during streaming flushes immediately inside cooldown.
    rt.update(|s, _| s.content.push_str(" eta theta"));
    rt.frame(1.0 / 120.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_due + Duration::from_millis(12)).is_none());
    let btn_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("stop-btn")).expect("stop-btn").rect;
    let (bx, by) = (btn_rect[0] + btn_rect[2] * 0.5, btn_rect[1] + btn_rect[3] * 0.5);
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 120.0);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.clicks, 1);
    let t_input = t_due + Duration::from_millis(20);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_input).is_some(),
        "CommitWhy::INPUT must bypass streaming throttle immediately",
    );
    assert_eq!(throttle.deadline(), None);

    // Focus move during streaming flushes immediately inside cooldown.
    rt.update(|s, _| s.content.push_str(" iota kappa"));
    rt.frame(1.0 / 120.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_input + Duration::from_millis(10)).is_none());
    let _ = rt.update_if(|_, tx| { tx.focus("other-btn", true); false });
    rt.frame(1.0 / 120.0);
    let t_focus = t_input + Duration::from_millis(18);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_focus).is_some(),
        "focus change must bypass streaming throttle immediately",
    );

    // Tx::announce during streaming flushes immediately inside cooldown.
    rt.update(|s, _| s.content.push_str(" lambda mu"));
    rt.frame(1.0 / 120.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_focus + Duration::from_millis(10)).is_none());
    let _ = rt.update_if(|_, tx| { tx.announce("Done", LiveRegion::Polite); false });
    rt.frame(1.0 / 120.0);
    let t_ann = t_focus + Duration::from_millis(18);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_ann).is_some(),
        "Tx::announce must bypass streaming throttle immediately",
    );

    // Modal toggle (even via unprompted update) during streaming flushes immediately inside cooldown.
    rt.update(|s, _| s.content.push_str(" nu xi"));
    rt.frame(1.0 / 120.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_ann + Duration::from_millis(10)).is_none());
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 120.0);
    let t_modal = t_ann + Duration::from_millis(18);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_modal).is_some(),
        "modal open must bypass streaming throttle immediately",
    );
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 120.0);
    let t_close = t_modal + Duration::from_millis(10);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_close).is_some(),
        "modal close must bypass streaming throttle immediately",
    );

    // Stream settle flushes held trailing tokens immediately before the 80 ms deadline.
    rt.update(|s, _| s.content.push_str(" omega final"));
    rt.frame(1.0 / 120.0);
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_close + Duration::from_millis(10)).is_none());
    assert!(throttle.deadline().is_some());
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
        if !rt.core().a11y_streaming_active() {
            break;
        }
    }
    assert!(!rt.core().a11y_streaming_active(), "stream reveal must settle");
    let settled = link
        .update_paced(rt.core_mut(), &mut throttle, t_close + Duration::from_millis(24))
        .expect("stream settle must flush held tokens immediately");
    assert!(ak_node(&settled, "stream").1.value().unwrap_or("").contains("final"));
    assert_eq!(throttle, State::Rest);
    assert_eq!(throttle.deadline(), None);
}

#[test]
fn modal_signature_never_collides_with_zero_and_distinguishes_scoped_vs_window_modals() {
    use crate::runtime::semantic::hash_modal_layers;

    assert_eq!(hash_modal_layers(std::iter::empty()), 0);
    let win_32 = hash_modal_layers([(32u64, None)].into_iter());
    let scoped_32 = hash_modal_layers([(32u64, Some(7u64))].into_iter());
    let scoped_32_zero = hash_modal_layers([(32u64, Some(0u64))].into_iter());
    assert_ne!(win_32, 0, "single modal NodeId(32) must never collide with inactive 0");
    assert_ne!(scoped_32, 0);
    assert_ne!(win_32, scoped_32, "window modal and scoped modal must differ");
    assert_ne!(win_32, scoped_32_zero, "scoped modal with host 0 must still differ from window modal");
    for id in 0u64..256 {
        assert_ne!(hash_modal_layers([(id, None)].into_iter()), 0, "NodeId({id}) collided with 0");
    }
}

#[test]
fn active_streaming_commits_pace_at_80ms_and_backoff_to_200ms_on_25ms_sync() {
    use std::cell::Cell;

    struct S {
        content: String,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").size(320.0, 200.0).child(
            col().key("stack").growth(crate::GrowthSpec::default()).w_full().child(
                text(s.content.clone())
                    .key("stream")
                    .w_full()
                    .wrap()
                    .font(TextStyle::new(14.0, 400.0))
                    .reveal(0.35),
            ),
        )
    }

    let mut rt = Runtime::new(S { content: "start".to_owned() }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let mut last_dur = Duration::ZERO;
    let base = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "StreamBackoff");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, base).is_some());

    // 1. Fast (< 8 ms) sync during GROWTH | REVEAL keeps 80 ms pacing even across commit-free frames.
    rt.update(|s, _| s.content.push_str(" tok1"));
    rt.frame(1.0 / 120.0);
    assert!(rt.core().a11y_streaming_active());
    let c1 = Cell::new(0u8);
    assert!(link.sync_paced_with(
        rt.core_mut(), &mut throttle, &mut last_dur,
        || { let n = c1.get(); c1.set(n + 1); if n == 0 { base } else { base + Duration::from_millis(4) } },
        |_, _| {},
    ));
    assert_eq!(throttle::adaptive_interval(last_dur), SYNC_INTERVAL);

    // Interleaved commit-free 120 Hz frame preserves Cooldown without resetting pacing.
    rt.frame(1.0 / 120.0);
    assert!(!link.sync_paced_with(rt.core_mut(), &mut throttle, &mut last_dur, || base + Duration::from_millis(20), |_, _| {}));
    rt.update(|s, _| s.content.push_str(" tok2"));
    rt.frame(1.0 / 120.0);
    assert!(!link.sync_paced_with(rt.core_mut(), &mut throttle, &mut last_dur, || base + Duration::from_millis(40), |_, _| {}));
    assert_eq!(throttle.deadline(), Some(base + Duration::from_millis(4) + SYNC_INTERVAL));

    // 2. At +80 ms, sync takes 25 ms -> adaptive_interval backs off to 200 ms.
    let t2 = base + Duration::from_millis(84);
    let c2 = Cell::new(0u8);
    assert!(link.sync_paced_with(
        rt.core_mut(), &mut throttle, &mut last_dur,
        || { let n = c2.get(); c2.set(n + 1); if n == 0 { t2 } else { t2 + Duration::from_millis(25) } },
        |_, _| {},
    ));
    assert_eq!(throttle::adaptive_interval(last_dur), Duration::from_millis(200));

    // Interleaved commit-free frame + follow-up token stay held until +200 ms (t2 + 225 ms).
    let t2_done = t2 + Duration::from_millis(25);
    rt.frame(1.0 / 120.0);
    assert!(!link.sync_paced_with(rt.core_mut(), &mut throttle, &mut last_dur, || t2_done + Duration::from_millis(16), |_, _| {}));
    rt.update(|s, _| s.content.push_str(" tok3"));
    rt.frame(1.0 / 120.0);
    assert!(!link.sync_paced_with(rt.core_mut(), &mut throttle, &mut last_dur, || t2_done + Duration::from_millis(120), |_, _| {}));
    assert_eq!(throttle.deadline(), Some(t2_done + Duration::from_millis(200)));
    assert!(link.sync_paced_with(rt.core_mut(), &mut throttle, &mut last_dur, || t2_done + Duration::from_millis(200), |_, _| {}));
}
