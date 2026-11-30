use std::cell::Cell;
use std::rc::Rc;

use super::{
    LockPolicy, ProgrammaticEffect, ProgrammaticEvent, ProgrammaticState, step_programmatic,
};
use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, PointerButton,
    PointerButtonEvent, PointerGrab, PointerMode, Runtime, Tx, el, memo,
};

#[test]
fn programmatic_state_machine_transitions_focus_and_idempotence() {
    let mut st = ProgrammaticState::Free;
    assert_eq!(st.requested(), PointerMode::FREE);
    assert_eq!(st.applied(), PointerMode::FREE);

    // Setting FREE while Free is a no-op.
    assert!(step_programmatic(&mut st, ProgrammaticEvent::Set {
        mode: PointerMode::FREE, focused: true, supported: true,
    }).into_iter().next().is_none());
    assert_eq!(st, ProgrammaticState::Free);

    // Setting Locked while unfocused suspends without syncing.
    assert!(step_programmatic(&mut st, ProgrammaticEvent::Set {
        mode: PointerMode::locked(), focused: false, supported: true,
    }).into_iter().next().is_none());
    assert_eq!(st, ProgrammaticState::Suspended { requested: PointerMode::locked() });
    assert_eq!(st.applied(), PointerMode::FREE);

    // Repeating the same mode while unfocused is idempotent.
    assert!(step_programmatic(&mut st, ProgrammaticEvent::Set {
        mode: PointerMode::locked(), focused: false, supported: true,
    }).into_iter().next().is_none());

    // Focus return activates and emits Sync; applied stays FREE until host confirms.
    assert_eq!(
        step_programmatic(&mut st, ProgrammaticEvent::Focus { focused: true, supported: true })
            .into_iter().collect::<Vec<_>>(),
        vec![ProgrammaticEffect::Sync],
    );
    assert_eq!(st, ProgrammaticState::Active { requested: PointerMode::locked(), applied: PointerMode::FREE });

    // Host confirms fallback (X11: Locked -> Confined).
    let fallback = PointerMode { grab: PointerGrab::Confined, hidden: true };
    assert!(step_programmatic(&mut st, ProgrammaticEvent::Applied(fallback)).into_iter().next().is_none());
    assert_eq!(st.applied(), fallback);

    // Calling Set with the same requested mode every frame emits no effect and keeps applied.
    assert!(step_programmatic(&mut st, ProgrammaticEvent::Set {
        mode: PointerMode::locked(), focused: true, supported: true,
    }).into_iter().next().is_none());
    assert_eq!(st.applied(), fallback);

    // Focus loss suspends, drops applied immediately to FREE, and emits Sync.
    assert_eq!(
        step_programmatic(&mut st, ProgrammaticEvent::Focus { focused: false, supported: true })
            .into_iter().collect::<Vec<_>>(),
        vec![ProgrammaticEffect::Sync],
    );
    assert_eq!(st, ProgrammaticState::Suspended { requested: PointerMode::locked() });
    assert_eq!(st.applied(), PointerMode::FREE);

    // Focus return automatically re-arms the saved requested mode.
    assert_eq!(
        step_programmatic(&mut st, ProgrammaticEvent::Focus { focused: true, supported: true })
            .into_iter().collect::<Vec<_>>(),
        vec![ProgrammaticEffect::Sync],
    );
    assert_eq!(st.requested(), PointerMode::locked());

    // Clearing to FREE while active transitions to Free and emits Sync.
    assert_eq!(
        step_programmatic(&mut st, ProgrammaticEvent::Set {
            mode: PointerMode::FREE, focused: true, supported: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![ProgrammaticEffect::Sync],
    );
    assert_eq!(st, ProgrammaticState::Free);

    // Unsupported policy forces Free.
    let _ = step_programmatic(&mut st, ProgrammaticEvent::Set {
        mode: PointerMode::confined(), focused: true, supported: true,
    });
    assert_eq!(
        step_programmatic(&mut st, ProgrammaticEvent::Unsupported).into_iter().collect::<Vec<_>>(),
        vec![ProgrammaticEffect::Sync],
    );
    assert_eq!(st, ProgrammaticState::Free);
}

#[test]
fn headless_runtime_set_pointer_mode_is_noop_and_stays_free() {
    #[derive(Default)]
    struct App {
        cx_seen: Cell<PointerMode>,
        tx_seen: PointerMode,
        want: PointerMode,
    }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        s.cx_seen.set(cx.pointer_mode());
        el().size(100.0, 100.0)
    }
    fn poll(s: &mut App, _: f64, tx: &mut Tx) -> bool {
        tx.set_pointer_mode(s.want);
        s.tx_seen = tx.pointer_mode();
        false
    }

    let mut rt = Runtime::new(App { want: PointerMode::locked(), ..Default::default() }, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.frame(0.0);
    assert_eq!(rt.pointer_mode(), PointerMode::FREE);
    assert_eq!(rt.state.cx_seen.get(), PointerMode::FREE);
    assert_eq!(rt.state.tx_seen, PointerMode::FREE);
    let commits = rt.stats.commits;

    // Setting the same mode every frame in poll costs no view rebuild.
    rt.frame(0.016);
    rt.frame(0.016);
    assert_eq!(rt.stats.commits, commits, "idempotent set_pointer_mode triggers no commits");
    assert_eq!(rt.pointer_mode(), PointerMode::FREE);

    // Raw motion and buttons are ignored while applied mode is FREE.
    rt.pointer_motion(10.0, -5.0);
    rt.pointer_down(50.0, 50.0);
    rt.pointer_up(50.0, 50.0);
    assert_eq!(rt.take_raw_pointer_motion(), [0.0, 0.0]);
    assert!(rt.take_raw_pointer_buttons().is_empty());
}

#[test]
fn applied_mode_updates_cx_tx_and_memo_and_handles_focus_and_fallback() {
    struct App {
        cx_seen: Rc<Cell<PointerMode>>,
        memo_builds: Rc<Cell<usize>>,
        tx_seen: PointerMode,
        want: PointerMode,
    }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let mode = cx.pointer_mode();
        let seen = s.cx_seen.clone();
        let builds = s.memo_builds.clone();
        memo("hud", 0u8, move || {
            builds.set(builds.get() + 1);
            seen.set(mode);
            el().size(100.0, 100.0)
        })
    }
    fn poll(s: &mut App, _: f64, tx: &mut Tx) -> bool {
        tx.set_pointer_mode(s.want);
        s.tx_seen = tx.pointer_mode();
        false
    }

    let cx_seen = Rc::new(Cell::new(PointerMode::FREE));
    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App { cx_seen: cx_seen.clone(), memo_builds: memo_builds.clone(), tx_seen: PointerMode::FREE, want: PointerMode::locked() },
        view,
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.window_focus(true);
    rt.frame(0.0);
    assert_eq!(memo_builds.get(), 1);
    assert_eq!(cx_seen.get(), PointerMode::FREE);

    // Simulate X11 host falling back from Locked to Confined + hidden.
    let x11_fallback = PointerMode { grab: PointerGrab::Confined, hidden: true };
    rt.core_mut().report_applied_pointer_mode(x11_fallback);
    rt.frame(0.016);
    assert_eq!(rt.pointer_mode(), x11_fallback);
    assert_eq!(cx_seen.get(), x11_fallback);
    assert_eq!(rt.state.tx_seen, x11_fallback);
    assert_eq!(memo_builds.get(), 2, "memo rebuilt when Cx::pointer_mode changed");

    // Calling set_pointer_mode(same) and reporting same applied mode does not rebuild memo.
    rt.core_mut().report_applied_pointer_mode(x11_fallback);
    rt.frame(0.016);
    assert_eq!(memo_builds.get(), 2);

    // Focus loss drops applied mode to FREE while keeping requested mode for re-acquire.
    rt.window_focus(false);
    rt.frame(0.016);
    assert_eq!(rt.pointer_mode(), PointerMode::FREE);
    assert_eq!(cx_seen.get(), PointerMode::FREE);
    assert_eq!(rt.state.tx_seen, PointerMode::FREE);
    assert_eq!(rt.core().requested_pointer_mode(), PointerMode::locked());
    assert_eq!(memo_builds.get(), 3);

    // Focus return re-arms Active and host reports Locked back.
    rt.window_focus(true);
    assert_eq!(rt.core().pointer.pointer_lock.programmatic_state(), ProgrammaticState::Active {
        requested: PointerMode::locked(),
        applied: PointerMode::FREE,
    });
    rt.core_mut().report_applied_pointer_mode(PointerMode::locked());
    rt.frame(0.016);
    assert_eq!(rt.pointer_mode(), PointerMode::locked());
    assert_eq!(cx_seen.get(), PointerMode::locked());
    assert_eq!(rt.state.tx_seen, PointerMode::locked());
    assert_eq!(memo_builds.get(), 4);
}

#[test]
fn raw_motion_accumulates_drains_once_and_ignores_invalid() {
    #[derive(Default)]
    struct App {
        motion: [f32; 2],
        second_drain: [f32; 2],
    }
    fn view(_: &App, _: &mut Cx<App>) -> El { el().size(100.0, 100.0) }
    fn poll(s: &mut App, _: f64, tx: &mut Tx) -> bool {
        s.motion = tx.take_raw_pointer_motion();
        s.second_drain = tx.take_raw_pointer_motion();
        false
    }

    let mut rt = Runtime::new(App::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.window_focus(true);
    rt.update(|_, tx| tx.set_pointer_mode(PointerMode::hidden()));
    rt.core_mut().report_applied_pointer_mode(PointerMode::hidden());
    rt.frame(0.0);

    rt.pointer_motion(3.5, -2.0);
    rt.pointer_motion(1.5, 6.0);
    rt.pointer_motion(0.0, 0.0);
    rt.pointer_motion(f32::NAN, 1.0);
    rt.pointer_motion(1.0, f32::INFINITY);
    rt.frame(0.016);

    assert_eq!(rt.state.motion, [5.0, 4.0]);
    assert_eq!(rt.state.second_drain, [0.0, 0.0], "second drain in same turn returns zero");
    assert_eq!(rt.take_raw_pointer_motion(), [0.0, 0.0], "already drained by poll");
}

#[test]
fn locked_diverts_buttons_and_moves_while_confined_and_hidden_keep_hit_testing() {
    #[derive(Default)]
    struct App {
        presses: usize,
        secondary_presses: usize,
        moves: usize,
        escapes: usize,
        buttons_seen: Vec<PointerButtonEvent>,
    }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("btn")
            .size(200.0, 200.0)
            .focusable(true)
            .on_press(|s: &mut App| s.presses += 1)
            .on_secondary_press(|s: &mut App, _, _| s.secondary_presses += 1)
            .on_pointer_move(|s: &mut App, _| s.moves += 1)
            .on_key(|s: &mut App, ev, _| {
                if ev.key == Key::Escape { s.escapes += 1; true } else { false }
            })
    }
    fn poll(s: &mut App, _: f64, tx: &mut Tx) -> bool {
        s.buttons_seen.extend(tx.take_raw_pointer_buttons());
        false
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.window_focus(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("btn", false));
    rt.frame(0.0);

    // 1. Locked mode: buttons & moves divert from elements; Escape still passes through!
    rt.update(|_, tx| tx.set_pointer_mode(PointerMode::locked()));
    rt.core_mut().report_applied_pointer_mode(PointerMode::locked());
    rt.frame(0.0);

    rt.pointer_move(50.0, 50.0);
    rt.pointer_down(50.0, 50.0);
    rt.secondary_down(50.0, 50.0);
    rt.button_down(50.0, 50.0, PointerButton::Middle);
    rt.button_up(50.0, 50.0, PointerButton::Middle);
    rt.secondary_up(50.0, 50.0);
    rt.pointer_up(50.0, 50.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.016);

    assert_eq!(rt.state.presses, 0, "Locked diverts primary press from elements");
    assert_eq!(rt.state.secondary_presses, 0, "Locked diverts secondary press from elements");
    assert_eq!(rt.state.moves, 0, "Locked suppresses element on_pointer_move");
    assert_eq!(rt.state.escapes, 1, "programmatic mode lets Escape pass through to app");
    assert_eq!(rt.state.buttons_seen, vec![
        PointerButtonEvent::down(PointerButton::Primary),
        PointerButtonEvent::down(PointerButton::Secondary),
        PointerButtonEvent::down(PointerButton::Middle),
        PointerButtonEvent::up(PointerButton::Middle),
        PointerButtonEvent::up(PointerButton::Secondary),
        PointerButtonEvent::up(PointerButton::Primary),
    ]);
    rt.state.buttons_seen.clear();

    // 2. X11 fallback (requested Locked, applied Confined + hidden) STILL diverts from elements.
    rt.core_mut().report_applied_pointer_mode(PointerMode { grab: PointerGrab::Confined, hidden: true });
    rt.pointer_down(50.0, 50.0);
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.016);
    assert_eq!(rt.state.presses, 0, "Locked->Confined fallback still diverts from elements");
    assert_eq!(rt.state.buttons_seen.len(), 2);
    rt.state.buttons_seen.clear();

    // 3. Explicit Confined mode keeps normal hit-testing & handlers alongside raw button stream,
    //    including a second button pressed during a drag.
    rt.update(|_, tx| tx.set_pointer_mode(PointerMode::confined()));
    rt.core_mut().report_applied_pointer_mode(PointerMode::confined());
    rt.frame(0.0);

    rt.pointer_move(60.0, 60.0);
    rt.pointer_down(60.0, 60.0);
    rt.secondary_down(60.0, 60.0);
    rt.secondary_up(60.0, 60.0);
    rt.pointer_up(60.0, 60.0);
    rt.button_down(60.0, 60.0, PointerButton::Back);
    rt.button_up(60.0, 60.0, PointerButton::Back);
    rt.frame(0.016);

    assert_eq!(rt.state.presses, 1, "Confined keeps normal on_press");
    assert_eq!(rt.state.secondary_presses, 1, "Confined keeps normal on_secondary_press");
    assert!(rt.state.moves >= 1, "Confined keeps normal on_pointer_move");
    assert_eq!(rt.state.buttons_seen, vec![
        PointerButtonEvent::down(PointerButton::Primary),
        PointerButtonEvent::down(PointerButton::Secondary),
        PointerButtonEvent::up(PointerButton::Secondary),
        PointerButtonEvent::up(PointerButton::Primary),
        PointerButtonEvent::down(PointerButton::Back),
        PointerButtonEvent::up(PointerButton::Back),
    ]);
    rt.state.buttons_seen.clear();

    // Clear key_consumed from the earlier on_key returning true, then verify physical Escape passes through.
    let _ = rt.core_mut().take_key_consumed();
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::Escape,
        pressed: true,
        repeat: false,
        mods: Mods::default(),
        text: None,
        consumed_mods: Mods::default(),
    });
    assert!(!rt.core_mut().take_key_consumed(), "physical Escape not consumed by programmatic mode");
}

