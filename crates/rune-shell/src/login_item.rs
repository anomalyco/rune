//! Launch-at-login registration for desktop apps: [`status`], [`enable`], [`disable`],
//! [`set_enabled`] and [`open_settings`] (also re-exported at the crate root as
//! [`login_item_status`] and [`set_login_item`]).
//!
//! Each desktop platform uses its native mechanism:
//!
//! - **macOS 13+**: `SMAppService.mainAppService` (`ServiceManagement.framework`) for the
//!   running `.app` bundle by default, or `SMAppService.agentServiceWithPlistName:` for a bundled
//!   LaunchAgent inside `Contents/Library/LaunchAgents/<plist>` when
//!   [`LoginItemOptions::macos_agent_plist`] is set. Launch arguments on macOS must live
//!   statically in that bundled plist's `ProgramArguments` key (`LoginItemOptions::arg` / `args`
//!   are Windows/Linux-only). When the person has disabled the app or agent in System Settings →
//!   Login Items, `status` and `enable` report [`LoginItemStatus::RequiresApproval`], and
//!   [`open_settings`] opens that System Settings pane via
//!   `SMAppService.openSystemSettingsLoginItems`. Older macOS releases return
//!   [`LoginItemStatus::Unsupported`] / [`LoginItemError::Unsupported`]; unbundled binaries or a
//!   missing bundled LaunchAgent plist report [`LoginItemStatus::NotFound`] from `status` and an
//!   error from `enable` / `disable` (never falling back to `mainAppService`).
//! - **Windows**: the per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` registry value
//!   scoped to the app's id, quoting the running executable and any extra arguments for
//!   `CommandLineToArgvW`. Also inspects `Explorer\StartupApproved\Run` so an entry disabled by
//!   the person in Task Manager or Windows Settings reports [`LoginItemStatus::RequiresApproval`].
//! - **Linux**: an XDG autostart entry at `$XDG_CONFIG_HOME/autostart/<app-id>.desktop` (falling
//!   back to `$HOME/.config/autostart`), written atomically with Desktop Entry `Exec=` escaping
//!   (preferring `$APPIMAGE` over `std::env::current_exe()` when set and non-empty so AppImage
//!   login items survive reboots).
//!   Inside a Flatpak sandbox (`/.flatpak-info`), `enable` and `disable` call
//!   `org.freedesktop.portal.Background.RequestBackground` when the `dbus` feature is enabled;
//!   `status` returns [`LoginItemStatus::Unsupported`] because the Background portal has no
//!   read-only query method.
//! - **Web, Android, iOS**: no-op returning [`LoginItemStatus::Unsupported`] and
//!   [`LoginItemError::Unsupported`].
//!
//! Every call may touch the filesystem, registry, or an OS daemon and can block. Never call it on
//! the UI thread during frames or input; run it from `App::on_ready` or a background task
//! ([`crate::Latest::request`] or [`crate::task::spawn`]) and land the result back into app state.
//!
//! Headless runs (`--snap`, `--script`, `--tree`, `--html`, [`crate::is_headless`],
//! `App::headless_runtime`, tests, and `RUNE_LOGIN_ITEM=memory`) never touch the host OS: they
//! share an in-memory map for the process so scripts and tests leave no startup entries behind.
//!
//! Verification status: formatting, quoting, status mapping, validation, and XDG `.desktop`
//! round-trips are covered by unit tests. Live macOS `SMAppService`, Windows Registry logon
//! launch, and Linux desktop/Flatpak Background portal sessions were not exercised interactively.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, OnceLock};

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub mod linux;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub mod macos;
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub mod windows;

/// Environment variable that, when set to `memory`, switches [`status`], [`enable`],
/// [`disable`] and [`open_settings`] to the process-wide in-memory backend instead of touching the
/// host OS.
pub const MEMORY_ENV: &str = "RUNE_LOGIN_ITEM";

