//! Lazy OLE virtual-file (`CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS`) inspection and
//! drop-time materialization for Win32 OLE drag targets.
//!
//! Hover queries (`read_descriptors`) inspect only `FileGroupDescriptorW` metadata and probe
//! `FileContents` with `QueryGetData`, so promise writers never execute during hover, move, or
//! cancelled drags. On an accepted drop, `materialize_contents` copies each offered file's
//! `IStream`, `IStorage`, or `HGLOBAL` into a fresh receiver-owned directory under `temp_dir()/rune-drops/`
//! and releases each `STGMEDIUM` immediately so the source's own staging cleanup (including
//! in-process `DragItem::within_app` drags) succeeds without deleting the delivered files.

#![allow(unsafe_code)]

use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use rune_core::com::ole::{IDataObject, IStorage, IStream};
use rune_core::com::{ComPtr, HResult};
use rune_win32::Win32::Foundation::{DV_E_FORMATETC, DV_E_LINDEX};
use rune_win32::Win32::System::Com::StructuredStorage::StgCreateDocfile;
use rune_win32::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, STGC_DEFAULT, STGM_FAILIFTHERE, STGM_READWRITE,
    STGM_SHARE_EXCLUSIVE, TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
};
use rune_win32::Win32::UI::Shell::{FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW};

use crate::platform::win32::win_com::OleMediumGuard as MediumGuard;
use crate::platform::win32::win_com::shell::{data_get_data, data_query_get_data, stream_read};
use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use rune_win32::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

use rune_transfer::drag_out::promise::{
    sanitize_promise_name, sweep_stale_staging_dirs_in, unique_sanitized_names,
};
use rune_transfer::drag_out::windows_promise::{
    file_contents_format, file_descriptor_format, rune_promise_marker_format,
};

/// Hard upper bound on `FILEGROUPDESCRIPTORW::cItems` accepted from a single drag object.
#[doc(hidden)] pub const MAX_PROMISED_ITEMS: usize = 4096;

/// Maximum bytes inspected from a `FileGroupDescriptorW` `HGLOBAL`.
const MAX_DESCRIPTOR_BYTES: usize = 4 + MAX_PROMISED_ITEMS * size_of::<FILEDESCRIPTORW>();

/// Streaming copy buffer size when draining a `FileContents` `IStream` to disk.
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Receiver-owned temporary drop directory root under `std::env::temp_dir()` (matches macOS).
#[doc(hidden)] pub const DROP_STAGING_ROOT_NAME: &str = "rune-drops";

/// Stale receiver drop directories older than this are swept best-effort on first drop.
const STALE_DROP_AGE: Duration = Duration::from_secs(24 * 60 * 60);

const CONTENTS_TYMED: u32 =
    (TYMED_ISTREAM as u32) | (TYMED_HGLOBAL as u32) | (TYMED_ISTORAGE as u32);

/// One sanitized, collision-free file entry parsed from `FILEGROUPDESCRIPTORW`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PromisedEntry {
    /// Original 0-based descriptor index for `FORMATETC::lindex` when fetching `FileContents`.
    #[doc(hidden)] pub lindex: i32,
    /// Sanitized leaf filename, deduplicated case-insensitively within the group.
    #[doc(hidden)] pub name: String,
    /// Optional byte length advertised via `FD_FILESIZE`.
    #[doc(hidden)] pub size_hint: Option<u64>,
}

/// Virtual-file descriptors offered by an OLE `IDataObject`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PromisedGroup {
    /// Total `FILEGROUPDESCRIPTORW::cItems` including any skipped directory descriptors.
    #[doc(hidden)] pub total_descriptors: usize,
    /// File entries in descriptor order.
    #[doc(hidden)] pub entries: Vec<PromisedEntry>,
}

impl PromisedGroup {
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Stand-in sanitized leaf filenames reported during hover so `El::accepts_files` and
    /// `El::accepts_extensions` run without materializing file contents.
    #[doc(hidden)] pub fn hover_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.entries.iter().map(|e| PathBuf::from(&e.name))
    }
}

