use std::time::Duration;

use super::{A11yTurnState, a11y_window_moving};

#[test]
fn unchanged_frame_skips_a11y_turn_unless_wake_or_due_deadline() {
    let now = crate::time::now();
    let mut turn = A11yTurnState::default();
    turn.note_unchanged();

    assert!(
        !turn.should_run(None, now, false, false),
        "FrameOutcome::Unchanged with no wake, urgent change, or deadline must skip a11y_turn",
    );
    assert!(
        !turn.should_run(Some(now + Duration::from_millis(40)), now, false, false),
        "future sync_deadline must not wake an Unchanged turn early",
    );
    assert!(
        turn.should_run(None, now, false, true),
        "urgent semantic-only change (focus/live text/range) must run even on an Unchanged turn",
    );
    assert!(
        turn.should_run(Some(now), now, false, false),
        "due sync_deadline must flush even on an Unchanged turn",
    );
    let cap_due = now + crate::a11y::throttle::MOTION_MAX_DEFER;
    assert!(
        !turn.should_run(Some(cap_due), now + Duration::from_millis(80), false, false),
        "1000 ms motion cap deadline must not fire at 80 ms on an Unchanged turn",
    );
    assert!(
        turn.should_run(Some(cap_due), cap_due, false, false),
        "1000 ms motion cap deadline must flush at 1000 ms even on an Unchanged turn",
    );
    assert!(
        turn.should_run(None, now, true, false),
        "deferred adapter creation must still run",
    );

    let mut wake_turn = turn;
    wake_turn.note_wake();
    assert!(
        wake_turn.should_run(None, now, false, false),
        "explicit WakeEvent::A11y must run even on an Unchanged turn",
    );

    let mut drawn_turn = turn;
    drawn_turn.note_drawn(Some(7));
    assert!(drawn_turn.should_run(None, now, false, false));
    assert!(drawn_turn.drawn);
    assert_eq!(drawn_turn.drawn_seq, Some(7));
    assert_eq!(drawn_turn.stage_seq(Some(9)), Some(7));
    assert_eq!(turn.stage_seq(Some(9)), None);
}

#[test]
fn off_frame_a11y_turn_records_frame_stage_a11y_without_drawn_frame() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::frame::stage::{
        FrameStage, StageBoundary, StageGuard, new_host_observability,
    };
    use crate::{App, AppSpec, el};

    let events: Rc<RefCell<Vec<(FrameStage, StageBoundary, Option<u64>)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let mut app = App::new(AppSpec::new("off-frame", (160.0, 120.0), || (), |_, _| el()))
        .on_frame_stage(move |ev| {
            sink.borrow_mut().push((ev.stage(), ev.boundary(), ev.seq()));
        });
    let obs = new_host_observability(app.observability.take(), Some("off-frame"));

    // Off-frame deadline/wake turn (`drawn == false`) still scopes stages with `seq = None`
    // and records Begin/End for `FrameStage::A11y`.
    let mut off_frame = A11yTurnState::default();
    off_frame.note_unchanged();
    assert_eq!(off_frame.stage_seq(Some(42)), None);
    {
        let _stages = obs.scope_stages(off_frame.stage_seq(Some(42)));
        let _a11y = StageGuard::enter(FrameStage::A11y);
    }

    // Drawn turn attaches to its drawn sequence.
    let mut drawn = A11yTurnState::default();
    drawn.note_drawn(Some(43));
    assert_eq!(drawn.stage_seq(Some(42)), Some(43));
    {
        let _stages = obs.scope_stages(drawn.stage_seq(Some(42)));
        let _a11y = StageGuard::enter(FrameStage::A11y);
    }

    assert_eq!(
        *events.borrow(),
        vec![
            (FrameStage::A11y, StageBoundary::Begin, None),
            (FrameStage::A11y, StageBoundary::End, None),
            (FrameStage::A11y, StageBoundary::Begin, Some(43)),
            (FrameStage::A11y, StageBoundary::End, Some(43)),
        ],
    );
}

#[test]
fn os_live_resize_marks_a11y_window_moving_until_settled() {
    assert!(!a11y_window_moving(false, false));
    assert!(a11y_window_moving(true, false));
    assert!(a11y_window_moving(false, true));
    assert!(a11y_window_moving(true, true));
}

#[test]
fn a11y_adapter_is_uninhabited_when_disabled_and_runtime_tree_stays_available() {
    #[cfg(not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    )))]
    assert_eq!(std::mem::size_of::<Option<crate::a11y_host::Adapter>>(), 0);
    #[cfg(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    ))]
    assert_ne!(std::mem::size_of::<Option<crate::a11y_host::Adapter>>(), 0);

    let mut rt = crate::Runtime::new(
        (),
        |_, _| crate::col().key("root").child(crate::text("Hello").key("greeting")),
        (200.0, 100.0),
        crate::Env::default(),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    assert!(
        !tree.nodes.is_empty(),
        "Runtime::accessibility_tree must remain populated regardless of OS adapter feature"
    );
}

#[test]
fn a11y_receive_action_dispatches_queued_work_immediately_when_visible() {
    use super::{A11yReceiveAction, a11y_receive_action};

    for queued in [false, true] {
        for covered in [false, true] {
            for sr_covered_dirty in [false, true] {
                for sr_view_dirty in [false, true] {
                    let expected = if !queued && !sr_covered_dirty && !sr_view_dirty {
                        A11yReceiveAction::None
                    } else if covered {
                        A11yReceiveAction::CoveredFrame
                    } else if queued {
                        A11yReceiveAction::ImmediateDispatchOrRedraw
                    } else {
                        A11yReceiveAction::RequestRedraw
                    };
                    assert_eq!(
                        a11y_receive_action(queued, covered, sr_covered_dirty, sr_view_dirty),
                        expected,
                        "queued={queued} covered={covered} sr_covered_dirty={sr_covered_dirty} sr_view_dirty={sr_view_dirty}",
                    );
                }
            }
        }
    }
}

#[test]
fn a11y_click_on_linux_caption_close_drains_immediately_without_redraw() {
    use super::{A11yReceiveAction, a11y_receive_action};
    use crate::frame::clock::FrameClock;
    use crate::titlebar::Caption;
    use crate::titlebar::linux::{ButtonLayout, Sides, WindowState};
    use crate::window::host::lifecycle::{ShellCloseAction, take_shell_action};
    use crate::window::step_immediate_input_core;

    let floating = WindowState {
        maximized: false,
        full_screen: false,
        resizable: true,
        minimizable: true,
        maximizable: true,
        tiled: Sides::NONE,
    };
    let mut rt = crate::Runtime::new((), |_, _| crate::el().key("root"), (320.0, 200.0), crate::Env::default());
    rt.set_caption(Some(Caption::own_frame(40.0, ButtonLayout::default(), floating)));
    rt.frame(0.0);

    assert!(rt.accessibility_action("rune-caption-close", rune_a11y::Action::Click, None));
    assert!(rt.core().has_input_waiting());
    assert_eq!(
        a11y_receive_action(true, false, false, false),
        A11yReceiveAction::ImmediateDispatchOrRedraw,
    );

    let now = crate::time::now();
    let mut clock = FrameClock::new(now);
    let (core, mut app) = rt.split_mut();
    assert!(step_immediate_input_core(true, core, &mut app, &mut clock, now, false));
    assert!(!core.has_input_waiting(), "immediate dispatch must clear queued a11y input");
    assert_eq!(take_shell_action(core), ShellCloseAction::UserCloseRequest);
    assert!(!step_immediate_input_core(true, core, &mut app, &mut clock, now, false));
}
