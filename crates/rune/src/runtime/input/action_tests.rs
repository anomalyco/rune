//! `Tx::input_waiting`: in `poll`, whether user input is queued for this frame's handlers,
//! in headless `Runtime` calls and scripted runs just as in a live window, without setting
//! wall-clock `Tx::input_time` or counting layout/state observers as input.
use std::path::PathBuf;

use crate::file_dialog::FileDialogOptions;
use crate::{
    ClipboardContent, Cx, El, Env, Ime, Key, KeyEvent, MagnifyEvent, Mods, PhysicalInput,
    PhysicalKeyCode, PointerButton, RotateEvent, Runtime, TouchPhase, Tx, WheelEvent, el,
};

#[derive(Default)]
struct Seen {
    polls: Vec<bool>,
    handler_waiting: Vec<bool>,
    handler_times: Vec<Option<crate::time::Instant>>,
    wheels: usize,
    presses: usize,
    keys: usize,
    layout_calls: usize,
    show_box: bool,
}

fn view(s: &Seen, _: &mut Cx<Seen>) -> El {
    let mut root = el()
        .key("root")
        .size(200.0, 200.0)
        .on_window_focus(|_: &mut Seen, _, _| {})
        .on_wheel(|s: &mut Seen, _, tx: &mut Tx| {
            s.wheels += 1;
            s.handler_waiting.push(tx.input_waiting());
            s.handler_times.push(tx.input_time());
            true
        })
        .on_magnify(|s: &mut Seen, _, tx: &mut Tx| {
            s.handler_waiting.push(tx.input_waiting());
            s.handler_times.push(tx.input_time());
            true
        })
        .on_rotate(|s: &mut Seen, _, tx: &mut Tx| {
            s.handler_waiting.push(tx.input_waiting());
            s.handler_times.push(tx.input_time());
            true
        })
        .on_smart_magnify(|s: &mut Seen, _, _, tx: &mut Tx| {
            s.handler_waiting.push(tx.input_waiting());
            s.handler_times.push(tx.input_time());
            true
        })
        .on_key_up(|s: &mut Seen, _, tx: &mut Tx| {
            s.handler_waiting.push(tx.input_waiting());
            s.handler_times.push(tx.input_time());
            true
        })
        .on_drop_files(|s: &mut Seen, _, tx: &mut Tx| {
            s.handler_waiting.push(tx.input_waiting());
            s.handler_times.push(tx.input_time());
        })
        .child(
            el().key("target")
                .size(80.0, 80.0)
                .on_press(|s: &mut Seen, tx: &mut Tx| {
                    s.presses += 1;
                    s.handler_waiting.push(tx.input_waiting());
                    s.handler_times.push(tx.input_time());
                })
                .on_secondary_press(|s: &mut Seen, _, tx: &mut Tx| {
                    s.handler_waiting.push(tx.input_waiting());
                    s.handler_times.push(tx.input_time());
                })
                .on_middle_press(|s: &mut Seen, tx: &mut Tx| {
                    s.handler_waiting.push(tx.input_waiting());
                    s.handler_times.push(tx.input_time());
                })
                .on_hover_change(|s: &mut Seen, _, tx: &mut Tx| {
                    s.handler_waiting.push(tx.input_waiting());
                    s.handler_times.push(tx.input_time());
                })
                .on_pointer_move_local(|s: &mut Seen, _, tx: &mut Tx| {
                    s.handler_waiting.push(tx.input_waiting());
                    s.handler_times.push(tx.input_time());
                })
                .on_layout_tx(|s: &mut Seen, _, _| {
                    s.layout_calls += 1;
                })
                .on_visible(|_: &mut Seen, _, _| {}),
        );
    if s.show_box {
        root = root.child(
            el().key("ephemeral")
                .size(40.0, 40.0)
                .on_hover_change(|_: &mut Seen, _, _| {}),
        );
    }
    root
}

