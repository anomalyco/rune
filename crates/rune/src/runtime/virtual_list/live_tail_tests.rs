use super::*;
use crate::{GrowthSpec, ScrollSpec, col, el, motion_gate::{Run, Recording, gate_rows}};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case { Delivery, Room, AnimatedRoom, Resizing, InstantDelivery, GeometryOnly, Narrow, Rewrapping, BelowList, Unpinned, InstantChild }

#[derive(Clone, Copy, PartialEq)]
enum Phase { Waiting, Rewrapping, Delivered }

struct Feed { case: Case, phase: Phase }

fn view(feed: &Feed, _: &mut Cx<Feed>) -> El {
    let delivered = feed.phase == Phase::Delivered;
    let narrow = matches!(feed.case, Case::Narrow | Case::Rewrapping) && feed.phase != Phase::Waiting;
    let label = el().key("label").w(40.0).h(10.0).fill(if delivered { Color::WHITE } else { Color::BLACK });
    let mut content = col().key("content").w_full().pt(if delivered { 12.0 } else { 4.0 }).child(label);
    if feed.case == Case::InstantChild { content = content.instant_changes(); }
    content = content.child_exit(Transition::opacity()).children((!delivered).then(|| el().key("badge").size(10.0, 10.0).fill(Color::WHITE)));
    let pending = col().key("pending").w_full().h(if delivered { 64.0 } else { 48.0 }).arrives_whole().child(content);
    let working = el().key("working").w(40.0).h(20.0).fill(Color::WHITE);
    if matches!(feed.case, Case::Room | Case::AnimatedRoom) {
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(48.0)
            .child(el().key("earlier").w_full().h(320.0))
            .children(delivered.then(|| el().key("arrival").w_full().h(64.0).arrives_whole())).child(working);
        return col().w_full().h_full().child(col().key("viewport").w_full().grow(1.0).min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: true }).child(rows))
            .child(el().key("room").w_full().h(if delivered { 0.0 } else { 40.0 }));
    }
    let stack = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(48.0)
        .child(el().key("earlier").w_full().h(320.0))
        .children(if delivered && feed.case != Case::Resizing { [pending, working] } else { [working, pending] })
        .children((delivered && feed.case == Case::Resizing).then(|| el().key("next").w_full().h(20.0)));
    let view = col().key("viewport").w(if narrow { 200.0 } else { 280.0 }).h(180.0)
        .scroll(ScrollSpec { stick_bottom: feed.case != Case::Unpinned }).child(stack);
    col().w_full().h_full().child(if feed.case == Case::BelowList { view.child(el().key("after").w_full().h(96.0)) } else { view })
}

fn poll(s: &mut Feed, t: f64, tx: &mut Tx) -> bool {
    if s.phase == Phase::Waiting && s.case == Case::Rewrapping && (0.47..0.5).contains(&t) { s.phase = Phase::Rewrapping; return true; }
    if s.phase != Phase::Delivered && t >= 0.5 {
        s.phase = Phase::Delivered;
        match s.case {
            Case::Room | Case::AnimatedRoom => tx.grow_visible_tail_from("rows", "arrival", "room"),
            Case::GeometryOnly => tx.grow_visible_tail("rows"),
            _ => tx.grow_visible_tail_with_ink("rows"),
        }
        // A press in the same frame asks for motion; an explicit instant still lands.
        if s.case == Case::AnimatedRoom { tx.animated(); }
        if s.case == Case::InstantDelivery { tx.instant(); }
        return true;
    }
    false
}

