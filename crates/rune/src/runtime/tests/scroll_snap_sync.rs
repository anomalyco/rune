use super::*;
use crate::app_drag::reset_global_for_test;
use crate::el::{col, el, row, text, text_input};
use crate::{
    Direction, Drag, DragAutoScroll, Env, GrowthSpec, Key, KeyEvent, Mods, PointerButton,
    ScrollSnapAlign, ScrollSnapType, ScrollSpec, TextEdit, TextStyle,
};

struct DragTestGuard;

impl DragTestGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragTestGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

fn off_y<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let i = rt.tree.nodes.iter().position(|n| n.named(key)).expect("scroll viewport");
    rt.scroll.scrolls[&rt.tree.nodes[i].id].offset
}

fn off_x<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let i = rt.tree.nodes.iter().position(|n| n.named(key)).expect("scroll viewport");
    rt.scroll.scrolls[&rt.tree.nodes[i].id].x.offset
}

fn run_frames<S: 'static>(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn bump_commit<S: 'static>(rt: &mut Runtime<S>) {
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
}

#[test]
fn reveal_row_vertical_mandatory_and_proximity_syncs_snap_target_across_commits() {
    #[derive(Default)]
    struct State {
        snap_type: ScrollSnapType,
        snaps: Vec<Option<String>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stack = col().w_full();
        for i in 0..5 {
            let mut card = col()
                .key(format!("s{i}"))
                .w_full()
                .h(200.0)
                .scroll_snap_align(ScrollSnapAlign::Start)
                .child(el().key(format!("title-{i}")).w_full().h(20.0));
            if i == 2 {
                card = card
                    .child(el().w_full().h(140.0))
                    .child(el().key("near-s2").w_full().h(20.0));
            }
            stack = stack.child(card);
        }
        col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(s.snap_type)
            .on_scroll_snap(|st: &mut State, key| st.snaps.push(key.map(str::to_string)))
            .child(stack)
    }

    // 1. Mandatory vertical scroll_into_view stays at revealed snap target across commits.
    let mut rt = Runtime::new(
        State { snap_type: ScrollSnapType::y_mandatory(), ..Default::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 0.0);
    assert_eq!(rt.state.snaps, vec![Some("s0".into())]);

    rt.update(|_, tx| tx.scroll_into_view("s3"));
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 600.0);

    // Subsequent unrelated commit must keep s3 instead of teleporting back to stale s0.
    bump_commit(&mut rt);
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 600.0, "Mandatory commit must preserve revealed snap target s3");
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s3".into())));

    // Revealing a child near the top edge of s1 from s0 snaps forward onto s1 (keeps child visible).
    rt.update(|_, tx| tx.scroll_into_view("s0"));
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 0.0);
    rt.update(|_, tx| tx.scroll_into_view("title-1"));
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 200.0, "revealing title-1 must snap onto s1 rather than back to s0");
    bump_commit(&mut rt);
    assert_eq!(off_y(&rt, "vp"), 200.0);

    // Animated scroll_center glides to snapped target s4 and stays synced across commits.
    rt.update(|_, tx| tx.scroll_center("s4"));
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt, "vp"), 800.0);
    bump_commit(&mut rt);
    assert_eq!(off_y(&rt, "vp"), 800.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s4".into())));

    // 2. Proximity: scroll_into_view landing near a snap point (380pt, 20pt from 400pt) snaps cleanly.
    let mut rt_p = Runtime::new(
        State { snap_type: ScrollSnapType::y_proximity(), ..Default::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_p.frame(0.0);
    rt_p.frame(1.0 / 60.0);
    rt_p.update(|_, tx| tx.scroll_into_view("near-s2"));
    rt_p.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt_p, "vp"), 400.0, "Proximity reveal within threshold must snap to s2");
    bump_commit(&mut rt_p);
    assert_eq!(off_y(&rt_p, "vp"), 400.0);
}

#[test]
fn reveal_row_virtual_mandatory_mounts_and_syncs_snap_target() {
    #[derive(Default)]
    struct State {
        snaps: Vec<Option<String>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .on_scroll_snap(|st: &mut State, key| st.snaps.push(key.map(str::to_string)))
            .child(
                col().key("list").w_full().growth(GrowthSpec::default()).virtual_rows(
                    40,
                    200.0,
                    |_: &State, i| format!("v{i}").into(),
                    |_: &State, i| {
                        el().key(format!("v{i}"))
                            .w_full()
                            .h(200.0)
                            .scroll_snap_align(ScrollSnapAlign::Start)
                    },
                ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 0.0);
    assert_eq!(rt.state.snaps, vec![Some("v0".into())]);

    rt.update(|_, tx| tx.scroll_into_view("v25"));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!((off_y(&rt, "vp") - 5000.0).abs() < 1e-3, "virtual reveal mounted v25 at 5000.0");

    bump_commit(&mut rt);
    rt.frame(1.0 / 60.0);
    assert!((off_y(&rt, "vp") - 5000.0).abs() < 1e-3, "subsequent commit must stay on v25");
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("v25".into())));
}

