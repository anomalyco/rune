//! Zero-allocation Windows unhandled exception capture via `SetUnhandledExceptionFilter` and
//! `SetThreadStackGuarantee`.
//!
//! # Limitations
//!
//! Windows `__fastfail` (`STATUS_STACK_BUFFER_OVERRUN` / `0xC000_0409`) terminates the process
//! directly inside the kernel and bypasses all in-process `SetUnhandledExceptionFilter` and
//! vectored exception handlers.

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

use rune_win32::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HANDLE, HMODULE, INVALID_HANDLE_VALUE};
use rune_win32::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, WriteFile,
};
use rune_win32::Win32::System::LibraryLoader::GetModuleFileNameW;

use super::format::{
    LateModuleCache, MAX_FRAMES, MAX_MODULE_NAME, ModuleEntry, ModuleSnapshot, REPORT_BUF_LEN,
    RawCrash, basename, encode_hex, encode_u32_hex, write_report_with,
};
use super::{CrashKind, current_backend, current_frame_stage};

const MAX_WIDE_PATH: usize = 2048;
const STACK_GUARANTEE_BYTES: u32 = 32 * 1024;
const CREATE_ALWAYS: u32 = 2;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
const EXCEPTION_IN_PAGE_ERROR: u32 = 0xC000_0006;
const EXCEPTION_MAXIMUM_PARAMETERS: usize = 15;
const IMAGE_DEBUG_TYPE_CODEVIEW: u32 = 2;
const MEM_COMMIT: u32 = 0x1000;
const MEM_IMAGE: u32 = 0x0100_0000;
const PAGE_GUARD: u32 = 0x100;

#[repr(C)]
struct ExceptionRecord {
    exception_code: u32,
    exception_flags: u32,
    exception_record: *mut ExceptionRecord,
    exception_address: *mut c_void,
    number_parameters: u32,
    exception_information: [usize; EXCEPTION_MAXIMUM_PARAMETERS],
}

#[repr(C)]
struct ExceptionPointers {
    exception_record: *mut ExceptionRecord,
    context_record: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ModuleInfo {
    lp_base_of_dll: *mut c_void,
    size_of_image: u32,
    entry_point: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MemoryBasicInformation {
    base_address: *mut c_void,
    allocation_base: *mut c_void,
    allocation_protect: u32,
    #[cfg(target_pointer_width = "64")]
    partition_id: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    ty: u32,
}

type TopLevelExceptionFilter = unsafe extern "system" fn(*mut ExceptionPointers) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetUnhandledExceptionFilter(
        lp_top_level_exception_filter: Option<TopLevelExceptionFilter>,
    ) -> Option<TopLevelExceptionFilter>;
    fn SetThreadStackGuarantee(stack_size_in_bytes: *mut u32) -> i32;
    fn RtlCaptureStackBackTrace(
        frames_to_skip: u32,
        frames_to_capture: u32,
        back_trace: *mut *mut c_void,
        back_trace_hash: *mut u32,
    ) -> u16;
    fn GetCurrentProcess() -> HANDLE;
    fn K32EnumProcessModules(
        h_process: HANDLE,
        lph_module: *mut HMODULE,
        cb: u32,
        lpcb_needed: *mut u32,
    ) -> i32;
    fn K32GetModuleInformation(
        h_process: HANDLE,
        h_module: HMODULE,
        lpmodinfo: *mut ModuleInfo,
        cb: u32,
    ) -> i32;
    fn K32GetMappedFileNameW(
        h_process: HANDLE,
        lpv: *const c_void,
        lp_filename: *mut u16,
        n_size: u32,
    ) -> u32;
    fn VirtualQuery(
        lp_address: *const c_void,
        lp_buffer: *mut MemoryBasicInformation,
        dw_length: usize,
    ) -> usize;
}

struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: `REPORT_PATH` is initialized strictly once before `SetUnhandledExceptionFilter` is
// called; `REPORT_BUF` is accessed exclusively by the single winner of `HANDLING`.
unsafe impl<T> Sync for SyncCell<T> {}

static INSTALLED: AtomicBool = AtomicBool::new(false);
static HANDLING: AtomicBool = AtomicBool::new(false);
static PREV_FILTER: AtomicUsize = AtomicUsize::new(0);
static MODULES: AtomicPtr<ModuleSnapshot> = AtomicPtr::new(ptr::null_mut());
static REPORT_PATH: SyncCell<[u16; MAX_WIDE_PATH]> = SyncCell(UnsafeCell::new([0u16; MAX_WIDE_PATH]));
static REPORT_BUF: SyncCell<[u8; REPORT_BUF_LEN]> =
    SyncCell(UnsafeCell::new([0u8; REPORT_BUF_LEN]));
static LATE_CACHE: SyncCell<LateModuleCache> = SyncCell(UnsafeCell::new(LateModuleCache::new()));
static LATE_NAME_BUF: SyncCell<[u16; 512]> = SyncCell(UnsafeCell::new([0u16; 512]));

pub(super) fn install(report_path: &Path) -> bool {
    let wide: Vec<u16> = report_path.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.len() + 1 > MAX_WIDE_PATH || wide.contains(&0) {
        return false;
    }
    if INSTALLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return true;
    }

