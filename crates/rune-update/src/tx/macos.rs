//! macOS transactional `.app` bundle swap backend (`BundleTx`).
//!
//! Uses a single `renamex_np(RENAME_SWAP)` syscall on APFS (falling back to a 3-step sibling
//! rename only when the volume returns `ENOTSUP`/`EOPNOTSUPP`/`EINVAL`/`ENOSYS`), supports instant
//! atomic rollback, refreshes Launch Services via `LSRegisterURL`, inspects running bundle
//! processes via `NSWorkspace`, and polls `$RUNE_READY_DIR/<bundle_id>.<pid>` receipts.
//!
//! This module compiles under `feature = "local-tx"` with zero `rune-core` dependency.

use std::ffi::{CString, c_void};
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune_objc::app_kit::{NSRunningApplication, NSWorkspace};
use rune_objc::foundation::{NSArray, NSURL};
use rune_objc::{NSString, Retained, autoreleasepool, msg_send};

use crate::model::UpdateError;

use super::SwapHandle;

/// Swap strategy identifier when `renamex_np(RENAME_SWAP)` succeeded in one syscall.
pub const STRATEGY_RENAME_SWAP: &str = "rename_swap";
/// Swap strategy identifier when the 3-step `.incoming`/`.previous` fallback was used.
pub const STRATEGY_RENAME_FALLBACK: &str = "rename_fallback";
/// Swap strategy identifier when installing into a previously empty target path.
pub const STRATEGY_FRESH_INSTALL: &str = "fresh_install";

/// Custom fault site name firing before `renamex_np(RENAME_SWAP)` in [`swap`].
pub const FAULT_SWAP_EXCHANGE: &str = "swap_exchange";
/// Custom fault site name firing before moving `.incoming` into `live_path` in the 3-step path.
pub const FAULT_SWAP_THREE_STEP_PLACE_NEW: &str = "swap_three_step_place_new";
/// Custom fault site name firing before restoring the displaced bundle in [`rollback`].
pub const FAULT_ROLLBACK_RENAME: &str = "rollback_rename";

static SWAP_SEQ: AtomicU64 = AtomicU64::new(1);

#[link(name = "CoreServices", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" {
    fn LSRegisterURL(in_url: *const c_void, in_update: u8) -> i32;
}

/// Allocates a monotonic process-local sequence number for swap sibling directories.
pub fn next_swap_seq() -> u64 {
    SWAP_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Returns current monotonic time in nanoseconds via `clock_gettime(CLOCK_MONOTONIC)`.
#[allow(unsafe_code)]
fn monotonic_now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 && ts.tv_sec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec.max(0) as u64)
    } else {
        0
    }
}

/// Atomically exchanges two filesystem paths on the same volume via `renamex_np(RENAME_SWAP)`.
#[allow(unsafe_code)]
pub fn renamex_swap(from: &Path, to: &Path) -> io::Result<()> {
    let from_c = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let to_c = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination path contains NUL")
    })?;
    // SAFETY: `from_c` and `to_c` are valid NUL-terminated POSIX paths for the syscall duration.
    if unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn is_swap_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
    )
}

/// Moves a `.app` bundle across directories, falling back to `/usr/bin/ditto` when crossing
/// filesystem volumes (`EXDEV`).
pub fn move_bundle(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::rename(from, to) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            let status = Command::new("/usr/bin/ditto").arg(from).arg(to).status()?;
            if !status.success() {
                std::fs::remove_dir_all(to).ok();
                return Err(io::Error::other("ditto failed across volumes"));
            }
            std::fs::remove_dir_all(from)
        }
        other => other,
    }
}

/// Refreshes Launch Services' registration database for `dest` (`in_update = 1`).
#[allow(unsafe_code)]
pub fn ls_register_url(dest: &Path) -> i32 {
    let Some(path_str) = dest.to_str() else {
        return -50;
    };
    autoreleasepool(|| {
        let Some(url) = NSURL::file_url_with_path_is_directory(&NSString::from_str(path_str), true) else { return -50 };
        // SAFETY: `NSURL` is toll-free bridged to `CFURLRef`; `in_update = 1` forces Launch
        // Services to re-index the swapped bundle immediately.
        unsafe { LSRegisterURL(url.as_ptr().cast_const().cast::<c_void>(), 1) }
    })
}

