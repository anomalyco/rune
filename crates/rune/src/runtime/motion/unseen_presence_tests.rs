use super::*;
use crate::el::{ScrollSpec, col, el, row};
use crate::live::Live;

/// A 100 pt scroll over `rows` items of one dot each, plus an optional visible badge outside
/// the scroll so tests can remove one visible item while hundreds of rows sit off-screen.
struct ListState {
    rows: usize,
    show_badge: bool,
}

fn list_view(s: &ListState, _cx: &mut Cx<ListState>) -> El {
    let rows = (0..s.rows).map(|i| {
        col()
            .key(format!("r{i}"))
            .w_full()
            .h(40.0)
            .child(el().key(format!("d{i}")).size(10.0, 10.0).fill(Color::WHITE))
    });
    let mut root = col().w_full().h_full().child(
        col()
            .key("scroll")
            .w_full()
            .h(100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().key("content").children(rows)),
    );
    if s.show_badge {
        root = root.child(
            el()
                .key("badge")
                .size(20.0, 20.0)
                .fill(Color::WHITE)
                .transition(Transition::opacity().springs(rune_motion::SpringPair { enter: Spring::new(0.6, 0.0), exit: Spring::new(0.6, 0.0) })),
        );
    }
    root
}

#[test]
fn motion_frame_inspects_no_unseen_nodes_when_nothing_is_exiting() {
    let mut rt = Runtime::new(
        ListState { rows: 400, show_badge: true },
        list_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);

    // With hundreds of off-screen rows and nothing exiting, motion frames inspect zero nodes.
    let before = rt.motion.unseen_exit_checks;
    for _ in 0..10 {
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(
        rt.motion.unseen_exit_checks - before,
        0,
        "frames with nothing exiting must not inspect unseen rows"
    );

    // Removing one visible badge inspects only that one exiting node per frame, not the 400 rows.
    rt.update(|s, tx| {
        s.show_badge = false;
        tx.animated();
    });
    rt.frame(1.0 / 120.0);
    let badge_id = rt.tree.nodes.iter().find(|n| n.named("badge")).expect("badge is exiting").id;
    assert!(rt.is_exiting(badge_id));

    let before_exit_frame = rt.motion.unseen_exit_checks;
    rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.motion.unseen_exit_checks - before_exit_frame,
        1,
        "only the single exiting node is inspected, regardless of list length"
    );

    // Once the badge finishes exiting and unmounts, inspection drops back to zero.
    for _ in 0..180 {
        if !rt.scene.contains(badge_id) {
            break;
        }
        rt.frame(1.0 / 120.0);
    }
    assert!(!rt.scene.contains(badge_id), "visible exit still finishes");
    assert!(!rt.tree.nodes.iter().any(|n| n.id == badge_id), "finished exit is pruned from the tree");

    let after_done = rt.motion.unseen_exit_checks;
    for _ in 0..5 {
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.motion.unseen_exit_checks - after_done, 0);
}

