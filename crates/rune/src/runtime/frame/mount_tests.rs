use std::time::Duration;

use super::*;
use crate::color::Color;
use crate::{Live, Pick, col, el, text};

fn element_text<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<String> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text)
}

fn element_fill<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<Color> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.fill)
}

#[test]
fn first_frame_mount_renders_state_change_in_same_frame() {
    #[derive(Default)]
    struct S {
        shown: bool,
        mounts: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(200.0, 80.0).child(
            el().key("tip")
                .size(120.0, 40.0)
                .fill(if s.shown { Color::WHITE } else { Color::BLACK })
                .on_mount(|s: &mut S, _| {
                    s.shown = true;
                    s.mounts += 1;
                })
                .child(text(if s.shown { "shown" } else { "pending" }).key("tip-label")),
        )
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 80.0), Env::default());
    rt.frame(0.0);

    assert_eq!(rt.state.mounts, 1, "on_mount fired on the first frame");
    assert!(rt.state.shown);
    assert_eq!(element_text(&rt, "tip-label").as_deref(), Some("shown"), "text reflects mount update in frame 0");
    assert_eq!(element_fill(&rt, "tip"), Some(Color::WHITE), "fill reflects mount update in frame 0 without spring lag");
    assert!(rt.accessibility_json().to_string().contains("shown"), "a11y tree reflects mount update in frame 0");

    let commits_after_first = rt.stats.commits;
    let animating = rt.frame(1.0 / 60.0);
    assert!(!animating, "idle after first-frame mount");
    assert_eq!(rt.state.mounts, 1, "no re-fire on idle frame");
    assert_eq!(rt.stats.commits, commits_after_first, "no extra commit on idle frame");
    assert_eq!(rt.wake_deadline(), None, "no wake scheduled while idle");
}

#[test]
fn click_triggered_mount_updates_drawn_tree_in_same_frame() {
    #[derive(Default)]
    struct S {
        show_tip: bool,
        log: Vec<&'static str>,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(240.0, 120.0)
            .child(
                el().key("toggle").size(100.0, 40.0)
                    .on_press(|s: &mut S| s.show_tip = true),
            )
            .children(s.show_tip.then(|| {
                let label = if s.log.is_empty() { "lagging" } else { "shown" };
                col().key("tip").size(120.0, 40.0)
                    .fill(if s.log.is_empty() { Color::BLACK } else { Color::WHITE })
                    .on_mount(|s: &mut S, _| s.log.push("shown"))
                    .child(text(label).key("tip-text"))
            }))
    };
    let mut rt = Runtime::new(S::default(), view, (240.0, 120.0), Env::default());
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());

    let (x, y) = rt.find("toggle").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.log, vec!["shown"], "mount handler ran in the click frame");
    assert_eq!(element_text(&rt, "tip-text").as_deref(), Some("shown"), "same-frame drawn tree shows post-mount text");
    assert_eq!(element_fill(&rt, "tip"), Some(Color::WHITE), "same-frame drawn tree shows post-mount fill");
    assert!(rt.accessibility_json().to_string().contains("shown"), "same-frame a11y tree shows post-mount text");

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["shown"], "no second fire on next frame");
}

#[test]
fn rebuild_resize_and_move_do_not_refire_on_mount() {
    struct S {
        counter: usize,
        offset_x: f32,
        mounts: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(300.0, 200.0).pl(s.offset_x).child(
            col().key("card").size(120.0, 60.0)
                .on_mount(|s: &mut S, _| s.mounts += 1)
                .child(text(format!("c={}", s.counter)).key("lbl")),
        )
    };
    let mut rt = Runtime::new(S { counter: 0, offset_x: 0.0, mounts: 0 }, view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.state.mounts, 1);

    // Rebuild with changed state.
    rt.update(|s, _| s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mounts, 1, "rebuild must not re-fire on_mount");

    // Move element in layout.
    rt.update(|s, _| s.offset_x = 40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mounts, 1, "layout move must not re-fire on_mount");

    // Resize viewport.
    rt.set_viewport((480.0, 320.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mounts, 1, "viewport resize must not re-fire on_mount");

    // Display scale change.
    rt.set_viewport((480.0, 320.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mounts, 1, "scale change must not re-fire on_mount");
}

#[test]
fn unmount_and_remount_refires_both_instant_and_unkeyed() {
    #[derive(Default)]
    struct S {
        show: bool,
        keyed_mounts: usize,
        unkeyed_mounts: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(200.0, 120.0).children(s.show.then(|| {
            col().key("wrap").size(160.0, 80.0)
                .on_mount(|s: &mut S, _| s.keyed_mounts += 1)
                .child(el().size(40.0, 20.0).on_mount(|s: &mut S, _| s.unkeyed_mounts += 1))
        }))
    };
    let mut rt = Runtime::new(S { show: true, ..S::default() }, view, (200.0, 120.0), Env::default());
    rt.frame(0.0);
    assert_eq!((rt.state.keyed_mounts, rt.state.unkeyed_mounts), (1, 1));

    // Instant unmount clears mounted_seen immediately.
    rt.update(|s, tx| {
        s.show = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.mounted_seen_empty(), "instant unmount clears mounted_seen");
    assert_eq!((rt.state.keyed_mounts, rt.state.unkeyed_mounts), (1, 1));

    // Remount re-fires both keyed and positional elements.
    rt.update(|s, tx| {
        s.show = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.keyed_mounts, rt.state.unkeyed_mounts), (2, 2));
}

#[test]
fn remount_during_exit_transition_refires_for_element_and_descendant() {
    struct S {
        show: bool,
        parent_mounts: usize,
        child_mounts: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(240.0, 120.0)
            .child(
                el().key("btn").size(60.0, 30.0)
                    .on_press(|s: &mut S| s.show = !s.show),
            )
            .children(s.show.then(|| {
                col().key("panel").size(140.0, 60.0)
                    .transition(Transition::opacity())
                    .on_mount(|s: &mut S, _| s.parent_mounts += 1)
                    .child(
                        el().key("inner").size(80.0, 30.0)
                            .on_mount(|s: &mut S, _| s.child_mounts += 1),
                    )
            }))
    };
    let mut rt = Runtime::new(S { show: true, parent_mounts: 0, child_mounts: 0 }, view, (240.0, 120.0), Env::default());
    rt.frame(0.0);
    assert_eq!((rt.state.parent_mounts, rt.state.child_mounts), (1, 1));

    // Trigger an animated exit (via user click so motion_needs_cause allows exit transition).
    let (x, y) = rt.find("btn").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);

    // Panel must still be in tree.nodes as Exiting, yet cleared from mounted_seen.
    let panel_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("panel")).expect("exiting panel stays in nodes");
    assert!(rt.core().subtree_exiting(panel_idx), "panel is mid-exit transition");
    assert!(rt.commit.mounted_seen_empty(), "exiting element and its descendant are cleared from mounted_seen");

    // Remount while the exit transition is still in flight (16ms later).
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        (rt.state.parent_mounts, rt.state.child_mounts),
        (2, 2),
        "remount during active exit transition re-fires both parent and descendant",
    );
}