fn record(case: Case) -> Recording {
    let mut rt = Runtime::new(Feed { case, phase: Phase::Waiting }, view, (300.0, 180.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(poll);
    let mut run = Run::new(rt, 120.0);
    run.idle(0.45);
    run.step();
    let growing = matches!(case, Case::Delivery | Case::Resizing | Case::GeometryOnly | Case::InstantChild);
    while run.rt.state.phase != Phase::Delivered { assert!(run.rt.t < 0.6, "delivery did not poll"); run.step(); }
    let row = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("pending"));
    if matches!(case, Case::Room | Case::AnimatedRoom) {
        let room = run.rt.tree.find_slot(|n| n.key.as_deref() == Some("room")).unwrap();
        let first = run.rt.paint.drawn[room][3];
        assert!(first > 0.0 && first < 40.0, "room snapped to {first}");
        let row = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("arrival")).unwrap();
        let remaining = 1.0 - run.rt.motion.grows[&row.id].h / 64.0;
        assert!((first - 40.0 * remaining).abs() < 1.0 / 64.0, "room {first} must follow the drawn row on the first frame");
    }
    if growing {
        let h = run.rt.motion.grows[&row.unwrap().id].h;
        assert!((48.0..64.0).contains(&h), "live row started at {h}");
        if matches!(case, Case::Delivery | Case::Resizing) {
            // A row that only resizes (Resizing) carries its contents' exits like one that moves.
            let badge = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("badge")).expect("the visible badge fades on its row");
            assert!(run.rt.is_exiting(badge.id));
            let label = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("label")).unwrap();
            assert!(run.rt.scene.store().is_animating(label.id, P_FILL));
        }
        if case == Case::GeometryOnly {
            assert!(!run.rt.tree.find_slot(|n| n.named("badge")).is_some(), "geometry-only growth lands child exits");
        }
        if case == Case::InstantChild {
            let label = run.rt.tree.find_slot(|n| n.key.as_deref() == Some("label")).unwrap();
            let group = run.rt.tree.node(label).parent().unwrap();
            assert!((run.rt.paint.drawn[label][1] - run.rt.paint.drawn[group][1] - 12.0).abs() < 0.01, "explicitly instant contents must land within the moving row");
        }
    } else if let Some(row) = row {
        let g = &run.rt.motion.grows[&row.id];
        assert_eq!(g.h, 64.0, "{case:?}: the row should land whole");
        assert!(!g.moving(), "{case:?}: no tail growth work");
    }
    run.play(1.0);
    run.quiet();
    run.step_n(4);
    run.rec
}

#[test]
fn live_tail_motion_gate() {
    // A jump is an error in these two traces. In the instant controls below it's required:
    // check the actual landing height instead of allowlisting jumps in a motion recording.
    gate_rows([Case::Delivery, Case::Room, Case::AnimatedRoom, Case::Resizing, Case::Unpinned].into_iter()
        .map(|case| (format!("live-tail/{case:?}"), Box::new(move || record(case)) as crate::motion_gate::Job)).collect(), &[]);
}

#[test]
fn live_tail_climb_fires_on_growth_settled_once_on_visual_rest() {
    #[derive(Default)]
    struct S {
        lines: usize,
        streaming: bool,
        settled_calls: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let reply = el()
            .key("reply")
            .w_full()
            .h(s.lines as f32 * 22.4)
            .streaming(s.streaming)
            .on_growth_settled(|s: &mut S| s.settled_calls += 1);
        let tail = el().key("tail").w_full().h(36.0);
        let stack = col().key("rows").w_full().growth(GrowthSpec::default()).child(reply).child(tail);
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }
    let mut rt = Runtime::new(S { lines: 1, streaming: true, settled_calls: 0 }, view, (420.0, 260.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for n in 2..=6 {
        rt.update(|s, tx| {
            s.lines = n;
            tx.grow_visible_tail("rows");
        });
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
    }
    rt.update(|s, tx| {
        s.streaming = false;
        tx.grow_visible_tail("rows");
    });
    assert_eq!(rt.state.settled_calls, 0, "must not fire before C^2 climb finishes landing");
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.settled_calls, 1, "must fire exactly once when streaming row lands");
    let row = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("reply")).unwrap();
    let g = &rt.motion.grows[&row.id];
    assert!(!g.moving() && (g.h - g.target).abs() < 1e-3 && g.mask == 0.0, "landed cleanly: {g:?}");
    assert!(!g.linear_edge, "pinned streaming row must use smoothstep (linear_edge == false)");
}

#[test]
fn live_tail_motion_gate_instant_controls() {
    for case in [Case::InstantDelivery, Case::GeometryOnly, Case::Narrow, Case::Rewrapping, Case::BelowList, Case::InstantChild] { record(case); }
}

#[test]
fn live_tail_motion_gate_joined_corner_retargets_on_adjacent_deliveries() {
    fn grouped(accepted: &usize, _: &mut Cx<usize>) -> El {
        let apart = *accepted == 1;
        let second = el().key("second").w_full().h(30.0)
            .corners([10.0, if apart { 10.0 } else { 4.0 }, 10.0, 10.0])
            .opacity(if apart { 0.75 } else { 1.0 });
        let first = el().key("first").w_full().h(30.0);
        let working = el().key("working").w_full().h(20.0);
        let order = match accepted { 0 => [working, first, second], 1 => [first, working, second], _ => [first, second, working] };
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(col().key("rows").w_full()
            .growth(GrowthSpec::default()).virtualize(30.0).child(el().key("earlier").w_full().h(240.0)).children(order))
    }
    let mut rt = Runtime::new(0, grouped, (280.0, 180.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|accepted, t, tx| {
        if t < 0.5 || *accepted == 2 { return false; }
        *accepted += 1;
        tx.grow_visible_tail_with_ink("rows");
        true
    });
    let mut run = Run::new(rt, 60.0);
    while run.rt.state == 0 { assert!(run.rt.t < 0.6); run.step(); }
    let id = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("second")).unwrap().id;
    let radii = |rt: &Runtime<usize>| rt.scene.presented(id).unwrap().radius.0;
    let [tl, first, br, bl] = radii(&run.rt);
    assert_eq!([tl, br, bl], [10.0; 3]);
    assert!(first > 4.0 && first < 6.0, "the corner begins to open: {first}");
    assert_eq!(run.rt.scene.get(id, prop::OPACITY), Some(0.75), "only corners inherit the neighbour's motion");
    run.step();
    assert_eq!(run.rt.state, 2);
    let next = radii(&run.rt)[1];
    assert!(next > 4.0 && (next - first).abs() < 1.0, "retarget from {first}, not the intermediate goal: {next}");
    run.play(1.0);
    assert_eq!(radii(&run.rt), [10.0, 4.0, 10.0, 10.0]);
}

