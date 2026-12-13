//! Windows transactional bundle swap (`BundleTx`) and reparse-safe retirement primitives.
//!
//! Preferred path (`SwapMode::Transacted`): KTM `CreateTransaction` + `MoveFileTransactedW`
//! commits both directory renames atomically so `live_path` is never absent.
//!
//! Runtime fallback (`SwapMode::Plain`): on ReFS / exFAT / FAT32 / TxF-disabled volumes
//! (`tx_not_supported`), drives [`crate::handoff::windows::step_plain_swap`] (`MoveOldAside` ->
//! `PlaceNew`, rolling back via `RestoreOld` on failure).
//!
//! Handle-bound deletion (`unlink_node`, `remove_file_safe`) opens every file and directory with
//! `FILE_FLAG_OPEN_REPARSE_POINT`, rejects junctions/symlinks on the live handle, clears
//! `FILE_ATTRIBUTE_READONLY` via `SetFileInformationByHandle(FileBasicInfo)`, guards a bundle's
//! primary executable with exclusive `GENERIC_WRITE | DELETE` (`share = 0`) so a mapped `.exe`
//! fails fast intact, and unlinks via `FileDispositionInfo`.

use std::ffi::OsString;
use std::os::windows::{
    ffi::{OsStrExt as _, OsStringExt as _},
    io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, io, mem, ptr};

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION,
        ERROR_LOCK_VIOLATION, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED, ERROR_NOT_SUPPORTED_ON_DAX,
        ERROR_RM_DISCONNECTED, ERROR_RM_NOT_ACTIVE, ERROR_SHARING_VIOLATION,
        ERROR_TRANSACTED_MAPPING_UNSUPPORTED_REMOTE, ERROR_TRANSACTIONAL_OPEN_NOT_ALLOWED,
        ERROR_TRANSACTIONMANAGER_NOT_FOUND, ERROR_TRANSACTIONMANAGER_NOT_ONLINE,
        ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CommitTransaction, CreateFileTransactedW, CreateFileW,
        CreateTransaction, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
        FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileDispositionInfo,
        FileIdBothDirectoryInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        MoveFileTransactedW, OPEN_EXISTING, SetFileInformationByHandle,
    },
};

use crate::handoff::windows::{
    PlainSwapEffect, PlainSwapEvent, PlainSwapState, PublishFailure, step_plain_swap,
};
use crate::model::UpdateError;

use super::SwapHandle;

/// `FaultSite::Custom` key simulating KTM / TxF unsupported errors (`ReFS` / `exFAT` / policy).
pub const FAULT_WIN_TXF_UNSUPPORTED: &str = "win_txf_unsupported";
/// `FaultSite::Custom` key injecting a failure or crash at `PlainSwapEffect::PlaceNew`.
pub const FAULT_SWAP_THREE_STEP_PLACE_NEW: &str = "swap_three_step_place_new";

static TX_SEQ: AtomicU64 = AtomicU64::new(1);

/// Active swap strategy chosen for a Windows directory publish or retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapMode {
    Transacted,
    Plain,
}

impl SwapMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Transacted => "transacted",
            Self::Plain => "plain-fallback",
        }
    }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// `ERROR_TRANSACTION_ALREADY_COMMITTED` (6705): indicates the transaction may already have
/// committed; must NEVER trigger a `Mode::Plain` fallback.
const ERROR_TRANSACTION_ALREADY_COMMITTED: u32 = 6705;

/// Returns `true` for Win32 error codes indicating KTM / TxF is unsupported, disabled, or
/// corrupt on the target volume (covering `6700..=6899` except `6705`
/// `ERROR_TRANSACTION_ALREADY_COMMITTED`).
pub fn tx_not_supported_code(code: u32) -> bool {
    if code == ERROR_TRANSACTION_ALREADY_COMMITTED {
        return false;
    }
    (6700..=6899).contains(&code)
        || matches!(
            code,
            ERROR_INVALID_FUNCTION
                | ERROR_NOT_SUPPORTED
                | ERROR_CALL_NOT_IMPLEMENTED
                | ERROR_NOT_SUPPORTED_ON_DAX
                | ERROR_TRANSACTIONMANAGER_NOT_FOUND
                | ERROR_TRANSACTIONMANAGER_NOT_ONLINE
                | ERROR_RM_NOT_ACTIVE
                | ERROR_RM_DISCONNECTED
                | ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE
                | ERROR_TRANSACTIONAL_OPEN_NOT_ALLOWED
                | ERROR_TRANSACTED_MAPPING_UNSUPPORTED_REMOTE
        )
}