/// Whether the app is currently registered to launch at login.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoginItemStatus {
    /// Registered and allowed to launch at login.
    Enabled,
    /// Not registered to launch at login.
    Disabled,
    /// Registered (or previously disabled by the person in system settings) and waiting for
    /// approval in macOS System Settings → Login Items or Windows Task Manager / Startup Apps.
    RequiresApproval,
    /// The platform could not locate the app's bundle, service registration, or requested
    /// bundled macOS LaunchAgent plist (for example an unbundled macOS binary or a missing
    /// `Contents/Library/LaunchAgents/<plist>` file).
    NotFound,
    /// This platform or environment does not support login-item queries or registration.
    Unsupported,
}

impl LoginItemStatus {
    /// Whether the app is actively enabled to launch at login.
    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    /// Whether this platform/environment supports login-item status reporting.
    pub fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// Why registering or unregistering the login item failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginItemError {
    /// The app id, display name, macOS agent plist name, or a launch argument is empty or
    /// contains disallowed characters.
    Invalid(String),
    /// This platform or environment does not support login-item registration.
    Unsupported(String),
    /// The person or a system policy denied the request.
    Denied(String),
    /// The OS call or filesystem operation failed.
    Failed(String),
}

impl fmt::Display for LoginItemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid login item options: {why}"),
            Self::Unsupported(why) => write!(f, "login item unsupported: {why}"),
            Self::Denied(why) => write!(f, "login item denied: {why}"),
            Self::Failed(why) => write!(f, "login item failed: {why}"),
        }
    }
}

impl std::error::Error for LoginItemError {}

/// Optional identity and launch arguments for a login item.
///
/// Leaving fields unset derives the app id from [`crate::set_app_id`] (falling back to the
/// running executable's file stem on desktop targets) and the display name from the app id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoginItemOptions {
    #[doc(hidden)] pub app_id: Option<String>,
    #[doc(hidden)] pub display_name: Option<String>,
    #[doc(hidden)] pub args: Vec<String>,
    #[doc(hidden)] pub macos_agent_plist: Option<String>,
}

impl LoginItemOptions {
    /// Empty options using Rune's default app id and no extra launch arguments.
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the identifier used for the Windows Run value name and Linux `<app-id>.desktop`
    /// file name (a reverse-DNS id such as `com.example.notes` is conventional).
    ///
    /// Pass the bare application id without a `.desktop` filename extension: reverse-DNS ids that
    /// themselves end in `.desktop` (such as `ai.opencode.desktop`) map to `<app-id>.desktop`
    /// (`ai.opencode.desktop.desktop`) in XDG autostart.
    ///
    /// Ignored on macOS; use [`Self::macos_agent_plist`] to select a bundled LaunchAgent there.
    pub fn app_id(mut self, id: impl Into<String>) -> Self {
        self.app_id = Some(id.into());
        self
    }