#[test]
fn fires_in_preorder_tree_order() {
    #[derive(Default)]
    struct S {
        order: Vec<&'static str>,
    }
    let view = |_: &S, _: &mut Cx<S>| {
        col().key("root").size(200.0, 200.0)
            .on_mount(|s: &mut S, _| s.order.push("root"))
            .child(
                col().key("a").size(80.0, 40.0)
                    .on_mount(|s: &mut S, _| s.order.push("a"))
                    .child(el().key("a1").size(20.0, 20.0).on_mount(|s: &mut S, _| s.order.push("a1")))
                    .child(el().key("a2").size(20.0, 20.0).on_mount(|s: &mut S, _| s.order.push("a2"))),
            )
            .child(el().key("b").size(80.0, 40.0).on_mount(|s: &mut S, _| s.order.push("b")))
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.state.order, vec!["root", "a", "a1", "a2", "b"]);
}

#[test]
fn chained_mounts_run_same_frame_and_cap_at_four_rounds() {
    #[derive(Default)]
    struct S {
        depth: usize,
        log: Vec<usize>,
    }
    // Depth 0 mounts step-0; step-k's on_mount bumps depth to k+1, mounting step-(k+1), up to 6 steps.
    let view = |s: &S, _: &mut Cx<S>| {
        let mut root = col().size(200.0, 200.0);
        for step in 0..=s.depth.min(5) {
            root = root.child(
                el().key(format!("step-{step}")).size(20.0, 20.0).on_mount(move |s: &mut S, _| {
                    s.log.push(step);
                    if step < 5 {
                        s.depth = s.depth.max(step + 1);
                    }
                }),
            );
        }
        root
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::default());

    // Frame 1: at most 4 rounds (steps 0, 1, 2, 3 fire; step 4 is mounted by round 3's commit but waits).
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![0, 1, 2, 3], "chained mounts capped at 4 rounds in one frame");
    assert!(rt.core().mounts_pending(), "step 4 remains pending after hitting the 4-round cap");
    assert!(rt.core().layout_settle_pending(), "settle sees remaining pending mount");

    // Frame 2: remaining steps 4 and 5 complete in frame 2.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec![0, 1, 2, 3, 4, 5], "remaining chain finishes on next frame");
    assert!(!rt.core().mounts_pending());
    assert!(!rt.core().layout_settle_pending());
}

#[test]
fn runtime_update_and_out_of_frame_commit_fire_on_next_frame() {
    #[derive(Default)]
    struct S {
        show: bool,
        fired: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(200.0, 100.0).children(s.show.then(|| {
            text(if s.fired > 0 { "ready" } else { "init" })
                .key("box")
                .on_mount(|s: &mut S, _| s.fired += 1)
        }))
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 0);

    // 1. Runtime::update followed by next frame.
    rt.update(|s, _| s.show = true);
    assert_eq!(rt.state.fired, 0, "update alone does not run on_mount before frame");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.fired, 1);
    assert_eq!(element_text(&rt, "box").as_deref(), Some("ready"));

    // Unmount.
    rt.update(|s, tx| {
        s.show = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    // 2. Direct commit outside frame_step still fires on the next frame.
    rt.state.show = true;
    rt.commit(&Tx::default());
    assert_eq!(rt.state.fired, 1, "raw commit outside frame defers on_mount until next frame");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.fired, 2, "next frame fires on_mount for already-committed node");
}

