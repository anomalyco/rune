use super::*;
use std::cell::Cell;
use std::time::Duration;
use crate::{Color, Cycle, Tracked, col, el};

#[derive(Default)]
struct State {
    polls: u32,
    views: Cell<u32>,
    value: Tracked<u32>,
    action: u8,
    looping: bool,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    s.views.set(s.views.get() + 1);
    let mut dot = el().size(16.0 + *s.value as f32, 16.0).fill(Color::WHITE).a11y_hidden();
    if s.looping {
        dot = dot.cycle(Cycle {
            period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
            still: 0.5, fps: Cycle::DISPLAY_RATE,
        });
    }
    col().size(200.0, 80.0).child(dot)
}

fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
    s.polls += 1;
    match s.action {
        1 => { *s.value += 1; true }
        2 => { tx.send_key(crate::KeyEvent { key: crate::Key::Tab, mods: crate::Mods::default() }); false }
        3 => { tx.wake_after(Duration::ZERO); false }
        _ => { tx.wake_after(Duration::from_secs(5)); false }
    }
}

fn runtime(looping: bool) -> Runtime<State> {
    let mut rt = Runtime::new(State { looping, ..State::default() }, view, (200.0, 80.0), Env::default());
    rt.wall_start = Some(crate::time::now());
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.poll = Some(poll);
    rt.frame(0.0);
    rt
}

fn wake(rt: &mut Runtime<State>) -> Option<bool> {
    rt.with_scoped_driver(|core, app| core.app_wake(app))
}

#[test]
fn no_op_app_wakes_poll_and_rearm_without_view_layout_or_paint() {
    for looping in [false, true] {
        let mut rt = runtime(looping);
        let before = (rt.state.views.get(), rt.stats.commits, rt.core().paint_count());
        let polls = rt.state.polls;
        for i in 1..=10 {
            rt.frame.test_clock_mut().unwrap().seek(60.0 + 5.0 * f64::from(i));
            assert_eq!(wake(&mut rt), Some(false));
            assert_eq!(rt.wake_deadline(), Some(65.0 + 5.0 * f64::from(i)));
        }
        assert_eq!(rt.state.polls, polls + 10);
        assert_eq!((rt.state.views.get(), rt.stats.commits, rt.core().paint_count()), before);
        if looping {
            rt.core_mut().loop_step(1.0 / 60.0).expect("no-op wakes preserve the loop fast path");
        }
    }
}

#[test]
fn app_wake_changes_input_and_immediate_timers_still_get_a_frame_without_double_polling() {
    for action in [1, 2, 3] {
        let mut rt = runtime(false);
        rt.state.action = action;
        let polls = rt.state.polls;
        assert_eq!(wake(&mut rt), Some(true), "action {action}");
        assert_eq!(rt.state.polls, polls + 1);
        rt.frame(0.0);
        assert_eq!(rt.state.polls, polls + 1, "the wake poll stands for its frame: action {action}");
        assert!(!rt.has_pending_input());
        if action == 1 { assert_eq!(*rt.state.value, 1); }
    }
}

#[test]
fn app_wake_does_not_skip_preexisting_frame_work() {
    let mut rt = runtime(true);
    rt.update(|s, _| *s.value += 1);
    let polls = rt.state.polls;
    assert_eq!(wake(&mut rt), None);
    assert_eq!(rt.state.polls, polls);
    assert!(rt.core_mut().loop_step(1.0 / 60.0).is_err());
}