/// Materialized promised files stored in a receiver-owned temporary directory.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct StagedPromises {
    #[doc(hidden)] pub dir: Option<PathBuf>,
    #[doc(hidden)] pub paths: Vec<PathBuf>,
}

impl StagedPromises {
    /// Best-effort cleanup when a drop ends unaccepted or its target window closed mid-drop.
    #[doc(hidden)] pub fn cleanup(&mut self) {
        if let Some(dir) = self.dir.take() {
            std::fs::remove_dir_all(dir).ok();
        }
        self.paths.clear();
    }
}

/// Parses a packed `FILEGROUPDESCRIPTORW` byte buffer (`cItems: u32` followed by `cItems`
/// `FILEDESCRIPTORW` structs), skipping directory descriptors while preserving original `lindex`
/// values, sanitizing every leaf filename, and deduplicating colliding names.
#[doc(hidden)] pub fn parse_descriptor_bytes(bytes: &[u8]) -> PromisedGroup {
    if bytes.len() < 4 {
        return PromisedGroup::default();
    }
    let count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if count == 0 || count > MAX_PROMISED_ITEMS {
        return PromisedGroup::default();
    }
    let item_size = size_of::<FILEDESCRIPTORW>();
    let Some(required) = count.checked_mul(item_size).and_then(|n| n.checked_add(4)) else {
        return PromisedGroup::default();
    };
    if bytes.len() < required {
        return PromisedGroup::default();
    }

    let mut raw_entries: Vec<(i32, String, Option<u64>)> = Vec::with_capacity(count);
    for i in 0..count {
        let offset = 4 + i * item_size;
        let mut fd = FILEDESCRIPTORW::default();
        // SAFETY: `offset + item_size <= required <= bytes.len()`, and `FILEDESCRIPTORW` is a
        // packed POD struct initialized via `Default`, copied without creating unaligned refs.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr().add(offset),
                (&raw mut fd).cast::<u8>(),
                item_size,
            );
        }
        let flags = { fd.dwFlags };
        let attrs = { fd.dwFileAttributes };
        if flags & (FD_ATTRIBUTES as u32) != 0 && attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            continue;
        }
        let name_buf = { fd.cFileName };
        let name_len = name_buf.iter().position(|&u| u == 0).unwrap_or(name_buf.len());
        let decoded = String::from_utf16_lossy(&name_buf[..name_len]);
        let sanitized = sanitize_promise_name(&decoded);
        let size_hint = if flags & (FD_FILESIZE as u32) != 0 {
            let high = u64::from(fd.nFileSizeHigh);
            let low = u64::from(fd.nFileSizeLow);
            Some((high << 32) | low)
        } else {
            None
        };
        let Ok(lindex) = i32::try_from(i) else { break };
        raw_entries.push((lindex, sanitized, size_hint));
    }

    let unique = unique_sanitized_names(raw_entries.iter().map(|(_, name, _)| name.as_str()));
    let entries = raw_entries
        .into_iter()
        .zip(unique)
        .map(|((lindex, _, size_hint), name)| PromisedEntry { lindex, name, size_hint })
        .collect();
    PromisedGroup { total_descriptors: count, entries }
}

/// Returns `true` when `data` advertises Rune's private `"Rune.PromisedFiles"` marker format,
/// identifying Rune's `PromiseDataObject` wrapper whose `FileGroupDescriptorW` / `FileContents`
/// entries are explicit promised files rather than Windows Shell's redundant synthesis for
/// `CF_HDROP` filesystem items.
#[doc(hidden)] pub fn is_rune_promise_object(data: &ComPtr<IDataObject>) -> bool {
    let marker_fmt = rune_promise_marker_format();
    if marker_fmt == 0 {
        return false;
    }
    let query = FORMATETC {
        cfFormat: marker_fmt,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    // Require exact `S_OK`: shell data objects (`SHCreateDataObject` / `CIDLDataObj`) return
    // `S_FALSE` (which satisfies `HRESULT::is_ok()`) when a format is absent.
    // SAFETY: read-only COM format probe on the UI thread's live `IDataObject`.
    unsafe { data_query_get_data(data, &query) == HResult::S_OK }
}