#[test]
fn live_tail_motion_gate_joined_faces_share_their_drawn_and_interactive_seam() {
    fn view(s: &(u8, u8), _: &mut Cx<(u8, u8)>) -> El {
        let split = s.0 == 1;
        let prompt = |key, label, hit| col().key(key).w_full().arrives_whole().joined_row_face(label)
            .pt(if split { 12.0 } else { 4.0 }).pb(if split { 20.0 } else { 0.0 })
            .child(el().key(label).w_full().h(30.0).hit().fill(Color::WHITE).on_press(move |s: &mut (u8,u8)| s.1 = hit));
        let (a,b) = (prompt("a", "top", 1), prompt("b", "bottom", 2));
        let between = el().key("between").w(20.0).h(36.0);
        let order = match s.0 { 0 => [between,a,b], 1 => [a,between,b], _ => [a,b,between] };
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(col().key("rows").w_full()
            .growth(GrowthSpec::default()).virtualize(40.0).child(el().key("older").w_full().h(300.0)).children(order))
    }
    let mut rt = Runtime::new((0,0), view, (280.0,180.0), Env::new(true,1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|s,t,tx| { if t < 0.5 || s.0 == 2 { return false; } s.0 += 1; tx.grow_visible_tail("rows"); true });
    let mut run = Run::new(rt,60.0);
    while run.rt.state.0 == 0 { assert!(run.rt.t < 0.6); run.step(); }
    for step in 0..36 {
        let rect = |key| run.rt.paint.drawn[run.rt.tree.find_slot(|n| n.named(key)).unwrap()];
        let (a,b) = (rect("top"),rect("bottom"));
        assert!((b[1]-a[1]-a[3]-4.0).abs()<0.05, "step {step}: {a:?} {b:?}");
        if step == 4 {
            for (r,hit) in [(a,1),(b,2)] { run.rt.pointer_down(80.0,r[1]+15.0); run.rt.pointer_up(80.0,r[1]+15.0); run.rt.frame(0.0); assert_eq!(run.rt.state.1,hit); }
        }
        run.step();
    }
}

#[test]
fn live_tail_motion_gate_covered_polls_keep_one_request_per_selector() {
    let mut pending = Tx::default();
    for _ in 0..32 {
        let mut poll = Tx::default();
        poll.grow_visible_tail("left/rows");
        poll.grow_visible_tail("right/rows");
        crate::runtime::action::merge(&mut pending, poll);
    }
    assert_eq!(pending.growth_asked(), [("left/rows".into(), false), ("right/rows".into(), false)]);
}

/// A row the visible tail loses glides shut, even in a commit no input caused; an explicit
/// `Tx::instant` still removes it at once. Only an inked live tail holds the row in place to
/// fade first: without ink nothing would show in the held space, so it starts closing at once.
#[test]
fn live_tail_motion_gate_closes_the_rows_it_loses() {
    fn view(gone: &(bool, bool, bool), _: &mut Cx<(bool, bool, bool)>) -> El {
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(30.0)
            .child(el().key("earlier").w_full().h(320.0))
            .children((!gone.0).then(|| el().key("retry").w_full().h(30.0).fill(Color::WHITE)))
            .child(el().key("working").w_full().h(20.0));
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(rows)
    }
    for (instant, ink) in [(false, false), (false, true), (true, true)] {
        let mut rt = Runtime::new((false, ink, instant), view, (280.0, 180.0), Env::new(true, 1.0));
        rt.motion.motion_needs_cause = true;
        rt.poll = Some(|s, t, tx| {
            if t < 0.5 || s.0 { return false; }
            s.0 = true;
            if s.1 { tx.grow_visible_tail_with_ink("rows"); } else { tx.grow_visible_tail("rows"); }
            if s.2 { tx.instant(); }
            true
        });
        let mut run = Run::new(rt, 60.0);
        run.idle(0.45);
        let retry = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("retry")).unwrap().id;
        while !run.rt.state.0 { assert!(run.rt.t < 0.6, "removal did not poll"); run.step(); }
        let h = |rt: &Runtime<(bool, bool, bool)>| rt.motion.grows.get(&retry).map_or(0.0, |g| g.h);
        if instant {
            assert_eq!(h(&run.rt), 0.0, "an explicit instant removes the row at once");
            continue;
        }
        if ink {
            assert!(h(&run.rt) > 29.0, "the held row keeps its space on the first frame: {}", h(&run.rt));
        } else {
            let first = h(&run.rt);
            assert!(first < 30.0 && first > 20.0, "an uninked row starts closing at once, not snaps: {first}");
        }
        run.play(0.3);
        let mid = h(&run.rt);
        assert!(mid > 0.0 && mid < 30.0, "the row glides shut, not snaps: {mid}");
        run.play(1.0);
        assert_eq!(h(&run.rt), 0.0);
    }
}

