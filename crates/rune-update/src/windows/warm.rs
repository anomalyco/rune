//! Standby image-page prewarming (`PrefetchVirtualMemory`) for Windows `--apply-update` helpers.
//!
//! While the helper waits for the exiting parent process (`WaitOldExit`), faulting the staged
//! executable and companion DLL's `.text`/`.rdata` pages into the OS standby list eliminates cold
//! page-fault stalls when the swapped build launches (`#851`).
//!
//! When the helper binary (or its companion DLL) is already mapped from an NTFS hardlink to the
//! staged bundle, prefetching operates directly on the in-process PE mapping with zero handles
//! opened inside `<staged>`. Otherwise, a cancelable background mapping opens and closes `<staged>`
//! cleanly before `PublishSwap` renames the directory.

use std::ffi::{OsString, c_void};
use std::fs;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use super::bundle::file_id_128_of;

const PAGE: usize = 4096;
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

#[allow(unsafe_code)]
unsafe extern "C" {
    /// Linker-synthesized symbol at byte 0 of the PE image this code is compiled into (either the
    /// `.exe` in a single-binary build or the companion `.dll` in a thin-launcher build).
    static __ImageBase: u8;
}

#[derive(Clone, Copy)]
struct MappedBase(*const u8);

// SAFETY: Points to a process-lifetime mapped PE module (`__ImageBase` or `GetModuleHandleW(null)`).
#[allow(unsafe_code)]
unsafe impl Send for MappedBase {}

/// Handle returned when a standby warm worker touches files inside `<staged>` directly.
///
/// Calling [`StandbyWarmGuard::finish`] (or dropping the guard) signals cancellation and waits for
/// any `<staged>` file mappings/handles to close before `PublishSwap` renames `<staged>`.
pub struct StandbyWarmGuard {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StandbyWarmGuard {
    /// Cancels remaining unmapped file prefetches and waits for all `<staged>` handles to close.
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

/// Spawns a background standby page prefetcher (`PrefetchVirtualMemory`) for the staged bundle's
/// executable and optional companion DLL `.text`/`.rdata` sections.
///
/// Returns `None` when prewarming is disabled via `RUNE_IMAGE_PAGES` / `OPENCODE_RUNE_IMAGE_PAGES`,
/// when there is nothing to warm, or when every target binary is already mapped as a hardlinked
/// module in this helper process (so zero `<staged>` handles are opened and no pre-swap join is
/// required).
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
            if !mapped_bases.iter().any(|b| b.0 == base.0) {
                mapped_bases.push(base);
            }
        } else {
            unmapped_paths.push(path);
        }
    }

    if unmapped_paths.is_empty() {
        if !mapped_bases.is_empty() {
            std::thread::Builder::new()
                .name("rune-update-warm".into())
                .spawn(move || {
                    lower_thread_priority();
                    for base in mapped_bases {
                        prefetch_mapped_pe_image(base.0);
                    }
                })
                .ok();
        }
        return None;
    }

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
                prefetch_mapped_pe_image(base.0);
            }
            for path in unmapped_paths {
                if cancel_bg.load(Ordering::Acquire) {
                    return;
                }
                prefetch_pe_file(&path);
            }
        })
        .ok()?;
    Some(StandbyWarmGuard {
        cancel,
        handle: Some(handle),
    })
}

fn warming_disabled_by_env() -> bool {
    for key in ["RUNE_IMAGE_PAGES", "OPENCODE_RUNE_IMAGE_PAGES"] {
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
    let self_base = &raw const __ImageBase;
    if !self_base.is_null() && !bases.contains(&self_base) {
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
    // SAFETY: `base` is a valid module handle from `GetModuleHandleW` / `__ImageBase`.
    let len =
        unsafe { GetModuleFileNameW(base.cast_mut().cast(), buf.as_mut_ptr(), buf.len() as u32) }
            as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buf[..len])))
}