#[test]
fn tx_focus_wake_scroll_and_live_only_work_from_on_mount() {
    struct S {
        show: bool,
        live_only: bool,
        alpha: Live<f32>,
        mounts: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        let alpha = s.alpha.clone();
        let live_only = s.live_only;
        col().size(240.0, 160.0)
            .child(
                col().key("scroller").size(200.0, 80.0).scroll(ScrollSpec::default())
                    .child(el().size(200.0, 400.0)),
            )
            .children(s.show.then(|| {
                col().key("panel").size(160.0, 40.0)
                    .focusable(true)
                    .live_opacity(&s.alpha)
                    .on_mount(move |s: &mut S, tx: &mut Tx| {
                        s.mounts += 1;
                        alpha.set(0.5);
                        tx.wake_after(Duration::from_millis(50));
                        tx.scroll_to_y("scroller", 120.0);
                        if live_only {
                            tx.live_only();
                        } else {
                            tx.focus("panel", false);
                        }
                    })
            }))
    };

    // Non-live-only: focuses panel, schedules wake, scrolls viewport in same frame.
    let mut rt = Runtime::new(
        S { show: true, live_only: false, alpha: Live::new(1.0), mounts: 0 },
        view,
        (240.0, 160.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.mounts, 1);
    assert_eq!(rt.presented_focus_key(), Some("panel"), "tx.focus in on_mount takes effect in same frame");
    assert!(rt.wake_deadline().is_some(), "tx.wake_after in on_mount is scheduled");
    let scroll_id = rt.tree.id_of_path("#0/scroller").unwrap();
    let offset = rt.scroll.scrolls.get(&scroll_id).map(|s| s.offset).unwrap_or(0.0);
    assert!((offset - 120.0).abs() < 1.0, "tx.scroll_to_y in on_mount takes effect in same frame (got {offset})");

    // Live-only: runs handler, updates Live, schedules wake & scroll, skips follow-up commit!
    let mut rt2 = Runtime::new(
        S { show: true, live_only: true, alpha: Live::new(1.0), mounts: 0 },
        view,
        (240.0, 160.0),
        Env::default(),
    );
    rt2.frame(0.0);
    assert_eq!(rt2.state.mounts, 1);
    assert_eq!(rt2.stats.commits, 1, "tx.live_only skips follow-up commit");
    assert!((rt2.state.alpha.get() - 0.5).abs() < 1e-4, "Live value updated in same frame");
    assert!(rt2.wake_deadline().is_some(), "wake still scheduled under live_only");
    let scroll_id2 = rt2.tree.id_of_path("#0/scroller").unwrap();
    let offset2 = rt2.scroll.scrolls.get(&scroll_id2).map(|s| s.offset).unwrap_or(0.0);
    assert!((offset2 - 120.0).abs() < 1.0, "scroll still executed under live_only (got {offset2})");
}

#[test]
fn memo_reused_element_fires_once_and_refires_after_unmount() {
    #[derive(Default)]
    struct S {
        show: bool,
        other: usize,
        mounts: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(200.0, 100.0)
            .child(text(format!("other={}", s.other)))
            .children(s.show.then(|| {
                crate::memo("memo-card", 1u32, || {
                    el().key("card").size(100.0, 40.0).on_mount(|s: &mut S, _| s.mounts += 1)
                })
            }))
    };
    let mut rt = Runtime::new(S { show: true, other: 0, mounts: 0 }, view, (200.0, 100.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.state.mounts, 1);

    // Sibling change reuses memo without re-firing on_mount.
    rt.update(|s, _| s.other += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mounts, 1, "memo reuse does not re-fire on_mount");

    // Unmount and remount re-fires even if memo key returns.
    rt.update(|s, tx| {
        s.show = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        s.show = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mounts, 2, "remounting memo subtree re-fires on_mount");
}

#[test]
fn inert_reduced_motion_non_interactive_and_self_unmount_edges() {
    #[derive(Default)]
    struct S {
        show_self_unmount: bool,
        inert_mounts: usize,
        self_unmounts: usize,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(200.0, 120.0)
            .child(
                el().key("inert-box").size(100.0, 40.0).inert()
                    .on_mount(|s: &mut S, _| s.inert_mounts += 1),
            )
            .children(s.show_self_unmount.then(|| {
                el().key("ephemeral").size(80.0, 40.0)
                    .on_mount(|s: &mut S, tx| {
                        s.self_unmounts += 1;
                        s.show_self_unmount = false;
                        tx.instant();
                    })
            }))
    };
    let mut rt = Runtime::new(S { show_self_unmount: true, ..S::default() }, view, (200.0, 120.0), Env::default());
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    assert_eq!(rt.state.inert_mounts, 1, "inert elements still mount and fire on_mount");
    assert_eq!(rt.state.self_unmounts, 1, "self-unmounting element fires once");
    assert!(!rt.state.show_self_unmount);
    assert!(rt.find("ephemeral").is_none(), "self-unmounted element is gone in the same frame");

    // on_mount does not turn an element into an interactive pointer hit target.
    assert!(
        rt.element_at_with(50.0, 20.0, Pick::new().interactive(true)).is_none(),
        "on_mount must not make an element an interactive hit target",
    );

    // Remounting the self-unmounting element re-fires because mounted_seen dropped it.
    rt.update(|s, _| s.show_self_unmount = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.self_unmounts, 2, "re-showing self-unmounted element fires again");
}

#[test]
fn unused_views_pay_zero_extra_commits_or_idle_wakes() {
    let view = |_: &(), _: &mut Cx<()>| {
        col().size(200.0, 100.0).child(text("plain").key("plain"))
    };
    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    let anim0 = rt.frame(0.0);
    assert!(!anim0);
    assert_eq!(rt.stats.commits, 1, "single commit on first frame when on_mount is unused");
    assert!(!rt.tree.has_mount);
    assert!(!rt.tree.has_unmount);
    assert!(rt.commit.mounted_seen_empty());
    assert!(rt.commit.unmount_armed_empty());
    assert!(!rt.stale());
    assert!(!rt.needs_commit());
    assert_eq!(rt.wake_deadline(), None);

    let anim1 = rt.frame(1.0 / 60.0);
    assert!(!anim1);
    assert_eq!(rt.stats.commits, 1, "zero commits on idle frames");
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn unmount_fires_on_removal_for_typed_handler_and_any_without_size_growth() {
    use std::cell::Cell;

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
        assert!(std::mem::size_of::<crate::el::Handlers>() <= 128, "Handlers <= 128 B");
    }

    let tx_h = crate::TxHandler::any(|_| {});
    let el_h = el().on_unmount_handler(tx_h.clone());
    assert!(Rc::ptr_eq(el_h.handlers.get().unwrap().on_unmount.as_ref().unwrap(), &tx_h.0));

    #[derive(Default)]
    struct S {
        show: bool,
        counter: usize,
        offset_x: f32,
        typed: usize,
        handler: usize,
        unkeyed: usize,
        any_hits: Rc<Cell<usize>>,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        let hits = Rc::clone(&s.any_hits);
        col().size(260.0, 140.0).pl(s.offset_x)
            .child(text(format!("t={} h={} u={}", s.typed, s.handler, s.unkeyed)).key("summary"))
            .children(s.show.then(|| {
                col().key("wrap").size(160.0, 80.0)
                    .on_unmount(|s: &mut S, _| s.typed += 1)
                    .child(el().key("h-box").size(60.0, 24.0).on_unmount_handler(
                        crate::TxHandler::new(|s: &mut S, _| s.handler += 1),
                    ))
                    .child(el().key("any-box").size(60.0, 24.0).on_unmount_any(move |_| {
                        hits.set(hits.get() + 1);
                    }))
                    .child(el().size(40.0, 20.0).on_unmount(|s: &mut S, _| s.unkeyed += 1))
            }))
    };

    let mut rt = Runtime::new(S { show: true, ..S::default() }, view, (260.0, 140.0), Env::default());
    rt.frame(0.0);
    assert_eq!((rt.state.typed, rt.state.handler, rt.state.unkeyed, rt.state.any_hits.get()), (0, 0, 0, 0));
    assert!(rt.tree.has_unmount && !rt.commit.unmount_armed_empty());
    assert_eq!(rt.stats.commits, 1, "arming on_unmount alone requires no extra commit");
    assert!(rt.element_at_with(80.0, 40.0, Pick::new().interactive(true)).is_none());

    // Rebuild, move, viewport resize, and scale change must not fire on_unmount.
    rt.update(|s, _| s.counter += 1);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.offset_x = 24.0);
    rt.frame(1.0 / 60.0);
    rt.set_viewport((400.0, 240.0), 1.0);
    rt.frame(1.0 / 60.0);
    rt.set_viewport((400.0, 240.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.typed, rt.state.handler, rt.state.unkeyed, rt.state.any_hits.get()), (0, 0, 0, 0));

    // Removal fires all three APIs once and commits state updates in the same frame before paint.
    rt.update(|s, tx| { s.show = false; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.typed, rt.state.handler, rt.state.unkeyed, rt.state.any_hits.get()), (1, 1, 1, 1));
    assert_eq!(element_text(&rt, "summary").as_deref(), Some("t=1 h=1 u=1"));
    assert!(!rt.tree.has_unmount && rt.commit.unmount_armed_empty());

    let commits = rt.stats.commits;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.stats.commits, commits);
    assert_eq!(rt.state.typed, 1);
}

#[test]
fn logical_unmount_on_exiting_and_strict_pairing_across_mid_exit_remount() {
    struct S { show: bool, log: Vec<&'static str>, pm: usize, pu: usize, cm: usize, cu: usize }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(260.0, 140.0)
            .child(el().key("btn").size(60.0, 30.0).on_press(|s: &mut S| s.show = !s.show))
            .child(text(format!("m={}/{} u={}/{}", s.pm, s.cm, s.pu, s.cu)).key("counts"))
            .children(s.show.then(|| {
                col().key("panel").size(140.0, 60.0).transition(Transition::opacity())
                    .on_mount(|s: &mut S, _| { s.pm += 1; s.log.push("+panel"); })
                    .on_unmount(|s: &mut S, _| { s.pu += 1; s.log.push("-panel"); })
                    .child(
                        el().key("inner").size(80.0, 30.0)
                            .on_mount(|s: &mut S, _| { s.cm += 1; s.log.push("+inner"); })
                            .on_unmount(|s: &mut S, _| { s.cu += 1; s.log.push("-inner"); }),
                    )
            }))
    };
    let mut rt = Runtime::new(
        S { show: true, log: Vec::new(), pm: 0, pu: 0, cm: 0, cu: 0 },
        view,
        (260.0, 140.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["+panel", "+inner"]);

    // Click to begin animated exit: logical unmount fires immediately while panel stays Exiting.
    let (x, y) = rt.find("btn").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);

    let panel_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("panel")).unwrap();
    assert!(rt.core().subtree_exiting(panel_idx), "panel is mid-exit transition");
    assert!(rt.commit.mounted_seen_empty() && rt.commit.unmount_armed_empty());
    assert_eq!(rt.state.log, vec!["+panel", "+inner", "-inner", "-panel"]);
    assert_eq!(element_text(&rt, "counts").as_deref(), Some("m=1/1 u=1/1"));

    // Stepping while still exiting must not re-fire on_unmount.
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.pu, rt.state.cu), (1, 1));

    // Mid-exit remount re-fires on_mount and re-arms on_unmount; next hide fires strictly 1:1.
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.pm, rt.state.cm, rt.state.pu, rt.state.cu), (2, 2, 1, 1));

    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.pm, rt.state.cm, rt.state.pu, rt.state.cu), (2, 2, 2, 2));
    assert_eq!(
        rt.state.log,
        vec!["+panel", "+inner", "-inner", "-panel", "+panel", "+inner", "-inner", "-panel"]
    );
}