    /// Override the human-readable name written to the Linux XDG autostart `Name=` entry.
    pub fn display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = Some(name.into());
        self
    }

    /// Append one command-line argument passed when the app launches at login (such as
    /// `"--hidden"`).
    ///
    /// Applied on Windows (`Run` registry command line) and Linux (XDG `.desktop` `Exec=` and
    /// Flatpak Background portal `commandline`). Ignored on macOS: `SMAppService.mainAppService`
    /// accepts no launch arguments, and a bundled LaunchAgent selected via
    /// [`Self::macos_agent_plist`] carries static `ProgramArguments` in its plist.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Append multiple command-line arguments passed when the app launches at login.
    ///
    /// Applied on Windows and Linux; ignored on macOS (use [`Self::macos_agent_plist`] with
    /// static `ProgramArguments` in the bundled plist instead).
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Target a bundled macOS LaunchAgent property list inside
    /// `Contents/Library/LaunchAgents/<plist>` via `SMAppService.agentServiceWithPlistName:`
    /// instead of `SMAppService.mainAppService`.
    ///
    /// Pass the plist file name (for example `"com.example.job.plist"`), not a path. Static
    /// launch arguments on macOS live in that plist's `ProgramArguments` key, while
    /// [`Self::app_id`] and [`Self::arg`] / [`Self::args`] continue to configure Windows and
    /// Linux.
    ///
    /// If the plist is absent from the running `.app` bundle's `Contents/Library/LaunchAgents/`
    /// directory, [`status_with`] returns [`LoginItemStatus::NotFound`] and [`enable_with`] /
    /// [`disable_with`] return [`LoginItemError::Failed`] rather than falling back to
    /// `mainAppService`.
    ///
    /// On Windows, Linux, web, Android, and iOS this value is still validated and included in
    /// headless in-memory key isolation, but otherwise ignored by the native backend.
    pub fn macos_agent_plist(mut self, plist_name: impl Into<String>) -> Self {
        self.macos_agent_plist = Some(plist_name.into());
        self
    }

    /// The explicit app id override, if set.
    pub fn app_id_override(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    /// The explicit display name override, if set.
    pub fn display_name_override(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    /// Extra command-line arguments configured for login launch.
    pub fn launch_args(&self) -> &[String] {
        &self.args
    }

    /// The explicit macOS bundled LaunchAgent plist file name, if set.
    pub fn macos_agent_plist_name(&self) -> Option<&str> {
        self.macos_agent_plist.as_deref()
    }
}

/// Queries whether the current app is registered to launch at login, using default options.
///
/// Blocks; call off the UI thread.
pub fn status() -> LoginItemStatus {
    status_with(&LoginItemOptions::default())
}

/// Queries whether the current app is registered to launch at login with explicit `options`.
///
/// Blocks; call off the UI thread.
pub fn status_with(options: &LoginItemOptions) -> LoginItemStatus {
    if validate_explicit(options).is_err() {
        return LoginItemStatus::Disabled;
    }
    if headless() {
        let key = memory_key(options);
        return memory_lock().get(&key).copied().unwrap_or(LoginItemStatus::Disabled);
    }
    system::status(options)
}

/// Registers the current app to launch at login, using default options.
///
/// Blocks; call off the UI thread.
pub fn enable() -> Result<LoginItemStatus, LoginItemError> {
    enable_with(&LoginItemOptions::default())
}

/// Registers the current app to launch at login with explicit `options`.
///
/// Blocks; call off the UI thread.
pub fn enable_with(options: &LoginItemOptions) -> Result<LoginItemStatus, LoginItemError> {
    validate_explicit(options)?;
    if headless() {
        let key = memory_key(options);
        memory_lock().insert(key, LoginItemStatus::Enabled);
        return Ok(LoginItemStatus::Enabled);
    }
    system::enable(options)
}

/// Unregisters the current app from launching at login, using default options.
///
/// Idempotent: succeeds with [`LoginItemStatus::Disabled`] when the app is not registered.
/// Blocks; call off the UI thread.
pub fn disable() -> Result<LoginItemStatus, LoginItemError> {
    disable_with(&LoginItemOptions::default())
}

/// Unregisters the current app from launching at login with explicit `options`.
///
/// Idempotent: succeeds with [`LoginItemStatus::Disabled`] when the app is not registered.
/// Blocks; call off the UI thread.
pub fn disable_with(options: &LoginItemOptions) -> Result<LoginItemStatus, LoginItemError> {
    validate_explicit(options)?;
    if headless() {
        let key = memory_key(options);
        memory_lock().insert(key, LoginItemStatus::Disabled);
        return Ok(LoginItemStatus::Disabled);
    }
    system::disable(options)
}

/// Registers or unregisters the current app to launch at login, using default options.
///
/// Blocks; call off the UI thread.
pub fn set_enabled(enabled: bool) -> Result<LoginItemStatus, LoginItemError> {
    set_enabled_with(enabled, &LoginItemOptions::default())
}

/// Registers or unregisters the current app to launch at login with explicit `options`.
///
/// Blocks; call off the UI thread.
pub fn set_enabled_with(
    enabled: bool,
    options: &LoginItemOptions,
) -> Result<LoginItemStatus, LoginItemError> {
    if enabled { enable_with(options) } else { disable_with(options) }
}

/// Opens the operating system's Login Items settings pane so the person can review or approve the
/// app's launch-at-login entry (for example when [`status`] or [`enable`] reports
/// [`LoginItemStatus::RequiresApproval`]).
///
/// - **macOS 13+**: calls `SMAppService.openSystemSettingsLoginItems`
///   (`ServiceManagement.framework`).
/// - **Older macOS, Windows, Linux, web, Android, iOS**: returns [`LoginItemError::Unsupported`].
/// - **Headless / memory backend** ([`MEMORY_ENV`]`=memory`, tests, headless runs): returns
///   `Ok(())` without launching system settings.
///
/// Blocks briefly while handing off to the OS; call off the UI thread.
pub fn open_settings() -> Result<(), LoginItemError> {
    if headless() {
        return Ok(());
    }
    system::open_settings()
}

/// Crate-root alias for [`status`].
pub fn login_item_status() -> LoginItemStatus {
    status()
}

/// Crate-root alias for [`set_enabled`].
pub fn set_login_item(enabled: bool) -> Result<LoginItemStatus, LoginItemError> {
    set_enabled(enabled)
}

/// Returns `true` when the operating system started this process as a login item.
///
/// On macOS, Rune captures this from the launch `kAEOpenApplication` Apple Event
/// (`keyAEPropData == keyAELaunchedAsLogInItem`) during `applicationDidFinishLaunching:`,
/// including for apps registered via `SMAppService.mainAppService`. To skip opening the first
/// window on a login launch, use `App::windowless_at_login` or `App::windowless_if`.
///
/// On Windows, Linux, web, Android, and iOS, this currently returns `false`; pass an explicit
/// argument via [`LoginItemOptions::arg`] on Windows and Linux. Non-blocking and safe to call from
/// any thread.
#[inline]
pub fn launched_at_login() -> bool {
    crate::app::launched_at_login()
}

#[doc(hidden)] pub fn validate_app_id(id: &str) -> Result<&str, LoginItemError> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed != id {
        return Err(LoginItemError::Invalid("app id must be non-empty without leading or trailing whitespace".into()));
    }
    if id.starts_with('.') || id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(LoginItemError::Invalid("app id must not contain path separators or leading dots".into()));
    }
    if id.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(LoginItemError::Invalid("app id must not contain NUL or control characters".into()));
    }
    Ok(id)
}

