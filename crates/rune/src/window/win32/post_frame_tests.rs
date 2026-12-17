use core::time::Duration;

use super::{
    ChorePhase, Chores, HookStep, NEAR_FRAME_HORIZON, PostFrameInputs, PostFramePiece,
    PostFrameStep,
};

#[test]
fn idle_drains_all_pieces_in_priority_order() {
    assert_eq!(NEAR_FRAME_HORIZON, Duration::from_millis(25));

    let mut chores = Chores::default();
    assert_eq!(chores.phase, ChorePhase::Done);
    assert!(!chores.yielded_for_frame);
    assert!(chores.is_done());
    assert_eq!(
        chores.step(PostFrameInputs::default()),
        PostFrameStep {
            piece: None,
            poll_again: false,
        }
    );

    chores = Chores::ready();
    assert_eq!(chores.phase, ChorePhase::Ready);
    assert!(!chores.is_done());

    let mut gpu_owed = true;
    let mut a11y_owed = true;
    let mut text_idle_owed = true;
    let mut ran = Vec::new();
    let mut polls = Vec::new();

    for _ in 0..16 {
        let step = chores.step(PostFrameInputs {
            gpu_owed,
            a11y_owed,
            text_idle_owed,
            ..PostFrameInputs::default()
        });
        let Some(piece) = step.piece else {
            assert!(!step.poll_again);
            break;
        };
        if piece == PostFramePiece::GpuStart {
            assert_eq!(chores.phase, ChorePhase::Ready, "GpuStart must not advance phase");
            gpu_owed = false;
        } else if piece == PostFramePiece::A11y {
            a11y_owed = false;
        } else if piece == PostFramePiece::TextIdle {
            text_idle_owed = false;
        }
        ran.push(piece);
        let still_owed = !chores.is_done() || gpu_owed || a11y_owed || text_idle_owed;
        polls.push(chores.finish_turn(still_owed, false));
        assert!(!chores.yielded_for_frame);
    }

    assert_eq!(
        ran,
        vec![
            PostFramePiece::GpuStart,
            PostFramePiece::Ready,
            PostFramePiece::Hook(HookStep::DropTarget),
            PostFramePiece::Hook(HookStep::DirectManipulation),
            PostFramePiece::Hook(HookStep::SessionLock),
            PostFramePiece::Hook(HookStep::InputPane),
            PostFramePiece::Ime,
            PostFramePiece::A11y,
            PostFramePiece::TextIdle,
        ]
    );
    assert_eq!(polls, vec![true, true, true, true, true, true, true, true, false]);
    assert!(chores.is_done());
}

#[test]
fn yields_without_advancing_when_input_or_draw_due_at_every_phase() {
    let cases = [
        (Chores::ready(), true, false, false, PostFramePiece::GpuStart),
        (Chores::ready(), false, false, false, PostFramePiece::Ready),
        (
            Chores {
                phase: ChorePhase::Hooks(HookStep::DropTarget),
                yielded_for_frame: false,
            },
            false,
            false,
            false,
            PostFramePiece::Hook(HookStep::DropTarget),
        ),
        (
            Chores {
                phase: ChorePhase::Hooks(HookStep::DirectManipulation),
                yielded_for_frame: false,
            },
            false,
            false,
            false,
            PostFramePiece::Hook(HookStep::DirectManipulation),
        ),
        (
            Chores {
                phase: ChorePhase::Hooks(HookStep::SessionLock),
                yielded_for_frame: false,
            },
            false,
            false,
            false,
            PostFramePiece::Hook(HookStep::SessionLock),
        ),
        (
            Chores {
                phase: ChorePhase::Hooks(HookStep::InputPane),
                yielded_for_frame: false,
            },
            false,
            false,
            false,
            PostFramePiece::Hook(HookStep::InputPane),
        ),
        (
            Chores {
                phase: ChorePhase::Ime,
                yielded_for_frame: false,
            },
            false,
            false,
            false,
            PostFramePiece::Ime,
        ),
        (Chores::default(), false, true, false, PostFramePiece::A11y),
        (Chores::default(), false, false, true, PostFramePiece::TextIdle),
    ];

    for (initial, gpu_owed, a11y_owed, text_idle_owed, expected) in cases {
        for (input_waiting, draw_due_now) in [(true, false), (false, true), (true, true)] {
            let mut chores = initial;
            chores.yielded_for_frame = true;
            let step = chores.step(PostFrameInputs {
                gpu_owed,
                a11y_owed,
                text_idle_owed,
                input_waiting,
                draw_due_now,
                next_frame_scheduled: true,
            });
            assert_eq!(
                step,
                PostFrameStep {
                    piece: None,
                    poll_again: true,
                }
            );
            assert_eq!(chores.phase, initial.phase);
            assert!(!chores.yielded_for_frame);
        }

        let mut chores = initial;
        let step = chores.step(PostFrameInputs {
            gpu_owed,
            a11y_owed,
            text_idle_owed,
            ..PostFrameInputs::default()
        });
        assert_eq!(step.piece, Some(expected));
    }
}