#[test]
fn unmounts_fire_in_reverse_order_ahead_of_mounts_and_respect_round_cap() {
    #[derive(Default)]
    struct S { show_old: bool, show_new: bool, show_self: bool, log: Vec<&'static str> }
    let view = |s: &S, _: &mut Cx<S>| {
        col().size(200.0, 200.0)
            .children(s.show_old.then(|| {
                col().key("old-wrap").size(160.0, 80.0)
                    .child(
                        col().key("a").size(80.0, 40.0)
                            .on_unmount(|s: &mut S, _| s.log.push("-a"))
                            .child(el().key("a1").size(20.0, 20.0).on_unmount(|s: &mut S, _| s.log.push("-a1")))
                            .child(el().key("a2").size(20.0, 20.0).on_unmount(|s: &mut S, _| s.log.push("-a2"))),
                    )
                    .child(el().key("b").size(80.0, 40.0).on_unmount(|s: &mut S, _| s.log.push("-b")))
            }))
            .children(s.show_new.then(|| {
                col().key("c").size(80.0, 40.0)
                    .on_mount(|s: &mut S, _| s.log.push("+c"))
                    .child(el().key("c1").size(20.0, 20.0).on_mount(|s: &mut S, _| s.log.push("+c1")))
            }))
            .children(s.show_self.then(|| {
                el().key("ephemeral").size(40.0, 20.0)
                    .on_mount(|s: &mut S, tx| { s.log.push("+self"); s.show_self = false; tx.instant(); })
                    .on_unmount(|s: &mut S, _| s.log.push("-self"))
            }))
    };
    let mut rt = Runtime::new(S { show_old: true, ..S::default() }, view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());

    rt.update(|s, tx| { s.show_old = false; s.show_new = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["-b", "-a2", "-a1", "-a", "+c", "+c1"]);

    rt.state.log.clear();
    rt.update(|s, tx| { s.show_self = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["+self", "-self"]);

    // Chained unmounts cap at MAX_MOUNT_ROUNDS (4) per frame and finish on the next frame.
    struct Chain { shown: usize, unmounted: Vec<usize> }
    let chain_view = |s: &Chain, _: &mut Cx<Chain>| {
        let mut root = col().size(200.0, 200.0);
        for step in 0..s.shown {
            root = root.child(
                el().key(format!("u-{step}")).size(20.0, 20.0).on_unmount(move |s: &mut Chain, tx| {
                    s.unmounted.push(step);
                    if step > 0 { s.shown = s.shown.min(step - 1); tx.instant(); }
                }),
            );
        }
        root
    };
    let mut crt = Runtime::new(Chain { shown: 6, unmounted: Vec::new() }, chain_view, (200.0, 200.0), Env::default());
    crt.frame(0.0);
    crt.update(|s, tx| { s.shown = 5; tx.instant(); });
    crt.frame(1.0 / 60.0);
    assert_eq!(crt.state.unmounted, vec![5, 4, 3, 2], "chained unmounts cap at 4 rounds");
    assert!(crt.core().mounts_pending() && crt.core().layout_settle_pending());
    assert!(crt.stale() && crt.wake_deadline().is_some(), "capped unmounts schedule next-frame wake");

    crt.frame(1.0 / 60.0);
    assert_eq!(crt.state.unmounted, vec![5, 4, 3, 2, 1, 0]);
    assert!(!crt.core().mounts_pending() && !crt.stale() && crt.wake_deadline().is_none());
    assert!(crt.commit.unmount_armed_empty() && !crt.commit.has_pending_unmounts());
}

#[test]
fn unmount_refreshes_latest_closure_disarms_on_removal_and_works_with_memo() {
    struct S { show: bool, attach: bool, version: usize, other: usize, fired: Vec<usize>, memo_u: usize }
    let view = |s: &S, _: &mut Cx<S>| {
        let version = s.version;
        col().size(200.0, 120.0).child(text(format!("other={}", s.other))).children(s.show.then(|| {
            let mut live = el().key("live").size(80.0, 30.0);
            if s.attach {
                live = live.on_unmount(move |s: &mut S, _| s.fired.push(version));
            }
            col().key("group").size(160.0, 80.0).child(live).child(crate::memo("memo-u", 1u32, || {
                el().key("memo-card").size(80.0, 30.0).on_unmount(|s: &mut S, _| s.memo_u += 1)
            }))
        }))
    };
    let mut rt = Runtime::new(
        S { show: true, attach: true, version: 1, other: 0, fired: Vec::new(), memo_u: 0 },
        view,
        (200.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);
    rt.update(|s, _| { s.version = 2; s.other += 1; });
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.version = 3);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.fired.is_empty() && rt.state.memo_u == 0);

    rt.update(|s, tx| { s.show = false; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.fired, vec![3], "latest on_unmount closure must run");
    assert_eq!(rt.state.memo_u, 1, "memoized element fires on_unmount once");

    // Removing on_unmount while live disarms cleanly without firing.
    rt.update(|s, tx| { s.show = true; s.attach = true; s.version = 4; tx.instant(); });
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.attach = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.fired, vec![3]);
    rt.update(|s, tx| { s.show = false; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.fired, vec![3], "disarmed element must not fire on unmount");
    assert_eq!(rt.state.memo_u, 2, "remounted memo fires on_unmount again");
}

#[test]
fn unmount_honors_live_only_local_only_and_panic_recovery() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
    use crate::runtime::SharedState;
    use crate::{App, AppSpec, PanicPhase, SharedWindowSpec};

    // 1. tx.live_only() skips follow-up commit while updating Live, wakes, and scroll.
    struct LiveS { show: bool, alpha: Live<f32>, unmounts: usize }
    let live_view = |s: &LiveS, _: &mut Cx<LiveS>| {
        let alpha = s.alpha.clone();
        col().size(240.0, 160.0)
            .child(col().key("scroller").size(200.0, 80.0).scroll(ScrollSpec::default()).child(el().size(200.0, 400.0)))
            .children(s.show.then(|| {
                el().key("panel").size(120.0, 40.0).on_unmount(move |s: &mut LiveS, tx: &mut Tx| {
                    s.unmounts += 1;
                    alpha.set(0.25);
                    tx.wake_after(Duration::from_millis(50));
                    tx.scroll_to_y("scroller", 90.0);
                    tx.live_only();
                })
            }))
    };
    let mut lrt = Runtime::new(LiveS { show: true, alpha: Live::new(1.0), unmounts: 0 }, live_view, (240.0, 160.0), Env::default());
    lrt.frame(0.0);
    let commits0 = lrt.stats.commits;
    lrt.update(|s, tx| { s.show = false; tx.instant(); });
    lrt.frame(1.0 / 60.0);
    assert_eq!(lrt.state.unmounts, 1);
    assert_eq!(lrt.stats.commits, commits0 + 1, "tx.live_only skips follow-up commit");
    assert!((lrt.state.alpha.get() - 0.25).abs() < 1e-4 && lrt.wake_deadline().is_some());
    let sid = lrt.tree.id_of_path("#0/scroller").unwrap();
    let off = lrt.scroll.scrolls.get(&sid).map(|s| s.offset).unwrap_or(0.0);
    assert!((off - 90.0).abs() < 1.0, "scroll ran under live_only (got {off})");

    // 2. tx.local_only() and El::local_only(true) keep unmount commits local to the active window.
    struct SharedS { show_tx: bool, show_el: bool, show_sh: bool, hits: usize }
    fn view_a(s: &SharedS, _: &mut Cx<SharedS>) -> El {
        col().size(200.0, 120.0)
            .child(el().key(format!("hits-{}", s.hits)).size(60.0, 20.0))
            .children(s.show_tx.then(|| {
                el().key("tx-local").size(40.0, 20.0).on_unmount(|s: &mut SharedS, tx| { s.hits += 1; tx.local_only(); })
            }))
            .children(s.show_el.then(|| {
                el().key("el-local").size(40.0, 20.0).local_only(true).on_unmount(|s: &mut SharedS, _| s.hits += 1)
            }))
            .children(s.show_sh.then(|| {
                el().key("shared").size(40.0, 20.0).on_unmount(|s: &mut SharedS, _| s.hits += 1)
            }))
    }
    fn view_b(s: &SharedS, _: &mut Cx<SharedS>) -> El { el().size(200.0, 120.0).child(text(format!("h={}", s.hits))) }
    let wakes_b = Arc::new(AtomicUsize::new(0));
    let w_b = { let w = Arc::clone(&wakes_b); Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); }) };
    let shared = SharedState::empty();
    let rt_a = Runtime::new(SharedS { show_tx: true, show_el: true, show_sh: true, hits: 0 }, view_a, (200.0, 120.0), Env::new(true, 1.0));
    let mut host_a = HostRuntime::from_owned_with_shared(Box::new(rt_a), Rc::clone(&shared), Arc::new(|| {}), SharedWindowDefaults::default());
    let spec_b = SharedWindowSpec::new("peer", "Peer", (200.0, 120.0), view_b);
    let mut host_b = HostRuntime::Shared(shared_runtime_for_spec(&spec_b, Rc::clone(&shared), (200.0, 120.0), Env::new(true, 1.0), w_b, None, false));
    host_a.with_driver(&mut |c, a| { c.frame(a, 0.0); });
    host_b.with_driver(&mut |c, a| { c.frame(a, 0.0); });

    host_a.update(|s, tx| { s.show_tx = false; tx.instant(); tx.local_only(); });
    host_a.with_driver(&mut |c, a| { c.frame(a, 1.0 / 60.0); });
    assert_eq!(host_a.with_state_ref(|s| s.hits), 1);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0);
    assert!(!host_b.is_shared_stale());

    host_a.update(|s, tx| { s.show_el = false; tx.instant(); tx.local_only(); });
    host_a.with_driver(&mut |c, a| { c.frame(a, 1.0 / 60.0); });
    assert_eq!(host_a.with_state_ref(|s| s.hits), 2);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0);
    assert!(!host_b.is_shared_stale());

    host_a.update(|s, tx| { s.show_sh = false; tx.instant(); tx.local_only(); });
    host_a.with_driver(&mut |c, a| { c.frame(a, 1.0 / 60.0); });
    assert_eq!(host_a.with_state_ref(|s| s.hits), 3);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 1);
    assert!(host_b.is_shared_stale());

    // 3. Panic recovery catches on_unmount panic, drops Tx, reports key context, and shows fallback.
    struct PanicS { show: bool, sibling_ran: bool }
    let spec = AppSpec::new("unmount-panic", (320.0, 200.0), || PanicS { show: true, sibling_ran: false }, |s: &PanicS, _| {
        col().size(320.0, 200.0)
            .child(el().key("sibling").size(40.0, 20.0).on_unmount(|s: &mut PanicS, _| s.sibling_ran = true))
            .children(s.show.then(|| {
                el().key("doomed").size(80.0, 40.0).on_unmount(|_: &mut PanicS, tx| {
                    tx.copy("unmount dropped");
                    panic!("unmount exploded");
                })
            }))
    });
    let mut prt = App::new(spec).recover_panics(true).headless_runtime((320.0, 200.0), Env::default());
    prt.frame(0.0);
    prt.update(|s, tx| { s.show = false; tx.instant(); });
    prt.frame(1.0 / 60.0);

    assert!(prt.find("rune-panic-fallback").is_some(), "panic fallback UI must mount");
    assert!(prt.copy_request.is_none(), "panicking on_unmount Tx::copy must be dropped");
    assert!(!prt.state.sibling_ran, "fallback replacement must not run sibling on_unmount");
    let report = prt.panic_report().expect("unmount panic report");
    assert_eq!(report.phase(), PanicPhase::Handler);
    assert_eq!(report.message(), "unmount exploded");
    assert_eq!(report.context(), Some("element=doomed"));
    assert_eq!(report.count(), 1);
}

