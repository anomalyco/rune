//! Windows process enumeration, graceful `WM_CLOSE` + `TerminateProcess` shutdown, raw command
//! line retrieval, and CNG SHA-256 file hashing.

use std::path::Path;
use std::ptr;
use std::time::Duration;

use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use rune_win32::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use rune_win32::Win32::System::Environment::GetCommandLineW;
use rune_win32::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
    WaitForMultipleObjects,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    WM_CLOSE,
};
use rune_win32::core::BOOL;

use super::scheme::same_path;

/// Monotonic milliseconds since boot via `GetTickCount64` (avoids disallowed `Instant::now` so
/// this module builds with or without `rune-core`).
#[allow(unsafe_code)]
fn tick_ms() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
    }
    // SAFETY: `GetTickCount64` takes no arguments and has no preconditions.
    unsafe { GetTickCount64() }
}

/// Returns the process's raw UTF-16 command line via `GetCommandLineW`.
#[allow(unsafe_code)]
pub fn raw_command_line() -> Option<String> {
    // SAFETY: Windows owns the NUL-terminated command line string for the process lifetime.
    unsafe {
        let cmd = GetCommandLineW();
        if cmd.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *cmd.add(len) != 0 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(cmd, len)).ok()
    }
}

/// Hashes an open file using Windows CNG SHA-256, reusing the caller's 64 KiB scratch buffer.
#[allow(unsafe_code)]
pub fn file_sha256(
    file: &mut std::fs::File,
    buffer: &mut [u8; 64 * 1024],
) -> std::io::Result<[u8; 32]> {
    use std::ffi::c_void;
    use std::io::{self, Read as _};

    type Handle = *mut c_void;
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptCreateHash(
            algorithm: Handle,
            hash: *mut Handle,
            object: *mut u8,
            size: u32,
            secret: *const u8,
            len: u32,
            flags: u32,
        ) -> i32;
        fn BCryptHashData(hash: Handle, data: *const u8, len: u32, flags: u32) -> i32;
        fn BCryptFinishHash(hash: Handle, digest: *mut u8, len: u32, flags: u32) -> i32;
        fn BCryptDestroyHash(hash: Handle) -> i32;
    }
    struct Hash(Handle);
    impl Drop for Hash {
        fn drop(&mut self) {
            // SAFETY: owns one live CNG hash handle returned by `BCryptCreateHash`.
            unsafe { BCryptDestroyHash(self.0) };
        }
    }
    fn check(status: i32) -> io::Result<()> {
        if status >= 0 {
            Ok(())
        } else {
            Err(io::Error::other(format!("CNG SHA-256 failed: {status:#x}")))
        }
    }
    // `BCRYPT_SHA256_ALG_HANDLE` is the documented Windows 10+ pseudo-handle (`bcrypt.h`).
    let mut raw: Handle = ptr::null_mut();
    // SAFETY: CNG allocates the hash object and writes the handle into `raw`.
    check(unsafe {
        BCryptCreateHash(
            ptr::without_provenance_mut(0x41),
            &raw mut raw,
            ptr::null_mut(),
            0,
            ptr::null(),
            0,
            0,
        )
    })?;
    let hash = Hash(raw);
    loop {
        let len = file.read(buffer)?;
        if len == 0 {
            break;
        }
        // SAFETY: `len <= buffer.len()` and `hash.0` is live for the duration of the call.
        check(unsafe { BCryptHashData(hash.0, buffer.as_ptr(), len as u32, 0) })?;
    }
    let mut digest = [0u8; 32];
    // SAFETY: `digest` has SHA-256's exact 32-byte output length.
    check(unsafe { BCryptFinishHash(hash.0, digest.as_mut_ptr(), 32, 0) })?;
    Ok(digest)
}

/// Returns the PIDs of every other process whose executable image resides under `root`.
pub fn running_under(root: &Path) -> Vec<u32> {
    running_for_install(root, None)
}

/// Returns the PIDs of every other process whose executable image path matches `exe`.
pub fn running_exe(exe: &Path) -> Vec<u32> {
    running_images(&|path| same_path(Path::new(path), exe))
}

