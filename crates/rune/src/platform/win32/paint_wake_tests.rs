use super::{
    BlitDecision, FullBlitReasons, PaintWakeEffect, PaintWakeEvent, PaintWakeState,
    decide_cpu_blit, step_paint_wake,
};

#[test]
fn internal_wake_with_unchanged_pixels_skips_blit_and_dirty_tiles_avoid_full_blit() {
    let mut state = PaintWakeState::default();

    // Caption hover, DirectManipulation contact, tablet/locale setting change, or modal tick.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert!(state.internal_wake_queued());
    assert!(!state.repaint_owed(false));

    // Windows delivers WM_PAINT from RDW_INTERNALPAINT with an empty OS update region.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert!(state.in_paint());
    assert!(!state.internal_wake_queued());
    assert!(!state.os_expose_owed());
    assert!(!state.repaint_owed(false));

    // Unchanged pixels: 0 DIB copies (Blit::All is NOT forced).
    let steady = FullBlitReasons {
        os_expose: state.repaint_owed(false),
        resized: false,
        dpi_changed: false,
        backing_lost: false,
    };
    assert_eq!(decide_cpu_blit(steady, false), BlitDecision::Skip);

    // Changed caption/caret/scroll tiles: tight dirty-rect blit only, never Blit::All.
    assert_eq!(decide_cpu_blit(steady, true), BlitDecision::DirtyRects);

    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint),
        PaintWakeEffect::None,
    );
    assert!(!state.in_paint());
}

#[test]
fn real_os_expose_requires_full_blit_including_when_winit_buffers_wm_paint() {
    let mut state = PaintWakeState::default();

    // Live GetUpdateRect != 0 outside or inside WM_PAINT always reports repaint owed.
    assert!(state.repaint_owed(true));
    assert_eq!(
        decide_cpu_blit(
            FullBlitReasons { os_expose: state.repaint_owed(true), ..Default::default() },
            false,
        ),
        BlitDecision::Full,
    );

    // Buffered WM_PAINT: Windows exposes the window (GetUpdateRect != 0), winit buffers
    // RedrawRequested and runs DefWindowProcW (clearing GetUpdateRect) before re-posting
    // RDW_INTERNALPAINT. Latched os_expose_owed must survive until a full CPU blit runs.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: true }),
        PaintWakeEffect::None,
    );
    assert!(state.os_expose_owed());
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
    assert!(state.os_expose_owed(), "buffered WM_PAINT without CPU blit must retain OS expose debt");

    // Deferred WM_PAINT arrives with live GetUpdateRect == 0; latched debt still demands Blit::All.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert!(state.repaint_owed(false));
    assert_eq!(
        decide_cpu_blit(
            FullBlitReasons { os_expose: state.repaint_owed(false), ..Default::default() },
            false,
        ),
        BlitDecision::Full,
    );

    // Once Blit::All runs, AcknowledgeOsExpose clears latched debt.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::AcknowledgeOsExpose),
        PaintWakeEffect::None,
    );
    assert!(!state.os_expose_owed());
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);

    // A follow-up internal-only wake with unchanged pixels skips blitting again.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert!(!state.repaint_owed(false));
    assert_eq!(
        decide_cpu_blit(
            FullBlitReasons { os_expose: state.repaint_owed(false), ..Default::default() },
            false,
        ),
        BlitDecision::Skip,
    );
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
}

#[test]
fn resize_dpi_change_and_lost_backing_always_require_full_blit() {
    let cases = [
        ("resize", FullBlitReasons { resized: true, ..Default::default() }),
        ("dpi_change", FullBlitReasons { dpi_changed: true, ..Default::default() }),
        ("lost_backing", FullBlitReasons { backing_lost: true, ..Default::default() }),
        ("os_expose", FullBlitReasons { os_expose: true, ..Default::default() }),
    ];
    for (label, reasons) in cases {
        assert!(reasons.needs_full_blit(), "{label} must set needs_full_blit");
        assert_eq!(
            decide_cpu_blit(reasons, false),
            BlitDecision::Full,
            "{label} with empty rects must still blit full client"
        );
        assert_eq!(
            decide_cpu_blit(reasons, true),
            BlitDecision::Full,
            "{label} with dirty rects must still blit full client"
        );
    }
}

