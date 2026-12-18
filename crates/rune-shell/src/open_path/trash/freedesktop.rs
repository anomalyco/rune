#![allow(unsafe_code)]

use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};

use super::super::resolve_path;
use super::{TrashError, TrashReply, format_trashinfo, run_batch};

const STICKY_BIT: u32 = 0o1000;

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

pub(crate) fn dispatch_native(paths: Vec<PathBuf>, reply: TrashReply) -> Result<(), TrashError> {
    worker()?
        .send((paths, reply))
        .map_err(|_| TrashError::Failed("trash worker stopped".into()))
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

fn current_epoch_ms() -> i64 {
    match rune_core::time::system_now().duration_since(rune_core::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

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

fn nearest_existing_dev(path: &Path) -> Option<u64> {
    let mut cur = path;
    loop {
        if let Ok(meta) = std::fs::symlink_metadata(cur) {
            return Some(meta.dev());
        }
        cur = cur.parent()?;
    }
}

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

fn ensure_real_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!("{} is not a real directory", path.display()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|err| format!("failed to create {}: {err}", path.display())),
        Err(e) => Err(format!("failed to inspect {}: {e}", path.display())),
    }
}

fn try_prepare_trash_dir(trash_dir: &Path, src_dev: u64) -> bool {
    if ensure_real_dir(trash_dir).is_err() {
        return false;
    }
    std::fs::symlink_metadata(trash_dir)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.dev() == src_dev)
}

fn find_trash_dir(resolved: &Path, src_dev: u64) -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Some(home) = home_trash_dir()
        && nearest_existing_dev(&home) == Some(src_dev)
        && try_prepare_trash_dir(&home, src_dev)
    {
        return Ok((home, None));
    }
    let Some(topdir) = find_mount_topdir(resolved, src_dev) else {
        return Err("volume has no usable trash directory".to_owned());
    };
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let shared = topdir.join(".Trash");
    if let Ok(meta) = std::fs::symlink_metadata(&shared)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_dir()
        && meta.dev() == src_dev
        && (meta.mode() & STICKY_BIT) != 0
    {
        let dir = shared.join(uid.to_string());
        if try_prepare_trash_dir(&dir, src_dev) {
            return Ok((dir, Some(topdir)));
        }
    }
    let per_user = topdir.join(format!(".Trash-{uid}"));
    if try_prepare_trash_dir(&per_user, src_dev) {
        return Ok((per_user, Some(topdir)));
    }
    Err("volume has no usable trash directory".to_owned())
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
    let files_dir = trash_dir.join("files");
    let info_dir = trash_dir.join("info");
    ensure_real_dir(trash_dir)?;
    ensure_real_dir(&files_dir)?;
    ensure_real_dir(&info_dir)?;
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
        if let Err(e) = std::fs::rename(resolved, &dest_file) {
            std::fs::remove_file(&info_path).ok();
            return Err(e.to_string());
        }
        return Ok(());
    }
    Err("could not allocate a unique filename in Trash".to_owned())
}
