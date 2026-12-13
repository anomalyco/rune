use super::{DOT_BADGE_LABEL, DockBadgeState, badge_label_for, normalize_badge};
use crate::taskbar::{AppBadge, AppBadgeError, Taskbar, TaskbarProgress};
#[cfg(not(target_arch = "wasm32"))]
use crate::taskbar::{set_app_badge, set_badge};

#[test]
fn default_state_is_empty_and_hidden() {
    let state = DockBadgeState::default();
    assert_eq!(state.app_override(), None);
    assert_eq!(state.window_aggregate(), None);
    assert_eq!(state.effective_badge(), None);
    assert_eq!(badge_label_for(state.effective_badge()), None);
}

#[test]
fn app_badge_conversions_normalization_and_taskbar_builders() {
    assert_eq!(AppBadge::from(0), AppBadge::Count(0));
    assert_eq!(AppBadge::from(9), AppBadge::Count(9));
    assert_eq!(normalize_badge(None), None);
    assert_eq!(normalize_badge(Some(AppBadge::Count(0))), None);
    assert_eq!(normalize_badge(Some(AppBadge::Count(4))), Some(AppBadge::Count(4)));
    assert_eq!(normalize_badge(Some(AppBadge::Dot)), Some(AppBadge::Dot));
    assert_eq!(badge_label_for(Some(AppBadge::Count(0))), None);
    assert_eq!(badge_label_for(Some(AppBadge::Dot)), Some(DOT_BADGE_LABEL.to_owned()));
    assert_eq!(DOT_BADGE_LABEL, "•");

    let empty = Taskbar::new().badge(0, "ignored");
    assert_eq!(empty, Taskbar::default());
    assert_eq!(empty.count(), 0);
    assert_eq!(empty.shown_badge(), None);
    assert_eq!(empty.badge_description(), "");

    let dot = Taskbar::new().progress(TaskbarProgress::Busy).dot("Unread activity");
    assert_ne!(dot, Taskbar::default());
    assert_eq!(dot.count(), 0);
    assert_eq!(dot.shown_badge(), Some(AppBadge::Dot));
    assert_eq!(dot.badge_description(), "Unread activity");
    assert_eq!(dot.shown_progress(), TaskbarProgress::Busy);

    let replaced = dot.badge(5, "5 mentions");
    assert_eq!(replaced.count(), 5);
    assert_eq!(replaced.shown_badge(), Some(AppBadge::Count(5)));
    assert_eq!(replaced.badge_description(), "5 mentions");
    assert_eq!(replaced.shown_progress(), TaskbarProgress::Busy);

    let cleared = replaced.dot("Still unread").badge(0, "gone");
    assert_eq!(cleared.count(), 0);
    assert_eq!(cleared.shown_badge(), None);
    assert_eq!(cleared.badge_description(), "");
    assert_eq!(cleared.shown_progress(), TaskbarProgress::Busy);
}

#[test]
fn per_window_aggregation_tracks_updates_and_zero_clears() {
    let mut state = DockBadgeState::default();

    // Setting Count(0) or None on an empty state emits no redundant Dock write.
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(0))), None);
    assert_eq!(state.set_window_badge(1, None), None);

    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(3))), Some(Some(AppBadge::Count(3))));
    assert_eq!(badge_label_for(state.effective_badge()), Some("3".to_owned()));

    assert_eq!(state.set_window_badge(2, Some(AppBadge::Count(4))), Some(Some(AppBadge::Count(7))));
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(7)));
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(7)));

    // Updating an existing window replaces its contribution rather than adding to it.
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(1))), Some(Some(AppBadge::Count(5))));
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(0))), Some(Some(AppBadge::Count(4))));
    assert_eq!(state.set_window_badge(2, None), Some(None));
    assert_eq!(badge_label_for(state.effective_badge()), None);
}

