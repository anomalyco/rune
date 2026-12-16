//! Redirects Rust `stdout` and `stderr` to Android logcat under tag `Rune`, and installs a
//! panic hook that logs panics at `ANDROID_LOG_ERROR` priority.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::io::{BufRead, BufReader};
use std::os::fd::FromRawFd;
use std::sync::Once;

#[link(name = "log")]
unsafe extern "C" {}

fn write_log(priority: rune_core::android_ffi::android_LogPriority, text: &str) {
    const STACK_CAP: usize = 512;
    let bytes = text.as_bytes();
    let mut stack = [0u8; STACK_CAP];
    let heap: CString;
    let cstr: &CStr = if bytes.len() < STACK_CAP {
        for (dst, &b) in stack[..bytes.len()].iter_mut().zip(bytes) {
            *dst = if b == 0 { b' ' } else { b };
        }
        stack[bytes.len()] = 0;
        let Ok(c) = CStr::from_bytes_with_nul(&stack[..=bytes.len()]) else {
            return;
        };
        c
    } else {
        let mut buf = Vec::with_capacity(bytes.len() + 1);
        buf.extend(bytes.iter().map(|&b| if b == 0 { b' ' } else { b }));
        let Ok(c) = CString::new(buf) else {
            return;
        };
        heap = c;
        &heap
    };
    // SAFETY: both tag and message are valid NUL-terminated C strings.
    unsafe {
        rune_core::android_ffi::__android_log_write(
            priority.0 as std::os::raw::c_int,
            c"Rune".as_ptr(),
            cstr.as_ptr(),
        );
    }
}

/// Installs stdout/stderr logcat forwarding and the panic log hook once per process.
pub(super) fn install() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            write_log(rune_core::android_ffi::android_LogPriority::ANDROID_LOG_ERROR, &format!("panic: {info}"));
            prev_hook(info);
        }));

        let mut fds: [libc::c_int; 2] = [0; 2];
        // SAFETY: `fds` is a valid 2-int buffer for `pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return;
        }
        let read_fd = fds[0];
        let write_fd = fds[1];
        // SAFETY: redirecting stdout (1) and stderr (2) to the pipe write end is atomic via `dup2`.
        unsafe {
            libc::dup2(write_fd, libc::STDOUT_FILENO);
            libc::dup2(write_fd, libc::STDERR_FILENO);
            libc::close(write_fd);
        }
        std::thread::Builder::new()
            .name("rune-logcat".into())
            .spawn(move || {
                // SAFETY: `read_fd` is an owned open file descriptor from `pipe`.
                let file = unsafe { std::fs::File::from_raw_fd(read_fd) };
                let mut reader = BufReader::new(file);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if line.ends_with('\n') {
                                line.pop();
                                if line.ends_with('\r') {
                                    line.pop();
                                }
                            }
                            if !line.is_empty() {
                                write_log(rune_core::android_ffi::android_LogPriority::ANDROID_LOG_INFO, &line);
                            }
                            if line.capacity() > 4096 {
                                line.shrink_to(1024);
                            }
                        }
                    }
                }
            })
            .ok();
    });
}
