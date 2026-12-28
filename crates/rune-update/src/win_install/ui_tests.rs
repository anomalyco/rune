use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::*;

#[test]
fn install_ui_text_defaults_and_overrides() {
    let def = InstallUiText::default();
    assert_eq!(def.resolved_title("Demo"), "Demo Setup");
    assert_eq!(def.resolved_error_title("Demo"), "Demo Setup");
    assert_eq!(def.resolved_update_title("Demo"), "Demo Update");
    assert_eq!(
        def.resolved_verifying("Demo"),
        "Verifying Demo installer..."
    );
    assert_eq!(def.resolved_closing("Demo"), "Closing running Demo...");
    assert_eq!(def.resolved_extracting("Demo"), "Extracting Demo...");
    assert_eq!(def.resolved_installing("Demo"), "Installing Demo...");
    assert_eq!(def.resolved_uninstalling("Demo"), "Uninstalling Demo...");
    assert_eq!(def.resolved_updating("Demo"), "Updating Demo...");
    assert_eq!(def.resolved_starting("Demo"), "Starting Demo...");
    assert_eq!(def.resolved_restored("Demo"), "Previous Demo was restored.");
    assert_eq!(def.resolved_icon_id(), DEFAULT_ICON_RESOURCE_ID);
    assert_eq!(DEFAULT_UPDATE_UI_DELAY, Duration::from_millis(500));

    let custom = InstallUiText::default()
        .title("Installing Demo")
        .error_title("Demo Install Failed")
        .verifying("Checking...")
        .closing_running("Stopping...")
        .extracting("Unpacking...")
        .installing("Placing...")
        .uninstalling("Removing...")
        .updating("Swapping...")
        .starting("Launching...")
        .restored("Rolled back.")
        .icon_resource_id(7);
    assert_eq!(custom.resolved_title("Demo"), "Installing Demo");
    assert_eq!(custom.resolved_error_title("Demo"), "Demo Install Failed");
    assert_eq!(custom.resolved_update_title("Demo"), "Installing Demo");
    assert_eq!(custom.resolved_verifying("Demo"), "Checking...");
    assert_eq!(custom.resolved_closing("Demo"), "Stopping...");
    assert_eq!(custom.resolved_extracting("Demo"), "Unpacking...");
    assert_eq!(custom.resolved_installing("Demo"), "Placing...");
    assert_eq!(custom.resolved_uninstalling("Demo"), "Removing...");
    assert_eq!(custom.resolved_updating("Demo"), "Swapping...");
    assert_eq!(custom.resolved_starting("Demo"), "Launching...");
    assert_eq!(custom.resolved_restored("Demo"), "Rolled back.");
    assert_eq!(custom.resolved_icon_id(), 7);
}

#[test]
fn progress_window_is_suppressed_when_quiet_or_in_tests() {
    assert!(ProgressWindow::open(true, "T".into(), "S".into(), 1).is_none());
    assert!(ProgressWindow::open(false, "T".into(), "S".into(), 1).is_none());
    assert!(
        ProgressWindow::open_delayed(false, "T".into(), "S".into(), 1, DEFAULT_UPDATE_UI_DELAY)
            .is_none()
    );
    assert!(
        ProgressWindow::open_delayed_for_test(true, "S".into(), Duration::ZERO, |_, _, _, _| {})
            .is_none()
    );
    // Smoke-check error dialog stays a no-op under test builds.
    show_error_dialog("T", "M");
}

#[test]
fn update_ui_gating_and_app_name_resolution() {
    assert!(should_open_update_ui(true, true));
    assert!(!should_open_update_ui(false, true));
    assert!(!should_open_update_ui(true, false));
    assert!(!should_open_update_ui(false, false));

    assert_eq!(resolve_update_app_name(Some("My App"), "app.exe"), "My App");
    assert_eq!(resolve_update_app_name(Some("  "), "MyApp.exe"), "MyApp");
    assert_eq!(resolve_update_app_name(None, "MyApp.exe"), "MyApp");
    assert_eq!(resolve_update_app_name(None, ""), "Application");
}

