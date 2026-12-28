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
    MAX_FRAMES, ModuleEntry, ModuleSnapshot, REPORT_BUF_LEN, RawCrash, basename, encode_hex,
    write_report,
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
            let len = write_report(buf, &raw);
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

fn snapshot_modules() -> Vec<ModuleEntry> {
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
        let id_len =
            unsafe { extract_pe_build_id(info.lp_base_of_dll.cast::<u8>(), size, &mut id_buf) };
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

/// Extracts the CodeView `RSDS` PDB signature (`<guid><age>` lowercase hex), falling back to the
/// PE `code_id` (`<TimeDateStamp><SizeOfImage>`).
unsafe fn extract_pe_build_id(base: *const u8, size: usize, out: &mut [u8; 64]) -> usize {
    // SAFETY: All reads below target immutable PE header and `IMAGE_DIRECTORY_ENTRY_DEBUG`
    // fields, bounds-checked against `size`.
    unsafe {
        if read_pe_array::<2>(base, size, 0).as_ref() != Some(b"MZ") {
            return 0;
        }
        let Some(pe) = read_u32(base, size, 0x3c).map(|v| v as usize) else {
            return 0;
        };
        if read_pe_array::<4>(base, size, pe).as_ref() != Some(b"PE\0\0") {
            return 0;
        }
        let Some(stamp) = read_u32(base, size, pe + 8) else {
            return 0;
        };
        let Some(opt_size) = read_u16(base, size, pe + 20).map(usize::from) else {
            return 0;
        };
        let opt = pe + 24;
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
                if data_size < 24 || data_rva == 0 {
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
                    let age_str = format!("{age:x}");
                    let age_bytes = age_str.as_bytes();
                    let n = age_bytes.len().min(out.len() - pos);
                    out[pos..pos + n].copy_from_slice(&age_bytes[..n]);
                    return pos + n;
                }
            }
        }

        let size_of_image = read_u32(base, size, opt + 56).unwrap_or(size as u32);
        let fallback = format!("{stamp:08x}{size_of_image:x}");
        let bytes = fallback.as_bytes();
        let n = bytes.len().min(out.len());
        out[..n].copy_from_slice(&bytes[..n]);
        n
    }
}