#[test]
fn window_aggregation_precedence_count_beats_dot_beats_none() {
    let mut state = DockBadgeState::default();

    // First dot activates "•".
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Dot)), Some(Some(AppBadge::Dot)));
    assert_eq!(badge_label_for(state.effective_badge()), Some("•".to_owned()));

    // A second dot window keeps the aggregate at Dot without an unnecessary Dock write.
    assert_eq!(state.set_window_badge(2, Some(AppBadge::Dot)), None);
    assert_eq!(state.window_aggregate(), Some(AppBadge::Dot));

    // A positive count beats all active dots.
    assert_eq!(state.set_window_badge(3, Some(AppBadge::Count(3))), Some(Some(AppBadge::Count(3))));
    assert_eq!(badge_label_for(state.effective_badge()), Some("3".to_owned()));

    // Adding another dot window while a count is active does not disturb the count.
    assert_eq!(state.set_window_badge(4, Some(AppBadge::Dot)), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(3)));

    // Additional count windows sum together.
    assert_eq!(state.set_window_badge(5, Some(AppBadge::Count(2))), Some(Some(AppBadge::Count(5))));

    // Clearing the count windows drops directly back to Dot while dot windows remain.
    assert_eq!(state.set_window_badge(3, Some(AppBadge::Count(0))), Some(Some(AppBadge::Count(2))));
    assert_eq!(state.set_window_badge(5, None), Some(Some(AppBadge::Dot)));
    assert_eq!(badge_label_for(state.effective_badge()), Some("•".to_owned()));

    // Closing some dot windows keeps Dot until the last dot window clears or closes.
    assert_eq!(state.remove_window(1), None);
    assert_eq!(state.remove_window(2), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Dot));
    assert_eq!(state.remove_window(4), Some(None));
    assert_eq!(state.effective_badge(), None);
}

#[test]
fn no_flicker_transitions_between_count_and_dot_emit_single_direct_writes() {
    let mut state = DockBadgeState::default();
    let mut writes: Vec<Option<String>> = Vec::new();

    // Per-window Count <-> Dot transitions write the new label directly with no cleared frame.
    for next in [
        Some(AppBadge::Count(4)),
        Some(AppBadge::Dot),
        Some(AppBadge::Count(2)),
        Some(AppBadge::Dot),
        None,
    ] {
        if let Some(effective) = state.set_window_badge(1, next) {
            writes.push(badge_label_for(effective));
        }
    }
    assert_eq!(
        writes,
        vec![
            Some("4".to_owned()),
            Some("•".to_owned()),
            Some("2".to_owned()),
            Some("•".to_owned()),
            None,
        ]
    );

    // App-wide Count <-> Dot override transitions also write directly with no cleared frame.
    writes.clear();
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(3))), Some(Some(AppBadge::Count(3))));
    for next in [
        Some(AppBadge::Dot),
        Some(AppBadge::Count(9)),
        Some(AppBadge::Dot),
        None,
    ] {
        let effective = state.set_app_override(next);
        writes.push(badge_label_for(effective));
    }
    assert_eq!(
        writes,
        vec![
            Some("•".to_owned()),
            Some("9".to_owned()),
            Some("•".to_owned()),
            Some("3".to_owned()),
        ]
    );
}

#[test]
fn app_override_some_n_replaces_window_aggregate() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(2))), Some(Some(AppBadge::Count(2))));
    assert_eq!(state.set_window_badge(2, Some(AppBadge::Count(3))), Some(Some(AppBadge::Count(5))));

    assert_eq!(state.set_app_override(Some(AppBadge::Count(9))), Some(AppBadge::Count(9)));
    assert_eq!(state.app_override(), Some(AppBadge::Count(9)));
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(5)));
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(9)));
    assert_eq!(badge_label_for(state.effective_badge()), Some("9".to_owned()));

    assert_eq!(state.set_app_override(Some(AppBadge::Count(1))), Some(AppBadge::Count(1)));
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(1)));
}

#[test]
fn app_override_some_dot_persists_across_last_window_close() {
    let mut state = DockBadgeState::default();

    // App sets a dot badge before any window exists (windowless or startup).
    assert_eq!(state.set_app_override(Some(AppBadge::Dot)), Some(AppBadge::Dot));
    assert_eq!(badge_label_for(state.effective_badge()), Some("•".to_owned()));

    // Windows open and report counts/dots; none may overwrite the active dot override.
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(6))), None);
    assert_eq!(state.set_window_badge(2, Some(AppBadge::Dot)), None);
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(6)));
    assert_eq!(state.effective_badge(), Some(AppBadge::Dot));

    // Closing windows — including the last open window — leaves Some(AppBadge::Dot) intact.
    assert_eq!(state.remove_window(1), None);
    assert_eq!(state.window_aggregate(), Some(AppBadge::Dot));
    assert_eq!(state.effective_badge(), Some(AppBadge::Dot));

    assert_eq!(state.remove_window(2), None);
    assert_eq!(state.window_aggregate(), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Dot));
    assert_eq!(badge_label_for(state.effective_badge()), Some("•".to_owned()));

    // Clearing the override once no windows remain hides the Dock badge.
    assert_eq!(state.set_app_override(None), None);
    assert_eq!(badge_label_for(state.effective_badge()), None);
}

