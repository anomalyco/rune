//! Blocking platform updater backend contract executed on [`crate::service::UpdaterService`]'s
//! serial worker queue.

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;

use crate::config::UpdaterConfig;
use crate::machine::Target;

/// Coarse staging step reported from [`Platform::stage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageStep {
    Downloading { delta: bool },
    Patching,
    Unpacking,
    Verifying,
}

impl StageStep {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Downloading { .. } => "downloading",
            Self::Patching => "patching",
            Self::Unpacking => "unpacking",
            Self::Verifying => "verifying",
        }
    }

    pub const fn downloads(self) -> bool {
        matches!(self, Self::Downloading { .. })
    }
}

/// Structured metadata from the most recent failed apply attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastApplyFailure {
    pub version: String,
    pub digest: Option<String>,
    pub kind: crate::store::ApplyFailureKind,
    pub message: String,
}

/// Callback hearing staging step progress `(step, bytes_done, bytes_total)`.
pub type Report<'a> = &'a dyn Fn(StageStep, u64, u64);

/// OS-specific blocking updater implementation driven off the UI thread.
pub trait Platform: Send + Sync + 'static {
    fn version(&self) -> &str;
    fn check(&self) -> Result<Option<Target>, String>;
    fn stage(&self, report: Report<'_>) -> Result<(), String>;
    fn install(&self) -> Result<(), String>;

    /// Like [`Self::install`], forwarding the optional Unix-epoch microsecond timestamp when the
    /// install was triggered for `apply-timing.json` telemetry (scrubbed before spawning the
    /// replacement process).
    fn install_with_click_epoch_us(&self, _click_epoch_us: Option<u64>) -> Result<(), String> {
        self.install()
    }

    fn relaunches(&self) -> bool {
        false
    }

    fn supports_install_on_quit(&self) -> bool {
        false
    }

    fn installs_on_quit(&self) -> bool {
        false
    }

    fn install_on_quit(&self) {}

    fn auto_install(&self) -> bool {
        false
    }

    fn external(&self) -> bool {
        false
    }

    fn external_install(&self, _url: &str) -> Result<(), String> {
        Err("External installer is unavailable".to_owned())
    }

    /// Opens an already-preflighted external download URL via the OS default opener without
    /// re-running per-platform hooks (used by [`crate::service::UpdaterService`] after its
    /// authoritative [`crate::hooks::UpdateHooks`] returned `ExternalOpen::UseSystemDefault`).
    fn external_install_system(&self, url: &str) -> Result<(), String> {
        self.external_install(url)
    }

    fn fallback_download_url(&self) -> Option<String> {
        None
    }

    fn has_staged(&self) -> bool {
        true
    }

    fn take_last_error(&self) -> Option<String> {
        None
    }

    /// Reads structured failure metadata from the most recent failed apply attempt WITHOUT
    /// deleting any on-disk receipt. Call [`Self::clear_last_apply_failure`] strictly after
    /// durable persistence succeeds.
    fn peek_last_apply_failure(&self) -> Option<LastApplyFailure> {
        self.take_last_apply_failure()
    }

    /// Removes any pending apply-failure receipt previously read via
    /// [`Self::peek_last_apply_failure`].
    fn clear_last_apply_failure(&self) {}

    /// Consumes structured failure metadata from the most recent failed apply attempt, defaulting
    /// to [`Self::take_last_error`] classified as [`crate::store::ApplyFailureKind::MechanismBlocked`].
    fn take_last_apply_failure(&self) -> Option<LastApplyFailure> {
        self.take_last_error().map(|message| LastApplyFailure {
            version: String::new(),
            digest: None,
            kind: crate::store::ApplyFailureKind::MechanismBlocked,
            message,
        })
    }

    /// Version and optional SHA-256 digest of the most recently checked release candidate.
    fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
        None
    }

    /// Actual SHA-256 digest of the payload currently staged on disk/in memory (whether primary
    /// archive or fallback payload).
    fn staged_digest(&self) -> Option<String> {
        None
    }

    /// Returns `true` when the previous installation is still intact at its install path.
    fn is_install_intact(&self) -> bool {
        true
    }

    /// Returns whether the most recent [`Self::stage`] failure may degrade to a manual external
    /// download link (`Event::StageFallback`). Returns `false` for verification, signature,
    /// rollback, downgrade, equivocation, or crash-quarantine rejections.
    fn stage_allows_external_fallback(&self) -> bool {
        true
    }

    /// Aborts any in-flight check, download, or staging operation so stale work exits before
    /// writing artifacts or receipts to disk.
    fn cancel_in_flight(&self) {}

    /// Pre-validates and resolves a replacement [`crate::feed::Feed`] for switching to `channel`
    /// without mutating active state or discarding staged bundles.
    ///
    /// Returns `Some(Ok(feed))` when validated, `Some(Err(reason))` when the switch must fail
    /// closed without disturbing existing `Ready` state, or `None` when the backend only supports
    /// worker-side validation inside [`Self::set_feed_channel`].
    fn resolve_feed_channel(
        &self,
        _channel: &str,
        _switch: crate::feed::ChannelSwitch,
        _feed: Option<&Arc<dyn crate::feed::Feed>>,
    ) -> Option<Result<Arc<dyn crate::feed::Feed>, String>> {
        None
    }

    /// Switches this platform backend's active feed channel at runtime, discarding any cached
    /// candidate or staged bundle belonging to a different channel.
    ///
    /// Uses `feed` when provided; otherwise derives a replacement feed via
    /// [`crate::feed::Feed::with_channel`] using `switch.version_policy()`. Fails closed without
    /// mutating the active feed or channel when unsupported or when neither `feed` nor
    /// `Feed::with_channel` produces a replacement feed.
    fn set_feed_channel(
        &self,
        _channel: &str,
        _switch: crate::feed::ChannelSwitch,
        _feed: Option<Arc<dyn crate::feed::Feed>>,
    ) -> Result<(), String> {
        Err("Runtime feed channel switching is not supported by this platform backend".to_owned())
    }
}

