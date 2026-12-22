use super::*;
use crate::runtime::motion::props::P_HOVER_SCALE;
use crate::runtime::scroll_nudge::{HAND_HOLD, NUDGE_HOLD};

/// Forty 20-point rows in a 200-point viewport, each revealing an action on hover.
fn view(_: &(), _: &mut Cx<()>) -> El {
    let rows = col().key("rows").w_full().children((0..40).map(|k| crate::row().key(format!("r{k}")).w_full().h(20.0).hover_group()
        .child(el().key(format!("a{k}")).size(10.0, 10.0).fill(Color::WHITE).group_opacity(0.0, 1.0))));
    col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

/// The rows whose action shows at all this frame.
fn shown(rt: &Runtime<()>) -> Vec<String> {
    rt.elements().into_iter().filter(|e| e.key.as_ref().is_some_and(|k| k.starts_with('a')) && e.opacity > 0.0)
        .filter_map(|e| e.key).collect()
}

fn hovering() -> Runtime<()> {
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(shown(&rt), ["a5"]);
    rt
}

#[test]
fn a_glide_holds_a_still_pointers_hover_until_it_stops() {
    let mut rt = hovering();
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 400.0));
    let mut frames = 0;
    for f in 0..600 {
        rt.frame(1.0 / 120.0);
        if rt.scroll.scrolls.values().all(|s| s.glide().is_none()) { break; }
        frames += 1;
        assert_eq!(shown(&rt), ["a5"], "frame {f}: no row passing under the pointer takes its hover");
    }
    assert!(frames > 5, "it glided");
    for _ in 0..30 { rt.frame(1.0 / 120.0); }
    assert_eq!(shown(&rt), ["a25"], "once it stops, the row under the pointer has it");
}

#[test]
fn moving_the_pointer_during_a_glide_hovers_again() {
    let mut rt = hovering();
    rt.update(|_, tx| tx.scroll_to_bottom("scroll"));
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    assert_eq!(shown(&rt), ["a5"]);
    rt.pointer_move(100.0, 111.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    // Hover paints a frame behind the moving rows, as with a wheel scroll.
    let offset = rt.scroll.scrolls.values().next().unwrap().offset as f32;
    let under = ((offset + 111.0) / 20.0) as usize;
    let rows: Vec<usize> = shown(&rt).iter().map(|k| k[1..].parse().unwrap()).collect();
    assert!(rows.iter().any(|&k| k != 5 && k + 2 >= under && k <= under), "the moved pointer hovers near row {under}: {rows:?}");
}

#[test]
fn a_wheel_scroll_leaves_carried_row_and_holds_entry_until_settled() {
    let mut rt = hovering();
    let r5 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("r5")).unwrap().id;
    let wheel_t = rt.clock;
    rt.wheel(100.0, 110.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.store().target(r5, P_HOVER), Some(0.0), "r5 starts leaving on the next frame");
    assert!(rt.scene.store().is_animating(r5, P_HOVER), "r5 animates on its exit curve instead of snapping");
    assert!(shown(&rt).iter().all(|k| k == "a5"), "no other row's action shows before hover resolves: {:?}", shown(&rt));

    while rt.clock + 1.0 / 120.0 < wheel_t + HAND_HOLD - 1e-6 {
        rt.frame(1.0 / 120.0);
        assert!(shown(&rt).iter().all(|k| k == "a5"), "still waiting at {}: {:?}", rt.clock, shown(&rt));
    }
    let due = rt.wake_deadline().expect("hand-scroll settle wake armed");
    assert!((due - (wheel_t + HAND_HOLD)).abs() < 1e-6, "wake due HAND_HOLD after wheel: {due}");
    rt.frame((due - rt.clock).max(0.0));
    assert!(shown(&rt).contains(&"a7".to_string()), "row 7 lights when hand hold resolves: {:?}", shown(&rt));
    for _ in 0..3 { rt.frame(1.0 / 120.0); }
    assert_eq!(shown(&rt), ["a7"]);
    assert!(!rt.pointer.hover_hold().held());
    assert_eq!(rt.wake_deadline(), None, "no lingering wake timer once hover resolves");
}

#[test]
fn a_hover_a_glide_carried_out_of_view_lets_go_at_once() {
    let mut rt = hovering();
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("r5")).unwrap().id;
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 400.0));
    for f in 0..600 {
        rt.frame(1.0 / 120.0);
        if rt.scene.store().target(id, P_HOVER) == Some(0.0) {
            assert!(rt.scroll.scrolls.values().all(|s| s.glide().is_none()), "frame {f}: the hold kept r5's hover through the glide");
            assert!(!rt.scene.store().is_animating(id, P_HOVER), "r5, out of view, lands its leave instead of fading it unseen");
            return;
        }
    }
    panic!("r5 never let go of its hover");
}

