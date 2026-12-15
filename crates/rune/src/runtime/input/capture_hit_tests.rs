//! `Hit` walked against dev's `hit` (inside, outside, cancelled) and `second` fields, with
//! the window's `left` beside them, through `Held` and `PointerState` as the input routes
//! drive them.
use super::*;
use crate::Phase;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DevHit {
    Inside,
    Outside,
    Cancelled,
}

/// A held press's `hit`, `second` and `left` as dev kept and wrote them; calls nothing of
/// `Hit`'s.
#[derive(Clone, Copy, Debug)]
struct Dev {
    hit: DevHit,
    second: bool,
    left: bool,
}

impl Dev {
    fn new(second: bool) -> Dev { Dev { hit: DevHit::Inside, second, left: false } }
    /// `move_pointer`: only a press no scroll cancelled follows the pointer.
    fn moved(&mut self, inside: bool) {
        if self.hit != DevHit::Cancelled {
            self.hit = if inside { DevHit::Inside } else { DevHit::Outside };
        }
    }
    /// `scroll_cancels_press`.
    fn scroll_cancel(&mut self) {
        self.hit = DevHit::Cancelled;
        self.second = false;
    }
    /// `begin_touch_selection_drag` on a text input. Dev left `second` as it was here; it's read
    /// only with `inside()`, which a cancelled press never is, so folding it away changes nothing.
    fn touch_cancel(&mut self) { self.hit = DevHit::Cancelled; }
    fn inside(&self) -> bool { self.hit == DevHit::Inside && !self.left }
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    MoveIn,
    MoveOut,
    ScrollCancel,
    TouchCancel,
    Leave,
    Return,
}

const ALPHABET: [Ev; 6] = [Ev::MoveIn, Ev::MoveOut, Ev::ScrollCancel, Ev::TouchCancel, Ev::Leave, Ev::Return];

fn drag() -> Drag {
    Drag { phase: Phase::Down, x: 0.0, y: 0.0, w: 10.0, h: 10.0, start_x: 0.0, start_y: 0.0, dx: 0.0, dy: 0.0, data: 0.0, data_xy: [0.0; 2], data_rect: [0.0; 4],
        clicks: 1, cancelled: false, escaped: false, rtl: false, touch: false, window: [0.0, 0.0], screen: None, edge: None,
        press_mods: crate::Mods::default(), velocity: [0.0; 2], time: 0.0, frame_id: 0, telemetry: Default::default() }
}

/// The press as the input routes write it: `move_pointer`'s guarded move, the two cancels,
/// `set_left` for the window.
fn apply(pointer: &mut PointerState, ev: Ev) {
    let moved = |pointer: &mut PointerState, inside: bool| {
        if pointer.press.held().is_some_and(|h| h.hit != Hit::Cancelled)
            && let Some(held) = pointer.press.held_mut()
        {
            held.hit = held.hit.step(HitEvent::Moved { inside });
        }
    };
    match ev {
        Ev::MoveIn => moved(pointer, true),
        Ev::MoveOut => moved(pointer, false),
        Ev::ScrollCancel | Ev::TouchCancel => {
            if let Some(held) = pointer.press.held_mut() { held.hit = held.hit.step(HitEvent::Cancel); }
        }
        Ev::Leave => pointer.set_left(true),
        Ev::Return => pointer.set_left(false),
    }
}

fn apply_dev(dev: &mut Dev, ev: Ev) {
    match ev {
        Ev::MoveIn => dev.moved(true),
        Ev::MoveOut => dev.moved(false),
        Ev::ScrollCancel => dev.scroll_cancel(),
        Ev::TouchCancel => dev.touch_cancel(),
        Ev::Leave => dev.left = true,
        Ev::Return => dev.left = false,
    }
}