#[test]
fn unmount_survives_same_id_remount_and_multi_commit_closure_refresh_before_delivery() {
    // 1. Multi-commit before delivery: updating closure in Commit 1 then removing in Commit 2
    //    before deliver_mounts runs must invoke Commit 1's latest closure, and disarming in
    //    Commit 1 before removal in Commit 2 must not fire a stale closure.
    struct MultiS { show: bool, attach: bool, version: usize, fired: Vec<usize> }
    let multi_view = |s: &MultiS, _: &mut Cx<MultiS>| {
        let ver = s.version;
        col().size(200.0, 100.0).children(s.show.then(|| {
            let mut item = el().key("item").size(80.0, 30.0);
            if s.attach {
                item = item.on_unmount(move |s: &mut MultiS, _| s.fired.push(ver));
            }
            item
        }))
    };
    let mut mrt = Runtime::new(
        MultiS { show: true, attach: true, version: 1, fired: Vec::new() },
        multi_view,
        (200.0, 100.0),
        Env::default(),
    );
    mrt.frame(0.0);
    assert!(mrt.state.fired.is_empty());

    // Two raw commits before the next frame: Commit 1 refreshes v1 -> v2; Commit 2 removes item.
    mrt.state.version = 2;
    mrt.commit(&Tx::default());
    mrt.state.show = false;
    mrt.commit(&Tx { commit: Commit::Instant, ..Tx::default() });
    assert!(mrt.state.fired.is_empty(), "raw commits defer delivery until frame");
    assert!(mrt.core().mounts_pending() && mrt.stale());

    mrt.frame(1.0 / 60.0);
    assert_eq!(mrt.state.fired, vec![2], "multi-commit before delivery must fire latest v2 closure");
    assert!(!mrt.core().mounts_pending() && !mrt.stale());

    // Remount with v3, disarm in Commit 1 while live, then remove in Commit 2 before frame.
    mrt.update(|s, tx| { s.show = true; s.attach = true; s.version = 3; tx.instant(); });
    mrt.frame(1.0 / 60.0);
    mrt.state.attach = false;
    mrt.commit(&Tx::default());
    mrt.state.show = false;
    mrt.commit(&Tx { commit: Commit::Instant, ..Tx::default() });
    mrt.frame(1.0 / 60.0);
    assert_eq!(mrt.state.fired, vec![2], "disarming in Commit 1 before Commit 2 removal fires nothing");

    // 2. Same-ID remount while deferred cleanup is still pending (both after MAX_MOUNT_ROUNDS cap
    //    and across raw commits before delivery) must preserve the earlier cleanup without loss.
    struct RemountS {
        shown: usize,
        reborn_ver: Option<usize>,
        log: Vec<(char, usize)>,
    }
    let remount_view = |s: &RemountS, _: &mut Cx<RemountS>| {
        let mut root = col().size(200.0, 200.0);
        for step in 0..s.shown {
            root = root.child(
                el().key(format!("u-{step}")).size(20.0, 20.0).on_unmount(move |s: &mut RemountS, tx| {
                    s.log.push(('c', step));
                    if step > 0 {
                        s.shown = s.shown.min(step - 1);
                        if step == 2 {
                            // Round 4 removes u-1 AND simultaneously leaves u-1's unmount deferred.
                            s.reborn_ver = None;
                        }
                        tx.instant();
                    }
                }),
            );
        }
        if let Some(ver) = s.reborn_ver {
            root = root.child(
                el().key("same-id").size(40.0, 20.0)
                    .on_mount(move |s: &mut RemountS, _| s.log.push(('+', ver)))
                    .on_unmount(move |s: &mut RemountS, _| s.log.push(('-', ver))),
            );
        }
        root
    };
    let mut rrt = Runtime::new(
        RemountS { shown: 6, reborn_ver: Some(1), log: Vec::new() },
        remount_view,
        (200.0, 200.0),
        Env::default(),
    );
    rrt.frame(0.0);
    assert_eq!(rrt.state.log, vec![('+', 1)]);

    // Cascade 5 -> 4 -> 3 -> 2 hits MAX_MOUNT_ROUNDS (4 rounds); round 4 unmounts same-id (v1)
    // and u-1, leaving their cleanups pending AND scheduling an automatic continuation wake!
    rrt.update(|s, tx| { s.shown = 5; tx.instant(); });
    rrt.frame(1.0 / 60.0);
    assert!(rrt.core().mounts_pending(), "deferred unmounts after cap stay pending");
    assert!(rrt.stale(), "pending deferred unmounts keep runtime stale");
    assert!(rrt.wake_deadline().is_some(), "hitting MAX_MOUNT_ROUNDS with pending unmounts schedules a wake");

    // Remount the EXACT SAME keyed element (same NodeId!) with v2 before Frame 2 runs.
    rrt.state.reborn_ver = Some(2);
    rrt.commit(&Tx { commit: Commit::Instant, ..Tx::default() });
    rrt.frame(1.0 / 60.0);
    assert!(rrt.state.log.contains(&('-', 1)), "same-ID remount must never overwrite pending v1 cleanup");
    assert!(rrt.state.log.contains(&('+', 2)), "remounted same-ID element fires v2 on_mount");
    let pos_u1 = rrt.state.log.iter().position(|&e| e == ('-', 1)).unwrap();
    let pos_m2 = rrt.state.log.iter().position(|&e| e == ('+', 2)).unwrap();
    assert!(pos_u1 < pos_m2, "deferred v1 unmount runs ahead of remounted v2 on_mount");

    // Unmounting v2 later fires ('-', 2), completing strict 1:1 pairing.
    rrt.update(|s, tx| { s.reborn_ver = None; tx.instant(); });
    rrt.frame(1.0 / 60.0);
    assert_eq!(
        rrt.state.log.iter().filter(|&&e| e == ('-', 1)).count(), 1,
        "v1 unmount fires exactly once"
    );
    assert_eq!(
        rrt.state.log.iter().filter(|&&e| e == ('-', 2)).count(), 1,
        "v2 unmount fires exactly once"
    );
    assert!(!rrt.core().mounts_pending() && !rrt.stale() && rrt.wake_deadline().is_none());
}

