//! Blocking platform updater backend contract executed on [`crate::service::UpdaterService`]'s
//! serial worker queue.

#![forbid(unsafe_code)]

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::UpdaterConfig;
use crate::feed::Feed;
use crate::hooks::UpdateHooks;
use crate::machine::Target;
use crate::store::UpdateStore;
use crate::transport::Transport;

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

    /// Performs a live, window-preserving handover install (`RestartStyle::Handover`) using the
    /// opaque app-versioned `state` captured by `UpdateHooks::on_handover_save`.
    ///
    /// Backends that do not support live handover (or when the current window state is ineligible)
    /// fall back to [`Self::install_with_click_epoch_us`].
    fn install_handover(
        &self,
        _state: &[u8],
        click_epoch_us: Option<u64>,
    ) -> Result<(), String> {
        self.install_with_click_epoch_us(click_epoch_us)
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

    /// Returns `false` when installing requires an interactive OS privilege prompt (such as Linux
    /// `.deb` updates via `pkexec`), preventing `auto_install_on_ready` from prompting unasked.
    fn allows_auto_install(&self) -> bool {
        true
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

/// Cross-platform builder for constructing the running OS's [`Platform`] updater backend with
/// each OS's default [`crate::store::FileUpdateStore`], [`crate::hooks::DefaultHooks`],
/// per-OS constructor checks, and optional OS-specific overrides.
///
/// Per-OS checks applied during [`Self::build`]:
/// - **Linux:** rejects `BuildChannel::Local` (unless `LinuxUpdateConfig::allow_local_channel` is
///   set) and delegates install detection to [`crate::linux::detect_install`] (rejecting Snap,
///   Flatpak, Nix store, and unmanaged binaries), using `<updates_dir>/store.json` by default.
/// - **macOS:** verifies `.app` bundle identity (`bundle_id` / `allowed_bundle_ids` /
///   `allow_any_bundle_id`) and `updates_disabled_by_policy`, using
///   `<updates_dir>/updater-store.json` by default.
/// - **Windows:** runs [`crate::windows::WindowsPlatform::build`] checks (`UpdaterConfig::validate`,
///   `WindowsOptions::policy_key` `DisableUpdates`, publisher policy / Authenticode + `Local` gate
///   when a non-disabled publisher policy is active, and redirecting any `updates_dir` inside the
///   install root outside it), using `<updates_dir>/updater-store.json` by default.
///
/// [`Self::build`] always returns `None` when no [`Feed`] is configured, when no [`Transport`] is
/// available (neither explicitly supplied nor provided by the `net` feature on desktop), on
/// non-desktop targets, or when the active OS backend declines construction.
pub struct PlatformBuilder {
    exe: PathBuf,
    config: UpdaterConfig,
    feed: Option<Arc<dyn Feed>>,
    transport: Option<Arc<dyn Transport>>,
    store: Option<Arc<dyn UpdateStore>>,
    hooks: Option<Arc<dyn UpdateHooks>>,
    #[cfg(target_os = "linux")]
    linux: Option<crate::linux::LinuxUpdateConfig>,
    #[cfg(target_os = "macos")]
    macos: Option<crate::macos::MacUpdateConfig>,
    #[cfg(windows)]
    windows: Option<crate::windows::WindowsOptions>,
}

impl fmt::Debug for PlatformBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformBuilder")
            .field("exe", &self.exe)
            .field("config", &self.config)
            .field("has_feed", &self.feed.is_some())
            .field("has_transport", &self.transport.is_some())
            .field("has_store", &self.store.is_some())
            .field("has_hooks", &self.hooks.is_some())
            .finish()
    }
}

impl PlatformBuilder {
    /// Creates a new platform updater builder for `exe` and `config`.
    pub fn new(exe: impl Into<PathBuf>, config: UpdaterConfig) -> Self {
        Self::new_inner(exe.into(), config)
    }

    fn new_inner(exe: PathBuf, config: UpdaterConfig) -> Self {
        Self {
            exe,
            config,
            feed: None,
            transport: None,
            store: None,
            hooks: None,
            #[cfg(target_os = "linux")]
            linux: None,
            #[cfg(target_os = "macos")]
            macos: None,
            #[cfg(windows)]
            windows: None,
        }
    }

