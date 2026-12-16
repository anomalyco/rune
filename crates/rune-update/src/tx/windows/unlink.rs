//! Handle-bound, reparse-point-safe Windows file and directory unlinking primitives.
//!
//! Opens every file and directory with `FILE_FLAG_OPEN_REPARSE_POINT`, rejects junctions/symlinks
//! on the live handle, clears `FILE_ATTRIBUTE_READONLY` via `SetFileInformationByHandle(FileBasicInfo)`,
//! guards a bundle's primary executable with exclusive `GENERIC_WRITE | DELETE` (`share = 0`) so a
//! mapped `.exe` fails fast intact, and unlinks via `FileDispositionInfo`.

use std::ffi::OsString;
use std::os::windows::{
    ffi::OsStringExt as _,
    io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
};
use std::path::Path;
use std::{io, mem, ptr};

use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
        FileBasicInfo, FileDispositionInfo, FileIdBothDirectoryInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx, OPEN_EXISTING, SetFileInformationByHandle,
    },
};

use super::{Transaction, check, wide};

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
            if name_bytes > 0 && name_off + name_bytes <= bytes.len() && name_bytes.is_multiple_of(2)
            {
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
            if next <= off
                || next >= bytes.len()
                || !next.is_multiple_of(align_of::<FILE_ID_BOTH_DIR_INFO>())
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