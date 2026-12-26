//! Standby image-page prewarming (`PrefetchVirtualMemory`) for Windows `--apply-update` helpers.
//!
//! While the helper waits for the exiting parent process (`WaitOldExit`), faulting the staged
//! executable and companion DLL's `.text`/`.rdata` pages into the OS standby list eliminates cold
//! page-fault stalls when the swapped build launches (`#851`).
//!
//! When the helper binary (or its companion DLL) is already mapped from an NTFS hardlink to the
//! staged bundle, prefetching operates directly on the in-process PE mapping with zero handles
//! opened inside `<staged>` and stops via a detached cancellation guard when the wait ends.
//! Otherwise, a cancelable background mapping opens and closes `<staged>` cleanly before
//! `PublishSwap` renames the directory.

use std::ffi::{OsString, c_void};
use std::fs;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use rune_win32::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use rune_win32::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use rune_win32::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW,
};
use rune_win32::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use super::bundle::file_id_128_of;

const PAGE: usize = 4096;
/// Maximum bytes issued in a single `PrefetchVirtualMemory` call (`4 MiB`), releasing the Windows
/// VM lock frequently so the helper's main thread is never stalled behind a full-image prefetch.
const PREFETCH_CHUNK_BYTES: usize = 4 * 1024 * 1024;
const PAGE_READONLY: u32 = 0x02;
const FILE_MAP_READ: u32 = 0x0004;
const IMAGE_SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

/// Binary-compatible layout of Win32 `WIN32_MEMORY_RANGE_ENTRY`.
#[repr(C)]
struct MemoryRangeEntry {
    virtual_address: *mut c_void,
    number_of_bytes: usize,
}

#[allow(unsafe_code)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn PrefetchVirtualMemory(
        h_process: HANDLE,
        number_of_entries: usize,
        virtual_addresses: *const MemoryRangeEntry,
        flags: u32,
    ) -> i32;
    fn CreateFileMappingW(
        h_file: HANDLE,
        attrs: *const c_void,
        protect: u32,
        max_high: u32,
        max_low: u32,
        name: *const u16,
    ) -> HANDLE;
    fn MapViewOfFile(
        h_mapping: HANDLE,
        access: u32,
        off_high: u32,
        off_low: u32,
        bytes: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(base: *const c_void) -> i32;
}

/// Resolves the mapped PE image base of the module this code is compiled into (either the `.exe`
/// in a single-binary build or the companion `.dll` in a thin-launcher build) via
/// `GetModuleHandleExW` so the returned pointer carries full OS image provenance instead of a
/// 1-byte `static __ImageBase: u8` bound.
#[allow(unsafe_code)]
fn current_module_base() -> Option<*const u8> {
    static MODULE_ANCHOR: u8 = 0;
    let mut module: HMODULE = core::ptr::null_mut();
    // SAFETY: `GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS` resolves the module containing
    // `&raw const MODULE_ANCHOR`, `UNCHANGED_REFCOUNT` avoids incrementing the module refcount,
    // and `module` is a valid out-pointer.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            (&raw const MODULE_ANCHOR).cast::<u16>(),
            &raw mut module,
        )
    };
    if ok == 0 || module.is_null() {
        return None;
    }
    Some(module.cast::<u8>().cast_const())
}

/// RAII wrapper for a Win32 file-mapping kernel handle (`CreateFileMappingW`).
struct FileMappingGuard(HANDLE);

impl Drop for FileMappingGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null mapping handle closed once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// RAII wrapper for a Win32 mapped file view (`MapViewOfFile`).
struct MapViewGuard(*mut c_void);