#[test]
fn unseen_exit_under_hidden_group_ends_at_once_while_visible_exit_plays_on() {
    struct State {
        show_rows: bool,
        group_opacity: Live<f32>,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        let slow_exit = Transition::opacity().springs(rune_motion::SpringPair { enter: Spring::new(1.5, 0.0), exit: Spring::new(1.5, 0.0) });
        let mut group = col().key("group").size(100.0, 40.0).live_opacity(&s.group_opacity);
        if s.show_rows {
            group = group.child(
                col()
                    .key("hidden_row")
                    .size(80.0, 30.0)
                    .fill(Color::WHITE)
                    .transition(slow_exit)
                    .child(el().key("hidden_leaf").size(20.0, 10.0).fill(Color::WHITE)),
            );
        }
        let mut root = col().w_full().h_full().child(group);
        if s.show_rows {
            root = root.child(
                el()
                    .key("visible_row")
                    .size(80.0, 30.0)
                    .fill(Color::WHITE)
                    .transition(slow_exit),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { show_rows: true, group_opacity: Live::new(1.0) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);

    // Start both rows exiting in sight.
    rt.update(|s, tx| {
        s.show_rows = false;
        tx.animated();
    });
    rt.frame(1.0 / 120.0);

    let hidden_id = rt.tree.nodes.iter().find(|n| n.named("hidden_row")).expect("hidden_row exiting").id;
    let leaf_id = rt.tree.nodes.iter().find(|n| n.named("hidden_leaf")).expect("hidden_leaf still mounted").id;
    let visible_id = rt.tree.nodes.iter().find(|n| n.named("visible_row")).expect("visible_row exiting").id;
    assert!(rt.is_exiting(hidden_id));
    assert!(rt.is_exiting(visible_id));

    // Hide the group without a new commit: the next draw records inherited opacity 0 for the
    // exiting subtree, and the following motion frame ends the unseen exit at once.
    rt.state.group_opacity.set(0.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    assert!(!rt.scene.contains(hidden_id), "unseen exit unmounts from the scene");
    assert!(!rt.scene.contains(leaf_id), "unseen exit's child unmounts with it");
    assert!(!rt.tree.nodes.iter().any(|n| n.id == hidden_id || n.id == leaf_id), "unseen exit is pruned from the tree");
    assert!(rt.is_exiting(visible_id), "the visible exit keeps playing");

    // The visible exit still finishes on its own schedule.
    for _ in 0..300 {
        if !rt.scene.contains(visible_id) {
            break;
        }
        rt.frame(1.0 / 120.0);
    }
    assert!(!rt.scene.contains(visible_id), "visible exit finishes cleanly");
    assert!(!rt.tree.nodes.iter().any(|n| n.id == visible_id));
}

#[test]
fn exit_scrolled_out_of_clip_ends_at_once_and_unmounts() {
    struct State {
        show_first: bool,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        let slow_exit = Transition::opacity().springs(rune_motion::SpringPair { enter: Spring::new(1.5, 0.0), exit: Spring::new(1.5, 0.0) });
        let mut items = Vec::new();
        if s.show_first {
            items.push(
                col()
                    .key("leaving")
                    .w_full()
                    .h(40.0)
                    .fill(Color::WHITE)
                    .transition(slow_exit)
                    .child(el().key("leaving_child").size(10.0, 10.0).fill(Color::WHITE)),
            );
        }
        for i in 0..20 {
            items.push(col().key(format!("r{i}")).w_full().h(40.0).fill(Color::WHITE));
        }
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h(100.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().key("content").children(items)),
        )
    }

    let mut rt = Runtime::new(State { show_first: true }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);

    // Start the top row exiting while it is visible in the viewport.
    rt.update(|s, tx| {
        s.show_first = false;
        tx.animated();
    });
    rt.frame(1.0 / 120.0);

    let leaving_id = rt.tree.nodes.iter().find(|n| n.named("leaving")).expect("leaving row is exiting").id;
    let child_id = rt.tree.nodes.iter().find(|n| n.named("leaving_child")).expect("child stays mounted").id;
    assert!(rt.is_exiting(leaving_id));

    // Scroll the exiting row well above the 100 pt viewport clip.
    let scroll_id = rt.tree.nodes.iter().find(|n| n.named("scroll")).unwrap().id;
    rt.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 300.0;
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    assert!(!rt.scene.contains(leaving_id), "clipped-out exit ends and unmounts from the scene");
    assert!(!rt.scene.contains(child_id), "clipped-out exit's child unmounts with it");
    assert!(!rt.tree.nodes.iter().any(|n| n.id == leaving_id || n.id == child_id), "clipped-out exit is pruned from the tree");
}

#[test]
fn virtual_growth_row_under_zero_scale_ancestor_is_not_trapped_in_entering() {
    fn row_count(mounted: bool) -> usize {
        if mounted { 2 } else { 1 }
    }
    fn row_key(mounted: bool, i: usize) -> &'static str {
        match (mounted, i) {
            (true, 1) => "cmd",
            _ => "head",
        }
    }
    fn view(mounted: &bool, _: &mut Cx<bool>) -> El {
        let on = *mounted;
        let rows = col()
            .key("rows")
            .w_full()
            .growth(crate::el::GrowthSpec::default())
            .virtual_rows(
                row_count(on),
                30.0,
                move |s: &bool, i| row_key(*s, i).into(),
                move |s: &bool, i| match row_key(*s, i) {
                    "cmd" => el()
                        .w_full()
                        .h(30.0)
                        .fill(Color::WHITE)
                        .fold_glide(Spring::new(0.26, 0.0))
                        .transition(Transition::opacity()),
                    _ => el().w_full().h(40.0).fill(Color::WHITE),
                },
            );
        col()
            .w_full()
            .h_full()
            .scale(0.0)
            .child(col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(rows))
    }

    let mut rt = Runtime::new(false, view, (240.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // A 0-dt commit mounts `cmd` at `g.h == 0.0` (`rh == 0.0`); it waits one growth step.
    rt.update(|mounted, tx| {
        *mounted = true;
        tx.grow_visible_tail("rows");
    });
    rt.frame(0.0);
    assert!(
        rt.commit.virtuals.values().any(|v| v.entering.contains("cmd")),
        "0-dt mount waits in v.entering while g.h is still zero"
    );

    // As soon as `step_growth` advances `g.h > 1e-4`, `rh` stays `0.0` under `scale(0.0)`,
    // and `land_unseen_entrances` must drain `v.entering` and land its unseen entrance.
    rt.frame(1.0 / 120.0);
    assert!(
        rt.commit.virtuals.values().all(|v| v.entering.is_empty()),
        "virtual growth row under zero-scale ancestor must not stay trapped in v.entering"
    );
    rt.frame(0.0);
    let Some(cmd_node) = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("cmd")) else { panic!("cmd mounted") };
    let Some(pres) = rt.scene.presented(cmd_node.id) else { panic!("cmd presented") };
    let op = pres.opacity;
    assert!((op - 1.0).abs() < 1e-3, "unseen zero-scale entrance lands immediately once g.h advances, got {op}");
}

#[test]
fn hover_revealed_group_opacity_action_rides_widening_row_spring_while_invisible_marks_land() {
    struct State {
        wide: bool,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        let w = if s.wide { 400.0 } else { 200.0 };
        let row_el = row()
            .key("row")
            .w(w)
            .h(32.0)
            .justify_between()
            .fill(Color::WHITE)
            .hover_group()
            .child(el().key("name").size(60.0, 20.0).fill(Color::WHITE))
            .child(el().key("action").size(24.0, 20.0).fill(Color::WHITE).group_opacity(0.0, 1.0))
            .child(el().key("plain_hidden").absolute(w - 24.0, 0.0).size(24.0, 20.0).fill(Color::WHITE).opacity(0.0))
            .child(el().key("dead_group").absolute(w - 24.0, 0.0).size(24.0, 20.0).fill(Color::WHITE).group_opacity(0.0, 0.0));
        col().w_full().h_full().child(row_el)
    }

    let elem = |rt: &Runtime<State>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("element present")
    };
    let node_id = |rt: &Runtime<State>, key: &str| {
        rt.tree.nodes.iter().find(|n| n.named(key)).expect("node present").id
    };

    let mut rt = Runtime::new(State { wide: false }, view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    assert!(elem(&rt, "action").opacity < 1.0 / 512.0, "action rests hidden before hover");
    assert!((elem(&rt, "row").rect[2] - 200.0).abs() < 0.01);
    assert!((elem(&rt, "action").rect[0] - 176.0).abs() < 0.01);

    rt.update(|s, tx| {
        s.wide = true;
        tx.animated();
    });

    let mut revealed_mid_spring = false;
    for f in 1..=300 {
        if f == 3 {
            rt.pointer_move(50.0, 16.0);
        }
        rt.frame(1.0 / 120.0);
        let r = elem(&rt, "row");
        let a = elem(&rt, "action");
        let row_right = r.rect[0] + r.rect[2];
        let action_right = a.rect[0] + a.rect[2];
        assert!(
            action_right <= row_right + 0.5,
            "frame {f}: hover-revealable action right edge {action_right} jumped past row right edge {row_right}"
        );
        if f == 1 {
            assert!(r.rect[2] < 350.0, "row is still springing on frame 1: {}", r.rect[2]);
            assert!(a.rect[0] < 350.0, "action did not snap ahead to final destination on frame 1: {}", a.rect[0]);
            assert!(
                rt.scene.store().is_animating(node_id(&rt, "action"), prop::FRAME),
                "action layout springs alongside its widening row"
            );
            let plain_id = node_id(&rt, "plain_hidden");
            assert!(
                !rt.scene.store().is_animating(plain_id, prop::FRAME),
                "plain opacity(0.0) mark still lands its layout immediately"
            );
            assert!((elem(&rt, "plain_hidden").rect[0] - 376.0).abs() < 0.5);
            let dead_id = node_id(&rt, "dead_group");
            assert!(
                !rt.scene.store().is_animating(dead_id, prop::FRAME),
                "group_opacity(0.0, 0.0) mark still lands its layout immediately"
            );
            assert!((elem(&rt, "dead_group").rect[0] - 376.0).abs() < 0.5);
        }
        if f == 3 {
            assert!(r.rect[2] < 390.0, "row is still mid-spring when pointer arrives: {}", r.rect[2]);
            assert!(a.opacity > 0.5, "action reveals on frame 3 hover while row still springs: {}", a.opacity);
            assert!(
                (action_right - row_right).abs() <= 0.5,
                "revealed action stays aligned with row right edge mid-spring: action={action_right}, row={row_right}"
            );
            revealed_mid_spring = true;
        }
        if f > 3 && !rt.animating {
            break;
        }
    }
    assert!(revealed_mid_spring, "pointer revealed the action mid-spring");
    assert!(!rt.animating, "widening row settles cleanly");
    assert!((elem(&rt, "row").rect[2] - 400.0).abs() < 0.5);
    assert!((elem(&rt, "action").rect[0] + elem(&rt, "action").rect[2] - 400.0).abs() < 0.5);
    assert!(elem(&rt, "action").opacity > 0.5);
}

#[test]
fn hover_revealed_group_opacity_off_viewport_or_zero_clipped_still_lands_unseen() {
    struct State {
        wide: bool,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        let w = if s.wide { 400.0 } else { 200.0 };
        let make_row = |k: &str, act: &str| {
            row()
                .key(k)
                .w(w)
                .h(40.0)
                .justify_between()
                .fill(Color::WHITE)
                .hover_group()
                .child(el().key(format!("{k}_name")).size(60.0, 20.0).fill(Color::WHITE))
                .child(el().key(act).size(24.0, 20.0).fill(Color::WHITE).group_opacity(0.0, 1.0))
        };
        let scroll = col()
            .key("scroll")
            .w_full()
            .h(100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().key("content").children((0..12).map(|i| make_row(&format!("r{i}"), &format!("a{i}")))));
        let zero_clip = col()
            .key("zero_clip")
            .w(500.0)
            .h(0.0)
            .clip_soft(0.0)
            .child(make_row("r_zero", "a_zero").absolute(0.0, 0.0));
        col()
            .w_full()
            .h_full()
            .child(scroll)
            .child(zero_clip)
            .child(make_row("r_offwin", "a_offwin").absolute(0.0, 300.0))
    }

    let mut rt = Runtime::new(State { wide: false }, view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);

    rt.update(|s, tx| {
        s.wide = true;
        tx.animated();
    });
    rt.frame(1.0 / 120.0);

    let id_of = |key: &str| rt.tree.nodes.iter().find(|n| n.named(key)).expect("node present").id;

    let in_view_id = id_of("a0");
    assert!(
        rt.scene.store().is_animating(in_view_id, prop::FRAME),
        "in-view hover-revealable action springs with its row"
    );

    for (key, label) in [
        ("a10", "scrolled out of clip"),
        ("a_zero", "under zero-area clip"),
        ("a_offwin", "outside window"),
    ] {
        let id = id_of(key);
        assert!(
            !rt.scene.store().is_animating(id, prop::FRAME),
            "{label}: hover-revealable action still lands immediately as unseen"
        );
        let x = rt.scene.get(id, prop::FRAME).expect("frame present").x;
        assert!((x - 376.0).abs() < 0.01, "{label}: expected landed x = 376.0, got {x}");
    }
}

#[test]
fn held_fold_closes_only_the_visible_window_of_400_virtual_rows() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let rows = col().key("rows").w_full().whole_rows().growth(crate::GrowthSpec::default())
            .virtual_rows(400, 36.0, |_: &bool, i| format!("title-{i}").into(),
                |_: &bool, _| el().w_full().h(36.0).fill(Color::WHITE))
            .virtual_overscan(0.5, 0.25);
        let body = col().key("body").w_full().child(rows);
        let group = col().key("group").w_full().fold_glide(Spring::new(0.2, 0.0))
            .child(el().key("header").w_full().h(28.0).sticky_top(0.0).fill(Color::WHITE))
            .child(if *open { body } else { body.h(0.0) });
        col().key("vp").size(420.0, 640.0).scroll(ScrollSpec::stick_bottom())
            .child(col().key("stack").w_full().growth(crate::GrowthSpec::default())
                .child(el().key("history").w_full().h(2100.0))
                .child(group)
                .child(el().key("tail").w_full().h(240.0)))
    }
    let mut rt = Runtime::new(true, view, (420.0, 640.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 2617.0));
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    rt.update(|open, tx| { *open = false; tx.keep_on_screen("header"); });
    let mut sweeping = 0;
    for frame in 0..90 {
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        let rect = |key| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        let header = rect("header");
        let height = rect("group")[3];
        assert!(height <= 641.0, "frame {frame}: springing hidden tail, h={height}");
        if height > 100.0 {
            sweeping += 1;
            let shown = els.iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("title-"))
                && e.visible[3] > 1.0 && e.visible[1] + e.visible[3] > header[1] + 28.0).count();
            assert!(shown > 0, "frame {frame}: blank fold, h={height}, header={header:?}");
        }
    }
    assert!(sweeping >= 5);
}