/// A kept fold row losing its footer to a tray's arriving row follows the same handoff
/// progress as the arrival, so the two land together.
#[test]
fn live_tail_handoff_carries_a_shrinking_fold_row() {
    fn view(delivered: &bool, _: &mut Cx<bool>) -> El {
        let footer = col().key("footer").w_full().fold_glide(rune_motion::Spring::new(0.4, 0.0))
            .child(el().w_full().h(if *delivered { 10.0 } else { 30.0 }));
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(48.0)
            .child(el().key("earlier").w_full().h(320.0)).child(footer)
            .children(delivered.then(|| el().key("arrival").w_full().h(64.0).arrives_whole()))
            .child(el().key("working").w(40.0).h(20.0));
        col().w_full().h_full().child(col().key("viewport").w_full().grow(1.0).min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: true }).child(rows))
            .child(el().key("room").w_full().h(if *delivered { 0.0 } else { 40.0 }))
    }
    let mut rt = Runtime::new(false, view, (300.0, 180.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|s, t, tx| {
        if t < 0.5 || *s { return false; }
        *s = true;
        tx.grow_visible_tail_from("rows", "arrival", "room");
        true
    });
    let mut run = Run::new(rt, 120.0);
    run.idle(0.45);
    while !run.rt.state { assert!(run.rt.t < 0.6, "delivery did not poll"); run.step(); }
    for step in 0..30 {
        let id = |key| run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().id;
        let (arrival, footer) = (run.rt.motion.grows[&id("arrival")].h, run.rt.motion.grows[&id("footer")].h);
        let left = 1.0 - arrival / 64.0;
        assert!((footer - (10.0 + 20.0 * left)).abs() < 1.0 / 32.0, "step {step}: footer {footer} must follow the arrival {arrival}");
        run.step();
    }
}

/// A row the visible tail loses under an unprompted commit holds its space before it closes,
/// and the clock stays awake for the whole hold and collapse. An inked row keeps its visual
/// fading where it stood rather than vanishing on the commit's first frame.
#[test]
fn live_tail_unprompted_close_keeps_the_clock_awake_and_fades_an_inked_row() {
    fn view(gone: &(bool, bool), _: &mut Cx<(bool, bool)>) -> El {
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(30.0)
            .child(el().key("earlier").w_full().h(320.0))
            .children((!gone.0).then(|| el().key("retry").w_full().h(30.0).fill(Color::WHITE)))
            .child(el().key("working").w_full().h(20.0));
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(rows)
    }
    for ink in [false, true] {
        let mut rt = Runtime::new((false, ink), view, (280.0, 180.0), Env::new(true, 1.0));
        rt.motion.motion_needs_cause = true;
        rt.poll = Some(|s, t, tx| {
            if t < 0.5 || s.0 { return false; }
            s.0 = true;
            if s.1 { tx.grow_visible_tail_with_ink("rows"); } else { tx.grow_visible_tail("rows"); }
            true
        });
        let mut run = Run::new(rt, 120.0);
        run.idle(0.45);
        let retry = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("retry")).unwrap().id;
        while !run.rt.state.0 { assert!(run.rt.t < 0.6, "removal did not poll"); run.step(); }
        let h = |rt: &Runtime<(bool, bool)>| rt.motion.grows.get(&retry).map_or(0.0, |g| g.h);
        assert!(run.rt.animating, "ink {ink}: the commit frame leaves the closing row moving");
        if ink {
            let held = h(&run.rt);
            assert!(held > 29.0, "ink {ink}: the row holds its space on frame 0: {held}");
            assert!(run.rt.scene.contains(retry) && run.rt.is_exiting(retry), "ink {ink}: the closed row fades where it stood");
            assert!(run.rt.scene.store().is_animating(retry, prop::PRESENCE), "ink {ink}: its fade runs");
            run.play(0.1);
            assert_eq!(h(&run.rt), held, "ink {ink}: the row still holds at 0.1s");
            assert!(run.rt.animating, "ink {ink}: the hold keeps the clock awake");
            let presence = run.rt.scene.get(retry, prop::PRESENCE);
            assert!(presence.is_some_and(|o| o < 1.0), "ink {ink}: the held row fades: {presence:?}");
        }
        let mut frames = 0;
        while h(&run.rt) > 0.0 {
            assert!(run.rt.animating, "ink {ink}: the clock must stay awake while the row closes (h {})", h(&run.rt));
            run.step();
            frames += 1;
            assert!(frames < 400, "ink {ink}: the row never closed");
        }
        assert!(frames > 4, "ink {ink}: the row glides shut over {frames} frames, not one");
    }
}

