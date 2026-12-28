//! Hardened per-user Windows `--uninstall` and detached `%TEMP%` `--uninstall-cleanup`
//! execution with strict ownership verification, cross-channel isolation, host-derived `--purge`
//! data-directory validation, and deferred unregistration so copy/spawn failures never leave an
//! installation half-unregistered.

use std::fs;
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0,
};
use rune_win32::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

use super::cli::{UninstallCleanupOptions, UninstallCliOptions};
use super::hooks::{self, InstallHooks};
use super::location::{checked_path, checked_path_for};
use super::ops::{self, InstallTargets};
use super::product::ProductSpec;
use super::scheme::same_path;
pub(crate) use super::uninstall_temp::validate_plain_filename;
use super::uninstall_temp::{stage_uninstall_helper, sweep_dead_temp_uninstallers_in};
use super::{process, ready, receipt, registry};

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const REPARSE_ATTR: u32 = 0x0400;

struct VerifiedUninstall {
    spec: ProductSpec,
    safe_root: PathBuf,
    purge: bool,
    safe_purge_dir: Option<PathBuf>,
}

fn resolve_and_verify_uninstall(
    host_spec: Option<ProductSpec>,
    raw_root: &Path,
    data_dir: Option<&Path>,
    purge: bool,
    targets: &InstallTargets,
) -> Result<VerifiedUninstall, String> {
    let canon_root = checked_path(raw_root)?;
    let receipt_path = canon_root.join(receipt::RECEIPT);
    let receipt_exists = fs::symlink_metadata(&receipt_path).is_ok();

    let (spec, safe_root) = match host_spec {
        Some(spec) => {
            validate_plain_filename("exe", &spec.exe)?;
            if let Some(ref dll) = spec.companion_dll {
                validate_plain_filename("companion_dll", dll)?;
            }
            let safe_root = checked_path_for(&spec, &canon_root)?;
            if receipt_exists {
                if !receipt::has_receipt(&spec, &safe_root) {
                    return Err(format!(
                        "refusing to uninstall {}: {} does not match this app/channel",
                        safe_root.display(),
                        receipt::RECEIPT
                    ));
                }
            } else {
                let exact_entry = registry::entry_root_under(&targets.uninstall_key, &spec.app_id)
                    .is_some_and(|loc| same_path(&loc, &safe_root));
                if !exact_entry {
                    return Err(format!(
                        "refusing to uninstall {}: missing matching {} and Uninstall entry for {}",
                        safe_root.display(),
                        receipt::RECEIPT,
                        spec.app_id
                    ));
                }
            }
            (spec, safe_root)
        }
        None => {
            if !receipt_exists || receipt::read_receipt_fields(&canon_root).is_none() {
                return Err(format!(
                    "refusing to uninstall {} without ProductSpec: valid {} is required",
                    canon_root.display(),
                    receipt::RECEIPT
                ));
            }
            let spec = registry::find_product_by_root_under(
                &targets.uninstall_key,
                &canon_root,
                "",
                None,
                "",
            )
            .ok_or_else(|| {
                format!(
                    "no registered Uninstall entry found for {}",
                    canon_root.display()
                )
            })?;
            validate_plain_filename("exe", &spec.exe)?;
            if let Some(ref dll) = spec.companion_dll {
                validate_plain_filename("companion_dll", dll)?;
            }
            let safe_root = checked_path_for(&spec, &canon_root)?;
            if !receipt::has_receipt(&spec, &safe_root) {
                return Err(format!(
                    "refusing to uninstall {}: {} failed ownership validation",
                    safe_root.display(),
                    receipt::RECEIPT
                ));
            }
            let exact_entry = registry::entry_root_under(&targets.uninstall_key, &spec.app_id)
                .is_some_and(|loc| same_path(&loc, &safe_root));
            if !exact_entry {
                return Err(format!(
                    "refusing to uninstall {}: Uninstall entry {} does not match root",
                    safe_root.display(),
                    spec.app_id
                ));
            }
            (spec, safe_root)
        }
    };

    let safe_purge_dir = if purge {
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

    Ok(VerifiedUninstall {
        spec,
        safe_root,
        purge,
        safe_purge_dir,
    })
}

/// Executes `--uninstall [--root <dir>] [--quiet] [--purge]`.
pub(crate) fn run_uninstall(
    host_spec: Option<ProductSpec>,
    data_dir: Option<&Path>,
    opts: &UninstallCliOptions,
    targets: &InstallTargets,
    hooks: &InstallHooks,
) -> Result<(), String> {
    let self_exe =
        std::env::current_exe().map_err(|e| format!("locating current executable: {e}"))?;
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

    let verified =
        resolve_and_verify_uninstall(host_spec, &raw_root, data_dir, opts.purge, targets)?;

    let canon_self = canonical_plain(&self_exe);
    if is_inside(&self_exe, &verified.safe_root) || is_inside(&canon_self, &verified.safe_root) {
        // Defer `unregister_in`, `before_remove`, and file removal to a detached helper staged
        // inside an exclusive, randomly named private `%TEMP%\rune-uninstall-<pid>-<random>`
        // directory so copy/spawn failures leave the installation intact, `run_uninstall_cleanup`
        // re-verifies ownership before mutating anything, `before_remove` runs once with no app
        // running, and shared `%TEMP%` is neither the executable directory nor the working
        // directory.
        let temp_dir = canonical_plain(&std::env::temp_dir());
        let pid = std::process::id();
        let (staged, mut temp_guard) = stage_uninstall_helper(
            &temp_dir,
            pid,
            &canon_self,
            &verified.spec.exe,
            &verified.safe_root,
            verified.spec.companion_dll.as_deref(),
        )?;
        let mut cmd = Command::new(&staged.exe);
        cmd.arg("--uninstall-cleanup")
            .arg("--wait")
            .arg(pid.to_string())
            .arg("--root")
            .arg(&verified.safe_root);
        if opts.purge {
            cmd.arg("--purge");
        }
        if opts.quiet {
            cmd.arg("--quiet");
        }
        cmd.current_dir(&staged.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("spawning uninstall cleanup helper: {e}"))?;
        temp_guard.disarm();
        return Ok(());
    }

    execute_verified_removal(&verified, targets, Duration::from_secs(10), opts.quiet, hooks)
}

/// Executes detached `%TEMP%` `--uninstall-cleanup --wait <pid> --root <dir> [--purge] [--quiet]`,
/// re-verifying full ownership and deriving any `--purge` directory strictly from the host
/// `data_dir` callback (never from CLI argv).
pub(crate) fn run_uninstall_cleanup(
    host_spec: Option<ProductSpec>,
    data_dir: Option<&Path>,
    opts: &UninstallCleanupOptions,
    targets: &InstallTargets,
    hooks: &InstallHooks,
) -> Result<(), String> {
    if opts.wait_pid != 0 {
        let _ = wait_pid_exit(opts.wait_pid, 30_000);
    }
    let self_exe =
        std::env::current_exe().map_err(|e| format!("locating current executable: {e}"))?;
    let verified =
        resolve_and_verify_uninstall(host_spec, &opts.root, data_dir, opts.purge, targets)?;
    let canon_self = canonical_plain(&self_exe);
    if is_inside(&self_exe, &verified.safe_root) || is_inside(&canon_self, &verified.safe_root) {
        return Err(format!(
            "refusing --uninstall-cleanup while running inside {}",
            verified.safe_root.display()
        ));
    }
    execute_verified_removal(&verified, targets, Duration::from_secs(5), opts.quiet, hooks)?;
    sweep_dead_temp_uninstallers(&self_exe, &canon_self);
    Ok(())
}

fn execute_verified_removal(
    verified: &VerifiedUninstall,
    targets: &InstallTargets,
    close_grace: Duration,
    quiet: bool,
    hooks: &InstallHooks,
) -> Result<(), String> {
    if !process::close_running(&verified.safe_root, close_grace) {
        return Err(format!(
            "running {} processes under {} did not exit",
            verified.spec.name,
            verified.safe_root.display()
        ));
    }
    let adopted = receipt::read_receipt_adoption(&verified.safe_root);
    let marker_path = verified.safe_root.join(hooks::BEFORE_REMOVE_MARKER);
    let _ = hooks::run_before_remove(
        hooks.before_remove.as_ref(),
        &verified.safe_root,
        &marker_path,
        verified.purge,
        quiet,
        hooks.before_remove_timeout,
    );
    let _ = ops::unregister_in(targets, &verified.spec, &verified.safe_root);
    sweep_install_siblings(&verified.safe_root);
    if !ops::remove_dir(&verified.safe_root) {
        return Err(format!("could not remove {}", verified.safe_root.display()));
    }
    sweep_install_siblings(&verified.safe_root);
    if let Some(ref adopted) = adopted {
        super::adopt::cleanup_adopted_on_uninstall(
            &verified.spec,
            &verified.safe_root,
            adopted,
            targets,
        );
    }
    if let Some(ref purge_dir) = verified.safe_purge_dir
        && !ops::remove_dir(purge_dir)
    {
        return Err(format!("could not purge {}", purge_dir.display()));
    }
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

fn sweep_dead_temp_uninstallers(self_exe: &Path, canon_self: &Path) {
    let temp = canonical_plain(&std::env::temp_dir());
    let self_pid = std::process::id();
    let mut skip_paths = Vec::with_capacity(4);
    skip_paths.push(self_exe);
    skip_paths.push(canon_self);
    if let Some(parent) = self_exe.parent() {
        skip_paths.push(parent);
    }
    if let Some(parent) = canon_self.parent() {
        skip_paths.push(parent);
    }
    sweep_dead_temp_uninstallers_in(
        &temp,
        self_pid,
        &skip_paths,
        &ready::process_gone,
        &|path, is_dir| {
            if is_dir {
                process::running_under(path).is_empty()
            } else {
                process::running_exe(path).is_empty()
            }
        },
    );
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
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if !handle.is_null() {
        // SAFETY: `handle` is an owned live handle closed immediately after waiting.
        let done = unsafe { WaitForSingleObject(handle, timeout_ms) == WAIT_OBJECT_0 };
        // SAFETY: closes the owned handle once.
        unsafe { CloseHandle(handle) };
        done
    } else {
        // SAFETY: reads this thread's last Win32 error set by the failed `OpenProcess` call above.
        unsafe { GetLastError() == ERROR_INVALID_PARAMETER }
    }
}