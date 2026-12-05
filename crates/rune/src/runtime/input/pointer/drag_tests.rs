use crate::el::{Drag, El, Phase, ScrollSpec, col, el, text};
use crate::{
    Cx, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, PointerButton, Runtime,
    SwipeEdge, TouchPhase,
};

#[derive(Default)]
struct DragLog {
    ups: Vec<(bool, bool)>,
    all: Vec<(Phase, bool, bool)>,
    escapes: usize,
    modal: bool,
    show: bool,
}

impl DragLog {
    fn shown() -> Self {
        Self { show: true, ..Default::default() }
    }
}

fn plain_view(s: &DragLog, _: &mut Cx<DragLog>) -> El {
    let mut root = col().w_full().h_full().focusable(true).on_key(|s: &mut DragLog, ev, _| {
        if ev.key == Key::Escape {
            s.escapes += 1;
            return true;
        }
        false
    });
    if s.show {
        root = root.child(
            el().key("box")
                .size(200.0, 200.0)
                .on_drag(|s: &mut DragLog, d: &mut Drag, _| {
                    s.all.push((d.phase, d.cancelled(), d.escaped()));
                    if d.phase == Phase::Up {
                        s.ups.push((d.cancelled(), d.escaped()));
                    }
                })
                .pointer_buttons([PointerButton::Secondary]),
        );
    }
    if s.modal {
        root = root.child(
            col().key("dialog")
                .size(120.0, 80.0)
                .child(el().key("ok").size(40.0, 20.0).focusable(true))
                .modal(true, |s: &mut DragLog| s.modal = false),
        );
    }
    root
}

fn run_drag(end: impl FnOnce(&mut Runtime<DragLog>)) -> DragLog {
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(80.0, 50.0);
    end(&mut rt);
    rt.frame(1.0 / 60.0);
    rt.state
}

fn physical_escape(pressed: bool) -> PhysicalInput {
    PhysicalInput::Key {
        key: PhysicalKeyCode::Escape,
        mods: Mods::default(),
        pressed,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    }
}

#[test]
fn normal_release_is_neither_cancelled_nor_escaped() {
    let st = run_drag(|rt| rt.pointer_up(80.0, 50.0));
    assert_eq!(
        st.all,
        [
            (Phase::Down, false, false),
            (Phase::Move, false, false),
            (Phase::Up, false, false),
        ]
    );
    assert_eq!(st.ups, [(false, false)]);
}

#[test]
fn escape_paths_mark_drag_cancelled_and_escaped_and_consume_key() {
    // 1. Logical Runtime::key(Escape) mid-drag.
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(80.0, 50.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, true)]);
    assert_eq!(rt.state.escapes, 0, "Escape cancelling a drag is consumed before key handlers");
    // Releasing the button afterwards delivers no second Up.
    rt.pointer_up(80.0, 50.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, true)]);

    // 2. Escape pressed before any pointer_move (stationary press).
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, true)]);

    // 3. Physical input (headless / no logical fallback).
    let st = run_drag(|rt| rt.physical_input(physical_escape(true)));
    assert_eq!(st.ups, [(true, true)]);
    assert_eq!(st.escapes, 0);

    // 4. Native physical_key_input (physical + logical fallback).
    let st = run_drag(|rt| {
        rt.physical_key_input(
            physical_escape(true),
            KeyEvent { key: Key::Escape, mods: Mods::default() },
            None,
        );
    });
    assert_eq!(st.ups, [(true, true)]);
    assert_eq!(st.escapes, 0);

    // 5. Escape release (pressed: false) does not cancel a held drag.
    let st = run_drag(|rt| {
        rt.physical_input(physical_escape(false));
        rt.pointer_up(80.0, 50.0);
    });
    assert_eq!(st.ups, [(false, false)]);

    // 6. Secondary-button drag cancelled by Escape.
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.secondary_down(50.0, 50.0);
    rt.pointer_move(80.0, 50.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, true)]);
}