fn app() -> Runtime<Seen> {
    let mut rt = Runtime::new(Seen::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.poll = Some(|s, _, tx| {
        s.polls.push(tx.input_waiting());
        false
    });
    rt.on_key = Some(|s, _, tx| {
        s.keys += 1;
        s.handler_waiting.push(tx.input_waiting());
        s.handler_times.push(tx.input_time());
        true
    });
    rt.frame(0.0);
    // Drain initial layout/visible observer callbacks before testing input.
    rt.frame(0.0);
    rt.state.polls.clear();
    rt.state.handler_waiting.clear();
    rt.state.handler_times.clear();
    rt
}

fn poll_step(rt: &mut Runtime<Seen>) -> bool {
    rt.frame(1.0 / 60.0);
    rt.state.polls.pop().expect("poll ran")
}

#[test]
fn headless_wheel_sets_input_waiting_in_poll() {
    let mut rt = app();
    assert!(!poll_step(&mut rt), "idle frame has no input waiting");

    rt.wheel_xy(20.0, 20.0, 0.0, -24.0);
    assert!(poll_step(&mut rt), "wheel_xy must set tx.input_waiting() in poll");
    assert_eq!(rt.state.wheels, 1);
    assert_eq!(rt.state.handler_waiting, vec![false], "input_waiting is false outside poll");
    assert_eq!(rt.state.handler_times, vec![None], "headless wheel keeps input_time None");

    rt.wheel_event(WheelEvent::new(0.0, -12.0).at(20.0, 20.0));
    assert!(poll_step(&mut rt), "wheel_event must set tx.input_waiting() in poll");
    assert_eq!(rt.state.wheels, 2);

    assert!(!poll_step(&mut rt), "following idle frame clears input_waiting");
}

#[test]
fn headless_input_helpers_set_input_waiting_in_poll() {
    let mut rt = app();
    let (x, y) = rt.find("target").unwrap();

    // Pointer move, press, secondary press, extra button, leave.
    rt.pointer_move(x, y);
    assert!(poll_step(&mut rt), "pointer_move");
    assert!(!poll_step(&mut rt), "idle after pointer_move");

    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    assert!(poll_step(&mut rt), "pointer_down/up");
    assert_eq!(rt.state.presses, 1);

    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    assert!(poll_step(&mut rt), "secondary_down/up");

    rt.button_down(x, y, PointerButton::Middle);
    rt.button_up(x, y, PointerButton::Middle);
    assert!(poll_step(&mut rt), "button_down/up");

    rt.pointer_leave();
    assert!(poll_step(&mut rt), "pointer_leave");

    // Keyboard, physical key, key up, IME, paste.
    let down = KeyEvent { key: Key::Down, mods: Mods::default() };
    rt.key(down.clone());
    assert!(poll_step(&mut rt), "key");

    rt.repeat_key(down.clone());
    assert!(poll_step(&mut rt), "repeat_key");

    let _ = rt.key_up(down.clone());
    assert!(poll_step(&mut rt), "key_up");

    rt.key_with(down.clone(), PhysicalKeyCode::ArrowDown, None);
    assert!(poll_step(&mut rt), "key_with");

    let phys = PhysicalInput::Key { key: PhysicalKeyCode::KeyA, mods: Mods::default(), pressed: true, repeat: false, text: None, consumed_mods: Default::default() };
    rt.physical_input(phys.clone());
    assert!(poll_step(&mut rt), "physical_input");

    rt.physical_key_input(phys, down, Some('a'));
    assert!(poll_step(&mut rt), "physical_key_input");

    rt.ime(Ime::Commit("hi".into()));
    assert!(poll_step(&mut rt), "ime");

    rt.paste("hello");
    assert!(poll_step(&mut rt), "paste");

    rt.paste_content(ClipboardContent::new("rich"));
    assert!(poll_step(&mut rt), "paste_content");

    // Trackpad gestures.
    rt.magnify_event(MagnifyEvent::new(0.2).at(x, y));
    assert!(poll_step(&mut rt), "magnify_event");

    rt.rotate_event(RotateEvent::new(15.0).at(x, y));
    assert!(poll_step(&mut rt), "rotate_event");

    rt.smart_magnify(x, y);
    assert!(poll_step(&mut rt), "smart_magnify");

    // Touch tap.
    rt.touch(1, TouchPhase::Started, x, y, 1.0);
    rt.touch(1, TouchPhase::Ended, x, y, 1.05);
    assert!(poll_step(&mut rt), "touch");

    // File drag and drop.
    rt.drag_files(vec![PathBuf::from("a.txt")], Some((x, y)));
    assert!(poll_step(&mut rt), "drag_files");

    rt.drop_files(vec![PathBuf::from("a.txt")], Some((x, y)));
    assert!(poll_step(&mut rt), "drop_files");

    // File dialog answer.
    rt.update(|_, tx| tx.open_file(FileDialogOptions::default(), |_: &mut Seen, _, _| {}));
    rt.frame(1.0 / 60.0);
    rt.state.polls.clear();
    rt.resolve_file_dialog(None).unwrap();
    assert!(poll_step(&mut rt), "resolve_file_dialog");

    // Accessibility action.
    assert!(rt.accessibility_action("target", rune_a11y::Action::Click, None));
    assert!(poll_step(&mut rt), "accessibility_action");

    // Every handler ran with input_waiting == false and input_time == None.
    assert!(rt.state.handler_waiting.iter().all(|&w| !w), "handlers never see input_waiting");
    assert!(rt.state.handler_times.iter().all(|t| t.is_none()), "headless handlers keep input_time None");
    assert!(!poll_step(&mut rt), "idle frame after all inputs");
}

#[test]
fn scripted_input_sets_input_waiting_in_poll() {
    use crate::tooling::{Kind, script_input};

    let mut rt = app();
    let (x, y) = rt.find("target").unwrap();

    {
        let (core, mut driver) = rt.split_mut();
        assert!(script_input(core, &mut driver, &Kind::Wheel(0.0, -24.0), (x, y)));
    }
    assert!(poll_step(&mut rt), "scripted wheel");

    {
        let (core, mut driver) = rt.split_mut();
        assert!(script_input(core, &mut driver, &Kind::Key(KeyEvent { key: Key::Down, mods: Mods::default() }, false), (0.0, 0.0)));
    }
    assert!(poll_step(&mut rt), "scripted key");

    {
        let (core, mut driver) = rt.split_mut();
        assert!(script_input(core, &mut driver, &Kind::Down, (x, y)));
        assert!(script_input(core, &mut driver, &Kind::Up, (x, y)));
    }
    assert!(poll_step(&mut rt), "scripted press");
    assert!(!poll_step(&mut rt), "idle after scripted input");
}

#[test]
fn non_input_observers_keep_input_waiting_false() {
    let mut rt = Runtime::new(Seen::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.poll = Some(|s, _, tx| {
        s.polls.push(tx.input_waiting());
        false
    });
    // Initial frame queues Layout + Visible observers for the next frame.
    rt.frame(0.0);
    assert_eq!(rt.state.polls, vec![false], "first frame");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.polls, vec![false, false], "layout/visible observer frame");
    assert!(rt.state.layout_calls > 0, "layout observer actually ran");

    // Window focus, finish_composition and FocusLost are not user input.
    rt.window_focus(false);
    rt.finish_composition();
    rt.physical_input(PhysicalInput::FocusLost);
    assert!(!poll_step(&mut rt), "focus loss and finish_composition are not user input");

    rt.window_focus(true);
    assert!(!poll_step(&mut rt), "window focus gain is not user input");

    // Stationary pointer re-hit after layout unmount (observe_since) is not user input.
    rt.update(|s, _| s.show_box = true);
    rt.frame(1.0 / 60.0);
    let (ex, ey) = rt.find("ephemeral").unwrap();
    rt.pointer_move(ex, ey);
    assert!(poll_step(&mut rt), "moving pointer onto ephemeral is input");
    rt.update(|s, _| s.show_box = false);
    // Unmounting queues HoverChange(false) via hover_pruned -> observe_since(queued).
    assert!(!poll_step(&mut rt), "unmount frame");
    assert!(!poll_step(&mut rt), "observed hover leave is not user input");
}

#[test]
fn async_clipboard_format_and_subtree_capture_replies_keep_input_and_commit_why_input_clear() {
    use super::{Action, ActionQueue};
    use crate::runtime::CommitWhy;

    let mut q = ActionQueue::default();
    let fmts = Action::ClipboardFormats(1, vec!["text/plain".into()]);
    let fmt_read = Action::ClipboardFormatRead(2, Some(b"ok".to_vec()));
    let sub_cap = Action::SubtreeCapture(3, Err("cancelled".into()));
    assert_eq!(super::queue::handler_name(&fmts), "a `clipboard_formats` callback");
    assert_eq!(super::queue::handler_name(&fmt_read), "a `read_clipboard_format` callback");
    assert_eq!(super::queue::handler_name(&sub_cap), "a `capture_subtree` callback");

    q.push(fmts);
    q.push(fmt_read);
    q.push(sub_cap);
    assert!(
        !q.has_input(),
        "unattributed async format/capture replies must not count as user input"
    );

    // End-to-end Runtime check: async format/capture callbacks mutating state commit as DIRTY, not INPUT.
    let board = crate::clipboard::memory();
    board.set_text("hello");
    let mut client = crate::clipboard::Client::default();
    client.use_memory(&board);
    let mut rt = app();
    rt.core_mut().set_subtree_capture_hosted(true);

    let mut box_expected = false;

    rt.update(|_, tx| {
        tx.clipboard_formats(|s: &mut Seen, _, _| s.show_box = !s.show_box);
    });
    client.flush_core(rt.core_mut());
    assert!(!rt.core().frame.queue.is_empty(), "ClipboardFormats queued on next frame");
    assert!(!rt.has_input_waiting());
    assert!(!poll_step(&mut rt), "ClipboardFormats reply must not set input_waiting in poll");
    box_expected = !box_expected;
    assert_eq!(rt.state.show_box, box_expected, "ClipboardFormats callback ran");
    assert_eq!(
        rt.core().commit.commit_why() & CommitWhy::INPUT,
        0,
        "ClipboardFormats commit must not set CommitWhy::INPUT"
    );

    rt.update(|_, tx| {
        tx.read_clipboard_format("text/plain", |s: &mut Seen, _, _| s.show_box = !s.show_box);
    });
    client.flush_core(rt.core_mut());
    assert!(!rt.core().frame.queue.is_empty(), "ClipboardFormatRead queued on next frame");
    assert!(!rt.has_input_waiting());
    assert!(!poll_step(&mut rt), "ClipboardFormatRead reply must not set input_waiting in poll");
    box_expected = !box_expected;
    assert_eq!(rt.state.show_box, box_expected, "ClipboardFormatRead callback ran");
    assert_eq!(
        rt.core().commit.commit_why() & CommitWhy::INPUT,
        0,
        "ClipboardFormatRead commit must not set CommitWhy::INPUT"
    );

    rt.update(|_, tx| {
        tx.capture_subtree("target", |s: &mut Seen, _, _| s.show_box = !s.show_box);
    });
    let pending = rt.core_mut().take_subtree_captures();
    assert_eq!(pending.len(), 1);
    rt.core_mut().resolve_subtree_capture(pending[0].0, Err("none".into()));
    assert!(!rt.core().frame.queue.is_empty(), "SubtreeCapture queued on next frame");
    assert!(!rt.has_input_waiting());
    assert!(!poll_step(&mut rt), "SubtreeCapture reply must not set input_waiting in poll");
    box_expected = !box_expected;
    assert_eq!(rt.state.show_box, box_expected, "SubtreeCapture callback ran");
    assert_eq!(
        rt.core().commit.commit_why() & CommitWhy::INPUT,
        0,
        "SubtreeCapture commit must not set CommitWhy::INPUT"
    );
}

#[test]
fn action_live_only_takes_precedence_over_retained_only_and_strips_motion() {
    struct State {
        region: crate::RetainedRegion,
        unmounted: crate::RetainedRegion,
        use_unmounted: bool,
        presses: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col()
            .size(200.0, 80.0)
            .child(el().key("btn").size(80.0, 32.0).on_press(|s: &mut State, tx: &mut Tx| {
                s.presses += 1;
                tx.animated();
                tx.live_only();
                if s.use_unmounted {
                    tx.retained_only(s.unmounted.token());
                } else {
                    tx.retained_only(s.region.token());
                }
            }))
            .child(
                s.region
                    .view("r", |s: &State, _| {
                        crate::text(format!("p={}", s.presses)).size(80.0, 20.0)
                    })
                    .size(80.0, 20.0),
            )
    }

    let mut rt = Runtime::new(
        State {
            region: crate::RetainedRegion::new(),
            unmounted: crate::RetainedRegion::new(),
            use_unmounted: false,
            presses: 0,
        },
        view,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    let btn = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("btn"))
        .expect("btn node")
        .path
        .to_string();

    for use_unmounted in [false, true] {
        rt.state.use_unmounted = use_unmounted;
        let skips0 = rt.live_only_events();
        let mut frame_tx = Tx::default();
        let res = {
            let (core, mut app) = rt.split_mut();
            core.run_action(
                &mut app,
                super::Action::Press(btn.clone(), PointerButton::Primary, false, None, 1),
                None,
                None,
                &mut frame_tx,
            )
        };
        assert!(!res.ran, "live_only must skip view (unmounted={use_unmounted})");
        assert!(!res.shared, "live_only must stay unshared (unmounted={use_unmounted})");
        assert!(!res.retained_only, "live_only must override retained_only (unmounted={use_unmounted})");
        assert!(!frame_tx.asked_motion, "live_only motion must be stripped before merge");
        assert_eq!(rt.live_only_events(), skips0 + 1);
    }
}

#[test]
fn bind_path_merged_pointer_and_hover_handlers_meet_retained_only() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        region: crate::RetainedRegion,
        first_retained: bool,
        second_retained: Rc<Cell<bool>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tok_move = s.region.token();
        let tok_hover = s.region.token();
        let sec_move = Rc::clone(&s.second_retained);
        let sec_hover = Rc::clone(&s.second_retained);
        crate::col()
            .size(200.0, 100.0)
            .child(
                el().key("box")
                    .size(100.0, 50.0)
                    .on_pointer_move_local(|s: &mut State, _, tx: &mut Tx| {
                        if s.first_retained {
                            tx.retained_only(s.region.token());
                        }
                    })
                    .on_hover_change(|s: &mut State, _, tx: &mut Tx| {
                        if s.first_retained {
                            tx.retained_only(s.region.token());
                        }
                    })
                    .bind_path(move |_, patch| {
                        let tm = tok_move.clone();
                        let sm = Rc::clone(&sec_move);
                        patch.on_pointer_move_any(move |_, tx| {
                            if sm.get() {
                                tx.retained_only(tm.clone());
                            }
                        });
                        let th = tok_hover.clone();
                        let sh = Rc::clone(&sec_hover);
                        patch.on_hover_change_any(move |_, tx| {
                            if sh.get() {
                                tx.retained_only(th.clone());
                            }
                        });
                    }),
            )
            .child(
                s.region
                    .view("r", |_: &State, _| crate::text("ok").size(80.0, 20.0))
                    .size(80.0, 20.0),
            )
    }

    let second = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        State {
            region: crate::RetainedRegion::new(),
            first_retained: false,
            second_retained: Rc::clone(&second),
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let path = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("box"))
        .expect("box node")
        .path
        .clone();

    for (first, sec, want_retained) in [
        (true, false, false),
        (false, true, false),
        (true, true, true),
    ] {
        rt.state.first_retained = first;
        second.set(sec);
        let mut tx = Tx::default();
        let move_res = {
            let (core, mut app) = rt.split_mut();
            core.run_action(
                &mut app,
                super::Action::PointerMove(path.clone(), crate::PointerEvent::default()),
                None,
                None,
                &mut tx,
            )
        };
        assert_eq!(move_res.retained_only, want_retained, "pointer_move ({first}, {sec})");
        assert_eq!(move_res.ran, !want_retained, "pointer_move ran ({first}, {sec})");

        let mut tx = Tx::default();
        let hover_res = {
            let (core, mut app) = rt.split_mut();
            core.run_action(
                &mut app,
                super::Action::HoverChange(path.clone(), true),
                None,
                None,
                &mut tx,
            )
        };
        assert_eq!(hover_res.retained_only, want_retained, "hover_change ({first}, {sec})");
        assert_eq!(hover_res.ran, !want_retained, "hover_change ran ({first}, {sec})");
    }
}

