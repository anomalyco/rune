//! Cold Win32 publish failure diagnostics: dynamic `rstrtmgr.dll` (Restart Manager) + ToolHelp32
//! holder identification and actionable Win32 error formatting.
//!
//! Zero hot-path overhead: `rstrtmgr.dll` is loaded via `LoadLibraryExW(...,
//! LOAD_LIBRARY_SEARCH_SYSTEM32)` strictly inside the `#[cold]` error path. Output messages never
//! include the words `"refused"`, `"timeout"`, or `"timed out"` so downstream HTTP error
//! classifiers never misclassify local filesystem lock errors.

use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_DIR_NOT_EMPTY, ERROR_DISK_FULL,
    ERROR_ENVVAR_NOT_FOUND, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_MORE_DATA,
    ERROR_NOT_SAME_DEVICE, ERROR_OPERATION_ABORTED, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
    ERROR_SUCCESS, FILETIME, FreeLibrary, HMODULE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};

use super::wide;

const CCH_RM_SESSION_KEY_BUF: usize = 33;
const MAX_REPORTED_HOLDERS: usize = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RmUniqueProcess {
    dw_process_id: u32,
    process_start_time: FILETIME,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RmProcessInfo {
    process: RmUniqueProcess,
    str_app_name: [u16; 256],
    str_service_short_name: [u16; 64],
    application_type: i32,
    app_status: u32,
    ts_session_id: u32,
    b_restartable: i32,
}

impl Default for RmProcessInfo {
    fn default() -> Self {
        Self {
            process: RmUniqueProcess::default(),
            str_app_name: [0; 256],
            str_service_short_name: [0; 64],
            application_type: 0,
            app_status: 0,
            ts_session_id: 0,
            b_restartable: 0,
        }
    }
}

type RmStartSessionFn = unsafe extern "system" fn(*mut u32, u32, *mut u16) -> u32;
type RmRegisterResourcesFn = unsafe extern "system" fn(
    u32,
    u32,
    *const *const u16,
    u32,
    *const RmUniqueProcess,
    u32,
    *const *const u16,
) -> u32;
type RmGetListFn =
    unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RmProcessInfo, *mut u32) -> u32;
type RmEndSessionFn = unsafe extern "system" fn(u32) -> u32;

/// Maps common Win32 filesystem / transaction error codes to their canonical symbolic names.
pub fn win32_error_symbol(code: u32) -> &'static str {
    match code {
        ERROR_FILE_NOT_FOUND => "ERROR_FILE_NOT_FOUND",
        ERROR_PATH_NOT_FOUND => "ERROR_PATH_NOT_FOUND",
        ERROR_ACCESS_DENIED => "ERROR_ACCESS_DENIED",
        ERROR_NOT_SAME_DEVICE => "ERROR_NOT_SAME_DEVICE",
        ERROR_SHARING_VIOLATION => "ERROR_SHARING_VIOLATION",
        ERROR_LOCK_VIOLATION => "ERROR_LOCK_VIOLATION",
        39 => "ERROR_HANDLE_DISK_FULL",
        80 => "ERROR_FILE_EXISTS",
        ERROR_DISK_FULL => "ERROR_DISK_FULL",
        ERROR_DIR_NOT_EMPTY => "ERROR_DIR_NOT_EMPTY",
        ERROR_ALREADY_EXISTS => "ERROR_ALREADY_EXISTS",
        ERROR_ENVVAR_NOT_FOUND => "ERROR_ENVVAR_NOT_FOUND",
        206 => "ERROR_FILENAME_EXCED_RANGE",
        ERROR_OPERATION_ABORTED => "ERROR_OPERATION_ABORTED",
        1175 => "ERROR_UNABLE_TO_REMOVE_REPLACED",
        1176 => "ERROR_UNABLE_TO_MOVE_REPLACEMENT",
        1177 => "ERROR_UNABLE_TO_MOVE_REPLACEMENT_2",
        6700..=6899 => "ERROR_TRANSACTION_UNSUPPORTED",
        _ => "WIN32_ERROR",
    }
}

