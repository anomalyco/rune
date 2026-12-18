use super::*;

fn armed(seq: &mut Seq, path: &str, due: f64) -> (Repeat, Vec<Effect>) {
    let mut state = Repeat::default();
    let path = crate::runtime::types::NodePath::from(path);
    let effects = step(seq, &mut state, Event::Arm { path: &path, due }).into_iter().collect();
    (state, effects)
}

#[test]
fn an_arm_keeps_its_attempt_and_wakes_at_its_due_time() {
    let mut seq = Seq::default();
    let (state, effects) = armed(&mut seq, "row", 1.5);
    let Repeat::Armed { attempt, path, due } = state.clone() else { panic!("{state:?}") };
    assert_eq!((path.as_str(), due), ("row", 1.5));
    assert_eq!(effects, vec![Effect::WakeAt(1.5)]);
    assert_eq!(state.attempt(), Some(attempt));
}

#[test]
fn a_due_fires_once_at_or_after_its_time() {
    let mut seq = Seq::default();
    let (mut state, _) = armed(&mut seq, "row", 1.5);
    let attempt = state.attempt().unwrap();
    let early = step(&mut seq, &mut state, Event::Due { attempt, now: 1.0 });
    assert!(early.is_empty(), "before its time");
    assert_eq!(state.attempt(), Some(attempt), "still armed");
    let fired: Vec<Effect> = step(&mut seq, &mut state, Event::Due { attempt, now: 1.5 }).into_iter().collect();
    assert_eq!(fired, vec![Effect::Fire(crate::runtime::types::NodePath::from("row"))]);
    assert_eq!(state, Repeat::Idle);
    let again = step(&mut seq, &mut state, Event::Due { attempt, now: 9.0 });
    assert!(again.is_empty(), "a spent repeat fires nothing");
}

#[test]
fn a_wake_for_an_earlier_arm_changes_nothing() {
    let mut seq = Seq::default();
    let (mut state, _) = armed(&mut seq, "row", 1.5);
    let first = state.attempt().unwrap();
    // The release and a second arm inside one frame replace the first, with a later due.
    step(&mut seq, &mut state, Event::End);
    let (state2, _) = armed(&mut seq, "row", 5.0);
    state = state2;
    let stale = step(&mut seq, &mut state, Event::Due { attempt: first, now: 9.0 });
    assert!(stale.is_empty(), "an earlier arm's wake fires nothing");
    assert!(state.attempt().is_some(), "the later arm still waits");
}

#[test]
fn a_release_ends_the_repeat() {
    let mut seq = Seq::default();
    let (mut state, _) = armed(&mut seq, "row", 1.5);
    let attempt = state.attempt().unwrap();
    step(&mut seq, &mut state, Event::End);
    assert_eq!(state, Repeat::Idle);
    assert!(step(&mut seq, &mut state, Event::Due { attempt, now: 2.0 }).is_empty());
}

#[test]
fn an_arm_for_another_element_is_the_new_one() {
    let mut seq = Seq::default();
    let (mut state, _) = armed(&mut seq, "row", 1.5);
    let first = state.attempt().unwrap();
    let cell = crate::runtime::types::NodePath::from("cell");
    step(&mut seq, &mut state, Event::Arm { path: &cell, due: 2.0 });
    let second = state.attempt().unwrap();
    assert_ne!(first, second, "a new arm is a new attempt");
    assert_eq!(state, Repeat::Armed { attempt: second, path: cell, due: 2.0 });
}

