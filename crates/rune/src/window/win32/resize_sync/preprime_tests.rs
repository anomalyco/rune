//! Pure state-machine unit tests for `WM_SYSCOMMAND(SC_SIZE)` drag-resize pre-priming.

use std::time::Duration;

use super::machine::{
    DETACH_DWM_FRAMES, DcompPhase, Effect, Eligibility, Event, LEAVING_TIMEOUT, State, step,
};
use crate::machine::{Effects, Seq};

fn eligible() -> Eligibility {
    Eligibility {
        opt_in: true,
        opaque: true,
        overlay: false,
        dxgi_from_visual: true,
        handed_over: true,
        d3d12_live: true,
        hardware_adapter: true,
        supported_format: true,
    }
}

fn collect(effects: Effects<Effect>) -> Vec<Effect> {
    effects.into_iter().collect()
}

#[test]
fn preprime_resize_detaches_dcomp_before_first_resize_step() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();

    assert_eq!(state.priming_presented_at(), None);
    let effects = collect(step(
        &mut seq,
        &mut state,
        Event::PreprimeResize { size: (800, 600), eligibility: eligible() },
    ));
    assert_eq!(effects, vec![Effect::BeginDrag { size: (800, 600) }]);
    assert_eq!(state, State::Entering);

    assert!(
        collect(step(&mut seq, &mut state, Event::DragStarted { size: (800, 600), dwm_frame: 100 }))
            .is_empty()
    );
    assert_eq!(
        state,
        State::Dragging { size: (800, 600), dcomp: DcompPhase::Priming { presented_at: 100 } }
    );
    assert_eq!(state.priming_presented_at(), Some(100));

    // One composition elapsed while holding the border: still priming.
    assert!(
        collect(step(
            &mut seq,
            &mut state,
            Event::DragFramePresented { dwm_frame: Some(100 + DETACH_DWM_FRAMES - 1) },
        ))
        .is_empty()
    );
    assert_eq!(state.priming_presented_at(), Some(100));

    // Two compositions elapsed while holding the border: DComp detaches before any WM_SIZE.
    assert_eq!(
        collect(step(
            &mut seq,
            &mut state,
            Event::DragFramePresented { dwm_frame: Some(100 + DETACH_DWM_FRAMES) },
        )),
        vec![Effect::DetachDcomp],
    );
    assert_eq!(state, State::Dragging { size: (800, 600), dcomp: DcompPhase::Detached });
    assert_eq!(state.priming_presented_at(), None);

    // The very first resize step renders straight into the detached steady-state drag path.
    assert_eq!(
        collect(step(
            &mut seq,
            &mut state,
            Event::Resize { size: (840, 600), eligibility: eligible() },
        )),
        vec![Effect::RenderDragFrame { size: (840, 600) }],
    );
    assert_eq!(state, State::Dragging { size: (840, 600), dcomp: DcompPhase::Detached });

    // Exiting transitions through Leaving and cleans up on completion.
    let deadline = t0 + LEAVING_TIMEOUT;
    assert_eq!(
        collect(step(&mut seq, &mut state, Event::ExitSizeMove { now: t0 })),
        vec![Effect::RequestExitFrame, Effect::WakeAt(deadline)],
    );
    assert_eq!(state.priming_presented_at(), None);
    assert_eq!(
        collect(step(&mut seq, &mut state, Event::ExitFrameCompleted)),
        vec![Effect::AttachDcomp, Effect::ReleaseDragResources],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn preprime_resize_rejects_ineligible_zero_size_and_failure_cleanly() {
    let excluded = [
        Eligibility { opt_in: false, ..eligible() },
        Eligibility { opaque: false, ..eligible() },
        Eligibility { overlay: true, ..eligible() },
        Eligibility { dxgi_from_visual: false, ..eligible() },
        Eligibility { handed_over: false, ..eligible() },
        Eligibility { d3d12_live: false, ..eligible() },
        Eligibility { hardware_adapter: false, ..eligible() },
        Eligibility { supported_format: false, ..eligible() },
    ];
    for eligibility in excluded {
        let mut seq = Seq::default();
        let mut state = State::Idle;
        assert!(
            collect(step(&mut seq, &mut state, Event::PreprimeResize { size: (800, 600), eligibility }))
                .is_empty()
        );
        assert_eq!(state, State::Idle);
    }

    // Zero-sized window enters State::Entering without emitting BeginDrag.
    for bad in [(0, 600), (800, 0), (0, 0)] {
        let mut seq = Seq::default();
        let mut state = State::Idle;
        assert!(
            collect(step(
                &mut seq,
                &mut state,
                Event::PreprimeResize { size: bad, eligibility: eligible() },
            ))
            .is_empty()
        );
        assert_eq!(state, State::Entering);
        // A later valid Resize still starts the drag cleanly.
        assert_eq!(
            collect(step(
                &mut seq,
                &mut state,
                Event::Resize { size: (640, 480), eligibility: eligible() },
            )),
            vec![Effect::BeginDrag { size: (640, 480) }],
        );
    }

    // Failed BeginDrag during pre-priming resets cleanly to Idle and drops resources.
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step(
        &mut seq,
        &mut state,
        Event::PreprimeResize { size: (800, 600), eligibility: eligible() },
    );
    assert_eq!(
        collect(step(&mut seq, &mut state, Event::DragFailed)),
        vec![Effect::AttachDcomp, Effect::ReleaseDragResources],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn preprime_resize_handles_entering_dragging_and_rapid_repeat_from_leaving() {
    let mut seq = Seq::default();
    let mut state = State::Entering;
    let t0 = crate::time::now();

    // Entering + ineligible returns to Idle with no effects.
    assert!(
        collect(step(
            &mut seq,
            &mut state,
            Event::PreprimeResize {
                size: (800, 600),
                eligibility: Eligibility { opt_in: false, ..eligible() },
            },
        ))
        .is_empty()
    );
    assert_eq!(state, State::Idle);

    // Entering + zero stays Entering; Entering + non-zero begins drag.
    state = State::Entering;
    assert!(
        collect(step(
            &mut seq,
            &mut state,
            Event::PreprimeResize { size: (0, 600), eligibility: eligible() },
        ))
        .is_empty()
    );
    assert_eq!(state, State::Entering);
    assert_eq!(
        collect(step(
            &mut seq,
            &mut state,
            Event::PreprimeResize { size: (800, 600), eligibility: eligible() },
        )),
        vec![Effect::BeginDrag { size: (800, 600) }],
    );

    // Re-entrant PreprimeResize while already Dragging is ignored.
    let _ = step(&mut seq, &mut state, Event::DragStarted { size: (800, 600), dwm_frame: 50 });
    assert!(
        collect(step(
            &mut seq,
            &mut state,
            Event::PreprimeResize { size: (900, 700), eligibility: eligible() },
        ))
        .is_empty()
    );
    assert_eq!(
        state,
        State::Dragging { size: (800, 600), dcomp: DcompPhase::Priming { presented_at: 50 } }
    );

    // Rapid second border press while still Leaving cleans up prior drag before pre-priming,
    // and ignores stale timer attempts from the prior drag.
    let _ = step(&mut seq, &mut state, Event::ExitSizeMove { now: t0 });
    let old_attempt = state.leaving_attempt().expect("leaving attempt");
    let old_deadline = state.deadline().expect("leaving deadline");
    assert_eq!(
        collect(step(
            &mut seq,
            &mut state,
            Event::PreprimeResize { size: (800, 600), eligibility: eligible() },
        )),
        vec![
            Effect::AttachDcomp,
            Effect::ReleaseDragResources,
            Effect::BeginDrag { size: (800, 600) },
        ],
    );
    assert_eq!(state, State::Entering);
    assert!(
        collect(step(
            &mut seq,
            &mut state,
            Event::TimerDue { attempt: old_attempt, now: old_deadline + Duration::from_secs(1) },
        ))
        .is_empty()
    );
    assert_eq!(state, State::Entering);

    // Leaving + ineligible PreprimeResize cleans up and returns to Idle.
    let _ = step(&mut seq, &mut state, Event::DragStarted { size: (800, 600), dwm_frame: 60 });
    let _ = step(&mut seq, &mut state, Event::ExitSizeMove { now: t0 });
    assert_eq!(
        collect(step(
            &mut seq,
            &mut state,
            Event::PreprimeResize {
                size: (800, 600),
                eligibility: Eligibility { d3d12_live: false, ..eligible() },
            },
        )),
        vec![Effect::AttachDcomp, Effect::ReleaseDragResources],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn preprime_resize_move_drag_still_stays_lazy_with_zero_effects() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();

    assert!(
        collect(step(&mut seq, &mut state, Event::EnterSizeMove { eligibility: eligible() }))
            .is_empty()
    );
    assert_eq!(state, State::Entering);
    assert!(collect(step(&mut seq, &mut state, Event::ExitSizeMove { now: t0 })).is_empty());
    assert_eq!(state, State::Idle);
}
