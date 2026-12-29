//! App-agnostic updater configuration (`UpdaterConfig`).
//!
//! Contains zero app-specific `option_env!` reads: every slug, channel split, legacy environment
//! prefix, companion DLL name, helper prefix, sibling binary filter, and trust policy is injected
//! explicitly by the host application.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::time::Duration;

use crate::model::{BuildChannel, UpdateError};
use crate::trust::TrustPolicy;

/// Default delay after app launch before the first scheduled update check (10 seconds).
pub const DEFAULT_INITIAL_DELAY: Duration = Duration::from_secs(10);

/// Default interval between scheduled update checks (10 minutes).
pub const DEFAULT_CHECK_INTERVAL: Duration = Duration::from_secs(600);

/// Default filename prefix for temporary Windows update helper links.
pub const DEFAULT_HELPER_PREFIX: &str = "rune-update-helper-";

/// Default timeout for release manifest HTTP checks (60 seconds).
pub const DEFAULT_MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Default timeout for full or delta payload streaming downloads (1 hour).
pub const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(3600);

/// Default timeout waiting for a live-handover replacement to enter `main` and draw its first
/// frame before rolling the bundle swap back (20 seconds).
pub const DEFAULT_HANDOVER_TIMEOUT: Duration = Duration::from_secs(20);

/// How an active update restart transitions from the running process to the replacement build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestartStyle {
    /// Quit the running process, swap the bundle, and launch the replacement (default).
    #[default]
    Standard,
    /// Keep the running window on screen (with user input frozen) while the bundle is swapped and
    /// the replacement draws its first frame underneath at the same placement, then hand over
    /// activation and quit.
    ///
    /// Supported on macOS and on Windows (when installed in the opt-in per-version layout,
    /// `rune_update::windows::versioned`) when a single visible, non-fullscreen, non-minimized
    /// window is open. Falls back automatically to [`Self::Standard`] on other platforms, on flat
    /// Windows installs, or when zero, multiple, fullscreen, or minimized windows are open.
    Handover,
}

/// What [`RestartStyle::Handover`] does on macOS when the single eligible window is on an
/// inactive Space (`NSWindow.isOnActiveSpace == false`).
///
/// Public AppKit has no API to open a new process's window on a specific inactive Space; ordering
/// a replacement window in while another Space is active places it on the active Space (even under
/// a standard restart).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HandoverSpacePolicy {
    /// Defer the handover (before calling `on_handover_save`, `on_before_handoff`, freezing input,
    /// or swapping the bundle) until the outgoing window's Space becomes active, woken by
    /// `NSWorkspaceActiveSpaceDidChangeNotification` with zero polling (default).
    #[default]
    WaitForActiveSpace,
    /// Proceed immediately even when the outgoing window is on an inactive Space, which causes
    /// AppKit to place the replacement window on the currently active Space.
    Immediate,
}