#[test]
fn animated_frame_runs_at_most_one_piece_and_ignores_mid_gap_wakes() {
    let mut chores = Chores::ready();
    let expected = [
        PostFramePiece::Ready,
        PostFramePiece::Hook(HookStep::DropTarget),
        PostFramePiece::Hook(HookStep::DirectManipulation),
        PostFramePiece::Hook(HookStep::SessionLock),
        PostFramePiece::Hook(HookStep::InputPane),
        PostFramePiece::Ime,
    ];
    let animated = PostFrameInputs {
        next_frame_scheduled: true,
        ..PostFrameInputs::default()
    };

    for (idx, piece) in expected.into_iter().enumerate() {
        let step = chores.step(animated);
        assert_eq!(step.piece, Some(piece), "frame {idx}");
        let still_owed = !chores.is_done();
        let poll_again = chores.finish_turn(still_owed, true);
        assert!(!poll_again, "animated frame {idx} must not spin with Poll");

        if still_owed {
            assert!(chores.yielded_for_frame);
            let phase_after = chores.phase;
            for _ in 0..3 {
                assert_eq!(
                    chores.step(animated),
                    PostFrameStep {
                        piece: None,
                        poll_again: false,
                    }
                );
                assert_eq!(chores.phase, phase_after);
                assert!(chores.yielded_for_frame);
            }
            chores.note_frame_turn();
            assert!(!chores.yielded_for_frame);
        } else {
            assert!(!chores.yielded_for_frame);
        }
    }
    assert!(chores.is_done());
}

#[test]
fn animation_settling_and_clearing_owed_work_unblock_immediately() {
    let mut chores = Chores::ready();
    assert_eq!(
        chores
            .step(PostFrameInputs {
                next_frame_scheduled: true,
                ..PostFrameInputs::default()
            })
            .piece,
        Some(PostFramePiece::Ready)
    );
    assert!(!chores.finish_turn(true, true));
    assert!(chores.yielded_for_frame);

    // Without `note_frame_turn`, settling `next_frame_scheduled` to false resumes immediately.
    let step = chores.step(PostFrameInputs::default());
    assert_eq!(step.piece, Some(PostFramePiece::Hook(HookStep::DropTarget)));
    assert!(!chores.yielded_for_frame);
    assert!(chores.finish_turn(true, false));
    assert!(!chores.yielded_for_frame);

    // If all owed work disappears while yielded, the latch clears and polling stops.
    let mut external = Chores {
        phase: ChorePhase::Done,
        yielded_for_frame: true,
    };
    assert_eq!(
        external.step(PostFrameInputs {
            next_frame_scheduled: true,
            ..PostFrameInputs::default()
        }),
        PostFrameStep {
            piece: None,
            poll_again: false,
        }
    );
    assert!(!external.yielded_for_frame);
}
