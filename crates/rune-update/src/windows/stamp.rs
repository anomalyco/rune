//! Handle-bound O(1) Windows bundle stamps (`FileIdInfo` + byte length + `LastWriteTime` +
//! `ChangeTime`) and fail-closed swap identity matching.
//!
//! Avoids redundant full-file SHA-256 reads during the `--apply-update` supervisor swap on NTFS
//! and ReFS while failing closed to full [`BundleId`] SHA-256 verification whenever `FileIdInfo`
//! or `FILE_BASIC_INFO` timestamps are unavailable (FAT32 / exFAT / `win_disable_file_id_info`),
//! whenever an `InPlace` child-entry swap is entered, or whenever any file is replaced or edited
//! in place.

use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
use std::path::Path;
use std::{fs, io};

use rune_win32::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FileBasicInfo, FileIdInfo,
    GetFileInformationByHandleEx,
};

use crate::crypto::DigestProvider;

#[cfg(any(test, feature = "test-hooks"))]
use super::bundle::FAULT_WIN_DISABLE_FILE_ID_INFO;
use super::bundle::{self, BundleId, is_reparse_or_symlink};

/// 128-bit file identifier scoped to its volume serial number (`FILE_ID_INFO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileId128 {
    pub(crate) volume_serial: u64,
    pub(crate) identifier: [u8; 16],
}

/// Handle-bound kernel stamp for a regular non-reparse file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FileStamp {
    pub(crate) id: FileId128,
    pub(crate) len: u64,
    pub(crate) last_write_time: i64,
    pub(crate) change_time: i64,
}

impl PartialEq for FileStamp {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.len == other.len
            && self.last_write_time == other.last_write_time
            && self.change_time == other.change_time
    }
}

impl Eq for FileStamp {}

/// Handle-bound O(1) stamp for a Windows bundle directory, its executable, and an optional
/// companion DLL on NTFS / ReFS.
///
/// Stores [`FileId128`] (not `ChangeTime`) for the directory itself because renaming a parent
/// directory updates the directory's own `ChangeTime` while leaving child files' `LastWriteTime`
/// and `ChangeTime` unchanged.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BundleStamp {
    pub(crate) dir: FileId128,
    pub(crate) exe: FileStamp,
    pub(crate) dll: Option<FileStamp>,
}

impl PartialEq for BundleStamp {
    fn eq(&self, other: &Self) -> bool {
        self.dir == other.dir && self.exe == other.exe && self.dll == other.dll
    }
}

impl Eq for BundleStamp {}

/// Bundle identity used across the Windows `--apply-update` supervisor swap and mismatch recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SwapId {
    Stamp(BundleStamp),
    Full(BundleId),
}

impl SwapId {
    #[cfg(test)]
    pub(crate) fn is_stamp(&self) -> bool {
        matches!(self, Self::Stamp(_))
    }

    /// Upgrades a [`Self::Stamp`] into [`Self::Full`] by bracketing [`bundle::identify_with`] with
    /// two stamp checks against the same original [`BundleStamp`].
    ///
    /// Returns `Ok(None)` when already [`Self::Full`], or `Err` if `dir` no longer matches the
    /// original stamp before or after hashing, or if hashing fails.
    pub(crate) fn upgrade_to_full(
        &self,
        dir: &Path,
        exe_name: &str,
        companion_dll: Option<&str>,
        digest: &dyn DigestProvider,
    ) -> io::Result<Option<Self>> {
        let Self::Stamp(expected) = self else {
            return Ok(None);
        };
        if stamp_bundle(dir, exe_name, companion_dll).as_ref() != Some(expected) {
            return Err(io::Error::other(
                "bundle identity changed before full hash upgrade",
            ));
        }
        let full = bundle::identify_with(dir, exe_name, companion_dll, digest)?;
        if stamp_bundle(dir, exe_name, companion_dll).as_ref() != Some(expected) {
            return Err(io::Error::other(
                "bundle identity changed during full hash upgrade",
            ));
        }
        Ok(Some(Self::Full(full)))
    }

    pub(crate) fn matches(
        &self,
        dir: &Path,
        exe_name: &str,
        companion_dll: Option<&str>,
        digest: &dyn DigestProvider,
    ) -> bool {
        match self {
            Self::Stamp(expected) => {
                stamp_bundle(dir, exe_name, companion_dll).as_ref() == Some(expected)
            }
            Self::Full(expected) => {
                bundle::matches_id_with(dir, exe_name, companion_dll, expected, digest)
            }
        }
    }
}

fn file_id_disabled_by_fault() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    {
        crate::fault::check_site(&crate::fault::FaultSite::Custom(
            FAULT_WIN_DISABLE_FILE_ID_INFO.to_owned(),
        ))
        .is_some()
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        false
    }
}