    // SAFETY: `INSTALLED` CAS guarantees exclusive one-time initialization before installing the
    // unhandled exception filter.
    unsafe {
        let dst = &mut *REPORT_PATH.0.get();
        dst[..wide.len()].copy_from_slice(&wide);
        dst[wide.len()] = 0;
    }

    publish_modules();

    let mut guarantee = STACK_GUARANTEE_BYTES;
    // SAFETY: Reserves stack space on the calling thread for `EXCEPTION_STACK_OVERFLOW` handling,
    // and installs our filter while recording any previous filter to chain.
    unsafe {
        SetThreadStackGuarantee(&mut guarantee);
        let prev = SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
        PREV_FILTER.store(prev.map_or(0, |f| f as *const () as usize), Ordering::Release);
    }
    true
}

pub(super) fn refresh_modules() {
    if INSTALLED.load(Ordering::Acquire) {
        publish_modules();
    }
}

fn publish_modules() {
    let snapshot = Box::new(ModuleSnapshot::from_vec(snapshot_modules()));
    // Intentionally never freed so a concurrent exception handler on any thread can safely read an
    // earlier snapshot without locks (called at most twice per process).
    let _prev = MODULES.swap(Box::into_raw(snapshot), Ordering::AcqRel);
}

unsafe extern "system" fn unhandled_exception_filter(info: *mut ExceptionPointers) -> i32 {
    if HANDLING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let (code, exc_addr, fault_address) = if info.is_null() {
            (0u32, 0usize, None)
        } else {
            // SAFETY: Windows supplies a valid `EXCEPTION_POINTERS` to the top-level filter.
            let rec_ptr = unsafe { (*info).exception_record };
            if rec_ptr.is_null() {
                (0u32, 0usize, None)
            } else {
                // SAFETY: `exception_record` is non-null and owned by the OS dispatcher.
                let rec = unsafe { &*rec_ptr };
                let addr = rec.exception_address as usize;
                let fault = if (rec.exception_code == EXCEPTION_ACCESS_VIOLATION
                    || rec.exception_code == EXCEPTION_IN_PAGE_ERROR)
                    && rec.number_parameters >= 2
                {
                    Some(rec.exception_information[1] as u64)
                } else {
                    (addr != 0).then_some(addr as u64)
                };
                (rec.exception_code, addr, fault)
            }
        };

        let mut pcs = [0usize; MAX_FRAMES];
        let mut count = 0usize;
        if exc_addr != 0 {
            pcs[0] = exc_addr;
            count = 1;
        }
        let mut raw_frames = [ptr::null_mut::<c_void>(); MAX_FRAMES];
        // SAFETY: `raw_frames` has capacity `MAX_FRAMES`; `RtlCaptureStackBackTrace` unwinds
        // without allocating on the heap.
        let captured = unsafe {
            RtlCaptureStackBackTrace(
                1,
                (MAX_FRAMES - count) as u32,
                raw_frames.as_mut_ptr(),
                ptr::null_mut(),
            )
        } as usize;
        for &frame in &raw_frames[..captured.min(MAX_FRAMES - count)] {
            let pc = frame as usize;
            if pc != 0 && (count == 0 || pcs[count - 1] != pc) {
                pcs[count] = pc;
                count += 1;
            }
        }

        let modules_ptr = MODULES.load(Ordering::Acquire);
        let modules = if modules_ptr.is_null() {
            None
        } else {
            // SAFETY: `MODULES` only stores leaked, immutable `ModuleSnapshot` pointers.
            Some(unsafe { &*modules_ptr })
        };

        let raw = RawCrash {
            kind: CrashKind::Exception(code),
            fault_address,
            backend: current_backend(),
            frame_stage: current_frame_stage(),
            exc_name: &[],
            exc_reason: &[],
            pcs: &pcs[..count],
            modules,
        };

        // SAFETY: `HANDLING` CAS guarantees exclusive access to `REPORT_BUF`; `REPORT_PATH` is a
        // NUL-terminated UTF-16 path initialized before the filter was registered.
        unsafe {
            let buf = &mut *REPORT_BUF.0.get();
            let cache = &mut *LATE_CACHE.0.get();
            let name_buf = &mut *LATE_NAME_BUF.0.get();
            cache.clear();
            let len = write_report_with(buf, &raw, |pc| {
                if let Some(entry) = raw.modules.and_then(|m| m.find(pc)).copied() {
                    return Some(entry);
                }
                if let Some(entry) = cache.find(pc) {
                    return Some(entry);
                }
                let entry = resolve_live_module(pc, name_buf)?;
                cache.insert(entry);
                Some(entry)
            });
            let handle = CreateFileW(
                (*REPORT_PATH.0.get()).as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ,
                ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            );
            if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                let mut written = 0u32;
                WriteFile(
                    handle,
                    buf.as_ptr(),
                    len as u32,
                    &mut written,
                    ptr::null_mut(),
                );
                CloseHandle(handle);
            }
        }
    }

    let prev = PREV_FILTER.load(Ordering::Acquire);
    if prev != 0 {
        // SAFETY: `prev` was returned by `SetUnhandledExceptionFilter` during `install`.
        let f: TopLevelExceptionFilter = unsafe { core::mem::transmute(prev) };
        // SAFETY: Forward `info` to the previously installed filter.
        return unsafe { f(info) };
    }
    EXCEPTION_CONTINUE_SEARCH
}