/// Forty rows, each darkening while pressed and gliding twenty rows on when pressed.
fn pressing(_: &(), _: &mut Cx<()>) -> El {
    let rows = col().key("rows").w_full().children((0..40).map(|k| crate::row().key(format!("r{k}")).w_full().h(20.0)
        .press(Color::WHITE).press_scale(0.9).on_press(|_: &mut (), tx: &mut Tx| tx.scroll_to("scroll", 0.0, 400.0))));
    col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

#[test]
fn a_press_that_starts_a_glide_still_lets_go() {
    let mut rt = Runtime::new((), pressing, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.pointer_down(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("r5")).unwrap().id;
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(0.9));
    rt.pointer_up(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held(), "the press's glide holds hover");
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0), "the press lets go mid-glide");
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.0), "the press scale springs back mid-glide");
}

#[test]
fn the_hold_ends_with_its_glide() {
    let mut rt = hovering();
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 400.0));
    let mut held = false;
    for _ in 0..600 {
        rt.frame(1.0 / 120.0);
        held |= rt.pointer.hover_hold().held();
        if rt.scroll.scrolls.values().all(|s| s.glide().is_none()) { break; }
    }
    assert!(held, "the glide held hover");
    assert!(!rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released(), "no stale hold is left for a later glide");
}

/// Two viewports side by side, and a modal over both while `open`.
fn pair(open: &bool, _: &mut Cx<bool>) -> El {
    let side = |key: &str| col().key(key).size(100.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false })
        .child(col().w_full().children((0..40).map(|k| crate::row().key(format!("{key}{k}")).w_full().h(20.0).hover_group()
            .child(el().key(format!("a{key}{k}")).size(10.0, 10.0).fill(Color::WHITE).group_opacity(0.0, 1.0)))));
    let root = crate::row().size(200.0, 200.0).child(side("l")).child(side("r"));
    if *open { root.child(col().key("sheet").absolute(150.0, 150.0).size(40.0, 40.0).modal(true, |s: &mut bool| *s = false)) } else { root }
}

fn gliding_pair() -> Runtime<bool> {
    let mut rt = Runtime::new(false, pair, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.update(|_, tx| { tx.scroll_to("l", 0.0, 400.0); tx.scroll_to("r", 0.0, 400.0); });
    // Until a row other than the hovered one glides under the pointer.
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
        if rt.pointer.hover_hold().held() { return rt; }
    }
    panic!("the glides held hover");
}

#[test]
fn a_wheel_over_another_viewport_keeps_an_app_glides_hold() {
    let mut rt = gliding_pair();
    rt.wheel(150.0, 110.0, -10.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.scroll.scrolls.values().any(|s| s.glide().is_some()), "the viewport under the pointer still glides");
    assert!(rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released(), "a wheel over the other viewport keeps the app glide's hold");
    let lit: Vec<String> = rt.elements().into_iter()
        .filter(|e| e.key.as_ref().is_some_and(|k| k.starts_with("al")) && e.opacity > 0.0)
        .filter_map(|e| e.key).collect();
    assert_eq!(lit, ["al5"], "the gliding viewport's row stays lit");
}

#[test]
fn a_viewport_under_a_modal_holds_no_hover() {
    let mut rt = gliding_pair();
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 120.0);
    assert!(rt.scroll.scrolls.values().any(|s| s.glide().is_some()));
    assert!(!rt.pointer.hover_hold().held(), "a modal makes the gliding viewport inert");
}

/// Two hundred virtual rows, each recording its `on_hover_change`.
fn hover_rows(_: &Vec<(usize, bool)>, _: &mut Cx<Vec<(usize, bool)>>) -> El {
    let rows = col().key("rows").w_full().growth(crate::el::GrowthSpec::default()).virtualize(20.0).children((0..200).map(|k| crate::row().key(format!("r{k}")).w_full().h(20.0)
        .on_hover_change(move |s: &mut Vec<(usize, bool)>, inside, _| s.push((k, inside)))));
    col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

#[test]
fn a_row_leaving_the_tree_under_a_held_glide_hears_the_pointer_leave() {
    let mut rt = Runtime::new(Vec::new(), hover_rows, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [(5, true)]);
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 3000.0));
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held());
    assert!(!rt.tree.find_slot(|n| n.named("r5") && !rt.is_exiting(n.id)).is_some(), "the glide's cut unmounts the row");
    for _ in 0..120 {
        rt.frame(1.0 / 120.0);
        if rt.state.contains(&(5, false)) { break; }
    }
    assert!(rt.state.contains(&(5, false)), "the row heard the leave before it was pruned: {:?}", rt.state);
    assert!(rt.pointer.hover_hold().held(), "while the glide still holds hover");
}