/// Returns `true` only for explicit "KTM / TxF unsupported, disabled, or corrupt" errors.
pub fn tx_not_supported(err: &io::Error) -> bool {
    let Some(code) = err.raw_os_error().and_then(|c| u32::try_from(c).ok()) else {
        return false;
    };
    tx_not_supported_code(code)
}

#[cfg(any(test, feature = "test-hooks"))]
fn fault_txf_unsupported(at_create: bool) -> Option<io::Error> {
    let site = crate::fault::FaultSite::Custom(FAULT_WIN_TXF_UNSUPPORTED.to_owned());
    let action = crate::fault::check_site(&site)?;
    match action {
        crate::fault::FaultAction::Fail(ref detail) if detail.eq_ignore_ascii_case("create") => {
            at_create.then(|| io::Error::from_raw_os_error(ERROR_RM_NOT_ACTIVE as i32))
        }
        crate::fault::FaultAction::Fail(_) => {
            (!at_create).then(|| io::Error::from_raw_os_error(ERROR_NOT_SUPPORTED as i32))
        }
        _ => None,
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn fault_txf_unsupported(_at_create: bool) -> Option<io::Error> {
    None
}

/// RAII handle to a Kernel Transaction Manager (KTM) transaction; dropping before [`Self::commit`]
/// rolls back every enlisted operation automatically.
pub struct Transaction(OwnedHandle);

impl Transaction {
    #[allow(unsafe_code)]
    pub fn begin() -> io::Result<Self> {
        if let Some(err) = fault_txf_unsupported(true) {
            return Err(err);
        }
        // SAFETY: default transaction options with null optional pointers; dropping the owned
        // handle without committing rolls the transaction back.
        let h =
            unsafe { CreateTransaction(ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0, ptr::null()) };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateTransaction` succeeded and returned a valid owned handle.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(h) }))
    }

    #[allow(unsafe_code)]
    pub fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if let Some(err) = fault_txf_unsupported(false) {
            return Err(err);
        }
        let from_w = wide(from);
        let to_w = wide(to);
        // SAFETY: NUL-terminated UTF-16 paths and a live transaction handle; no progress callback.
        check(unsafe {
            MoveFileTransactedW(
                from_w.as_ptr(),
                to_w.as_ptr(),
                None,
                ptr::null(),
                0,
                self.0.as_raw_handle(),
            )
        })
    }

    #[allow(unsafe_code)]
    pub fn open_node(&self, path: &Path, access: u32, share: u32) -> io::Result<OwnedHandle> {
        if let Some(err) = fault_txf_unsupported(false) {
            return Err(err);
        }
        let path_w = wide(path);
        // SAFETY: NUL-terminated UTF-16 path and live transaction handle; `FILE_FLAG_OPEN_REPARSE_POINT`
        // refuses symlink/junction traversal and `FILE_FLAG_BACKUP_SEMANTICS` allows opening directories.
        let h = unsafe {
            CreateFileTransactedW(
                path_w.as_ptr(),
                access,
                share,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null_mut(),
                self.0.as_raw_handle(),
                ptr::null(),
                ptr::null(),
            )
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateFileTransactedW` succeeded and returned a valid owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(h) })
    }

    #[allow(unsafe_code)]
    pub fn commit(self) -> io::Result<()> {
        // SAFETY: `self.0` is an owned live transaction handle committed once before drop.
        check(unsafe { CommitTransaction(self.0.as_raw_handle()) })
    }
}

/// Opens a file or directory directly without following reparse points (junctions/symlinks).
#[allow(unsafe_code)]
pub fn open_plain(path: &Path, access: u32, share: u32) -> io::Result<OwnedHandle> {
    let path_w = wide(path);
    // SAFETY: NUL-terminated UTF-16 path; `FILE_FLAG_OPEN_REPARSE_POINT` refuses reparse traversal.
    let h = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            access,
            share,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `CreateFileW` succeeded and returned a valid owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}

pub fn open_node(
    tx: Option<&Transaction>,
    path: &Path,
    access: u32,
    share: u32,
) -> io::Result<OwnedHandle> {
    match tx {
        Some(tx) => tx.open_node(path, access, share),
        None => open_plain(path, access, share),
    }
}