#[test]
fn quiet_refresh_keeps_the_opacity_and_dropped_group_rest_curves() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let action = el().key("action").size(48.0, 20.0).fill(Color::WHITE)
            .opacity_motion(Spring::new(0.32, 0.0));
        col().child(if *open { action } else { action.opacity(0.4).group_opacity(0.2, 1.0) })
    }
    let run = |refresh| {
        let mut rt = Runtime::new(false, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, _| *s = true);
        (0..80).map(|i| {
            if refresh && i == 8 { rt.update(|_, tx| tx.instant()); }
            rt.frame(1.0 / 120.0);
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some("action")).unwrap().opacity
        }).collect::<Vec<_>>()
    };
    let reference = run(false);
    assert!(reference[8] > 0.1 && reference[8] < 0.95);
    assert_eq!(run(true), reference);
}

#[test]
fn quiet_refresh_preserves_closing_space_and_exit_never_regains_its_height() {
    fn view(pending: &bool, _: &mut Cx<bool>) -> El {
        let mut stack = col().w_full().growth(crate::GrowthSpec::default());
        if *pending {
            stack = stack.child(el().key("pending").size(100.0, 24.0).fill(Color::WHITE)
                .fold_glide(Spring::new(0.12, 0.0))
                .transition(crate::Transition::opacity())
                .transition_motion(Spring::NONE, Spring::new(0.8, 0.0)));
        }
        stack.child(el().key("after").size(100.0, 24.0).fill(Color::WHITE))
    }
    let run = |refresh| {
        let mut rt = Runtime::new(true, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, _| *s = false);
        let mut prev = 24.0;
        let mut positions = Vec::new();
        for i in 0..80 {
            if refresh && i == 4 { rt.update(|_, tx| tx.instant()); }
            rt.frame(1.0 / 120.0);
            let els = rt.elements();
            let h = els.iter().find(|e| e.key.as_deref() == Some("pending")).map_or(0.0, |e| e.visible[3]);
            assert!(h <= prev + 0.01, "frame {i}: exit reopened {prev} -> {h}");
            prev = h;
            positions.push(els.iter().find(|e| e.key.as_deref() == Some("after")).unwrap().rect[1]);
        }
        positions
    };
    let reference = run(false);
    assert!(reference[4] > 0.0 && reference[4] < 24.0);
    assert_eq!(run(true), reference);
}