#[test]
fn paired_mount_unmount_created_at_round_cap_and_removed_before_mount_fires_neither() {
    #[derive(Default)]
    struct S { depth: usize, show_tail: bool, log: Vec<&'static str> }
    let view = |s: &S, _: &mut Cx<S>| {
        let mut root = col().size(200.0, 200.0);
        for step in 0..=s.depth.min(4) {
            root = root.child(
                el().key(format!("cap-{step}")).size(20.0, 20.0).on_mount(move |s: &mut S, _| {
                    if step < 4 { s.depth = s.depth.max(step + 1); }
                    if step == 3 { s.show_tail = true; }
                }),
            );
        }
        if s.show_tail {
            root = root.child(
                el().key("tail").size(20.0, 20.0)
                    .on_mount(|s: &mut S, _| s.log.push("+tail"))
                    .on_unmount(|s: &mut S, _| s.log.push("-tail")),
            );
        }
        root
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::default());
    // Frame 1 exhausts MAX_MOUNT_ROUNDS (steps 0..=3); round 4 mounts `tail` without firing its on_mount.
    rt.frame(0.0);
    assert!(rt.state.show_tail && rt.state.log.is_empty(), "tail on_mount deferred at round cap");
    assert!(rt.commit.unmount_armed_empty(), "tail on_unmount must stay unarmed until on_mount fires");

    // Removing `tail` before its deferred on_mount ever delivers must fire NEITHER on_mount NOR on_unmount.
    rt.state.show_tail = false;
    rt.commit(&Tx { commit: Commit::Instant, ..Tx::default() });
    assert!(!rt.commit.has_pending_unmounts(), "unmounted-before-mount node queues no on_unmount");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.is_empty(), "neither on_mount nor on_unmount may fire: {:?}", rt.state.log);
}