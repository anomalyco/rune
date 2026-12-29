//! Host application integration hooks (`holds_profile`, `on_before_handoff`, external URL
//! preflight/open, and user-facing message formatting).

#![forbid(unsafe_code)]

/// Maximum opaque application state payload passed across a live handover (1 MiB).
#[cfg(feature = "in-app")]
pub use rune_core::handover::MAX_HANDOVER_STATE_BYTES;

/// Maximum opaque application state payload passed across a live handover (1 MiB).
#[cfg(not(feature = "in-app"))]
pub const MAX_HANDOVER_STATE_BYTES: usize = 1024 * 1024;

/// Why the updater is about to hand off to an out-of-process `--apply-update` supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffKind {
    /// Active update restart: app is quitting to relaunch directly into the replacement build.
    Relaunch,
    /// Passive install-on-quit: user chose to quit and a staged update will swap on exit without
    /// relaunching.
    InstallOnQuit,
}

/// Tri-state result for whether this running process holds the primary application profile lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProfileLease {
    /// This process owns the profile and may stage/install updates.
    Held,
    /// Another instance owns the profile; skip background staging/install handoffs.
    NotHeld,
    /// Host does not track single-instance profile ownership.
    #[default]
    Unknown,
}

/// Result of [`UpdateHooks::open_external_url`] indicating whether the host handled opening the
/// external download link or wants the platform backend to invoke the OS default opener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalOpen {
    /// Host handled opening the URL (for example, via a custom browser or test harness).
    Handled,
    /// Delegate opening the URL to the platform's default OS opener.
    UseSystemDefault,
}

/// Host application callbacks injected into [`crate::service::UpdaterService`] and platform
/// backends so `rune-update` remains 100% app-agnostic.
pub trait UpdateHooks: Send + Sync {
    /// Tri-state profile ownership gate for multi-instance desktop apps.
    fn holds_profile(&self) -> ProfileLease {
        ProfileLease::Unknown
    }

    /// Asked before starting an automatic install (`auto_install_on_ready` or
    /// `Platform::auto_install`).
    ///
    /// Returning `false` keeps the update `Ready` without consuming the automatic-install attempt;
    /// the updater asks again on its next scheduled tick or when
    /// `UpdaterService::reconsider_auto_install` is called. Manual installs and passive
    /// install-on-quit do not call this hook.
    fn may_auto_install(&self) -> bool {
        true
    }

    /// Runs synchronously right before spawning `--apply-update` (e.g. flushing SQLite/WAL
    /// handoff state or detaching sidecar grace timers depending on `kind`).
    fn on_before_handoff(&self, _kind: HandoffKind) {}

    /// Captures small, app-versioned state to pass over a private channel to the replacement
    /// process during a [`crate::config::RestartStyle::Handover`] update.
    ///
    /// Called before [`Self::on_before_handoff`] so the app can read state before releasing
    /// exclusive resources. Payloads larger than [`MAX_HANDOVER_STATE_BYTES`] are rejected before
    /// swapping the bundle.
    fn on_handover_save(&self) -> Vec<u8> {
        Vec::new()
    }

    /// Restores app-versioned state saved by the outgoing process's [`Self::on_handover_save`]
    /// during a [`crate::config::RestartStyle::Handover`] update.
    ///
    /// Called automatically when [`crate::service::UpdaterService::start`] runs, or earlier
    /// (before the first view is built) by calling [`restore_handover_state`].
    fn on_handover_restore(&self, _state: &[u8]) {}

    /// Called when a [`crate::config::RestartStyle::Handover`] attempt fails after
    /// [`Self::on_before_handoff`] ran and the previous bundle and window input have been
    /// restored, so the app can re-acquire released databases, locks, or child processes.
    fn on_handover_abort(&self, _reason: &str) {}

    /// Optional URL policy preflight before opening a manual download link in the system browser.
    fn preflight_external_url(&self, url: &str) -> Result<(), String> {
        if crate::feed::allowed_update_url(url) {
            Ok(())
        } else {
            Err(format!("refusing insecure external download URL: {url}"))
        }
    }

    /// Opens an external download URL (e.g. via `harness_log` or a custom host browser).
    ///
    /// Returning `Ok(ExternalOpen::UseSystemDefault)` delegates to the platform's native opener;
    /// returning `Err(_)` fails closed without falling through to the OS opener.
    fn open_external_url(&self, _url: &str) -> Result<ExternalOpen, String> {
        Ok(ExternalOpen::UseSystemDefault)
    }

    /// Receives diagnostic log messages emitted by the updater state machine.
    fn on_log(&self, _is_error: bool, msg: &str) {
        eprintln!("updater: {msg}");
    }

    fn format_up_to_date(&self, version: &str) -> String {
        format!("You are running the latest version ({version}).")
    }

    fn format_ready_title(&self, version: &str) -> String {
        format!("Update Ready ({version})")
    }

    fn format_ready_message(&self, version: &str) -> String {
        format!("Version {version} has been downloaded and verified. Restart now to apply it?")
    }

    fn format_error(&self, err: &str) -> String {
        format!("Update failed: {err}")
    }
}

/// Default no-op implementation of [`UpdateHooks`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultHooks;

impl UpdateHooks for DefaultHooks {}

/// Delivers any pending incoming live-handover state to [`UpdateHooks::on_handover_restore`] at
/// most once per process. Returns `true` when state was present and delivered.
///
/// Call this early in startup (before the first view is built) when
/// [`crate::service::UpdaterService::start`] is deferred until after the first frame.
#[cfg(feature = "in-app")]
pub fn restore_handover_state(hooks: &dyn UpdateHooks) -> bool {
    let Some(state) = rune_core::handover::take_incoming_state() else {
        return false;
    };
    hooks.on_handover_restore(&state);
    true
}