/// Everything the routes read of the press: `inside()` (`:active`, the press on release),
/// whether a scroll cancelled it, whether its release pairs as a first click, and whether it is
/// a double press's second.
fn check(pointer: &PointerState, dev: &Dev, seq: &[Ev]) {
    let held = pointer.press_held().expect("still held");
    assert_eq!(held.inside(), dev.inside(), "inside after {seq:?} ({dev:?})");
    assert_eq!(pointer.press_inside(), dev.inside(), "press_inside after {seq:?}");
    assert_eq!(held.hit != Hit::Cancelled, dev.hit != DevHit::Cancelled, "cancelled after {seq:?}");
    assert_eq!(!held.hit.second() && held.inside(), !dev.second && dev.inside(), "pairs as a first click after {seq:?}");
    assert_eq!(held.hit.second() && held.inside(), dev.second && dev.inside(), "double press after {seq:?}");
    assert_eq!(held.left, dev.left, "left after {seq:?}");
}

#[test]
fn a_held_press_s_hit_steps_as_dev_s_hit_and_second_fields_did_on_every_sequence() {
    let mut cases = 0;
    for second in [false, true] {
        fn go(seq: &mut Vec<Ev>, second: bool, cases: &mut usize) {
            *cases += 1;
            let mut pointer = PointerState::new();
            pointer.hold_press(Held::new("p".into(), drag(), PointerButton::Primary, (0.0, 0.0), 0.0, second, None));
            let mut dev = Dev::new(second);
            check(&pointer, &dev, seq);
            for (i, &ev) in seq.iter().enumerate() {
                apply(&mut pointer, ev);
                apply_dev(&mut dev, ev);
                check(&pointer, &dev, &seq[..=i]);
            }
            if seq.len() == 6 { return; }
            for ev in ALPHABET {
                seq.push(ev);
                go(seq, second, cases);
                seq.pop();
            }
        }
        go(&mut Vec::new(), second, &mut cases);
    }
    assert_eq!(cases, 2 * (0..=6u32).map(|n| 6usize.pow(n)).sum::<usize>(), "every sequence walked");
}

#[test]
fn a_cancelled_press_stays_cancelled_and_never_pairs() {
    let hit = Hit::down(true).step(HitEvent::Moved { inside: false }).step(HitEvent::Cancel);
    assert_eq!(hit, Hit::Cancelled);
    assert_eq!(hit.step(HitEvent::Moved { inside: true }), Hit::Cancelled, "moving back on lets nothing through");
    assert!(!hit.inside() && !hit.second());
    assert_eq!(Hit::down(true).step(HitEvent::Moved { inside: false }).step(HitEvent::Moved { inside: true }), Hit::down(true),
        "off and back on keeps the double press");
}