fn open_attrs(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[allow(unsafe_code)]
fn query_file_id_handle(file: &fs::File) -> Option<FileId128> {
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: `file` is a valid open handle and `FILE_ID_INFO` matches `FileIdInfo`.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx` succeeded and initialized `info`.
    let info = unsafe { info.assume_init() };
    if info.FileId.Identifier == [0u8; 16] {
        return None;
    }
    Some(FileId128 {
        volume_serial: info.VolumeSerialNumber,
        identifier: info.FileId.Identifier,
    })
}

#[allow(unsafe_code)]
fn query_basic_info_handle(file: &fs::File) -> Option<FILE_BASIC_INFO> {
    let mut info = std::mem::MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: `file` is a valid open handle and `FILE_BASIC_INFO` matches `FileBasicInfo`.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx` succeeded and initialized `info`.
    Some(unsafe { info.assume_init() })
}

pub(super) fn query_file_id(path: &Path) -> Option<FileId128> {
    if file_id_disabled_by_fault() {
        return None;
    }
    let file = open_attrs(path).ok()?;
    query_file_id_handle(&file)
}

fn stamp_dir(path: &Path) -> io::Result<Option<FileId128>> {
    let file = open_attrs(path)?;
    let meta = file.metadata()?;
    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err(io::Error::other(
            "bundle directory is missing or a reparse point",
        ));
    }
    if file_id_disabled_by_fault() {
        return Ok(None);
    }
    Ok(query_file_id_handle(&file))
}

fn stamp_regular_file(path: &Path, invalid_msg: &'static str) -> io::Result<Option<FileStamp>> {
    let file = open_attrs(path)?;
    let meta = file.metadata()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(io::Error::other(invalid_msg));
    }
    if file_id_disabled_by_fault() {
        return Ok(None);
    }
    let Some(id) = query_file_id_handle(&file) else {
        return Ok(None);
    };
    let Some(basic) = query_basic_info_handle(&file) else {
        return Ok(None);
    };
    if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(invalid_msg));
    }
    if basic.LastWriteTime <= 0 || basic.ChangeTime <= 0 {
        return Ok(None);
    }
    Ok(Some(FileStamp {
        id,
        len: meta.len(),
        last_write_time: basic.LastWriteTime,
        change_time: basic.ChangeTime,
    }))
}

/// Validates `dir`, `exe_name`, and optional `companion_dll` via handle-bound metadata and returns
/// `Ok(Some(stamp))` when kernel `FileIdInfo` and `FILE_BASIC_INFO` timestamps are available, or
/// `Ok(None)` when the filesystem does not provide them (e.g. FAT32 / exFAT).
pub(crate) fn try_stamp_bundle(
    dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> io::Result<Option<BundleStamp>> {
    let dir_id = stamp_dir(dir)?;
    let exe_stamp = stamp_regular_file(
        &dir.join(exe_name),
        "bundle executable is missing or a reparse point",
    )?;
    let dll_stamp = match companion_dll {
        Some(dll_name) => match stamp_regular_file(
            &dir.join(dll_name),
            "bundle library is not a regular file or is a reparse point",
        ) {
            Ok(Some(stamp)) => Some(stamp),
            Ok(None) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        },
        None => None,
    };
    let (Some(dir_id), Some(exe_stamp)) = (dir_id, exe_stamp) else {
        return Ok(None);
    };
    Ok(Some(BundleStamp {
        dir: dir_id,
        exe: exe_stamp,
        dll: dll_stamp,
    }))
}

/// Returns the handle-bound [`BundleStamp`] for `dir`, failing closed to `None` on any I/O error,
/// reparse point, or missing kernel file ID / timestamp.
pub(crate) fn stamp_bundle(
    dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> Option<BundleStamp> {
    try_stamp_bundle(dir, exe_name, companion_dll)
        .ok()
        .flatten()
}

/// Captures an O(1) [`SwapId::Stamp`] for `dir` when kernel `FileIdInfo` and `FILE_BASIC_INFO`
/// timestamps are available, or falls back to a full SHA-256 [`SwapId::Full`] through `digest`.
pub(crate) fn identify_for_swap_with(
    dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    digest: &dyn DigestProvider,
) -> io::Result<SwapId> {
    match try_stamp_bundle(dir, exe_name, companion_dll)? {
        Some(stamp) => Ok(SwapId::Stamp(stamp)),
        None => bundle::identify_with(dir, exe_name, companion_dll, digest).map(SwapId::Full),
    }
}

/// Skips redundant full `WinVerifyTrust` hashing when `verified_stamp` matches `dir` (including
/// `FileIdInfo`, byte length, `LastWriteTime`, `ChangeTime`, and companion-DLL presence) and
/// `verify_embedded` (~300 µs PKCS#7 chain check) succeeds on each binary. Fails closed to
/// `verify_full` on any mismatch, missing stamp/ID, or embedded-signer error.
#[cfg(any(feature = "authenticode", test))]
pub(crate) fn verify_staged_authenticode(
    dir: &Path,
    exe_name: &str,
    dll_name: Option<&str>,
    verified_stamp: Option<&BundleStamp>,
    mut verify_embedded: impl FnMut(&Path) -> bool,
    mut verify_full: impl FnMut(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let exe = dir.join(exe_name);
    let dll = dll_name.map(|name| dir.join(name));
    if let Some(expected) = verified_stamp
        && expected.dll.is_some() == dll_name.is_some()
        && stamp_bundle(dir, exe_name, dll_name).as_ref() == Some(expected)
        && verify_embedded(&exe)
        && dll.as_deref().is_none_or(&mut verify_embedded)
    {
        return Ok(());
    }
    verify_full(&exe)?;
    if let Some(ref dll_path) = dll {
        verify_full(dll_path)?;
    }
    Ok(())
}