/// Issues `PrefetchVirtualMemory` for `.text` and `.rdata` sections of a PE image already mapped
/// in virtual address space (`SEC_IMAGE` layout).
#[allow(unsafe_code)]
fn prefetch_mapped_pe_image(base: *const u8) {
    // SAFETY: `base` is a live process-lifetime PE image whose header page is readable.
    unsafe {
        let u16_at =
            |at: usize| core::ptr::read_unaligned(base.wrapping_byte_add(at).cast::<u16>());
        let u32_at =
            |at: usize| core::ptr::read_unaligned(base.wrapping_byte_add(at).cast::<u32>());
        let pe = u32_at(0x3c) as usize;
        if pe + 24 + 60 > PAGE || u32_at(pe) != u32::from_le_bytes(*b"PE\0\0") {
            return;
        }
        let count = u16_at(pe + 6) as usize;
        let optional = u16_at(pe + 20) as usize;
        let table = pe + 24 + optional;
        if table
            .checked_add(count.saturating_mul(40))
            .is_none_or(|end| end > PAGE)
        {
            return;
        }
        let image_size = u32_at(pe + 24 + 56) as usize;
        let mut entries = Vec::with_capacity(2);
        for i in 0..count {
            let at = table + i * 40;
            let name = core::slice::from_raw_parts(base.wrapping_byte_add(at), 8);
            if !name.starts_with(b".text\0") && !name.starts_with(b".rdata\0") {
                continue;
            }
            let flags = u32_at(at + 36);
            if flags & IMAGE_SCN_MEM_READ == 0
                || flags & (IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_DISCARDABLE) != 0
            {
                continue;
            }
            let rva = u32_at(at + 12) as usize;
            let vsize = u32_at(at + 8) as usize;
            if vsize > 0 && rva.checked_add(vsize).is_some_and(|end| end <= image_size) {
                entries.push(MemoryRangeEntry {
                    virtual_address: base.wrapping_byte_add(rva).cast_mut().cast(),
                    number_of_bytes: vsize,
                });
            }
        }
        if !entries.is_empty() {
            let _ = PrefetchVirtualMemory(GetCurrentProcess(), entries.len(), entries.as_ptr(), 0);
        }
    }
}

/// Opens a staged PE file read-only, maps it transiently (`PAGE_READONLY`), issues
/// `PrefetchVirtualMemory` over its `.text` and `.rdata` raw file ranges, and immediately unmaps
/// and closes all handles.
#[allow(unsafe_code)]
fn prefetch_pe_file(path: &Path) {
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
    if file_len < PAGE {
        return;
    }
    // SAFETY: `file` is an open read handle; `mapping` is closed before returning.
    let mapping = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            core::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            core::ptr::null(),
        )
    };
    if mapping.is_null() {
        return;
    }
    // SAFETY: `mapping` is a valid read-only file mapping of `file_len` bytes.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, file_len) };
    if !view.is_null() {
        let base = view.cast::<u8>().cast_const();
        // SAFETY: `base` points to `file_len >= PAGE` readable mapped bytes; every offset is
        // bounds-checked against `file_len`.
        unsafe {
            let u16_at =
                |at: usize| core::ptr::read_unaligned(base.wrapping_byte_add(at).cast::<u16>());
            let u32_at =
                |at: usize| core::ptr::read_unaligned(base.wrapping_byte_add(at).cast::<u32>());
            let pe = u32_at(0x3c) as usize;
            if pe + 24 + 60 <= file_len && u32_at(pe) == u32::from_le_bytes(*b"PE\0\0") {
                let count = u16_at(pe + 6) as usize;
                let optional = u16_at(pe + 20) as usize;
                let table = pe + 24 + optional;
                if table
                    .checked_add(count.saturating_mul(40))
                    .is_some_and(|end| end <= file_len)
                {
                    let mut entries = Vec::with_capacity(2);
                    for i in 0..count {
                        let at = table + i * 40;
                        let name = core::slice::from_raw_parts(base.wrapping_byte_add(at), 8);
                        if !name.starts_with(b".text\0") && !name.starts_with(b".rdata\0") {
                            continue;
                        }
                        let flags = u32_at(at + 36);
                        if flags & IMAGE_SCN_MEM_READ == 0
                            || flags & (IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_DISCARDABLE) != 0
                        {
                            continue;
                        }
                        let raw_size = u32_at(at + 16) as usize;
                        let raw_ptr = u32_at(at + 20) as usize;
                        if raw_size > 0
                            && raw_ptr
                                .checked_add(raw_size)
                                .is_some_and(|end| end <= file_len)
                        {
                            entries.push(MemoryRangeEntry {
                                virtual_address: base.wrapping_byte_add(raw_ptr).cast_mut().cast(),
                                number_of_bytes: raw_size,
                            });
                        }
                    }
                    if !entries.is_empty() {
                        let _ = PrefetchVirtualMemory(
                            GetCurrentProcess(),
                            entries.len(),
                            entries.as_ptr(),
                            0,
                        );
                    }
                }
            }
            let _ = UnmapViewOfFile(view);
        }
    }
    // SAFETY: `mapping` is a valid owned handle closed once here.
    unsafe {
        let _ = CloseHandle(mapping);
    }
}