#[test]
fn unseen_before_and_after_short_circuits_instant_tab_swap_and_preserves_animated_unseen_entrances() {
    struct TabList {
        tab: u8,
        show_extra: bool,
        show_instant_enter: bool,
    }

    fn view(s: &TabList, _: &mut Cx<TabList>) -> El {
        let mut items = col().key(format!("content-{}", s.tab)).w_full();
        for i in 0..40 {
            items = items.child(
                el().key(format!("t{}-r{i}", s.tab))
                    .w_full()
                    .h(40.0)
                    .fill(Color::WHITE),
            );
        }
        if s.show_extra {
            items = items.child(
                el().key("off-animated")
                    .w_full()
                    .h(40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity()),
            );
        }
        if s.show_instant_enter {
            items = items.child(
                el().key("off-instant-enter")
                    .w_full()
                    .h(40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .enter_in_instant(),
            );
        }
        let mut root = col().w_full().h_full().child(
            col().key("scroll")
                .w_full()
                .h(100.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(items),
        );
        if s.show_extra {
            root = root.child(
                el().key("on-animated")
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity()),
            );
        }
        if s.show_instant_enter {
            root = root.child(
                el().key("on-instant-enter")
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .enter_in_instant(),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        TabList { tab: 0, show_extra: false, show_instant_enter: false },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Instant tab swap skips the unseen clip sweep in O(1) while mounting every row Present.
    let sweeps_before_swap = rt.commit.unseen_sweep_runs();
    rt.update(|s, tx| {
        s.tab = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.unseen_sweep_runs(),
        sweeps_before_swap,
        "instant tab swap with no instant-animated nodes must short-circuit unseen_before_and_after",
    );
    let t1_r0 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("t1-r0")).unwrap().id;
    let t1_r39 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("t1-r39")).unwrap().id;
    assert_eq!(rt.scene.phase(t1_r0), Some(PresencePhase::Present));
    assert_eq!(rt.scene.phase(t1_r39), Some(PresencePhase::Present));

    // Settle swap back also skips the unseen clip sweep in O(1).
    rt.update(|s, tx| {
        s.tab = 0;
        tx.settle();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.unseen_sweep_runs(),
        sweeps_before_swap,
        "settle tab swap must also short-circuit unseen_before_and_after",
    );

    // 2. Animated commit runs the full sweep: visible item enters, off-screen item lands Present.
    rt.update(|s, tx| {
        s.show_extra = true;
        tx.animated();
    });
    rt.frame(1.0 / 120.0);
    assert!(
        rt.commit.unseen_sweep_runs() > sweeps_before_swap,
        "animated commit with newly mounting nodes must run unseen_before_and_after",
    );
    let on_anim = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("on-animated")).unwrap().id;
    let off_anim = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("off-animated")).unwrap().id;
    assert_eq!(rt.scene.phase(on_anim), Some(PresencePhase::Entering));
    assert_eq!(rt.scene.phase(off_anim), Some(PresencePhase::Present));

    // 3. Instant commit containing an enter_in_instant node still runs the sweep so off-screen
    //    enter_in_instant lands Present while on-screen enter_in_instant plays Entering.
    let sweeps_before_inst_enter = rt.commit.unseen_sweep_runs();
    rt.update(|s, tx| {
        s.show_instant_enter = true;
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    assert!(
        rt.commit.unseen_sweep_runs() > sweeps_before_inst_enter,
        "instant commit with enter_in_instant must run unseen_before_and_after",
    );
    let on_ie = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("on-instant-enter")).unwrap().id;
    let off_ie = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("off-instant-enter")).unwrap().id;
    assert_eq!(rt.scene.phase(on_ie), Some(PresencePhase::Entering));
    assert_eq!(rt.scene.phase(off_ie), Some(PresencePhase::Present));
}

#[test]
fn fold_limit_is_unbounded_for_pinned_stick_bottom_and_tolerates_one_pixel_snap_rounding() {
    struct State {
        stick_bottom: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spec = if s.stick_bottom {
            ScrollSpec::stick_bottom()
        } else {
            ScrollSpec::default()
        };
        let stack = col()
            .key("stack")
            .w_full()
            .growth(crate::GrowthSpec::default())
            .child(el().key("spacer").w_full().h(300.0).fill(Color::WHITE))
            .child(
                el().key("fold")
                    .w_full()
                    .h(80.0)
                    .fill(Color::WHITE)
                    .fold_glide(Spring::new(0.20, 0.0)),
            );
        col().key("vp").size(200.0, 280.40625).scroll(spec).child(stack)
    }

    // 1. Pinned stick_bottom scrollport with zero slack returns f32::INFINITY when !held so
    //    shutting/reversing a pinned fold never cuts g.h at dt = 0.
    let mut rt_pinned = Runtime::new(
        State { stick_bottom: true },
        view,
        (200.0, 300.0),
        Env::new(true, 1.98),
    );
    rt_pinned.frame(0.0);
    let fold_idx = rt_pinned.tree.nodes.iter().position(|n| n.key.as_deref() == Some("fold")).unwrap();
    let fold_id = rt_pinned.tree.nodes[fold_idx].id;
    let mut finder = paint_tracks::Finder::default();
    let lim_pinned = rt_pinned.core().fold_limit(fold_id, fold_idx, false, &mut finder);
    assert!(
        lim_pinned.is_infinite(),
        "pinned stick_bottom fold must return INFINITY when !held, got {lim_pinned}"
    );

    // 2. Non-pinned scrollport: sub-1px negative room (clip rounding) clamps to 0.0 (limit == h),
    //    while truly offscreen rows (> 1 device px past clip bottom) still receive a finite cut < h.
    let mut rt_plain = Runtime::new(
        State { stick_bottom: false },
        view,
        (200.0, 300.0),
        Env::new(true, 2.0),
    );
    rt_plain.frame(0.0);
    let idx = rt_plain.tree.nodes.iter().position(|n| n.key.as_deref() == Some("fold")).unwrap();
    let id = rt_plain.tree.nodes[idx].id;
    let vp_clip_bottom = rt_plain.core().screen_clip_of_parent(rt_plain.tree.nodes[idx].parent())[3]
        / rt_plain.core().env.scale;
    // Place row flush + 0.25 pt (0.5 device px at 2x) past clip bottom: tolerated -> limit == h.
    rt_plain.core_mut().paint.drawn[idx] = [0.0, vp_clip_bottom - 79.75, 200.0, 80.0];
    let mut finder_snap = paint_tracks::Finder::default();
    let lim_snap = rt_plain.core().fold_limit(id, idx, false, &mut finder_snap);
    assert!(
        (lim_snap - 80.0).abs() <= 1e-4,
        "sub-1px clip rounding must not cut g.h, got {lim_snap}"
    );
    // Place row 10 pt (20 device px at 2x) past clip bottom: truly offscreen -> cut to 70 pt.
    rt_plain.core_mut().paint.drawn[idx] = [0.0, vp_clip_bottom - 70.0, 200.0, 80.0];
    let mut finder_cut = paint_tracks::Finder::default();
    let lim_cut = rt_plain.core().fold_limit(id, idx, false, &mut finder_cut);
    assert!(
        (lim_cut - 70.0).abs() <= 1e-4,
        "truly offscreen row must cut to 70.0, got {lim_cut}"
    );
}

#[test]
fn unseen_before_and_after_skips_4000_resting_clean_apply_nodes_and_preserves_offscreen_initial_mount() {
    struct State {
        extra_offscreen: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut content = col().key("content").w_full().child(crate::memo(
            "settled-4000",
            0u32,
            || {
                col().key("bulk").w_full().children((0..2000).map(|i| {
                    col()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(20.0)
                        .child(el().key(format!("d{i}")).size(10.0, 10.0).fill(Color::WHITE))
                }))
            },
        ));
        if s.extra_offscreen {
            content = content.child(
                el().key("new-offscreen")
                    .w_full()
                    .h(40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity().springs(rune_motion::SpringPair {
                        enter: Spring::new(0.6, 0.0),
                        exit: Spring::new(0.6, 0.0),
                    })),
            );
        }
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .h(120.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(content),
            )
            .child(
                el().key("ticker")
                    .size(12.0, 12.0)
                    .fill(if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK }),
            )
    }

    let mut rt = Runtime::new(
        State { extra_offscreen: false, tick: 0 },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.tree.nodes.len() >= 4_000, "expected >= 4000 resting nodes, got {}", rt.tree.nodes.len());

    let sweeps_before = rt.commit.unseen_sweep_runs();
    let visited_before = rt.commit.unseen_visited_nodes();
    let finder_builds_before = rt.commit.old_finder_map_builds();
    let finder_indexed_before = rt.commit.old_finder_indexed_nodes();
    rt.update(|s, _| {
        s.extra_offscreen = true;
        s.tick += 1;
    });
    rt.frame(1.0 / 120.0);

    assert_eq!(
        rt.commit.unseen_sweep_runs(),
        sweeps_before + 1,
        "mounting a new offscreen animated node must run unseen_before_and_after"
    );
    let visited_delta = rt.commit.unseen_visited_nodes() - visited_before;
    assert!(
        visited_delta <= 64,
        "4,000 resting CleanApplySpan nodes must be skipped in O(1), visited {visited_delta}"
    );
    assert!(
        rt.commit.old_finder_map_builds() - finder_builds_before <= 1,
        "at most one shared partial Finder::map build per commit across unseen + apply"
    );
    let finder_indexed_delta = rt.commit.old_finder_indexed_nodes() - finder_indexed_before;
    assert!(
        finder_indexed_delta <= 16,
        "Finder::find_skipping must skip all 4,000 resting CleanApplySpan nodes, indexed {finder_indexed_delta}"
    );
    let new_id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("new-offscreen"))
        .unwrap()
        .id;
    assert_eq!(
        rt.scene.phase(new_id),
        Some(PresencePhase::Present),
        "newly mounted offscreen node must still land via Mount::Initial"
    );

    // A subsequent in-place animated commit (!mounts) must also stay O(dirty_spine) across all
    // passes without scanning the 4,000 resting CleanApplySpan nodes.
    let visited_before_tick = rt.commit.unseen_visited_nodes();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 120.0);
    let tick_delta = rt.commit.unseen_visited_nodes() - visited_before_tick;
    assert!(
        tick_delta <= 64,
        "in-place commit over 4,000 resting CleanApplySpan nodes must stay O(1), visited {tick_delta}"
    );
}
#[test]
fn unskipped_clean_apply_span_under_unseen_parent_resolves_exact_old_indices_with_partial_finder() {
    struct State {
        reveal_parent: bool,
        mount_extra: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full();
        // Mount a brand-new sibling BEFORE the unskipped CleanApplySpan so `Finder::find_skipping`
        // builds its partial map (omitting `CleanApplySpan` old ranges) before the sweep enters the
        // unskipped span under the previously unseen parent.
        if s.mount_extra {
            root = root.child(el().key("new-before").size(10.0, 10.0).fill(Color::WHITE));
        }
        // Place `hidden-parent` offscreen and unclipped so `after[hidden-parent]` stays false and
        // its inherited clip stays non-empty, keeping `clean-inner` unskipped once revealed.
        root.child(
            col()
                .key("hidden-parent")
                .absolute(0.0, 300.0)
                .w(120.0)
                .h(80.0)
                .opacity(if s.reveal_parent { 1.0 } else { 0.0 })
                .child(crate::memo("clean-inner", 0u32, || {
                    col()
                        .key("inner-box")
                        .w(100.0)
                        .h(60.0)
                        .child(el().key("inner-leaf").size(40.0, 40.0).fill(Color::WHITE))
                })),
        )
    }

    let mut rt = Runtime::new(
        State { reveal_parent: false, mount_extra: false },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);

    // Record `inner-leaf`'s old index while `hidden-parent` had opacity 0 (unseen before).
    let leaf_old_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("inner-leaf")).unwrap();
    let leaf_id = rt.tree.nodes[leaf_old_idx].id;

    // Reveal `hidden-parent` AND mount `new-before` on the same commit:
    // - `clean-inner` is a `CleanApplySpan`, and `hidden-parent` is unseen before and after,
    //   opaque, and unclipped, so `unseen_before_and_after` must walk inside `clean-inner`.
    // - `new-before` triggers `Finder::find_skipping`'s partial map (skipping `clean-inner`).
    // - Walking `inner-leaf` must resolve `olds[i] == Some(leaf_old_idx)` via span arithmetic,
    //   NOT misclassify `inner-leaf` as newly mounted (`None`).
    rt.update(|s, _| {
        s.reveal_parent = true;
        s.mount_extra = true;
    });
    rt.frame(1.0 / 120.0);

    let leaf_new_idx = rt.tree.nodes.iter().position(|n| n.id == leaf_id).expect("inner-leaf stayed mounted");
    assert_eq!(
        rt.scene.phase(leaf_id),
        Some(PresencePhase::Present),
        "existing inner-leaf inside unskipped CleanApplySpan must remain Present"
    );
    assert_eq!(
        rt.core().commit.unseen_last_old_at(leaf_new_idx),
        Some(leaf_old_idx),
        "unskipped CleanApplySpan interior node must resolve its exact old index even after partial Finder build"
    );
}