#[allow(unsafe_code)]
pub fn handle_attrs(h: &OwnedHandle) -> io::Result<u32> {
    let mut info = mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // SAFETY: valid handle and writable `BY_HANDLE_FILE_INFORMATION` out-buffer.
    check(unsafe { GetFileInformationByHandle(h.as_raw_handle(), info.as_mut_ptr()) })?;
    // SAFETY: `GetFileInformationByHandle` succeeded and initialized `info`.
    Ok(unsafe { info.assume_init().dwFileAttributes })
}

#[allow(unsafe_code)]
pub fn clear_readonly(h: &OwnedHandle, attrs: u32) -> io::Result<()> {
    if attrs & FILE_ATTRIBUTE_READONLY == 0 {
        return Ok(());
    }
    let next = attrs & !FILE_ATTRIBUTE_READONLY;
    let info = FILE_BASIC_INFO {
        CreationTime: 0,
        LastAccessTime: 0,
        LastWriteTime: 0,
        ChangeTime: 0,
        FileAttributes: if next == 0 {
            FILE_ATTRIBUTE_NORMAL
        } else {
            next
        },
    };
    // SAFETY: valid open handle with `FILE_WRITE_ATTRIBUTES` access and sized `FILE_BASIC_INFO`.
    check(unsafe {
        SetFileInformationByHandle(
            h.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    })
}

#[allow(unsafe_code)]
pub fn mark_delete(h: &OwnedHandle) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: valid open handle with `DELETE` access and sized `FILE_DISPOSITION_INFO`.
    check(unsafe {
        SetFileInformationByHandle(
            h.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    })
}

#[allow(unsafe_code)]
fn read_dir_handle(h: &OwnedHandle) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    let mut buf = vec![0u64; 2048];
    let byte_len = buf.len() * size_of::<u64>();
    loop {
        // SAFETY: valid open directory handle and 8-byte-aligned buffer of `byte_len` bytes.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                h.as_raw_handle(),
                FileIdBothDirectoryInfo,
                buf.as_mut_ptr().cast(),
                byte_len as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(err);
        }
        // SAFETY: `buf` owns `byte_len` initialized bytes for the duration of this loop body.
        let bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), byte_len) };
        let mut off = 0usize;
        loop {
            if off + size_of::<FILE_ID_BOTH_DIR_INFO>() > bytes.len() {
                break;
            }
            // SAFETY: `off` is 8-byte aligned and within `bytes`.
            let entry = unsafe { &*(bytes.as_ptr().add(off).cast::<FILE_ID_BOTH_DIR_INFO>()) };
            let name_bytes = entry.FileNameLength as usize;
            let name_off = off + mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            if name_bytes > 0 && name_off + name_bytes <= bytes.len() && name_bytes % 2 == 0 {
                let units = name_bytes / 2;
                let mut wide_name = Vec::with_capacity(units);
                for i in 0..units {
                    wide_name.push(u16::from_le_bytes([
                        bytes[name_off + i * 2],
                        bytes[name_off + i * 2 + 1],
                    ]));
                }
                let name = OsString::from_wide(&wide_name);
                if name != "." && name != ".." {
                    names.push(name);
                }
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            let next = off.saturating_add(entry.NextEntryOffset as usize);
            if next <= off || next >= bytes.len() || next % align_of::<FILE_ID_BOTH_DIR_INFO>() != 0
            {
                break;
            }
            off = next;
        }
    }
    Ok(names)
}

fn open_exclusive_delete(tx: Option<&Transaction>, path: &Path) -> io::Result<Option<OwnedHandle>> {
    let h = match open_node(tx, path, GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES, 0) {
        Ok(h) => h,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let attr_h = match open_node(tx, path, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, 0)
            {
                Ok(h) => h,
                Err(e2) if e2.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(e),
            };
            let attrs = handle_attrs(&attr_h)?;
            if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other("not following an update reparse point"));
            }
            if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                return Err(io::Error::other(
                    "expected a regular file, found a directory",
                ));
            }
            if attrs & FILE_ATTRIBUTE_READONLY == 0 {
                return Err(e);
            }
            clear_readonly(&attr_h, attrs)?;
            drop(attr_h);
            match open_node(tx, path, GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES, 0) {
                Ok(h) => h,
                Err(e2) if e2.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e2) => return Err(e2),
            }
        }
        Err(e) => return Err(e),
    };
    let attrs = handle_attrs(&h)?;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("not following an update reparse point"));
    }
    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(io::Error::other(
            "expected a regular file, found a directory",
        ));
    }
    if attrs & FILE_ATTRIBUTE_READONLY != 0 {
        clear_readonly(&h, attrs)?;
    }
    Ok(Some(h))
}

