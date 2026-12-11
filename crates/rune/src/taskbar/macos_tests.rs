use super::{DockBadgeState, badge_label_for};
use crate::taskbar::{AppBadgeError, set_app_badge};

#[test]
fn default_state_is_empty_and_hidden() {
    let state = DockBadgeState::default();
    assert_eq!(state.app_override(), None);
    assert_eq!(state.window_aggregate(), 0);
    assert_eq!(state.effective_count(), 0);
    assert_eq!(badge_label_for(state.effective_count()), None);
}

#[test]
fn per_window_aggregation_tracks_updates_and_zero_clears() {
    let mut state = DockBadgeState::default();

    assert_eq!(state.set_window_count(1, 3), Some(3));
    assert_eq!(badge_label_for(3), Some("3".to_owned()));

    assert_eq!(state.set_window_count(2, 4), Some(7));
    assert_eq!(state.window_aggregate(), 7);
    assert_eq!(state.effective_count(), 7);

    // Updating an existing window replaces its contribution rather than adding to it.
    assert_eq!(state.set_window_count(1, 1), Some(5));
    assert_eq!(state.set_window_count(1, 0), Some(4));
    assert_eq!(state.set_window_count(2, 0), Some(0));
    assert_eq!(badge_label_for(state.effective_count()), None);
}

#[test]
fn app_override_some_n_replaces_window_aggregate() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_count(1, 2), Some(2));
    assert_eq!(state.set_window_count(2, 3), Some(5));

    assert_eq!(state.set_app_override(Some(9)), 9);
    assert_eq!(state.app_override(), Some(9));
    assert_eq!(state.window_aggregate(), 5);
    assert_eq!(state.effective_count(), 9);
    assert_eq!(badge_label_for(state.effective_count()), Some("9".to_owned()));

    assert_eq!(state.set_app_override(Some(1)), 1);
    assert_eq!(state.effective_count(), 1);
}

#[test]
fn app_override_some_zero_hides_badge_despite_window_counts() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_count(1, 7), Some(7));

    assert_eq!(state.set_app_override(Some(0)), 0);
    assert_eq!(state.app_override(), Some(0));
    assert_eq!(state.window_aggregate(), 7);
    assert_eq!(state.effective_count(), 0);
    assert_eq!(badge_label_for(state.effective_count()), None);

    // New or updated window badges remain suppressed while Some(0) owns the Dock tile.
    assert_eq!(state.set_window_count(2, 4), None);
    assert_eq!(state.window_aggregate(), 11);
    assert_eq!(state.effective_count(), 0);
}

#[test]
fn app_override_none_restores_live_window_aggregate() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_count(1, 3), Some(3));
    assert_eq!(state.set_window_count(2, 5), Some(8));

    assert_eq!(state.set_app_override(Some(0)), 0);
    assert_eq!(state.set_app_override(None), 8);
    assert_eq!(state.app_override(), None);
    assert_eq!(badge_label_for(state.effective_count()), Some("8".to_owned()));

    // With no window counts, clearing an app-wide override hides the badge.
    let mut windowless = DockBadgeState::default();
    assert_eq!(windowless.set_app_override(Some(4)), 4);
    assert_eq!(windowless.set_app_override(None), 0);
    assert_eq!(badge_label_for(windowless.effective_count()), None);
}