/// Returns `false` for verification, signature, rollback, downgrade, equivocation, cancellation,
/// or crash-quarantine rejections that must never degrade to a manual external download link.
pub fn stage_error_allows_fallback(err: &crate::model::UpdateError) -> bool {
    !matches!(
        err.kind(),
        crate::model::UpdateErrorKind::Verification(_)
            | crate::model::UpdateErrorKind::DowngradeRejected { .. }
            | crate::model::UpdateErrorKind::EquivocationRejected { .. }
            | crate::model::UpdateErrorKind::Cancelled(_)
            | crate::model::UpdateErrorKind::RollbackFailed(_)
    )
}

/// Validates `url` through [`crate::hooks::UpdateHooks::preflight_external_url`] strictly once,
/// then dispatches to [`crate::hooks::UpdateHooks::open_external_url`], invoking `os_opener` only
/// when the hook returns `Ok(ExternalOpen::UseSystemDefault)`.
pub fn open_external_with_hooks(
    url: &str,
    hooks: &dyn crate::hooks::UpdateHooks,
    os_opener: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    let clean = url.trim();
    if clean.is_empty() {
        return Err("External download URL is empty".to_owned());
    }
    hooks.preflight_external_url(clean)?;
    match hooks.open_external_url(clean)? {
        crate::hooks::ExternalOpen::Handled => Ok(()),
        crate::hooks::ExternalOpen::UseSystemDefault => os_opener(clean),
    }
}

/// Constructs the active OS platform updater backend, or `None` on non-desktop targets or when
/// the running build is not self-updatable.
pub fn make_platform(exe: &Path, config: &UpdaterConfig) -> Option<Arc<dyn Platform>> {
    #[cfg(target_os = "linux")]
    {
        crate::linux::platform(exe, config)
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::platform(exe, config)
    }
    #[cfg(windows)]
    {
        crate::windows::platform(exe, config)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (exe, config);
        None
    }
}
