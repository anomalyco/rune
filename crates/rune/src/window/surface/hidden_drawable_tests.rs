use super::{HiddenDrawable, HiddenDrawableEffect, HiddenDrawableEvent};

fn effects(state: &mut HiddenDrawable, event: HiddenDrawableEvent) -> Vec<HiddenDrawableEffect> {
    state.step(event).into_iter().collect()
}

#[test]
fn hide_shrinks_once_and_wake_restores_once() {
    let mut state = HiddenDrawable::default();
    assert_eq!(state, HiddenDrawable::Full);

    // Waking or configuring while already Full is a no-op.
    assert!(effects(&mut state, HiddenDrawableEvent::Wake).is_empty());
    assert!(effects(&mut state, HiddenDrawableEvent::Configured).is_empty());
    assert_eq!(state, HiddenDrawable::Full);

    // First Hide emits Shrink; repeated Hide is idempotent.
    assert_eq!(effects(&mut state, HiddenDrawableEvent::Hide), vec![HiddenDrawableEffect::Shrink]);
    assert_eq!(state, HiddenDrawable::Shrunk);
    assert!(effects(&mut state, HiddenDrawableEvent::Hide).is_empty());
    assert_eq!(state, HiddenDrawable::Shrunk);

    // First Wake emits Restore; repeated Wake is a no-op.
    assert_eq!(effects(&mut state, HiddenDrawableEvent::Wake), vec![HiddenDrawableEffect::Restore]);
    assert_eq!(state, HiddenDrawable::Full);
    assert!(effects(&mut state, HiddenDrawableEvent::Wake).is_empty());
    assert_eq!(state, HiddenDrawable::Full);
}

#[test]
fn configure_while_shrunk_clears_state_without_redundant_restore() {
    let mut state = HiddenDrawable::Full;
    assert_eq!(effects(&mut state, HiddenDrawableEvent::Hide), vec![HiddenDrawableEffect::Shrink]);
    assert_eq!(state, HiddenDrawable::Shrunk);

    // A resize or reblend configures the surface at its real size, clearing Shrunk.
    assert!(effects(&mut state, HiddenDrawableEvent::Configured).is_empty());
    assert_eq!(state, HiddenDrawable::Full);

    // Subsequent Wake does not redundantly set drawableSize again.
    assert!(effects(&mut state, HiddenDrawableEvent::Wake).is_empty());
    assert_eq!(state, HiddenDrawable::Full);
}

#[test]
fn shrink_policies_exclude_launchers_fading_overlays_and_released_surfaces() {
    // Ordinary hidden windows shrink; launchers and release_gpu_when_closed do not.
    assert!(HiddenDrawable::should_shrink_window(false, false));
    assert!(!HiddenDrawable::should_shrink_window(true, false));
    assert!(!HiddenDrawable::should_shrink_window(false, true));
    assert!(!HiddenDrawable::should_shrink_window(true, true));

    // Overlays shrink only once fully hidden (!drawing) and keeping their surface (!release_now).
    assert!(HiddenDrawable::should_shrink_overlay(false, false));
    assert!(!HiddenDrawable::should_shrink_overlay(true, false));
    assert!(!HiddenDrawable::should_shrink_overlay(false, true));
    assert!(!HiddenDrawable::should_shrink_overlay(true, true));
}

#[test]
fn minimize_and_occlusion_shrink_once_and_restore_before_visible_acquire() {
    let mut state = HiddenDrawable::Full;

    // Minimized or fully occluded emits Shrink once; repeated Unseen or Hide is idempotent.
    assert_eq!(
        effects(&mut state, HiddenDrawableEvent::Unseen),
        vec![HiddenDrawableEffect::Shrink],
    );
    assert_eq!(state, HiddenDrawable::Shrunk);
    assert!(effects(&mut state, HiddenDrawableEvent::Unseen).is_empty());
    assert!(effects(&mut state, HiddenDrawableEvent::Hide).is_empty());
    assert_eq!(state, HiddenDrawable::Shrunk);

    // Next visible acquire wakes and restores configured (width, height) once.
    assert_eq!(
        effects(&mut state, HiddenDrawableEvent::Wake),
        vec![HiddenDrawableEffect::Restore],
    );
    assert_eq!(state, HiddenDrawable::Full);
    assert!(effects(&mut state, HiddenDrawableEvent::Wake).is_empty());

    // Resize while minimized/occluded clears Shrunk via Configured without redundant Restore.
    assert_eq!(
        effects(&mut state, HiddenDrawableEvent::Unseen),
        vec![HiddenDrawableEffect::Shrink],
    );
    assert!(effects(&mut state, HiddenDrawableEvent::Configured).is_empty());
    assert_eq!(state, HiddenDrawable::Full);
    assert!(effects(&mut state, HiddenDrawableEvent::Wake).is_empty());
}

