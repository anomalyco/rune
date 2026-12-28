//! Opt-in delayed Win32 progress window for the Windows `--apply-update` supervisor.
//!
//! Reuses [`crate::win_install::ui`] from the running helper copy inside `updates/` so no file in
//! the install or staged directory is held open during the swap. Shown only for `--relaunch` when
//! the host opts in, `--quiet` is absent, and the update takes longer than
//! [`DEFAULT_PROGRESS_DELAY`] so fast updates never flash a window.

#![forbid(unsafe_code)]

#[cfg(any(test, feature = "win-install"))]
use std::ffi::OsString;
use std::time::Duration;

#[cfg(feature = "win-install")]
use std::path::Path;

#[cfg(feature = "win-install")]
use crate::apply::{WindowsApplyArgs, parse_windows_apply_argv};
#[cfg(feature = "win-install")]
use crate::crypto::{DigestProvider, ShaDigestProvider};
#[cfg(feature = "win-install")]
use crate::win_install::ui::{InstallUiText, ProgressWindow};

#[cfg(feature = "win-install")]
use super::supervisor::{COMPANION_DLL_ENV, SupervisorConfig};

/// Default delay before showing the `--apply-update` progress window so fast updates never flash.
pub const DEFAULT_PROGRESS_DELAY: Duration = Duration::from_millis(500);

/// Brief hold after a rollback when the progress window is already visible so the user can read the
/// "previous version restored" status while the restored app starts.
#[cfg(feature = "win-install")]
const ROLLBACK_NOTICE_HOLD: Duration = Duration::from_millis(1_500);

/// Returns `true` when `--quiet` appears before the `--` separator in `--apply-update` argv.
#[cfg(any(test, feature = "win-install"))]
pub(crate) fn has_quiet_flag(argv: &[OsString]) -> bool {
    argv.iter()
        .take_while(|arg| arg.to_str() != Some("--"))
        .any(|arg| arg.to_str() == Some("--quiet"))
}

/// Returns `true` when the supervisor should open a delayed progress window.
#[cfg(any(test, feature = "win-install"))]
pub(crate) const fn should_show_progress(relaunch: bool, quiet: bool, has_ui: bool) -> bool {
    relaunch && !quiet && has_ui
}

#[cfg(feature = "win-install")]
pub(crate) fn resolve_app_name(product_name: Option<&str>, exe: &str) -> String {
    if let Some(name) = product_name.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    if let Some(stem) = Path::new(exe)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return stem.to_owned();
    }
    "Application".to_owned()
}

/// Scoped handle managing the optional delayed progress window across `--apply-update` phases.
pub(crate) struct UpdateProgress {
    #[cfg(feature = "win-install")]
    inner: Option<ActiveProgress>,
}

#[cfg(feature = "win-install")]
struct ActiveProgress {
    window: Option<ProgressWindow>,
    starting: String,
    rolled_back: String,
}

impl UpdateProgress {
    /// Returns a silent no-op handle (default for hosts that do not opt in).
    pub(crate) const fn disabled() -> Self {
        Self {
            #[cfg(feature = "win-install")]
            inner: None,
        }
    }

    /// Starts a delayed progress window for `args` when `args.relaunch` is `true`, `quiet` is
    /// `false`, and `ui` is `Some`.
    #[cfg(feature = "win-install")]
    pub(crate) fn start(
        args: &WindowsApplyArgs,
        cfg: &SupervisorConfig,
        ui: Option<&InstallUiText>,
        quiet: bool,
    ) -> Self {
        let Some(ui) = ui else {
            return Self::disabled();
        };
        if !should_show_progress(args.relaunch, quiet, true) {
            return Self::disabled();
        }
        let app_name = resolve_app_name(cfg.product.as_ref().map(|p| p.name.as_str()), &args.exe);
        let window = ProgressWindow::open_delayed(
            false,
            DEFAULT_PROGRESS_DELAY,
            ui.resolved_update_title(&app_name),
            ui.resolved_updating(&app_name),
            ui.resolved_icon_id(),
        );
        Self {
            inner: Some(ActiveProgress {
                window,
                starting: ui.resolved_starting(&app_name),
                rolled_back: ui.resolved_rolled_back(&app_name),
            }),
        }
    }

    /// Updates the status text to the "Starting" phase while launching the replacement binary.
    pub(crate) fn set_starting(&self) {
        #[cfg(feature = "win-install")]
        if let Some(ref active) = self.inner
            && let Some(ref win) = active.window
        {
            win.set_phase(active.starting.clone(), None);
        }
    }

    /// Updates the status text to report that the previous version was restored after a rollback.
    pub(crate) fn set_rolled_back(&self) {
        #[cfg(feature = "win-install")]
        if let Some(ref active) = self.inner
            && let Some(ref win) = active.window
        {
            win.set_phase(active.rolled_back.clone(), Some(1.0));
        }
    }

    /// Briefly keeps an already-visible rollback message on screen while the restored app reopens.
    pub(crate) fn hold_rollback_notice(&self) {
        #[cfg(feature = "win-install")]
        if let Some(ref active) = self.inner
            && active.window.as_ref().is_some_and(ProgressWindow::was_shown)
        {
            std::thread::sleep(ROLLBACK_NOTICE_HOLD);
        }
    }

    /// Closes the progress window immediately (for example once the new version reports its first
    /// frame), cancelling any pending delayed open without flashing a window.
    pub(crate) fn close(&mut self) {
        #[cfg(feature = "win-install")]
        if let Some(ref mut active) = self.inner {
            active.window.take();
        }
    }
}