#[test]
fn app_override_some_zero_hides_badge_despite_window_counts_and_dots() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(7))), Some(Some(AppBadge::Count(7))));
    assert_eq!(state.set_window_badge(2, Some(AppBadge::Dot)), None);

    assert_eq!(state.set_app_override(Some(AppBadge::Count(0))), None);
    assert_eq!(state.app_override(), Some(AppBadge::Count(0)));
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(7)));
    assert_eq!(state.effective_badge(), None);
    assert_eq!(badge_label_for(state.effective_badge()), None);

    // New or updated window badges (count or dot) remain suppressed while Some(Count(0)) owns the tile.
    assert_eq!(state.set_window_badge(3, Some(AppBadge::Count(4))), None);
    assert_eq!(state.set_window_badge(4, Some(AppBadge::Dot)), None);
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(11)));
    assert_eq!(state.effective_badge(), None);
}

#[test]
fn app_override_none_restores_live_window_aggregate() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(3))), Some(Some(AppBadge::Count(3))));
    assert_eq!(state.set_window_badge(2, Some(AppBadge::Count(5))), Some(Some(AppBadge::Count(8))));

    assert_eq!(state.set_app_override(Some(AppBadge::Count(0))), None);
    assert_eq!(state.set_app_override(None), Some(AppBadge::Count(8)));
    assert_eq!(state.app_override(), None);
    assert_eq!(badge_label_for(state.effective_badge()), Some("8".to_owned()));

    // Restoring when only dot windows exist shows "•".
    let mut dot_only = DockBadgeState::default();
    assert_eq!(dot_only.set_window_badge(1, Some(AppBadge::Dot)), Some(Some(AppBadge::Dot)));
    assert_eq!(dot_only.set_app_override(Some(AppBadge::Count(0))), None);
    assert_eq!(dot_only.set_app_override(None), Some(AppBadge::Dot));
    assert_eq!(badge_label_for(dot_only.effective_badge()), Some("•".to_owned()));

    // With no window badges, clearing an app-wide override hides the badge.
    let mut windowless = DockBadgeState::default();
    assert_eq!(windowless.set_app_override(Some(AppBadge::Count(4))), Some(AppBadge::Count(4)));
    assert_eq!(windowless.set_app_override(None), None);
    assert_eq!(badge_label_for(windowless.effective_badge()), None);
}

#[test]
fn window_open_update_and_close_while_overridden_preserve_override_and_clean_closed_entries() {
    let mut state = DockBadgeState::default();

    // App sets a badge before any window exists (windowless or startup).
    assert_eq!(state.set_app_override(Some(AppBadge::Count(6))), Some(AppBadge::Count(6)));

    // Windows open and update their taskbar counts; none may overwrite the Dock badge.
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(3))), None);
    assert_eq!(state.set_window_badge(2, Some(AppBadge::Count(4))), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(6)));
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(7)));

    // Closing windows — including the last open window — leaves the override intact.
    assert_eq!(state.remove_window(1), None);
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(4)));
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(6)));

    assert_eq!(state.remove_window(2), None);
    assert_eq!(state.window_aggregate(), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(6)));

    // A later window opens and reports a badge; override still wins.
    assert_eq!(state.set_window_badge(3, Some(AppBadge::Count(2))), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(6)));

    // Clearing the override restores only the still-open window's count, not closed windows 1 & 2.
    assert_eq!(state.set_app_override(None), Some(AppBadge::Count(2)));
    assert_eq!(badge_label_for(state.effective_badge()), Some("2".to_owned()));
}