/// Handle-bound, reparse-point-safe recursive delete. When `guard_exe` is `Some(name)` at the root,
/// that executable is opened with exclusive `GENERIC_WRITE | DELETE` (`share = 0`) and marked
/// deleted before any sibling file so a mapped executable fails fast leaving the bundle intact.
pub fn unlink_node(
    tx: Option<&Transaction>,
    path: &Path,
    guard_exe: Option<&str>,
) -> io::Result<()> {
    let base_access = DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
    let h = open_node(
        tx,
        path,
        base_access | FILE_WRITE_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
    )
    .or_else(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied {
            open_node(tx, path, base_access, FILE_SHARE_READ | FILE_SHARE_WRITE)
        } else {
            Err(e)
        }
    })?;
    let attrs = handle_attrs(&h)?;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("not following an update reparse point"));
    }
    if attrs & FILE_ATTRIBUTE_READONLY != 0 {
        clear_readonly(&h, attrs)?;
    }
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
        mark_delete(&h)?;
        return Ok(());
    }
    if let Some(exe_name) = guard_exe
        && let Some(exe_h) = open_exclusive_delete(tx, &path.join(exe_name))?
    {
        mark_delete(&exe_h)?;
        drop(exe_h);
    }
    for name in read_dir_handle(&h)? {
        if guard_exe.is_some_and(|exe| name.to_string_lossy().eq_ignore_ascii_case(exe)) {
            continue;
        }
        unlink_node(tx, &path.join(name), None)?;
    }
    mark_delete(&h)
}

/// Handle-bound, reparse-point-safe single-file deletion (`share = 0` so mapped `.exe`/`.dll`
/// files fail fast without altering anything).
pub fn remove_file_safe(path: &Path) -> io::Result<()> {
    if let Some(h) = open_exclusive_delete(None, path)? {
        mark_delete(&h)?;
    }
    Ok(())
}

/// Runs the non-transacted two-step directory swap driven by [`step_plain_swap`].
pub fn publish_plain_with_status(
    root: &Path,
    stage: &Path,
    previous: &Path,
) -> Result<(), (io::Error, PublishFailure)> {
    let mut state = PlainSwapState::Staged;
    let mut event = PlainSwapEvent::Begin;
    let mut last_io: Option<io::Error> = None;
    loop {
        match step_plain_swap(&mut state, event) {
            PlainSwapEffect::MoveOldAside => match fs::rename(root, previous) {
                Ok(()) => event = PlainSwapEvent::OldMovedAside,
                Err(e) => {
                    let msg = e.to_string();
                    last_io = Some(e);
                    event = PlainSwapEvent::MoveOldFailed(msg);
                }
            },
            PlainSwapEffect::PlaceNew => {
                #[cfg(any(test, feature = "test-hooks"))]
                if let Some(act) = crate::fault::check_site(&crate::fault::FaultSite::Custom(
                    FAULT_SWAP_THREE_STEP_PLACE_NEW.to_owned(),
                )) {
                    match act {
                        crate::fault::FaultAction::Crash(code) => {
                            return Err((
                                io::Error::other(format!(
                                    "injected crash ({code}) between MoveOldAside and PlaceNew"
                                )),
                                PublishFailure::Unrestored,
                            ));
                        }
                        crate::fault::FaultAction::Fail(msg) => {
                            last_io = Some(io::Error::other(msg.clone()));
                            event = PlainSwapEvent::PlaceNewFailed(msg);
                            continue;
                        }
                        _ => {}
                    }
                }
                match fs::rename(stage, root) {
                    Ok(()) => event = PlainSwapEvent::NewPlaced,
                    Err(e) => {
                        let msg = e.to_string();
                        last_io = Some(e);
                        event = PlainSwapEvent::PlaceNewFailed(msg);
                    }
                }
            }
            PlainSwapEffect::RestoreOld => match restore_previous_retrying(previous, root) {
                Ok(()) => event = PlainSwapEvent::OldRestored,
                Err(e) => event = PlainSwapEvent::RestoreFailed(e.to_string()),
            },
            PlainSwapEffect::DoneCommitted => return Ok(()),
            PlainSwapEffect::DoneRolledBack { reason } => {
                let err = last_io.unwrap_or_else(|| io::Error::other(reason));
                return Err((err, PublishFailure::Restored));
            }
            PlainSwapEffect::DoneFailed {
                reason,
                rollback_error,
            } => {
                let base = last_io.unwrap_or_else(|| io::Error::other(reason));
                let Some(rb) = rollback_error else {
                    return Err((base, PublishFailure::Unchanged));
                };
                let msg = format!(
                    "{base}; rollback also failed ({rb}); previous bundle remains at {}",
                    previous.display()
                );
                return Err((io::Error::new(base.kind(), msg), PublishFailure::Unrestored));
            }
            PlainSwapEffect::Unexpected { reason } => {
                return Err((io::Error::other(reason), PublishFailure::Unrestored));
            }
        }
    }
}