#[test]
fn programmatic_confined_coexists_with_declarative_pointer_lock() {
    #[derive(Default)]
    struct App {
        el_motion: [f32; 2],
        raw_motion: [f32; 2],
    }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("cam").size(200.0, 200.0).pointer_lock(|s: &mut App, [dx, dy], _| {
            s.el_motion[0] += dx;
            s.el_motion[1] += dy;
        })
    }
    fn poll(s: &mut App, _: f64, tx: &mut Tx) -> bool {
        let [dx, dy] = tx.take_raw_pointer_motion();
        s.raw_motion[0] += dx;
        s.raw_motion[1] += dy;
        false
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.window_focus(true);
    rt.frame(0.0);

    // Start programmatic Confined mode.
    rt.update(|_, tx| tx.set_pointer_mode(PointerMode::confined()));
    rt.core_mut().report_applied_pointer_mode(PointerMode::confined());
    assert_eq!(rt.core_mut().pointer_grab_desire(true).grab, PointerGrab::Confined);

    // Primary press on El::pointer_lock captures declarative lock and upgrades effective grab to Locked.
    rt.pointer_down(100.0, 100.0);
    assert!(rt.pointer_locked());
    assert_eq!(rt.core_mut().pointer_grab_desire(true).grab, PointerGrab::Locked);
    assert!(rt.core().hides_cursor());

    // Motion feeds both El::pointer_lock and programmatic raw stream.
    rt.pointer_motion(8.0, -3.0);
    rt.frame(0.016);
    assert_eq!(rt.state.el_motion, [8.0, -3.0]);
    assert_eq!(rt.state.raw_motion, [8.0, -3.0]);

    // Escape releases declarative El::pointer_lock and returns effective grab to programmatic Confined.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    assert!(!rt.pointer_locked());
    assert_eq!(rt.core_mut().pointer_grab_desire(true).grab, PointerGrab::Confined);
    assert_eq!(rt.pointer_mode(), PointerMode::confined());
}

#[test]
fn async_and_unsupported_policies_keep_programmatic_mode_free() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(100.0, 100.0) }
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.core_mut().set_pointer_lock_policy(LockPolicy::Async);
    rt.update(|_, tx| tx.set_pointer_mode(PointerMode::locked()));
    assert_eq!(rt.pointer_mode(), PointerMode::FREE);
    assert_eq!(rt.core_mut().pointer_grab_desire(true).programmatic, None);

    rt.core_mut().set_pointer_lock_policy(LockPolicy::Unsupported);
    rt.update(|_, tx| tx.set_pointer_mode(PointerMode::confined()));
    assert_eq!(rt.pointer_mode(), PointerMode::FREE);
    assert_eq!(rt.core_mut().pointer_grab_desire(true).grab, PointerGrab::None);
}
