//! Windows self-extracting `RNWINSETUP_V1` overlay installer, `--install-windows`, `--uninstall`,
//! and detached `%TEMP%` `--uninstall-cleanup` entrypoint.
//!
//! Invoked early in `main` via [`run_if_asked_with_product`] or [`crate::apply::run_if_asked_with`]
//! before GUI or application storage initialization.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs::{self, File};
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::location::InstallLocation;
use super::ops::{self, InstallTargets};
use super::overlay::{self, OverlayInfo};
use super::product::ProductSpec;
use super::ui::{self, InstallUiText, ProgressWindow};
use super::uninstall::{
    BeforeRemoveHook, run_uninstall_cleanup, run_uninstall_with_hook, validate_plain_filename,
};
use super::{folders, receipt};

/// Capability marker embedded in Windows binaries compiled with `win-install` so `rune bundle`
/// (`win-setup`) can verify the executable understands `--install-windows`, `--uninstall`, and
/// `RNWINSETUP_V1` overlays.
#[used]
pub static WIN_INSTALL_MARKER: [u8; 16] = *b"RNWININSTALL_V1\0";

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const REPARSE_ATTR: u32 = 0x0400;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Parsed `--install-windows` (or double-clicked `setup.exe` overlay) options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallCliOptions {
    pub root: Option<PathBuf>,
    pub payload: Option<PathBuf>,
    pub desktop_shortcut: bool,
    pub no_launch: bool,
    pub quiet: bool,
}

/// Parsed `--uninstall` options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallCliOptions {
    pub root: Option<PathBuf>,
    pub quiet: bool,
    pub purge: bool,
}

/// Parsed internal `--uninstall-cleanup` helper options.
///
/// Any `--purge` data directory is always derived from the host `data_dir` callback and never
/// accepted from CLI arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallCleanupOptions {
    pub wait_pid: u32,
    pub root: PathBuf,
    pub purge: bool,
}

/// Default time limit for a host [`BeforeRemoveFn`] callback before uninstall proceeds anyway.
pub const DEFAULT_BEFORE_REMOVE_TIMEOUT: Duration = Duration::from_secs(15);

/// Context passed to a host [`BeforeRemoveFn`] callback during a verified Windows uninstall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UninstallContext<'a> {
    /// Validated install root about to be removed.
    pub root: &'a Path,
    /// `true` when `--purge` was passed (remove the app and its user data).
    pub purge: bool,
    /// `true` when `--quiet` was passed.
    pub quiet: bool,
}

/// Optional host cleanup callback invoked once during a verified Windows uninstall, after
/// ownership is verified and running copies under `root` have exited, and before Rune removes
/// shortcuts, registry entries, or files.
///
/// When `--uninstall` runs from inside the install folder (including from Apps & features), this
/// callback executes inside the detached helper copy staged in a private `%TEMP%` directory, once,
/// with no window and no app running. Errors, panics, and timeouts are logged and ignored so a
/// failing cleanup hook can never prevent uninstalling the app.
pub type BeforeRemoveFn =
    std::sync::Arc<dyn Fn(&UninstallContext<'_>) -> Result<(), String> + Send + Sync>;

/// Optional UI strings and host lifecycle hooks for [`run_if_asked_with_options`].
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct WinInstallHostOptions {
    /// Strings and icon resource ID for the interactive Win32 progress window and error dialog.
    pub ui_text: InstallUiText,
    /// Optional cleanup callback invoked once before removing a verified installation.
    pub before_remove: Option<BeforeRemoveFn>,
    /// Optional timeout for [`Self::before_remove`] (defaults to
    /// [`DEFAULT_BEFORE_REMOVE_TIMEOUT`]).
    pub before_remove_timeout: Option<Duration>,
}

impl WinInstallHostOptions {
    /// Creates default options with default UI text and no host callbacks.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets custom UI text and icon resource ID for interactive install/uninstall dialogs.
    pub fn with_ui_text(mut self, ui_text: InstallUiText) -> Self {
        self.ui_text = ui_text;
        self
    }

    /// Registers a callback run once before removing a verified installation.
    pub fn with_before_remove(mut self, callback: BeforeRemoveFn) -> Self {
        self.before_remove = Some(callback);
        self
    }

    /// Overrides the timeout applied to [`Self::before_remove`] (default: 15 seconds).
    pub fn with_before_remove_timeout(mut self, timeout: Duration) -> Self {
        self.before_remove_timeout = Some(timeout);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedAction {
    Install(InstallCliOptions),
    Uninstall(UninstallCliOptions),
    UninstallCleanup {
        opts: UninstallCleanupOptions,
        quiet: bool,
    },
    /// No explicit mode flag, but all flags are valid setup options (e.g. double-clicked
    /// `setup.exe` with no args, or `setup.exe --quiet --no-launch --root <dir>`). Intercepts
    /// ONLY when `current_exe` carries an `RNWINSETUP_V1` overlay.
    MaybeOverlay(InstallCliOptions),
    None,
}

struct StageCleanupGuard(Option<PathBuf>);

impl Drop for StageCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref dir) = self.0 {
            fs::remove_dir_all(dir).ok();
        }
    }
}

