use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use crate::runtime::Waker;

static SIGTERM_LOCK: Mutex<()> = Mutex::new(());
static SIGTERM_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);
static IN_SIGTERM_HANDLER: AtomicUsize = AtomicUsize::new(0);

const BYTE_SIGTERM: u8 = 1;
const BYTE_SHUTDOWN: u8 = 2;

#[cfg(any(target_os = "linux", target_os = "l4re", target_os = "hurd"))]
fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: `__errno_location` returns the calling thread's `errno` slot and is
    // async-signal-safe.
    unsafe { libc::__errno_location() }
}

#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "dragonfly",
))]
fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: `__error` returns the calling thread's `errno` slot and is async-signal-safe.
    unsafe { libc::__error() }
}

#[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: `__errno` returns the calling thread's `errno` slot and is async-signal-safe.
    unsafe { libc::__errno() }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "l4re",
    target_os = "hurd",
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "android",
    target_os = "netbsd",
    target_os = "openbsd",
)))]
fn errno_ptr() -> *mut libc::c_int {
    std::ptr::null_mut()
}

extern "C" fn on_sigterm(_sig: libc::c_int) {
    let errno_slot = errno_ptr();
    let saved_errno = if errno_slot.is_null() {
        0
    } else {
        // SAFETY: `errno_slot` is non-null and points to the calling thread's `errno`.
        unsafe { *errno_slot }
    };

    IN_SIGTERM_HANDLER.fetch_add(1, Ordering::SeqCst);
    let fd = SIGTERM_PIPE_WRITE.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = BYTE_SIGTERM;
        // SAFETY: `libc::write` of 1 byte to a non-blocking pipe fd is async-signal-safe,
        // and `disarm_sigterm` spins until `IN_SIGTERM_HANDLER == 0` before closing `fd`.
        unsafe {
            let _ = libc::write(fd, (&raw const byte).cast(), 1);
        }
    }
    IN_SIGTERM_HANDLER.fetch_sub(1, Ordering::Release);

    if !errno_slot.is_null() {
        // SAFETY: restores the calling thread's original `errno` before returning.
        unsafe {
            *errno_slot = saved_errno;
        }
    }
}

/// Disarms `on_sigterm`, restores `SIG_DFL` if our handler is still installed,
/// and waits for any in-flight signal handler to exit before the caller closes `write_fd`.
/// Caller must hold `SIGTERM_LOCK`.
fn disarm_sigterm() {
    SIGTERM_PIPE_WRITE.store(-1, Ordering::SeqCst);
    // SAFETY: queries and conditionally restores the process `SIGTERM` disposition.
    unsafe {
        let mut cur: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGTERM, std::ptr::null(), &raw mut cur) == 0
            && cur.sa_sigaction == on_sigterm as *const () as usize
        {
            let mut dfl: libc::sigaction = std::mem::zeroed();
            dfl.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&raw mut dfl.sa_mask);
            let _ = libc::sigaction(libc::SIGTERM, &raw const dfl, std::ptr::null_mut());
        }
    }
    while IN_SIGTERM_HANDLER.load(Ordering::SeqCst) != 0 {
        std::hint::spin_loop();
    }
}

#[doc(hidden)] pub struct Guard {
    write_fd: i32,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        {
            let _lock = SIGTERM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            disarm_sigterm();
            let reader_finished = self.thread.as_ref().is_some_and(JoinHandle::is_finished);
            // SAFETY: `disarm_sigterm` ensured no signal handler can touch `self.write_fd`;
            // skip the shutdown byte if the reader already exited to avoid `EPIPE`/`SIGPIPE`.
            unsafe {
                if !reader_finished {
                    let byte = BYTE_SHUTDOWN;
                    let _ = libc::write(self.write_fd, (&raw const byte).cast(), 1);
                }
                let _ = libc::close(self.write_fd);
            }
        }
        if let Some(handle) = self.thread.take() {
            handle.join().ok();
        }
    }
}

#[doc(hidden)] pub fn install(stop: Arc<AtomicBool>, wake: Waker) -> Option<Guard> {
    let _lock = SIGTERM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if SIGTERM_PIPE_WRITE.load(Ordering::Acquire) >= 0 {
        return None;
    }
    let mut fds = [-1i32; 2];
    // SAFETY: `fds` is a valid 2-element array for `libc::pipe`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // SAFETY: `fcntl` on freshly created pipe descriptors sets `FD_CLOEXEC` and `O_NONBLOCK`.
    let nonblock_ok = unsafe {
        let _ = libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let _ = libc::fcntl(write_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let flags = libc::fcntl(write_fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(write_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    };
    if !nonblock_ok {
        // SAFETY: closing our own unused pipe descriptors when `O_NONBLOCK` fails.
        unsafe {
            let _ = libc::close(read_fd);
            let _ = libc::close(write_fd);
        }
        return None;
    }

    // Only install if the process hasn't installed a custom SIGTERM handler.
    // SAFETY: zeroed `sigaction` structs are valid inputs for `libc::sigaction`.
    let installed = unsafe {
        let mut prev: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGTERM, std::ptr::null(), &raw mut prev) != 0
            || prev.sa_sigaction != libc::SIG_DFL
        {
            false
        } else {
            SIGTERM_PIPE_WRITE.store(write_fd, Ordering::SeqCst);
            let mut next: libc::sigaction = std::mem::zeroed();
            next.sa_sigaction = on_sigterm as *const () as usize;
            next.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
            libc::sigemptyset(&raw mut next.sa_mask);
            if libc::sigaction(libc::SIGTERM, &raw const next, std::ptr::null_mut()) == 0 {
                true
            } else {
                SIGTERM_PIPE_WRITE.store(-1, Ordering::SeqCst);
                false
            }
        }
    };

    if !installed {
        // SAFETY: closing our own unused pipe descriptors.
        unsafe {
            let _ = libc::close(read_fd);
            let _ = libc::close(write_fd);
        }
        return None;
    }

    let thread = std::thread::Builder::new()
        .name("rune-headless-inspect-sig".into())
        .spawn(move || {
            let mut byte = 0u8;
            loop {
                // SAFETY: `read_fd` is owned exclusively by this thread until closed below.
                let n = unsafe { libc::read(read_fd, (&raw mut byte).cast(), 1) };
                if n > 0 {
                    if byte == BYTE_SIGTERM {
                        stop.store(true, Ordering::Release);
                        (wake)();
                    }
                    break;
                }
                if n == 0
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    break;
                }
            }
            // SAFETY: `read_fd` is owned exclusively by this thread.
            unsafe {
                let _ = libc::close(read_fd);
            }
        })
        .ok();

    let Some(thread) = thread else {
        disarm_sigterm();
        // SAFETY: `disarm_sigterm` waited for any in-flight handler to exit before closing fds.
        unsafe {
            let _ = libc::close(read_fd);
            let _ = libc::close(write_fd);
        }
        return None;
    };

    Some(Guard { write_fd, thread: Some(thread) })
}