/// Like [`super::supervisor::run_if_asked_with`], showing a delayed native Win32 progress window
/// during `--apply-update --relaunch` without adding fields to [`SupervisorConfig`].
///
/// Install-on-quit (without `--relaunch`), `--quiet`, and updates completing within
/// [`DEFAULT_PROGRESS_DELAY`] remain silent.
#[cfg(feature = "win-install")]
pub fn run_if_asked_with_ui(
    make_cfg: impl FnOnce() -> SupervisorConfig,
    ui: InstallUiText,
) {
    run_if_asked_with_ui_and_digest(make_cfg, ui, &ShaDigestProvider);
}

/// Like [`run_if_asked_with_ui`], also forwarding a custom [`DigestProvider`].
#[cfg(feature = "win-install")]
pub fn run_if_asked_with_ui_and_digest(
    make_cfg: impl FnOnce() -> SupervisorConfig,
    ui: InstallUiText,
    digest: &dyn DigestProvider,
) {
    let args_os: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args_os.first().and_then(|a| a.to_str()) != Some("--apply-update") {
        return;
    }
    let Some(args) = parse_windows_apply_argv(&args_os) else {
        std::process::exit(2);
    };
    let quiet = has_quiet_flag(&args_os);
    let mut cfg = make_cfg();
    if let Some(dll) = std::env::var_os(COMPANION_DLL_ENV)
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
    {
        cfg.companion_dll = Some(dll);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(base) = std::env::var_os(super::supervisor::TEST_UNINSTALL_KEY_ENV)
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
    {
        cfg.registry_base = Some(base);
    }
    let progress = UpdateProgress::start(&args, &cfg, Some(&ui), quiet);
    std::process::exit(super::supervisor::run_apply_args_with_progress(
        &args,
        &cfg,
        digest,
        crate::apply::click_epoch_us_from_env(),
        crate::apply::verify_quick_us_from_env(),
        progress,
    ));
}

/// Like [`super::supervisor::run_apply_args`], showing a delayed native Win32 progress window
/// during `--relaunch` updates without adding fields to [`SupervisorConfig`].
#[cfg(feature = "win-install")]
pub fn run_apply_args_with_ui(
    args: &WindowsApplyArgs,
    cfg: &SupervisorConfig,
    ui: &InstallUiText,
) -> i32 {
    run_apply_args_with_ui_and_digest(args, cfg, ui, &ShaDigestProvider)
}

/// Like [`run_apply_args_with_ui`], also forwarding a custom [`DigestProvider`].
#[cfg(feature = "win-install")]
pub fn run_apply_args_with_ui_and_digest(
    args: &WindowsApplyArgs,
    cfg: &SupervisorConfig,
    ui: &InstallUiText,
    digest_provider: &dyn DigestProvider,
) -> i32 {
    let progress = UpdateProgress::start(args, cfg, Some(ui), false);
    super::supervisor::run_apply_args_with_progress(
        args,
        cfg,
        digest_provider,
        crate::apply::click_epoch_us_from_env(),
        crate::apply::verify_quick_us_from_env(),
        progress,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn quiet_flag_is_checked_only_before_double_dash() {
        assert!(has_quiet_flag(&os(&["--apply-update", "--relaunch", "--quiet", "--"])));
        assert!(has_quiet_flag(&os(&["--apply-update", "--quiet"])));
        assert!(!has_quiet_flag(&os(&["--apply-update", "--relaunch", "--", "--quiet"])));
        assert!(!has_quiet_flag(&os(&["--apply-update", "--relaunch"])));
    }

    #[test]
    fn progress_policy_requires_relaunch_opt_in_and_not_quiet() {
        assert!(should_show_progress(true, false, true));
        assert!(!should_show_progress(false, false, true));
        assert!(!should_show_progress(true, true, true));
        assert!(!should_show_progress(true, false, false));
        assert!(!should_show_progress(false, true, false));
    }

    #[cfg(feature = "win-install")]
    #[test]
    fn resolve_app_name_prefers_product_then_exe_stem() {
        assert_eq!(resolve_app_name(Some("Demo App"), "demo.exe"), "Demo App");
        assert_eq!(resolve_app_name(Some("  "), "demo.exe"), "demo");
        assert_eq!(resolve_app_name(None, "Example.exe"), "Example");
        assert_eq!(resolve_app_name(None, ""), "Application");
    }

    #[cfg(feature = "win-install")]
    #[test]
    fn update_progress_respects_relaunch_and_quiet_and_closes_cleanly() {
        let cfg = SupervisorConfig::default();
        let ui = InstallUiText::default();
        let mut args = WindowsApplyArgs {
            exe: "Demo.exe".to_owned(),
            relaunch: false,
            ..WindowsApplyArgs::default()
        };
        assert!(UpdateProgress::start(&args, &cfg, Some(&ui), false).inner.is_none());

        args.relaunch = true;
        assert!(UpdateProgress::start(&args, &cfg, None, false).inner.is_none());
        assert!(UpdateProgress::start(&args, &cfg, Some(&ui), true).inner.is_none());

        let mut active = UpdateProgress::start(&args, &cfg, Some(&ui), false);
        assert!(active.inner.is_some());
        active.set_starting();
        active.set_rolled_back();
        active.hold_rollback_notice();
        active.close();
        assert!(active.inner.as_ref().unwrap().window.is_none());
    }
}