/// Reads lazy `FileGroupDescriptorW` entries from `data` when `FileContents` is also advertised.
/// Never invokes `GetData(FileContents)`.
#[doc(hidden)] pub fn read_descriptors(data: &ComPtr<IDataObject>) -> PromisedGroup {
    let desc_fmt = file_descriptor_format();
    let contents_fmt = file_contents_format();
    if desc_fmt == 0 || contents_fmt == 0 {
        return PromisedGroup::default();
    }
    let desc_query = FORMATETC {
        cfFormat: desc_fmt,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    // Require exact `S_OK`: shell data objects (`SHCreateDataObject` / `CIDLDataObj`) return
    // `S_FALSE` (which satisfies `HRESULT::is_ok()`) when a format is absent.
    // SAFETY: read-only COM format probe on the UI thread's live `IDataObject`.
    if unsafe { data_query_get_data(data, &desc_query) } != HResult::S_OK {
        return PromisedGroup::default();
    }
    // SAFETY: `GetData(FileGroupDescriptorW)` reads descriptor metadata only; `MediumGuard`
    // always releases the returned `STGMEDIUM`.
    let Ok(medium) = (unsafe { data_get_data(data, &desc_query) }) else {
        return PromisedGroup::default();
    };
    let medium = MediumGuard(medium);
    if medium.0.tymed != TYMED_HGLOBAL as u32 {
        return PromisedGroup::default();
    }
    // SAFETY: `medium.0.tymed` was verified to be `TYMED_HGLOBAL`.
    let h = unsafe { medium.0.u.hGlobal };
    if h.is_null() {
        return PromisedGroup::default();
    }
    // SAFETY: `h` is a non-null `HGLOBAL` owned by `medium`; slice length is bounded by both
    // `GlobalSize` and `MAX_DESCRIPTOR_BYTES`, and `GlobalUnlock` runs before release.
    let group = unsafe {
        let size = GlobalSize(h);
        if size < 4 {
            PromisedGroup::default()
        } else {
            let ptr = GlobalLock(h);
            if ptr.is_null() {
                PromisedGroup::default()
            } else {
                let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size.min(MAX_DESCRIPTOR_BYTES));
                let parsed = parse_descriptor_bytes(bytes);
                GlobalUnlock(h);
                parsed
            }
        }
    };
    drop(medium);
    let Some(first) = group.entries.first() else {
        return PromisedGroup::default();
    };
    if !has_file_contents(data, contents_fmt, first.lindex) {
        return PromisedGroup::default();
    }
    group
}

fn has_file_contents(data: &ComPtr<IDataObject>, contents_fmt: u16, first_lindex: i32) -> bool {
    let query = FORMATETC {
        cfFormat: contents_fmt,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: first_lindex,
        tymed: CONTENTS_TYMED,
    };
    // SAFETY: read-only COM format probe on the live `IDataObject`.
    if unsafe { data_query_get_data(data, &query) } == HResult::S_OK {
        return true;
    }
    let fallback = FORMATETC { lindex: -1, ..query };
    // SAFETY: read-only COM format probe for sources advertising `lindex = -1`.
    unsafe { data_query_get_data(data, &fallback) == HResult::S_OK }
}

/// Lazily fetches each entry's `FileContents` from `data` into a fresh receiver-owned temporary
/// directory, releasing each COM medium immediately so the drag source can remove its own staging
/// files as soon as `DoDragDrop` returns. Removes any partial file and removes the directory when
/// zero files succeed.
#[doc(hidden)] pub fn materialize_contents(data: &ComPtr<IDataObject>, group: &PromisedGroup) -> StagedPromises {
    if group.is_empty() {
        return StagedPromises::default();
    }
    let contents_fmt = file_contents_format();
    if contents_fmt == 0 {
        return StagedPromises::default();
    }
    let Ok(dir) = create_drop_staging_dir() else {
        return StagedPromises::default();
    };
    let mut paths = Vec::with_capacity(group.entries.len());
    for entry in &group.entries {
        let dest = dir.join(&entry.name);
        if write_entry_to_path(data, contents_fmt, entry, group.total_descriptors, &dest).is_ok() {
            paths.push(dest);
        } else {
            // `write_entry_to_path` closes its `File` or `IStorage` before returning so deletion succeeds.
            std::fs::remove_file(&dest).ok();
        }
    }
    if paths.is_empty() {
        std::fs::remove_dir_all(&dir).ok();
        return StagedPromises::default();
    }
    StagedPromises { dir: Some(dir), paths }
}

