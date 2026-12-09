use std::time::Duration;

use super::{
    FrameHoldEffect, FrameHoldEvent, FrameHoldState, HoldFacts, MAX_FRAME_HOLD,
    merge_hold_duration, step,
};
use crate::frame::clock::FrameClock;
use crate::window::step_immediate_input_core;
use crate::{Env, Key, KeyEvent, Mods, Runtime, Tx, col, el};

fn step_imm<S: 'static>(
    rt: &mut Runtime<S>,
    clock: &mut FrameClock,
    now: crate::time::Instant,
    compositing: bool,
) -> bool {
    let (core, mut app) = rt.split_mut();
    step_immediate_input_core(true, core, &mut app, clock, now, compositing)
}

fn idle_facts(already_holding: bool) -> HoldFacts {
    HoldFacts {
        drawable: true,
        waiting: false,
        paced: false,
        animating: false,
        window_frame_pending: false,
        idle: !already_holding,
        already_holding,
    }
}

#[test]
fn merge_hold_duration_handles_zero_shortest_and_cap() {
    assert_eq!(merge_hold_duration(None, Duration::ZERO), None);
    assert_eq!(
        merge_hold_duration(Some(Duration::from_millis(8)), Duration::ZERO),
        Some(Duration::from_millis(8))
    );
    assert_eq!(
        merge_hold_duration(Some(Duration::from_millis(12)), Duration::from_millis(5)),
        Some(Duration::from_millis(5))
    );
    assert_eq!(
        merge_hold_duration(Some(Duration::from_millis(5)), Duration::from_millis(12)),
        Some(Duration::from_millis(5))
    );
    assert_eq!(
        merge_hold_duration(None, Duration::from_secs(30)),
        Some(MAX_FRAME_HOLD)
    );
    assert_eq!(
        merge_hold_duration(None, Duration::MAX),
        Some(MAX_FRAME_HOLD)
    );
}

#[test]
fn state_machine_arm_release_tick_and_reset_transitions() {
    let t0 = crate::time::now();
    let mut state = FrameHoldState::Idle;

    // Arming while eligible holds redraw and exposes the deadline.
    let eff = step(
        &mut state,
        FrameHoldEvent::Arm {
            asked: Some(Duration::from_millis(10)),
            can_hold: true,
            now: t0,
        },
    );
    assert!(eff.is_empty());
    assert!(state.is_holding());
    assert_eq!(state.deadline(), Some(t0 + Duration::from_millis(10)));

    // Ticking before expiry keeps holding with no redraw.
    assert!(step(&mut state, FrameHoldEvent::Tick { now: t0 + Duration::from_millis(9) }).is_empty());
    assert!(state.is_holding());

    // Ticking at expiry releases and requests a redraw once.
    let eff = step(&mut state, FrameHoldEvent::Tick { now: t0 + Duration::from_millis(10) });
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![FrameHoldEffect::RequestRedraw]);
    assert_eq!(state, FrameHoldState::Idle);
    assert_eq!(state.deadline(), None);

    // Release while idle is a no-op; release while holding emits one redraw.
    assert!(step(&mut state, FrameHoldEvent::Release).is_empty());
    assert!(step(
        &mut state,
        FrameHoldEvent::Arm {
            asked: Some(Duration::from_millis(10)),
            can_hold: true,
            now: t0,
        },
    )
    .is_empty());
    let eff = step(&mut state, FrameHoldEvent::Release);
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![FrameHoldEffect::RequestRedraw]);
    assert_eq!(state, FrameHoldState::Idle);

    // Re-arming from Holding updates the deadline without emitting a redraw.
    assert!(step(
        &mut state,
        FrameHoldEvent::Arm {
            asked: Some(Duration::from_millis(20)),
            can_hold: true,
            now: t0,
        },
    )
    .is_empty());
    assert!(step(
        &mut state,
        FrameHoldEvent::Arm {
            asked: Some(Duration::from_millis(5)),
            can_hold: true,
            now: t0 + Duration::from_millis(3),
        },
    )
    .is_empty());
    assert_eq!(state.deadline(), Some(t0 + Duration::from_millis(8)));

    // Arm with Duration::ZERO, None, or can_hold=false immediately requests redraw.
    for ev in [
        FrameHoldEvent::Arm { asked: Some(Duration::ZERO), can_hold: true, now: t0 },
        FrameHoldEvent::Arm { asked: None, can_hold: true, now: t0 },
        FrameHoldEvent::Arm { asked: Some(Duration::from_millis(10)), can_hold: false, now: t0 },
    ] {
        let _ = step(
            &mut state,
            FrameHoldEvent::Arm { asked: Some(Duration::from_millis(10)), can_hold: true, now: t0 },
        );
        let eff = step(&mut state, ev);
        assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![FrameHoldEffect::RequestRedraw]);
        assert_eq!(state, FrameHoldState::Idle);
    }

    // Duration::MAX clamps cleanly to MAX_FRAME_HOLD without panicking.
    let eff = step(
        &mut state,
        FrameHoldEvent::Arm { asked: Some(Duration::MAX), can_hold: true, now: t0 },
    );
    assert!(eff.is_empty());
    assert_eq!(state.deadline(), Some(t0 + MAX_FRAME_HOLD));

    // Reset clears without requesting a redraw.
    assert!(step(&mut state, FrameHoldEvent::Reset).is_empty());
    assert_eq!(state, FrameHoldState::Idle);
}

