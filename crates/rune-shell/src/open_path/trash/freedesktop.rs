#![allow(unsafe_code)]

#[cfg(target_os = "linux")]
use std::ffi::CString;
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::{OnceLock, mpsc};

#[cfg(target_os = "linux")]
use super::super::resolve_path;
#[cfg(target_os = "linux")]
use super::run_batch;
use super::{TrashError, TrashReply, format_trashinfo};

#[cfg(target_os = "linux")]
const STICKY_BIT: u32 = 0o1000;

#[cfg(target_os = "linux")]
fn worker() -> Result<&'static mpsc::Sender<(Vec<PathBuf>, TrashReply)>, TrashError> {
    static WORKER: OnceLock<Result<mpsc::Sender<(Vec<PathBuf>, TrashReply)>, String>> =
        OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<(Vec<PathBuf>, TrashReply)>();
            std::thread::Builder::new()
                .name("rune-trash".into())
                .spawn(move || {
                    while let Ok((paths, reply)) = rx.recv() {
                        reply.send(trash_paths_sync(paths));
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(tx)
        })
        .as_ref()
        .map_err(|e| TrashError::Failed(e.clone()))
}

#[cfg(target_os = "linux")]
pub(crate) fn dispatch_native(paths: Vec<PathBuf>, reply: TrashReply) -> Result<(), TrashError> {
    let tx = match worker() {
        Ok(tx) => tx,
        Err(err) => {
            reply.disarm();
            return Err(err);
        }
    };
    if let Err(err) = tx.send((paths, reply)) {
        err.0.1.disarm();
        return Err(TrashError::Failed("trash worker stopped".into()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn dispatch_native(_paths: Vec<PathBuf>, reply: TrashReply) -> Result<(), TrashError> {
    reply.disarm();
    Err(TrashError::Unsupported)
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn in_sandbox() -> bool {
    Path::new("/.flatpak-info").exists() || rune_core::env::var_os("SNAP").is_some()
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
enum PortalOutcome {
    Done,
    Unavailable,
    Failed(String),
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn portal_trash_one(conn: &rune_dbus::Connection, resolved: &Path) -> PortalOutcome {
    use std::os::fd::AsFd;
    use std::time::Duration;

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(resolved)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return PortalOutcome::Failed(e.to_string());
        }
        Err(_) => return PortalOutcome::Unavailable,
    };
    match conn.call::<_, u32>(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.Trash"),
        "TrashFile",
        &(file.as_fd(),),
        Duration::from_secs(30),
    ) {
        Ok(1) => PortalOutcome::Done,
        Ok(_) => PortalOutcome::Failed("Trash portal could not move path to Trash".into()),
        Err(e) if crate::platform::portal::is_unavailable(&e) => PortalOutcome::Unavailable,
        Err(e) => PortalOutcome::Failed(e.to_string()),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn trash_paths_sync(paths: Vec<PathBuf>) -> Result<(), TrashError> {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    {
        let portal_conn = if in_sandbox() {
            let conn =
                rune_dbus::Connection::session_timeout(std::time::Duration::from_secs(30)).ok();
            if let Some(c) = conn.as_ref() {
                crate::platform::portal::register_app_id(c);
            }
            conn
        } else {
            None
        };
        let result = run_batch(paths, |path| {
            let resolved = resolve_path(path);
            if let Some(conn) = portal_conn.as_ref() {
                match portal_trash_one(conn, &resolved) {
                    PortalOutcome::Done => return Ok(()),
                    PortalOutcome::Failed(msg) => return Err(msg),
                    PortalOutcome::Unavailable => {}
                }
            }
            trash_one_freedesktop(&resolved)
        });
        if let Some(conn) = portal_conn {
            conn.close();
        }
        result
    }
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        run_batch(paths, |path| trash_one_freedesktop(&resolve_path(path)))
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn trash_paths_sync(_paths: Vec<PathBuf>) -> Result<(), TrashError> {
    Err(TrashError::Unsupported)
}

#[cfg(target_os = "linux")]
fn trash_one_freedesktop(resolved: &Path) -> Result<(), String> {
    if resolved.file_name().is_none() {
        return Err("cannot trash path without a file name".to_owned());
    }
    let meta = std::fs::symlink_metadata(resolved).map_err(|e| e.to_string())?;
    let src_dev = meta.dev();
    let (trash_dir, topdir) = find_trash_dir(resolved, src_dev)?;
    let recorded = match &topdir {
        Some(top) => resolved.strip_prefix(top).unwrap_or(resolved),
        None => resolved,
    };
    trash_into_dir(
        resolved,
        &trash_dir,
        recorded.as_os_str().as_bytes(),
        current_epoch_ms(),
        None,
    )
}

#[cfg(target_os = "linux")]
fn current_epoch_ms() -> i64 {
    match rune_core::time::system_now().duration_since(rune_core::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

#[cfg(target_os = "linux")]
fn home_trash_dir() -> Option<PathBuf> {
    if let Some(xdg) = rune_core::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            return Some(p.join("Trash"));
        }
    }
    let home = rune_core::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".local/share/Trash"))
}

#[cfg(target_os = "linux")]
fn nearest_existing_dev(path: &Path) -> Option<u64> {
    let mut cur = path;
    loop {
        if let Ok(meta) = std::fs::symlink_metadata(cur) {
            return Some(meta.dev());
        }
        cur = cur.parent()?;
    }
}

#[cfg(target_os = "linux")]
fn find_mount_topdir(resolved: &Path, src_dev: u64) -> Option<PathBuf> {
    let mut cur = resolved.parent()?;
    while let Some(parent) = cur.parent() {
        let Ok(meta) = std::fs::symlink_metadata(parent) else {
            break;
        };
        if meta.dev() != src_dev {
            return Some(cur.to_path_buf());
        }
        if parent == cur {
            break;
        }
        cur = parent;
    }
    Some(cur.to_path_buf())
}

fn effective_uid() -> u32 {
    // SAFETY: `geteuid(2)` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Validates ownership and permissions for a per-user FreeDesktop Trash directory or its
/// `files`/`info` child.
#[doc(hidden)]
pub const fn validate_dir_metadata(
    is_symlink: bool,
    is_dir: bool,
    uid: u32,
    expected_uid: u32,
    mode: u32,
    require_0700: bool,
) -> Result<(), &'static str> {
    if is_symlink || !is_dir {
        return Err("is not a real directory");
    }
    if uid != expected_uid {
        return Err("is owned by a different user");
    }
    let perms = mode & 0o777;
    if (perms & 0o022) != 0 || (require_0700 && perms != 0o700) {
        return Err("has unsafe permissions");
    }
    Ok(())
}

fn check_owned_dir(
    path: &Path,
    meta: &std::fs::Metadata,
    expected_uid: u32,
    require_0700: bool,
) -> Result<(), String> {
    validate_dir_metadata(
        meta.file_type().is_symlink(),
        meta.file_type().is_dir(),
        meta.uid(),
        expected_uid,
        meta.mode(),
        require_0700,
    )
    .map_err(|reason| format!("{} {reason}", path.display()))
}

fn ensure_owned_dir(
    path: &Path,
    expected_uid: u32,
    recursive: bool,
    require_0700: bool,
) -> Result<std::fs::Metadata, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            check_owned_dir(path, &meta, expected_uid, require_0700)?;
            Ok(meta)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::DirBuilder::new()
                .recursive(recursive)
                .mode(0o700)
                .create(path)
            {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(format!("failed to create {}: {err}", path.display())),
            }
            let meta = std::fs::symlink_metadata(path)
                .map_err(|err| format!("failed to inspect {}: {err}", path.display()))?;
            check_owned_dir(path, &meta, expected_uid, require_0700)?;
            Ok(meta)
        }
        Err(e) => Err(format!("failed to inspect {}: {e}", path.display())),
    }
}

#[cfg(target_os = "linux")]
fn try_prepare_trash_dir(
    trash_dir: &Path,
    src_dev: u64,
    uid: u32,
    recursive: bool,
    require_0700: bool,
) -> bool {
    let Ok(meta) = ensure_owned_dir(trash_dir, uid, recursive, require_0700) else {
        return false;
    };
    if meta.dev() != src_dev {
        return false;
    }
    ensure_owned_dir(&trash_dir.join("files"), uid, false, false).is_ok_and(|m| m.dev() == src_dev)
        && ensure_owned_dir(&trash_dir.join("info"), uid, false, false)
            .is_ok_and(|m| m.dev() == src_dev)
}

#[cfg(target_os = "linux")]
fn find_trash_dir(resolved: &Path, src_dev: u64) -> Result<(PathBuf, Option<PathBuf>), String> {
    let uid = effective_uid();
    if let Some(home) = home_trash_dir()
        && nearest_existing_dev(&home) == Some(src_dev)
        && try_prepare_trash_dir(&home, src_dev, uid, true, true)
    {
        return Ok((home, None));
    }
    let Some(topdir) = find_mount_topdir(resolved, src_dev) else {
        return Err("volume has no usable trash directory".to_owned());
    };
    let shared = topdir.join(".Trash");
    if let Ok(meta) = std::fs::symlink_metadata(&shared)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_dir()
        && meta.dev() == src_dev
        && (meta.mode() & STICKY_BIT) != 0
    {
        let dir = shared.join(uid.to_string());
        if try_prepare_trash_dir(&dir, src_dev, uid, false, false) {
            return Ok((dir, Some(topdir)));
        }
    }
    let per_user = topdir.join(format!(".Trash-{uid}"));
    if try_prepare_trash_dir(&per_user, src_dev, uid, false, false) {
        return Ok((per_user, Some(topdir)));
    }
    Err("volume has no usable trash directory".to_owned())
}

#[cfg(target_os = "linux")]
fn path_to_cstring(path: &Path) -> std::io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path"))
}

#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_cast)]
fn rename_noreplace(src: &Path, dst: &Path) -> std::io::Result<()> {
    let src_c = path_to_cstring(src)?;
    let dst_c = path_to_cstring(dst)?;
    // SAFETY: `SYS_renameat2` takes `(olddirfd, oldpath, newdirfd, newpath, flags)`. Both
    // `CString` pointers remain valid for the duration of the call, and `RENAME_NOREPLACE` is
    // widened to `c_ulong` to match the variadic `syscall(2)` slot width.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_renameat2 as libc::c_long,
            libc::AT_FDCWD,
            src_c.as_ptr(),
            libc::AT_FDCWD,
            dst_c.as_ptr(),
            libc::RENAME_NOREPLACE as libc::c_ulong,
        )
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(_src: &Path, _dst: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "atomic non-replacing rename unavailable on this platform",
    ))
}