fn fetch_contents_medium(
    data: &ComPtr<IDataObject>,
    contents_fmt: u16,
    lindex: i32,
    total_descriptors: usize,
) -> Option<MediumGuard> {
    let query = FORMATETC {
        cfFormat: contents_fmt,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex,
        tymed: CONTENTS_TYMED,
    };
    // SAFETY: COM `IDataObject::GetData` on the UI thread's live `data`; `MediumGuard` always
    // releases the returned `STGMEDIUM`.
    match unsafe { data_get_data(data, &query) } {
        Ok(medium) => Some(MediumGuard(medium)),
        Err(err)
            if total_descriptors == 1
                && lindex == 0
                && (err.code() == DV_E_LINDEX || err.code() == DV_E_FORMATETC) =>
        {
            let fallback = FORMATETC { lindex: -1, ..query };
            // SAFETY: same live `IDataObject` queried with single-item `lindex = -1`.
            unsafe { data_get_data(data, &fallback) }.ok().map(MediumGuard)
        }
        Err(_) => None,
    }
}

fn open_new_file(dest: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(dest)
}

fn write_entry_to_path(
    data: &ComPtr<IDataObject>,
    contents_fmt: u16,
    entry: &PromisedEntry,
    total_descriptors: usize,
    dest: &Path,
) -> io::Result<()> {
    let medium = fetch_contents_medium(data, contents_fmt, entry.lindex, total_descriptors)
        .ok_or_else(|| io::Error::other("IDataObject::GetData(FileContents) failed"))?;
    let tymed = medium.0.tymed;
    if tymed == TYMED_ISTREAM as u32 {
        // SAFETY: `medium.0.tymed` was verified to be `TYMED_ISTREAM`; `MediumGuard` keeps `pstm`
        // alive until this function returns.
        let raw_stream = unsafe { medium.0.u.pstm };
        // SAFETY: `raw_stream` is a non-owning `IStream` pointer kept alive by `medium` for this call.
        let Some(stream) = (unsafe { ComPtr::<IStream>::from_raw_borrowed(&raw_stream) }) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "null FileContents IStream"));
        };
        let mut file = open_new_file(dest)?;
        copy_stream(stream, &mut file)
    } else if tymed == TYMED_ISTORAGE as u32 {
        // SAFETY: `medium.0.tymed` was verified to be `TYMED_ISTORAGE`; `MediumGuard` keeps `pstg`
        // alive until this function returns.
        let raw_storage = unsafe { medium.0.u.pstg };
        // SAFETY: `raw_storage` is a non-owning `IStorage` pointer kept alive by `medium` for this call.
        let Some(storage) = (unsafe { ComPtr::<IStorage>::from_raw_borrowed(&raw_storage) }) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "null FileContents IStorage"));
        };
        copy_storage_to_path(storage, dest)
    } else if tymed == TYMED_HGLOBAL as u32 {
        // SAFETY: `medium.0.tymed` was verified to be `TYMED_HGLOBAL`.
        let h = unsafe { medium.0.u.hGlobal };
        if h.is_null() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "null FileContents HGLOBAL"));
        }
        // SAFETY: `h` is a non-null `HGLOBAL` owned by `medium`; 0-byte handles are not locked
        // because Windows refuses to lock 0-byte movable allocations.
        unsafe {
            let size = GlobalSize(h);
            let len = entry
                .size_hint
                .and_then(|s| usize::try_from(s).ok())
                .filter(|&s| s <= size)
                .unwrap_or(size);
            let mut file = open_new_file(dest)?;
            if len > 0 {
                let ptr = GlobalLock(h);
                if ptr.is_null() {
                    return Err(io::Error::other("GlobalLock failed for FileContents"));
                }
                let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), len);
                let write_res = file.write_all(bytes);
                GlobalUnlock(h);
                write_res?;
            }
            Ok(())
        }
    } else {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported FileContents tymed"))
    }
}