#[test]
fn non_escape_cancellations_are_cancelled_but_not_escaped() {
    // 1. cancel_pointer
    assert_eq!(run_drag(|rt| rt.cancel_pointer()).ups, [(true, false)]);

    // 2. Window focus lost
    assert_eq!(run_drag(|rt| rt.window_focus(false)).ups, [(true, false)]);

    // 3. Lost release
    assert_eq!(run_drag(|rt| rt.pointer_release_lost(80.0, 50.0)).ups, [(true, false)]);

    // 4. Second primary press while drag is held (old drag cancelled without escape; new drag ends normally)
    let st = run_drag(|rt| {
        rt.pointer_down(60.0, 60.0);
        rt.pointer_up(60.0, 60.0);
    });
    assert_eq!(st.ups, [(true, false), (false, false)]);

    // 5. Modal opening mid-drag
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(80.0, 50.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s: &mut DragLog, _| s.modal = true);
    rt.frame(2.0 / 60.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, false)]);

    // 6. Element unmounting mid-drag
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(80.0, 50.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s: &mut DragLog, _| s.show = false);
    rt.frame(2.0 / 60.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, false)]);
}

#[test]
fn touch_drag_distinguishes_escape_from_touch_cancel_and_scroll_takeover() {
    // 1. Touch drag cancelled by system TouchPhase::Cancelled -> (true, false).
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 80.0, 50.0, 0.01);
    rt.touch(1, TouchPhase::Cancelled, 80.0, 50.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, false)]);

    // 2. Touch drag cancelled by Escape -> (true, true).
    let mut rt = Runtime::new(DragLog::shown(), plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 80.0, 50.0, 0.01);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, true)]);
    rt.touch(1, TouchPhase::Ended, 80.0, 50.0, 0.02);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.ups, [(true, true)]);

    // 3. Touch drag yielded to vertical scroll pan -> (true, false).
    fn scroll_view(_: &Vec<(bool, bool)>, _: &mut Cx<Vec<(bool, bool)>>) -> El {
        col().key("list").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).children(
            (0..20).map(|i| {
                el().key(format!("row{i}"))
                    .w_full()
                    .h(40.0)
                    .on_drag(|ups: &mut Vec<(bool, bool)>, d: &mut Drag, _| {
                        if d.phase == Phase::Up {
                            ups.push((d.cancelled(), d.escaped()));
                        }
                    })
                    .touch_drag_axis(true)
            }),
        )
    }
    let mut rt = Runtime::new(Vec::new(), scroll_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(2, TouchPhase::Started, 100.0, 120.0, 0.0);
    for i in 1..=5 {
        rt.touch(2, TouchPhase::Moved, 100.0 + i as f32, 120.0 - 15.0 * i as f32, i as f64 * 0.01);
    }
    rt.touch(2, TouchPhase::Ended, 105.0, 45.0, 0.06);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, [(true, false)]);
}

#[test]
fn edge_drag_distinguishes_escape_from_other_cancellations_and_normal_end() {
    #[derive(Default)]
    struct EdgeLog {
        ups: Vec<(bool, bool)>,
        show: bool,
    }
    fn edge_view(s: &EdgeLog, _: &mut Cx<EdgeLog>) -> El {
        let mut root = col().size(200.0, 200.0);
        if s.show {
            root = root.child(
                col().key("drawer").size(200.0, 200.0).on_edge_drag(
                    SwipeEdge::Left,
                    20.0,
                    |s: &mut EdgeLog, d: &mut Drag, _| {
                        if d.phase == Phase::Up {
                            s.ups.push((d.cancelled(), d.escaped()));
                        }
                    },
                ),
            );
        }
        root
    }

    let run = |end: fn(&mut Runtime<EdgeLog>)| -> Vec<(bool, bool)> {
        let mut rt = Runtime::new(
            EdgeLog { ups: Vec::new(), show: true },
            edge_view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.touch(1, TouchPhase::Started, 5.0, 100.0, 0.0);
        rt.touch(1, TouchPhase::Moved, 40.0, 100.0, 0.01);
        rt.frame(1.0 / 60.0);
        end(&mut rt);
        rt.frame(2.0 / 60.0);
        rt.state.ups
    };

    assert_eq!(run(|rt| rt.touch(1, TouchPhase::Ended, 60.0, 100.0, 0.02)), [(false, false)]);
    assert_eq!(run(|rt| rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() })), [(true, true)]);
    assert_eq!(
        run(|rt| rt.physical_key_input(
            physical_escape(true),
            KeyEvent { key: Key::Escape, mods: Mods::default() },
            None,
        )),
        [(true, true)]
    );
    assert_eq!(run(|rt| rt.touch(1, TouchPhase::Cancelled, 40.0, 100.0, 0.02)), [(true, false)]);
    assert_eq!(run(|rt| rt.cancel_pointer()), [(true, false)]);
    assert_eq!(run(|rt| rt.window_focus(false)), [(true, false)]);
    assert_eq!(
        run(|rt| {
            rt.update(|s: &mut EdgeLog, _| s.show = false);
            rt.frame(1.5 / 60.0);
        }),
        [(true, false)]
    );
}

