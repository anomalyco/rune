//! Linux URL scheme backend: Freedesktop Desktop Entry discovery/generation and XDG MIME
//! association management (`xdg-mime` with atomic `0o600` `$XDG_CONFIG_HOME/mimeapps.list`
//! fallback), always executed off the UI thread with locked read-modify-write transactions.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::login_item::linux::desktop_filename;

use super::token::{RestorePayload, UrlSchemeRestoreToken, is_valid_mimeapps_filename};
use super::xdg::{
    AppIdentity, DesktopInfo, XdgPaths, format_scheme_desktop_entry, is_valid_desktop_id,
    parse_desktop_file, parse_mimeapps_section, remove_desktop_mime_type, remove_mimeapps_default,
    set_mimeapps_defaults, upsert_desktop_mime_type,
};
#[cfg(any(target_os = "linux", all(unix, any(test, feature = "test-hooks"))))]
#[allow(unused_imports)] use super::xdg::unblock_removed_associations;
use super::{UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeStatus};

#[cfg(target_os = "linux")]
use super::Reply;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static LINUX_FS_LOCK: Mutex<()> = Mutex::new(());

/// Maximum size read from any `.desktop` or `mimeapps.list` file (512 KiB).
const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Reads a regular UTF-8 file up to [`MAX_FILE_BYTES`]. Refuses symlinks (`O_NOFOLLOW` on Unix)
/// when `user_owned` is true; allows packaged/Nix symlinks to regular files in system dirs.
#[doc(hidden)] pub fn read_file_safe(path: &Path, user_owned: bool) -> std::io::Result<String> {
    let mut file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let f = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
            {
                Ok(f) => f,
                Err(e) if !user_owned && e.raw_os_error() == Some(libc::ELOOP) => {
                    let resolved = std::fs::canonicalize(path)?;
                    OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(resolved)?
                }
                Err(e) => return Err(e),
            };
            if !f.metadata()?.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a regular file",
                ));
            }
            f
        }
        #[cfg(not(unix))]
        {
            let meta = if user_owned {
                std::fs::symlink_metadata(path)?
            } else {
                std::fs::metadata(path)?
            };
            if (user_owned && meta.file_type().is_symlink()) || !meta.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a regular file",
                ));
            }
            File::open(path)?
        }
    };
    let mut buf = Vec::new();
    std::io::Read::by_ref(&mut file).take(MAX_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn open_dir_lock(dir: &Path, file_name: &str) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(dir.join(format!(".{file_name}.lock")))?;
    file.lock()?;
    Ok(file)
}

enum FileMutation<R> {
    Write(String, R),
    Remove(R),
    Unchanged(R),
}

fn reject_symlink(target: &Path, step: &str) -> Result<(), UrlSchemeError> {
    if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(UrlSchemeError::Failed(format!("{step}: refusing symlink target")));
    }
    Ok(())
}

/// Ensures `dir` exists (when `create_dir`), verifies `dir/file_name` is not a symlink, and
/// acquires the on-disk advisory lock for `dir/file_name`. Returns `Ok(None)` when `!create_dir`
/// and `dir` does not exist yet.
fn lock_file_in_dir(
    dir: &Path,
    file_name: &str,
    create_dir: bool,
    step: &str,
) -> Result<Option<File>, UrlSchemeError> {
    let io_err = |e: std::io::Error| UrlSchemeError::Failed(format!("{step}: {e}"));
    if create_dir {
        std::fs::create_dir_all(dir).map_err(io_err)?;
    } else if !dir.exists() {
        return Ok(None);
    }
    reject_symlink(&dir.join(file_name), step)?;
    open_dir_lock(dir, file_name).map(Some).map_err(io_err)
}