/// An instant scroll holds hover for the same time whether frames come at 30 or 240 a second:
/// dev counted two frames, so a slow display held twice as long as a fast one.
#[test]
fn an_instant_scroll_holds_hover_for_a_time_not_a_frame_count() {
    for rate in [30.0, 60.0, 120.0, 240.0] {
        let mut rt = hovering();
        let start = rt.clock;
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 400.0));
        let mut freed = None;
        for _ in 0..60 {
            rt.frame(1.0 / rate);
            if rt.scroll.scrolls.values().all(|s| !s.hold_at(rt.clock)) { freed = Some(rt.clock - start); break; }
        }
        let held = freed.unwrap_or_else(|| panic!("{rate} fps: the hold ends"));
        assert!(held >= NUDGE_HOLD && held <= NUDGE_HOLD + 2.0 / rate, "{rate} fps: held {held} seconds");
    }
}

/// A held nudge draws nothing while it waits: the frame the jump lands in holds hover and asks
/// for no next frame, and the wake it armed brings the one frame that resolves hover.
#[test]
fn a_held_nudge_draws_no_frames_until_its_wake() {
    let mut rt = hovering();
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 400.0));
    rt.frame(1.0 / 120.0);
    assert!(!rt.animating, "the landing frame asks for no next frame");
    assert_eq!(shown(&rt), ["a5"], "and hover holds under it");
    let due = rt.wake_deadline().expect("the hold wakes a frame");
    assert!((due - rt.clock - NUDGE_HOLD).abs() < 1e-6, "due one hold after the land: {due} at {}", rt.clock);
    rt.frame(0.0);
    assert!(!rt.animating, "a frame while it waits still asks for none");
    assert_eq!(shown(&rt), ["a5"]);
    assert_eq!(rt.wake_deadline(), Some(due), "and the wake still stands");
    rt.frame(due - rt.clock);
    assert_eq!(shown(&rt), ["a25"], "the wake's frame resolves hover once, at the pointer");
    assert!(!rt.pointer.hover_hold().held());
}

/// A second instant scroll before the hold's due moves the wake to its own due: nothing is
/// left holding hover past it waiting for some other frame to come.
#[test]
fn a_scroll_again_before_the_hold_ends_still_wakes_at_its_own_due() {
    let mut rt = hovering();
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 200.0));
    rt.frame(1.0 / 120.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 400.0));
    rt.frame(1.0 / 120.0);
    assert_eq!(shown(&rt), ["a5"], "both holds keep hover where it was");
    let due = rt.wake_deadline().expect("the second hold wakes a frame");
    assert!((due - rt.clock - NUDGE_HOLD).abs() < 1e-6, "due one hold after the second scroll, not the first: {due} at {}", rt.clock);
    rt.frame(due - rt.clock);
    assert_eq!(shown(&rt), ["a25"], "its frame resolves hover once, at the pointer");
}

/// Forty 20-point rows, each revealing an action on hover and recording its `on_hover_change`.
fn logged_rows(_: &Vec<(usize, bool)>, _: &mut Cx<Vec<(usize, bool)>>) -> El {
    let rows = col().key("rows").w_full().children((0..40).map(|k| crate::row().key(format!("r{k}")).w_full().h(20.0).hover_group()
        .on_hover_change(move |s: &mut Vec<(usize, bool)>, inside, _| s.push((k, inside)))
        .child(el().key(format!("a{k}")).size(10.0, 10.0).fill(Color::WHITE).group_opacity(0.0, 1.0))));
    col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

#[test]
fn an_app_stepping_its_own_glide_holds_a_still_pointers_hover_until_it_stops() {
    let mut rt = Runtime::new(Vec::new(), logged_rows, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [(5, true)]);
    // The app glides 400 points itself, an instant scroll each frame.
    let mut flashes = 0;
    for f in 1..=100 {
        rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, 4.0 * f as f32));
        rt.frame(1.0 / 120.0);
        let shown: Vec<String> = rt.elements().into_iter().filter(|e| e.key.as_ref().is_some_and(|k| k.starts_with('a')) && e.opacity > 0.0)
            .filter_map(|e| e.key).collect();
        flashes += usize::from(shown != ["a5"]);
    }
    let commits = rt.state.len() - 1;
    assert_eq!((commits, flashes), (0, 0), "no hover commits or chrome under the still pointer mid-scroll: {:?}", rt.state);
    for _ in 0..30 { rt.frame(1.0 / 120.0); }
    assert_eq!(rt.state, [(5, true), (5, false), (25, true)], "once it stops, hover resolves once at the pointer");
    assert!(!rt.pointer.hover_hold().held(), "and lets go");
}