#[test]
fn escape_ending_selection_drag_does_not_taint_earlier_cancelled_drag_in_same_frame() {
    fn view(_: &Vec<(bool, bool)>, _: &mut Cx<Vec<(bool, bool)>>) -> El {
        col().size(200.0, 200.0)
            .child(el().key("box").size(200.0, 80.0).on_drag(|ups: &mut Vec<(bool, bool)>, d: &mut Drag, _| {
                if d.phase == Phase::Up {
                    ups.push((d.cancelled(), d.escaped()));
                }
            }))
            .child(text("selectable line for drag test").key("txt").selectable(true).size(200.0, 40.0))
    }
    let mut rt = Runtime::new(Vec::new(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Cancel an on_drag via cancel_pointer (escaped = false), then before the next frame start a
    // text selection drag and cancel it with Escape. The queued on_drag Up must stay escaped = false.
    rt.pointer_down(40.0, 40.0);
    rt.pointer_move(80.0, 40.0);
    rt.cancel_pointer();
    rt.pointer_down(20.0, 95.0);
    rt.pointer_move(100.0, 95.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, [(true, false)]);
}

#[test]
fn drag_data_xy_carries_across_phases_and_resets_on_new_drag() {
    #[derive(Default)]
    struct S {
        start: [f32; 2],
        seen: Vec<(Phase, [f32; 2], bool)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let start = s.start;
        el().key("box").size(200.0, 200.0).on_drag(move |s: &mut S, d: &mut Drag, _| {
            if d.phase == Phase::Down {
                s.seen.push((d.phase, d.data_xy(), d.cancelled()));
                d.set_data_xy(start);
            } else {
                s.seen.push((d.phase, d.data_xy(), d.cancelled()));
                if d.phase == Phase::Move {
                    s.start = [999.0, 999.0];
                }
            }
        })
    }

    let mut rt = Runtime::new(S { start: [12.0, -7.0], seen: Vec::new() }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.016);
    rt.pointer_move(70.0, 55.0);
    rt.frame(0.032);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.048);
    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, [0.0, 0.0], false),
            (Phase::Move, [12.0, -7.0], false),
            (Phase::Up, [12.0, -7.0], true),
        ]
    );

    // Next drag starts fresh at [0.0, 0.0] on Down and carries the new value.
    rt.update(|s, _| {
        s.seen.clear();
        s.start = [-3.0, 25.0];
    });
    rt.frame(0.064);
    rt.pointer_down(40.0, 40.0);
    rt.pointer_move(50.0, 60.0);
    rt.pointer_up(50.0, 60.0);
    rt.frame(0.080);
    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, [0.0, 0.0], false),
            (Phase::Move, [-3.0, 25.0], false),
            (Phase::Up, [-3.0, 25.0], false),
        ]
    );
}

#[test]
fn drag_press_mods_survives_same_batch_modifier_release_and_mid_drag_changes() {
    #[derive(Default)]
    struct S {
        seen: Vec<(Phase, Mods, Mods)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("track").size(200.0, 200.0).on_drag(|s: &mut S, d: &mut Drag, tx| {
            s.seen.push((d.phase, d.press_mods(), tx.mods()));
        })
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };
    let all = Mods { shift: true, cmd: true, alt: true, ctrl: true, logo: true };

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Same frame batch: Shift pressed, pointer_down, Shift released before frame().
    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.pointer_down(40.0, 40.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.0);

    // Mid-drag modifier changes update live tx.mods() without altering press_mods().
    rt.physical_input(PhysicalInput::Modifiers(ctrl_alt));
    rt.pointer_move(80.0, 40.0);
    rt.frame(0.016);

    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.pointer_up(80.0, 40.0);
    rt.frame(0.032);

    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, shift, Mods::default()),
            (Phase::Move, shift, ctrl_alt),
            (Phase::Up, shift, Mods::default()),
        ]
    );

    // All five modifier flags round-trip across a fresh press with a same-batch clear.
    rt.state.seen.clear();
    rt.physical_input(PhysicalInput::Modifiers(all));
    rt.pointer_down(40.0, 40.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.pointer_up(40.0, 40.0);
    rt.frame(0.048);
    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, all, Mods::default()),
            (Phase::Up, all, Mods::default()),
        ]
    );

    // Next unmodified press resets press_mods() to default.
    rt.state.seen.clear();
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    rt.frame(0.064);
    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, Mods::default(), Mods::default()),
            (Phase::Up, Mods::default(), Mods::default()),
        ]
    );
}

