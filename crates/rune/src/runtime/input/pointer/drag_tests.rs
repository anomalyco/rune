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