#[test]
fn internal_wakes_coalesce_outside_paint_and_rearm_once_when_raised_during_paint() {
    let mut state = PaintWakeState::default();

    // Burst of internal wakes outside WM_PAINT coalesces to one RDW_INTERNALPAINT.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::None,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::None,
    );
    assert!(state.internal_wake_queued());

    // Enter WM_PAINT (and a nested WM_PAINT): re-entrant wakes defer until outermost exit so
    // DefWindowProcW cannot clear RDW_INTERNALPAINT before the next turn sees it.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::None,
    );
    assert!(state.rearm_after_paint());

    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::None,
    );
    // Inner WM_PAINT exit must not re-arm prematurely while outer WM_PAINT is still active.
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
    assert!(state.in_paint());
    assert!(state.rearm_after_paint());

    // Outermost WM_PAINT exit re-arms exactly once after DefWindowProcW has run.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert!(!state.in_paint());
    assert!(!state.rearm_after_paint());
    assert!(state.internal_wake_queued());
}

#[test]
fn internal_wake_coalesced_with_real_os_expose_never_hides_expose_debt() {
    let mut state = PaintWakeState::default();

    // App schedules an internal wake first, then another window uncovers part of ours before
    // WM_PAINT runs; Windows coalesces both into one WM_PAINT with GetUpdateRect != 0.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: true }),
        PaintWakeEffect::None,
    );
    assert!(state.repaint_owed(true));
    assert!(state.repaint_owed(false));
    assert_eq!(
        decide_cpu_blit(
            FullBlitReasons { os_expose: state.repaint_owed(true), ..Default::default() },
            false,
        ),
        BlitDecision::Full,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::AcknowledgeOsExpose),
        PaintWakeEffect::None,
    );
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
}

#[test]
fn drop_internal_paint_clears_queued_wake_without_hiding_os_expose() {
    let mut state = PaintWakeState::default();

    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: true }),
        PaintWakeEffect::None,
    );
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );

    // RDW_NOINTERNALPAINT clears only the internal wake flag, never the OS expose debt.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::DropInternalPaint),
        PaintWakeEffect::None,
    );
    assert!(!state.internal_wake_queued());
    assert!(state.os_expose_owed());
    assert!(state.repaint_owed(false));

    // A fresh internal wake can arm again after DropInternalPaint.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
}

#[test]
fn scoped_run_in_paint_latches_fresh_os_expose_and_preserves_queued_internal_wake() {
    let mut state = PaintWakeState::default();
    assert!(!state.os_expose_owed());
    assert!(!state.repaint_owed(false));

    // A scoped paint with an empty update region does not fabricate OS expose debt.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginScopedPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndScopedPaint), PaintWakeEffect::None);
    assert!(!state.os_expose_owed());
    assert!(!state.repaint_owed(false));

    // Queue an internal wake with zero pre-latched OS expose debt, then enter scoped run_in_paint
    // while Windows has a fresh OS update region pending (sampled via GetUpdateRect before
    // BeginPaint validates it).
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert!(!state.os_expose_owed());

    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginScopedPaint { has_os_update_region: true }),
        PaintWakeEffect::None,
    );
    assert!(state.in_paint());
    assert!(state.rearm_after_paint());
    assert!(state.os_expose_owed());

    // EndScopedPaint re-arms RDW_INTERNALPAINT after EndPaint cleared it, and preserves the
    // freshly latched OS expose debt even after BeginPaint/EndPaint validated the live region.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::EndScopedPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert!(!state.in_paint());
    assert!(state.internal_wake_queued());
    assert!(state.os_expose_owed());
    assert!(state.repaint_owed(false));
    assert_eq!(
        decide_cpu_blit(
            FullBlitReasons { os_expose: state.repaint_owed(false), ..Default::default() },
            false,
        ),
        BlitDecision::Full,
    );

    // A follow-up scoped paint with no new live region keeps the latched debt intact.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginScopedPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::EndScopedPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    assert!(state.os_expose_owed());
}