/// Complete configuration for an application's self-updater instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdaterConfig {
    /// Human-readable application name (used in dialogs and logs).
    pub app_name: String,
    /// Filesystem-safe application slug (used for per-bundle update staging directories).
    pub app_slug: String,
    /// Reverse-DNS bundle identifier (used for `$RUNE_READY_DIR/<bundle_id>.<pid>` receipts).
    pub bundle_id: String,
    /// Running build version string as reported by `--version` and compared against feeds.
    pub current_version: String,
    /// Build release channel governing refresh cooldowns and `--version` verification (`dev`/`beta`/`stable`/`local`).
    pub build_channel: BuildChannel,
    /// Release feed channel queried remotely (e.g. `beta` builds track `dev` feed while keeping `build_channel == Beta`).
    pub feed_channel: String,
    /// Optional legacy environment variable prefix for mixed-version `v1 <-> v2` handoffs (e.g. `Some("OPENCODE_UPDATE")`).
    pub legacy_env_prefix: Option<String>,
    /// Optional companion library filename on Windows thin-launcher installs (e.g. `Some("opencode-desktop.dll")`).
    pub companion_dll: Option<String>,
    /// Filename prefix for temporary Windows helper executables/DLLs (e.g. `"rune-update-helper-"` or `"opencode-update-helper-"`).
    pub helper_prefix: String,
    /// Additional helper prefixes cleaned during startup sweep (supports mixed-version helper cleanup).
    pub sweep_helper_prefixes: Vec<String>,
    /// Positive GUI executable names eligible for sibling-process sweep during handoff.
    pub gui_exe_names: Vec<String>,
    /// Sidecar binary names strictly excluded from sibling sweeps (e.g. CLI, PTY, browser/office engines).
    pub excluded_sibling_binaries: Vec<String>,
    /// Extra helper binaries warmed during background staging (relative paths inside a bundle).
    pub extra_warm_binaries: Vec<String>,
    /// Whether background staging pre-warms staged bundles (`--stage-warm` on macOS, `RUNE_STAGE_WARM=1` + `--version` on Linux).
    pub prewarm: bool,
    /// Delay after startup before running the first scheduled check.
    pub initial_delay: Duration,
    /// Interval between scheduled background checks.
    pub check_interval: Duration,
    /// Optional interval between scheduled background refresh checks while an update is already
    /// `Ready` (or `DownloadRequired`). When `None`, uses the channel default from
    /// `schedule::ready_refresh_interval` (6 hours on `dev`, 1 hour on other channels).
    pub ready_refresh_interval: Option<Duration>,
    /// Whether periodic background checks are enabled.
    pub auto_check: bool,
    /// Whether to trigger installation automatically once an update enters `Ready`.
    pub auto_install_on_ready: bool,
    /// Optional quiet period after an update lands. While active, background checks, downloads,
    /// and install-on-quit continue, `auto_install_on_ready` waits until the deadline, and
    /// `Snapshot::quiet_until` exposes the deadline. A manual check ends it; a first install does
    /// not start one (defaults to `None`).
    pub quiet_after_update: Option<Duration>,
    /// Whether quitting while a verified update is staged installs it on the way out.
    pub install_on_quit: bool,
    /// Optional explicit directory for staging updates and writing apply receipts/logs.
    pub updates_dir: Option<PathBuf>,
    /// Optional HTTP `User-Agent` header attached to manifest and payload requests.
    pub user_agent: Option<String>,
    /// Optional timeout for manifest HTTP checks (defaults to [`DEFAULT_MANIFEST_TIMEOUT`]).
    pub manifest_timeout: Option<Duration>,
    /// Optional total timeout for payload/delta downloads. Defaults to
    /// [`DEFAULT_DOWNLOAD_TIMEOUT`] when [`Self::download_idle_timeout`] is `None`, or no total
    /// limit when [`Self::download_idle_timeout`] is set.
    pub download_timeout: Option<Duration>,
    /// Optional per-read idle timeout for payload and delta downloads. When set, a download fails
    /// if no bytes arrive for this duration (reset whenever bytes are received), and leaving
    /// [`Self::download_timeout`] as `None` disables the total-transfer deadline.
    pub download_idle_timeout: Option<Duration>,
    /// Optional interval for re-checking the feed while a download is in progress. When set and a
    /// verified, non-quarantined newer release appears, the current download is cancelled and the
    /// newer release begins staging while keeping any already-staged update and all waiters
    /// (defaults to `None`).
    pub download_recheck_interval: Option<Duration>,
    /// Whether interrupted full-payload downloads are persisted as `.part` files and resumed on
    /// subsequent attempts via HTTP `Range` and `If-Range` (defaults to `false`, keeping the
    /// zero-temp-file streaming path).
    pub resume_downloads: bool,
    /// How an active update restart transitions into the replacement build (defaults to
    /// [`RestartStyle::Standard`]).
    pub restart_style: RestartStyle,
    /// Optional timeout waiting for a [`RestartStyle::Handover`] replacement to enter `main` and
    /// draw its first frame (defaults to [`DEFAULT_HANDOVER_TIMEOUT`]).
    pub handover_timeout: Option<Duration>,
    /// Policy for [`RestartStyle::Handover`] when the outgoing macOS window is on an inactive
    /// Space (defaults to [`HandoverSpacePolicy::WaitForActiveSpace`]).
    pub handover_space_policy: HandoverSpacePolicy,
    /// Cryptographic and OS code-signing trust policy.
    pub trust: TrustPolicy,
}