#[test]
fn hold_facts_rejects_animating_paced_waiting_undrawable_and_resizing() {
    let base = idle_facts(false);
    assert!(base.can_hold());
    assert!(idle_facts(true).can_hold());
    assert!(!HoldFacts { drawable: false, ..base }.can_hold());
    assert!(!HoldFacts { waiting: true, ..base }.can_hold());
    assert!(!HoldFacts { paced: true, ..base }.can_hold());
    assert!(!HoldFacts { animating: true, ..base }.can_hold());
    assert!(!HoldFacts { window_frame_pending: true, ..base }.can_hold());
    assert!(!HoldFacts { idle: false, already_holding: false, ..base }.can_hold());
}

#[test]
fn tx_hold_frame_merges_shortest_and_ignores_zero() {
    let mut tx = Tx::default();
    tx.hold_frame(Duration::ZERO);
    assert!(tx.cold().is_none(), "Duration::ZERO must not even box TxCold");
    assert!(!tx.frame_work());

    tx.hold_frame(Duration::from_millis(20));
    tx.hold_frame(Duration::from_millis(6));
    tx.hold_frame(Duration::ZERO);
    assert!(!tx.frame_work(), "hold_frame is host scheduling, not frame work");
    assert_eq!(
        tx.cold().and_then(|c| c.hold_frame),
        Some(Duration::from_millis(6))
    );

    let mut other = Tx::default();
    other.hold_frame(Duration::from_millis(4));
    crate::runtime::action::merge(&mut tx, other);
    assert_eq!(
        tx.cold().and_then(|c| c.hold_frame),
        Some(Duration::from_millis(4))
    );
}