/// Applies an atomic, symlink-safe read-modify-write transaction while the caller already holds
/// both `LINUX_FS_LOCK` and `open_dir_lock(dir, file_name)`.
fn apply_atomic_0600_locked<R>(
    dir: &Path,
    file_name: &str,
    step: &str,
    transform: impl FnOnce(Option<String>) -> Result<FileMutation<R>, UrlSchemeError>,
) -> Result<R, UrlSchemeError> {
    let io_err = |e: std::io::Error| UrlSchemeError::Failed(format!("{step}: {e}"));
    let target = dir.join(file_name);
    let existing = match read_file_safe(&target, true) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(e)),
    };
    match transform(existing)? {
        FileMutation::Unchanged(r) => Ok(r),
        FileMutation::Remove(r) => {
            reject_symlink(&target, step)?;
            match std::fs::remove_file(&target) {
                Ok(()) => Ok(r),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(r),
                Err(e) => Err(io_err(e)),
            }
        }
        FileMutation::Write(contents, r) => {
            write_temp_and_rename(dir, file_name, &contents).map_err(io_err)?;
            Ok(r)
        }
    }
}

/// Runs an atomic, symlink-safe read-modify-write transaction on `dir/file_name` while the caller
/// already holds `LINUX_FS_LOCK`.
fn update_file_atomic_0600_proc_locked<R>(
    dir: &Path,
    file_name: &str,
    create_dir: bool,
    step: &str,
    transform: impl FnOnce(Option<String>) -> Result<FileMutation<R>, UrlSchemeError>,
) -> Result<R, UrlSchemeError> {
    let Some(_lock) = lock_file_in_dir(dir, file_name, create_dir, step)? else {
        return match transform(None)? {
            FileMutation::Unchanged(r) | FileMutation::Remove(r) => Ok(r),
            FileMutation::Write(contents, r) => {
                let io_err = |e: std::io::Error| UrlSchemeError::Failed(format!("{step}: {e}"));
                let _lock = lock_file_in_dir(dir, file_name, true, step)?;
                write_temp_and_rename(dir, file_name, &contents).map_err(io_err)?;
                Ok(r)
            }
        };
    };
    apply_atomic_0600_locked(dir, file_name, step, transform)
}

fn write_temp_and_rename(dir: &Path, file_name: &str, contents: &str) -> std::io::Result<()> {
    let target = dir.join(file_name);
    if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink",
        ));
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let write_res = opts.open(&tmp).and_then(|mut f| {
        f.write_all(contents.as_bytes())?;
        f.sync_all().ok();
        Ok(())
    });
    if let Err(e) = write_res.and_then(|()| std::fs::rename(&tmp, &target)) {
        std::fs::remove_file(&tmp).ok();
        return Err(e);
    }
    Ok(())
}

fn find_desktop_file(xdg: &XdgPaths, desktop_id: &str) -> Option<(PathBuf, DesktopInfo, bool)> {
    if !is_valid_desktop_id(desktop_id) {
        return None;
    }
    for (dir, user_owned) in xdg.applications_dirs() {
        let path = dir.join(desktop_id);
        match read_file_safe(&path, user_owned) {
            Ok(contents) => {
                let info = parse_desktop_file(&contents);
                return (!info.hidden).then_some((path, info, user_owned));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            // Higher-precedence entry exists but is unreadable/symlinked: it shadows lower dirs.
            Err(_) => return None,
        }
    }
    None
}

/// Resolves an `Exec=` executable token: returns absolute paths directly, or resolves bare command
/// names against `path_env` (`$PATH`).
#[doc(hidden)] pub fn resolve_exec_path(exec_exe: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if exec_exe.starts_with('/') || Path::new(exec_exe).is_absolute() {
        return Some(PathBuf::from(exec_exe));
    }
    if exec_exe.contains(['/', '\\']) {
        return None;
    }
    let path_var = path_env?;
    for dir in std::env::split_paths(path_var) {
        let cand = dir.join(exec_exe);
        if std::fs::metadata(&cand).is_ok_and(|m| m.is_file()) {
            return Some(cand);
        }
    }
    None
}