/// Returns the PIDs of every other process whose executable image resides under `root` or
/// matches `extra_exe`.
pub fn running_for_install(root: &Path, extra_exe: Option<&Path>) -> Vec<u32> {
    running_images(&image_filter(root, extra_exe))
}

fn image_filter<'a>(root: &Path, extra_exe: Option<&'a Path>) -> impl Fn(&str) -> bool + use<'a> {
    let prefix = format!(
        "{}\\",
        root.to_string_lossy().trim_end_matches('\\').to_lowercase()
    );
    move |path| {
        starts_with_folded(path, &prefix)
            || extra_exe.is_some_and(|exe| same_path(Path::new(path), exe))
    }
}

#[allow(unsafe_code)]
fn running_images(matches: &dyn Fn(&str) -> bool) -> Vec<u32> {
    // SAFETY: `GetCurrentProcessId` has no preconditions.
    let me = unsafe { GetCurrentProcessId() };
    let mut found = Vec::new();
    // SAFETY: walks an owned ToolHelp32 snapshot closed before return; `dwSize` is initialized.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &raw mut entry) != 0;
        while more {
            let pid = entry.th32ProcessID;
            if pid != me && image(pid).as_deref().is_some_and(matches) {
                found.push(pid);
            }
            more = Process32NextW(snap, &raw mut entry) != 0;
        }
        CloseHandle(snap);
    }
    found
}

fn starts_with_folded(path: &str, lower_prefix: &str) -> bool {
    if !path.is_ascii() {
        return path.to_lowercase().starts_with(lower_prefix);
    }
    path.as_bytes()
        .get(..lower_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(lower_prefix.as_bytes()))
}

#[allow(unsafe_code)]
fn image(pid: u32) -> Option<String> {
    // SAFETY: opens a query-only handle to `pid` and closes it once before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let name = image_name(process);
        CloseHandle(process);
        name
    }
}

#[allow(unsafe_code)]
fn image_name(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `process` is a valid query handle and `buf` outlives the call.
    if unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            buf.as_mut_ptr(),
            &raw mut len,
        )
    } == 0
    {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Posts `WM_CLOSE` to top-level visible windows of processes running under `root`, waits up to
/// `grace`, and terminates any stragglers after re-verifying their image path.
pub fn close_running(root: &Path, grace: Duration) -> bool {
    close_for_install(root, None, grace, true)
}

/// Closes every process under `root` (plus optional `extra_exe`), optionally sending `WM_CLOSE`
/// first, waiting up to `grace`, and terminating stragglers after re-verifying their image path.
#[allow(unsafe_code)]
pub fn close_for_install(
    root: &Path,
    extra_exe: Option<&Path>,
    grace: Duration,
    send_wm_close: bool,
) -> bool {
    let matches = image_filter(root, extra_exe);
    let running = || running_images(&matches);
    let pids = running();
    if pids.is_empty() {
        return true;
    }
    if send_wm_close {
        for hwnd in windows_of(&pids) {
            // SAFETY: posting `WM_CLOSE` to a window handle; a closed window simply fails harmlessly.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
    }
    if wait_for_exit(&running, grace) {
        return true;
    }
    for pid in running() {
        // SAFETY: opens query/terminate handle, rechecks image path against PID reuse, and closes it.
        unsafe {
            let process = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if !process.is_null() {
                if image_name(process).as_deref().is_some_and(&matches) {
                    TerminateProcess(process, 1);
                }
                CloseHandle(process);
            }
        }
    }
    wait_for_exit(&running, Duration::from_millis(500))
}

const MAXIMUM_WAIT_OBJECTS: usize = 64;

struct ProcessHandles(Vec<HANDLE>);

impl ProcessHandles {
    #[allow(unsafe_code)]
    fn remove(&mut self, index: usize) {
        let handle = self.0.swap_remove(index);
        // SAFETY: `handle` is an owned non-null handle returned by `OpenProcess`, closed once here.
        unsafe { CloseHandle(handle) };
    }
}

impl Drop for ProcessHandles {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        for handle in self.0.drain(..) {
            // SAFETY: each handle is an owned non-null handle from `OpenProcess`, closed once here.
            unsafe { CloseHandle(handle) };
        }
    }
}

#[allow(unsafe_code)]
fn open_wait_handles(pids: &[u32]) -> Option<ProcessHandles> {
    let mut handles = ProcessHandles(Vec::with_capacity(pids.len()));
    for &pid in pids {
        if pid == 0 {
            return None;
        }
        // SAFETY: opens a synchronize-only handle to `pid`; owned and closed by `ProcessHandles`.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if !handle.is_null() {
            handles.0.push(handle);
            continue;
        }
        // SAFETY: reads this thread's last Win32 error set by the failed `OpenProcess` call above.
        let err = unsafe { GetLastError() };
        if err != ERROR_INVALID_PARAMETER {
            return None;
        }
    }
    Some(handles)
}