/// Intercepts Windows installer/uninstaller invocations early in `main`:
/// - Attached `RNWINSETUP_V1` PE overlay (double-clicked `setup.exe`, with or without setup flags)
/// - `--install-windows [--root <dir>] [--payload <archive>] [--desktop-shortcut] [--no-launch] [--quiet]`
/// - `--uninstall [--root <dir>] [--quiet] [--purge]`
/// - `--uninstall-cleanup --wait <pid> --root <dir> [--purge]`
///
/// Returns immediately on normal app launches without calling `make_product` or `data_dir`.
pub fn run_if_asked_with_product(
    make_product: impl FnOnce() -> Option<ProductSpec>,
    data_dir: impl FnOnce() -> Option<PathBuf>,
) {
    run_if_asked_with_ui(make_product, data_dir, InstallUiText::default());
}

/// Like [`run_if_asked_with_product`], with host-supplied strings and icon resource ID for the
/// interactive Win32 progress window and error dialog. `--quiet` suppresses all UI and keeps the
/// exit code.
pub fn run_if_asked_with_ui(
    make_product: impl FnOnce() -> Option<ProductSpec>,
    data_dir: impl FnOnce() -> Option<PathBuf>,
    ui_text: InstallUiText,
) {
    run_if_asked_with_options(
        make_product,
        data_dir,
        WinInstallHostOptions::new().with_ui_text(ui_text),
    );
}