impl UpdaterConfig {
    /// Creates a new configuration with safe defaults for `app_name` and `current_version`.
    pub fn new(app_name: impl Into<String>, current_version: impl Into<String>) -> Self {
        let app_name = app_name.into();
        let app_slug = slugify(&app_name);
        let bundle_id = format!("app.{app_slug}");
        let build_channel = BuildChannel::Stable;
        let feed_channel = build_channel.default_feed_channel().to_owned();
        Self {
            app_name,
            app_slug,
            bundle_id,
            current_version: current_version.into(),
            build_channel,
            feed_channel,
            legacy_env_prefix: None,
            companion_dll: None,
            helper_prefix: DEFAULT_HELPER_PREFIX.to_owned(),
            sweep_helper_prefixes: vec![DEFAULT_HELPER_PREFIX.to_owned()],
            gui_exe_names: Vec::new(),
            excluded_sibling_binaries: Vec::new(),
            extra_warm_binaries: Vec::new(),
            prewarm: true,
            initial_delay: DEFAULT_INITIAL_DELAY,
            check_interval: DEFAULT_CHECK_INTERVAL,
            ready_refresh_interval: None,
            auto_check: true,
            auto_install_on_ready: false,
            quiet_after_update: None,
            install_on_quit: false,
            updates_dir: None,
            user_agent: None,
            manifest_timeout: None,
            download_timeout: None,
            download_idle_timeout: None,
            download_recheck_interval: None,
            resume_downloads: false,
            restart_style: RestartStyle::Standard,
            handover_timeout: None,
            handover_space_policy: HandoverSpacePolicy::WaitForActiveSpace,
            trust: TrustPolicy::default(),
        }
    }

    pub fn with_channels(
        mut self,
        build_channel: BuildChannel,
        feed_channel: impl Into<String>,
    ) -> Self {
        self.build_channel = build_channel;
        self.feed_channel = feed_channel.into();
        self
    }