#[allow(unsafe_code)]
fn wait_handles_until(mut handles: ProcessHandles, start: u64, budget: u64) -> bool {
    while !handles.0.is_empty() {
        let remaining = budget.saturating_sub(tick_ms().saturating_sub(start));
        if remaining == 0 {
            return false;
        }
        // Clamp below `u32::MAX` (`INFINITE`) so we never wait unboundedly.
        let wait_ms = remaining.min(u64::from(u32::MAX - 1)) as u32;
        let count = handles.0.len() as u32;
        // SAFETY: `count` is in `1..=64` and `handles.0` holds `count` live owned handles.
        let res = unsafe { WaitForMultipleObjects(count, handles.0.as_ptr(), 0, wait_ms) };
        if let Some(offset) = res.checked_sub(WAIT_OBJECT_0)
            && (offset as usize) < handles.0.len()
        {
            handles.remove(offset as usize);
            continue;
        }
        if res == WAIT_TIMEOUT {
            continue;
        }
        return false;
    }
    true
}

fn wait_for_exit(running: &dyn Fn() -> Vec<u32>, grace: Duration) -> bool {
    let start = tick_ms();
    let budget = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);
    let mut prev_pids = Vec::new();
    loop {
        let pids = running();
        if pids.is_empty() {
            return true;
        }
        let remaining = budget.saturating_sub(tick_ms().saturating_sub(start));
        if remaining == 0 {
            return false;
        }
        if pids.len() <= MAXIMUM_WAIT_OBJECTS
            && pids != prev_pids
            && let Some(handles) = open_wait_handles(&pids)
        {
            let had_handles = !handles.0.is_empty();
            prev_pids = pids;
            if wait_handles_until(handles, start, budget) {
                if had_handles {
                    continue;
                }
                if running().is_empty() {
                    return true;
                }
            }
        }
        prev_pids.clear();
        let remaining = budget.saturating_sub(tick_ms().saturating_sub(start));
        if remaining == 0 {
            return running().is_empty();
        }
        std::thread::sleep(Duration::from_millis(remaining.min(50)));
    }
}

#[allow(unsafe_code)]
fn windows_of(pids: &[u32]) -> Vec<HWND> {
    struct Walk<'a> {
        pids: &'a [u32],
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, walk: LPARAM) -> BOOL {
        // SAFETY: `walk` points to the stack-local `Walk` passed to `EnumWindows`, valid for the
        // entire synchronous enumeration.
        unsafe {
            let walk = &mut *ptr::with_exposed_provenance_mut::<Walk<'_>>(walk as usize);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &raw mut pid);
            let owner = GetWindow(hwnd, GW_OWNER);
            let owned = !owner.is_null() && owner != INVALID_HANDLE_VALUE;
            if walk.pids.contains(&pid) && IsWindowVisible(hwnd) != 0 && !owned {
                walk.found.push(hwnd);
            }
            1
        }
    }
    let mut walk = Walk {
        pids,
        found: Vec::new(),
    };
    // SAFETY: `each` only mutates `walk`, which lives on this stack frame until `EnumWindows` returns.
    unsafe { EnumWindows(Some(each), (&raw mut walk).expose_provenance() as isize) };
    walk.found
}