    /// Configures the release [`Feed`] queried by the updater backend.
    pub fn feed(mut self, feed: Arc<dyn Feed>) -> Self {
        self.feed = Some(feed);
        self
    }

    /// Configures the HTTP [`Transport`] used for manifest checks and payload downloads.
    ///
    /// When omitted on desktop builds with the `net` feature enabled, defaults to
    /// [`crate::transport::UreqTransport::new`]. Without `net`, omitting a transport causes
    /// [`Self::build`] to return `None`.
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Overrides the [`UpdateStore`] used by the backend (defaults to a per-OS
    /// [`crate::store::FileUpdateStore`] inside the resolved updates directory).
    pub fn store(mut self, store: Arc<dyn UpdateStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Overrides the host [`UpdateHooks`] (defaults to [`crate::hooks::DefaultHooks`]).
    pub fn hooks(mut self, hooks: Arc<dyn UpdateHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// Supplies Linux-specific updater tuning alongside `config`.
    ///
    /// [`crate::linux::LinuxUpdateConfig::updater`] is ignored; the [`UpdaterConfig`] passed to
    /// [`Self::new`] is authoritative (matching [`crate::linux::Linux::with_engine`]).
    #[cfg(target_os = "linux")]
    pub fn linux(mut self, config: crate::linux::LinuxUpdateConfig) -> Self {
        self.linux = Some(config);
        self
    }

    /// Supplies macOS-specific updater tuning layered on top of `config`.
    #[cfg(target_os = "macos")]
    pub fn macos(mut self, config: crate::macos::MacUpdateConfig) -> Self {
        self.macos = Some(config);
        self
    }

    /// Supplies Windows-specific updater tuning layered on top of `config`.
    #[cfg(windows)]
    pub fn windows(mut self, options: crate::windows::WindowsOptions) -> Self {
        self.windows = Some(options);
        self
    }

    /// Builds the active OS [`Platform`] backend, or returns `None` when no feed/transport is
    /// configured, on non-desktop targets, or when the running build is not self-updatable.
    pub fn build(self) -> Option<Arc<dyn Platform>> {
        let feed = self.feed?;
        let transport: Arc<dyn Transport> = match self.transport {
            Some(transport) => transport,
            None => {
                #[cfg(all(
                    feature = "net",
                    any(target_os = "linux", target_os = "macos", windows)
                ))]
                {
                    Arc::new(crate::transport::UreqTransport::new())
                }
                #[cfg(not(all(
                    feature = "net",
                    any(target_os = "linux", target_os = "macos", windows)
                )))]
                {
                    return None;
                }
            }
        };

        #[cfg(target_os = "linux")]
        {
            crate::linux::detect::platform_with(
                &self.exe,
                self.config,
                self.linux,
                feed,
                transport,
                self.store,
                self.hooks,
            )
        }
        #[cfg(target_os = "macos")]
        {
            crate::macos::platform_with(
                &self.exe,
                self.config,
                self.macos,
                feed,
                transport,
                self.store,
                self.hooks,
            )
        }
        #[cfg(windows)]
        {
            crate::windows::platform_with(
                &self.exe,
                self.config,
                self.windows,
                feed,
                transport,
                self.store,
                self.hooks,
            )
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = (
                self.exe,
                self.config,
                feed,
                transport,
                self.store,
                self.hooks,
            );
            None
        }
    }
}

/// Constructs the active OS platform updater backend wired to `feed` and `transport` with each
/// OS's default [`crate::store::FileUpdateStore`] location, [`crate::hooks::DefaultHooks`], and
/// backend construction checks (see [`PlatformBuilder`] for per-OS behavior).
///
/// Returns `None` on non-desktop targets or when the active OS backend declines construction.
pub fn make_platform_with(
    exe: &Path,
    config: &UpdaterConfig,
    feed: Arc<dyn Feed>,
    transport: Arc<dyn Transport>,
) -> Option<Arc<dyn Platform>> {
    PlatformBuilder::new_inner(exe.to_path_buf(), config.clone())
        .feed(feed)
        .transport(transport)
        .build()
}

/// Constructs the active OS platform updater backend without a feed or transport.
///
/// Always returns `None` on every OS because [`UpdaterConfig`] carries no [`Feed`] or
/// [`Transport`]. Use [`make_platform_with`] or [`PlatformBuilder`] to construct a configured
/// platform backend.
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