#[cfg(feature = "text-edit")]
#[test]
fn drag_end_chains_flags_after_os_text_move() {
    struct State {
        field: crate::TextEdit,
        region: crate::RetainedRegion,
        changes: usize,
        selections: usize,
        drag_ends: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col()
            .size(320.0, 120.0)
            .child(
                crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0).lh(20.0))
                    .single_line()
                    .key("a")
                    .size(280.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.field)
                    .on_input_change(|s: &mut State, _| s.changes += 1)
                    .on_input_selection(|s: &mut State, tx: &mut Tx| {
                        s.selections += 1;
                        tx.retained_only(s.region.token());
                    })
                    .on_drag_end(|s: &mut State, _, tx: &mut Tx| {
                        s.drag_ends += 1;
                        tx.retained_only(s.region.token());
                    }),
            )
            .child(
                s.region
                    .view("r", |s: &State, _| {
                        crate::text(format!("d={}", s.drag_ends)).size(100.0, 20.0)
                    })
                    .size(100.0, 20.0),
            )
    }

    let mut rt = Runtime::new(
        State {
            field: crate::TextEdit::new("hello world"),
            region: crate::RetainedRegion::new(),
            changes: 0,
            selections: 0,
            drag_ends: 0,
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_os_drag(true);
    rt.window_focus(true);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.field.focused = true;
        s.field.set_selection(0, 11);
    });
    rt.frame(1.0);
    let fi = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("a"))
        .expect("field node");
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("a"))
        .expect("field rect")
        .rect;
    let mid_y = rect[1] + rect[3] * 0.5;
    let src_x = (1..200)
        .map(|dx| rect[0] + dx as f32)
        .find(|&x| rt.core().point_in_input_selection(fi, x, mid_y).is_some())
        .expect("point inside selection");
    rt.pointer_down(src_x, mid_y);
    rt.pointer_move(360.0, mid_y);
    let start = rt.take_drag_out().expect("OS text drag-out started");

    let mut move_tx = Tx::default();
    let res = {
        let (core, mut app) = rt.split_mut();
        core.run_action(
            &mut app,
            super::Action::DragEnd(start.path.clone().into(), crate::DragOutcome::Moved),
            None,
            None,
            &mut move_tx,
        )
    };
    assert_eq!(rt.state.field.text, "");
    assert_eq!(rt.state.changes, 1);
    assert_eq!(rt.state.selections, 1);
    assert_eq!(rt.state.drag_ends, 1);
    assert!(res.ran && !res.retained_only, "on_drag_end must not mask OS text deletion");

    let mut copy_tx = Tx::default();
    let res = {
        let (core, mut app) = rt.split_mut();
        core.run_action(
            &mut app,
            super::Action::DragEnd(start.path.into(), crate::DragOutcome::Copied),
            None,
            None,
            &mut copy_tx,
        )
    };
    assert_eq!(rt.state.drag_ends, 2);
    assert!(!res.ran && res.retained_only, "on_drag_end keeps retained_only when no text moved");
}