#[test]
fn clean_apply_span_skips_under_hidden_empty_clip_and_visible_parent() {
    fn bulk(tag: &'static str) -> El {
        crate::memo(tag, 0u32, move || {
            col().key(tag).absolute(0.0, 0.0).children(
                (0..200).map(|i| el().key(format!("r{i}")).size(10.0, 10.0).fill(Color::WHITE)),
            )
        })
    }
    struct S { reveal: bool, tick: u32, with_above: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let flip = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        let mut root = col().w_full().h_full()
            .child(el().key("anchor").size(20.0, 20.0).fill(Color::WHITE))
            .child(col().key("zc").absolute(0.0, 300.0).w(100.0).h(40.0).clip_soft(0.0).child(bulk("zc-b")))
            .child(el().key("pad").size(1.0, 1.0).fill(Color::WHITE))
            .child(col().key("hid").w(100.0).h(40.0).opacity(0.0).fill(flip).child(bulk("hid-b")))
            .child(col().key("rev").w(100.0).h(40.0).opacity(if s.reveal { 1.0 } else { 0.0 }).child(bulk("rev-b")));
        if s.with_above {
            root = root.child(el().key("tip").size(20.0, 20.0).fill(Color::WHITE).above("anchor", 4.0));
        }
        root
    }
    let mut rt = Runtime::new(S { reveal: false, tick: 0, with_above: false }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    let (s0, v0) = (rt.commit.unseen_sweep_runs(), rt.commit.unseen_visited_nodes());
    rt.update(|s, _| { s.reveal = true; s.tick += 1; });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.commit.unseen_sweep_runs(), s0 + 1, "sweep must run on animated commit");
    let skipped = rt.commit.unseen_visited_nodes() - v0;
    assert!(skipped <= 128, "empty-clip, hidden, and newly-visible spans must skip: visited {skipped}");

    rt.update(|s, _| { s.with_above = true; s.tick += 1; });
    rt.frame(1.0 / 120.0);
    let (s1, v1) = (rt.commit.unseen_sweep_runs(), rt.commit.unseen_visited_nodes());
    rt.update(|s, _| { s.tick += 1; });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.commit.unseen_sweep_runs(), s1 + 1, "sweep must run with above overlay");
    let walked = rt.commit.unseen_visited_nodes() - v1;
    assert!(walked >= 200, "empty-clip span must be walked when tree has above overlay: visited {walked}");
}
#[test]
fn lazy_unseen_matches_eager_and_skips_resting_and_pure_relayout_commits() {
    struct State {
        show_extra: bool,
        hits: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut inner = col()
            .key("inner-content")
            .w_full()
            .on_press(|st: &mut State| st.hits = st.hits.wrapping_add(1));
        for i in 0..24usize {
            let tag = i + 10;
            inner = inner.child(
                col()
                    .key(format!("ir{i}"))
                    .w_full()
                    .h(30.0)
                    .on_press(move |st: &mut State| st.hits = st.hits.wrapping_add(tag))
                    .child(
                        el().key(format!("id{i}"))
                            .size(12.0, 12.0)
                            .fill(Color::WHITE)
                            .on_press(move |st: &mut State| st.hits = st.hits.wrapping_add(tag + 100)),
                    ),
            );
        }
        if s.show_extra {
            inner = inner.child(
                el().key("off-new")
                    .w_full()
                    .h(30.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity()),
            );
        }
        let mut outer = col()
            .key("outer-content")
            .w_full()
            .child(
                col()
                    .key("inner-scroll")
                    .w_full()
                    .h(80.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(inner),
            )
            .child(
                el().key("hover-group")
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .group_opacity(0.0, 1.0),
            )
            .child(
                el().key("dead-group")
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .group_opacity(0.0, 0.0),
            )
            .child(
                col()
                    .key("hidden-box")
                    .size(20.0, 20.0)
                    .opacity(0.0)
                    .child(el().key("hidden-leaf").size(10.0, 10.0).fill(Color::WHITE)),
            )
            .child(
                col()
                    .key("zero-clip")
                    .absolute(0.0, 400.0)
                    .w(40.0)
                    .h(40.0)
                    .clip_soft(0.0)
                    .child(el().key("zero-clip-leaf").size(10.0, 10.0).fill(Color::WHITE)),
            );
        for i in 0..16usize {
            let tag = i + 500;
            outer = outer.child(
                el().key(format!("or{i}"))
                    .w_full()
                    .h(35.0)
                    .fill(Color::WHITE)
                    .on_press(move |st: &mut State| st.hits = st.hits.wrapping_add(tag)),
            );
        }
        let mut root = col().w_full().h_full().child(
            col()
                .key("outer-scroll")
                .w_full()
                .h(140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(outer),
        );
        if s.show_extra {
            root = root.child(
                el().key("on-new")
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity()),
            );
        }
        root
    }

    // 1. `stack-same`-style 0-query commit (skip.is_empty(), all nodes resting) and pure Relayout.
    let mut idle = Runtime::new(
        State { show_extra: false, hits: 0 },
        |_, _| {
            let tap = |k: usize| move |st: &mut State| st.hits = st.hits.wrapping_add(k);
            let mut content = col().key("content").w_full().on_press(tap(2));
            for i in 0..32usize {
                content = content.child(
                    el().key(format!("r{i}"))
                        .w_full()
                        .h(30.0)
                        .fill(Color::WHITE)
                        .on_press(tap(i + 10)),
                );
            }
            col().w_full().h_full().on_press(tap(1)).child(
                col()
                    .key("scroll")
                    .w_full()
                    .h(100.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .on_press(tap(3))
                    .child(content),
            )
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    idle.frame(0.0);
    idle.frame(1.0 / 60.0);
    let (c0, s0, v0) = (
        idle.stats.commits,
        idle.commit.unseen_sweep_runs(),
        idle.commit.unseen_visited_nodes(),
    );
    idle.update(|_, tx| tx.animated());
    idle.frame(1.0 / 60.0);
    assert_eq!(idle.stats.commits, c0 + 1);
    assert_eq!(idle.core().commit.memo_reuse.last_skip_spans_len, 0);
    assert_eq!(
        (idle.commit.unseen_sweep_runs(), idle.commit.unseen_visited_nodes()),
        (s0, v0),
        "all-resting animated commit with empty skip spans must do zero lazy unseen work",
    );

    let r0 = idle.stats.relayouts;
    idle.set_viewport((320.0, 200.0), 1.0);
    idle.frame(1.0 / 60.0);
    assert_eq!(idle.stats.relayouts, r0 + 1);
    assert_eq!(
        (idle.commit.unseen_sweep_runs(), idle.commit.unseen_visited_nodes()),
        (s0, v0),
        "pure static Relayout must skip unseen evaluation entirely",
    );

    // 2. Direct Lazy vs Eager bit-identical parity at offset 0 and after scrolling.
    let assert_parity = |rt: &Runtime<State>| {
        let core = rt.core();
        let nodes = &core.tree.nodes;
        let geom = core.tree.geom(&core.commit.layout);
        let mut eager_sc = UnseenScratch::default();
        let mut eager_f = paint_tracks::Finder::default();
        let eager = core.unseen_before_and_after(
            nodes, geom, geom, &[], true, false, false, true, &mut eager_sc, &mut eager_f,
        );
        assert_eq!(eager.len(), nodes.len());
        let mut zf = paint_tracks::Finder::default();
        let zero = core.unseen_state(
            nodes, geom, geom, &[], true, false, false, true, false, true, false,
            UnseenScratch::default(), &mut zf,
        );
        assert!(zero.is_lazy());
        let zsc = zero.into_scratch();
        assert_eq!((zsc.sweep_runs, zsc.visited_nodes), (0, 0));
        for i in 0..nodes.len() {
            let mut f = paint_tracks::Finder::default();
            let mut st = core.unseen_state(
                nodes, geom, geom, &[], true, false, false, true, false, true, false,
                UnseenScratch::default(), &mut f,
            );
            let got = core.is_unseen_at(&mut st, nodes, geom, geom, &[], &mut f, i, Some(i));
            assert!(st.is_lazy(), "single query at {i} must stay lazy");
            assert_eq!(got, eager[i], "lazy/eager mismatch at {i} ({:?})", nodes[i].key);
        }
        let mut sf = paint_tracks::Finder::default();
        let mut shared = core.unseen_state(
            nodes, geom, geom, &[], true, false, false, true, false, true, false,
            UnseenScratch::default(), &mut sf,
        );
        for i in 0..nodes.len() {
            let got = core.is_unseen_at(&mut shared, nodes, geom, geom, &[], &mut sf, i, Some(i));
            assert_eq!(got, eager[i], "shared lazy/eager mismatch at {i}");
        }
        assert!(!shared.is_lazy(), "full-tree lazy queries must promote to Eager");
        assert_eq!(shared.into_scratch().sweep_runs, 1);
    };

    let mut rt = Runtime::new(
        State { show_extra: false, hits: 0 },
        view,
        (300.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_parity(&rt);

    rt.wheel(40.0, 40.0, -60.0);
    rt.frame(1.0 / 60.0);
    assert_parity(&rt);

    // 3. End-to-end animated mount: visible enters, offscreen inside nested scroll lands Present.
    let sweeps_before = rt.commit.unseen_sweep_runs();
    rt.update(|s, tx| {
        s.show_extra = true;
        tx.animated();
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.commit.unseen_sweep_runs(), sweeps_before + 1);
    let on_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("on-new")).unwrap().id;
    let off_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("off-new")).unwrap().id;
    assert_eq!(rt.scene.phase(on_id), Some(PresencePhase::Entering));
    assert_eq!(rt.scene.phase(off_id), Some(PresencePhase::Present));

    // 4. Coalesced `span_closed` prefix jump skips clean sibling subtrees before a dirty sibling.
    let mut coal = Runtime::new(
        (),
        |_, _| {
            let bulk = |tag: &'static str| {
                col().key(tag).children(
                    (0..200).map(|i| el().key(format!("k{i}")).size(4.0, 4.0).fill(Color::WHITE)),
                )
            };
            col()
                .w_full()
                .h_full()
                .child(bulk("s1"))
                .child(bulk("s2"))
                .child(
                    col()
                        .key("s3")
                        .absolute(0.0, 0.0)
                        .child(el().key("s3p").size(4.0, 4.0).fill(Color::WHITE))
                        .child(el().key("dirty").size(4.0, 4.0).fill(Color::WHITE)),
                )
                .child(el().key("off").absolute(0.0, 400.0).size(10.0, 10.0).fill(Color::WHITE))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    coal.frame(0.0);
    coal.frame(1.0 / 60.0);
    let ccore = coal.core();
    let cnodes = &ccore.tree.nodes;
    let cgeom = ccore.tree.geom(&ccore.commit.layout);
    let s1_idx = cnodes.iter().position(|n| n.key.as_deref() == Some("s1")).unwrap();
    let dirty_idx = cnodes.iter().position(|n| n.key.as_deref() == Some("dirty")).unwrap();
    let off_idx = cnodes.iter().position(|n| n.key.as_deref() == Some("off")).unwrap();
    let coalesced = [crate::runtime::commit::memo_reuse::CleanApplySpan {
        new_start: s1_idx,
        old_start: s1_idx,
        len: dirty_idx - s1_idx,
    }];
    let (mut csc, mut cf) = (UnseenScratch::default(), paint_tracks::Finder::default());
    let jumped = ccore.unseen_before_and_after(
        cnodes, cgeom, cgeom, &coalesced, true, false, false, true, &mut csc, &mut cf,
    );
    let (mut esc, mut ef) = (UnseenScratch::default(), paint_tracks::Finder::default());
    let full = ccore.unseen_before_and_after(
        cnodes, cgeom, cgeom, &[], true, false, false, true, &mut esc, &mut ef,
    );
    assert_eq!(csc.sweep_runs, 1);
    assert_eq!(jumped[dirty_idx], full[dirty_idx]);
    assert_eq!(jumped[off_idx], full[off_idx]);
    assert!(!jumped[dirty_idx] && jumped[off_idx]);
    assert!(
        csc.visited_nodes <= 128,
        "coalesced clean sibling subtrees before dirty sibling must be jumped: visited {}",
        csc.visited_nodes,
    );
    // Lazy mode also activates when `skip` is non-empty, stays lazy on sparse queries, and matches Eager.
    let mut lf = paint_tracks::Finder::default();
    let mut lst = ccore.unseen_state(
        cnodes, cgeom, cgeom, &coalesced, true, false, false, true, false, true, false,
        UnseenScratch::default(), &mut lf,
    );
    assert!(lst.is_lazy());
    assert_eq!(ccore.is_unseen_at(&mut lst, cnodes, cgeom, cgeom, &coalesced, &mut lf, dirty_idx, Some(dirty_idx)), full[dirty_idx]);
    assert_eq!(ccore.is_unseen_at(&mut lst, cnodes, cgeom, cgeom, &coalesced, &mut lf, off_idx, Some(off_idx)), full[off_idx]);
    assert!(lst.is_lazy());
    let lsc = lst.into_scratch();
    assert_eq!(lsc.sweep_runs, 1);
    assert!(lsc.visited_nodes <= 64, "lazy queries with non-empty skip must stay O(depth): {}", lsc.visited_nodes);
}