fn exec_matches_current(exec_exe: &str, cur_exe: &Path, path_env: Option<&OsStr>) -> bool {
    let Some(resolved) = resolve_exec_path(exec_exe, path_env) else { return false };
    resolved == cur_exe
        || matches!(
            (std::fs::canonicalize(&resolved), std::fs::canonicalize(cur_exe)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// Returns `true` only when `desktop_id` / `info` refers to the running executable (verified via
/// resolved `Exec=` / `$APPIMAGE` / `$PATH` whenever both are available, never by bare executable
/// filename alone when `Exec=` points to another directory).
#[doc(hidden)] pub fn desktop_is_current_app(
    desktop_id: &str,
    info: Option<&DesktopInfo>,
    identity: &AppIdentity,
    path_env: Option<&OsStr>,
) -> bool {
    if let Some(info) = info {
        if let (Some(exec_exe), Some(cur_exe)) = (&info.exec_exe, &identity.exe_path) {
            return exec_matches_current(exec_exe, cur_exe, path_env);
        }
        if let Some(explicit) = &identity.explicit_app_id
            && info.rune_app_id.as_deref() == Some(explicit.as_str())
        {
            return true;
        }
    }
    identity.explicit_desktop_ids.iter().any(|c| c == desktop_id)
}

/// Resolves the active handler desktop ID for `mime` across XDG `mimeapps.list` files and
/// installed `.desktop` entries.
#[doc(hidden)] pub fn resolve_default_desktop_id(
    xdg: &XdgPaths,
    mime: &str,
    use_xdg_mime_fallback: bool,
) -> Option<String> {
    let mut removed = HashSet::new();
    let mut added = Vec::new();
    for (path, user_owned) in xdg.mimeapps_search_paths() {
        let Ok(contents) = read_file_safe(&path, user_owned) else { continue };
        for id in parse_mimeapps_section(&contents, "[Default Applications]", mime) {
            if find_desktop_file(xdg, &id).is_some() {
                return Some(id);
            }
        }
        for id in parse_mimeapps_section(&contents, "[Added Associations]", mime) {
            if !removed.contains(&id) {
                added.push(id);
            }
        }
        removed.extend(parse_mimeapps_section(&contents, "[Removed Associations]", mime));
    }
    if let Some(id) =
        added.into_iter().find(|id| !removed.contains(id) && find_desktop_file(xdg, id).is_some())
    {
        return Some(id);
    }
    let mut seen = HashSet::new();
    for (dir, user_owned) in xdg.applications_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| is_valid_desktop_id(n))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut names, |a, b| a < b);
        for name in names {
            if !seen.insert(name.clone()) || removed.contains(&name) {
                continue;
            }
            let Ok(contents) = read_file_safe(&dir.join(&name), user_owned) else { continue };
            let info = parse_desktop_file(&contents);
            if !info.hidden && info.handles_mime(mime) {
                return Some(name);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if use_xdg_mime_fallback
        && let Ok(out) = std::process::Command::new("xdg-mime")
            .args(["query", "default", mime])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        let id = raw.trim();
        if is_valid_desktop_id(id) {
            return Some(id.to_owned());
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = use_xdg_mime_fallback;
    None
}

/// Queries Linux URL scheme status against an explicit XDG environment and app identity.
#[doc(hidden)] pub fn status_in_xdg(
    xdg: Option<&XdgPaths>,
    identity: Option<&AppIdentity>,
    scheme: &str,
    use_xdg_mime_fallback: bool,
) -> UrlSchemeStatus {
    let Some(xdg) = xdg else {
        return UrlSchemeStatus::from_parts(None, false);
    };
    let can_claim = identity.is_some();
    let mime = format!("x-scheme-handler/{scheme}");
    let Some(desktop_id) = resolve_default_desktop_id(xdg, &mime, use_xdg_mime_fallback) else {
        return UrlSchemeStatus::from_parts(None, can_claim);
    };
    let found = find_desktop_file(xdg, &desktop_id);
    let path_env = xdg.path_env.as_deref();
    let is_current_app = identity.is_some_and(|id| {
        desktop_is_current_app(&desktop_id, found.as_ref().map(|(_, i, _)| i), id, path_env)
    });
    let (name, path) = match found {
        Some((desktop_path, info, _)) => {
            let resolved = info
                .exec_exe
                .as_deref()
                .and_then(|e| resolve_exec_path(e, path_env))
                .unwrap_or(desktop_path);
            let name = info.name.or_else(|| desktop_id.strip_suffix(".desktop").map(str::to_owned));
            (name, Some(resolved))
        }
        None => (desktop_id.strip_suffix(".desktop").map(str::to_owned), None),
    };
    UrlSchemeStatus::from_parts(Some(UrlSchemeHandler::from_parts(name, path, Some(desktop_id), is_current_app)), can_claim)
}

/// Ensures a `.desktop` file declaring `x-scheme-handler/<scheme>` exists for this app and returns
/// its desktop ID, reusing matching packaged/Nix installs without shadowing them and performing
/// user `.desktop` edits under an exclusive read-modify-write lock.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn ensure_desktop_entry_for_scheme(xdg: &XdgPaths, identity: &AppIdentity, scheme: &str) -> Result<String, UrlSchemeError> {
    let _proc_lock = LINUX_FS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_desktop_entry_for_scheme_locked(xdg, identity, scheme)
}