#[test]
fn window_close_without_override_updates_and_clears_aggregate() {
    let mut state = DockBadgeState::default();
    assert_eq!(state.set_window_badge(1, Some(AppBadge::Count(3))), Some(Some(AppBadge::Count(3))));
    assert_eq!(state.set_window_badge(2, Some(AppBadge::Count(5))), Some(Some(AppBadge::Count(8))));
    assert_eq!(state.set_window_badge(3, Some(AppBadge::Dot)), None);

    // Closing a window that never set a badge is a no-op.
    assert_eq!(state.remove_window(99), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(8)));

    // Closing window 1 subtracts its count.
    assert_eq!(state.remove_window(1), Some(Some(AppBadge::Count(5))));
    // Re-removing the same window (e.g. finish_host + clear_native_handle) is idempotent.
    assert_eq!(state.remove_window(1), None);

    // Closing the last count window falls back to the surviving dot window directly.
    assert_eq!(state.remove_window(2), Some(Some(AppBadge::Dot)));
    assert_eq!(badge_label_for(state.effective_badge()), Some("•".to_owned()));

    // Closing the last dot window clears the badge.
    assert_eq!(state.remove_window(3), Some(None));
    assert_eq!(badge_label_for(state.effective_badge()), None);
}

#[test]
fn window_aggregate_saturates_on_u32_overflow() {
    let mut state = DockBadgeState::default();
    assert_eq!(
        state.set_window_badge(1, Some(AppBadge::Count(u32::MAX - 2))),
        Some(Some(AppBadge::Count(u32::MAX - 2)))
    );
    assert_eq!(
        state.set_window_badge(2, Some(AppBadge::Count(10))),
        Some(Some(AppBadge::Count(u32::MAX)))
    );
    // Already saturated at u32::MAX, so adding window 3 emits no redundant Dock write.
    assert_eq!(state.set_window_badge(3, Some(AppBadge::Count(5))), None);
    assert_eq!(state.window_aggregate(), Some(AppBadge::Count(u32::MAX)));

    // Removing window 3 keeps the aggregate saturated at u32::MAX (unchanged).
    assert_eq!(state.remove_window(3), None);
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(u32::MAX)));

    // Overriding and then restoring returns the saturating aggregate.
    assert_eq!(state.set_app_override(Some(AppBadge::Count(4))), Some(AppBadge::Count(4)));
    assert_eq!(state.set_app_override(None), Some(AppBadge::Count(u32::MAX)));

    // Removing window 1 drops the aggregate back to window 2's count.
    assert_eq!(state.remove_window(1), Some(Some(AppBadge::Count(10))));
    assert_eq!(state.effective_badge(), Some(AppBadge::Count(10)));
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
fn set_badge_and_set_app_badge_return_unsupported_off_macos_and_web() {
    assert_eq!(set_badge(Some(AppBadge::Dot)), Err(AppBadgeError::Unsupported));
    assert_eq!(set_badge(Some(AppBadge::Count(5))), Err(AppBadgeError::Unsupported));
    assert_eq!(set_badge(Some(AppBadge::Count(0))), Err(AppBadgeError::Unsupported));
    assert_eq!(set_badge(None), Err(AppBadgeError::Unsupported));

    assert_eq!(set_app_badge(Some(5)), Err(AppBadgeError::Unsupported));
    assert_eq!(set_app_badge(Some(0)), Err(AppBadgeError::Unsupported));
    assert_eq!(set_app_badge(None), Err(AppBadgeError::Unsupported));
}

#[cfg(target_os = "macos")]
#[test]
fn set_badge_and_set_app_badge_off_main_thread_return_not_main_thread() {
    std::thread::spawn(|| {
        assert_eq!(set_badge(Some(AppBadge::Dot)), Err(AppBadgeError::NotMainThread));
        assert_eq!(set_badge(Some(AppBadge::Count(5))), Err(AppBadgeError::NotMainThread));
        assert_eq!(set_badge(Some(AppBadge::Count(0))), Err(AppBadgeError::NotMainThread));
        assert_eq!(set_badge(None), Err(AppBadgeError::NotMainThread));

        assert_eq!(set_app_badge(Some(5)), Err(AppBadgeError::NotMainThread));
        assert_eq!(set_app_badge(Some(0)), Err(AppBadgeError::NotMainThread));
        assert_eq!(set_app_badge(None), Err(AppBadgeError::NotMainThread));
    })
    .join()
    .expect("worker thread completed");
}