/// Like [`run_if_asked_with_ui`], also accepting optional host hooks such as
/// [`WinInstallHostOptions::with_before_remove`] for cleaning up app-owned files or registry
/// entries during `--uninstall`.
///
/// Call this before `apply::run_if_asked_with` in `main` when combining `win-install` hooks with
/// `--apply-update`; `--apply-update` is ignored here and never triggers `before_remove`.
pub fn run_if_asked_with_options(
    make_product: impl FnOnce() -> Option<ProductSpec>,
    data_dir: impl FnOnce() -> Option<PathBuf>,
    options: WinInstallHostOptions,
) {
    let ui_text = options.ui_text;
    let before_remove = options.before_remove.as_ref().map(|cb| BeforeRemoveHook {
        callback: cb,
        timeout: options
            .before_remove_timeout
            .unwrap_or(DEFAULT_BEFORE_REMOVE_TIMEOUT),
    });
    // Keep `WIN_INSTALL_MARKER` live in the final PE image across LTO/linker GC.
    let _ = std::hint::black_box(&WIN_INSTALL_MARKER);

    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let action = match parse_action(&args) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(2);
        }
    };

    match action {
        ParsedAction::None => {}
        ParsedAction::MaybeOverlay(opts) => {
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            let overlay = match overlay::peek_overlay_from_path(&exe) {
                Ok(Some(info)) => info,
                Ok(None) => return,
                Err(msg) => exit_err(opts.quiet, true, &ui_text.resolved_error_title("Application"), &msg),
            };
            let app_name = overlay.meta.name.clone();
            let err_title = ui_text.resolved_error_title(&app_name);
            let progress = ProgressWindow::open(
                opts.quiet,
                ui_text.resolved_title(&app_name),
                ui_text.resolved_verifying(&app_name),
                ui_text.resolved_icon_id(),
            );
            if let Err(msg) = overlay::verify_overlay_payload_at_path(&exe, &overlay) {
                drop(progress);
                exit_err(opts.quiet, true, &err_title, &msg);
            }
            let targets = match active_targets() {
                Ok(t) => t,
                Err(msg) => {
                    drop(progress);
                    exit_err(opts.quiet, true, &err_title, &msg);
                }
            };
            let host_spec = make_product();
            let res = run_install_with_overlay(
                &exe,
                Some(overlay),
                host_spec,
                &opts,
                &targets,
                progress.as_ref(),
                &ui_text,
            );
            drop(progress);
            match res {
                Ok(()) => std::process::exit(0),
                Err(msg) => exit_err(opts.quiet, true, &err_title, &msg),
            }
        }
        ParsedAction::Install(opts) => {
            let fallback_title = ui_text.resolved_error_title("Application");
            let Ok(exe) = std::env::current_exe() else {
                exit_err(opts.quiet, true, &fallback_title, "could not locate current executable");
            };
            let overlay = match overlay::peek_overlay_from_path(&exe) {
                Ok(info) => info,
                Err(msg) => exit_err(opts.quiet, true, &fallback_title, &msg),
            };
            let host_spec = make_product();
            let app_name = overlay
                .as_ref()
                .map(|o| o.meta.name.as_str())
                .or_else(|| host_spec.as_ref().map(|s| s.name.as_str()))
                .filter(|n| !n.is_empty())
                .unwrap_or("Application")
                .to_owned();
            let err_title = ui_text.resolved_error_title(&app_name);
            let progress = ProgressWindow::open(
                opts.quiet,
                ui_text.resolved_title(&app_name),
                ui_text.resolved_verifying(&app_name),
                ui_text.resolved_icon_id(),
            );
            if let Some(ref info) = overlay
                && let Err(msg) = overlay::verify_overlay_payload_at_path(&exe, info)
            {
                drop(progress);
                exit_err(opts.quiet, true, &err_title, &msg);
            }
            let targets = match active_targets() {
                Ok(t) => t,
                Err(msg) => {
                    drop(progress);
                    exit_err(opts.quiet, true, &err_title, &msg);
                }
            };
            let res = run_install_with_overlay(
                &exe,
                overlay,
                host_spec,
                &opts,
                &targets,
                progress.as_ref(),
                &ui_text,
            );
            drop(progress);
            match res {
                Ok(()) => std::process::exit(0),
                Err(msg) => exit_err(opts.quiet, true, &err_title, &msg),
            }
        }
        ParsedAction::Uninstall(opts) => {
            let host_spec = make_product();
            let app_name = host_spec
                .as_ref()
                .map(|s| s.name.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("Application")
                .to_owned();
            let err_title = ui_text.resolved_error_title(&app_name);
            let targets = match active_targets() {
                Ok(t) => t,
                Err(msg) => exit_err(opts.quiet, true, &err_title, &msg),
            };
            let progress = ProgressWindow::open(
                opts.quiet,
                ui_text.resolved_title(&app_name),
                ui_text.resolved_uninstalling(&app_name),
                ui_text.resolved_icon_id(),
            );
            let user_data = if opts.purge { data_dir() } else { None };
            let res = run_uninstall_with_hook(
                host_spec,
                user_data.as_deref(),
                &opts,
                &targets,
                before_remove,
            );
            drop(progress);
            match res {
                Ok(()) => std::process::exit(0),
                Err(msg) => exit_err(opts.quiet, true, &err_title, &msg),
            }
        }
        ParsedAction::UninstallCleanup { opts, quiet } => {
            let targets = match active_targets() {
                Ok(t) => t,
                Err(msg) => exit_err(false, false, "", &msg),
            };
            let host_spec = make_product();
            let user_data = if opts.purge { data_dir() } else { None };
            match run_uninstall_cleanup(
                host_spec,
                user_data.as_deref(),
                &opts,
                quiet,
                &targets,
                before_remove,
            ) {
                Ok(()) => std::process::exit(0),
                Err(msg) => exit_err(false, false, "", &msg),
            }
        }
    }
}