/// What forty rows' hover handlers heard: `on_hover_change` and `on_hover`.
#[derive(Default)]
struct Heard {
    changes: Vec<(usize, bool)>,
    enters: Vec<usize>,
}

fn heard_rows(_: &Heard, _: &mut Cx<Heard>) -> El {
    let rows = col().key("rows").w_full().children((0..40).map(|k| crate::row().key(format!("r{k}")).w_full().h(20.0)
        .on_hover_change(move |s: &mut Heard, inside, _| s.changes.push((k, inside)))
        .on_hover(move |s: &mut Heard| s.enters.push(k))));
    col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

#[test]
fn a_glide_to_an_offset_runs_no_hover_handler_under_a_still_pointer_until_it_lands() {
    for spring in [None, Some(crate::Spring::new(0.18, 0.0))] {
        let mut rt = Runtime::new(Heard::default(), heard_rows, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.pointer_move(100.0, 110.0);
        rt.frame(1.0 / 120.0);
        rt.frame(1.0 / 120.0);
        assert_eq!((&rt.state.changes[..], &rt.state.enters[..]), (&[(5, true)][..], &[5][..]));
        rt.update_if(move |_, tx| {
            match spring {
                Some(spring) => tx.scroll_to_with("scroll", 0.0, 400.0, spring),
                None => tx.scroll_to("scroll", 0.0, 400.0),
            }
            false
        });
        let commits = rt.stats.commits;
        let mut frames = 0;
        for _ in 0..600 {
            rt.frame(1.0 / 120.0);
            if rt.scroll.scrolls.values().all(|s| s.glide().is_none()) { break; }
            frames += 1;
        }
        assert!(frames > 5, "{spring:?}: it glided");
        assert_eq!(rt.stats.commits, commits, "{spring:?}: no hover handler ran mid-glide: {:?}", rt.state.changes);
        for _ in 0..30 { rt.frame(1.0 / 120.0); }
        assert_eq!(rt.state.changes, [(5, true), (5, false), (25, true)], "{spring:?}: once it lands, hover resolves once at the pointer");
        assert_eq!(rt.state.enters, [5, 25], "{spring:?}");
        assert!(!rt.pointer.hover_hold().held());
    }
}

/// Forty rows with `hover_scale`, `hover_group`, `on_hover_change`, `on_hover`, and `on_press`.
#[derive(Default)]
struct GridState {
    changes: Vec<(usize, bool)>,
    enters: Vec<usize>,
    clicks: Vec<usize>,
}

fn interactive_grid(_: &GridState, _: &mut Cx<GridState>) -> El {
    let rows = col().key("rows").w_full().children((0..40).map(|k| {
        crate::row()
            .key(format!("r{k}"))
            .w_full()
            .h(20.0)
            .hover_group()
            .hover_scale(1.02)
            .on_hover_change(move |s: &mut GridState, inside, _| s.changes.push((k, inside)))
            .on_hover(move |s: &mut GridState| s.enters.push(k))
            .on_press(move |s: &mut GridState| s.clicks.push(k))
            .child(el().key(format!("a{k}")).size(10.0, 10.0).fill(Color::WHITE).group_opacity(0.0, 1.0))
    }));
    col().size(200.0, 200.0).child(
        col().key("scroll").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows),
    )
}

#[test]
fn wheel_deltas_fire_hover_handlers_once_and_write_zero_intermediate_hover_scales() {
    let mut rt = Runtime::new(GridState::default(), interactive_grid, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.changes, [(5, true)]);
    assert_eq!(rt.state.enters, [5]);

    for _ in 0..10 {
        rt.wheel(100.0, 110.0, -10.0);
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.state.changes, [(5, true), (5, false)], "only initial leave fires mid-scroll");
    assert_eq!(rt.state.enters, [5], "no passing row fires on_hover mid-scroll");
    for k in 6..=10 {
        let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named(&format!("r{k}"))).unwrap().id;
        assert!(!rt.scene.store().has(id, P_HOVER_SCALE), "row {k} must not allocate hover_scale mid-scroll");
    }

    let due = rt.wake_deadline().expect("hand-scroll settle wake armed");
    rt.frame((due - rt.clock).max(0.0));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.changes, [(5, true), (5, false), (10, true)]);
    assert_eq!(rt.state.enters, [5, 10]);
    for k in 6..10 {
        let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named(&format!("r{k}"))).unwrap().id;
        assert!(!rt.scene.store().has(id, P_HOVER_SCALE), "skipped row {k} never wrote hover_scale");
    }
    let r10 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("r10")).unwrap().id;
    assert_eq!(rt.scene.store().target(r10, P_HOVER_SCALE), Some(1.02));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(!rt.pointer.hover_hold().held());
    assert_eq!(rt.wake_deadline(), None, "zero lingering wake timers after settle");
}