/// Canonicalizes a bundle path if it exists, falling back to the lexical path.
pub fn normalize_bundle_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Lists PIDs of running `NSWorkspace` applications registered at `bundle_path`.
#[allow(unsafe_code)]
pub fn running_bundle_pids(bundle_path: &Path) -> Vec<i32> {
    let target = normalize_bundle_path(bundle_path);
    autoreleasepool(|| {
        let workspace = NSWorkspace::shared_workspace();
        // SAFETY: `runningApplications` returns an autoreleased `NSArray<NSRunningApplication>`.
        let apps_raw: *mut NSArray = unsafe { msg_send![&workspace, runningApplications] };
        // SAFETY: `apps_raw` is null or a live `NSArray` returned by `NSWorkspace`.
        let apps = unsafe { Retained::retain_raw(apps_raw) };
        let Some(apps) = apps else {
            return Vec::new();
        };
        let mut pids = Vec::new();
        for idx in 0..apps.count() {
            let Some(raw_app) = apps.object_at_index(idx) else {
                continue;
            };
            // SAFETY: `NSWorkspace.runningApplications` contains only `NSRunningApplication` items.
            let app: Retained<NSRunningApplication> = unsafe { raw_app.cast() };
            let pid = app.process_identifier();
            if pid <= 0 {
                continue;
            }
            let Some(url) = app.bundle_url() else {
                continue;
            };
            let Some(path) = url.path() else { continue };
            if normalize_bundle_path(Path::new(&path.to_string_utf8())) == target {
                pids.push(pid);
            }
        }
        pids
    })
}

/// Returns `true` when at least one `NSRunningApplication` is registered at `bundle_path`.
pub fn is_bundle_running(bundle_path: &Path) -> bool {
    !running_bundle_pids(bundle_path).is_empty()
}

#[allow(unsafe_code)]
fn open_ready_watch(dir: &Path) -> Option<(OwnedFd, OwnedFd)> {
    let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let oflag = libc::O_EVTONLY | libc::O_CLOEXEC;
    // SAFETY: `c_path` is NUL-terminated; `O_EVTONLY | O_CLOEXEC` takes no mode argument.
    let raw_dir = retry_libc_eintr(|| unsafe { libc::open(c_path.as_ptr(), oflag) }).ok()?;
    // SAFETY: `raw_dir >= 0` is uniquely owned; `kqueue(2)` returns a new fd or `-1`.
    let (dir_fd, kq) = unsafe {
        let dir_fd = OwnedFd::from_raw_fd(raw_dir);
        let raw_kq = libc::kqueue();
        if raw_kq < 0 { return None; }
        (dir_fd, OwnedFd::from_raw_fd(raw_kq))
    };
    let change = libc::kevent {
        ident: dir_fd.as_raw_fd() as libc::uintptr_t, filter: libc::EVFILT_VNODE,
        flags: libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT,
        fflags: libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_RENAME
            | libc::NOTE_ATTRIB | libc::NOTE_DELETE | libc::NOTE_REVOKE,
        data: 0, udata: std::ptr::null_mut(),
    };
    let mut receipt = change;
    // SAFETY: `kq` is open; `change` and `receipt` are distinct valid `kevent` entries.
    let n = retry_libc_eintr(|| unsafe {
        libc::kevent(kq.as_raw_fd(), &raw const change, 1, &raw mut receipt, 1, std::ptr::null())
    }).ok()?;
    (n > 0 && ((receipt.flags & libc::EV_ERROR) == 0 || receipt.data == 0)).then_some((kq, dir_fd))
}

#[allow(unsafe_code)]
fn wait_ready_watch(kq: &OwnedFd, rem_ns: u64) -> bool {
    const DROP: u32 = libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE;
    let ts = libc::timespec {
        tv_sec: (rem_ns / 1_000_000_000).min(libc::time_t::MAX as u64) as libc::time_t,
        tv_nsec: (rem_ns % 1_000_000_000) as libc::c_long,
    };
    // SAFETY: `libc::kevent` is a plain C struct; `kq` is open and `ev`/`ts` are valid.
    let (n, ev) = unsafe {
        let mut ev: libc::kevent = std::mem::zeroed();
        let n = libc::kevent(kq.as_raw_fd(), std::ptr::null(), 0, &raw mut ev, 1, &raw const ts);
        (n, ev)
    };
    if n < 0 { return io::Error::last_os_error().raw_os_error() == Some(libc::EINTR); }
    n == 0 || ((ev.flags & libc::EV_ERROR) == 0 && (ev.fflags & DROP) == 0)
}