/// Moves `resolved` into an explicit FreeDesktop Trash directory (`trash_dir/{files,info}`),
/// writing its `.trashinfo` atomically first and removing it if the rename fails.
#[doc(hidden)]
pub fn trash_into_dir(
    resolved: &Path,
    trash_dir: &Path,
    recorded_path_bytes: &[u8],
    epoch_ms: i64,
    offset_secs: Option<i32>,
) -> Result<(), String> {
    trash_into_dir_with(
        resolved,
        trash_dir,
        recorded_path_bytes,
        epoch_ms,
        offset_secs,
        |_, _| {},
    )
}

fn trash_into_dir_with(
    resolved: &Path,
    trash_dir: &Path,
    recorded_path_bytes: &[u8],
    epoch_ms: i64,
    offset_secs: Option<i32>,
    mut on_before_rename: impl FnMut(u32, &Path),
) -> Result<(), String> {
    let uid = effective_uid();
    let files_dir = trash_dir.join("files");
    let info_dir = trash_dir.join("info");
    ensure_owned_dir(trash_dir, uid, true, false)?;
    ensure_owned_dir(&files_dir, uid, false, false)?;
    ensure_owned_dir(&info_dir, uid, false, false)?;
    let base_name = resolved
        .file_name()
        .ok_or_else(|| "cannot trash path without a file name".to_owned())?;
    let payload = format_trashinfo(recorded_path_bytes, epoch_ms, offset_secs);
    for attempt in 1u32..=10_000 {
        let mut candidate = base_name.to_os_string();
        if attempt > 1 {
            candidate.push(format!(".{attempt}"));
        }
        let dest_file = files_dir.join(&candidate);
        if std::fs::symlink_metadata(&dest_file).is_ok() {
            continue;
        }
        let mut info_name = candidate;
        info_name.push(".trashinfo");
        let info_path = info_dir.join(&info_name);
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed to create trash info file: {e}")),
        };
        if let Err(e) = file
            .write_all(payload.as_bytes())
            .and_then(|()| file.flush())
        {
            std::fs::remove_file(&info_path).ok();
            return Err(format!("failed to write trash info file: {e}"));
        }
        drop(file);
        on_before_rename(attempt, &dest_file);
        match rename_noreplace(resolved, &dest_file) {
            Ok(()) => {}
            Err(e)
                if e.raw_os_error() == Some(libc::EEXIST)
                    || e.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                std::fs::remove_file(&info_path).ok();
                continue;
            }
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
                ) =>
            {
                std::fs::remove_file(&info_path).ok();
                return Err(format!(
                    "filesystem does not support atomic non-replacing rename: {e}"
                ));
            }
            Err(e) => {
                std::fs::remove_file(&info_path).ok();
                return Err(e.to_string());
            }
        }
        return Ok(());
    }
    Err("could not allocate a unique filename in Trash".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn rename_noreplace_and_eexist_retry_clean_up_trashinfo() {
        let base = std::env::temp_dir().join(format!(
            "rune-trash-rename-noreplace-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();

        let a = base.join("incoming.txt");
        let b = base.join("existing.txt");
        let c = base.join("fresh.txt");
        std::fs::write(&a, b"incoming").unwrap();
        std::fs::write(&b, b"existing").unwrap();
        let err = rename_noreplace(&a, &b).unwrap_err();
        assert!(
            err.raw_os_error() == Some(libc::EEXIST)
                || err.kind() == std::io::ErrorKind::AlreadyExists,
            "expected EEXIST, got {err:?}",
        );
        assert_eq!(std::fs::read(&a).unwrap(), b"incoming");
        assert_eq!(std::fs::read(&b).unwrap(), b"existing");
        rename_noreplace(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&c).unwrap(), b"incoming");

        // Simulate a racing writer creating `files/race.txt` after `.trashinfo` is written.
        let trash_dir = base.join("Trash");
        let src = base.join("race.txt");
        std::fs::write(&src, b"moved").unwrap();
        let mut raced = false;
        trash_into_dir_with(
            &src,
            &trash_dir,
            b"/race.txt",
            1_700_000_000_000,
            Some(0),
            |attempt, dest| {
                if attempt == 1 {
                    raced = true;
                    std::fs::write(dest, b"winner").unwrap();
                }
            },
        )
        .unwrap();
        assert!(raced);
        assert!(!src.exists());
        assert_eq!(
            std::fs::read(trash_dir.join("files/race.txt")).unwrap(),
            b"winner"
        );
        assert!(!trash_dir.join("info/race.txt.trashinfo").exists());
        assert_eq!(
            std::fs::read(trash_dir.join("files/race.txt.2")).unwrap(),
            b"moved"
        );
        assert!(trash_dir.join("info/race.txt.2.trashinfo").is_file());

        std::fs::remove_dir_all(&base).ok();
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn non_linux_unix_returns_unsupported_without_removing_source() {
        let base =
            std::env::temp_dir().join(format!("rune-trash-unsupported-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();
        let src = base.join("keep.txt");
        let dst = base.join("dst.txt");
        std::fs::write(&src, b"keep").unwrap();
        assert_eq!(
            rename_noreplace(&src, &dst).unwrap_err().kind(),
            std::io::ErrorKind::Unsupported,
        );
        assert_eq!(std::fs::read(&src).unwrap(), b"keep");
        assert!(!dst.exists());
        assert_eq!(trash_paths_sync(vec![src]), Err(TrashError::Unsupported));
        std::fs::remove_dir_all(&base).ok();
    }
}