#[test]
fn tx_took_and_declining_input_handlers_retract_retained_only() {
    use std::cell::Cell;
    use std::rc::Rc;

    let probe_region = crate::RetainedRegion::new();
    let mut probe = Tx::default();
    probe.live_only();
    probe.local_only();
    probe.retained_only(probe_region.token());
    assert!(!Tx::took(false, &mut probe));
    assert!(!probe.live_only && !probe.local_only);
    assert!(!probe.cold().is_some_and(|c| c.retained_only));
    probe.retained_only(probe_region.token());
    assert!(Tx::took(true, &mut probe));
    assert!(probe.cold().is_some_and(|c| c.retained_only));

    struct State {
        region: crate::RetainedRegion,
        root_views: Rc<Cell<usize>>,
        layer_calls: usize,
        layer_up_calls: usize,
        menu_bar_calls: usize,
        menu_shortcut_calls: usize,
        inner_key: usize,
        outer_key_declined: usize,
        outer_key: usize,
        inner_back: usize,
        outer_back: usize,
        inner_magic: usize,
        outer_magic: usize,
        inner_touch: usize,
        outer_touch: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.set(s.root_views.get() + 1);
        crate::col()
            .size(120.0, 140.0)
            .child(
                el().key("outer")
                    .size(100.0, 100.0)
                    .key_layer(|s: &mut State, _, tx: &mut Tx| {
                        s.layer_calls += 1;
                        tx.retained_only(s.region.token());
                        false
                    })
                    .key_layer_up(|s: &mut State, _, tx: &mut Tx| {
                        s.layer_up_calls += 1;
                        tx.retained_only(s.region.token());
                        false
                    })
                    .on_menu_bar_key(|s: &mut State, _, tx: &mut Tx| {
                        s.menu_bar_calls += 1;
                        tx.retained_only(s.region.token());
                        false
                    })
                    .on_menu_shortcut(|s: &mut State, _, tx: &mut Tx| {
                        s.menu_shortcut_calls += 1;
                        tx.retained_only(s.region.token());
                        false
                    })
                    .on_key(|s: &mut State, _, tx: &mut Tx| {
                        s.outer_key_declined += 1;
                        tx.retained_only(s.region.token());
                        false
                    })
                    .chain_on_key(|s: &mut State, _, _| {
                        s.outer_key += 1;
                        true
                    })
                    .on_back_gesture(|s: &mut State, _, _| {
                        s.outer_back += 1;
                        true
                    })
                    .on_magic_tap(|s: &mut State, _| {
                        s.outer_magic += 1;
                        true
                    })
                    .on_touch(|s: &mut State, _, _| {
                        s.outer_touch += 1;
                        true
                    })
                    .child(
                        el().key("inner")
                            .size(100.0, 100.0)
                            .focusable(true)
                            .on_key(|s: &mut State, _, tx: &mut Tx| {
                                s.inner_key += 1;
                                tx.retained_only(s.region.token());
                                false
                            })
                            .on_back_gesture(|s: &mut State, _, tx: &mut Tx| {
                                s.inner_back += 1;
                                tx.retained_only(s.region.token());
                                false
                            })
                            .on_magic_tap(|s: &mut State, tx: &mut Tx| {
                                s.inner_magic += 1;
                                tx.retained_only(s.region.token());
                                false
                            })
                            .on_touch(|s: &mut State, _, tx: &mut Tx| {
                                s.inner_touch += 1;
                                tx.retained_only(s.region.token());
                                false
                            }),
                    ),
            )
            .child(
                s.region
                    .view("r", |_: &State, _| crate::text("r").size(80.0, 20.0))
                    .size(80.0, 20.0),
            )
    }

    let root_views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            region: crate::RetainedRegion::new(),
            root_views: Rc::clone(&root_views),
            layer_calls: 0,
            layer_up_calls: 0,
            menu_bar_calls: 0,
            menu_shortcut_calls: 0,
            inner_key: 0,
            outer_key_declined: 0,
            outer_key: 0,
            inner_back: 0,
            outer_back: 0,
            inner_magic: 0,
            outer_magic: 0,
            inner_touch: 0,
            outer_touch: 0,
        },
        view,
        (120.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("inner", true));
    rt.frame(0.0);
    let outer_idx = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("outer"))
        .expect("outer node");
    let down = KeyEvent { key: Key::Down, mods: Mods::default() };

    {
        let (core, mut app) = rt.split_mut();
        for kind in 0..4 {
            let mut tx = Tx::default();
            let took = match kind {
                0 => core.run_key_layer(&mut app, outer_idx, &down, &mut tx),
                1 => core.take_key_layer_up(&mut app, outer_idx, &down, &mut tx, false),
                2 => core.dispatch_menu_bar_key(&mut app, &down, &mut tx),
                _ => core.dispatch_menu_shortcut(&mut app, &down, &mut tx, false),
            };
            assert!(!took, "declining handler kind {kind} must return false");
            assert!(
                !tx.cold().is_some_and(|c| c.retained_only),
                "declining handler kind {kind} must clear retained_only"
            );
        }
    }
    assert_eq!(
        (
            rt.state.layer_calls,
            rt.state.layer_up_calls,
            rt.state.menu_bar_calls,
            rt.state.menu_shortcut_calls,
        ),
        (1, 1, 1, 1)
    );

    let views0 = root_views.get();
    rt.key(down);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.inner_key, rt.state.outer_key_declined, rt.state.outer_key), (1, 1, 1));
    assert_eq!(root_views.get(), views0 + 1, "declined inner on_key must not suppress root rebuild");

    assert!(rt.back_gesture(crate::BackGestureEvent::Committed));
    assert_eq!((rt.state.inner_back, rt.state.outer_back), (1, 1));
    assert!(rt.core().commit.dirty, "declined inner on_back_gesture must not suppress root commit");
    rt.frame(1.0 / 60.0);

    assert!(rt.perform_magic_tap());
    assert_eq!((rt.state.inner_magic, rt.state.outer_magic), (1, 1));
    assert!(rt.core().commit.dirty, "declined inner on_magic_tap must not suppress root commit");
    rt.frame(1.0 / 60.0);

    let views1 = root_views.get();
    rt.touch(1, TouchPhase::Started, 20.0, 20.0, 0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.inner_touch, rt.state.outer_touch), (1, 1));
    assert_eq!(root_views.get(), views1 + 1, "declined inner on_touch must not suppress root rebuild");
}