/// A tail row that only resizes in place keeps its siblings' order, but it still carries its
/// contents' exits: the badge that leaves it fades instead of unmounting on the first frame.
#[test]
fn live_tail_motion_gate_resizing_in_place_carries_child_exits() {
    fn view(grown: &bool, _: &mut Cx<bool>) -> El {
        let content = col().key("content").w_full().h(if *grown { 44.0 } else { 20.0 })
            .child_exit(Transition::opacity())
            .children((*grown).then(|| el().key("badge").w(10.0).h(10.0).fill(Color::WHITE)));
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(30.0)
            .child(el().key("earlier").w_full().h(320.0))
            .child(el().key("working").w(40.0).h(20.0))
            .child(col().key("pending").w_full().arrives_whole().child(content));
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(rows)
    }
    let mut rt = Runtime::new(true, view, (280.0, 180.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|grown, t, tx| {
        if t < 0.5 || !*grown { return false; }
        *grown = false;
        tx.grow_visible_tail_with_ink("rows");
        true
    });
    let mut run = Run::new(rt, 120.0);
    run.idle(0.45);
    let badge = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("badge")).unwrap().id;
    let pending = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("pending")).unwrap().id;
    let order = |rt: &Runtime<bool>| rt.tree.walk_nodes().map(|(_, n)| n)
        .filter(|n| n.parent().is_some_and(|p| rt.tree.node(p).named("rows")))
        .map(|n| n.key.clone()).collect::<Vec<_>>();
    let before = order(&run.rt);
    while run.rt.state { assert!(run.rt.t < 0.6, "shrink did not poll"); run.step(); }
    assert_eq!(order(&run.rt), before, "no sibling row changed order");
    assert!(run.rt.is_exiting(badge), "the in-place resizing row carries its child's exit");
    assert!(run.rt.scene.store().is_animating(badge, prop::PRESENCE), "the badge fades");
    let target = run.rt.motion.grows[&pending].target;
    assert!(target < 44.0, "the row resized in place: {target}");
    run.play(0.6);
    assert!(!run.rt.tree.find_slot(|n| n.named("badge")).is_some(), "the faded badge unmounts");
}

/// A settled tail row that changes in place without moving or resizing (a Pending label
/// turning into the sent message as the reply arrives under it) still carries its contents'
/// exits under ink: the label fades on its parent's `child_exit` instead of unmounting at full
/// opacity in one frame.
#[test]
fn live_tail_stationary_ink_row_carries_child_exits() {
    fn view(pending: &bool, _: &mut Cx<bool>) -> El {
        let meta = col().key("meta-room").w_full().h(30.0)
            .child_exit(Transition::opacity())
            .children((*pending).then(|| el().key("pending-label").w(40.0).h(10.0).fill(Color::WHITE)));
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(30.0)
            .child(el().key("earlier").w_full().h(320.0))
            .child(col().key("row").w_full().arrives_whole().child(meta))
            .children((!*pending).then(|| el().key("reply").w_full().h(20.0).arrives_whole()));
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(rows)
    }
    let mut rt = Runtime::new(true, view, (280.0, 180.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|pending, t, tx| {
        if t < 0.5 || !*pending { return false; }
        *pending = false;
        tx.grow_visible_tail_with_ink("rows");
        true
    });
    let mut run = Run::new(rt, 120.0);
    run.idle(0.45);
    let label = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("pending-label")).unwrap().id;
    let row = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("row")).unwrap().id;
    let h = run.rt.motion.grows[&row].h;
    while run.rt.state { assert!(run.rt.t < 0.6, "the change did not poll"); run.step(); }
    let g = &run.rt.motion.grows[&row];
    assert!((g.h - h).abs() < 1e-4 && !g.moving(), "the row stays where it was: {} -> {}", h, g.h);
    assert!(run.rt.scene.contains(label) && run.rt.is_exiting(label), "the label leaves on its parent's exit");
    assert!(run.rt.scene.store().is_animating(label, prop::PRESENCE), "and fades");
    run.play(0.6);
    assert!(!run.rt.tree.find_slot(|n| n.named("pending-label")).is_some(), "the faded label unmounts");
}