#[test]
fn drag_press_mods_survives_same_batch_physical_observation() {
    #[derive(Default)]
    struct S {
        seen: Vec<(Phase, Mods, Mods)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("box").size(200.0, 200.0).on_drag(|s: &mut S, d: &mut Drag, tx| {
            s.seen.push((d.phase, d.press_mods(), tx.mods()));
        })
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Native/web host path: Modifiers arrive through physical_observation.
    let _ = rt.physical_observation(PhysicalInput::Modifiers(shift));
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(70.0, 50.0);
    rt.pointer_up(70.0, 50.0);
    let _ = rt.physical_observation(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.0);

    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, shift, Mods::default()),
            (Phase::Move, shift, Mods::default()),
            (Phase::Up, shift, Mods::default()),
        ]
    );
}

#[test]
fn drag_press_mods_preserved_on_repeat_escape_and_focus_loss() {
    #[derive(Default)]
    struct S {
        seen: Vec<(Phase, bool, bool, bool, Mods)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("box").size(200.0, 200.0).on_drag(|s: &mut S, d: &mut Drag, tx| {
            s.seen.push((d.phase, tx.drag_repeat(), d.cancelled(), d.escaped(), d.press_mods()));
            if d.phase == Phase::Down {
                tx.drag_repeat_after(std::time::Duration::from_millis(100));
            }
        })
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.pointer_down(50.0, 50.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.0);
    // Advance past the 100 ms drag repeat delay with modifiers cleared.
    rt.frame(0.15);
    // Cancel via Escape.
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::Escape,
        mods: Mods::default(),
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    });
    rt.frame(0.016);

    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, false, false, false, shift),
            (Phase::Move, true, false, false, shift),
            (Phase::Up, false, true, true, shift),
        ]
    );

    // FocusLost + cancel_pointer in the same batch still delivers press_mods().
    rt.state.seen.clear();
    let alt = Mods { alt: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.pointer_down(50.0, 50.0);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.cancel_pointer();
    rt.frame(0.016);
    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, false, false, false, alt),
            (Phase::Up, false, true, false, alt),
        ]
    );
}

#[test]
fn drag_press_mods_for_secondary_and_middle_buttons() {
    #[derive(Default)]
    struct S {
        seen: Vec<(PointerButton, Phase, Mods)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad")
            .size(200.0, 200.0)
            .pointer_buttons([PointerButton::Secondary, PointerButton::Middle])
            .on_drag(|s: &mut S, d: &mut Drag, tx| {
                s.seen.push((tx.button(), d.phase, d.press_mods()));
            })
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.secondary_down(50.0, 50.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.secondary_up(60.0, 50.0);
    rt.frame(0.0);

    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.button_down(50.0, 50.0, PointerButton::Middle);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.button_up(60.0, 50.0, PointerButton::Middle);
    rt.frame(0.0);

    assert_eq!(
        rt.state.seen,
        [
            (PointerButton::Secondary, Phase::Down, shift),
            (PointerButton::Secondary, Phase::Move, shift),
            (PointerButton::Secondary, Phase::Up, shift),
            (PointerButton::Middle, Phase::Down, alt),
            (PointerButton::Middle, Phase::Move, alt),
            (PointerButton::Middle, Phase::Up, alt),
        ]
    );
}

#[test]
fn drag_press_mods_preserved_on_claims_drag_axis_handoff() {
    #[derive(Default)]
    struct S {
        seen: Vec<(Phase, Mods)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().key("pager")
            .size(200.0, 120.0)
            .claims_drag_axis(true)
            .drag_threshold(4.0)
            .on_drag(|s: &mut S, d: &mut Drag, _| {
                s.seen.push((d.phase, d.press_mods()));
            })
            .child(el().key("card").size(100.0, 120.0).on_press(|_: &mut S| {}))
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.pointer_move(20.0, 60.0);
    rt.pointer_down(20.0, 60.0);
    // Release Shift before the horizontal move crosses the claim threshold.
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.pointer_move(40.0, 60.0);
    rt.pointer_up(40.0, 60.0);
    rt.frame(0.0);

    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, shift),
            (Phase::Move, shift),
            (Phase::Up, shift),
        ]
    );
}

