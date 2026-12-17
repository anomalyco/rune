//! Linux zero-polling wall-clock and time-zone watcher using
//! `timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK | TFD_CLOEXEC)` armed with
//! `TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET` (fires `ECANCELED` immediately on system clock
//! steps or resume from suspend), paired with an `inotify` watch on `/etc` and `/etc/localtime` /
//! `TZ` metadata checks on wake. Cleanly stopped via `eventfd` on `Drop`.

#![allow(unsafe_code)]

use std::ffi::{CString, OsString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{ClockEmit, classify_linux_clock_wake};

/// Linux `<sys/timerfd.h>` `TFD_TIMER_ABSTIME`.
const TFD_TIMER_ABSTIME: libc::c_int = 1 << 0;
/// Linux `<sys/timerfd.h>` `TFD_TIMER_CANCEL_ON_SET`.
const TFD_TIMER_CANCEL_ON_SET: libc::c_int = 1 << 1;
/// Far-future re-arm horizon (1 year in seconds) so the `CLOCK_REALTIME` timerfd stays armed
/// without waking periodically while remaining well inside 32- and 64-bit `time_t`.
const REARM_HORIZON_SECS: i64 = 365 * 24 * 60 * 60;
/// `inotify` watch mask on `/etc` covering in-place writes, atomic replacements, metadata updates,
/// and removal or move-away of `/etc/localtime` (which reverts the system time zone to UTC).
#[doc(hidden)] pub const ETC_INOTIFY_MASK: u32 = libc::IN_CLOSE_WRITE
    | libc::IN_MOVED_TO
    | libc::IN_MOVED_FROM
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_ATTRIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocaltimeStat {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

fn localtime_stat(path: &Path) -> Option<LocaltimeStat> {
    let meta = std::fs::metadata(path).ok()?;
    Some(LocaltimeStat {
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.size(),
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    })
}

#[derive(Debug, PartialEq, Eq)]
struct TzFingerprint {
    tz: Option<OsString>,
    tzdir: Option<OsString>,
    localtime: Option<LocaltimeStat>,
}

impl TzFingerprint {
    fn current(localtime_path: &Path, check_tz_env: bool) -> Self {
        let tz = if check_tz_env { crate::env::var_os("TZ") } else { None };
        let tzdir = if check_tz_env { crate::env::var_os("TZDIR") } else { None };
        let localtime = if tz.is_none() { localtime_stat(localtime_path) } else { None };
        Self { tz, tzdir, localtime }
    }
}

#[allow(clippy::useless_conversion, clippy::unnecessary_fallible_conversions)]
fn arm_cancel_on_set(timer_fd: libc::c_int) -> bool {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` is a valid out-pointer to `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) } != 0 {
        return false;
    }
    let target_sec = i64::from(now.tv_sec).saturating_add(REARM_HORIZON_SECS);
    let tv_sec = libc::time_t::try_from(target_sec).unwrap_or(libc::time_t::MAX);
    let spec = libc::itimerspec {
        it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
        it_value: libc::timespec { tv_sec, tv_nsec: 0 },
    };
    // SAFETY: `timer_fd` is a live `CLOCK_REALTIME` timerfd and `spec` is initialized.
    unsafe {
        libc::timerfd_settime(
            timer_fd,
            TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET,
            &spec,
            std::ptr::null_mut(),
        ) == 0
    }
}

fn open_dir_inotify(dir: &Path) -> Option<OwnedFd> {
    let c_dir = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `inotify_init1` takes flags only and returns a new fd or -1.
    let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a newly created valid fd owned exclusively here.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `c_dir` is a valid NUL-terminated path and `fd` is a valid inotify fd.
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), c_dir.as_ptr(), ETC_INOTIFY_MASK) };
    (wd >= 0).then_some(fd)
}