#[doc(hidden)] pub fn validate_display_name(name: &str) -> Result<&str, LoginItemError> {
    if name.trim().is_empty() {
        return Err(LoginItemError::Invalid("display name must not be empty".into()));
    }
    if name.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(LoginItemError::Invalid("display name must not contain NUL or control characters".into()));
    }
    Ok(name)
}

#[doc(hidden)] pub fn validate_arg(arg: &str) -> Result<&str, LoginItemError> {
    if arg.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(LoginItemError::Invalid("launch arguments must not contain NUL or newlines".into()));
    }
    Ok(arg)
}

#[doc(hidden)] pub fn validate_macos_agent_plist(name: &str) -> Result<&str, LoginItemError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name {
        return Err(LoginItemError::Invalid(
            "macOS agent plist name must be non-empty without leading or trailing whitespace"
                .into(),
        ));
    }
    if name.starts_with('.')
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        return Err(LoginItemError::Invalid(
            "macOS agent plist name must be a file name without path separators or leading dots"
                .into(),
        ));
    }
    if name.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(LoginItemError::Invalid(
            "macOS agent plist name must not contain NUL or control characters".into(),
        ));
    }
    if !name.ends_with(".plist") || name.len() == ".plist".len() {
        return Err(LoginItemError::Invalid(
            "macOS agent plist name must end with \".plist\" (for example \"com.example.job.plist\")"
                .into(),
        ));
    }
    Ok(name)
}

