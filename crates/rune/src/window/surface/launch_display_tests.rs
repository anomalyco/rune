use super::{
    LaunchDisplay, LaunchDisplayEffect, LaunchDisplayEvent, should_attach_launch_hook,
    should_detach_temporary_hook,
};

#[test]
fn first_frame_displayed_before_uncovered_suppresses_redundant_redraw() {
    let mut state = LaunchDisplay::default();
    assert!(!state.awaiting_display());
    assert!(!state.watches_skip());

    assert!(
        state
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation: true })
            .is_empty()
    );
    assert_eq!(state, LaunchDisplay::AwaitingDisplay { skipped: false, has_confirmation: true });
    assert!(state.awaiting_display());
    assert!(state.watches_skip());

    assert!(state.step(LaunchDisplayEvent::DrawableDisplayed).is_empty());
    assert_eq!(state, LaunchDisplay::Settled);
    assert!(!state.awaiting_display());
    assert!(!state.watches_skip());

    assert!(
        state.step(LaunchDisplayEvent::Uncovered).is_empty(),
        "uncovering after the launch frame already displayed must not trigger an extra redraw"
    );
    assert_eq!(state, LaunchDisplay::Settled);
}

#[test]
fn pre_order_in_skipped_drawable_waits_for_uncovered_then_redraws_once_immediately() {
    let mut state = LaunchDisplay::Settled;
    assert!(
        state
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation: true })
            .is_empty()
    );

    // Skipped while still occluded/pre-order-in: remember the skip without redrawing off-screen.
    assert!(
        state
            .step(LaunchDisplayEvent::DrawableSkipped { uncovered: false })
            .is_empty(),
        "must not redraw while window is still occluded before order-in"
    );
    assert_eq!(state, LaunchDisplay::AwaitingDisplay { skipped: true, has_confirmation: true });
    assert!(state.awaiting_display());
    assert!(!state.watches_skip());

    // The moment window.uncovered arrives, request an immediate redraw bypassing display-link wait.
    let effects: Vec<_> = state.step(LaunchDisplayEvent::Uncovered).into_iter().collect();
    assert_eq!(effects, vec![LaunchDisplayEffect::RedrawNow]);
    assert_eq!(state, LaunchDisplay::RedrawnAfterUncover);
    assert!(state.awaiting_display());
    assert!(!state.watches_skip());

    // Duplicate uncover or late skipped notifications never trigger a second recovery redraw.
    assert!(state.step(LaunchDisplayEvent::Uncovered).is_empty());
    assert!(
        state
            .step(LaunchDisplayEvent::DrawableSkipped { uncovered: true })
            .is_empty()
    );

    // Once the replacement drawable displays, return to steady state.
    assert!(state.step(LaunchDisplayEvent::DrawableDisplayed).is_empty());
    assert_eq!(state, LaunchDisplay::Settled);
}

#[test]
fn uncovered_while_awaiting_unskipped_drawable_suppresses_redundant_redraw_until_display() {
    let mut state = LaunchDisplay::Settled;
    assert!(
        state
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation: true })
            .is_empty()
    );

    // Occluded(false) arriving before Metal's addPresentedHandler must not re-encode Frame 2
    // while confirmation is attached and Frame 1 has not been reported skipped.
    assert!(state.step(LaunchDisplayEvent::Uncovered).is_empty());
    assert_eq!(state, LaunchDisplay::AwaitingDisplay { skipped: false, has_confirmation: true });
    assert!(state.awaiting_display());
    assert!(state.watches_skip());

    // Once Frame 1 displays, return cleanly to steady state with zero recovery redraws.
    assert!(state.step(LaunchDisplayEvent::DrawableDisplayed).is_empty());
    assert_eq!(state, LaunchDisplay::Settled);
    assert!(!state.awaiting_display());
    assert!(!state.watches_skip());
}

#[test]
fn uncovered_while_awaiting_unskipped_drawable_recovers_if_metal_later_reports_skipped() {
    let mut state = LaunchDisplay::Settled;
    assert!(
        state
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation: true })
            .is_empty()
    );

    // Uncovered before presented/skipped confirmation keeps watching skip notifications.
    assert!(state.step(LaunchDisplayEvent::Uncovered).is_empty());
    assert_eq!(state, LaunchDisplay::AwaitingDisplay { skipped: false, has_confirmation: true });
    assert!(state.watches_skip());

    // If Metal later reports Frame 1 skipped on the now-uncovered window, redraw once immediately.
    let effects: Vec<_> = state
        .step(LaunchDisplayEvent::DrawableSkipped { uncovered: true })
        .into_iter()
        .collect();
    assert_eq!(effects, vec![LaunchDisplayEffect::RedrawNow]);
    assert_eq!(state, LaunchDisplay::RedrawnAfterUncover);
    assert!(!state.watches_skip());

    // Duplicate uncover or skipped notices never fire a second recovery redraw.
    assert!(state.step(LaunchDisplayEvent::Uncovered).is_empty());
    assert!(
        state
            .step(LaunchDisplayEvent::DrawableSkipped { uncovered: true })
            .is_empty()
    );
    assert!(state.step(LaunchDisplayEvent::DrawableDisplayed).is_empty());
    assert_eq!(state, LaunchDisplay::Settled);
}