fn ensure_desktop_entry_for_scheme_locked(
    xdg: &XdgPaths,
    identity: &AppIdentity,
    scheme: &str,
) -> Result<String, UrlSchemeError> {
    let mime = format!("x-scheme-handler/{scheme}");
    let path_env = xdg.path_env.as_deref();
    for cand in &identity.candidate_desktop_ids {
        if let Some((_, info, _)) = find_desktop_file(xdg, cand)
            && info.handles_mime(&mime)
            && desktop_is_current_app(cand, Some(&info), identity, path_env)
        {
            return Ok(cand.clone());
        }
    }
    let user_apps = xdg.user_applications_dir();
    let mut target_id = desktop_filename(&identity.app_id);
    for cand in &identity.candidate_desktop_ids {
        if let Ok(contents) = read_file_safe(&user_apps.join(cand), true) {
            let info = parse_desktop_file(&contents);
            if !info.hidden && desktop_is_current_app(cand, Some(&info), identity, path_env) {
                target_id = cand.clone();
                break;
            }
        }
    }
    let exe_str = identity
        .exe_path
        .as_ref()
        .ok_or_else(|| UrlSchemeError::Failed("could not determine current executable path".into()))?
        .to_str()
        .ok_or_else(|| UrlSchemeError::Failed("current executable path is not valid UTF-8".into()))?
        .to_owned();
    let id_ret = target_id.clone();
    update_file_atomic_0600_proc_locked(&user_apps, &target_id, true, "update desktop entry", |existing| {
        if let Some(contents) = existing {
            let info = parse_desktop_file(&contents);
            if !info.hidden && !desktop_is_current_app(&target_id, Some(&info), identity, path_env) {
                return Err(UrlSchemeError::Failed(format!(
                    "desktop entry {target_id} belongs to a different executable"
                )));
            }
            if !info.hidden {
                if info.handles_mime(&mime) {
                    return Ok(FileMutation::Unchanged(id_ret.clone()));
                }
                return Ok(FileMutation::Write(
                    upsert_desktop_mime_type(&contents, &mime),
                    id_ret.clone(),
                ));
            }
        }
        let fresh =
            format_scheme_desktop_entry(&identity.app_id, &identity.display_name, &exe_str, scheme);
        Ok(FileMutation::Write(fresh, id_ret.clone()))
    })
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum SetDefaultStrategy {
    #[cfg(any(target_os = "linux", all(unix, any(test, feature = "test-hooks"))))]
    XdgMimeWithFallback,
    #[allow(dead_code)]
    MimeappsOnly,
}

impl SetDefaultStrategy {
    fn uses_xdg_mime(self) -> bool {
        match self {
            #[cfg(any(target_os = "linux", all(unix, any(test, feature = "test-hooks"))))]
            Self::XdgMimeWithFallback => true,
            Self::MimeappsOnly => false,
        }
    }
}

/// Selects the single highest-precedence per-user `mimeapps.list` file in `$XDG_CONFIG_HOME`
/// that governs `mime`: the first existing `<desktop>-mimeapps.list` that defines an installed
/// `[Default Applications]` entry for `mime`, else generic `mimeapps.list`.
fn primary_mimeapps_filename(xdg: &XdgPaths, mime: &str) -> String {
    for de in &xdg.desktop_envs {
        let fname = format!("{de}-mimeapps.list");
        if !read_installed_mimeapps_defaults(xdg, &fname, mime).is_empty() {
            return fname;
        }
    }
    "mimeapps.list".to_owned()
}

/// Returns all installed, non-hidden desktop IDs listed for `mime` under `[Default Applications]`
/// in `$XDG_CONFIG_HOME/<file_name>`, preserving Freedesktop fallback order without duplicates.
fn read_installed_mimeapps_defaults(xdg: &XdgPaths, file_name: &str, mime: &str) -> Vec<String> {
    let Ok(contents) = read_file_safe(&xdg.config_home.join(file_name), true) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    parse_mimeapps_section(&contents, "[Default Applications]", mime)
        .into_iter()
        .filter(|id| find_desktop_file(xdg, id).is_some() && seen.insert(id.clone()))
        .collect()
}

#[cfg(any(target_os = "linux", all(unix, any(test, feature = "test-hooks"))))]
#[doc(hidden)] pub fn run_xdg_mime_default(xdg: &XdgPaths, desktop_id: &str, mime: &str) -> bool {
    let program = match xdg.path_env.as_deref() {
        Some(path_env) => {
            let Some(exe) = resolve_exec_path("xdg-mime", Some(path_env)) else {
                return false;
            };
            exe
        }
        None => PathBuf::from("xdg-mime"),
    };
    let mut cmd = std::process::Command::new(program);
    cmd.args(["default", desktop_id, mime])
        .env("XDG_CONFIG_HOME", &xdg.config_home)
        .env("XDG_DATA_HOME", &xdg.data_home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(path_env) = xdg.path_env.as_deref() {
        cmd.env("PATH", path_env);
    }
    cmd.status().is_ok_and(|s| s.success())
}

fn apply_default_handlers_locked(
    xdg: &XdgPaths,
    target_file: &str,
    mime: &str,
    desktop_ids: &[&str],
    strategy: SetDefaultStrategy,
) -> Result<(), UrlSchemeError> {
    #[cfg(any(target_os = "linux", all(unix, any(test, feature = "test-hooks"))))]
    if target_file == "mimeapps.list"
        && desktop_ids.len() == 1
        && matches!(strategy, SetDefaultStrategy::XdgMimeWithFallback)
    {
        let desktop_id = desktop_ids[0];
        if run_xdg_mime_default(xdg, desktop_id, mime) {
            return apply_atomic_0600_locked(
                &xdg.config_home,
                target_file,
                "write mimeapps.list",
                |existing| {
                    if let Some(contents) = existing.as_deref()
                        && parse_mimeapps_section(contents, "[Default Applications]", mime)
                            .first()
                            .is_some_and(|id| id == desktop_id)
                    {
                        return Ok(
                            match unblock_removed_associations(contents, mime, &[desktop_id]) {
                                Some(cleaned) => FileMutation::Write(cleaned, ()),
                                None => FileMutation::Unchanged(()),
                            },
                        );
                    }
                    let updated = set_mimeapps_defaults(
                        existing.as_deref().unwrap_or(""),
                        mime,
                        desktop_ids,
                    );
                    Ok(FileMutation::Write(updated, ()))
                },
            );
        }
    }
    #[cfg(not(any(target_os = "linux", all(unix, any(test, feature = "test-hooks")))))]
    let _ = strategy;
    apply_atomic_0600_locked(
        &xdg.config_home,
        target_file,
        "write mimeapps.list",
        |existing| {
            let updated =
                set_mimeapps_defaults(existing.as_deref().unwrap_or(""), mime, desktop_ids);
            Ok(FileMutation::Write(updated, ()))
        },
    )
}

/// Snapshots the prior installed default fallback list in the single governing per-user
/// `mimeapps.list` file under both `LINUX_FS_LOCK` and the file's advisory lock, validates the
/// restore token before mutating any files, and claims `scheme` for `identity`.
#[doc(hidden)] pub fn claim_in_xdg(
    xdg: &XdgPaths,
    identity: &AppIdentity,
    scheme: &str,
    strategy: SetDefaultStrategy,
) -> Result<UrlSchemeRestoreToken, UrlSchemeError> {
    let mime = format!("x-scheme-handler/{scheme}");
    let _proc_lock = LINUX_FS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let target_file = primary_mimeapps_filename(xdg, &mime);
    let _dir_lock = lock_file_in_dir(&xdg.config_home, &target_file, true, "write mimeapps.list")?;
    let previous_ids: Vec<String> = read_installed_mimeapps_defaults(xdg, &target_file, &mime)
        .into_iter()
        .filter(|id| {
            let found = find_desktop_file(xdg, id);
            !desktop_is_current_app(
                id,
                found.as_ref().map(|(_, i, _)| i),
                identity,
                xdg.path_env.as_deref(),
            )
        })
        .collect();
    let previous_desktop_id = (!previous_ids.is_empty()).then(|| previous_ids.join(";"));
    let token = UrlSchemeRestoreToken::encode(
        scheme,
        &RestorePayload::Linux { mimeapps_file: target_file.clone(), previous_desktop_id },
    )?;
    let desktop_id = ensure_desktop_entry_for_scheme_locked(xdg, identity, scheme)?;
    apply_default_handlers_locked(xdg, &target_file, &mime, &[desktop_id.as_str()], strategy)?;
    Ok(token)
}