fn exit_err(quiet: bool, show_dialog: bool, title: &str, msg: &str) -> ! {
    if !quiet {
        eprintln!("error: {msg}");
        if show_dialog {
            ui::show_error_dialog(title, msg);
        }
    }
    std::process::exit(1);
}

fn active_targets() -> Result<InstallTargets, String> {
    #[cfg(any(test, feature = "test-hooks"))]
    {
        InstallTargets::from_env_or_system()
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        Ok(InstallTargets::system())
    }
}

fn parse_action(args: &[OsString]) -> Result<ParsedAction, String> {
    let Some(first) = args.first() else {
        return Ok(ParsedAction::MaybeOverlay(InstallCliOptions::default()));
    };
    match first.to_str() {
        Some("--install-windows") => Ok(ParsedAction::Install(parse_install_opts(&args[1..])?)),
        Some("--uninstall") => Ok(ParsedAction::Uninstall(parse_uninstall_opts(&args[1..])?)),
        Some("--uninstall-cleanup") => {
            let (opts, quiet) = parse_uninstall_cleanup_opts(&args[1..])?;
            Ok(ParsedAction::UninstallCleanup { opts, quiet })
        }
        Some("--root" | "--payload" | "--desktop-shortcut" | "--no-launch" | "--quiet") => {
            match parse_install_opts(args) {
                Ok(opts) => Ok(ParsedAction::MaybeOverlay(opts)),
                Err(_) => Ok(ParsedAction::None),
            }
        }
        _ => Ok(ParsedAction::None),
    }
}

fn parse_install_opts(args: &[OsString]) -> Result<InstallCliOptions, String> {
    let mut opts = InstallCliOptions::default();
    let mut it = args.iter();
    while let Some(raw) = it.next() {
        match raw.to_str() {
            Some("--root") => {
                let val = it.next().ok_or("--root requires a directory path")?;
                opts.root = Some(PathBuf::from(val));
            }
            Some("--payload") => {
                let val = it.next().ok_or("--payload requires an archive path")?;
                opts.payload = Some(PathBuf::from(val));
            }
            Some("--desktop-shortcut") => opts.desktop_shortcut = true,
            Some("--no-launch") => opts.no_launch = true,
            Some("--quiet") => opts.quiet = true,
            _ => {
                return Err(format!(
                    "unknown --install-windows argument {:?}",
                    raw.to_string_lossy()
                ));
            }
        }
    }
    Ok(opts)
}

fn parse_uninstall_opts(args: &[OsString]) -> Result<UninstallCliOptions, String> {
    let mut opts = UninstallCliOptions::default();
    let mut it = args.iter();
    while let Some(raw) = it.next() {
        match raw.to_str() {
            Some("--root") => {
                let val = it.next().ok_or("--root requires a directory path")?;
                opts.root = Some(PathBuf::from(val));
            }
            Some("--quiet") => opts.quiet = true,
            Some("--purge") => opts.purge = true,
            _ => {
                return Err(format!(
                    "unknown --uninstall argument {:?}",
                    raw.to_string_lossy()
                ));
            }
        }
    }
    Ok(opts)
}