#[test]
fn tx_and_drag_frame_id_agree_within_a_frame_and_advance_monotonically() {
    use crate::el::{El, col, el};
    use crate::{Cx, Env, Runtime, Tx};

    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );
    assert_eq!(Tx::default().frame_id(), 0, "default Tx has frame_id 0");

    #[derive(Default)]
    struct S {
        poll_ids: Vec<u64>,
        any_press_ids: Vec<u64>,
        between_ids: Vec<u64>,
        drags: Vec<(Phase, u64, u64)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 200.0)
            .on_any_press(|s: &mut S, _, _, tx| {
                s.any_press_ids.push(tx.frame_id());
            })
            .child(
                el().key("pad")
                    .size(200.0, 200.0)
                    .on_drag(|s: &mut S, d: &mut Drag, tx| {
                        s.drags.push((d.phase, d.frame_id(), tx.frame_id()));
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.poll = Some(|s, _clock, tx| {
        s.poll_ids.push(tx.frame_id());
        false
    });
    assert_eq!(rt.transaction().frame_id(), 0, "before first frame()");
    rt.update(|s, tx| s.between_ids.push(tx.frame_id()));
    assert_eq!(rt.state.between_ids, [0]);

    // Frame 1: initial commit + poll.
    rt.frame(0.0);
    let f1 = rt.state.poll_ids[0];
    assert_eq!(f1, 1);
    assert_eq!(rt.state.poll_ids, [f1]);
    assert_eq!(rt.transaction().frame_id(), 0, "outside frame after Frame 1");
    rt.update(|s, tx| s.between_ids.push(tx.frame_id()));
    assert_eq!(rt.state.between_ids, [0, 0]);

    // Queue Down + multiple Move events before Frame 2: poll, on_any_press, and every
    // on_drag callback dispatched in Frame 2 must observe the exact same frame_id == 2.
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(35.0, 22.0);
    rt.pointer_move(50.0, 25.0);
    rt.pointer_move(70.0, 30.0);
    rt.frame(1.0 / 60.0);
    let f2 = rt.state.any_press_ids[0];
    assert!(f2 > f1, "frame_id must advance strictly monotonically: {f1} -> {f2}");
    assert_eq!(f2, 2);
    assert_eq!(rt.state.any_press_ids, [f2]);
    assert!(
        rt.state.drags.len() >= 2,
        "expected Down plus at least one Move callback in Frame 2, got {:?}",
        rt.state.drags
    );
    assert_eq!(rt.state.drags[0], (Phase::Down, f2, f2));
    for &(phase, drag_id, tx_id) in &rt.state.drags[1..] {
        assert_eq!(phase, Phase::Move);
        assert_eq!(drag_id, f2, "Move drag.frame_id() must match Frame 2");
        assert_eq!(tx_id, f2, "Move tx.frame_id() must match Frame 2");
    }
    assert!(!rt.state.poll_ids[1..].is_empty());
    assert!(
        rt.state.poll_ids[1..].iter().all(|&id| id == f2),
        "poll inside Frame 2 must observe {f2}, got {:?}",
        rt.state.poll_ids
    );
    assert_eq!(rt.transaction().frame_id(), 0, "outside frame after Frame 2");
    rt.update(|s, tx| s.between_ids.push(tx.frame_id()));
    assert_eq!(rt.state.between_ids, [0, 0, 0]);

    // Frame 3: multiple Move events queued before Frame 3 all observe f3 > f2.
    let drags_before_f3 = rt.state.drags.len();
    let polls_before_f3 = rt.state.poll_ids.len();
    rt.pointer_move(90.0, 35.0);
    rt.pointer_move(110.0, 40.0);
    rt.frame(1.0 / 60.0);
    let f3 = rt.state.drags[drags_before_f3].1;
    assert!(f3 > f2);
    assert_eq!(f3, 3);
    assert!(rt.state.drags.len() > drags_before_f3);
    for &(phase, drag_id, tx_id) in &rt.state.drags[drags_before_f3..] {
        assert_eq!(phase, Phase::Move);
        assert_eq!(drag_id, f3);
        assert_eq!(tx_id, f3);
    }
    assert!(!rt.state.poll_ids[polls_before_f3..].is_empty());
    assert!(rt.state.poll_ids[polls_before_f3..].iter().all(|&id| id == f3));
    assert_eq!(rt.transaction().frame_id(), 0, "outside frame after Frame 3");

    // Frame 4: release observes f4 > f3, and between-frame update returns to 0.
    let drags_before_f4 = rt.state.drags.len();
    rt.pointer_up(110.0, 40.0);
    rt.frame(1.0 / 60.0);
    let f4 = rt.state.drags[drags_before_f4].1;
    assert!(f4 > f3);
    assert_eq!(f4, 4);
    assert_eq!(rt.state.drags[drags_before_f4..], [(Phase::Up, f4, f4)]);
    assert_eq!(rt.transaction().frame_id(), 0, "outside frame after Frame 4");
    rt.update(|s, tx| s.between_ids.push(tx.frame_id()));
    assert_eq!(rt.state.between_ids, [0, 0, 0, 0]);
}

#[test]
fn frame_id_stays_constant_across_timer_substeps_and_covers_headless_handle_updates() {
    use std::time::Duration;

    use crate::el::{El, col, el};
    use crate::{App, AppSpec, Cx, Env, Runtime};

    // 1. A coarse frame(0.1) crossing a headless timer substep deadline exposes the exact same
    //    frame_id to the timer substep poll, final-step poll, and drag callbacks.
    #[derive(Default)]
    struct TimerState {
        armed: bool,
        polls: Vec<(f64, u64)>,
        drags: Vec<(Phase, u64, u64)>,
    }
    fn timer_view(_: &TimerState, _: &mut Cx<TimerState>) -> El {
        el().key("pad").size(200.0, 200.0).on_drag(|s: &mut TimerState, d: &mut Drag, tx| {
            s.drags.push((d.phase, d.frame_id(), tx.frame_id()));
        })
    }
    let mut rt = Runtime::new(TimerState::default(), timer_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.poll = Some(|s, clock, tx| {
        s.polls.push((clock, tx.frame_id()));
        if !s.armed {
            s.armed = true;
            tx.wake_after(Duration::from_millis(20));
        }
        false
    });
    rt.frame(0.0);
    assert_eq!(rt.state.polls, [(0.0, 1)]);
    let seq_after_f1 = rt.frame.frame_seq;

    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(60.0, 30.0);
    rt.frame(0.1);
    assert!(
        rt.frame.frame_seq >= seq_after_f1 + 2,
        "expected timer substep + final step to advance internal frame_seq ({} -> {})",
        seq_after_f1,
        rt.frame.frame_seq
    );
    let f2_polls = &rt.state.polls[1..];
    assert!(
        f2_polls.len() >= 2 && f2_polls.iter().any(|&(c, _)| c < 0.09) && f2_polls.iter().any(|&(c, _)| c >= 0.09),
        "expected both timer substep and target-time polls in frame(0.1), got {:?}",
        f2_polls
    );
    assert!(
        f2_polls.iter().all(|&(_, id)| id == 2),
        "timer substep and final poll must share frame_id 2, got {:?}",
        f2_polls
    );
    assert_eq!(rt.state.drags, [(Phase::Down, 2, 2), (Phase::Move, 2, 2)]);

    rt.pointer_up(60.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, 3, 3)));

    // 2. Headless AppHandle updates drained inside frame() receive the new frame's ID, while
    //    between-frame Runtime::update() calls observe 0.
    #[derive(Default)]
    struct HandleState {
        handle_ids: Vec<u64>,
        poll_ids: Vec<u64>,
        between_ids: Vec<u64>,
    }
    fn handle_view(_: &HandleState, _: &mut Cx<HandleState>) -> El {
        col().size(200.0, 200.0)
    }
    let app = App::new(AppSpec::new("Main", (200.0, 200.0), HandleState::default, handle_view));
    let handle = app.handle();
    let mut hrt = app.headless_runtime((200.0, 200.0), Env::default());
    hrt.poll = Some(|s, _clock, tx| {
        s.poll_ids.push(tx.frame_id());
        false
    });

    hrt.update(|s, tx| s.between_ids.push(tx.frame_id()));
    handle.update(|s, tx| s.handle_ids.push(tx.frame_id()));
    hrt.frame(0.0);
    assert_eq!(hrt.state.handle_ids, [1]);
    assert!(!hrt.state.poll_ids.is_empty() && hrt.state.poll_ids.iter().all(|&id| id == 1));

    hrt.update(|s, tx| s.between_ids.push(tx.frame_id()));
    handle.update(|s, tx| s.handle_ids.push(tx.frame_id()));
    let polls_before_f2 = hrt.state.poll_ids.len();
    hrt.frame(1.0 / 60.0);
    assert_eq!(hrt.state.handle_ids, [1, 2]);
    assert!(
        !hrt.state.poll_ids[polls_before_f2..].is_empty()
            && hrt.state.poll_ids[polls_before_f2..].iter().all(|&id| id == 2)
    );

    hrt.update(|s, tx| s.between_ids.push(tx.frame_id()));
    assert_eq!(hrt.state.between_ids, [0, 0, 0]);
}

#[test]
fn drag_repeat_edge_drag_and_long_press_drag_stamp_live_frame_id() {
    use std::time::Duration;

    use crate::el::{El, col, el};
    use crate::runtime::touch_input::TouchPhase;
    use crate::{Cx, Env, Runtime, SwipeEdge};

    // 1. Action::DragRepeat via tx.drag_repeat_next_frame().
    #[derive(Default)]
    struct RepeatState {
        ticks: Vec<(Phase, bool, u64, u64)>,
    }
    fn repeat_view(_: &RepeatState, _: &mut Cx<RepeatState>) -> El {
        el().key("hold").size(100.0, 100.0).on_drag(|s: &mut RepeatState, d, tx| {
            s.ticks.push((d.phase, tx.drag_repeat(), d.frame_id(), tx.frame_id()));
            if d.phase == Phase::Down || tx.drag_repeat() {
                tx.drag_repeat_next_frame();
            }
        })
    }
    let mut rt = Runtime::new(RepeatState::default(), repeat_view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(30.0, 30.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(30.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.ticks,
        [
            (Phase::Down, false, 2, 2),
            (Phase::Move, true, 3, 3),
            (Phase::Move, true, 4, 4),
            (Phase::Up, false, 5, 5),
        ]
    );

    // 2. El::on_edge_drag.
    #[derive(Default)]
    struct EdgeState {
        events: Vec<(Phase, u64, u64)>,
    }
    fn edge_view(_: &EdgeState, _: &mut Cx<EdgeState>) -> El {
        col().key("root").size(200.0, 200.0).on_edge_drag(
            SwipeEdge::Left,
            20.0,
            |s: &mut EdgeState, d: &mut Drag, tx| {
                s.events.push((d.phase, d.frame_id(), tx.frame_id()));
            },
        )
    }
    let mut edge_rt = Runtime::new(EdgeState::default(), edge_view, (200.0, 200.0), Env::default());
    edge_rt.frame(0.0);
    edge_rt.touch(1, TouchPhase::Started, 5.0, 100.0, 0.0);
    edge_rt.touch(1, TouchPhase::Moved, 40.0, 100.0, 0.02);
    edge_rt.touch(1, TouchPhase::Moved, 75.0, 100.0, 0.04);
    edge_rt.frame(1.0 / 60.0);
    assert!(edge_rt.state.events.len() >= 2);
    assert!(
        edge_rt.state.events.iter().all(|&(_, drag_id, tx_id)| drag_id == 2 && tx_id == 2),
        "all edge drag callbacks in Frame 2 must observe frame_id 2: {:?}",
        edge_rt.state.events
    );
    let edge_before_up = edge_rt.state.events.len();
    edge_rt.touch(1, TouchPhase::Ended, 90.0, 100.0, 0.06);
    edge_rt.frame(1.0 / 60.0);
    assert_eq!(edge_rt.state.events[edge_before_up..], [(Phase::Up, 3, 3)]);

    // 3. El::on_long_press_drag.
    #[derive(Default)]
    struct LongPressState {
        events: Vec<(Phase, u64, u64)>,
    }
    fn lp_view(_: &LongPressState, _: &mut Cx<LongPressState>) -> El {
        col().size(200.0, 200.0).child(
            el().key("card")
                .size(120.0, 120.0)
                .long_press_delay(Duration::from_millis(250))
                .on_long_press_drag(|s: &mut LongPressState, d: &mut Drag, tx| {
                    s.events.push((d.phase, d.frame_id(), tx.frame_id()));
                }),
        )
    }
    let mut lp_rt = Runtime::new(LongPressState::default(), lp_view, (200.0, 200.0), Env::default());
    lp_rt.frame(0.0);
    lp_rt.pointer_down(40.0, 40.0);
    lp_rt.frame(0.25);
    assert_eq!(lp_rt.state.events, [(Phase::Down, 2, 2)]);
    lp_rt.pointer_move(70.0, 50.0);
    lp_rt.frame(1.0 / 60.0);
    lp_rt.pointer_up(70.0, 50.0);
    lp_rt.frame(1.0 / 60.0);
    assert_eq!(
        lp_rt.state.events,
        [
            (Phase::Down, 2, 2),
            (Phase::Move, 3, 3),
            (Phase::Up, 4, 4),
        ]
    );
}