#[test]
fn small_wheel_keeping_same_row_wakes_once_at_hand_hold_without_drawing() {
    let mut rt = hovering();
    let wheel_t = rt.clock;
    rt.wheel(100.0, 110.0, -5.0);
    rt.frame(1.0 / 120.0);
    assert!(!rt.animating, "nothing moved visually off the pointer, so no next frame is asked for");
    let due = rt.wake_deadline().expect("hand hold arms one settle wake");
    assert!((due - (wheel_t + HAND_HOLD)).abs() < 1e-6, "wake at wheel_t + HAND_HOLD: {due} vs {}", wheel_t + HAND_HOLD);
    assert_eq!(shown(&rt), ["a5"]);

    rt.frame((due - rt.clock).max(0.0));
    assert!(!rt.animating);
    assert_eq!(rt.wake_deadline(), None, "wake spent with no lingering timer");
    assert!(!rt.pointer.hover_hold().held());
    assert_eq!(shown(&rt), ["a5"], "row 5 remains hovered");
}

#[test]
fn fling_and_trackpad_pan_hold_entries_through_coast_until_hand_hold() {
    // 1. Fling coast holds new entries until HAND_HOLD after the last coasting step.
    let mut rt = hovering();
    rt.fling(100.0, 110.0, -1500.0);
    let mut prev_offset = rt.scroll.scrolls.values().next().unwrap().offset;
    let mut last_step_t = rt.clock;
    let mut coasted = 0usize;
    for _ in 0..480 {
        rt.frame(1.0 / 120.0);
        let cur = rt.scroll.scrolls.values().next().unwrap().offset;
        if (cur - prev_offset).abs() > 1e-6 {
            prev_offset = cur;
            last_step_t = rt.clock;
            coasted += 1;
        }
        let coasting = rt.scroll.scrolls.values().any(|s| s.coast().abs() > 1.0);
        if coasting || rt.clock < last_step_t + HAND_HOLD - 1e-5 {
            assert!(shown(&rt).iter().all(|k| k == "a5"), "no new row lights during coast/hold at {}: {:?}", rt.clock, shown(&rt));
        } else if rt.clock >= last_step_t + HAND_HOLD + 1e-5 {
            break;
        }
    }
    assert!(coasted > 10, "fling coasted across frames");
    let expected = format!("a{}", ((prev_offset as f32 + 110.0) / 20.0) as usize);
    assert!(shown(&rt).contains(&expected), "row {expected} lights once HAND_HOLD elapses: {:?}", shown(&rt));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.wake_deadline(), None);

    // 2. Synthesized trackpad pan + coast holds hover_change entries until coast + HAND_HOLD settles.
    let mut tp = Runtime::new(GridState::default(), interactive_grid, (200.0, 200.0), Env::new(true, 1.0));
    tp.set_trackpad_momentum(true);
    tp.frame(0.0);
    tp.pointer_move(100.0, 110.0);
    tp.frame(1.0 / 60.0);
    tp.frame(1.0 / 60.0);
    assert_eq!(tp.state.changes, [(5, true)]);

    for step in 0..4 {
        let phase = if step == 0 { crate::GesturePhase::Began } else { crate::GesturePhase::Moved };
        tp.wheel_event(crate::WheelEvent::new(0.0, -35.0).at(100.0, 110.0).phase(phase).precise(true));
        tp.frame(1.0 / 60.0);
        assert!(!tp.state.changes.iter().any(|&(k, inside)| inside && k != 5), "no entry during trackpad pan: {:?}", tp.state.changes);
    }
    tp.wheel_event(crate::WheelEvent::new(0.0, 0.0).at(100.0, 110.0).phase(crate::GesturePhase::Ended).precise(true));
    for _ in 0..300 {
        tp.frame(1.0 / 60.0);
        if tp.pointer.touch_scroll().is_some() {
            assert!(!tp.state.changes.iter().any(|&(k, inside)| inside && k != 5), "no entry during trackpad coast: {:?}", tp.state.changes);
        } else {
            break;
        }
    }
    for _ in 0..30 { tp.frame(1.0 / 60.0); }
    let final_off = tp.scroll.scrolls.values().next().unwrap().offset as f32;
    let final_row = ((final_off + 110.0) / 20.0) as usize;
    assert_eq!(tp.state.changes, [(5, true), (5, false), (final_row, true)]);
    assert_eq!(tp.wake_deadline(), None);
}