#[test]
fn delayed_progress_window_never_opens_when_closed_before_grace_period() {
    let opened = Arc::new(AtomicBool::new(false));
    let opened_bg = Arc::clone(&opened);
    let win = ProgressWindow::open_delayed_for_test(
        false,
        "Closing running Demo...".into(),
        Duration::from_secs(60),
        move |_st, _cv, _hb, sh| {
            sh.store(true, Ordering::Release);
            opened_bg.store(true, Ordering::Release);
        },
    )
    .expect("test window handle");

    win.set_phase("Updating Demo...", None);
    assert!(!win.was_shown());
    let drop_began = rune_core::time::now();
    drop(win);
    let drop_elapsed = rune_core::time::now().saturating_duration_since(drop_began);

    assert!(!opened.load(Ordering::Acquire));
    assert!(
        drop_elapsed < Duration::from_secs(5),
        "dropping during a 60 s grace period must wake via condvar instead of waiting, took {drop_elapsed:?}"
    );
}

#[test]
fn delayed_progress_window_opens_after_grace_period_with_latest_phase_and_closes_cleanly() {
    let (status_tx, status_rx) = mpsc::channel();
    let (closed_tx, closed_rx) = mpsc::channel();
    let win = ProgressWindow::open_delayed_for_test(
        false,
        "Closing running Demo...".into(),
        Duration::from_millis(20),
        move |st, cv, _hb, sh| {
            let mut guard = st.lock().unwrap_or_else(|e| e.into_inner());
            sh.store(true, Ordering::Release);
            let mut last = guard.status.clone();
            status_tx.send(last.clone()).ok();
            while !guard.closed {
                guard = cv
                    .wait_while(guard, |g| !g.closed && g.status == last)
                    .unwrap_or_else(|e| e.into_inner());
                if guard.status != last {
                    last = guard.status.clone();
                    status_tx.send(last.clone()).ok();
                }
            }
            closed_tx.send(()).ok();
        },
    )
    .expect("test window handle");

    // Update phase before the grace period expires; wait deterministically via channel for the
    // runner to open and observe each phase transition before advancing to the next.
    win.set_phase("Updating Demo...", None);
    let first = status_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("window should open after grace period");
    assert!(win.was_shown());
    assert!(
        first == "Updating Demo..." || first == "Closing running Demo...",
        "unexpected initial phase: {first:?}"
    );
    if first == "Closing running Demo..." {
        assert_eq!(
            status_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("Updating phase"),
            "Updating Demo..."
        );
    }

    win.set_phase("Starting Demo...", None);
    assert_eq!(
        status_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("Starting phase"),
        "Starting Demo..."
    );

    win.set_phase("Previous Demo was restored.", None);
    assert_eq!(
        status_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("Restored phase"),
        "Previous Demo was restored."
    );

    drop(win);
    closed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("runner thread should observe close on drop");
}

fn spawn_recording_window(
    initial_status: &str,
    delay: Duration,
) -> (
    ProgressWindow,
    mpsc::Receiver<String>,
    mpsc::Receiver<()>,
    Arc<AtomicBool>,
) {
    let (status_tx, status_rx) = mpsc::channel();
    let (closed_tx, closed_rx) = mpsc::channel();
    let opened = Arc::new(AtomicBool::new(false));
    let opened_bg = Arc::clone(&opened);
    let win = ProgressWindow::open_delayed_for_test(
        false,
        initial_status.to_owned(),
        delay,
        move |st, cv, _hb, sh| {
            let mut guard = st.lock().unwrap_or_else(|e| e.into_inner());
            sh.store(true, Ordering::Release);
            opened_bg.store(true, Ordering::Release);
            let mut last = guard.status.clone();
            status_tx.send(last.clone()).ok();
            while !guard.closed {
                guard = cv
                    .wait_while(guard, |g| !g.closed && g.status == last)
                    .unwrap_or_else(|e| e.into_inner());
                if guard.status != last {
                    last = guard.status.clone();
                    status_tx.send(last.clone()).ok();
                }
            }
            closed_tx.send(()).ok();
        },
    )
    .expect("test window handle");
    (win, status_rx, closed_rx, opened)
}

#[test]
fn fast_rollback_then_slow_reopen_shows_restored_until_reopened_visible() {
    use crate::win_install::update_ui::{ReopenTarget, UpdateProgressController};

    let ui = InstallUiText::default();
    let (win, status_rx, closed_rx, _opened) =
        spawn_recording_window(&ui.resolved_closing("Demo"), Duration::from_millis(25));
    let mut ctrl = UpdateProgressController::active("Demo".to_owned(), ui, Some(win));

    // Rollback happens before the 25 ms grace delay expires; the window has not opened yet.
    ctrl.set_updating();
    ctrl.set_starting();
    ctrl.on_reopen(ReopenTarget::Spawned("restored-child"), true);

    let mut waited_tag = None;
    ctrl.finish_after_unlock(|tag| {
        waited_tag = Some(tag);
        // Slow cold-start of the restored app crosses the grace delay: the window must open
        // showing the restored message instead of staying hidden.
        let mut seen = status_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("restored window should open during slow reopen");
        while seen != "Previous Demo was restored." {
            seen = status_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("restored status");
        }
    });

    assert_eq!(waited_tag, Some("restored-child"));
    closed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("window should close once reopened app is visible");
}