/// Waits on `ready_dir` via `kqueue` (`EVFILT_VNODE`) for a `$RUNE_READY_DIR/<bundle_id>.<pid>`
/// readiness receipt within `timeout`, falling back to 5 ms sleeps on setup/watch failure.
pub fn poll_ready_receipt(
    ready_dir: &Path,
    bundle_id: &str,
    expected_pid: Option<u32>,
    timeout: Duration,
) -> Option<PathBuf> {
    let prefix = format!("{}.", bundle_id.replace(['/', '\\'], "_"));
    let start_ns = monotonic_now_ns();
    let timeout_ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
    // Arm the watch before scanning so receipts created during registration cannot be missed.
    let mut watch = if timeout_ns > 0 { open_ready_watch(ready_dir) } else { None };
    loop {
        if let Some(pid) = expected_pid {
            let candidate = ready_dir.join(format!("{prefix}{pid}"));
            if candidate.is_file() { return Some(candidate); }
        } else if let Ok(entries) = std::fs::read_dir(ready_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(name_str) = name.to_str()
                    && let Some(pid_part) = name_str.strip_prefix(&prefix)
                    && !pid_part.is_empty() && pid_part.bytes().all(|b| b.is_ascii_digit())
                    && entry.file_type().is_ok_and(|ft| ft.is_file())
                { return Some(entry.path()); }
            }
        }
        let rem_ns = timeout_ns.saturating_sub(monotonic_now_ns().saturating_sub(start_ns));
        if rem_ns == 0 { return None; }
        if let Some((kq, _)) = watch.as_ref() {
            if !wait_ready_watch(kq, rem_ns) { watch = None; }
        } else {
            std::thread::sleep(Duration::from_millis(5).min(Duration::from_nanos(rem_ns)));
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_swap_exchange_fault() -> Option<io::Error> {
    use crate::fault::{FaultAction, FaultSite, check_site};

    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::BeforeSwap) {
        return Some(io::Error::other(msg));
    }
    if let Some(FaultAction::Fail(msg)) =
        check_site(&FaultSite::Custom(FAULT_SWAP_EXCHANGE.to_owned()))
    {
        if msg.contains("ENOTSUP") {
            return Some(io::Error::from_raw_os_error(libc::ENOTSUP));
        }
        return Some(io::Error::other(msg));
    }
    None
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_swap_exchange_fault() -> Option<io::Error> {
    None
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_three_step_place_fault() -> Option<io::Error> {
    use crate::fault::{FaultAction, FaultSite, check_site};

    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::Custom(
        FAULT_SWAP_THREE_STEP_PLACE_NEW.to_owned(),
    )) {
        return Some(io::Error::other(msg));
    }
    None
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_three_step_place_fault() -> Option<io::Error> {
    None
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_rollback_fault() -> Option<io::Error> {
    use crate::fault::{FaultAction, FaultSite, check_site};

    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::RollbackFail) {
        return Some(io::Error::other(msg));
    }
    if let Some(FaultAction::Fail(msg)) =
        check_site(&FaultSite::Custom(FAULT_ROLLBACK_RENAME.to_owned()))
    {
        if msg.contains("ENOTSUP") {
            return Some(io::Error::from_raw_os_error(libc::ENOTSUP));
        }
        return Some(io::Error::other(msg));
    }
    None
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_rollback_fault() -> Option<io::Error> {
    None
}

/// Atomically swaps `staged_path` into `live_path` via `renamex_np(RENAME_SWAP)`, falling back
/// to a 3-step `.incoming`/`.previous` sibling rename only when the volume returns `ENOTSUP`.
///
/// Leaves the displaced previous bundle at [`SwapHandle::backup_path`] until [`commit`] or
/// [`rollback`] runs.
pub fn swap(live_path: &Path, staged_path: &Path) -> Result<SwapHandle, UpdateError> {
    let parent = live_path
        .parent()
        .ok_or_else(|| UpdateError::handoff("app bundle has no parent directory"))?;
    let name = live_path
        .file_name()
        .ok_or_else(|| UpdateError::handoff("app bundle has no file name"))?
        .to_string_lossy();
    let seq = next_swap_seq();
    let pid = std::process::id();
    let incoming = parent.join(format!(".{name}.incoming-{pid}-{seq}"));
    if std::fs::symlink_metadata(&incoming).is_ok() {
        return Err(UpdateError::handoff(format!(
            "unexpected path already exists at {}",
            incoming.display()
        )));
    }

    move_bundle(staged_path, &incoming).map_err(|e| {
        UpdateError::handoff(format!(
            "could not stage update in {}: {e}",
            parent.display()
        ))
    })?;

    // Fresh install into an empty destination path (e.g. `rune bundle --install` first time).
    if std::fs::symlink_metadata(live_path).is_err() {
        if let Some(err) = check_swap_exchange_fault() {
            move_bundle(&incoming, staged_path).ok();
            return Err(UpdateError::handoff(format!(
                "could not install bundle into place: {err}"
            )));
        }
        if let Err(err) = move_bundle(&incoming, live_path) {
            move_bundle(&incoming, staged_path).ok();
            return Err(UpdateError::handoff(format!(
                "could not move bundle into place: {err}"
            )));
        }
        return Ok(SwapHandle {
            live_path: live_path.to_path_buf(),
            staged_path: staged_path.to_path_buf(),
            backup_path: PathBuf::new(),
            strategy: STRATEGY_FRESH_INSTALL,
        });
    }

    let swap_res = match check_swap_exchange_fault() {
        Some(err) => Err(err),
        None => renamex_swap(&incoming, live_path),
    };

    match swap_res {
        Ok(()) => Ok(SwapHandle {
            live_path: live_path.to_path_buf(),
            staged_path: staged_path.to_path_buf(),
            backup_path: incoming,
            strategy: STRATEGY_RENAME_SWAP,
        }),
        Err(e) if is_swap_unsupported(&e) => {
            let outgoing = parent.join(format!(".{name}.previous-{pid}-{seq}"));
            if std::fs::symlink_metadata(&outgoing).is_ok() {
                move_bundle(&incoming, staged_path).ok();
                return Err(UpdateError::handoff(format!(
                    "unexpected path already exists at {}",
                    outgoing.display()
                )));
            }
            if let Err(err) = move_bundle(live_path, &outgoing) {
                move_bundle(&incoming, staged_path).ok();
                return Err(UpdateError::handoff(format!(
                    "could not move current app aside: {err}"
                )));
            }
            let place_res = match check_three_step_place_fault() {
                Some(err) => Err(err),
                None => move_bundle(&incoming, live_path),
            };
            if let Err(err) = place_res {
                let restore_res = move_bundle(&outgoing, live_path);
                let restage_err = move_bundle(&incoming, staged_path).err();
                if restage_err.is_some() {
                    std::fs::remove_dir_all(&incoming).ok();
                }
                let mut msg = format!("could not move update into place: {err}");
                let restore_failed = if let Err(restore_err) = restore_res {
                    msg.push_str(&format!(
                        "; failed to restore previous bundle from {}: {restore_err}",
                        outgoing.display()
                    ));
                    true
                } else {
                    false
                };
                if let Some(re_err) = restage_err {
                    msg.push_str(&format!("; failed to return staged bundle: {re_err}"));
                }
                return Err(if restore_failed {
                    UpdateError::rollback_failed(msg)
                } else {
                    UpdateError::handoff(msg)
                });
            }
            Ok(SwapHandle {
                live_path: live_path.to_path_buf(),
                staged_path: staged_path.to_path_buf(),
                backup_path: outgoing,
                strategy: STRATEGY_RENAME_FALLBACK,
            })
        }
        Err(e) => {
            let mut msg = format!("could not atomically swap update into place: {e}");
            if let Err(re_err) = move_bundle(&incoming, staged_path) {
                msg.push_str(&format!("; failed to restore staged bundle: {re_err}"));
            }
            Err(UpdateError::handoff(msg))
        }
    }
}

/// Finalizes a verified swap by removing the displaced backup bundle and refreshing Launch
/// Services registration for [`SwapHandle::live_path`].
pub fn commit(handle: &SwapHandle) -> Result<(), UpdateError> {
    if !handle.backup_path.as_os_str().is_empty()
        && std::fs::symlink_metadata(&handle.backup_path).is_ok()
    {
        std::fs::remove_dir_all(&handle.backup_path).map_err(|e| {
            UpdateError::io(format!(
                "could not remove displaced bundle {}: {e}",
                handle.backup_path.display()
            ))
        })?;
    }
    let _ = ls_register_url(&handle.live_path);
    Ok(())
}

/// Reverses an uncommitted swap by restoring [`SwapHandle::backup_path`] back into
/// [`SwapHandle::live_path`] via `renamex_np(RENAME_SWAP)` (or a 3-step rename fallback), then
/// removing the failed replacement and refreshing Launch Services.
pub fn rollback(handle: &SwapHandle) -> Result<(), UpdateError> {
    let fault_err = check_rollback_fault();
    if let Some(ref err) = fault_err
        && !is_swap_unsupported(err)
    {
        return Err(UpdateError::handoff(format!("rollback swap failed: {err}")));
    }

    if handle.backup_path.as_os_str().is_empty() {
        if std::fs::symlink_metadata(&handle.live_path).is_ok() {
            std::fs::remove_dir_all(&handle.live_path).map_err(|e| {
                UpdateError::handoff(format!("rollback could not remove fresh bundle: {e}"))
            })?;
        }
        return Ok(());
    }

    let swap_res = match fault_err {
        Some(err) => Err(err),
        None => renamex_swap(&handle.backup_path, &handle.live_path),
    };

    match swap_res {
        Ok(()) => {
            std::fs::remove_dir_all(&handle.backup_path).ok();
            let _ = ls_register_url(&handle.live_path);
            Ok(())
        }
        Err(e) if is_swap_unsupported(&e) => {
            let parent = handle
                .live_path
                .parent()
                .ok_or_else(|| UpdateError::handoff("app bundle has no parent directory"))?;
            let name = handle
                .live_path
                .file_name()
                .ok_or_else(|| UpdateError::handoff("app bundle has no file name"))?
                .to_string_lossy();
            let seq = next_swap_seq();
            let failed = parent.join(format!(".{name}.failed-{}-{seq}", std::process::id()));
            move_bundle(&handle.live_path, &failed).map_err(|err| {
                UpdateError::handoff(format!(
                    "rollback could not move failed bundle aside: {err}"
                ))
            })?;
            if let Err(err) = move_bundle(&handle.backup_path, &handle.live_path) {
                let mut msg = format!("rollback could not restore previous bundle: {err}");
                if let Err(reput_err) = move_bundle(&failed, &handle.live_path) {
                    msg.push_str(&format!(
                        "; failed to put {} back at {}: {reput_err}",
                        failed.display(),
                        handle.live_path.display()
                    ));
                }
                return Err(UpdateError::handoff(msg));
            }
            std::fs::remove_dir_all(&failed).ok();
            let _ = ls_register_url(&handle.live_path);
            Ok(())
        }
        Err(e) => Err(UpdateError::handoff(format!("rollback swap failed: {e}"))),
    }
}

#[derive(Debug)]
enum DestDirLockInner {
    File {
        _parent_shared: std::fs::File,
        _lock: super::InstallLock,
    },
    Dir {
        _file: std::fs::File,
    },
}

/// Destination-specific exclusive install lock for macOS `.app` swaps, shared across
/// `MacPlatform::apply_sync`, `macos::supervisor::run_supervisor`, and `BundleTx::acquire_lock`.
///
/// Participates in one mutually-exclusive `flock(2)` protocol over the canonicalized parent
/// directory and a per-destination lock file:
/// - **Normal path:** takes `LOCK_SH` on `dest.parent()` (`O_RDONLY | O_DIRECTORY | O_NOFOLLOW |
///   O_CLOEXEC`, `fstat == lstat`) plus `LOCK_EX` on `/tmp/rune-install-<hex16>.lock` hashed from
///   `(parent_dev, parent_ino, dest_file_name)`. Unrelated bundles sharing `/Applications` both
///   hold `LOCK_SH` on the parent and distinct per-destination `LOCK_EX` files (zero contention),
///   while separate admin accounts targeting the same `.app` serialize with zero dotfiles inside
///   `/Applications`.
/// - **Fallback path:** if `/tmp` lock creation hits a symlink/squat/permission error (never
///   lock-busy `Handoff` contention), releases `LOCK_SH` and acquires `LOCK_EX` on `dest.parent()`,
///   which is strictly mutually exclusive with every normal-path `LOCK_SH` holder in both
///   directions.
#[derive(Debug)]
pub struct DestDirLock {
    dir: PathBuf,
    _inner: DestDirLockInner,
}

impl DestDirLock {
    /// Acquires an exclusive destination-specific install lock for `dest`.
    pub fn acquire(dest: &Path, blocking: bool) -> Result<Self, UpdateError> {
        Self::acquire_in_lock_dir(dest, Path::new("/tmp"), blocking)
    }

    /// Test-hook variant allowing deterministic fallback testing against a sandbox lock directory
    /// without mutating `/tmp`.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn acquire_with_lock_dir(
        dest: &Path,
        lock_dir: &Path,
        blocking: bool,
    ) -> Result<Self, UpdateError> {
        Self::acquire_in_lock_dir(dest, lock_dir, blocking)
    }

    fn acquire_in_lock_dir(
        dest: &Path,
        lock_dir: &Path,
        blocking: bool,
    ) -> Result<Self, UpdateError> {
        let (canon_parent, dir_file, parent_id) = open_verified_parent_dir(dest)?;

        if let Some(dest_name) = dest.file_name().filter(|n| !n.is_empty()) {
            flock_file(&dir_file, false, blocking, &canon_parent)?;
            let lock_name = dest_lock_filename(&canon_parent, Some(parent_id), dest_name);
            match super::InstallLock::acquire_in_dir(lock_dir, &lock_name, blocking) {
                Ok(file_lock) => {
                    return Ok(Self {
                        dir: canon_parent,
                        _inner: DestDirLockInner::File {
                            _parent_shared: dir_file,
                            _lock: file_lock,
                        },
                    });
                }
                Err(err) if matches!(err.kind(), crate::model::UpdateErrorKind::Handoff(_)) => {
                    return Err(err);
                }
                Err(_) => {
                    // Release LOCK_SH before taking LOCK_EX so simultaneous fallback callers
                    // cannot deadlock on a shared->exclusive flock upgrade.
                    unlock_file(&dir_file, &canon_parent)?;
                }
            }
        }

        flock_file(&dir_file, true, blocking, &canon_parent)?;
        Ok(Self {
            dir: canon_parent,
            _inner: DestDirLockInner::Dir { _file: dir_file },
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

fn dest_lock_filename(
    canon_parent: &Path,
    parent_id: Option<(u64, u64)>,
    dest_name: &std::ffi::OsStr,
) -> String {
    #[cfg(feature = "sha")]
    {
        use rune_sha::Sha256;

        let mut hasher = Sha256::new();
        hasher.update(b"rune-macos-dest-lock-v1\0");
        if let Some((dev, ino)) = parent_id {
            hasher.update(b"id\0");
            hasher.update(dev.to_le_bytes());
            hasher.update(ino.to_le_bytes());
        } else {
            hasher.update(b"path\0");
            hasher.update(canon_parent.as_os_str().as_bytes());
        }
        hasher.update(b"\0");
        hasher.update(dest_name.as_bytes());
        let digest = hasher.finalize();
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut hex16 = String::with_capacity(16);
        for &b in &digest[..8] {
            hex16.push(HEX[(b >> 4) as usize] as char);
            hex16.push(HEX[(b & 0x0f) as usize] as char);
        }
        format!("rune-install-{hex16}.lock")
    }
    #[cfg(not(feature = "sha"))]
    {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(&mut hash, b"rune-macos-dest-lock-v1\0");
        if let Some((dev, ino)) = parent_id {
            mix(&mut hash, b"id\0");
            mix(&mut hash, &dev.to_le_bytes());
            mix(&mut hash, &ino.to_le_bytes());
        } else {
            mix(&mut hash, b"path\0");
            mix(&mut hash, canon_parent.as_os_str().as_bytes());
        }
        mix(&mut hash, b"\0");
        mix(&mut hash, dest_name.as_bytes());
        format!("rune-install-{hash:016x}.lock")
    }
}

#[allow(unsafe_code)]
fn open_verified_parent_dir(
    dest: &Path,
) -> Result<(PathBuf, std::fs::File, (u64, u64)), UpdateError> {
    use std::os::unix::fs::MetadataExt as _;

    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if std::fs::symlink_metadata(parent).is_err() {
        std::fs::create_dir_all(parent).map_err(|e| {
            UpdateError::io(format!(
                "creating lock parent directory {}: {e}",
                parent.display()
            ))
        })?;
    }
    // Canonicalize first so macOS `/tmp` -> `/private/tmp` and `/var` -> `/private/var`
    // symlinks resolve to a real directory path before opening with `O_NOFOLLOW`.
    let canon_parent = std::fs::canonicalize(parent).map_err(|e| {
        UpdateError::io(format!(
            "resolving lock parent directory {}: {e}",
            parent.display()
        ))
    })?;
    let c_parent = CString::new(canon_parent.as_os_str().as_bytes()).map_err(|_| {
        UpdateError::io(format!(
            "lock parent directory path contains NUL: {}",
            canon_parent.display()
        ))
    })?;
    let raw_fd = retry_libc_eintr(|| {
        // SAFETY: `c_parent` is a valid NUL-terminated path opened read-only as a directory.
        unsafe {
            libc::open(
                c_parent.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        }
    })
    .map_err(|e| {
        UpdateError::io(format!(
            "opening install lock directory {}: {e}",
            canon_parent.display()
        ))
    })?;
    // SAFETY: `raw_fd >= 0` was freshly returned by `open(2)` and is uniquely owned here.
    let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
    let fd_meta = retry_io_eintr(|| file.metadata()).map_err(|e| {
        UpdateError::io(format!(
            "fstat install lock directory {}: {e}",
            canon_parent.display()
        ))
    })?;
    let path_meta = retry_io_eintr(|| std::fs::symlink_metadata(&canon_parent)).map_err(|e| {
        UpdateError::io(format!(
            "lstat install lock directory {}: {e}",
            canon_parent.display()
        ))
    })?;
    if !fd_meta.is_dir()
        || !path_meta.file_type().is_dir()
        || fd_meta.dev() != path_meta.dev()
        || fd_meta.ino() != path_meta.ino()
    {
        return Err(UpdateError::verification(format!(
            "install lock directory inode mismatch or symlink detected at {}",
            canon_parent.display()
        )));
    }
    Ok((canon_parent, file, (fd_meta.dev(), fd_meta.ino())))
}

#[allow(unsafe_code)]
fn flock_file(
    file: &std::fs::File,
    exclusive: bool,
    blocking: bool,
    path: &Path,
) -> Result<(), UpdateError> {
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    let op = if blocking { mode } else { mode | libc::LOCK_NB };
    // SAFETY: `file` owns the live directory descriptor passed to `flock(2)`.
    retry_libc_eintr(|| unsafe { libc::flock(file.as_raw_fd(), op) }).map_err(|e| {
        UpdateError::handoff(format!(
            "acquiring install directory lock {}: {e}",
            path.display()
        ))
    })?;
    Ok(())
}

#[allow(unsafe_code)]
fn unlock_file(file: &std::fs::File, path: &Path) -> Result<(), UpdateError> {
    // SAFETY: `file` owns the live directory descriptor passed to `flock(LOCK_UN)`.
    retry_libc_eintr(|| unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) }).map_err(|e| {
        UpdateError::io(format!(
            "releasing shared install directory lock {}: {e}",
            path.display()
        ))
    })?;
    Ok(())
}
fn retry_io_eintr<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

fn retry_libc_eintr(mut op: impl FnMut() -> libc::c_int) -> io::Result<libc::c_int> {
    loop {
        let rc = op();
        if rc >= 0 {
            return Ok(rc);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(err);
    }
}