/// When the viewport shrinks (a dock opens under the list) without an explicit `tail_rooms`
/// handoff, `live_tail` keeps growing new rows while signed negative `Slack` absorbs the
/// viewport edge delta smoothly instead of disabling live growth.
#[test]
fn live_tail_keeps_growing_with_signed_slack_when_dock_opens_without_tail_rooms() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(40.0)
            .child(el().key("earlier").w_full().h(320.0))
            .children((*open).then(|| el().key("arrival").w_full().h(40.0).arrives_whole()))
            .child(el().key("working").w(40.0).h(20.0));
        col().w_full().h_full()
            .child(col().key("viewport").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: true }).child(rows))
            .child(el().key("dock").w_full().h(if *open { 45.0 } else { 0.0 }))
    }
    let mut rt = Runtime::new(false, view, (300.0, 220.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|open, t, tx| {
        if t < 0.5 || *open { return false; }
        *open = true;
        tx.grow_visible_tail_with_ink("rows");
        true
    });
    let mut run = Run::new(rt, 120.0);
    run.idle(0.45);
    run.step();
    while !run.rt.state { assert!(run.rt.t < 0.6, "poll did not fire"); run.step(); }
    let arrival = run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("arrival")).unwrap().id;
    let first_h = run.rt.motion.grows[&arrival].h;
    assert!(first_h > 0.0 && first_h < 40.0, "live_tail must keep growing arrival row despite viewport shrink: {first_h}");
    run.play(1.0);
    let m = crate::motion_gate::metrics(&run.rec);
    assert!(m.max_excursion_pt <= 2.0, "excursion stayed <= 2 pt: {m:?}");
    let vp = run.rt.scroll_viewport("viewport").unwrap();
    assert!(run.rt.scroll.scrolls[&run.rt.tree.node(vp).id].pinned(), "viewport stayed pinned");
}

/// A later commit in the middle of a handoff keeps the heights its rows started from: the
/// fold row goes on following the arrival instead of snapping to a new start.
#[test]
fn live_tail_handoff_keeps_its_rows_across_a_later_commit() {
    fn view(s: &(bool, bool), _: &mut Cx<(bool, bool)>) -> El {
        let footer = col().key("footer").w_full().fold_glide(rune_motion::Spring::new(0.4, 0.0))
            .child(el().w_full().h(if s.0 { 10.0 } else { 30.0 }));
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(48.0)
            .child(el().key("earlier").w_full().h(320.0)).child(footer)
            .children(s.0.then(|| el().key("arrival").w_full().h(64.0).arrives_whole()))
            .child(el().key("working").w(40.0).h(20.0).fill(if s.1 { Color::WHITE } else { Color::BLACK }));
        col().w_full().h_full().child(col().key("viewport").w_full().grow(1.0).min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: true }).child(rows))
            .child(el().key("room").w_full().h(if s.0 { 0.0 } else { 40.0 }))
    }
    let mut rt = Runtime::new((false, false), view, (300.0, 180.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|s, t, tx| {
        if t >= 0.5 && !s.0 {
            s.0 = true;
            tx.grow_visible_tail_from("rows", "arrival", "room");
            return true;
        }
        if t >= 0.55 && s.0 && !s.1 { s.1 = true; return true; }
        false
    });
    let mut run = Run::new(rt, 120.0);
    run.idle(0.45);
    while !run.rt.state.0 { assert!(run.rt.t < 0.6, "delivery did not poll"); run.step(); }
    for step in 0..30 {
        let id = |key| run.rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().id;
        let (arrival, footer) = (run.rt.motion.grows[&id("arrival")].h, run.rt.motion.grows[&id("footer")].h);
        let left = 1.0 - arrival / 64.0;
        assert!((footer - (10.0 + 20.0 * left)).abs() < 1.0 / 32.0, "step {step}: footer {footer} must follow the arrival {arrival}");
        run.step();
    }
    assert!(run.rt.state.1, "the second commit landed mid-handoff");
}