#[test]
fn drag_repeat_next_frame_ticks_every_frame_with_live_only_and_clears_on_up() {
    use crate::el::el;

    #[derive(Default)]
    struct S {
        ticks: Vec<(Phase, bool, f32)>,
        keep_ticking: bool,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("arrow").size(60.0, 40.0).on_drag(|s: &mut S, d, tx| {
            s.ticks.push((d.phase, tx.drag_repeat(), d.y));
            tx.live_only();
            if s.keep_ticking && (d.phase == Phase::Down || tx.drag_repeat()) {
                tx.drag_repeat_next_frame();
            }
        })
    }

    let mut rt = Runtime::new(S { ticks: Vec::new(), keep_ticking: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    let commits0 = rt.stats.commits;

    rt.pointer_down(20.0, 15.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.ticks, [(Phase::Down, false, 15.0)]);
    assert!(!rt.rests(), "armed next-frame tick keeps the runtime from resting");
    assert!(rt.wake_deadline().is_some(), "armed next-frame tick exposes a wake deadline");
    assert!(rt.frame.wake_deadlines().is_empty(), "press repeat must not leak stale frame wake deadlines");

    for expected in 2..=5 {
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.ticks.len(), expected);
        assert_eq!(rt.state.ticks.last(), Some(&(Phase::Move, true, 15.0)));
    }
    assert!(rt.frame.wake_deadlines().is_empty(), "re-arming each frame accumulates zero stale wake deadlines");
    assert_eq!(rt.stats.commits, commits0, "live_only drag ticks trigger zero view rebuilds");

    // Releasing immediately cancels the armed tick and lets the window rest.
    rt.pointer_up(20.0, 15.0);
    assert_eq!(rt.wake_deadline(), None, "release clears press repeat deadline immediately");
    rt.frame(1.0 / 120.0);
    let after_up = rt.state.ticks.len();
    assert_eq!(rt.state.ticks.last(), Some(&(Phase::Up, false, 15.0)));
    assert!(rt.rests());
    assert_eq!(rt.wake_deadline(), None);
    for _ in 0..10 {
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.state.ticks.len(), after_up, "no ticks fire after release");
}

#[test]
fn drag_repeat_after_release_clears_wake_deadline_immediately() {
    use crate::el::el;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("btn").size(60.0, 40.0).on_drag(|_: &mut (), d, tx| {
            if d.phase == Phase::Down {
                tx.drag_repeat_after(std::time::Duration::from_millis(500));
            }
        })
    }

    let mut rt = Runtime::new((), view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(10.0, 10.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.wake_deadline().is_some());
    assert!(rt.frame.wake_deadlines().is_empty());

    rt.pointer_up(10.0, 10.0);
    assert_eq!(rt.wake_deadline(), None, "no ghost timer remains after release");
    rt.frame(1.0 / 60.0);
    assert!(rt.rests());
}

#[test]
fn drag_repeat_next_frame_cancels_on_escape_focus_loss_cancel_pointer_and_unmount() {
    use crate::el::{col, el};

    #[derive(Default)]
    struct S {
        mounted: bool,
        cancel_in_handler: bool,
        events: Vec<(Phase, bool, bool, bool)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(120.0, 120.0);
        if s.mounted {
            root = root.child(el().key("knob").size(60.0, 40.0).on_drag(|st: &mut S, d, tx| {
                st.events.push((d.phase, tx.drag_repeat(), d.cancelled(), d.escaped()));
                if d.phase == Phase::Down || tx.drag_repeat() {
                    tx.drag_repeat_next_frame();
                    if st.cancel_in_handler {
                        tx.cancel_pointer();
                    }
                }
            }));
        }
        root
    }

    let start = |cancel_in_handler: bool| {
        let mut rt = Runtime::new(S { mounted: true, cancel_in_handler, events: Vec::new() }, view, (120.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.pointer_down(10.0, 10.0);
        rt.frame(1.0 / 60.0);
        rt
    };

    // 1. Escape
    let mut rt = start(false);
    rt.physical_input(crate::PhysicalInput::Key {
        key: crate::PhysicalKeyCode::Escape,
        mods: crate::Mods::default(),
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: crate::Mods::default(),
    });
    assert_eq!(rt.wake_deadline(), None);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last(), Some(&(Phase::Up, false, true, true)));
    let n = rt.state.events.len();
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state.events.len(), n);
    assert!(rt.rests());

    // 2. Window focus loss
    let mut rt = start(false);
    rt.window_focus(false);
    assert_eq!(rt.wake_deadline(), None);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last(), Some(&(Phase::Up, false, true, false)));
    let n = rt.state.events.len();
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state.events.len(), n);
    assert!(rt.rests());

    // 3. Tx::cancel_pointer called in the same handler after drag_repeat_next_frame
    let mut rt = start(true);
    assert_eq!(rt.state.events, [(Phase::Down, false, false, false), (Phase::Up, false, true, false)]);
    assert_eq!(rt.wake_deadline(), None);
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state.events.len(), 2);
    assert!(rt.rests());

    // 4. Unmounting the held drag element
    let mut rt = start(false);
    rt.update(|s, _| s.mounted = false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last(), Some(&(Phase::Up, false, true, false)));
    let n = rt.state.events.len();
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state.events.len(), n);
    assert_eq!(rt.wake_deadline(), None);
    assert!(rt.rests());
}

