//! Windows self-extracting `RNWINSETUP_V1` overlay installer, `--install-windows`, `--uninstall`,
//! and detached `%TEMP%` `--uninstall-cleanup` entrypoint.
//!
//! Invoked early in `main` via [`run_if_asked_with_product`] or [`crate::apply::run_if_asked_with`]
//! before GUI or application storage initialization.

use std::ffi::OsString;
use std::fs::{self, File};
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::core::HRESULT;

use super::location::{InstallLocation, checked_path, checked_path_for};
use super::ops::{self, InstallTargets};
use super::overlay::{self, OverlayInfo};
use super::product::ProductSpec;
use super::scheme::same_path;
use super::{folders, process, ready, receipt, registry};

/// Capability marker embedded in Windows binaries compiled with `win-install` so `rune bundle`
/// (`win-setup`) can verify the executable understands `--install-windows`, `--uninstall`, and
/// `RNWINSETUP_V1` overlays.
#[used]
pub static WIN_INSTALL_MARKER: [u8; 16] = *b"RNWININSTALL_V1\0";

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallCleanupOptions {
    pub wait_pid: u32,
    pub root: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub purge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedAction {
    Install(InstallCliOptions),
    Uninstall(UninstallCliOptions),
    UninstallCleanup(UninstallCleanupOptions),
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
/// - `--uninstall-cleanup --wait <pid> --root <dir> [--purge --data-dir <dir>]`
///
/// Returns immediately on normal app launches without calling `make_product` or `data_dir`.
pub fn run_if_asked_with_product(
    make_product: impl FnOnce() -> Option<ProductSpec>,
    data_dir: impl FnOnce() -> Option<PathBuf>,
) {
    // Keep `WIN_INSTALL_MARKER` live in the final PE image across LTO/linker GC.
    drop(std::hint::black_box(&WIN_INSTALL_MARKER));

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
            let overlay = match overlay::read_overlay_from_path(&exe) {
                Ok(Some(info)) => info,
                Ok(None) => return,
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            };
            let host_spec = make_product();
            let targets = match active_targets() {
                Ok(t) => t,
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            };
            match run_install_with_overlay(&exe, Some(overlay), host_spec, &opts, &targets) {
                Ok(()) => std::process::exit(0),
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            }
        }
        ParsedAction::Install(opts) => {
            let Ok(exe) = std::env::current_exe() else {
                if !opts.quiet {
                    eprintln!("error: could not locate current executable");
                }
                std::process::exit(1);
            };
            let overlay = match overlay::read_overlay_from_path(&exe) {
                Ok(info) => info,
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            };
            let host_spec = make_product();
            let targets = match active_targets() {
                Ok(t) => t,
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            };
            match run_install_with_overlay(&exe, overlay, host_spec, &opts, &targets) {
                Ok(()) => std::process::exit(0),
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            }
        }
        ParsedAction::Uninstall(opts) => {
            let host_spec = make_product();
            let user_data = if opts.purge { data_dir() } else { None };
            let targets = match active_targets() {
                Ok(t) => t,
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            };
            match run_uninstall(host_spec, user_data.as_deref(), &opts, &targets) {
                Ok(()) => std::process::exit(0),
                Err(msg) => {
                    if !opts.quiet {
                        eprintln!("error: {msg}");
                    }
                    std::process::exit(1);
                }
            }
        }
        ParsedAction::UninstallCleanup(opts) => match run_uninstall_cleanup(&opts) {
            Ok(()) => std::process::exit(0),
            Err(msg) => {
                eprintln!("error: {msg}");
                std::process::exit(1);
            }
        },
    }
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
        Some("--uninstall-cleanup") => Ok(ParsedAction::UninstallCleanup(
            parse_uninstall_cleanup_opts(&args[1..])?,
        )),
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

fn parse_uninstall_cleanup_opts(args: &[OsString]) -> Result<UninstallCleanupOptions, String> {
    let mut opts = UninstallCleanupOptions::default();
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
            Some("--data-dir") => {
                let val = it.next().ok_or("--data-dir requires a directory path")?;
                opts.data_dir = Some(PathBuf::from(val));
            }
            Some("--purge") => opts.purge = true,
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
    Ok(opts)
}

/// Executes a per-user Windows install from an attached `RNWINSETUP_V1` overlay or `--payload`
/// archive into a validated destination directory.
pub(crate) fn run_install_with_overlay(
    self_exe: &Path,
    overlay_info: Option<OverlayInfo>,
    host_spec: Option<ProductSpec>,
    opts: &InstallCliOptions,
    targets: &InstallTargets,
) -> Result<(), String> {
    let spec = match (&overlay_info, host_spec) {
        (Some(info), Some(base)) => info.meta.merge_onto(&base),
        (Some(info), None) => info.meta.to_product(),
        (None, Some(base)) => base,
        (None, None) => {
            return Err("no SetupMeta overlay or host ProductSpec available for install".to_owned());
        }
    };
    if spec.exe.is_empty() || spec.app_id.is_empty() {
        return Err("ProductSpec must specify non-empty exe and app_id".to_owned());
    }
    if opts.payload.is_none() && overlay_info.is_none() {
        return Err("no --payload archive or attached RNWINSETUP_V1 overlay found".to_owned());
    }

    let location = InstallLocation::resolve_under(&targets.uninstall_key, &spec, opts.root.as_deref())?;
    let root = location.root().to_path_buf();
    let parent = root
        .parent()
        .ok_or_else(|| format!("install folder {} has no parent", root.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;

    location.revalidate_under(&targets.uninstall_key, &spec)?;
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
    fs::create_dir_all(&stage_root)
        .map_err(|e| format!("creating staging dir {}: {e}", stage_root.display()))?;

    if let Some(ref payload_path) = opts.payload {
        overlay::extract_archive(payload_path, &stage_root)?;
    } else if let Some(ref info) = overlay_info {
        let mut exe_file =
            File::open(self_exe).map_err(|e| format!("opening {}: {e}", self_exe.display()))?;
        overlay::extract_overlay_payload(&mut exe_file, info, &stage_root)?;
    }

    let bundle_dir = locate_extracted_bundle(&stage_root, &spec.exe)?;
    let staged_exe = bundle_dir.join(&spec.exe);
    verify_regular_file(&staged_exe)?;

    let old_dir = parent.join(format!(".{folder_name}.install-old-{pid}-{seq}"));
    swap_staged_into_root(&root, &bundle_dir, &old_dir, &spec.exe)?;
    if bundle_dir == stage_root {
        stage_guard.0 = None;
    }

    receipt::write_receipt(&spec, &root)?;
    ops::register_in(targets, &spec, &root, opts.desktop_shortcut)?;

    if !opts.no_launch {
        let installed_exe = root.join(&spec.exe);
        let launch_cwd = folders::profile().unwrap_or_else(std::env::temp_dir);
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

/// Executes `--uninstall [--root <dir>] [--quiet] [--purge]`.
pub(crate) fn run_uninstall(
    host_spec: Option<ProductSpec>,
    data_dir: Option<&Path>,
    opts: &UninstallCliOptions,
    targets: &InstallTargets,
) -> Result<(), String> {
    let self_exe =
        std::env::current_exe().map_err(|e| format!("locating current executable: {e}"))?;
    let self_exe_name = self_exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let raw_root = opts
        .root
        .clone()
        .or_else(|| {
            host_spec
                .as_ref()
                .and_then(|s| registry::entry_root_under(&targets.uninstall_key, &s.app_id))
        })
        .or_else(|| self_exe.parent().map(Path::to_path_buf))
        .ok_or_else(|| "cannot determine install root for --uninstall".to_owned())?;

    let spec = match host_spec {
        Some(s) => s,
        None => registry::find_product_by_root_under(
            &targets.uninstall_key,
            &raw_root,
            &self_exe_name,
            None,
            "",
        )
        .ok_or_else(|| {
            format!(
                "no registered install or ProductSpec found for {}",
                raw_root.display()
            )
        })?,
    };

    let safe_root = checked_path_for(&spec, &raw_root)?;
    let owned = receipt::has_receipt(&spec, &safe_root)
        || registry::entry_at_under(&targets.uninstall_key, &spec, &safe_root);
    if !owned {
        return Err(format!(
            "refusing to uninstall {}: missing matching install.json receipt and Uninstall entry",
            safe_root.display()
        ));
    }

    if !process::close_running(&safe_root, Duration::from_secs(10)) {
        return Err(format!(
            "running {} processes under {} did not exit",
            spec.name,
            safe_root.display()
        ));
    }

    let _ = ops::unregister_in(targets, &spec, &safe_root);
    sweep_install_siblings(&safe_root);

    let safe_purge_dir = if opts.purge {
        match data_dir {
            Some(dir) => {
                let checked = checked_path(dir)?;
                if is_inside(&safe_root, &checked) || is_inside(&checked, &safe_root) {
                    return Err(format!(
                        "refusing to purge data dir {} overlapping install root",
                        checked.display()
                    ));
                }
                Some(checked)
            }
            None => None,
        }
    } else {
        None
    };

    let canon_self = canonical_plain(&self_exe);
    if is_inside(&self_exe, &safe_root) || is_inside(&canon_self, &safe_root) {
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let helper_exe = temp_dir.join(format!("rune-uninstall-{pid}.exe"));
        fs::copy(&self_exe, &helper_exe).map_err(|e| {
            format!(
                "copying uninstaller to {}: {e}",
                helper_exe.display()
            )
        })?;
        if let Some(ref dll_name) = spec.companion_dll {
            let src_dll = safe_root.join(dll_name);
            if src_dll.is_file() {
                let helper_dll = helper_exe.with_extension("dll");
                fs::copy(&src_dll, &helper_dll).map_err(|e| {
                    format!(
                        "copying companion library to {}: {e}",
                        helper_dll.display()
                    )
                })?;
            }
        }
        let mut cmd = Command::new(&helper_exe);
        cmd.arg("--uninstall-cleanup")
            .arg("--wait")
            .arg(pid.to_string())
            .arg("--root")
            .arg(&safe_root);
        if let Some(ref purge_dir) = safe_purge_dir {
            cmd.arg("--purge").arg("--data-dir").arg(purge_dir);
        }
        cmd.current_dir(&temp_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("spawning uninstall cleanup helper: {e}"))?;
        return Ok(());
    }

    if !ops::remove_dir(&safe_root) {
        return Err(format!("could not remove {}", safe_root.display()));
    }
    if let Some(ref purge_dir) = safe_purge_dir
        && !ops::remove_dir(purge_dir)
    {
        return Err(format!("could not purge {}", purge_dir.display()));
    }
    Ok(())
}

fn run_uninstall_cleanup(opts: &UninstallCleanupOptions) -> Result<(), String> {
    if opts.wait_pid != 0 {
        let _ = wait_pid_exit(opts.wait_pid, 30_000);
    }
    let safe_root = checked_path(&opts.root)?;
    let _ = process::close_running(&safe_root, Duration::from_secs(5));
    sweep_install_siblings(&safe_root);
    if !ops::remove_dir(&safe_root) {
        return Err(format!("cleanup could not remove {}", safe_root.display()));
    }
    sweep_install_siblings(&safe_root);
    if opts.purge
        && let Some(ref data_dir) = opts.data_dir
    {
        let safe_data = checked_path(data_dir)?;
        if !ops::remove_dir(&safe_data) {
            return Err(format!("cleanup could not purge {}", safe_data.display()));
        }
    }
    sweep_dead_temp_uninstallers();
    Ok(())
}

fn sweep_install_siblings(root: &Path) {
    let Some(parent) = root.parent() else {
        return;
    };
    let Some(folder) = root.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    if folder.is_empty() {
        return;
    }
    let exact = [
        format!(".{folder}-updates"),
        format!(".{folder}.staged"),
        format!(".{folder}.stage-receipt.json"),
        format!(".{folder}.stage.lock"),
        format!(".{folder}.install.lock"),
    ];
    let prefixes = [
        format!(".{folder}.ready-"),
        format!(".{folder}.staging-"),
        format!(".{folder}.old-"),
        format!(".{folder}.failed-"),
        format!(".{folder}.install-staging-"),
        format!(".{folder}.install-old-"),
    ];
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let matched = exact.iter().any(|e| name.eq_ignore_ascii_case(e))
            || prefixes
                .iter()
                .any(|p| ready::strip_prefix_ci(&name, p).is_some());
        if !matched {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() || meta.file_attributes() & REPARSE_ATTR != 0 {
                continue;
            }
            if meta.is_dir() {
                let _ = ops::remove_dir(&path);
            } else {
                fs::remove_file(&path).ok();
            }
        }
    }
}

fn sweep_dead_temp_uninstallers() {
    let temp = std::env::temp_dir();
    let self_pid = std::process::id();
    let Ok(entries) = fs::read_dir(&temp) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = ready::strip_prefix_ci(&name, "rune-uninstall-") else {
            continue;
        };
        let pid_str = rest
            .strip_suffix(".exe")
            .or_else(|| rest.strip_suffix(".EXE"))
            .or_else(|| rest.strip_suffix(".dll"))
            .or_else(|| rest.strip_suffix(".DLL"));
        if let Some(pid) = pid_str.and_then(|s| s.parse::<u32>().ok())
            && pid != self_pid
            && ready::process_gone(pid)
        {
            fs::remove_file(entry.path()).ok();
        }
    }
}

fn canonical_plain(path: &Path) -> PathBuf {
    let Ok(full) = fs::canonicalize(path) else {
        return path.to_path_buf();
    };
    let Some(text) = full.to_str() else {
        return full;
    };
    match text.strip_prefix(r"\\?\UNC\") {
        Some(unc) => PathBuf::from(format!(r"\\{unc}")),
        None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)),
    }
}

fn is_inside(path: &Path, base: &Path) -> bool {
    path.ancestors().any(|parent| same_path(parent, base))
}

#[allow(unsafe_code)]
fn wait_pid_exit(pid: u32, timeout_ms: u32) -> bool {
    if pid == 0 {
        return true;
    }
    // SAFETY: queries process exit via `PROCESS_SYNCHRONIZE` and closes the owned handle once.
    match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(handle) => {
            // SAFETY: `handle` is an owned live handle closed immediately after waiting.
            let done = unsafe { WaitForSingleObject(handle, timeout_ms) == WAIT_OBJECT_0 };
            // SAFETY: closes the owned handle once.
            unsafe { CloseHandle(handle) }.ok();
            done
        }
        Err(e) => e.code() == HRESULT::from_win32(ERROR_INVALID_PARAMETER.0),
    }
}