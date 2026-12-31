//! Timeout-bounded subprocess tests for macOS stack overflows on non-Rust pthreads and Rust
//! threads, verifying crash capture never spins at 100% CPU when a thread lacks a `sigaltstack`.

#![allow(unsafe_code)]

use std::path::PathBuf;
use std::time::Duration;

use super::super::{CrashKind, take_crash_reports_in};
use super::{TempDir, run_crash_child_timeout};

#[allow(unconditional_recursion)]
#[inline(never)]
fn overflow_stack_4k(n: u32) -> u8 {
    let mut frame = core::mem::MaybeUninit::<[u8; 4096]>::uninit();
    let ptr = frame.as_mut_ptr().cast::<u8>();
    // SAFETY: `ptr` points into the 4 KiB stack frame; volatile accesses prevent elision and
    // `memset` while forcing a store that hits the guard page on overflow.
    unsafe {
        std::ptr::write_volatile(ptr, n as u8);
        overflow_stack_4k(n.wrapping_add(1)).wrapping_add(std::ptr::read_volatile(ptr))
    }
}

#[inline(never)]
fn pad_then_overflow(steps: usize) -> u8 {
    if steps == 0 {
        return overflow_stack_4k(1);
    }
    let mut pad = core::mem::MaybeUninit::<[u8; 256]>::uninit();
    let ptr = pad.as_mut_ptr().cast::<u8>();
    // SAFETY: `ptr` points into the 256-byte stack frame; volatile accesses keep the frame live
    // and prevent tail-call elimination so each step shifts where the overflow lands.
    unsafe {
        std::ptr::write_volatile(ptr, steps as u8);
        pad_then_overflow(steps - 1).wrapping_add(std::ptr::read_volatile(ptr))
    }
}

extern "C" fn pthread_overflow_entry(arg: *mut std::ffi::c_void) -> *mut std::ffi::c_void {
    let encoded = arg.addr();
    let shift = encoded & 0xff;
    let with_altstack = (encoded & 0x100) != 0;
    if with_altstack {
        let size = 128 * 1024;
        // SAFETY: Allocate an anonymous alternate signal stack for this test pthread.
        unsafe {
            let mem = libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            assert_ne!(mem, libc::MAP_FAILED);
            let mut st: libc::stack_t = core::mem::zeroed();
            st.ss_sp = mem;
            st.ss_size = size;
            assert_eq!(libc::sigaltstack(&st, std::ptr::null_mut()), 0);
        }
    }
    let _ = std::hint::black_box(pad_then_overflow(shift));
    std::ptr::null_mut()
}

pub(super) fn run_subprocess_mode(mode: &str) -> bool {
    if mode == "rust_thread_overflow" {
        // SAFETY: Guard against an orphaned spinning child if the parent exits early.
        unsafe { libc::alarm(10) };
        let handle = std::thread::spawn(|| std::hint::black_box(overflow_stack_4k(1)));
        drop(handle.join());
        return true;
    }
    let (with_altstack, raw_shift) = if let Some(s) = mode.strip_prefix("pthread_overflow_altstack:")
    {
        (true, s)
    } else if let Some(s) = mode.strip_prefix("pthread_overflow:") {
        (false, s)
    } else {
        return false;
    };
    let shift: usize = raw_shift.parse().expect("shift");
    let encoded = shift | if with_altstack { 0x100 } else { 0 };
    // SAFETY: Spawn a raw non-Rust pthread with default attributes and wait for it to overflow its
    // stack; `alarm` bounds lifetime if the parent exits unexpectedly.
    unsafe {
        libc::alarm(10);
        let mut thread: libc::pthread_t = core::mem::zeroed();
        let rc = libc::pthread_create(
            &mut thread,
            std::ptr::null(),
            pthread_overflow_entry,
            std::ptr::without_provenance_mut(encoded),
        );
        assert_eq!(rc, 0, "pthread_create failed: {rc}");
        libc::pthread_join(thread, std::ptr::null_mut());
    }
    true
}

#[test]
fn forced_macos_pthread_and_rust_stack_overflow_never_hang() {
    let timeout = Duration::from_secs(5);
    for shift in 0..16usize {
        let dir = TempDir::new(&format!("macos-pthread-so-{shift}"));
        let mode = format!("pthread_overflow:{shift}");
        let status = run_crash_child_timeout(&mode, &dir.0, None, timeout);
        assert!(!status.success(), "{mode} should terminate abnormally");
        for r in take_crash_reports_in(&dir.0) {
            assert!(matches!(r.kind, CrashKind::Signal(libc::SIGSEGV | libc::SIGBUS)));
        }
    }

    for shift in 0..16usize {
        let dir = TempDir::new(&format!("macos-pthread-alt-{shift}"));
        let mode = format!("pthread_overflow_altstack:{shift}");
        let status = run_crash_child_timeout(&mode, &dir.0, None, timeout);
        assert!(!status.success(), "{mode} should terminate abnormally");
        let reports = take_crash_reports_in(&dir.0);
        assert_eq!(reports.len(), 1, "{mode} with sigaltstack must write a report");
        assert!(matches!(reports[0].kind, CrashKind::Signal(libc::SIGSEGV | libc::SIGBUS)));
        assert!(!reports[0].frames.is_empty(), "{mode} report should capture frames");
    }

    let dir = TempDir::new("macos-rust-so");
    let stderr_path: PathBuf = dir.0.join("stderr.txt");
    let status = run_crash_child_timeout("rust_thread_overflow", &dir.0, Some(&stderr_path), timeout);
    assert!(!status.success(), "rust_thread_overflow should terminate abnormally");
    let reports = take_crash_reports_in(&dir.0);
    assert_eq!(reports.len(), 1, "Rust thread stack overflow must write a report");
    assert!(matches!(reports[0].kind, CrashKind::Signal(libc::SIGSEGV | libc::SIGBUS)));
    assert!(!reports[0].frames.is_empty());
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    assert!(
        stderr.contains("overflowed its stack"),
        "expected Rust stack-overflow handler to run, stderr was: {stderr:?}"
    );
}