    pub fn with_legacy_env_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.legacy_env_prefix = Some(prefix.into());
        self
    }

    pub fn with_companion_dll(mut self, dll_name: impl Into<String>) -> Self {
        self.companion_dll = Some(dll_name.into());
        self
    }

    pub fn with_helper_prefix(mut self, prefix: impl Into<String>) -> Self {
        let p = prefix.into();
        if !self.sweep_helper_prefixes.contains(&p) {
            self.sweep_helper_prefixes.push(p.clone());
        }
        self.helper_prefix = p;
        self
    }

    pub fn with_trust(mut self, trust: TrustPolicy) -> Self {
        self.trust = trust;
        self
    }

    pub fn with_updates_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.updates_dir = Some(dir.into());
        self
    }

    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    pub fn with_manifest_timeout(mut self, timeout: Duration) -> Self {
        self.manifest_timeout = Some(timeout);
        self
    }

    pub fn with_download_timeout(mut self, timeout: Duration) -> Self {
        self.download_timeout = Some(timeout);
        self
    }

    /// Sets a per-read idle timeout for payload and delta downloads (reset whenever bytes arrive).
    ///
    /// When set and [`Self::download_timeout`] is `None`, no total-transfer deadline is imposed on
    /// transports implementing [`crate::transport::Transport::get_with_idle_timeout`].
    pub fn with_download_idle_timeout(mut self, timeout: Duration) -> Self {
        self.download_idle_timeout = Some(timeout);
        self
    }

    /// Sets how often scheduled background checks refresh the feed while an update is already
    /// `Ready` (or `DownloadRequired`), overriding the per-channel default.
    ///
    /// Checks remain scheduled (non-manual) and keep respecting focus-deferral rules; the staged
    /// update stays ready until a newer release finishes staging.
    pub fn with_ready_refresh_interval(mut self, interval: Duration) -> Self {
        self.ready_refresh_interval = Some(interval);
        self
    }

    /// Sets an optional quiet period after an update lands during which `auto_install_on_ready`
    /// waits and `Snapshot::quiet_until` reports the deadline. Passing `Duration::ZERO` disables
    /// the quiet period.
    pub fn with_quiet_after_update(mut self, duration: Duration) -> Self {
        self.quiet_after_update = Some(duration);
        self
    }

    /// Sets how often to re-check the feed during an active download so a verified newer release
    /// cancels and supersedes the in-flight download.
    pub fn with_download_recheck_interval(mut self, interval: Duration) -> Self {
        self.download_recheck_interval = Some(interval);
        self
    }

    /// Enables or disables persisting and resuming interrupted full-payload downloads via HTTP
    /// `Range` / `If-Range`.
    pub fn with_resume_downloads(mut self, enabled: bool) -> Self {
        self.resume_downloads = enabled;
        self
    }

    pub fn with_restart_style(mut self, style: RestartStyle) -> Self {
        self.restart_style = style;
        self
    }

    pub fn with_handover_timeout(mut self, timeout: Duration) -> Self {
        self.handover_timeout = Some(timeout);
        self
    }

    pub fn with_handover_space_policy(mut self, policy: HandoverSpacePolicy) -> Self {
        self.handover_space_policy = policy;
        self
    }

    /// Returns the configured non-empty HTTP `User-Agent`, or `<app_slug>/<current_version>`.
    pub fn effective_user_agent(&self) -> String {
        self.user_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || format!("{}/{}", self.app_slug, self.current_version),
                str::to_owned,
            )
    }

    pub fn effective_manifest_timeout(&self) -> Duration {
        self.manifest_timeout.unwrap_or(DEFAULT_MANIFEST_TIMEOUT)
    }

    pub fn effective_download_timeout(&self) -> Duration {
        self.download_timeout.unwrap_or(DEFAULT_DOWNLOAD_TIMEOUT)
    }

    /// Returns the effective total-transfer timeout for payload and delta downloads, or `None`
    /// when [`Self::download_idle_timeout`] is set without an explicit [`Self::download_timeout`].
    pub fn effective_download_total_timeout(&self) -> Option<Duration> {
        if let Some(total) = self.download_timeout {
            Some(total)
        } else if self.download_idle_timeout.is_some() {
            None
        } else {
            Some(DEFAULT_DOWNLOAD_TIMEOUT)
        }
    }

    pub fn effective_handover_timeout(&self) -> Duration {
        self.handover_timeout.unwrap_or(DEFAULT_HANDOVER_TIMEOUT)
    }

    /// Validates required identity fields and rejects control characters in prefixes or names.
    pub fn validate(&self) -> Result<(), UpdateError> {
        if self.app_name.trim().is_empty() {
            return Err(UpdateError::format(
                "UpdaterConfig.app_name must not be empty",
            ));
        }
        if self.app_slug.trim().is_empty() || self.app_slug.contains(['/', '\\']) {
            return Err(UpdateError::format("UpdaterConfig.app_slug is invalid"));
        }
        if self.current_version.trim().is_empty() {
            return Err(UpdateError::format(
                "UpdaterConfig.current_version must not be empty",
            ));
        }
        if self.feed_channel.trim().is_empty() {
            return Err(UpdateError::format(
                "UpdaterConfig.feed_channel must not be empty",
            ));
        }
        if self.helper_prefix.trim().is_empty() || self.helper_prefix.contains(['/', '\\']) {
            return Err(UpdateError::format(
                "UpdaterConfig.helper_prefix is invalid",
            ));
        }
        if let Some(ref dll) = self.companion_dll
            && (dll.trim().is_empty() || dll.contains(['/', '\\']))
        {
            return Err(UpdateError::format(
                "UpdaterConfig.companion_dll is invalid",
            ));
        }
        if self.download_idle_timeout == Some(Duration::ZERO) {
            return Err(UpdateError::format(
                "UpdaterConfig.download_idle_timeout must be non-zero",
            ));
        }
        if self.ready_refresh_interval == Some(Duration::ZERO) {
            return Err(UpdateError::format(
                "UpdaterConfig.ready_refresh_interval must be non-zero",
            ));
        }
        if self.download_recheck_interval == Some(Duration::ZERO) {
            return Err(UpdateError::format(
                "UpdaterConfig.download_recheck_interval must be non-zero",
            ));
        }
        Ok(())
    }
}

fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-').to_owned();
    if trimmed.is_empty() {
        "rune-app".to_owned()
    } else {
        trimmed
    }
}