#[test]
fn reveal_row_x_horizontal_ltr_and_rtl_mandatory_syncs_snap_target() {
    struct State {
        dir: Direction,
        snaps: Vec<Option<String>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut strip = row().h_full();
        for i in 0..4 {
            strip = strip.child(
                el().key(format!("h{i}"))
                    .size(300.0, 200.0)
                    .scroll_snap_align(ScrollSnapAlign::Start),
            );
        }
        col()
            .key("vp")
            .size(300.0, 200.0)
            .dir(s.dir)
            .scroll_x()
            .scroll_snap_type(ScrollSnapType::x_mandatory())
            .on_scroll_snap(|st: &mut State, key| st.snaps.push(key.map(str::to_string)))
            .child(strip)
    }

    for dir in [Direction::Ltr, Direction::Rtl] {
        let mut rt = Runtime::new(
            State { dir, snaps: Vec::new() },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(off_x(&rt, "vp"), 0.0);
        assert_eq!(rt.state.snaps, vec![Some("h0".into())]);

        rt.update(|_, tx| tx.scroll_into_view("h2"));
        rt.frame(1.0 / 60.0);
        assert_eq!(off_x(&rt, "vp"), 600.0, "{dir:?}: reveal_row_x moves to h2");

        bump_commit(&mut rt);
        rt.frame(1.0 / 60.0);
        assert_eq!(off_x(&rt, "vp"), 600.0, "{dir:?}: commit must stay on h2 instead of snapping back");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("h2".into())));
    }
}

#[test]
fn follow_caret_vertical_and_horizontal_mandatory_syncs_snap_target() {
    struct VState {
        edit: TextEdit,
        snaps: Vec<Option<String>>,
    }

    fn v_view(s: &VState, _: &mut Cx<VState>) -> El {
        let card = |i: usize| {
            let mut c = col()
                .key(format!("c{i}"))
                .w_full()
                .h(200.0)
                .scroll_snap_align(ScrollSnapAlign::Start);
            if i == 2 {
                c = c.child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
                        .key("field")
                        .w_full()
                        .h(24.0)
                        .reveal_caret_on_focus(true)
                        .on_edit(|st: &mut VState| &mut st.edit),
                );
            }
            c
        };
        col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .on_scroll_snap(|st: &mut VState, key| st.snaps.push(key.map(str::to_string)))
            .child(col().w_full().children((0..3).map(card)))
    }

    let mut rt = Runtime::new(
        VState { edit: TextEdit::new("hello"), snaps: Vec::new() },
        v_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 0.0);
    assert_eq!(rt.state.snaps, vec![Some("c0".into())]);

    // Focusing field at the top of c2 triggers follow_caret -> snaps onto c2 (400.0).
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.focused);
    assert_eq!(off_y(&rt, "vp"), 400.0, "follow_caret must snap onto c2 so caret stays visible");

    // Subsequent commit preserves c2 instead of reverting to c0.
    bump_commit(&mut rt);
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 400.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c2".into())));

    // Scroll back to c0, then type while focused -> follow_caret snaps back onto c2 and sticks.
    rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 0.0);
    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt, "vp"), 400.0);
    bump_commit(&mut rt);
    assert_eq!(off_y(&rt, "vp"), 400.0);

    // Horizontal mandatory snap viewport with TextInput inside x2.
    fn h_view(s: &VState, _: &mut Cx<VState>) -> El {
        let card = |i: usize| {
            let mut c = col()
                .key(format!("x{i}"))
                .size(300.0, 200.0)
                .scroll_snap_align(ScrollSnapAlign::Start);
            if i == 2 {
                c = c.child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
                        .key("hfield")
                        .size(120.0, 24.0)
                        .reveal_caret_on_focus(true)
                        .on_edit(|st: &mut VState| &mut st.edit),
                );
            }
            c
        };
        col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll_x()
            .scroll_snap_type(ScrollSnapType::x_mandatory())
            .on_scroll_snap(|st: &mut VState, key| st.snaps.push(key.map(str::to_string)))
            .child(row().h_full().children((0..3).map(card)))
    }

    let mut rt_h = Runtime::new(
        VState { edit: TextEdit::new("world"), snaps: Vec::new() },
        h_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_h.frame(0.0);
    rt_h.frame(1.0 / 60.0);
    assert_eq!(off_x(&rt_h, "vp"), 0.0);
    rt_h.update(|_, tx| tx.focus("hfield", false));
    rt_h.frame(1.0 / 60.0);
    assert!(rt_h.state.edit.focused);
    assert_eq!(off_x(&rt_h, "vp"), 600.0);
    bump_commit(&mut rt_h);
    rt_h.frame(1.0 / 60.0);
    assert_eq!(off_x(&rt_h, "vp"), 600.0);
    assert_eq!(rt_h.state.snaps.last().cloned(), Some(Some("x2".into())));
}