#[test]
fn failed_full_blit_preserves_os_expose_debt_until_present_succeeds() {
    let mut state = PaintWakeState::default();

    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: true }),
        PaintWakeEffect::None,
    );
    // Simulate GetDC/BitBlt failure during BlitDecision::Full: AcknowledgeOsExpose is skipped.
    assert_eq!(
        decide_cpu_blit(
            FullBlitReasons { os_expose: state.repaint_owed(true), ..Default::default() },
            false,
        ),
        BlitDecision::Full,
    );
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
    assert!(state.os_expose_owed());
    assert!(state.repaint_owed(false));

    // Next frame retries full blit even though DefWindowProcW already validated GetUpdateRect.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::BeginWmPaint { has_os_update_region: false }),
        PaintWakeEffect::None,
    );
    assert_eq!(
        decide_cpu_blit(
            FullBlitReasons { os_expose: state.repaint_owed(false), ..Default::default() },
            false,
        ),
        BlitDecision::Full,
    );
    // Once Dib::present succeeds, AcknowledgeOsExpose clears the debt.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::AcknowledgeOsExpose),
        PaintWakeEffect::None,
    );
    assert!(!state.os_expose_owed());
    assert_eq!(step_paint_wake(&mut state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
    assert!(!state.repaint_owed(false));
}

#[test]
fn modal_loop_steady_ticks_avoid_full_blit_while_resize_and_expose_keep_full_blit() {
    let mut state = PaintWakeState::default();
    let mut full_copies = 0u32;
    let mut partial_copies = 0u32;
    let mut skipped = 0u32;

    let mut run_turn = |state: &mut PaintWakeState,
                        os_expose: bool,
                        resized: bool,
                        dpi_changed: bool,
                        dirty: bool| {
        assert_eq!(
            step_paint_wake(state, PaintWakeEvent::BeginWmPaint { has_os_update_region: os_expose }),
            PaintWakeEffect::None,
        );
        let owed = state.repaint_owed(os_expose);
        let decision = decide_cpu_blit(
            FullBlitReasons { os_expose: owed, resized, dpi_changed, backing_lost: false },
            dirty,
        );
        match decision {
            BlitDecision::Full => {
                full_copies += 1;
                assert_eq!(
                    step_paint_wake(state, PaintWakeEvent::AcknowledgeOsExpose),
                    PaintWakeEffect::None,
                );
            }
            BlitDecision::DirtyRects => partial_copies += 1,
            BlitDecision::Skip => skipped += 1,
        }
        assert_eq!(step_paint_wake(state, PaintWakeEvent::EndWmPaint), PaintWakeEffect::None);
    };

    // 5 modal WM_TIMER ticks while holding the title bar still with unchanged pixels -> 0 copies.
    for _ in 0..5 {
        assert_eq!(
            step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
            PaintWakeEffect::RequestInternalPaint,
        );
        run_turn(&mut state, false, false, false, false);
    }
    assert_eq!((full_copies, partial_copies, skipped), (0, 0, 5));

    // 3 modal ticks with a blinking caret / spinner -> partial copies only, 0 full copies.
    for _ in 0..3 {
        assert_eq!(
            step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
            PaintWakeEffect::RequestInternalPaint,
        );
        run_turn(&mut state, false, false, false, true);
    }
    assert_eq!((full_copies, partial_copies, skipped), (0, 3, 5));

    // User drags border to resize -> Full blit.
    run_turn(&mut state, false, true, false, true);
    // Window crosses to a higher-DPI display -> Full blit.
    run_turn(&mut state, false, false, true, false);
    // Another window uncovers part of ours (real OS expose) -> Full blit.
    run_turn(&mut state, true, false, false, false);
    assert_eq!((full_copies, partial_copies, skipped), (3, 3, 5));

    // Subsequent internal wake with unchanged pixels returns to 0 copies.
    assert_eq!(
        step_paint_wake(&mut state, PaintWakeEvent::RequestInternalPaint),
        PaintWakeEffect::RequestInternalPaint,
    );
    run_turn(&mut state, false, false, false, false);
    assert_eq!((full_copies, partial_copies, skipped), (3, 3, 6));
}