#[test]
fn pointer_move_mid_hand_scroll_releases_hold_immediately() {
    let mut rt = hovering();
    let r7 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("r7")).unwrap().id;
    rt.wheel(100.0, 110.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held());
    assert!(shown(&rt).iter().all(|k| k == "a5"));

    rt.pointer_move(100.0, 111.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().released(), "pointer move releases hand-scroll hold");
    assert!(shown(&rt).contains(&"a7".to_string()), "row 7 lights immediately on move: {:?}", shown(&rt));

    // The hand's next wheel step re-arms the hover hold: row 7 leaves as it scrolls off,
    // and row 9 waits for HAND_HOLD instead of lighting immediately under the still pointer.
    let wheel2_t = rt.clock;
    rt.wheel(100.0, 111.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert!(
        rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released(),
        "next wheel step re-arms hand-scroll hold"
    );
    assert_eq!(rt.scene.store().target(r7, P_HOVER), Some(0.0), "r7 leaves as the next wheel step carries it off");
    assert!(rt.scene.store().is_animating(r7, P_HOVER), "r7 animates on its exit curve instead of snapping");
    assert!(!shown(&rt).contains(&"a9".to_string()), "row 9 waits while hold is re-armed: {:?}", shown(&rt));

    let due = rt.wake_deadline().expect("re-armed hand-scroll settle wake armed");
    assert!((due - (wheel2_t + HAND_HOLD)).abs() < 1e-6, "wake due HAND_HOLD after second wheel: {due}");
    rt.frame((due - rt.clock).max(0.0));
    assert!(shown(&rt).contains(&"a9".to_string()), "row 9 lights once HAND_HOLD elapses: {:?}", shown(&rt));

    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(shown(&rt), ["a9"]);
    assert!(!rt.pointer.hover_hold().released() && !rt.pointer.hover_hold().held());
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn next_hand_scroll_step_rearms_hover_hold_after_mid_scroll_move() {
    let mut rt = Runtime::new(GridState::default(), interactive_grid, (200.0, 200.0), Env::new(true, 1.0));
    let id = |rt: &Runtime<GridState>, key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named(key)).unwrap().id;
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.changes, [(5, true)]);
    assert_eq!(rt.state.enters, [5]);

    // 1. Wheel starts hover hold: r5 leaves, r7 waits.
    rt.wheel(100.0, 110.0, -40.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held());
    assert_eq!(rt.state.changes, [(5, true), (5, false)]);
    assert_eq!(rt.state.enters, [5]);
    assert!(!rt.scene.store().has(id(&rt, "r7"), P_HOVER_SCALE));

    // 2. Pointer move mid-scroll releases hold and hovers r7 immediately on that frame.
    rt.pointer_move(100.0, 111.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().released());
    assert_eq!(rt.state.changes, [(5, true), (5, false), (7, true)]);
    assert_eq!(rt.state.enters, [5, 7]);
    assert_eq!(rt.scene.store().target(id(&rt, "r7"), P_HOVER_SCALE), Some(1.02));

    // 3. Next wheel steps re-arm hover hold: r7 leaves as it scrolls off while passing rows
    //    (r9, r11) neither fire hover handlers nor allocate hover_scale tracks.
    rt.wheel(100.0, 111.0, -40.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released());
    assert_eq!(rt.state.changes, [(5, true), (5, false), (7, true), (7, false)]);
    assert_eq!(rt.state.enters, [5, 7]);
    assert_eq!(rt.scene.store().target(id(&rt, "r7"), P_HOVER_SCALE), Some(1.0));
    assert!(!rt.scene.store().has(id(&rt, "r9"), P_HOVER_SCALE));

    let wheel3_t = rt.clock;
    rt.wheel(100.0, 111.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held());
    assert_eq!(rt.state.changes, [(5, true), (5, false), (7, true), (7, false)]);
    assert_eq!(rt.state.enters, [5, 7]);
    assert!(!rt.scene.store().has(id(&rt, "r9"), P_HOVER_SCALE));
    assert!(!rt.scene.store().has(id(&rt, "r11"), P_HOVER_SCALE));

    // 4. Pausing for HAND_HOLD resolves hover once onto the landed row (r11).
    let due = rt.wake_deadline().expect("re-armed hand-scroll settle wake");
    assert!((due - (wheel3_t + HAND_HOLD)).abs() < 1e-6);
    rt.frame((due - rt.clock).max(0.0));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.changes, [(5, true), (5, false), (7, true), (7, false), (11, true)]);
    assert_eq!(rt.state.enters, [5, 7, 11]);
    assert!(!rt.scene.store().has(id(&rt, "r9"), P_HOVER_SCALE), "skipped r9 never wrote hover_scale");
    assert_eq!(rt.scene.store().target(id(&rt, "r11"), P_HOVER_SCALE), Some(1.02));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(!rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released());
    assert_eq!(rt.wake_deadline(), None);

    // 5. Moving the pointer again during a re-armed hold immediately hovers the row under it.
    rt.wheel(100.0, 111.0, -40.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held());
    assert_eq!(rt.state.changes.last(), Some(&(11, false)));

    rt.pointer_move(100.0, 112.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().released());
    assert_eq!(rt.state.changes.last(), Some(&(13, true)));
    assert_eq!(rt.state.enters.last(), Some(&13));

    rt.wheel(100.0, 112.0, -40.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released());
    assert_eq!(rt.state.changes.last(), Some(&(13, false)));
    assert_eq!(rt.state.enters.last(), Some(&13));
    assert!(!rt.scene.store().has(id(&rt, "r15"), P_HOVER_SCALE));

    rt.pointer_move(100.0, 113.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().released());
    assert_eq!(rt.state.changes.last(), Some(&(15, true)));
    assert_eq!(rt.state.enters.last(), Some(&15));
    assert_eq!(rt.scene.store().target(id(&rt, "r15"), P_HOVER_SCALE), Some(1.02));

    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(!rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released());
    assert_eq!(rt.wake_deadline(), None);

    // 6. A wheel over a different viewport must not re-arm a released glide hold under the pointer.
    let mut pair_rt = gliding_pair();
    pair_rt.pointer_move(50.0, 111.0);
    pair_rt.frame(1.0 / 120.0);
    assert!(pair_rt.pointer.hover_hold().released());
    pair_rt.wheel(150.0, 110.0, -40.0);
    pair_rt.frame(1.0 / 120.0);
    assert!(
        pair_rt.pointer.hover_hold().released(),
        "wheel over another viewport must not re-arm a released glide hold"
    );
}