/// Formats an actionable single-line publish error diagnostic suitable for `apply-error.json` and
/// toast notifications without repeating the update version or triggering HTTP error classifiers.
///
/// Format: `"<phase> '<leaf_or_path>' blocked: <os_words> [Win32 <code>: <SYMBOL>] (<holder_or_hint>)"`
#[cold]
#[inline(never)]
pub fn format_publish_error(
    phase: &str,
    failing_path: &Path,
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    err: &io::Error,
) -> String {
    let target = display_leaf_or_rel(failing_path, root);
    let os_words = sanitize_os_words(&strip_os_error_suffix(&err.to_string()));
    let holders = collect_holders(failing_path, root, exe_name, companion_dll);
    let holder_text = format_holders(&holders);

    let raw = if let Some(code) = err.raw_os_error().and_then(|c| u32::try_from(c).ok()) {
        let sym = win32_error_symbol(code);
        format!("{phase} '{target}' blocked: {os_words} [Win32 {code}: {sym}] ({holder_text})")
    } else {
        format!("{phase} '{target}' blocked: {os_words} ({holder_text})")
    };
    sanitize_http_keywords(&raw)
}

fn display_leaf_or_rel(failing_path: &Path, root: &Path) -> String {
    if let Ok(rel) = failing_path.strip_prefix(root) {
        let rel_str = rel.to_string_lossy();
        if !rel_str.is_empty() {
            return rel_str.into_owned();
        }
    }
    failing_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| failing_path.display().to_string())
}