fn copy_stream(stream: &ComPtr<IStream>, file: &mut std::fs::File) -> io::Result<()> {
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        // SAFETY: `buf` is valid for writes of `buf.len()` bytes; `stream` is live.
        let (hr, read) = unsafe { stream_read(stream, &mut buf) };
        if hr.is_err() {
            return Err(io::Error::other(format!("IStream::Read failed: {hr:?}")));
        }
        if read == 0 {
            break;
        }
        let n = read as usize;
        if n > buf.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "IStream::Read overflowed buffer"));
        }
        file.write_all(&buf[..n])?;
        if hr == HResult::S_FALSE {
            break;
        }
    }
    Ok(())
}

/// Materializes an OLE `IStorage` (such as a Classic Outlook `.msg` item) directly into a new
/// compound file at `dest` without buffering the storage in memory. Drops the destination
/// `IStorage` before returning so callers can delete partial files on error.
fn copy_storage_to_path(src: &ComPtr<IStorage>, dest: &Path) -> io::Result<()> {
    let mut wide_dest: Vec<u16> = dest.as_os_str().encode_wide().collect();
    if wide_dest.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path contains interior NUL",
        ));
    }
    wide_dest.push(0);

    let mut raw_dst = std::ptr::null_mut();
    // SAFETY: `wide_dest` is NUL-terminated UTF-16 and `raw_dst` is a valid writable out-pointer.
    // `STGM_FAILIFTHERE` refuses to overwrite an existing entry inside the staging directory.
    let hr = HResult(unsafe {
        StgCreateDocfile(
            wide_dest.as_ptr(),
            STGM_FAILIFTHERE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE,
            0,
            &mut raw_dst,
        )
    });
    // SAFETY: `raw_dst` starts null and `StgCreateDocfile` writes either null or an owned
    // `IStorage` pointer; adopt it immediately so it is always released on exit.
    let dst = unsafe { ComPtr::<IStorage>::from_raw(raw_dst) };
    if hr.is_err() {
        return Err(io::Error::other(format!("StgCreateDocfile failed: {hr:?}")));
    }
    let Some(dst) = dst else {
        return Err(io::Error::other("StgCreateDocfile returned null IStorage"));
    };

    // SAFETY: `src` and `dst` are live `IStorage` pointers on the calling STA thread;
    // `ciidExclude = 0` with null exclusion lists copies every stream, substorage, and metadata.
    let copy_hr = unsafe {
        (src.vtbl().CopyTo)(
            src.as_raw(),
            0,
            std::ptr::null(),
            std::ptr::null(),
            dst.as_raw(),
        )
    };
    if copy_hr.is_err() {
        return Err(io::Error::other(format!("IStorage::CopyTo failed: {copy_hr:?}")));
    }

    // SAFETY: `dst` is a live `IStorage` pointer owned exclusively by this function.
    let commit_hr = unsafe { (dst.vtbl().Commit)(dst.as_raw(), STGC_DEFAULT as u32) };
    if commit_hr.is_err() {
        return Err(io::Error::other(format!("IStorage::Commit failed: {commit_hr:?}")));
    }
    Ok(())
}

fn create_drop_staging_dir() -> io::Result<PathBuf> {
    static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
    static SWEPT: AtomicBool = AtomicBool::new(false);

    let root = std::env::temp_dir().join(DROP_STAGING_ROOT_NAME);
    let now = crate::time::system_now();
    if !SWEPT.swap(true, Ordering::Relaxed) {
        sweep_stale_staging_dirs_in(&root, now, STALE_DROP_AGE);
    }

    let stamp = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = root.join(format!("{}-{stamp}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
#[path = "promise_storage_tests.rs"]
mod storage_tests;