/// `El::ride_bottom` follows its row's presented bottom up to `min_top`, and a row directly in
/// the stack takes no ride from the stack container itself.
#[test]
fn ride_bottom_clamps_at_min_top_and_skips_the_stack() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let lane = col().key("arrival").w_full().arrives_whole()
            .child(el().key("spacer").w_full().h(50.0))
            .child(el().key("status").w(40.0).h(10.0).ride_bottom(45.0));
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(40.0)
            .child(el().key("earlier").w_full().h(320.0))
            .children(open.then_some(lane))
            .child(el().key("working").w(40.0).h(20.0))
            .child(el().key("tail").w(40.0).h(10.0).ride_bottom(0.0));
        col().w_full().h_full().child(col().key("viewport").w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(rows))
    }
    let mut rt = Runtime::new(false, view, (300.0, 220.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|open, t, tx| {
        if t < 0.5 || *open { return false; }
        *open = true;
        tx.grow_visible_tail_with_ink("rows");
        true
    });
    let mut run = Run::new(rt, 120.0);
    run.idle(0.45);
    while !run.rt.state { assert!(run.rt.t < 0.6, "poll did not fire"); run.step(); }
    let at = |rt: &Runtime<bool>, key: &str| rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
    let mut clamped = false;
    for step in 0..120 {
        let h = run.rt.motion.grows[&run.rt.tree.node(at(&run.rt, "arrival")).id].h;
        let dy = run.rt.paint.row_dy[at(&run.rt, "status")];
        clamped |= h < 55.0;
        assert!((dy - (h - 60.0).max(-5.0)).abs() < 1e-3, "step {step}: status rides {dy} for a row at {h}");
        let (tail, working) = (run.rt.paint.row_dy[at(&run.rt, "tail")], run.rt.paint.row_dy[at(&run.rt, "working")]);
        assert!((tail - working).abs() < 1e-3, "step {step}: the tail moves with its stack, not the stack's own height: {tail} vs {working}");
        run.step();
    }
    assert!(clamped, "the row started under min_top's reach");
}

/// A newly mounted `virtual_rows` growth row delivered on an unprompted `0-dt` timer `poll`
/// paints at zero height before `step_growth` advances `g.h`. Neither `land_unseen_entrances`
/// nor `cut_for_enter` may snap its explicit entrance transition on frame 0, and its feather
/// packs positive smoothstep width.
#[test]
fn live_tail_poll_mounted_virtual_row_keeps_entrance_transition_and_smoothstep_feather() {
    fn row_count(mounted: bool) -> usize {
        if mounted { 3 } else { 2 }
    }
    fn row_key(mounted: bool, i: usize) -> &'static str {
        match (mounted, i) {
            (_, 0) => "earlier",
            (true, 1) => "cmd",
            _ => "working",
        }
    }
    fn view(mounted: &bool, _: &mut Cx<bool>) -> El {
        let on = *mounted;
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                row_count(on),
                30.0,
                move |s: &bool, i| row_key(*s, i).into(),
                move |s: &bool, i| match row_key(*s, i) {
                    "earlier" => el().w_full().h(260.0).fill(Color::WHITE),
                    "cmd" => el()
                        .w_full()
                        .h(30.0)
                        .fill(Color::WHITE)
                        .fold_glide(crate::Spring::new(0.26, 0.0))
                        .fold_feather(10.0)
                        .transition(crate::Transition::asymmetric(crate::Transition::opacity(), crate::Transition::identity())),
                    _ => el().w_full().h(24.0).fill(Color::WHITE),
                },
            );
        col().w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(rows)
    }
    let mut rt = Runtime::new(false, view, (300.0, 180.0), Env::new(true, 2.0));
    rt.motion.motion_needs_cause = true;
    rt.poll = Some(|mounted, t, tx| {
        if t < 0.304 {
            if t == 0.0 {
                tx.wake_after(std::time::Duration::from_millis(304));
            }
            return false;
        }
        if *mounted {
            return false;
        }
        *mounted = true;
        tx.grow_visible_tail("rows");
        true
    });
    let mut run = Run::new(rt, 120.0);
    run.idle(0.25);
    while !run.rt.state {
        assert!(run.rt.t < 0.4, "poll did not fire");
        run.step();
    }
    let cmd_idx = run.rt.tree.find_slot(|n| n.key.as_deref() == Some("cmd")).expect("cmd mounted");
    let cmd_id = run.rt.tree.node(cmd_idx).id;
    let op = run.rt.scene.presented(cmd_id).expect("cmd presented").opacity;
    assert!(op > 0.0 && op < 0.85, "explicit opacity entrance must survive poll mount on virtual growth row, got {op}");
    let feather = run.rt.core().growth_feather(cmd_idx);
    assert!(feather > 0.0, "live-tail growth feather must use positive smoothstep width, got {feather}");
    for _ in 0..90 {
        run.step();
    }
    let settled_op = run.rt.scene.presented(cmd_id).expect("cmd presented").opacity;
    assert!((settled_op - 1.0).abs() < 1e-3, "entrance settles cleanly to full opacity, got {settled_op}");
}