#[test]
fn click_immediately_after_hand_scroll_hits_visible_element_under_pointer() {
    let mut rt = Runtime::new(GridState::default(), interactive_grid, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.changes, [(5, true)]);

    rt.wheel(100.0, 110.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().held(), "still within hand-scroll hold before click");

    // Click immediately while hover is held: must press row 7 visibly under (100, 110), never stale row 5.
    rt.pointer_down(100.0, 110.0);
    rt.pointer_up(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.clicks, [7], "click hits visible row 7 under pointer");
}

#[test]
fn mid_fling_pointer_move_rearms_hover_hold_on_next_coast_frame() {
    let mut rt = Runtime::new(GridState::default(), interactive_grid, (200.0, 200.0), Env::new(true, 1.0));
    let id = |rt: &Runtime<GridState>, key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named(key)).unwrap().id;
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.changes, [(5, true)]);
    assert_eq!(rt.state.enters, [5]);

    rt.fling(100.0, 110.0, -1000.0);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.pointer.hover_hold().held(), "fling holds hover during initial coast");
    assert_eq!(rt.state.changes, [(5, true), (5, false)]);
    assert_eq!(rt.state.enters, [5]);

    // Frame k: pointer move mid-fling releases the hold and lights the row under it immediately.
    rt.pointer_move(100.0, 111.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.pointer.hover_hold().released(), "mid-fling move releases hold on frame k");
    assert_eq!(rt.scene.store().target(id(&rt, "r8"), P_HOVER_SCALE), Some(1.02));

    // Frame k+1 (pointer still again): the next non-zero coast frame re-arms HoverHold so r8
    // leaves as coast carries it off and passing rows wait until coast + HAND_HOLD settles.
    rt.frame(1.0 / 60.0);
    assert!(
        rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released(),
        "next coast frame with still pointer re-arms hover hold"
    );
    assert_eq!(rt.scene.store().target(id(&rt, "r8"), P_HOVER_SCALE), Some(1.0));
    assert!(!rt.scene.store().has(id(&rt, "r9"), P_HOVER_SCALE));
    let enters_after_rearm = rt.state.enters.clone();

    let mut prev_offset = rt.scroll.scrolls.values().next().unwrap().offset;
    let mut last_step_t = rt.clock;
    let mut coasted = 0usize;
    for _ in 0..480 {
        rt.frame(1.0 / 60.0);
        let cur = rt.scroll.scrolls.values().next().unwrap().offset;
        if (cur - prev_offset).abs() > 1e-6 {
            prev_offset = cur;
            last_step_t = rt.clock;
            coasted += 1;
        }
        let coasting = rt.scroll.scrolls.values().any(|s| s.coast().abs() > 1.0);
        if coasting || rt.clock < last_step_t + HAND_HOLD - 1e-5 {
            assert_eq!(rt.state.enters, enters_after_rearm, "no passing row enters during coast/hold at {}", rt.clock);
            assert!(!rt.pointer.hover_hold().released());
        } else if rt.clock >= last_step_t + HAND_HOLD + 1e-5 {
            break;
        }
    }
    rt.frame(1.0 / 60.0);
    assert!(coasted > 10, "fling continued coasting after re-arm");
    let final_row = ((prev_offset as f32 + 111.0) / 20.0) as usize;
    assert!(final_row > 9, "fling coasted past skipped rows to r{final_row}");
    assert_eq!(rt.state.enters.len(), enters_after_rearm.len() + 1, "only landed row enters: {:?}", rt.state.enters);
    assert_eq!(rt.state.enters.last(), Some(&final_row));
    for k in 9..final_row {
        assert!(!rt.scene.store().has(id(&rt, &format!("r{k}")), P_HOVER_SCALE), "skipped row r{k} never allocated hover_scale");
    }
    assert_eq!(rt.scene.store().target(id(&rt, &format!("r{final_row}")), P_HOVER_SCALE), Some(1.02));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(!rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released());
    assert_eq!(rt.wake_deadline(), None);
}