#[doc(hidden)] pub fn validate_explicit(options: &LoginItemOptions) -> Result<(), LoginItemError> {
    if let Some(id) = options.app_id.as_deref() {
        validate_app_id(id)?;
    }
    if let Some(name) = options.display_name.as_deref() {
        validate_display_name(name)?;
    }
    if let Some(plist) = options.macos_agent_plist.as_deref() {
        validate_macos_agent_plist(plist)?;
    }
    for arg in &options.args {
        validate_arg(arg)?;
    }
    Ok(())
}

#[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub fn resolve_app_id(options: &LoginItemOptions) -> Result<String, LoginItemError> {
    if let Some(id) = options.app_id.as_deref() {
        return Ok(validate_app_id(id)?.to_owned());
    }
    if let Some(id) = crate::app::app_id() {
        return Ok(validate_app_id(id)?.to_owned());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(exe) = std::env::current_exe()
        && let Some(stem) = exe.file_stem().and_then(|s| s.to_str())
        && let Ok(valid) = validate_app_id(stem)
    {
        return Ok(valid.to_owned());
    }
    Err(LoginItemError::Invalid(
        "could not determine app id; call rune::set_app_id or LoginItemOptions::app_id".into(),
    ))
}

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn resolve_display_name(
    options: &LoginItemOptions,
    fallback_id: &str,
) -> Result<String, LoginItemError> {
    if let Some(name) = options.display_name.as_deref() {
        return Ok(validate_display_name(name)?.to_owned());
    }
    Ok(fallback_id.to_owned())
}

#[doc(hidden)] pub fn memory_key(options: &LoginItemOptions) -> String {
    let base: &str = if let Some(id) = options.app_id.as_deref() {
        id
    } else if let Some(id) = crate::app::app_id() {
        id
    } else {
        "default"
    };
    match options.macos_agent_plist.as_deref() {
        Some(plist) => [base, "\0macos-agent:", plist].concat(),
        None => base.to_owned(),
    }
}

#[doc(hidden)] pub fn memory_lock() -> std::sync::MutexGuard<'static, BTreeMap<String, LoginItemStatus>> {
    static MEMORY: OnceLock<Mutex<BTreeMap<String, LoginItemStatus>>> = OnceLock::new();
    MEMORY
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clear_memory_for_test() {
    memory_lock().clear();
}

#[doc(hidden)] pub fn headless() -> bool {
    cfg!(any(test, feature = "test-hooks"))
        || crate::credentials::headless_runtime_noted()
        || rune_core::env::var(MEMORY_ENV).is_some_and(|v| v == "memory")
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
}

#[cfg(target_os = "macos")]
use macos::live as system;
#[cfg(target_os = "windows")]
use windows::live as system;
#[cfg(target_os = "linux")]
use linux::live as system;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
#[doc(hidden)] pub mod system {
    use super::{LoginItemError, LoginItemOptions, LoginItemStatus};

    #[doc(hidden)] pub fn status(_: &LoginItemOptions) -> LoginItemStatus {
        LoginItemStatus::Unsupported
    }

    #[doc(hidden)] pub fn enable(_: &LoginItemOptions) -> Result<LoginItemStatus, LoginItemError> {
        Err(LoginItemError::Unsupported("this platform does not support login items".into()))
    }

    #[doc(hidden)] pub fn disable(_: &LoginItemOptions) -> Result<LoginItemStatus, LoginItemError> {
        Err(LoginItemError::Unsupported("this platform does not support login items".into()))
    }

    #[doc(hidden)] pub fn open_settings() -> Result<(), LoginItemError> {
        Err(LoginItemError::Unsupported(
            "this platform does not support opening login item settings".into(),
        ))
    }
}