impl Drop for MapViewGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null view base returned by `MapViewOfFile`.
            unsafe {
                let _ = UnmapViewOfFile(self.0);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct MappedBase(*const u8);

// SAFETY: Points to a process-lifetime mapped PE module (`GetModuleHandleW` / `GetModuleHandleExW`).
#[allow(unsafe_code)]
unsafe impl Send for MappedBase {}

/// Handle returned when a standby warm worker thread is spawned.
///
/// Calling [`StandbyWarmGuard::finish`] (or dropping the guard) signals cancellation so the worker
/// stops issuing further `PrefetchVirtualMemory` chunks. When the worker opens unmapped files
/// inside `<staged>`, the guard retains its [`JoinHandle`] and waits for all `<staged>` file
/// mappings and handles to close before `PublishSwap` renames `<staged>`. When only already-mapped
/// in-process modules are warmed, the worker is detached (`handle: None`) because zero `<staged>`
/// handles are opened and `PublishSwap` must not block on an in-flight chunk.
pub struct StandbyWarmGuard {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StandbyWarmGuard {
    /// Signals cancellation for remaining prefetch chunks and, when the worker touches unmapped
    /// files inside `<staged>`, waits for all `<staged>` handles to close.
    pub fn finish(mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            h.join().ok();
        }
    }
}

impl Drop for StandbyWarmGuard {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            h.join().ok();
        }
    }
}

/// Spawns a background standby page prefetcher (`PrefetchVirtualMemory`, in `4 MiB` chunks) for
/// the staged bundle's executable and optional companion DLL `.text`/`.rdata` sections.
///
/// Returns `None` when prewarming is disabled via `RUNE_IMAGE_PAGES` / `RUNE_UPDATE_IMAGE_PAGES`,
/// when there is nothing to warm, or when the worker thread cannot be spawned. When every target
/// binary is already mapped as a hardlinked module in this helper process, returns a detached
/// cancellation-only guard (zero `<staged>` handles opened, no pre-swap join). When any target is
/// read directly from `<staged>`, the guard joins on [`StandbyWarmGuard::finish`] / drop so every
/// `<staged>` handle closes before swap. Mapped modules already marked via
/// `rune_core::handoff::mark_image_base_warmed` are skipped to avoid duplicate prefetching.
pub fn warm_standby_image_pages(
    staged_dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> Option<StandbyWarmGuard> {
    if warming_disabled_by_env() {
        return None;
    }

    let mut targets = Vec::with_capacity(2);
    let exe_path = staged_dir.join(exe_name);
    if is_regular_non_reparse(&exe_path) {
        targets.push(exe_path);
    }
    if let Some(dll_name) = companion_dll {
        let dll_path = staged_dir.join(dll_name);
        if is_regular_non_reparse(&dll_path) {
            targets.push(dll_path);
        }
    }
    if targets.is_empty() {
        return None;
    }

    let loaded = current_loaded_modules();
    let mut mapped_bases: Vec<MappedBase> = Vec::new();
    let mut unmapped_paths: Vec<PathBuf> = Vec::new();

    for path in targets {
        let fid = file_id_128_of(&path);
        let matched = fid.as_deref().and_then(|target_id| {
            loaded
                .iter()
                .find(|(_, id)| id.as_deref() == Some(target_id))
                .map(|(base, _)| *base)
        });
        if let Some(base) = matched {
            if !rune_core::handoff::is_image_base_warmed(base.0.addr())
                && !mapped_bases.iter().any(|b| b.0 == base.0)
            {
                mapped_bases.push(base);
            }
        } else {
            unmapped_paths.push(path);
        }
    }

    if mapped_bases.is_empty() && unmapped_paths.is_empty() {
        return None;
    }

    let needs_join = !unmapped_paths.is_empty();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let handle = std::thread::Builder::new()
        .name("rune-update-warm".into())
        .spawn(move || {
            lower_thread_priority();
            for base in mapped_bases {
                if cancel_bg.load(Ordering::Acquire) {
                    return;
                }
                prefetch_mapped_pe_image(base.0, &cancel_bg);
            }
            for path in unmapped_paths {
                if cancel_bg.load(Ordering::Acquire) {
                    return;
                }
                prefetch_pe_file(&path, &cancel_bg);
            }
        })
        .ok()?;
    Some(StandbyWarmGuard {
        cancel,
        handle: needs_join.then_some(handle),
    })
}

fn warming_disabled_by_env() -> bool {
    for key in ["RUNE_IMAGE_PAGES", "RUNE_UPDATE_IMAGE_PAGES"] {
        if let Some(val) = std::env::var_os(key)
            && (val == "off" || val == "helper-off")
        {
            return true;
        }
    }
    false
}

fn is_regular_non_reparse(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 && m.is_file())
}