#[test]
fn autoscroll_vertical_and_horizontal_settles_snap_on_end() {
    #[derive(Default)]
    struct State {
        horizontal: bool,
        snap_type: ScrollSnapType,
        snaps: Vec<Option<String>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut vp = col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll_snap_type(s.snap_type)
            .on_scroll_snap(|st: &mut State, key| st.snaps.push(key.map(str::to_string)));
        if s.horizontal {
            vp = vp.scroll_x().child(row().h_full().children((0..4).map(|i| {
                el().key(format!("h{i}")).size(300.0, 200.0).scroll_snap_align(ScrollSnapAlign::Start)
            })));
        } else {
            vp = vp.scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().children((0..5).map(|i| {
                el().key(format!("s{i}")).w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
            })));
        }
        vp
    }

    // 1. Vertical Mandatory: holds during autoscroll (even across commits) and snaps on Escape.
    let mut rt = Runtime::new(
        State { horizontal: false, snap_type: ScrollSnapType::y_mandatory(), ..Default::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_autoscroll_enabled(true);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.snaps, vec![Some("s0".into())]);

    rt.button_down(150.0, 50.0, PointerButton::Middle);
    rt.button_up(150.0, 50.0, PointerButton::Middle);
    rt.pointer_move(150.0, 110.0);
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
        if off_y(&rt, "vp") > 120.0 {
            break;
        }
    }
    let mid = off_y(&rt, "vp");
    assert!(mid > 120.0 && mid < 190.0, "autoscroll moved partway to s1: {mid}");

    // A commit mid-autoscroll must neither snap back to s0 nor fire on_scroll_snap prematurely.
    bump_commit(&mut rt);
    assert!(off_y(&rt, "vp") >= mid, "autoscroll must not snap back while active");
    assert_eq!(rt.state.snaps, vec![Some("s0".into())]);

    // Ending autoscroll settles cleanly to nearest snap point s1 (200.0).
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt, "vp"), 200.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s1".into())));

    // Subsequent commit preserves s1.
    bump_commit(&mut rt);
    assert_eq!(off_y(&rt, "vp"), 200.0);

    // 2. Vertical Proximity: ending autoscroll within threshold settles to s1 (200.0).
    let mut rt_p = Runtime::new(
        State { horizontal: false, snap_type: ScrollSnapType::y_proximity(), ..Default::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_p.core_mut().set_autoscroll_enabled(true);
    rt_p.frame(0.0);
    rt_p.button_down(150.0, 50.0, PointerButton::Middle);
    rt_p.button_up(150.0, 50.0, PointerButton::Middle);
    rt_p.pointer_move(150.0, 110.0);
    for _ in 0..80 {
        rt_p.frame(1.0 / 60.0);
        if off_y(&rt_p, "vp") > 155.0 {
            break;
        }
    }
    let mid_p = off_y(&rt_p, "vp");
    assert!(mid_p > 155.0 && mid_p < 195.0, "proximity autoscroll partway: {mid_p}");
    rt_p.pointer_down(150.0, 110.0);
    rt_p.pointer_up(150.0, 110.0);
    run_frames(&mut rt_p, 90);
    assert_eq!(off_y(&rt_p, "vp"), 200.0, "proximity autoscroll end must snap within threshold");

    // 3. Horizontal Mandatory: settles to h1 (300.0) on end.
    let mut rt_x = Runtime::new(
        State { horizontal: true, snap_type: ScrollSnapType::x_mandatory(), ..Default::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_x.core_mut().set_autoscroll_enabled(true);
    rt_x.frame(0.0);
    rt_x.button_down(50.0, 100.0, PointerButton::Middle);
    rt_x.button_up(50.0, 100.0, PointerButton::Middle);
    rt_x.pointer_move(120.0, 100.0);
    for _ in 0..80 {
        rt_x.frame(1.0 / 60.0);
        if off_x(&rt_x, "vp") > 170.0 {
            break;
        }
    }
    let mid_x = off_x(&rt_x, "vp");
    assert!(mid_x > 170.0 && mid_x < 280.0, "horizontal autoscroll partway: {mid_x}");
    rt_x.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    run_frames(&mut rt_x, 90);
    assert_eq!(off_x(&rt_x, "vp"), 300.0);
    bump_commit(&mut rt_x);
    assert_eq!(off_x(&rt_x, "vp"), 300.0);
}

#[test]
fn drag_edge_scroll_settles_snap_on_edge_exit_and_release() {
    let _guard = DragTestGuard::acquire();

    #[derive(Default)]
    struct State {
        drags: usize,
        snaps: Vec<Option<String>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let rows = col().key("rows").w_full().children((0..5).map(|i| {
            let mut item = el()
                .key(format!("s{i}"))
                .w_full()
                .h(200.0)
                .scroll_snap_align(ScrollSnapAlign::Start);
            if i == 0 {
                item = item.on_drag(|s: &mut State, _: &mut Drag, _| {
                    s.drags += 1;
                });
            }
            item
        }));
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .scroll_drag_auto_scroll(DragAutoScroll::default().on_pointer_drag(true))
            .on_scroll_snap(|st: &mut State, key| st.snaps.push(key.map(str::to_string)))
            .child(rows)
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.snaps, vec![Some("s0".into())]);

    // Start dragging s0 and hold inside bottom edge zone (y = 176 -> 24pt from bottom edge).
    rt.pointer_down(100.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(100.0, 176.0);
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
        if off_y(&rt, "vp") > 120.0 {
            break;
        }
    }
    let mid1 = off_y(&rt, "vp");
    assert!(mid1 > 120.0 && mid1 < 190.0, "drag_edge stepped partway even with on_drag commits: {mid1}");
    assert!(rt.state.drags > 0);

    // 1. Leaving the edge zone back into the middle of the viewport wakes and settles onto s1 (200.0).
    assert!(rt.observe_pointer(100.0, 100.0), "leaving drag edge zone must schedule snap settle");
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt, "vp"), 200.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s1".into())));

    // 2. Re-entering bottom edge zone and releasing pointer settles cleanly onto s2 (400.0).
    rt.pointer_move(100.0, 176.0);
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
        if off_y(&rt, "vp") > 320.0 {
            break;
        }
    }
    let mid2 = off_y(&rt, "vp");
    assert!(mid2 > 320.0 && mid2 < 390.0, "drag_edge stepped partway to s2: {mid2}");
    rt.pointer_up(100.0, 176.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt, "vp"), 400.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s2".into())));

    bump_commit(&mut rt);
    assert_eq!(off_y(&rt, "vp"), 400.0);
}

#[test]
fn selection_edge_scroll_settles_snap_on_release_and_escape() {
    #[derive(Default)]
    struct State {
        snaps: Vec<Option<String>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let list = col()
            .key("list")
            .w_full()
            .selection_group(true)
            .children((0..5).map(|i| {
                text(format!("card {i} selectable text"))
                    .key(format!("s{i}"))
                    .font(TextStyle::new(14.0, 400.0))
                    .w_full()
                    .h(200.0)
                    .selectable(true)
                    .scroll_snap_align(ScrollSnapAlign::Start)
            }));
        col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .on_scroll_snap(|st: &mut State, key| st.snaps.push(key.map(str::to_string)))
            .child(list)
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_text_drag_and_drop(false);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.snaps, vec![Some("s0".into())]);

    // 1. Drag selection past bottom edge, then release -> settles onto s1 (200.0).
    rt.pointer_down(2.0, 10.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(150.0, 260.0);
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
        if off_y(&rt, "vp") > 120.0 {
            break;
        }
    }
    let mid1 = off_y(&rt, "vp");
    assert!(mid1 > 120.0 && mid1 < 190.0, "selection edge_scroll moved partway to s1: {mid1}");
    rt.pointer_up(150.0, 260.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt, "vp"), 200.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s1".into())));
    bump_commit(&mut rt);
    assert_eq!(off_y(&rt, "vp"), 200.0);

    // 2. Drag selection from s1 past bottom edge, then cancel with Escape -> settles onto s2 (400.0).
    rt.pointer_down(2.0, 10.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(150.0, 260.0);
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
        if off_y(&rt, "vp") > 320.0 {
            break;
        }
    }
    let mid2 = off_y(&rt, "vp");
    assert!(mid2 > 320.0 && mid2 < 390.0, "selection edge_scroll moved partway to s2: {mid2}");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt, "vp"), 400.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s2".into())));
    bump_commit(&mut rt);
    assert_eq!(off_y(&rt, "vp"), 400.0);
}