#[test]
fn recheck_held_drag_from_update_if_matches_only_active_drag_and_preserves_context() {
    use crate::el::{col, el};

    #[derive(Default)]
    struct S {
        seen: Vec<(Phase, bool, f32, crate::Mods, crate::PointerButton)>,
        presses: u32,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0)
            .child(el().key("pane").size(100.0, 80.0).child(
                el().key("track").size(100.0, 80.0)
                    .pointer_buttons([crate::PointerButton::Primary, crate::PointerButton::Secondary])
                    .on_drag(|s: &mut S, d, tx| {
                        if d.phase == Phase::Down { d.data = 42.0; }
                        s.seen.push((d.phase, tx.drag_repeat(), d.data, d.press_mods(), tx.button()));
                    }),
            ))
            .child(el().key("plain").size(100.0, 40.0).on_press(|s: &mut S| s.presses += 1))
    }

    let shift = crate::Mods { shift: true, ..crate::Mods::default() };
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // No press held -> returns false and arms nothing.
    assert!(!rt.update_if(|_, tx| { tx.recheck_held_drag("track"); false }));
    assert_eq!(rt.wake_deadline(), None);

    // Plain on_press button held (no on_drag) -> returns false and arms nothing.
    rt.pointer_down(20.0, 95.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.update_if(|_, tx| { tx.recheck_held_drag("plain"); false }));
    assert_eq!(rt.wake_deadline(), None);
    rt.pointer_up(20.0, 95.0);
    rt.frame(1.0 / 60.0);

    // Hold primary drag with Shift held at press time.
    rt.physical_input(crate::PhysicalInput::Modifiers(shift));
    rt.pointer_down(20.0, 30.0);
    rt.physical_input(crate::PhysicalInput::Modifiers(crate::Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen.len(), 1);

    // Non-matching key -> returns false.
    assert!(!rt.update_if(|_, tx| { tx.recheck_held_drag("other"); false }));
    assert_eq!(rt.wake_deadline(), None);

    // Matching key path ("pane/track") -> arms immediately and fires in 1 frame with context intact.
    assert!(rt.update_if(|_, tx| { tx.recheck_held_drag("pane/track"); false }));
    assert!(rt.wake_deadline().is_some());
    assert!(!rt.rests());
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.seen.last(),
        Some(&(Phase::Move, true, 42.0, shift, crate::PointerButton::Primary)),
    );
    assert_eq!(rt.wake_deadline(), None, "one-shot recheck returns to idle after firing");
    assert!(rt.rests());

    // Release and verify secondary-button drag works too.
    rt.pointer_up(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    rt.secondary_down(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.update_if(|_, tx| { tx.recheck_held_drag("track"); false }));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.seen.last(),
        Some(&(Phase::Move, true, 42.0, crate::Mods::default(), crate::PointerButton::Secondary)),
    );
    rt.secondary_up(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.wake_deadline(), None);
    assert!(rt.rests());
}

#[test]
fn recheck_held_drag_waits_for_commit_layout_and_survives_sibling_rebind() {
    use crate::el::{col, el};

    #[derive(Default)]
    struct S {
        insert_banner: bool,
        top_pad: f32,
        recheck_y: Vec<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(200.0, 300.0);
        if s.insert_banner {
            // Unkeyed sibling shifts the unkeyed wrapper below, exercising rebind_press_path.
            root = root.child(el().h(s.top_pad));
        }
        root.child(col().child(
            el().key("track").size(100.0, 120.0).on_drag(|st: &mut S, d, tx| {
                if d.phase == Phase::Move && tx.drag_repeat() {
                    st.recheck_y.push(d.y);
                }
            }),
        ))
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Hold pointer at window y = 90 (local y = 90 before banner is inserted).
    rt.pointer_down(20.0, 90.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.recheck_y.is_empty());

    // Mutate layout AND request recheck in the same update.
    rt.update(|s, tx| {
        s.insert_banner = true;
        s.top_pad = 40.0;
        tx.instant();
        tx.recheck_held_drag("track");
    });
    // First frame commits and lays out the shifted track (rebind updates held.path), then arms.
    rt.frame(1.0 / 60.0);
    assert!(rt.state.recheck_y.is_empty(), "must wait until after commit and layout");
    assert!(rt.wake_deadline().is_some());

    // Next frame delivers the recheck with the post-layout local coordinate (90 - 40 = 50).
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.recheck_y, [50.0]);
    assert_eq!(rt.wake_deadline(), None);
    assert!(rt.rests());

    // Releasing before the recheck frame fires cancels the queued recheck.
    rt.update(|s, tx| {
        s.top_pad = 60.0;
        tx.recheck_held_drag("track");
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.wake_deadline().is_some());
    rt.pointer_up(20.0, 90.0);
    assert_eq!(rt.wake_deadline(), None);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.recheck_y, [50.0], "release cancels pending recheck");
}

#[test]
fn recheck_held_drag_from_on_layout_tx_and_preempts_longer_repeat() {
    use crate::el::{col, el};

    #[derive(Default)]
    struct S {
        content_h: f32,
        rechecks: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0)
            .child(
                el().key("content").size(100.0, s.content_h).on_layout_tx(|_: &mut S, _, tx| {
                    tx.recheck_held_drag("track");
                }),
            )
            .child(el().key("track").size(100.0, 60.0).on_drag(|st: &mut S, d, tx| {
                if d.phase == Phase::Down {
                    // Arm a long timed repeat (500 ms); content growth should preempt it.
                    tx.drag_repeat_after(std::time::Duration::from_millis(500));
                } else if tx.drag_repeat() {
                    st.rechecks += 1;
                }
            }))
    }

    let mut rt = Runtime::new(S { content_h: 50.0, rechecks: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.pointer_down(20.0, 70.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rechecks, 0);

    // Growing content triggers on_layout_tx -> tx.recheck_held_drag("track"), firing well before 500 ms.
    rt.update(|s, tx| {
        s.content_h = 80.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0); // commits & queues Action::Layout
    rt.frame(1.0 / 60.0); // runs on_layout_tx -> arms next-frame recheck
    rt.frame(1.0 / 60.0); // delivers Action::DragRepeat (~50 ms elapsed, << 500 ms)
    assert_eq!(rt.state.rechecks, 1);

    // Wait past the old 500 ms deadline; the superseded attempt must not fire again.
    rt.frame(0.6);
    assert_eq!(rt.state.rechecks, 1);
    assert!(rt.rests());
}