fn drain_fd(fd: libc::c_int) {
    let mut buf = [0u8; 512];
    loop {
        // SAFETY: `fd` is non-blocking and `buf` is valid writable storage of `buf.len()` bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

/// Background Linux watcher monitoring `CLOCK_REALTIME` discontinuities via `timerfd`
/// (`TFD_TIMER_CANCEL_ON_SET`) and `/etc/localtime` changes via `inotify`. Dropping signals the
/// `eventfd` and joins the worker thread cleanly.
#[doc(hidden)] pub struct LinuxClockWatch {
    stop_fd: Arc<OwnedFd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LinuxClockWatch {
    #[doc(hidden)] pub fn new(emit: ClockEmit) -> Option<Self> {
        Self::new_in_dir(emit, PathBuf::from("/etc"), true)
    }

    #[doc(hidden)] pub fn new_in_dir(emit: ClockEmit, etc_dir: PathBuf, check_tz_env: bool) -> Option<Self> {
        // SAFETY: creating non-blocking close-on-exec timerfd and eventfd descriptors.
        let timer_raw = unsafe {
            libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC)
        };
        if timer_raw < 0 {
            return None;
        }
        // SAFETY: `timer_raw` is a valid newly created fd.
        let timer_fd = unsafe { OwnedFd::from_raw_fd(timer_raw) };
        if !arm_cancel_on_set(timer_fd.as_raw_fd()) {
            return None;
        }

        // SAFETY: creating a non-blocking close-on-exec eventfd for clean worker shutdown.
        let stop_raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if stop_raw < 0 {
            return None;
        }
        // SAFETY: `stop_raw` is a valid newly created fd.
        let stop_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(stop_raw) });
        let worker_stop = Arc::clone(&stop_fd);
        let inotify_fd = open_dir_inotify(&etc_dir);
        let localtime_path = etc_dir.join("localtime");
        let initial_tz = TzFingerprint::current(&localtime_path, check_tz_env);

        let spawned = std::thread::Builder::new()
            .name("rune-clock-watch".into())
            .spawn(move || {
                watch_loop(
                    emit,
                    worker_stop,
                    timer_fd,
                    inotify_fd,
                    localtime_path,
                    check_tz_env,
                    initial_tz,
                )
            });

        spawned.ok().map(|thread| Self { stop_fd, thread: Some(thread) })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn stop_fd_weak(&self) -> std::sync::Weak<OwnedFd> {
        Arc::downgrade(&self.stop_fd)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn has_thread(&self) -> bool {
        self.thread.is_some()
    }
}

impl Drop for LinuxClockWatch {
    fn drop(&mut self) {
        let one: u64 = 1;
        // SAFETY: `stop_fd` is a valid `eventfd`; writing an 8-byte `u64` wakes `poll()` on the
        // worker thread immediately.
        unsafe {
            let written = libc::write(
                self.stop_fd.as_raw_fd(),
                (&one as *const u64).cast(),
                std::mem::size_of::<u64>(),
            );
            _ = written;
        }
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            eprintln!("rune: Linux clock watcher thread panicked");
        }
    }
}

fn watch_loop(
    emit: ClockEmit,
    stop_fd: Arc<OwnedFd>,
    timer_fd: OwnedFd,
    inotify_fd: Option<OwnedFd>,
    localtime_path: PathBuf,
    check_tz_env: bool,
    mut last_tz: TzFingerprint,
) {
    let mut fds = [
        libc::pollfd { fd: stop_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: timer_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd {
            fd: inotify_fd.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let nfds: libc::nfds_t = if inotify_fd.is_some() { 3 } else { 2 };

    loop {
        for pfd in fds.iter_mut().take(nfds as usize) {
            pfd.revents = 0;
        }
        // SAFETY: `fds` has `nfds` valid initialized `pollfd` entries.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), nfds, -1) };
        if ready < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return;
        }
        if fds[0].revents != 0 {
            return;
        }

        let mut timer_canceled = false;
        if (fds[1].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
            let mut expirations: u64 = 0;
            // SAFETY: `timer_fd` is a live timerfd and `expirations` is an 8-byte writable buffer.
            let n = unsafe {
                libc::read(
                    timer_fd.as_raw_fd(),
                    (&mut expirations as *mut u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error().raw_os_error();
                if err == Some(libc::ECANCELED) {
                    timer_canceled = true;
                } else if err != Some(libc::EAGAIN) && err != Some(libc::EINTR) {
                    return;
                }
            }
            if !arm_cancel_on_set(timer_fd.as_raw_fd()) {
                return;
            }
        }

        let mut inotify_fired = false;
        if let Some(ref ino) = inotify_fd
            && (fds[2].revents & libc::POLLIN) != 0
        {
            drain_fd(ino.as_raw_fd());
            inotify_fired = true;
        }

        if timer_canceled || inotify_fired {
            let next_tz = TzFingerprint::current(&localtime_path, check_tz_env);
            let tz_changed = next_tz != last_tz;
            if tz_changed {
                last_tz = next_tz;
            }
            if let Some(kind) = classify_linux_clock_wake(tz_changed, timer_canceled) {
                emit(kind);
            }
        }
    }
}