#[test]
fn immediate_keyboard_hold_defers_redraw_until_reply_or_expiry() {
    #[derive(Default)]
    struct State {
        pressed: usize,
        reply: Option<&'static str>,
        hold: Duration,
    }

    let mut rt = Runtime::new(
        State { hold: Duration::from_millis(12), ..Default::default() },
        |_: &State, _| el().size(300.0, 120.0),
        (300.0, 120.0),
        Env::default(),
    );
    rt.on_key = Some(|s, ev, tx| {
        if ev.key == Key::Enter {
            s.pressed += 1;
            tx.hold_frame(s.hold);
            true
        } else {
            false
        }
    });

    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    let mut hold = FrameHoldState::Idle;
    let mut redraws = 0usize;

    // Initial settled frame -> window is idle.
    let animating = rt.frame(0.0);
    assert!(!animating);
    let idle = true;

    // 1. Immediate key press arms a 12ms hold and defers redraw.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    let t_press = t0 + Duration::from_millis(2);
    let can_hold = HoldFacts {
        drawable: true,
        animating: rt.core().animating,
        idle,
        already_holding: hold.is_holding(),
        ..Default::default()
    }
    .can_hold();
    let _ = rt.core_mut().take_hold_frame();
    assert!(step_imm(&mut rt, &mut clock, t_press, false));
    let asked = rt.core_mut().take_hold_frame();
    assert_eq!(asked, Some(Duration::from_millis(12)));
    assert_eq!(rt.state.pressed, 1);

    let eff = step(&mut hold, FrameHoldEvent::Arm { asked, can_hold, now: t_press });
    redraws += eff.into_iter().count();
    assert_eq!(redraws, 0, "immediate press with hold_frame must defer request_redraw");
    assert_eq!(hold.deadline(), Some(t_press + Duration::from_millis(12)));

    // 2. Worker reply arrives at +3ms via update -> releases hold immediately for a single draw.
    let t_reply = t_press + Duration::from_millis(3);
    assert!(rt.update_if(|s, _| {
        s.reply = Some("ready");
        true
    }));
    let reply_asked = rt.core_mut().take_hold_frame();
    let eff = step(
        &mut hold,
        FrameHoldEvent::Arm { asked: reply_asked, can_hold: true, now: t_reply },
    );
    redraws += eff.into_iter().count();
    assert_eq!(redraws, 1, "reply must release hold immediately and request one redraw");
    assert_eq!(hold, FrameHoldState::Idle);
    assert_eq!(hold.deadline(), None);
    let animating = rt.frame(0.003);
    assert!(!animating);
    assert_eq!(rt.state.pressed, 1);
    assert_eq!(rt.state.reply, Some("ready"));

    // 3. Second immediate press with no reply -> expires at deadline and triggers one redraw.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    let t_press2 = t_reply + Duration::from_millis(20);
    let can_hold = HoldFacts {
        drawable: true,
        animating: rt.core().animating,
        idle,
        already_holding: hold.is_holding(),
        ..Default::default()
    }
    .can_hold();
    assert!(step_imm(&mut rt, &mut clock, t_press2, false));
    let asked = rt.core_mut().take_hold_frame();
    let eff = step(&mut hold, FrameHoldEvent::Arm { asked, can_hold, now: t_press2 });
    assert!(eff.is_empty());
    assert!(step(&mut hold, FrameHoldEvent::Tick { now: t_press2 + Duration::from_millis(11) }).is_empty());
    let eff = step(&mut hold, FrameHoldEvent::Tick { now: t_press2 + Duration::from_millis(12) });
    redraws += eff.into_iter().count();
    assert_eq!(redraws, 2, "deadline expiry must release hold and request one redraw");
    assert_eq!(hold, FrameHoldState::Idle);
}