#[test]
fn continuous_actions_share_node_path_allocation() {
    use std::borrow::Cow;
    use std::ops::Range;

    use super::Action;
    use crate::{GrowthSpec, ScrollSpec, col};

    #[derive(Default)]
    struct S {
        moves: usize,
        visible: Vec<Range<usize>>,
        drawns: Vec<[f32; 4]>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                20.0,
                |_: &S, i| Cow::Owned(format!("r{i}")),
                |_: &S, _| el().w_full().h(20.0),
            )
            .virtual_rows_version(0u32)
            .on_visible_rows(|s: &mut S, r| {
                s.visible.push(r);
                false
            });
        let target = el()
            .key("target")
            .size(80.0, 20.0)
            .on_pointer_move_local(|s: &mut S, _, _| s.moves += 1)
            .on_drawn_layout(|s: &mut S, r| s.drawns.push(r));
        let spec = ScrollSpec {
            stick_bottom: false,
        };
        let scroll = col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(spec)
            .child(rows);
        col().size(300.0, 220.0).child(target).child(scroll)
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 220.0), Env::new(true, 1.0));
    assert!((0..240).any(|_| !rt.frame(1.0 / 60.0)));
    assert_eq!(rt.state.visible, [0..10]);
    assert_eq!(rt.state.drawns.len(), 1);

    let find = |k| {
        rt.tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(k))
            .unwrap()
    };
    let (ti, ri, si) = (find("target"), find("rows"), find("scroll"));
    let tptr = rt.tree.nodes[ti].path.as_str().as_ptr();
    let rptr = rt.tree.nodes[ri].path.as_str().as_ptr();
    let sid = rt.tree.nodes[si].id;

    let (tx, ty) = rt.find("target").unwrap();
    rt.pointer_move(tx, ty);
    let q = &rt.frame.queue;
    let mp = q.iter().find_map(|a| match a {
        Action::PointerMove(p, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(mp, Some(tptr));

    for off in [20.0, 40.0] {
        rt.scroll.scrolls.get_mut(&sid).unwrap().offset = off;
        assert!(rt.core_mut().report_visible_rows());
    }
    let vq: Vec<_> = rt
        .frame
        .queue
        .iter()
        .filter_map(|a| match a {
            Action::VisibleRows(p, r) => Some((p.as_str().as_ptr(), r.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(vq, [(rptr, 2..12)]);

    let (r1, r2) = ([12.0, 16.0, 80.0, 20.0], [24.0, 16.0, 80.0, 20.0]);
    for rect in [r1, r2] {
        rt.paint.drawn[ti] = rect;
        assert!(rt.core_mut().report_drawn());
    }
    let dq: Vec<_> = rt
        .frame
        .queue
        .iter()
        .filter_map(|a| match a {
            Action::DrawnLayout(p, r, _) => Some((p.as_str().as_ptr(), *r)),
            _ => None,
        })
        .collect();
    assert_eq!(dq, [(tptr, r2)]);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.moves, 1);
    assert_eq!(rt.state.visible.last(), Some(&(2..12)));
    assert_eq!(rt.state.drawns.last(), Some(&r2));
}