#[allow(unsafe_code)]
fn lower_thread_priority() {
    // SAFETY: lowers only the current worker thread's scheduling priority.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[allow(unsafe_code)]
fn current_loaded_modules() -> Vec<(MappedBase, Option<String>)> {
    let mut bases: Vec<*const u8> = Vec::with_capacity(2);
    // SAFETY: `GetModuleHandleW(null)` returns the process's primary `.exe` image base.
    let exe_base = unsafe { GetModuleHandleW(core::ptr::null()) }.cast::<u8>();
    if !exe_base.is_null() {
        bases.push(exe_base);
    }
    if let Some(self_base) = current_module_base()
        && !bases.contains(&self_base)
    {
        bases.push(self_base);
    }
    bases
        .into_iter()
        .map(|base| {
            let fid = module_path(base).and_then(|p| file_id_128_of(&p));
            (MappedBase(base), fid)
        })
        .collect()
}

#[allow(unsafe_code)]
fn module_path(base: *const u8) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: `base` is a valid module handle from `GetModuleHandleW` / `GetModuleHandleExW`.
    let len =
        unsafe { GetModuleFileNameW(base.cast_mut().cast(), buf.as_mut_ptr(), buf.len() as u32) }
            as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buf[..len])))
}

/// Parses `.text`/`.rdata` `(offset, size)` pairs from a PE header slice using checked arithmetic.
///
/// When `virtual_layout` is `true` (`SEC_IMAGE`), returns `(VirtualAddress, VirtualSize)` bounded
/// by `SizeOfImage`; otherwise returns `(PointerToRawData, SizeOfRawData)` bounded by `total_len`.
fn parse_pe_ro_section_ranges(
    header: &[u8],
    total_len: usize,
    virtual_layout: bool,
) -> Option<Vec<(usize, usize)>> {
    if header.get(0..2) != Some(b"MZ") {
        return None;
    }
    let u16_at = |off: usize| -> Option<u16> {
        let end = off.checked_add(2)?;
        let bytes: [u8; 2] = header.get(off..end)?.try_into().ok()?;
        Some(u16::from_le_bytes(bytes))
    };
    let u32_at = |off: usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let bytes: [u8; 4] = header.get(off..end)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    };

    let pe = usize::try_from(u32_at(0x3c)?).ok()?;
    let opt_start = pe.checked_add(24)?;
    if opt_start.checked_add(60)? > header.len() || u32_at(pe)? != u32::from_le_bytes(*b"PE\0\0") {
        return None;
    }
    let count = usize::from(u16_at(pe.checked_add(6)?)?);
    let optional = usize::from(u16_at(pe.checked_add(20)?)?);
    if virtual_layout && optional < 60 {
        return None;
    }
    let table = opt_start.checked_add(optional)?;
    let table_bytes = count.checked_mul(40)?;
    if table.checked_add(table_bytes)? > header.len() {
        return None;
    }
    let bound = if virtual_layout {
        usize::try_from(u32_at(pe.checked_add(24 + 56)?)?).ok()?
    } else {
        total_len
    };
    let mut ranges = Vec::with_capacity(2);
    for i in 0..count {
        let at = i.checked_mul(40).and_then(|off| table.checked_add(off))?;
        let name = header.get(at..at.checked_add(8)?)?;
        if !name.starts_with(b".text\0") && !name.starts_with(b".rdata\0") {
            continue;
        }
        let flags = u32_at(at.checked_add(36)?)?;
        if flags & IMAGE_SCN_MEM_READ == 0
            || flags & (IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_DISCARDABLE) != 0
        {
            continue;
        }
        let (off_raw, len_raw) = if virtual_layout {
            (u32_at(at.checked_add(12)?)?, u32_at(at.checked_add(8)?)?)
        } else {
            (u32_at(at.checked_add(20)?)?, u32_at(at.checked_add(16)?)?)
        };
        let off = usize::try_from(off_raw).ok()?;
        let len = usize::try_from(len_raw).ok()?;
        if len > 0 && off.checked_add(len).is_some_and(|end| end <= bound) {
            ranges.push((off, len));
        }
    }
    Some(ranges)
}