#[test]
fn unseen_window_policy_requires_configured_non_zero_non_launcher_unseen_surface() {
    assert!(HiddenDrawable::should_shrink_unseen_window(false, true, (1440, 900), true));
    // Visible window never shrinks.
    assert!(!HiddenDrawable::should_shrink_unseen_window(false, true, (1440, 900), false));
    // Launchers keep full-size drawables to reveal cached frames immediately.
    assert!(!HiddenDrawable::should_shrink_unseen_window(true, true, (1440, 900), true));
    // Unconfigured or zero-sized surfaces never shrink.
    assert!(!HiddenDrawable::should_shrink_unseen_window(false, false, (1440, 900), true));
    assert!(!HiddenDrawable::should_shrink_unseen_window(false, true, (0, 900), true));
    assert!(!HiddenDrawable::should_shrink_unseen_window(false, true, (1440, 0), true));
}

#[test]
fn in_flight_hide_drains_and_repurges_without_stalling_or_blocking_wake() {
    let mut state = HiddenDrawable::Full;
    assert!(!state.is_shrunk() && !state.is_draining());
    // InFlight / Drained while Full are no-ops.
    assert!(effects(&mut state, HiddenDrawableEvent::InFlight).is_empty());
    assert!(effects(&mut state, HiddenDrawableEvent::Drained).is_empty());

    // Hide while a frame is in flight transitions Full -> Shrunk -> Draining.
    assert_eq!(effects(&mut state, HiddenDrawableEvent::Hide), vec![HiddenDrawableEffect::Shrink]);
    assert!(effects(&mut state, HiddenDrawableEvent::InFlight).is_empty());
    assert_eq!(state, HiddenDrawable::Draining);
    assert!(state.is_shrunk() && state.is_draining());
    // Repeated Hide / Unseen / InFlight while Draining emit nothing.
    assert!(effects(&mut state, HiddenDrawableEvent::Hide).is_empty());
    assert!(effects(&mut state, HiddenDrawableEvent::Unseen).is_empty());
    assert!(effects(&mut state, HiddenDrawableEvent::InFlight).is_empty());
    assert_eq!(state, HiddenDrawable::Draining);

    // Once GPU drains, emit a second Shrink to clear any late presented drawable.
    assert_eq!(effects(&mut state, HiddenDrawableEvent::Drained), vec![HiddenDrawableEffect::Shrink]);
    assert_eq!(state, HiddenDrawable::Shrunk);
    assert!(state.is_shrunk() && !state.is_draining());
    // Extra Drained while already Shrunk is a no-op.
    assert!(effects(&mut state, HiddenDrawableEvent::Drained).is_empty());

    // Multiple in-flight frames can re-enter Draining until the final frame finishes.
    assert!(effects(&mut state, HiddenDrawableEvent::InFlight).is_empty());
    assert_eq!(state, HiddenDrawable::Draining);
    assert_eq!(effects(&mut state, HiddenDrawableEvent::Drained), vec![HiddenDrawableEffect::Shrink]);
    assert_eq!(state, HiddenDrawable::Shrunk);

    // Waking mid-drain restores immediately and cancels pending drain.
    let mut mid = HiddenDrawable::Full;
    let _ = effects(&mut mid, HiddenDrawableEvent::Unseen);
    let _ = effects(&mut mid, HiddenDrawableEvent::InFlight);
    assert_eq!(mid, HiddenDrawable::Draining);
    assert_eq!(effects(&mut mid, HiddenDrawableEvent::Wake), vec![HiddenDrawableEffect::Restore]);
    assert_eq!(mid, HiddenDrawable::Full);
    assert!(effects(&mut mid, HiddenDrawableEvent::Drained).is_empty());

    // Reconfiguring mid-drain resets to Full without a redundant Restore.
    let mut cfg = HiddenDrawable::Full;
    let _ = effects(&mut cfg, HiddenDrawableEvent::Hide);
    let _ = effects(&mut cfg, HiddenDrawableEvent::InFlight);
    assert!(effects(&mut cfg, HiddenDrawableEvent::Configured).is_empty());
    assert_eq!(cfg, HiddenDrawable::Full);
    assert!(effects(&mut cfg, HiddenDrawableEvent::Wake).is_empty());
}