/// Atomically publishes `stage` into `root`, moving the previous `root` aside to `previous`.
pub fn publish_dir(
    root: &Path,
    stage: &Path,
    previous: &Path,
) -> Result<SwapMode, (io::Error, PublishFailure)> {
    let tx = match Transaction::begin() {
        Ok(tx) => tx,
        Err(e) if tx_not_supported(&e) => {
            return publish_plain_with_status(root, stage, previous).map(|()| SwapMode::Plain);
        }
        Err(e) => return Err((e, PublishFailure::Unchanged)),
    };
    if let Err(e) = tx.rename(root, previous) {
        drop(tx);
        if tx_not_supported(&e) && root.exists() && stage.exists() {
            return publish_plain_with_status(root, stage, previous).map(|()| SwapMode::Plain);
        }
        return Err((e, PublishFailure::Unchanged));
    }
    if let Err(e) = tx.rename(stage, root) {
        drop(tx);
        return Err((e, PublishFailure::Unchanged));
    }
    tx.commit()
        .map(|()| SwapMode::Transacted)
        .map_err(|e| (e, PublishFailure::Unchanged))
}

/// Retires `old` inside a KTM transaction, falling back to plain handle-bound deletion on
/// volumes without TxF support (never falling back after an ambiguous `CommitTransaction`).
pub fn retire_dir(old: &Path, guard_exe: Option<&str>) -> io::Result<SwapMode> {
    let tx = match Transaction::begin() {
        Ok(tx) => tx,
        Err(e) if tx_not_supported(&e) => {
            return unlink_node(None, old, guard_exe).map(|()| SwapMode::Plain);
        }
        Err(e) => return Err(e),
    };
    if let Err(e) = unlink_node(Some(&tx), old, guard_exe) {
        drop(tx);
        if tx_not_supported(&e) && old.exists() {
            return unlink_node(None, old, guard_exe).map(|()| SwapMode::Plain);
        }
        return Err(e);
    }
    tx.commit().map(|()| SwapMode::Transacted)
}

pub(crate) const RESTORE_TRIES: usize = 8;
fn is_transient_lock(err: &io::Error) -> bool {
    err.raw_os_error()
        .is_some_and(|c| c == ERROR_SHARING_VIOLATION as i32 || c == ERROR_LOCK_VIOLATION as i32)
}

pub(crate) fn is_transient_restore_err(err: &io::Error) -> bool {
    is_transient_lock(err)
        || err.kind() == io::ErrorKind::PermissionDenied
        || err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
}

pub(crate) fn retry_transient<T>(
    tries: usize,
    retryable: impl Fn(&io::Error) -> bool,
    mut op: impl FnMut() -> io::Result<T>,
    mut sleep: impl FnMut(std::time::Duration),
) -> io::Result<T> {
    let mut attempt = 0;
    loop {
        match op() {
            Err(e) if attempt + 1 < tries && retryable(&e) => {
                attempt += 1;
                sleep(std::time::Duration::from_millis(50));
            }
            res => return res,
        }
    }
}

fn restore_previous_retrying(previous: &Path, root: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-hooks"))]
    let mut attempt = 0u32;
    let rename = || {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            use crate::fault::{FaultAction, FaultSite, check_site};
            match check_site(&FaultSite::RollbackFail) {
                Some(FaultAction::Fail(m)) => return Err(io::Error::other(m)),
                Some(FaultAction::RetryThenSucceed { attempts }) if attempt < attempts => {
                    attempt += 1;
                    return Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION as i32));
                }
                _ => {}
            }
        }
        fs::rename(previous, root)
    };
    retry_transient(
        RESTORE_TRIES,
        is_transient_restore_err,
        rename,
        std::thread::sleep,
    )
}