/// Visits contiguous `(offset, len)` slices of at most `chunk_bytes` across `ranges`, skipping
/// empty ranges, clamping against `usize` overflow, and stopping before the next chunk once
/// `cancel` is set.
fn for_each_prefetch_chunk(
    ranges: &[(usize, usize)],
    chunk_bytes: usize,
    cancel: &AtomicBool,
    mut visit: impl FnMut(usize, usize),
) {
    if chunk_bytes == 0 {
        return;
    }
    for &(start, len) in ranges {
        let mut off = start;
        let mut rem = len.min(usize::MAX - start);
        while rem > 0 {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let take = rem.min(chunk_bytes);
            visit(off, take);
            rem -= take;
            off += take;
        }
    }
}

#[allow(unsafe_code)]
fn issue_prefetch(base: *const u8, ranges: &[(usize, usize)], cancel: &AtomicBool) {
    let mut issued = false;
    for_each_prefetch_chunk(ranges, PREFETCH_CHUNK_BYTES, cancel, |off, len| {
        if issued {
            std::thread::yield_now();
            if cancel.load(Ordering::Acquire) {
                return;
            }
        }
        issued = true;
        let entry = MemoryRangeEntry {
            virtual_address: base.wrapping_byte_add(off).cast_mut().cast(),
            number_of_bytes: len,
        };
        // SAFETY: caller verified every `(off, len)` chunk lies within the live mapped memory at
        // `base`, and `entry` outlives the call.
        unsafe {
            let _ = PrefetchVirtualMemory(GetCurrentProcess(), 1, &raw const entry, 0);
        }
    });
}

/// Issues `PrefetchVirtualMemory` for `.text` and `.rdata` sections of a PE image already mapped
/// in virtual address space (`SEC_IMAGE` layout).
#[allow(unsafe_code)]
fn prefetch_mapped_pe_image(base: *const u8, cancel: &AtomicBool) {
    // SAFETY: `base` is a live process-lifetime PE image whose first `PAGE` contains DOS/PE headers.
    let header = unsafe { core::slice::from_raw_parts(base, PAGE) };
    if let Some(ranges) = parse_pe_ro_section_ranges(header, 0, true) {
        issue_prefetch(base, &ranges, cancel);
    }
}

