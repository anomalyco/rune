use core::time::Duration;

use super::{
    ChorePhase, Chores, HookStep, MAX_CONSECUTIVE_DRAW_DEFERRALS, NEAR_FRAME_HORIZON,
    PostFrameInputs, PostFramePiece, PostFrameStep,
};

fn at_phase(phase: ChorePhase) -> Chores {
    Chores {
        phase,
        yielded_for_frame: false,
        draw_skips: 0,
    }
}

#[test]
fn idle_drains_all_pieces_in_priority_order() {
    assert_eq!(NEAR_FRAME_HORIZON, Duration::from_millis(25));
    assert_eq!(MAX_CONSECUTIVE_DRAW_DEFERRALS, 1);

    let mut chores = Chores::default();
    assert_eq!(chores.phase, ChorePhase::Done);
    assert!(!chores.yielded_for_frame);
    assert_eq!(chores.draw_skips, 0);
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
        assert_eq!(chores.draw_skips, 0);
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
        (at_phase(ChorePhase::Hooks(HookStep::DropTarget)), false, false, false, PostFramePiece::Hook(HookStep::DropTarget)),
        (at_phase(ChorePhase::Hooks(HookStep::DirectManipulation)), false, false, false, PostFramePiece::Hook(HookStep::DirectManipulation)),
        (at_phase(ChorePhase::Hooks(HookStep::SessionLock)), false, false, false, PostFramePiece::Hook(HookStep::SessionLock)),
        (at_phase(ChorePhase::Hooks(HookStep::InputPane)), false, false, false, PostFramePiece::Hook(HookStep::InputPane)),
        (at_phase(ChorePhase::Ime), false, false, false, PostFramePiece::Ime),
        (Chores::default(), false, true, false, PostFramePiece::A11y),
        (Chores::default(), false, false, true, PostFramePiece::TextIdle),
    ];

    for (initial, gpu_owed, a11y_owed, text_idle_owed, expected) in cases {
        for (input_waiting, draw_due_now) in [(true, false), (false, true), (true, true)] {
            // Unyielded: yields without advancing and polls again; only `draw_due_now` increments
            // `draw_skips` (input takes priority without consuming the draw deferral slot).
            let mut chores = initial;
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
            assert_eq!(chores.draw_skips, u8::from(!input_waiting && draw_due_now));

            // Already yielded for an animated frame: stays yielded with `poll_again = false` and
            // does not consume `draw_skips`.
            let mut yielded = Chores {
                yielded_for_frame: true,
                ..initial
            };
            let yielded_step = yielded.step(PostFrameInputs {
                gpu_owed,
                a11y_owed,
                text_idle_owed,
                input_waiting,
                draw_due_now,
                next_frame_scheduled: true,
            });
            assert_eq!(
                yielded_step,
                PostFrameStep {
                    piece: None,
                    poll_again: false,
                }
            );
            assert_eq!(yielded.phase, initial.phase);
            assert!(yielded.yielded_for_frame);
            assert_eq!(yielded.draw_skips, 0);
        }

        // Clearing `input_waiting` and `draw_due_now` resets `draw_skips` and runs the piece.
        let mut chores = Chores {
            draw_skips: MAX_CONSECUTIVE_DRAW_DEFERRALS,
            ..initial
        };
        let step = chores.step(PostFrameInputs {
            gpu_owed,
            a11y_owed,
            text_idle_owed,
            ..PostFrameInputs::default()
        });
        assert_eq!(step.piece, Some(expected));
        assert_eq!(chores.draw_skips, 0);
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
fn yielded_latch_persists_across_input_and_draw_due_until_frame_turn() {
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

    // Mid-gap input and draw-due wakes while `next_frame_scheduled` stay latched with no poll.
    for (input_waiting, draw_due_now) in [(true, false), (false, true), (true, true)] {
        assert_eq!(
            chores.step(PostFrameInputs {
                input_waiting,
                draw_due_now,
                next_frame_scheduled: true,
                ..PostFrameInputs::default()
            }),
            PostFrameStep {
                piece: None,
                poll_again: false,
            }
        );
        assert!(chores.yielded_for_frame);
        assert_eq!(chores.phase, ChorePhase::Hooks(HookStep::DropTarget));
    }

    // Even a transient `input_waiting` with `next_frame_scheduled == false` preserves the latch so
    // a subsequent mid-gap wake with `next_frame_scheduled == true` cannot run a second hook.
    assert_eq!(
        chores.step(PostFrameInputs {
            input_waiting: true,
            next_frame_scheduled: false,
            ..PostFrameInputs::default()
        }),
        PostFrameStep {
            piece: None,
            poll_again: true,
        }
    );
    assert!(chores.yielded_for_frame);

    // A quiet mid-gap wake before `note_frame_turn()` must still withhold the second hook.
    assert_eq!(
        chores.step(PostFrameInputs {
            next_frame_scheduled: true,
            ..PostFrameInputs::default()
        }),
        PostFrameStep {
            piece: None,
            poll_again: false,
        }
    );
    assert!(chores.yielded_for_frame);
    assert_eq!(chores.phase, ChorePhase::Hooks(HookStep::DropTarget));

    chores.note_frame_turn();
    assert!(!chores.yielded_for_frame);
    assert_eq!(
        chores
            .step(PostFrameInputs {
                next_frame_scheduled: true,
                ..PostFrameInputs::default()
            })
            .piece,
        Some(PostFramePiece::Hook(HookStep::DropTarget))
    );
}

#[test]
fn continuous_unpaced_draw_due_makes_forward_progress_after_cap() {
    let mut chores = Chores::ready();
    let unpaced = PostFrameInputs {
        draw_due_now: true,
        next_frame_scheduled: true,
        ..PostFrameInputs::default()
    };

    // First due draw defers once; `note_frame_turn()` does not wipe `draw_skips`.
    for skip in 1..=MAX_CONSECUTIVE_DRAW_DEFERRALS {
        assert_eq!(
            chores.step(unpaced),
            PostFrameStep {
                piece: None,
                poll_again: true,
            }
        );
        assert_eq!(chores.draw_skips, skip);
        assert_eq!(chores.phase, ChorePhase::Ready);
        chores.note_frame_turn();
        assert_eq!(chores.draw_skips, skip);
    }

    // Once the deferral cap is reached, one piece runs instead of starving forever.
    assert_eq!(chores.step(unpaced).piece, Some(PostFramePiece::Ready));
    assert_eq!(chores.draw_skips, 0);
    assert!(!chores.finish_turn(true, true));
    assert!(chores.yielded_for_frame);

    // Mid-gap wake before the next frame is ignored without burning `draw_skips`.
    assert_eq!(
        chores.step(unpaced),
        PostFrameStep {
            piece: None,
            poll_again: false,
        }
    );
    assert_eq!(chores.draw_skips, 0);

    // After the frame turn, burn the draw deferral slot, then interleave `input_waiting`: input
    // still wins immediately, yet does not reset `draw_skips` so the hook runs once input clears.
    chores.note_frame_turn();
    assert_eq!(chores.step(unpaced).piece, None);
    assert_eq!(chores.draw_skips, MAX_CONSECUTIVE_DRAW_DEFERRALS);
    assert_eq!(
        chores.step(PostFrameInputs {
            input_waiting: true,
            draw_due_now: true,
            next_frame_scheduled: true,
            ..PostFrameInputs::default()
        }),
        PostFrameStep {
            piece: None,
            poll_again: true,
        }
    );
    assert_eq!(chores.draw_skips, MAX_CONSECUTIVE_DRAW_DEFERRALS);
    assert_eq!(
        chores.step(unpaced).piece,
        Some(PostFramePiece::Hook(HookStep::DropTarget))
    );
    assert!(!chores.finish_turn(true, true));

    // Remaining pieces all finish within a bounded number of continuous unpaced frames.
    let mut ran = Vec::new();
    for _ in 0..16 {
        chores.note_frame_turn();
        let step = chores.step(unpaced);
        if let Some(piece) = step.piece {
            ran.push(piece);
            let _ = chores.finish_turn(!chores.is_done(), true);
        }
        if chores.is_done() {
            break;
        }
    }
    assert_eq!(
        ran,
        vec![
            PostFramePiece::Hook(HookStep::DirectManipulation),
            PostFramePiece::Hook(HookStep::SessionLock),
            PostFramePiece::Hook(HookStep::InputPane),
            PostFramePiece::Ime,
        ]
    );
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

    // If all owed work disappears while yielded, both latches clear and polling stops.
    let mut external = Chores {
        phase: ChorePhase::Done,
        yielded_for_frame: true,
        draw_skips: MAX_CONSECUTIVE_DRAW_DEFERRALS,
    };
    assert_eq!(
        external.step(PostFrameInputs {
            draw_due_now: true,
            next_frame_scheduled: true,
            ..PostFrameInputs::default()
        }),
        PostFrameStep {
            piece: None,
            poll_again: false,
        }
    );
    assert!(!external.yielded_for_frame);
    assert_eq!(external.draw_skips, 0);
}