fn strip_os_error_suffix(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut rest = trimmed;
    while let Some(idx) = rest.find(" (os error ") {
        let after = &rest[idx + " (os error ".len()..];
        if let Some(close) = after.find(')') {
            let digits = &after[..close];
            let valid = !digits.is_empty()
                && digits
                    .strip_prefix('-')
                    .unwrap_or(digits)
                    .bytes()
                    .all(|b| b.is_ascii_digit());
            if valid {
                out.push_str(&rest[..idx]);
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push_str(&rest[..idx + " (os error ".len()]);
        rest = after;
    }
    out.push_str(rest);
    out.trim().trim_end_matches('.').to_owned()
}

fn replace_ascii_ci(input: &str, needle: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(needle) {
        let at = pos + rel;
        out.push_str(&input[pos..at]);
        out.push_str(replacement);
        pos = at + needle.len();
    }
    out.push_str(&input[pos..]);
    out
}

fn sanitize_http_keywords(text: &str) -> String {
    let s = replace_ascii_ci(text, "timed out", "stalled");
    let s = replace_ascii_ci(&s, "timeout", "stall");
    replace_ascii_ci(&s, "refused", "denied")
}

fn sanitize_os_words(words: &str) -> String {
    let s = sanitize_http_keywords(words);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        "operation blocked by OS".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn format_holders(holders: &[(u32, String)]) -> String {
    if holders.is_empty() {
        return r"directory handle held by external watcher/antivirus; see Updates\apply.log"
            .to_owned();
    }
    let shown: Vec<String> = holders
        .iter()
        .take(MAX_REPORTED_HOLDERS)
        .map(|(pid, name)| format!("{name} (pid {pid})"))
        .collect();
    if holders.len() > MAX_REPORTED_HOLDERS {
        format!(
            "held by {}, +{} more",
            shown.join(", "),
            holders.len() - MAX_REPORTED_HOLDERS
        )
    } else {
        format!("held by {}", shown.join(", "))
    }
}

#[cold]
#[inline(never)]
fn collect_holders(
    failing_path: &Path,
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> Vec<(u32, String)> {
    let mut files = Vec::new();
    let mut push_file = |p: PathBuf| {
        if p.is_file()
            && !files
                .iter()
                .any(|e: &PathBuf| e.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy()))
        {
            files.push(p);
        }
    };
    push_file(failing_path.to_path_buf());
    if !exe_name.is_empty() {
        push_file(root.join(exe_name));
    }
    if let Some(dll) = companion_dll.filter(|s| !s.is_empty()) {
        push_file(root.join(dll));
    }

    let mut merged = query_restart_manager(&files);
    for (pid, name) in query_processes_under_root(root) {
        if !merged.iter().any(|(existing, _)| *existing == pid) {
            merged.push((pid, name));
        }
    }
    merged
}

struct ModuleGuard(HMODULE);

impl Drop for ModuleGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns the module handle loaded by `LoadLibraryExW`.
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
}

struct RmSessionGuard {
    handle: u32,
    end_fn: RmEndSessionFn,
}

impl Drop for RmSessionGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.handle` is a live Restart Manager session opened by `RmStartSession` while
        // `rstrtmgr.dll` remains loaded (guard drops before `ModuleGuard`).
        unsafe {
            (self.end_fn)(self.handle);
        }
    }
}

#[cold]
#[inline(never)]
#[allow(unsafe_code)]
fn query_restart_manager(files: &[PathBuf]) -> Vec<(u32, String)> {
    if files.is_empty() {
        return Vec::new();
    }
    let dll_w: Vec<u16> = "rstrtmgr.dll\0".encode_utf16().collect();
    // SAFETY: NUL-terminated UTF-16 system DLL name loaded exclusively from System32.
    let module = unsafe {
        LoadLibraryExW(dll_w.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
    };
    if module.is_null() {
        return Vec::new();
    }
    let _lib_guard = ModuleGuard(module);

    let (Some(start_raw), Some(reg_raw), Some(list_raw), Some(end_raw)) = (
        // SAFETY: `module` is a live `HMODULE` and symbol names are NUL-terminated ASCII.
        unsafe { GetProcAddress(module, b"RmStartSession\0".as_ptr()) },
        unsafe { GetProcAddress(module, b"RmRegisterResources\0".as_ptr()) },
        unsafe { GetProcAddress(module, b"RmGetList\0".as_ptr()) },
        unsafe { GetProcAddress(module, b"RmEndSession\0".as_ptr()) },
    ) else {
        return Vec::new();
    };
    type RawProc = unsafe extern "system" fn() -> isize;
    // SAFETY: function signatures match `rstrtmgr.dll` Win32 exports identically.
    let rm_start = unsafe { mem::transmute::<RawProc, RmStartSessionFn>(start_raw) };
    let rm_register = unsafe { mem::transmute::<RawProc, RmRegisterResourcesFn>(reg_raw) };
    let rm_get_list = unsafe { mem::transmute::<RawProc, RmGetListFn>(list_raw) };
    let rm_end = unsafe { mem::transmute::<RawProc, RmEndSessionFn>(end_raw) };

    let mut session = 0u32;
    let mut session_key = [0u16; CCH_RM_SESSION_KEY_BUF];
    // SAFETY: valid out-pointer and `CCH_RM_SESSION_KEY + 1` wide buffer.
    if unsafe { rm_start(&raw mut session, 0, session_key.as_mut_ptr()) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let _session_guard = RmSessionGuard {
        handle: session,
        end_fn: rm_end,
    };

    let wide_paths: Vec<Vec<u16>> = files.iter().map(|p| wide(p)).collect();
    let ptrs: Vec<*const u16> = wide_paths.iter().map(|w| w.as_ptr()).collect();
    // SAFETY: `ptrs` points to live NUL-terminated UTF-16 strings for the call duration.
    if unsafe {
        rm_register(
            session,
            ptrs.len() as u32,
            ptrs.as_ptr(),
            0,
            ptr::null(),
            0,
            ptr::null(),
        )
    } != ERROR_SUCCESS
    {
        return Vec::new();
    }

    let mut needed = 0u32;
    let mut count = 0u32;
    let mut reboot_reasons = 0u32;
    // SAFETY: probing required entry count with `count = 0` and null buffer.
    let probe = unsafe {
        rm_get_list(
            session,
            &raw mut needed,
            &raw mut count,
            ptr::null_mut(),
            &raw mut reboot_reasons,
        )
    };
    if probe != ERROR_MORE_DATA || needed == 0 {
        return Vec::new();
    }

    let cap = (needed as usize).min(64);
    let mut infos = vec![RmProcessInfo::default(); cap];
    let mut got = cap as u32;
    // SAFETY: `infos` owns `got` writable `RmProcessInfo` elements.
    let status = unsafe {
        rm_get_list(
            session,
            &raw mut needed,
            &raw mut got,
            infos.as_mut_ptr(),
            &raw mut reboot_reasons,
        )
    };
    if status != ERROR_SUCCESS && status != ERROR_MORE_DATA {
        return Vec::new();
    }

    // SAFETY: `GetCurrentProcessId` has no preconditions.
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    for info in &infos[..(got as usize).min(infos.len())] {
        let pid = info.process.dw_process_id;
        if pid == 0 || pid == self_pid || out.iter().any(|(p, _)| *p == pid) {
            continue;
        }
        let name = query_process_image_leaf(pid)
            .or_else(|| utf16_nul_string(&info.str_app_name))
            .unwrap_or_else(|| "process".to_owned());
        out.push((pid, sanitize_os_words(&name)));
    }
    out
}

#[cold]
#[inline(never)]
#[allow(unsafe_code)]
fn query_processes_under_root(root: &Path) -> Vec<(u32, String)> {
    let norm_root = normalize_win_prefix(&root.to_string_lossy());
    if norm_root.is_empty() {
        return Vec::new();
    }
    let prefix = format!("{norm_root}\\");
    // SAFETY: `GetCurrentProcessId` and `CreateToolhelp32Snapshot` have no preconditions.
    let self_pid = unsafe { GetCurrentProcessId() };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return Vec::new();
    }

    let mut found = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `snap` is a valid snapshot handle and `entry.dwSize` is initialized.
    let mut more = unsafe { Process32FirstW(snap, &raw mut entry) } != 0;
    while more {
        let pid = entry.th32ProcessID;
        if pid != 0
            && pid != self_pid
            && let Some(full) = query_process_image_path(pid)
        {
            let norm_full = normalize_win_prefix(&full);
            if norm_full.starts_with(&prefix) {
                let leaf = Path::new(&full)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "process".to_owned());
                found.push((pid, sanitize_os_words(&leaf)));
            }
        }
        // SAFETY: `snap` is a live snapshot handle and `entry` is initialized.
        more = unsafe { Process32NextW(snap, &raw mut entry) } != 0;
    }
    // SAFETY: `snap` is an owned snapshot handle closed once.
    unsafe {
        CloseHandle(snap);
    }
    found
}

#[allow(unsafe_code)]
fn query_process_image_path(pid: u32) -> Option<String> {
    // SAFETY: opens query-only handle and closes it once before returning.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `h` is a valid query handle and `buf` owns `len` writable `u16`s.
    let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &raw mut len) };
    // SAFETY: `h` is owned by this function and closed once.
    unsafe {
        CloseHandle(h);
    }
    (ok != 0 && len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

fn query_process_image_leaf(pid: u32) -> Option<String> {
    let full = query_process_image_path(pid)?;
    Path::new(&full)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
}

fn utf16_nul_string(buf: &[u16]) -> Option<String> {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn normalize_win_prefix(path: &str) -> String {
    let trimmed = path
        .strip_prefix(r"\\?\")
        .unwrap_or(path)
        .trim_end_matches('\\');
    trimmed.to_lowercase()
}