/// Restores the prior installed default handler(s) into the exact `mimeapps.list` file persisted
/// in `previous` (or unregisters this app's per-user registration when `previous` is `None` or
/// all saved fallbacks have since been uninstalled/hidden), holding locks across ownership check
/// and write.
#[doc(hidden)] pub fn restore_in_xdg(
    xdg: &XdgPaths,
    identity: &AppIdentity,
    scheme: &str,
    previous: Option<&UrlSchemeRestoreToken>,
    strategy: SetDefaultStrategy,
) -> Result<UrlSchemeRestore, UrlSchemeError> {
    let (persisted_file, previous_desktop_id) = match previous {
        Some(tok) => match tok.decode_for_scheme(scheme)? {
            RestorePayload::Linux { mimeapps_file, previous_desktop_id } => {
                if !is_valid_mimeapps_filename(&mimeapps_file) {
                    return Err(UrlSchemeError::Invalid);
                }
                (Some(mimeapps_file), previous_desktop_id)
            }
            _ => {
                return Err(UrlSchemeError::Failed(
                    "restore token is for a different platform".into(),
                ));
            }
        },
        None => (None, None),
    };
    let mime = format!("x-scheme-handler/{scheme}");
    let _proc_lock = LINUX_FS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let target_file = persisted_file
        .clone()
        .unwrap_or_else(|| primary_mimeapps_filename(xdg, &mime));
    let _dir_lock = lock_file_in_dir(&xdg.config_home, &target_file, true, "update mimeapps.list")?;
    let current_id = match status_in_xdg(Some(xdg), Some(identity), scheme, strategy.uses_xdg_mime()).handler {
        Some(h) if h.is_current_app => h.id,
        _ => return Ok(UrlSchemeRestore::NotCurrentDefault),
    };
    if persisted_file.is_some()
        && let Some(entry_id) =
            read_installed_mimeapps_defaults(xdg, &target_file, &mime).into_iter().next()
    {
        let found = find_desktop_file(xdg, &entry_id);
        if !desktop_is_current_app(
            &entry_id,
            found.as_ref().map(|(_, i, _)| i),
            identity,
            xdg.path_env.as_deref(),
        ) {
            return Ok(UrlSchemeRestore::NotCurrentDefault);
        }
    }
    if let Some(prev_id) = previous_desktop_id {
        let raw_ids: Vec<&str> = prev_id.split(';').collect();
        if raw_ids.is_empty() || !raw_ids.iter().all(|id| is_valid_desktop_id(id)) {
            return Err(UrlSchemeError::Invalid);
        }
        let installed_ids: Vec<&str> = raw_ids
            .into_iter()
            .filter(|id| find_desktop_file(xdg, id).is_some())
            .collect();
        if !installed_ids.is_empty() {
            apply_default_handlers_locked(xdg, &target_file, &mime, &installed_ids, strategy)?;
            return Ok(UrlSchemeRestore::Restored);
        }
    }
    apply_atomic_0600_locked(
        &xdg.config_home,
        &target_file,
        "update mimeapps.list",
        |existing| {
            let Some(contents) = existing else { return Ok(FileMutation::Unchanged(())) };
            if parse_mimeapps_section(&contents, "[Default Applications]", &mime).is_empty() {
                return Ok(FileMutation::Unchanged(()));
            }
            Ok(FileMutation::Write(remove_mimeapps_default(&contents, &mime), ()))
        },
    )?;
    if let Some(id) = current_id.filter(|id| is_valid_desktop_id(id)) {
        let user_apps = xdg.user_applications_dir();
        update_file_atomic_0600_proc_locked(
            &user_apps,
            &id,
            false,
            "clean up desktop entry",
            |existing| {
                let Some(contents) = existing else { return Ok(FileMutation::Unchanged(())) };
                let info = parse_desktop_file(&contents);
                if !info.handles_mime(&mime) {
                    return Ok(FileMutation::Unchanged(()));
                }
                let (updated, remaining) = remove_desktop_mime_type(&contents, &mime);
                if info.rune_managed && remaining == 0 {
                    Ok(FileMutation::Remove(()))
                } else {
                    Ok(FileMutation::Write(updated, ()))
                }
            },
        )?;
    }
    Ok(UrlSchemeRestore::Restored)
}