/// An exiting element with `El::ride_bottom` (whether exiting directly or nested inside an exiting
/// container) preserves its pre-exit `row_dy` offset so its painted Y stays fixed across exit
/// start—both when exiting from rest (no spurious push from a shrinking ancestor row) and when
/// removed mid-ride (no snap back to `row_dy == 0`).
#[test]
fn exiting_ride_bottom_elements_do_not_receive_growth_row_offset_push() {
    struct State {
        tail_h: f32,
        live: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let lane = col()
            .key("tail")
            .w_full()
            .h(s.tail_h)
            .pt(if s.live { 10.0 } else { 6.0 })
            .child_exit(Transition::opacity())
            .children(s.live.then(|| {
                el().key("status")
                    .w(40.0)
                    .h(10.0)
                    .fill(Color::WHITE)
                    .ride_bottom(f32::MAX)
            }))
            .children(s.live.then(|| {
                col().key("wrapper").w(40.0).h(10.0).child(
                    el().key("nested-status")
                        .w(40.0)
                        .h(10.0)
                        .fill(Color::WHITE)
                        .ride_bottom(7.0),
                )
            }));
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("earlier").w_full().h(60.0))
            .child(lane);
        col().w_full().h_full().child(
            col()
                .key("viewport")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: true })
                .child(rows),
        )
    }
    let at = |rt: &Runtime<State>, key: &str| {
        rt.tree.find_slot(|n| n.key.as_deref() == Some(key))
    };

    for mid_ride in [false, true] {
        let mut rt = Runtime::new(
            State { tail_h: if mid_ride { 59.0 } else { 39.0 }, live: true },
            view,
            (300.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        if mid_ride {
            rt.update(|s, tx| {
                s.tail_h = 39.0;
                tx.animated();
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
        }
        let pre_si = at(&rt, "status").expect("status mounted");
        let pre_ni = at(&rt, "nested-status").expect("nested-status mounted");
        let pre_status_dy = rt.paint.row_dy_at(pre_si);
        let pre_nested_dy = rt.paint.row_dy_at(pre_ni);
        let pre_status_y = rt.paint.drawn[pre_si][1];
        let pre_nested_y = rt.paint.drawn[pre_ni][1];
        if mid_ride {
            assert!(pre_status_dy > 3.0 && pre_nested_dy > 3.0, "must start exit mid-ride: {pre_status_dy}, {pre_nested_dy}");
        } else {
            assert!(pre_status_dy.abs() <= 1e-4 && pre_nested_dy.abs() <= 1e-4);
        }

        rt.update(|s, tx| {
            s.live = false;
            s.tail_h = 31.0;
            tx.animated();
        });
        rt.frame(1.0 / 60.0);

        let tail_id = rt.tree.node(at(&rt, "tail").expect("tail mounted")).id;
        let tail_h = rt.motion.grows[&tail_id].h;
        assert!(tail_h > 31.5, "mid_ride={mid_ride}: tail must stay above 31 pt layout, got {tail_h}");

        let (mut saw_exiting, mut saw_nested) = (false, false);
        for step in 0..8 {
            if let Some(si) = at(&rt, "status") {
                assert!(rt.is_exiting(rt.tree.node(si).id), "mid_ride={mid_ride} step {step}: status exiting");
                saw_exiting = true;
                assert!(
                    (rt.paint.row_dy_at(si) - pre_status_dy).abs() <= 1e-4,
                    "mid_ride={mid_ride} step {step}: status row_dy changed {} -> {}",
                    pre_status_dy,
                    rt.paint.row_dy_at(si),
                );
                assert!(
                    (rt.paint.drawn[si][1] - pre_status_y).abs() <= 1e-3,
                    "mid_ride={mid_ride} step {step}: status painted Y jumped {} -> {}",
                    pre_status_y,
                    rt.paint.drawn[si][1],
                );
            }
            if let Some(ni) = at(&rt, "nested-status") {
                assert!(rt.core().subtree_exiting(ni), "mid_ride={mid_ride} step {step}: nested exiting");
                saw_nested = true;
                assert!(
                    (rt.paint.row_dy_at(ni) - pre_nested_dy).abs() <= 1e-4,
                    "mid_ride={mid_ride} step {step}: nested row_dy changed {} -> {}",
                    pre_nested_dy,
                    rt.paint.row_dy_at(ni),
                );
                assert!(
                    (rt.paint.drawn[ni][1] - pre_nested_y).abs() <= 1e-3,
                    "mid_ride={mid_ride} step {step}: nested painted Y jumped {} -> {}",
                    pre_nested_y,
                    rt.paint.drawn[ni][1],
                );
            }
            rt.frame(1.0 / 60.0);
        }
        assert!(saw_exiting && saw_nested, "mid_ride={mid_ride}: must observe both exiting status frames");
    }
}