/// Retires `old`, treating `NotFound` as success and retrying brief sharing/lock holds.
pub fn retire_dir_retrying(old: &Path, guard_exe: Option<&str>) -> io::Result<SwapMode> {
    let op = || match retire_dir(old, guard_exe) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(SwapMode::Plain),
        other => other,
    };
    retry_transient(3, is_transient_lock, op, std::thread::sleep)
}

fn backup_sibling(live_path: &Path) -> Result<PathBuf, UpdateError> {
    let parent = live_path.parent().ok_or_else(|| {
        UpdateError::io(format!(
            "live bundle path {} has no parent directory",
            live_path.display()
        ))
    })?;
    let name = live_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            UpdateError::io(format!(
                "live bundle path {} has no valid filename",
                live_path.display()
            ))
        })?;
    let seq = TX_SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{name}.tx-old-{}-{seq}", std::process::id())))
}

/// [`super::BundleTx`] Windows swap backend.
pub fn swap(live_path: &Path, staged_path: &Path) -> Result<SwapHandle, UpdateError> {
    let backup_path = backup_sibling(live_path)?;
    let strategy = if live_path.exists() {
        publish_dir(live_path, staged_path, &backup_path)
            .map_err(|(e, _)| {
                UpdateError::handoff(format!(
                    "Windows bundle swap into {} failed: {e}",
                    live_path.display()
                ))
            })?
            .label()
    } else {
        match Transaction::begin() {
            Ok(tx) => {
                if let Err(e) = tx.rename(staged_path, live_path) {
                    drop(tx);
                    if tx_not_supported(&e) && staged_path.exists() && !live_path.exists() {
                        fs::rename(staged_path, live_path).map_err(|err| {
                            UpdateError::handoff(format!(
                                "Windows fresh bundle placement into {} failed: {err}",
                                live_path.display()
                            ))
                        })?;
                        SwapMode::Plain.label()
                    } else {
                        return Err(UpdateError::handoff(format!(
                            "Windows transacted bundle placement into {} failed: {e}",
                            live_path.display()
                        )));
                    }
                } else {
                    tx.commit().map_err(|e| {
                        UpdateError::handoff(format!(
                            "Windows transacted bundle commit into {} failed: {e}",
                            live_path.display()
                        ))
                    })?;
                    SwapMode::Transacted.label()
                }
            }
            Err(e) if tx_not_supported(&e) => {
                fs::rename(staged_path, live_path).map_err(|err| {
                    UpdateError::handoff(format!(
                        "Windows fresh bundle placement into {} failed: {err}",
                        live_path.display()
                    ))
                })?;
                SwapMode::Plain.label()
            }
            Err(e) => {
                return Err(UpdateError::handoff(format!(
                    "creating KTM transaction for {} failed: {e}",
                    live_path.display()
                )));
            }
        }
    };
    Ok(SwapHandle {
        live_path: live_path.to_path_buf(),
        staged_path: staged_path.to_path_buf(),
        backup_path,
        strategy,
    })
}

/// [`super::BundleTx`] Windows commit backend: retires the displaced backup directory.
pub fn commit(handle: &SwapHandle) -> Result<(), UpdateError> {
    if !handle.backup_path.exists() {
        return Ok(());
    }
    retire_dir_retrying(&handle.backup_path, None).map_err(|e| {
        UpdateError::handoff(format!(
            "retiring Windows backup {}: {e}",
            handle.backup_path.display()
        ))
    })?;
    Ok(())
}

/// [`super::BundleTx`] Windows rollback backend: restores `backup_path` into `live_path`.
pub fn rollback(handle: &SwapHandle) -> Result<(), UpdateError> {
    if handle.backup_path.exists() {
        if handle.live_path.exists() {
            publish_dir(&handle.live_path, &handle.backup_path, &handle.staged_path).map_err(
                |(e, _)| {
                    UpdateError::handoff(format!(
                        "rolling back Windows swap at {}: {e}",
                        handle.live_path.display()
                    ))
                },
            )?;
        } else {
            fs::rename(&handle.backup_path, &handle.live_path).map_err(|e| {
                UpdateError::handoff(format!(
                    "restoring Windows backup {} to {}: {e}",
                    handle.backup_path.display(),
                    handle.live_path.display()
                ))
            })?;
        }
    } else if handle.live_path.exists() {
        fs::rename(&handle.live_path, &handle.staged_path).map_err(|e| {
            UpdateError::handoff(format!(
                "reverting fresh Windows install {}: {e}",
                handle.live_path.display()
            ))
        })?;
    }
    Ok(())
}