#[cfg(target_os = "linux")]
fn resolve_live_xdg() -> Result<XdgPaths, UrlSchemeError> {
    XdgPaths::from_env(|k| std::env::var_os(k))
        .ok_or_else(|| UrlSchemeError::Unsupported("no XDG or HOME directory configured".into()))
}

#[cfg(target_os = "linux")]
fn spawn_op<T: Send + 'static>(
    reply: Reply<T>,
    work: impl FnOnce() -> Result<T, UrlSchemeError> + Send + 'static,
) {
    let answer = reply.clone();
    if let Err(e) = rune_core::task::spawn("rune url scheme", move || answer.send(work())) {
        reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
    }
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn register(scheme: String, reply: Reply<()>) {
    spawn_op(reply, move || {
        claim_in_xdg(
            &resolve_live_xdg()?,
            &AppIdentity::resolve_live()?,
            &scheme,
            SetDefaultStrategy::XdgMimeWithFallback,
        )?;
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn status(scheme: String, reply: Reply<UrlSchemeStatus>) {
    spawn_op(reply, move || {
        let xdg = XdgPaths::from_env(|k| std::env::var_os(k));
        let identity = AppIdentity::resolve_live().ok();
        Ok(status_in_xdg(xdg.as_ref(), identity.as_ref(), &scheme, true))
    });
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn claim(scheme: String, reply: Reply<UrlSchemeRestoreToken>) {
    spawn_op(reply, move || {
        claim_in_xdg(
            &resolve_live_xdg()?,
            &AppIdentity::resolve_live()?,
            &scheme,
            SetDefaultStrategy::XdgMimeWithFallback,
        )
    });
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn restore(
    scheme: String,
    previous: Option<UrlSchemeRestoreToken>,
    reply: Reply<UrlSchemeRestore>,
) {
    spawn_op(reply, move || {
        restore_in_xdg(
            &resolve_live_xdg()?,
            &AppIdentity::resolve_live()?,
            &scheme,
            previous.as_ref(),
            SetDefaultStrategy::XdgMimeWithFallback,
        )
    });
}