pub(super) fn snapshot_modules() -> Vec<ModuleEntry> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the current process.
    let proc_handle = unsafe { GetCurrentProcess() };
    let mut handles = vec![ptr::null_mut(); 1024];
    let mut needed = 0u32;
    let cb = (handles.len() * core::mem::size_of::<HMODULE>()) as u32;
    // SAFETY: `handles` is writable for `cb` bytes and `needed` receives the required byte count.
    let ok = unsafe { K32EnumProcessModules(proc_handle, handles.as_mut_ptr(), cb, &mut needed) };
    if ok == 0 {
        return Vec::new();
    }
    let count = ((needed as usize) / core::mem::size_of::<HMODULE>()).min(handles.len());
    let mut out = Vec::with_capacity(count);
    let mut name_wide = [0u16; 512];

    for &hmod in &handles[..count] {
        if hmod.is_null() {
            continue;
        }
        let mut info = ModuleInfo {
            lp_base_of_dll: ptr::null_mut(),
            size_of_image: 0,
            entry_point: ptr::null_mut(),
        };
        // SAFETY: Queries base address and mapped image size for a loaded module in this process.
        let got = unsafe {
            K32GetModuleInformation(
                proc_handle,
                hmod,
                &mut info,
                core::mem::size_of::<ModuleInfo>() as u32,
            )
        };
        if got == 0 || info.lp_base_of_dll.is_null() || info.size_of_image == 0 {
            continue;
        }
        // SAFETY: Writes up to `name_wide.len()` UTF-16 code units into `name_wide`.
        let name_len =
            unsafe { GetModuleFileNameW(hmod, name_wide.as_mut_ptr(), name_wide.len() as u32) }
                as usize;
        let name_utf8 = String::from_utf16_lossy(&name_wide[..name_len.min(name_wide.len())]);
        let short_name = basename(name_utf8.as_bytes());

        let base = info.lp_base_of_dll as usize;
        let size = info.size_of_image as usize;
        let mut id_buf = [0u8; 64];
        // SAFETY: `lp_base_of_dll..+size_of_image` is the mapped PE image reported by Windows;
        // `extract_pe_build_id` reads only bounded immutable header and debug-directory bytes
        // without creating a shared slice over mutable `.data`/`.bss` sections.
        let id_len = unsafe {
            extract_pe_build_id(info.lp_base_of_dll.cast::<u8>(), size, &mut id_buf, false)
        };
        out.push(ModuleEntry::new(
            base,
            base.saturating_add(size),
            base,
            short_name,
            &id_buf[..id_len],
        ));
    }
    out
}