/// Opens a staged PE file read-only, maps it transiently (`PAGE_READONLY`), issues
/// `PrefetchVirtualMemory` over its `.text` and `.rdata` raw file ranges, and deterministically
/// unmaps and closes all handles via RAII guards.
#[allow(unsafe_code)]
fn prefetch_pe_file(path: &Path, cancel: &AtomicBool) {
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_file() {
        return;
    }
    let Ok(file_len) = usize::try_from(meta.len()) else {
        return;
    };
    if file_len < PAGE || cancel.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: `file` is a live read handle; `FileMappingGuard` closes the returned handle on drop.
    let raw_mapping = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            core::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            core::ptr::null(),
        )
    };
    if raw_mapping.is_null() {
        return;
    }
    let _mapping = FileMappingGuard(raw_mapping);
    // SAFETY: `raw_mapping` is a valid read-only mapping; `MapViewGuard` unmaps on drop.
    let raw_view = unsafe { MapViewOfFile(raw_mapping, FILE_MAP_READ, 0, 0, file_len) };
    if raw_view.is_null() {
        return;
    }
    let _view = MapViewGuard(raw_view);
    let base = raw_view.cast::<u8>().cast_const();
    let header_len = file_len.min(PAGE);
    // SAFETY: `base` points to `file_len >= PAGE` mapped read-only bytes owned by `_view`.
    let header = unsafe { core::slice::from_raw_parts(base, header_len) };
    if let Some(ranges) = parse_pe_ro_section_ranges(header, file_len, false) {
        issue_prefetch(base, &ranges, cancel);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        PREFETCH_CHUNK_BYTES, StandbyWarmGuard, for_each_prefetch_chunk,
        parse_pe_ro_section_ranges,
    };

    #[test]
    fn crafted_overflowing_pe_headers_return_none_without_panic() {
        let mut buf = vec![0u8; 4096];
        buf[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        buf[0x80..0x84].copy_from_slice(b"PE\0\0");
        // Missing DOS "MZ" magic rejected.
        assert!(parse_pe_ro_section_ranges(&buf, buf.len(), false).is_none());

        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_pe_ro_section_ranges(&buf, buf.len(), false).is_none());
        assert!(parse_pe_ro_section_ranges(&buf, 0, true).is_none());

        // Valid MZ + PE signature at 0x80 but overflowing section table count/optional size.
        buf[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        buf[0x80..0x84].copy_from_slice(b"PE\0\0");
        buf[0x86..0x88].copy_from_slice(&u16::MAX.to_le_bytes());
        buf[0x94..0x96].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(parse_pe_ro_section_ranges(&buf, buf.len(), false).is_none());
    }

    #[test]
    fn for_each_prefetch_chunk_handles_zero_exact_tail_and_overflow() {
        let c = PREFETCH_CHUNK_BYTES;
        assert_eq!(c, 4 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let collect = |ranges: &[(usize, usize)], chunk: usize| {
            let mut out = Vec::new();
            for_each_prefetch_chunk(ranges, chunk, &cancel, |off, len| out.push((off, len)));
            out
        };
        assert!(collect(&[], c).is_empty());
        assert!(collect(&[(0, 0), (4096, 0)], c).is_empty());
        assert!(collect(&[(0, c)], 0).is_empty());
        assert_eq!(collect(&[(4096, 512)], c), vec![(4096, 512)]);
        assert_eq!(collect(&[(0, c)], c), vec![(0, c)]);
        assert_eq!(collect(&[(0, 2 * c)], c), vec![(0, c), (c, c)]);
        assert_eq!(
            collect(&[(4096, 2 * c + 128), (10 * c, 0), (12 * c, 64)], c),
            vec![(4096, c), (4096 + c, c), (4096 + 2 * c, 128), (12 * c, 64)]
        );
        assert_eq!(
            collect(&[(usize::MAX - 3, 10)], 2),
            vec![(usize::MAX - 3, 2), (usize::MAX - 1, 1)]
        );
    }

    #[test]
    fn for_each_prefetch_chunk_stops_early_when_cancelled() {
        let c = PREFETCH_CHUNK_BYTES;
        let already = AtomicBool::new(true);
        let mut seen = Vec::new();
        for_each_prefetch_chunk(&[(0, 3 * c)], c, &already, |off, len| seen.push((off, len)));
        assert!(seen.is_empty());

        let cancel = AtomicBool::new(false);
        for_each_prefetch_chunk(&[(0, 3 * c), (10 * c, c)], c, &cancel, |off, len| {
            seen.push((off, len));
            cancel.store(true, Ordering::Release);
        });
        assert_eq!(seen, vec![(0, c)]);

        seen.clear();
        cancel.store(false, Ordering::Release);
        for_each_prefetch_chunk(&[(0, 3 * c), (10 * c, c)], c, &cancel, |off, len| {
            seen.push((off, len));
            if seen.len() == 2 {
                cancel.store(true, Ordering::Release);
            }
        });
        assert_eq!(seen, vec![(0, c), (c, c)]);
    }

    #[test]
    fn standby_warm_guard_cancels_detached_and_joins_when_handle_present() {
        let cancel = Arc::new(AtomicBool::new(false));
        let guard = StandbyWarmGuard {
            cancel: cancel.clone(),
            handle: None,
        };
        drop(guard);
        assert!(cancel.load(Ordering::Acquire));

        let cancel = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let closed_bg = closed.clone();
        let handle = std::thread::spawn(move || {
            while !cancel_bg.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            closed_bg.store(true, Ordering::Release);
        });
        StandbyWarmGuard {
            cancel: cancel.clone(),
            handle: Some(handle),
        }
        .finish();
        assert!(cancel.load(Ordering::Acquire));
        assert!(closed.load(Ordering::Acquire));
    }
}