#[test]
fn uncovered_without_confirmation_hook_triggers_immediate_recovery_redraw_once() {
    let mut state = LaunchDisplay::Settled;
    assert!(
        state
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation: false })
            .is_empty()
    );
    assert_eq!(state, LaunchDisplay::AwaitingDisplay { skipped: false, has_confirmation: false });
    assert!(state.awaiting_display());
    assert!(!state.watches_skip());

    // Without LayerHook confirmation, Uncovered must fall back to one immediate redraw so an
    // idle window cannot remain blank if the pre-order-in drawable was skipped.
    let effects: Vec<_> = state.step(LaunchDisplayEvent::Uncovered).into_iter().collect();
    assert_eq!(effects, vec![LaunchDisplayEffect::RedrawNow]);
    assert_eq!(state, LaunchDisplay::RedrawnAfterUncover);

    // Duplicate uncover never fires a second recovery redraw.
    assert!(state.step(LaunchDisplayEvent::Uncovered).is_empty());
    assert!(state.step(LaunchDisplayEvent::Reset).is_empty());
    assert_eq!(state, LaunchDisplay::Settled);
}

#[test]
fn skipped_drawable_on_already_uncovered_window_triggers_immediate_redraw() {
    let mut state = LaunchDisplay::Settled;
    assert!(
        state
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation: true })
            .is_empty()
    );

    let effects: Vec<_> = state
        .step(LaunchDisplayEvent::DrawableSkipped { uncovered: true })
        .into_iter()
        .collect();
    assert_eq!(effects, vec![LaunchDisplayEffect::RedrawNow]);
    assert_eq!(state, LaunchDisplay::RedrawnAfterUncover);

    // A later uncover does not trigger a duplicate redraw.
    assert!(state.step(LaunchDisplayEvent::Uncovered).is_empty());
    assert!(state.step(LaunchDisplayEvent::DrawableDisplayed).is_empty());
    assert_eq!(state, LaunchDisplay::Settled);
}

#[test]
fn reset_cancels_pending_launch_recovery() {
    let mut state = LaunchDisplay::Settled;
    assert!(
        state
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation: true })
            .is_empty()
    );
    assert!(state.step(LaunchDisplayEvent::Reset).is_empty());
    assert_eq!(state, LaunchDisplay::Settled);
    assert!(state.step(LaunchDisplayEvent::Uncovered).is_empty());
}

#[test]
fn temporary_launch_hook_attaches_without_present_hook_and_detaches_after_first_display() {
    // No persistent hook (no trace, no on_frame_presented, no shadow): attaches on visible launch
    // window even without a present hook so frame.first.on_display is recorded.
    assert!(should_attach_launch_hook(false, true, false, false));
    // Also attaches for a hidden/panel window while frame.first.on_display is still unrecorded.
    assert!(should_attach_launch_hook(false, false, true, false));
    // Once frame.first.on_display is recorded, a hidden panel does not need a temporary hook,
    // while a new visible regular window still attaches briefly to track launch display.
    assert!(!should_attach_launch_hook(false, false, true, true));
    assert!(should_attach_launch_hook(false, true, false, true));
    // Never attaches a duplicate temporary hook when a persistent log already exists.
    assert!(!should_attach_launch_hook(true, true, false, false));

    // Detaches once settled and displayed with no persistent log, shadow, or after_presented.
    assert!(should_detach_temporary_hook(false, false, false, LaunchDisplay::Settled, true));
    // Stays attached while still waiting for first drawable to display.
    assert!(!should_detach_temporary_hook(
        false,
        false,
        false,
        LaunchDisplay::AwaitingDisplay { skipped: false, has_confirmation: true },
        false,
    ));
    assert!(!should_detach_temporary_hook(false, false, false, LaunchDisplay::Settled, false));
    // Stays attached while any persistent consumer or one-shot after_presented needs it.
    assert!(!should_detach_temporary_hook(true, false, false, LaunchDisplay::Settled, true));
    assert!(!should_detach_temporary_hook(false, true, false, LaunchDisplay::Settled, true));
    assert!(!should_detach_temporary_hook(false, false, true, LaunchDisplay::Settled, true));
}