unsafe fn read_pe_array<const N: usize>(base: *const u8, size: usize, off: usize) -> Option<[u8; N]> {
    if off.checked_add(N)? > size {
        return None;
    }
    let mut buf = [0u8; N];
    // SAFETY: Caller verified `base..+size` is a mapped PE image and `off + N <= size` inside
    // read-only PE headers or debug directory metadata.
    unsafe {
        ptr::copy_nonoverlapping(base.add(off), buf.as_mut_ptr(), N);
    }
    Some(buf)
}

unsafe fn read_u16(base: *const u8, size: usize, off: usize) -> Option<u16> {
    // SAFETY: Forwarded bounds-checked read from the mapped PE header.
    unsafe { read_pe_array::<2>(base, size, off) }.map(u16::from_le_bytes)
}

unsafe fn read_u32(base: *const u8, size: usize, off: usize) -> Option<u32> {
    // SAFETY: Forwarded bounds-checked read from the mapped PE header.
    unsafe { read_pe_array::<4>(base, size, off) }.map(u32::from_le_bytes)
}

fn is_readable_protect(protect: u32) -> bool {
    if (protect & PAGE_GUARD) != 0 {
        return false;
    }
    matches!(protect & 0xff, 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80)
}

fn is_readable_range(addr: *const u8, len: usize) -> bool {
    if addr.is_null() || len == 0 {
        return false;
    }
    let mut cur = addr as usize;
    let Some(end) = cur.checked_add(len) else {
        return false;
    };
    let mbi_size = core::mem::size_of::<MemoryBasicInformation>();
    while cur < end {
        // SAFETY: `MemoryBasicInformation` is a plain C struct; all-zero is a valid initial value.
        let mut mbi: MemoryBasicInformation = unsafe { core::mem::zeroed() };
        // SAFETY: `VirtualQuery` inspects page metadata without dereferencing `cur` or allocating.
        let got = unsafe { VirtualQuery(cur as *const c_void, &mut mbi, mbi_size) };
        if got != mbi_size || mbi.state != MEM_COMMIT || !is_readable_protect(mbi.protect) {
            return false;
        }
        let Some(region_end) = (mbi.base_address as usize).checked_add(mbi.region_size) else {
            return false;
        };
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

fn utf16_basename_to_utf8(wide: &[u16], out: &mut [u8; MAX_MODULE_NAME]) -> usize {
    let mut start = 0usize;
    for (i, &unit) in wide.iter().enumerate() {
        if unit == u16::from(b'\\') || unit == u16::from(b'/') {
            start = i + 1;
        }
    }
    let mut pos = 0usize;
    let mut ch_buf = [0u8; 4];
    for decoded in char::decode_utf16(wide[start..].iter().copied()) {
        let ch = decoded.unwrap_or(char::REPLACEMENT_CHARACTER);
        let encoded = ch.encode_utf8(&mut ch_buf).as_bytes();
        if pos + encoded.len() > out.len() {
            break;
        }
        out[pos..pos + encoded.len()].copy_from_slice(encoded);
        pos += encoded.len();
    }
    pos
}

/// Resolves a DLL loaded after the initial module snapshot without allocating or taking the heap
/// lock. Uses `VirtualQuery` to find the `MEM_IMAGE` allocation base and `K32GetMappedFileNameW`
/// (a kernel query that avoids the loader lock), falling back to `GetModuleFileNameW`.
fn resolve_live_module(pc: usize, name_wide: &mut [u16; 512]) -> Option<ModuleEntry> {
    if pc == 0 {
        return None;
    }
    let mbi_size = core::mem::size_of::<MemoryBasicInformation>();
    // SAFETY: `MemoryBasicInformation` is a plain C struct; all-zero is a valid initial value.
    let mut mbi: MemoryBasicInformation = unsafe { core::mem::zeroed() };
    // SAFETY: Queries virtual memory metadata for `pc` without allocating or locking.
    let got = unsafe { VirtualQuery(pc as *const c_void, &mut mbi, mbi_size) };
    if got != mbi_size
        || mbi.state != MEM_COMMIT
        || mbi.ty != MEM_IMAGE
        || mbi.allocation_base.is_null()
    {
        return None;
    }

    let base_ptr = mbi.allocation_base.cast::<u8>();
    let base = base_ptr as usize;
    if !is_readable_range(base_ptr, 0x40) {
        return None;
    }
    // SAFETY: `base_ptr..+0x40` was just verified committed and readable.
    let pe = unsafe {
        if read_pe_array::<2>(base_ptr, 0x40, 0).as_ref() != Some(b"MZ") {
            return None;
        }
        read_u32(base_ptr, 0x40, 0x3c)? as usize
    };
    let hdr_need = pe.checked_add(24 + 60)?;
    if !is_readable_range(base_ptr.wrapping_add(pe), 24 + 60) {
        return None;
    }
    // SAFETY: `base_ptr + pe .. + 84` was just verified committed and readable.
    let size = unsafe {
        if read_pe_array::<4>(base_ptr, hdr_need, pe).as_ref() != Some(b"PE\0\0") {
            return None;
        }
        read_u32(base_ptr, hdr_need, pe + 24 + 56)? as usize
    };
    if size == 0 || pc < base || pc >= base.saturating_add(size) {
        return None;
    }

    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `K32GetMappedFileNameW` writes up to
    // `name_wide.len()` UTF-16 code units without allocating on the process heap.
    let mut name_len = unsafe {
        K32GetMappedFileNameW(
            GetCurrentProcess(),
            mbi.allocation_base,
            name_wide.as_mut_ptr(),
            name_wide.len() as u32,
        )
    } as usize;
    if name_len == 0 {
        // SAFETY: `mbi.allocation_base` is a verified `MEM_IMAGE` PE base (`HMODULE`).
        name_len = unsafe {
            GetModuleFileNameW(
                mbi.allocation_base as HMODULE,
                name_wide.as_mut_ptr(),
                name_wide.len() as u32,
            )
        } as usize;
    }
    let mut name_utf8 = [0u8; MAX_MODULE_NAME];
    let name_utf8_len =
        utf16_basename_to_utf8(&name_wide[..name_len.min(name_wide.len())], &mut name_utf8);
    if name_utf8_len == 0 {
        return None;
    }

    let mut id_buf = [0u8; 64];
    // SAFETY: `check_pages = true` verifies every PE header and debug-directory range with
    // `VirtualQuery` before reading.
    let id_len = unsafe { extract_pe_build_id(base_ptr, size, &mut id_buf, true) };
    Some(ModuleEntry::new(
        base,
        base.saturating_add(size),
        base,
        &name_utf8[..name_utf8_len],
        &id_buf[..id_len],
    ))
}

/// Extracts the CodeView `RSDS` PDB signature (`<guid><age>` lowercase hex), falling back to the
/// PE `code_id` (`<TimeDateStamp><SizeOfImage>`), with zero heap allocation.
unsafe fn extract_pe_build_id(
    base: *const u8,
    size: usize,
    out: &mut [u8; 64],
    check_pages: bool,
) -> usize {
    let range_ok = |off: usize, len: usize| -> bool {
        off.checked_add(len).is_some_and(|end| end <= size)
            && (!check_pages || is_readable_range(base.wrapping_add(off), len))
    };
    // SAFETY: All reads below target immutable PE header and `IMAGE_DIRECTORY_ENTRY_DEBUG`
    // fields, bounds-checked against `size` (and `VirtualQuery` when `check_pages` is true).
    unsafe {
        if !range_ok(0, 0x40) || read_pe_array::<2>(base, size, 0).as_ref() != Some(b"MZ") {
            return 0;
        }
        let Some(pe) = read_u32(base, size, 0x3c).map(|v| v as usize) else {
            return 0;
        };
        if !range_ok(pe, 26) || read_pe_array::<4>(base, size, pe).as_ref() != Some(b"PE\0\0") {
            return 0;
        }
        let Some(stamp) = read_u32(base, size, pe + 8) else {
            return 0;
        };
        let Some(opt_size) = read_u16(base, size, pe + 20).map(usize::from) else {
            return 0;
        };
        let opt = pe + 24;
        if !range_ok(opt, opt_size) {
            return 0;
        }
        let Some(magic) = read_u16(base, size, opt) else {
            return 0;
        };
        let debug_dir_rel = match magic {
            0x10b => 96 + 6 * 8,  // PE32
            0x20b => 112 + 6 * 8, // PE32+
            _ => return 0,
        };
        if debug_dir_rel + 8 <= opt_size
            && let (Some(rva), Some(dir_size)) = (
                read_u32(base, size, opt + debug_dir_rel).map(|v| v as usize),
                read_u32(base, size, opt + debug_dir_rel + 4).map(|v| v as usize),
            )
            && rva != 0
            && dir_size >= 28
        {
            let entries = (dir_size / 28).min(16);
            if range_ok(rva, entries * 28) {
                for i in 0..entries {
                    let entry = rva.saturating_add(i * 28);
                    let Some(dbg_type) = read_u32(base, size, entry + 12) else {
                        break;
                    };
                    if dbg_type != IMAGE_DEBUG_TYPE_CODEVIEW {
                        continue;
                    }
                    let (Some(data_size), Some(data_rva)) = (
                        read_u32(base, size, entry + 16).map(|v| v as usize),
                        read_u32(base, size, entry + 20).map(|v| v as usize),
                    ) else {
                        continue;
                    };
                    if data_size < 24 || data_rva == 0 || !range_ok(data_rva, 24) {
                        continue;
                    }
                    let Some(cv) = read_pe_array::<24>(base, size, data_rva) else {
                        continue;
                    };
                    if &cv[0..4] == b"RSDS" {
                        let d1 = u32::from_le_bytes([cv[4], cv[5], cv[6], cv[7]]).to_be_bytes();
                        let d2 = u16::from_le_bytes([cv[8], cv[9]]).to_be_bytes();
                        let d3 = u16::from_le_bytes([cv[10], cv[11]]).to_be_bytes();
                        let age = u32::from_le_bytes([cv[20], cv[21], cv[22], cv[23]]);
                        let mut pos = 0usize;
                        pos += encode_hex(&d1, &mut out[pos..]);
                        pos += encode_hex(&d2, &mut out[pos..]);
                        pos += encode_hex(&d3, &mut out[pos..]);
                        pos += encode_hex(&cv[12..20], &mut out[pos..]);
                        pos += encode_u32_hex(age, &mut out[pos..]);
                        return pos;
                    }
                }
            }
        }

        let size_of_image = if opt_size >= 60 {
            read_u32(base, size, opt + 56).unwrap_or(size as u32)
        } else {
            size as u32
        };
        let mut pos = encode_hex(&stamp.to_be_bytes(), out);
        pos += encode_u32_hex(size_of_image, &mut out[pos..]);
        pos
    }
}
