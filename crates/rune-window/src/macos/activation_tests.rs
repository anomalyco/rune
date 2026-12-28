//! Unit tests for macOS launch-time activation decisions.

use super::activation::{LaunchActivationAction, decide_launch_activation};

#[test]
fn launch_activation_waits_for_visible_window_and_skips_inactive_or_exiting() {
    assert_eq!(
        decide_launch_activation(true, false, false, true),
        LaunchActivationAction::ActivateNow,
    );
    assert_eq!(
        decide_launch_activation(true, false, false, false),
        LaunchActivationAction::DeferUntilWindow,
    );
    assert_eq!(
        decide_launch_activation(false, false, false, true),
        LaunchActivationAction::Skip,
    );
    assert_eq!(
        decide_launch_activation(false, false, false, false),
        LaunchActivationAction::Skip,
    );
    assert_eq!(
        decide_launch_activation(true, true, false, true),
        LaunchActivationAction::Skip,
    );
    assert_eq!(
        decide_launch_activation(true, false, true, true),
        LaunchActivationAction::Skip,
    );
}
