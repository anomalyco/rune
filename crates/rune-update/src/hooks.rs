//! Host application integration hooks (`holds_profile`, `on_before_handoff`, external URL
//! preflight/open, and user-facing message formatting).

#![forbid(unsafe_code)]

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

/// Host application callbacks injected into [`crate::service::UpdaterService`] and platform
/// backends so `rune-update` remains 100% app-agnostic.
pub trait UpdateHooks: Send + Sync {
    /// Tri-state profile ownership gate for multi-instance desktop apps.
    fn holds_profile(&self) -> ProfileLease {
        ProfileLease::Unknown
    }

    /// Runs synchronously right before spawning `--apply-update` (e.g. flushing SQLite/WAL
    /// handoff state or detaching sidecar grace timers depending on `kind`).
    fn on_before_handoff(&self, _kind: HandoffKind) {}

    /// Optional URL policy preflight before opening a manual download link in the system browser.
    fn preflight_external_url(&self, url: &str) -> Result<(), String> {
        if crate::feed::allowed_update_url(url) {
            Ok(())
        } else {
            Err(format!("refusing insecure external download URL: {url}"))
        }
    }

    /// Opens an external download URL (e.g. via `harness_log` or OS browser open).
    fn open_external_url(&self, _url: &str) -> Result<(), String> {
        Err("External installer is unavailable".to_owned())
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