#[test]
fn fast_rollback_then_fast_reopen_never_flashes_window() {
    use crate::win_install::update_ui::{ReopenTarget, UpdateProgressController};

    let ui = InstallUiText::default();
    let (win, _status_rx, _closed_rx, opened) =
        spawn_recording_window(&ui.resolved_closing("Demo"), Duration::from_secs(60));
    let mut ctrl = UpdateProgressController::active("Demo".to_owned(), ui, Some(win));

    ctrl.set_updating();
    ctrl.set_starting();
    ctrl.on_reopen(ReopenTarget::Spawned("restored-child"), true);

    let began = rune_core::time::now();
    let mut waited = false;
    ctrl.finish_after_unlock(|_| {
        // Reopened app becomes visible immediately (inside the grace period).
        waited = true;
    });
    let elapsed = rune_core::time::now().saturating_duration_since(began);

    assert!(waited);
    assert!(!opened.load(Ordering::Acquire));
    assert!(
        elapsed < Duration::from_secs(5),
        "fast reopen should drop delayed window immediately, took {elapsed:?}"
    );
}

#[test]
fn unchanged_publish_failure_reopen_transitions_from_updating_to_starting() {
    use crate::win_install::update_ui::{ReopenTarget, UpdateProgressController};

    let ui = InstallUiText::default();
    let (win, status_rx, closed_rx, _opened) =
        spawn_recording_window(&ui.resolved_closing("Demo"), Duration::from_millis(10));
    let mut ctrl = UpdateProgressController::active("Demo".to_owned(), ui, Some(win));

    ctrl.set_updating();
    let mut seen = status_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("window should open during slow publish");
    while seen != "Updating Demo..." {
        seen = status_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("updating status");
    }

    // `PublishFailure::Unchanged`: install was not modified, so reopening the old app should say
    // "Starting Demo..." rather than staying stuck on "Updating Demo..." or claiming rollback.
    ctrl.record_publish_failure(false);
    ctrl.on_reopen(ReopenTarget::Spawned("old-child"), false);

    ctrl.finish_after_unlock(|_| {
        assert_eq!(
            status_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("starting status on unchanged reopen"),
            "Starting Demo..."
        );
    });

    closed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("window should close once old app is visible");
}

#[test]
fn update_progress_controller_disabled_close_and_non_spawned_reopen_skip_wait() {
    use crate::win_install::update_ui::{ReopenTarget, UpdateProgressController};

    let mut disabled = UpdateProgressController::<()>::disabled();
    disabled.set_closing();
    disabled.set_updating();
    disabled.set_starting();
    disabled.record_publish_failure(true);
    disabled.on_reopen(ReopenTarget::Spawned(()), true);
    let mut waited = false;
    disabled.finish_after_unlock(|()| waited = true);
    assert!(!waited);

    // Closing on first frame drops the window immediately without waiting.
    let ui = InstallUiText::default();
    let (win, _status_rx, _closed_rx, opened) =
        spawn_recording_window(&ui.resolved_closing("Demo"), Duration::from_secs(60));
    let mut ctrl = UpdateProgressController::active("Demo".to_owned(), ui.clone(), Some(win));
    ctrl.set_closing();
    ctrl.close();
    ctrl.finish_after_unlock(|()| waited = true);
    assert!(!waited);
    assert!(!opened.load(Ordering::Acquire));

    // `ReopenTarget::Failed` and `ReopenTarget::NotRequested` drop the window without waiting.
    for target in [ReopenTarget::Failed, ReopenTarget::NotRequested] {
        let (win, _rx, _closed, opened) =
            spawn_recording_window(&ui.resolved_closing("Demo"), Duration::from_secs(60));
        let mut ctrl = UpdateProgressController::active("Demo".to_owned(), ui.clone(), Some(win));
        ctrl.on_reopen(target, true);
        ctrl.finish_after_unlock(|()| waited = true);
        assert!(!waited);
        assert!(!opened.load(Ordering::Acquire));
    }
}