#[test]
fn immediate_pointer_hold_rearms_and_releases_on_non_holding_input() {
    struct State {
        downs: usize,
        ups: usize,
        hold_down: Duration,
        hold_up: Duration,
    }

    let mut rt = Runtime::new(
        State {
            downs: 0,
            ups: 0,
            hold_down: Duration::from_millis(10),
            hold_up: Duration::ZERO,
        },
        |_: &State, _| {
            el().key("btn")
                .size(200.0, 80.0)
                .on_any_press(|s: &mut State, _, _, tx| {
                    s.downs += 1;
                    tx.hold_frame(s.hold_down);
                })
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.ups += 1;
                    tx.hold_frame(s.hold_up);
                })
        },
        (200.0, 80.0),
        Env::default(),
    );

    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    let mut hold = FrameHoldState::Idle;
    rt.frame(0.0);

    // Pointer down holds for 10ms.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    let t1 = t0 + Duration::from_millis(1);
    assert!(step_imm(&mut rt, &mut clock, t1, false));
    let asked = rt.core_mut().take_hold_frame();
    assert!(step(&mut hold, FrameHoldEvent::Arm { asked, can_hold: true, now: t1 }).is_empty());
    assert_eq!(rt.state.downs, 1);
    assert_eq!(hold.deadline(), Some(t1 + Duration::from_millis(10)));

    // Pointer up calls hold_frame(Duration::ZERO) (no-op) -> releases hold immediately.
    rt.pointer_up(20.0, 20.0);
    let t2 = t1 + Duration::from_millis(2);
    assert!(step_imm(&mut rt, &mut clock, t2, false));
    let asked = rt.core_mut().take_hold_frame();
    assert_eq!(asked, None);
    let eff = step(&mut hold, FrameHoldEvent::Arm { asked, can_hold: true, now: t2 });
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![FrameHoldEffect::RequestRedraw]);
    assert_eq!(rt.state.ups, 1);
    assert_eq!(hold, FrameHoldState::Idle);
}

#[test]
fn duration_zero_active_animation_and_batched_draw_never_stall_or_leak() {
    #[derive(Default)]
    struct State {
        hold: Duration,
        toggled: bool,
    }

    let mut rt = Runtime::new(
        State::default(),
        |s: &State, _| {
            col().children([el().key("box").size(if s.toggled { 160.0 } else { 40.0 }, 40.0)])
        },
        (200.0, 80.0),
        Env::default(),
    );
    rt.on_key = Some(|s, ev, tx| {
        if ev.key == Key::Tab {
            s.toggled = !s.toggled;
            tx.hold_frame(s.hold);
            true
        } else {
            false
        }
    });

    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    let mut hold = FrameHoldState::Idle;
    rt.frame(0.0);

    // 1. Duration::ZERO does not hold.
    rt.state.hold = Duration::ZERO;
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    assert!(step_imm(&mut rt, &mut clock, t0 + Duration::from_millis(1), false));
    let asked = rt.core_mut().take_hold_frame();
    assert_eq!(asked, None);
    let eff = step(&mut hold, FrameHoldEvent::Arm { asked, can_hold: true, now: t0 + Duration::from_millis(1) });
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![FrameHoldEffect::RequestRedraw]);
    assert_eq!(hold, FrameHoldState::Idle);
    // Settle the layout before testing the batched draw.
    rt.core_mut().settle_all();
    assert!(!rt.frame(1.0 / 60.0));

    // 2. Normal batched draw runs a handler calling hold_frame(20ms); draw consumes/discards it
    //    and never leaks it to a subsequent immediate dispatch.
    rt.state.hold = Duration::from_millis(20);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    let animating = rt.frame(1.0 / 60.0);
    assert!(animating, "spring animation is now active");
    // Host draw's step_runtime discards any hold_frame latched during a batched draw.
    assert_eq!(rt.core_mut().take_hold_frame(), Some(Duration::from_millis(20)));
    assert_eq!(rt.core_mut().take_hold_frame(), None);

    // 3. While that animation is active, immediate dispatch must not hold.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    let can_hold = HoldFacts {
        drawable: true,
        animating: rt.core().animating,
        idle: false,
        already_holding: hold.is_holding(),
        ..Default::default()
    }
    .can_hold();
    assert!(!can_hold, "active animation must prevent frame hold");
    assert!(step_imm(&mut rt, &mut clock, t0 + Duration::from_millis(20), false));
    let asked = rt.core_mut().take_hold_frame();
    let eff = step(&mut hold, FrameHoldEvent::Arm { asked, can_hold, now: t0 + Duration::from_millis(20) });
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![FrameHoldEffect::RequestRedraw]);
    assert_eq!(hold, FrameHoldState::Idle);
}