fn parse_uninstall_cleanup_opts(
    args: &[OsString],
) -> Result<(UninstallCleanupOptions, bool), String> {
    let mut opts = UninstallCleanupOptions::default();
    let mut quiet = false;
    let mut it = args.iter();
    while let Some(raw) = it.next() {
        match raw.to_str() {
            Some("--wait") => {
                let val = it
                    .next()
                    .and_then(|s| s.to_str())
                    .ok_or("--wait requires a PID")?;
                opts.wait_pid = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --wait PID {val:?}"))?;
            }
            Some("--root") => {
                let val = it.next().ok_or("--root requires a directory path")?;
                opts.root = PathBuf::from(val);
            }
            Some("--purge") => opts.purge = true,
            Some("--quiet") => quiet = true,
            _ => {
                return Err(format!(
                    "unknown --uninstall-cleanup argument {:?}",
                    raw.to_string_lossy()
                ));
            }
        }
    }
    if opts.root.as_os_str().is_empty() {
        return Err("--uninstall-cleanup requires --root <dir>".to_owned());
    }
    Ok((opts, quiet))
}

/// Executes a per-user Windows install from an attached `RNWINSETUP_V1` overlay or `--payload`
/// archive into a validated destination directory.
pub(crate) fn run_install_with_overlay(
    self_exe: &Path,
    overlay_info: Option<OverlayInfo>,
    host_spec: Option<ProductSpec>,
    opts: &InstallCliOptions,
    targets: &InstallTargets,
    progress: Option<&ProgressWindow>,
    ui_text: &InstallUiText,
) -> Result<(), String> {
    let spec = match (&overlay_info, host_spec) {
        (Some(info), Some(base)) => info.meta.merge_onto(&base),
        (Some(info), None) => info.meta.to_product(),
        (None, Some(base)) => base,
        (None, None) => {
            return Err("no SetupMeta overlay or host ProductSpec available for install".to_owned());
        }
    };
    validate_plain_filename("exe", &spec.exe)?;
    if let Some(ref dll) = spec.companion_dll {
        validate_plain_filename("companion_dll", dll)?;
    }
    if spec.app_id.is_empty() {
        return Err("ProductSpec must specify non-empty app_id".to_owned());
    }
    if opts.payload.is_none() && overlay_info.is_none() {
        return Err("no --payload archive or attached RNWINSETUP_V1 overlay found".to_owned());
    }

    let location =
        InstallLocation::resolve_under(&targets.uninstall_key, &spec, opts.root.as_deref())?;
    let root = location.root().to_path_buf();
    let parent = root
        .parent()
        .ok_or_else(|| format!("install folder {} has no parent", root.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;

    location.revalidate_under(&targets.uninstall_key, &spec)?;
    if let Some(p) = progress {
        p.set_phase(ui_text.resolved_closing(&spec.name), Some(0.15));
    }
    if !location.close_running(Duration::from_secs(10), true) {
        return Err(format!(
            "running {} processes under {} did not exit",
            spec.name,
            root.display()
        ));
    }

    let folder_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| spec.folder.clone());
    let pid = std::process::id();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_root = parent.join(format!(".{folder_name}.install-staging-{pid}-{seq}"));
    let mut stage_guard = StageCleanupGuard(Some(stage_root.clone()));
    fs::create_dir(&stage_root)
        .map_err(|e| format!("creating staging dir {}: {e}", stage_root.display()))?;

    if let Some(p) = progress {
        p.set_phase(ui_text.resolved_extracting(&spec.name), None);
    }
    if let Some(ref payload_path) = opts.payload {
        overlay::extract_archive(payload_path, &stage_root)?;
    } else if let Some(ref info) = overlay_info {
        let mut exe_file =
            File::open(self_exe).map_err(|e| format!("opening {}: {e}", self_exe.display()))?;
        overlay::extract_overlay_payload(&mut exe_file, info, &stage_root)?;
    }

    let bundle_dir = locate_extracted_bundle(&stage_root, &spec.exe)?;
    verify_regular_file(&bundle_dir.join(&spec.exe))?;
    if let Some(ref dll) = spec.companion_dll {
        let dll_path = bundle_dir.join(dll);
        if fs::symlink_metadata(&dll_path).is_ok() {
            verify_regular_file(&dll_path)?;
        }
    }

    // Re-validate destination safety and channel ownership immediately before swapping.
    location.revalidate_under(&targets.uninstall_key, &spec)?;
    if let Some(p) = progress {
        p.set_phase(ui_text.resolved_installing(&spec.name), Some(0.8));
    }
    let old_dir = parent.join(format!(".{folder_name}.install-old-{pid}-{seq}"));
    swap_staged_into_root(&root, &bundle_dir, &old_dir, &spec.exe)?;
    if bundle_dir == stage_root {
        stage_guard.0 = None;
    }

    receipt::write_receipt(&spec, &root)?;
    ops::register_in(targets, &spec, &root, opts.desktop_shortcut)?;

    if !opts.no_launch {
        let installed_exe = root.join(&spec.exe);
        let launch_cwd = folders::profile().unwrap_or_else(|| root.clone());
        Command::new(&installed_exe)
            .current_dir(&launch_cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("launching {}: {e}", installed_exe.display()))?;
    }
    Ok(())
}

fn locate_extracted_bundle(stage_root: &Path, exe_name: &str) -> Result<PathBuf, String> {
    if stage_root.join(exe_name).is_file() {
        return Ok(stage_root.to_path_buf());
    }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(stage_root)
        .map_err(|e| format!("reading staging dir {}: {e}", stage_root.display()))?
        .flatten()
    {
        if entry.file_type().is_ok_and(|ft| !ft.is_symlink() && ft.is_dir()) {
            subdirs.push(entry.path());
        }
    }
    if subdirs.len() == 1 && subdirs[0].join(exe_name).is_file() {
        return Ok(subdirs.remove(0));
    }
    Err(format!(
        "installer payload does not contain {exe_name} in {}",
        stage_root.display()
    ))
}

fn verify_regular_file(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("inspecting {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || meta.file_attributes() & REPARSE_ATTR != 0 || !meta.is_file()
    {
        return Err(format!("{} is not a regular file", path.display()));
    }
    Ok(())
}

fn swap_staged_into_root(
    root: &Path,
    bundle_dir: &Path,
    old_dir: &Path,
    exe_name: &str,
) -> Result<(), String> {
    #[cfg(feature = "local-tx")]
    let _lock = crate::tx::InstallLock::acquire(root, true)
        .map_err(|e| format!("acquiring install lock for {}: {e}", root.display()))?;

    if !root.exists() {
        return fs::rename(bundle_dir, root).map_err(|e| {
            format!(
                "moving staged bundle {} into {}: {e}",
                bundle_dir.display(),
                root.display()
            )
        });
    }

    #[cfg(feature = "in-app")]
    {
        crate::windows::plain::publish(root, bundle_dir, old_dir)
            .map_err(|(e, _)| format!("publishing bundle into {}: {e}", root.display()))?;
        crate::windows::plain::retire_retrying(old_dir, Some(exe_name)).ok();
        Ok(())
    }
    #[cfg(all(feature = "local-tx", not(feature = "in-app")))]
    {
        let _ = (old_dir, exe_name);
        let handle = crate::tx::windows::swap(root, bundle_dir)
            .map_err(|e| format!("swapping bundle into {}: {e}", root.display()))?;
        crate::tx::windows::commit(&handle).ok();
        Ok(())
    }
    #[cfg(not(feature = "local-tx"))]
    {
        let _ = exe_name;
        fs::rename(root, old_dir)
            .map_err(|e| format!("moving existing {} aside: {e}", root.display()))?;
        if let Err(e) = fs::rename(bundle_dir, root) {
            fs::rename(old_dir, root).ok();
            return Err(format!("placing new bundle into {}: {e}", root.display()));
        }
        ops::remove_dir(old_dir);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_uninstall_cleanup_accepts_quiet_and_purge() {
        let args: Vec<OsString> = [
            "--uninstall-cleanup",
            "--wait",
            "42",
            "--root",
            r"C:\Apps\Demo",
            "--purge",
            "--quiet",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            parse_action(&args).unwrap(),
            ParsedAction::UninstallCleanup {
                opts: UninstallCleanupOptions {
                    wait_pid: 42,
                    root: PathBuf::from(r"C:\Apps\Demo"),
                    purge: true,
                },
                quiet: true,
            }
        );
    }
}