#[test]
fn edge_drag_press_mods_captured_at_touch_start() {
    #[derive(Default)]
    struct S {
        seen: Vec<(Phase, bool, Mods)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).on_edge_drag(SwipeEdge::Left, 20.0, |s: &mut S, d: &mut Drag, _| {
            s.seen.push((d.phase, d.cancelled(), d.press_mods()));
        })
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Start touch while Shift is held, release Shift before crossing TOUCH_SLOP.
    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.touch(1, TouchPhase::Started, 5.0, 100.0, 0.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.touch(1, TouchPhase::Moved, 40.0, 100.0, 0.02);
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.touch(1, TouchPhase::Moved, 60.0, 100.0, 0.04);
    rt.touch(1, TouchPhase::Ended, 60.0, 100.0, 0.06);
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.seen.is_empty());
    assert!(rt.state.seen.iter().all(|&(_, cancelled, mods)| !cancelled && mods == shift), "{:?}", rt.state.seen);
    assert_eq!(rt.state.seen.first().map(|e| e.0), Some(Phase::Down));
    assert_eq!(rt.state.seen.last().map(|e| e.0), Some(Phase::Up));

    // Cancelled edge drag also preserves press_mods() captured at touch start.
    rt.state.seen.clear();
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.touch(2, TouchPhase::Started, 5.0, 100.0, 0.10);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.touch(2, TouchPhase::Moved, 40.0, 100.0, 0.12);
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.seen.last(), Some(&(Phase::Up, true, alt)));
}

#[test]
fn drag_data_rect_carries_across_phases_and_resets_on_new_drag() {
    #[derive(Default)]
    struct S {
        start: [f32; 4],
        seen: Vec<(Phase, [f32; 4], bool)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let start = s.start;
        el().key("box").size(200.0, 200.0).on_drag(move |s: &mut S, d: &mut Drag, _| {
            if d.phase == Phase::Down {
                s.seen.push((d.phase, d.data_rect(), d.cancelled()));
                d.set_data_rect(start);
            } else {
                s.seen.push((d.phase, d.data_rect(), d.cancelled()));
                if d.phase == Phase::Move {
                    s.start = [999.0; 4];
                }
            }
        })
    }

    let mut rt = Runtime::new(
        S { start: [400.0, 300.0, 12.0, -7.0], seen: Vec::new() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.016);
    rt.pointer_move(70.0, 55.0);
    rt.frame(0.032);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.048);
    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, [0.0; 4], false),
            (Phase::Move, [400.0, 300.0, 12.0, -7.0], false),
            (Phase::Up, [400.0, 300.0, 12.0, -7.0], true),
        ]
    );

    rt.update(|s, _| {
        s.seen.clear();
        s.start = [280.0, 220.0, -3.0, 25.0];
    });
    rt.frame(0.064);
    rt.pointer_down(40.0, 40.0);
    rt.pointer_move(50.0, 60.0);
    rt.pointer_up(50.0, 60.0);
    rt.frame(0.080);
    assert_eq!(
        rt.state.seen,
        [
            (Phase::Down, [0.0; 4], false),
            (Phase::Move, [280.0, 220.0, -3.0, 25.0], false),
            (Phase::Up, [280.0, 220.0, -3.0, 25.0], false),
        ]
    );
}

#[test]
fn mirror_in_rtl_swaps_diagonal_resize_cursors_only_in_rtl() {
    use crate::{Cursor, Direction};

    fn view(rtl: &bool, _: &mut Cx<bool>) -> El {
        let root = col()
            .size(200.0, 120.0)
            .child(el().size(200.0, 30.0).hit().cursor(Cursor::ResizeNwse).mirror_in_rtl())
            .child(el().size(200.0, 30.0).hit().cursor(Cursor::ResizeNesw).mirror_in_rtl())
            .child(el().size(200.0, 30.0).hit().cursor(Cursor::ResizeNwse))
            .child(el().size(200.0, 30.0).hit().cursor(Cursor::Grab).mirror_in_rtl());
        if *rtl { root.dir(Direction::Rtl) } else { root }
    }

    let mut rt = Runtime::new(false, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 15.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse);
    rt.pointer_move(50.0, 45.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNesw);
    rt.pointer_move(50.0, 75.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse);
    rt.pointer_move(50.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::Grab);

    rt.update(|rtl, _| *rtl = true);
    rt.frame(0.016);
    rt.pointer_move(50.0, 15.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNesw);
    rt.pointer_move(50.0, 45.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse);
    rt.pointer_move(50.0, 75.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse, "unmirrored cursor stays physical");
    rt.pointer_move(50.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "non-diagonal cursor stays unchanged");
}