/// Background viewport `bg` (200x200) overlapped on the right by foreground viewport `fg`
/// (160x200 at x=40), both scrolling vertically with hover-group rows.
fn overlapping_viewports(_: &(), _: &mut Cx<()>) -> El {
    let list = |key: &str| {
        col().key(key).scroll(crate::ScrollSpec { stick_bottom: false }).child(
            col().w_full().children((0..40).map(|k| {
                crate::row().key(format!("{key}{k}")).w_full().h(20.0).hover_group()
                    .child(el().key(format!("a{key}{k}")).size(10.0, 10.0).fill(Color::WHITE).group_opacity(0.0, 1.0))
            })),
        )
    };
    col().size(200.0, 200.0)
        .child(list("bg").size(200.0, 200.0))
        .child(list("fg").absolute(40.0, 0.0).size(160.0, 200.0))
}

#[test]
fn background_latched_scroll_never_rearms_hold_over_overlapping_foreground_viewport() {
    let mut rt = Runtime::new((), overlapping_viewports, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(1.0 / 120.0);
    let bg_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("bg")).unwrap().id;
    let fg_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("fg")).unwrap().id;
    assert_eq!(rt.scroll_at(20.0, 110.0), Some(bg_id));
    assert_eq!(rt.scroll_at(100.0, 110.0), Some(fg_id));

    // 1. Latched phased wheel on background `bg` must not re-arm a released hold while pointer is over `fg`.
    rt.wheel_began();
    rt.wheel(20.0, 110.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scroll.scrolls[&bg_id].offset, 40.0);
    assert_eq!(rt.scroll.scrolls[&fg_id].offset, 0.0);

    rt.pointer_move(100.0, 111.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.pointer.hover_hold().released());

    rt.wheel(100.0, 111.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scroll.scrolls[&bg_id].offset, 80.0, "phased wheel stays latched to bg");
    assert_eq!(rt.scroll.scrolls[&fg_id].offset, 0.0);
    assert!(rt.pointer.hover_hold().released(), "latched bg wheel must not re-arm hold under overlapping fg");
    rt.wheel_ended();

    // 2. Background fling coast on `bg` must not re-arm hold while pointer sits over `fg`.
    rt.fling(20.0, 110.0, -1500.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(100.0, 112.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.pointer.hover_hold().released());
    let mut prev_bg = rt.scroll.scrolls[&bg_id].offset;
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
        let cur_bg = rt.scroll.scrolls[&bg_id].offset;
        assert!(cur_bg > prev_bg, "bg continues coasting in background");
        prev_bg = cur_bg;
        assert!(rt.pointer.hover_hold().released(), "bg coast must not re-arm hold while pointer is over fg");
    }

    // 3. Direct wheel on the topmost overlapping viewport `fg` does re-arm hover hold.
    rt.wheel_began();
    rt.wheel(100.0, 112.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll.scrolls[&fg_id].offset, 40.0);
    assert!(rt.pointer.hover_hold().held() && !rt.pointer.hover_hold().released(), "wheel on fg re-arms hold");
}

#[test]
fn pointer_leave_after_hand_scroll_clears_wake_timer() {
    let mut rt = hovering();
    rt.wheel(100.0, 110.0, -5.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.wake_deadline().is_some(), "hand hold armed wake");

    rt.pointer_leave();
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.wake_deadline(), None, "leaving window clears pending hand-scroll wake");
}