#[test]
fn window_open_update_and_close_while_overridden_preserve_override_and_clean_closed_entries() {
    let mut state = DockBadgeState::default();

    // App sets a badge before any window exists (windowless or startup).
    assert_eq!(state.set_app_override(Some(6)), 6);

    // Windows open and update their taskbar counts; none may overwrite the Dock badge.
    assert_eq!(state.set_window_count(1, 3), None);
    assert_eq!(state.set_window_count(2, 4), None);
    assert_eq!(state.effective_count(), 6);
    assert_eq!(state.window_aggregate(), 7);

    // Closing windows — including the last open window — leaves the override intact.
    assert_eq!(state.remove_window(1), None);
    assert_eq!(state.window_aggregate(), 4);
    assert_eq!(state.effective_count(), 6);

    assert_eq!(state.remove_window(2), None);
    assert_eq!(state.window_aggregate(), 0);
    assert_eq!(state.effective_count(), 6);

    // A later window opens and reports a badge; override still wins.
    assert_eq!(state.set_window_count(3, 2), None);
    assert_eq!(state.effective_count(), 6);

    // Clearing the override restores only the still-open window's count, not closed windows 1 & 2.
    assert_eq!(state.set_app_override(None), 2);
    assert_eq!(badge_label_for(state.effective_count()), Some("2".to_owned()));
}

#[test]
fn window_close_without_override_updates_and_clears_aggregate() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_count(1, 3), Some(3));
    assert_eq!(state.set_window_count(2, 5), Some(8));

    // Closing a window that never set a badge is a no-op.
    assert_eq!(state.remove_window(99), None);
    assert_eq!(state.effective_count(), 8);

    // Closing window 1 subtracts its count.
    assert_eq!(state.remove_window(1), Some(5));
    // Re-removing the same window (e.g. finish_host + clear_native_handle) is idempotent.
    assert_eq!(state.remove_window(1), None);

    // Closing the last window clears the badge to 0.
    assert_eq!(state.remove_window(2), Some(0));
    assert_eq!(badge_label_for(state.effective_count()), None);
}

#[test]
fn window_aggregate_saturates_on_u32_overflow() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_count(1, u32::MAX - 2), Some(u32::MAX - 2));
    assert_eq!(state.set_window_count(2, 10), Some(u32::MAX));
    assert_eq!(state.set_window_count(3, 5), Some(u32::MAX));
    assert_eq!(state.window_aggregate(), u32::MAX);

    // Removing window 3 keeps the aggregate saturated at u32::MAX (unchanged).
    assert_eq!(state.remove_window(3), None);
    assert_eq!(state.effective_count(), u32::MAX);

    // Overriding and then restoring returns the saturating aggregate.
    assert_eq!(state.set_app_override(Some(4)), 4);
    assert_eq!(state.set_app_override(None), u32::MAX);

    // Removing window 1 drops the aggregate back to window 2's count.
    assert_eq!(state.remove_window(1), Some(10));
    assert_eq!(state.effective_count(), 10);
}

#[test]
fn app_badge_error_implements_display_and_error() {
    let errors = [
        AppBadgeError::Unsupported,
        AppBadgeError::NotMainThread,
        AppBadgeError::NoApplication,
    ];
    let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
    for (err, msg) in errors.iter().zip(&messages) {
        assert!(!msg.is_empty());
        let dyn_err: &dyn std::error::Error = err;
        assert_eq!(dyn_err.to_string(), *msg);
    }
    assert_ne!(messages[0], messages[1]);
    assert_ne!(messages[1], messages[2]);
    assert_ne!(messages[0], messages[2]);
}

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[test]
fn set_app_badge_returns_unsupported_off_macos_and_web() {
    assert_eq!(set_app_badge(Some(5)), Err(AppBadgeError::Unsupported));
    assert_eq!(set_app_badge(Some(0)), Err(AppBadgeError::Unsupported));
    assert_eq!(set_app_badge(None), Err(AppBadgeError::Unsupported));
}

#[cfg(target_os = "macos")]
#[test]
fn set_app_badge_off_main_thread_returns_not_main_thread() {
    std::thread::spawn(|| {
        assert_eq!(set_app_badge(Some(5)), Err(AppBadgeError::NotMainThread));
        assert_eq!(set_app_badge(Some(0)), Err(AppBadgeError::NotMainThread));
        assert_eq!(set_app_badge(None), Err(AppBadgeError::NotMainThread));
    })
    .join()
    .expect("worker thread completed");
}
