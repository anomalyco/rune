use std::ffi::CString;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::handoff::{
    ACCEPTED, ANSWER_WITHIN, DecodedMessage, HANDED_WAIT, HEAD_LEN, MAGIC_LEN, MAGIC_V2, MAGIC_V3, MAX_MESSAGE,
    QUITTING, REACH_FOR, decode_v2, decode_v3, message, relaunched,
};

/// `sockaddr_un`'s path holds 108 bytes on Linux, 104 on macOS, its NUL included.
#[cfg(not(target_os = "macos"))]
#[doc(hidden)] pub const PATH_MAX: usize = 107;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub const PATH_MAX: usize = 103;

/// The claimed socket's path and inode (a launch that took it over binds its own there, which
/// `release` leaves alone), and the listener's thread.
#[doc(hidden)] pub static CLAIMED: OnceLock<(PathBuf, u64)> = OnceLock::new();
/// The app id claimed by `single_instance`, kept until `App::run` decides whether to serve
/// `org.freedesktop.Application` on the session bus (`App::single_instance_dbus`).
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub static CLAIMED_ID: OnceLock<String> = OnceLock::new();
/// Ensures `dbus::serve` runs at most once per claimed process.
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub static DBUS_STARTED: AtomicBool = AtomicBool::new(false);
#[doc(hidden)] pub static LISTENER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
/// `release` asked the listener to stop.
#[doc(hidden)] pub static RELEASED: AtomicBool = AtomicBool::new(false);

#[doc(hidden)] pub fn claim(id: &str) -> bool {
    // No runtime folder of the user's own: run unclaimed rather than not at all.
    let Some(path) = socket_path(id) else { return true };
    let mut handed = crate::relaunch::handed_from().map(|pid| (pid, crate::time::now() + HANDED_WAIT));
    // One launch at a time decides: between finding the socket stale (or its process hung) and
    // binding its own, no other launch looks. The kernel lets go of a killed holder's lock.
    let Ok(lock) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock")) else { return true };
    if lock.lock().is_err() {
        return true;
    }
    let deadline = crate::time::now() + REACH_FOR;
    let mut backoff = Duration::from_millis(1);
    loop {
        match UnixListener::bind(&path) {
            Ok(listener) => {
                let claimed = claimed(path, listener);
                #[cfg(all(target_os = "linux", feature = "dbus"))]
                {
                    CLAIMED_ID.set(id.to_owned()).ok();
                }
                return claimed;
            }
            Err(e) if e.kind() == ErrorKind::AddrInUse => {}
            Err(_) => return true,
        }
        // A launch a quitting process handed on waits for it to let go (`release_instance`).
        if let Some((pid, until)) = handed
            && crate::time::now() < until
            && crate::relaunch::alive(pid)
        {
            if wait_for_release(&path, Some(pid), until, &mut backoff) {
                handed = None;
            }
            continue;
        }
        match send(&path) {
            Sent::Delivered => return false,
            Sent::Quitting => wait_free(&path),
            // Nobody listens there: the process that bound it is gone. Or one listens and
            // doesn't answer (hung): the launches from now on are this process's.
            Sent::Refused | Sent::Nobody => {
                std::fs::remove_file(&path).ok();
            }
            // Removed between the bind and the connect: bind again.
            Sent::Gone if crate::time::now() < deadline => {}
            Sent::Gone => return true,
        }
    }
}

/// The socket's path: in `$XDG_RUNTIME_DIR` (the user's own, mode 0700), else in a folder of
/// the user's own under the temporary folder. None when neither can be had, or the path is
/// too long for a socket.
#[doc(hidden)] pub fn socket_path(id: &str) -> Option<PathBuf> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute() && d.is_dir()) {
        Some(dir) => dir,
        None => own_temp_dir()?,
    };
    let mut filename = String::with_capacity("rune-instance-.sock".len() + id.len());
    filename.push_str("rune-instance-");
    for c in id.chars() {
        filename.push(if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '-' });
    }
    filename.push_str(".sock");
    let path = dir.join(filename);
    (path.as_os_str().len() <= PATH_MAX).then_some(path)
}

#[allow(unsafe_code)]
fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and can't fail.
    unsafe { libc::getuid() }
}

/// True when `path` is a real directory (not a symlink) owned by this user with no group or
/// other permissions (`mode & 0o077 == 0`).
pub(crate) fn is_own_private_dir(path: &Path) -> bool {
    let uid = current_uid();
    std::fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_dir() && meta.uid() == uid && meta.permissions().mode() & 0o077 == 0
    })
}

/// Creates `dir` with mode `0o700` (if absent) and returns `true` only when `dir` is a private
/// directory owned by this user ([`is_own_private_dir`]).
pub(crate) fn ensure_own_private_dir(dir: &Path) -> bool {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return false,
    }
    is_own_private_dir(dir)
}

/// `<base>/<prefix>-<uid>`, made 0700; none when it's someone else's or others may access it.
pub(crate) fn own_temp_dir_in(base: &Path, prefix: &str) -> Option<PathBuf> {
    let dir = base.join(format!("{prefix}-{}", current_uid()));
    ensure_own_private_dir(&dir).then_some(dir)
}

/// `<temp>/rune-<uid>`, made 0700; none when it's someone else's or others may write to it.
#[doc(hidden)] pub fn own_temp_dir() -> Option<PathBuf> {
    // macOS's per-user temporary folder (`/var/folders/…/T`) leaves too little of a socket's
    // 104 bytes for its name: `/tmp`, where the folder's owner and mode keep it the user's.
    #[cfg(target_os = "macos")]
    let temp = std::path::PathBuf::from("/tmp");
    #[cfg(not(target_os = "macos"))]
    let temp = std::env::temp_dir();
    own_temp_dir_in(&temp, "rune")
}

#[doc(hidden)] pub fn claimed(path: PathBuf, listener: UnixListener) -> bool {
    let inode = std::fs::metadata(&path).map_or(0, |m| m.ino());
    CLAIMED.set((path, inode)).ok();
    let spawned = std::thread::Builder::new().name("rune-instance".into()).spawn(move || {
        for stream in listener.incoming() {
            if RELEASED.load(Ordering::Acquire) {
                return;
            }
            let Ok(mut stream) = stream else { continue };
            // A client that connects and sends nothing doesn't hold the next launch up for long.
            stream.set_read_timeout(Some(Duration::from_secs(1))).ok();
            let Some(args) = read(&mut stream) else { continue };
            let quitting = crate::quit::quitting();
            // A sender that stopped waiting (this process didn't answer in time, and the launch
            // went on without it) has closed its end: the answer fails and the launch is its own.
            let told = stream.write_all(&[if quitting { QUITTING } else { ACCEPTED }]).is_ok();
            drop(stream);
            // A launch told the app quits claims the instance itself.
            if told && !quitting {
                relaunched(args);
            }
        }
    });
    if let Ok(listener) = spawned {
        let prev = LISTENER.lock().unwrap_or_else(|e| e.into_inner()).replace(listener);
        drop(prev);
    }
    true
}

/// Stops listening: a launch from now on binds the name itself (the socket is removed if it's
/// still this process's), and one already connected is told the app quits. Returns once the
/// listener has ended.
#[doc(hidden)] pub fn release() {
    let Some((path, inode)) = CLAIMED.get() else { return };
    if RELEASED.swap(true, Ordering::AcqRel) {
        return;
    }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    super::dbus::release();
    // A launch took the name over while this process didn't answer: the socket there is its,
    // and this listener, which nothing reaches any more, goes with the process.
    if !std::fs::metadata(path).is_ok_and(|m| m.ino() == *inode) {
        return;
    }
    // An empty connection wakes the listener from `accept`; it's made before the socket goes.
    let wake = UnixStream::connect(path).ok();
    std::fs::remove_file(path).ok();
    let listener = LISTENER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if wake.is_some()
        && let Some(listener) = listener
    {
        listener.join().ok();
    }
}

/// Starts serving `org.freedesktop.Application` on the session bus for the claimed app id
/// unless `App::single_instance_dbus(false)` opted out or the instance was already released.
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub fn start_dbus(enabled: bool) {
    let claimed_id = CLAIMED_ID.get().map(String::as_str);
    if !super::should_serve_dbus(enabled, claimed_id, RELEASED.load(Ordering::Acquire)) {
        return;
    }
    if let Some(id) = claimed_id && !DBUS_STARTED.swap(true, Ordering::AcqRel) {
        super::dbus::serve(id);
    }
}

/// One client's message (`MAGIC_V3` or legacy `MAGIC_V2`, the body's length, the body); none for
/// anything else.
#[doc(hidden)] pub fn read(stream: &mut UnixStream) -> Option<DecodedMessage> {
    let mut head = [0u8; HEAD_LEN];
    stream.read_exact(&mut head).ok()?;
    let (magic, len_bytes) = head.split_at(MAGIC_LEN);
    let is_v3 = if magic == MAGIC_V3 {
        true
    } else if magic == MAGIC_V2 {
        false
    } else {
        return None;
    };
    let len = u32::from_le_bytes(len_bytes.try_into().ok()?) as usize;
    if len > MAX_MESSAGE {
        return None;
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).ok()?;
    if is_v3 { decode_v3(&body) } else { decode_v2(&body) }
}

#[doc(hidden)] pub enum Sent {
    /// The running process took the launch.
    Delivered,
    /// The running process quits: it removes the socket once it has closed what it holds.
    Quitting,
    /// No socket there now.
    Gone,
    /// A socket and nobody listening: its process died without removing it.
    Refused,
    /// A process listens and doesn't answer within `ANSWER_WITHIN` (hung, or stopped).
    Nobody,
}

/// Sends this launch's arguments to the process listening at `path` and waits, at most
/// `ANSWER_WITHIN`, for its answer.
#[doc(hidden)] pub fn send(path: &Path) -> Sent {
    let deadline = crate::time::now() + ANSWER_WITHIN;
    let mut stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => return Sent::Refused,
        Err(e) if e.kind() == ErrorKind::NotFound => return Sent::Gone,
        Err(_) => return Sent::Nobody,
    };
    let left = || Some(deadline.saturating_duration_since(crate::time::now()).max(Duration::from_millis(1)));
    stream.set_write_timeout(left()).ok();
    let mut answer = [0u8; 1];
    let answered = stream.write_all(&message()).is_ok() && {
        crate::marks::mark("instance.sent");
        stream.set_read_timeout(left()).ok();
        stream.read_exact(&mut answer).is_ok()
    };
    crate::marks::mark("instance.answered");
    match (answered, answer[0]) {
        (true, ACCEPTED) => Sent::Delivered,
        (true, QUITTING) => Sent::Quitting,
        _ => Sent::Nobody,
    }
}

/// Waits, at most `HANDED_WAIT`, for a quitting process to remove its socket (or to die with
/// it); a socket still there then is taken over.
#[doc(hidden)] pub fn wait_free(path: &Path) {
    let until = crate::time::now() + HANDED_WAIT;
    let mut backoff = Duration::from_millis(1);
    let mut exited_pid = None;
    while crate::time::now() < until {
        match UnixStream::connect(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => break,
            Ok(stream) => {
                let pid = peer_pid(&stream).filter(|p| Some(*p) != exited_pid);
                drop(stream);
                if wait_for_release(path, pid, until, &mut backoff) {
                    exited_pid = pid;
                }
            }
            Err(_) => sleep_backoff(until, &mut backoff),
        }
    }
    std::fs::remove_file(path).ok();
}

const MAX_BACKOFF: Duration = Duration::from_millis(50);

fn path_ino(path: &Path) -> Option<u64> {
    std::fs::symlink_metadata(path).ok().map(|m| m.ino())
}

fn parent_cstring(path: &Path) -> Option<CString> {
    let bytes = path.parent()?.as_os_str().as_bytes();
    if bytes.is_empty() { None } else { CString::new(bytes).ok() }
}

fn sleep_backoff(until: Instant, backoff: &mut Duration) {
    let rem = until.saturating_duration_since(crate::time::now());
    if rem.is_zero() {
        return;
    }
    std::thread::sleep((*backoff).min(rem));
    *backoff = (*backoff * 2).min(MAX_BACKOFF);
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn peer_pid(stream: &UnixStream) -> Option<u32> {
    // SAFETY: `libc::ucred` is a plain C struct; zero-initialization is valid.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `stream` is an open Unix domain socket and `cred` holds `len` writable bytes.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut cred).cast(),
            &mut len,
        )
    };
    if rc == 0 { u32::try_from(cred.pid).ok().filter(|&p| p > 0) } else { None }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `stream` is an open Unix domain socket and `pid` holds `len` writable bytes.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            std::ptr::from_mut(&mut pid).cast(),
            &mut len,
        )
    };
    if rc == 0 { u32::try_from(pid).ok().filter(|&p| p > 0) } else { None }
}

/// Waits until `path` is unlinked/replaced, `pid` exits, or `until` elapses. Returns `true`
/// when `pid` was observed exiting (so callers do not spin if it lingers as a zombie).
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn wait_for_release(path: &Path, pid: Option<u32>, until: Instant, backoff: &mut Duration) -> bool {
    let Some(ino) = path_ino(path) else { return false };
    let pfd = match pid.and_then(|p| libc::pid_t::try_from(p).ok().filter(|&p| p > 0)) {
        None => None,
        Some(pid_t) => {
            // SAFETY: `SYS_pidfd_open(pid_t, 0)` returns a new fd or `-1` with errno.
            let rc = unsafe { libc::syscall(libc::SYS_pidfd_open, pid_t, 0 as libc::c_uint) };
            if rc >= 0 {
                // SAFETY: `rc` is a newly opened pidfd owned exclusively by `OwnedFd`.
                Some(unsafe { OwnedFd::from_raw_fd(rc as libc::c_int) })
            } else if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                return true;
            } else {
                None
            }
        }
    };
    let ifd = parent_cstring(path).and_then(|dir| {
        // SAFETY: `inotify_init1` takes only flags and returns a new fd or `-1`.
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 { return None; }
        // SAFETY: `raw` is a newly opened inotify fd owned exclusively by `OwnedFd`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mask = libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_DELETE_SELF;
        // SAFETY: `fd` is an open inotify fd and `dir` is NUL-terminated.
        let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), dir.as_ptr(), mask) };
        (wd >= 0).then_some(fd)
    });
    let mut fds = [libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 }; 2];
    let mut nfds: usize = 0;
    let pid_idx = pfd.as_ref().map(|fd| { fds[nfds].fd = fd.as_raw_fd(); nfds += 1; nfds - 1 });
    let dir_idx = ifd.as_ref().map(|fd| { fds[nfds].fd = fd.as_raw_fd(); nfds += 1; nfds - 1 });
    if nfds == 0 {
        sleep_backoff(until, backoff);
        return false;
    }
    let both = pfd.is_some() && ifd.is_some();
    let mut buf = [0u8; 512];
    loop {
        if path_ino(path) != Some(ino) { return false; }
        let rem = until.saturating_duration_since(crate::time::now());
        if rem.is_zero() { return false; }
        let slice = if both { rem } else { (*backoff).min(rem) };
        let ms = slice.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        for entry in &mut fds[..nfds] { entry.revents = 0; }
        // SAFETY: `fds[..nfds]` holds valid `pollfd` entries for open fds owned above.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), nfds as libc::nfds_t, ms) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) { continue; }
            sleep_backoff(until, backoff);
            return false;
        }
        if n == 0 {
            if !both { *backoff = (*backoff * 2).min(MAX_BACKOFF); return false; }
            continue;
        }
        if pid_idx.is_some_and(|i| fds[i].revents & (libc::POLLIN | libc::POLLHUP) != 0) {
            return true;
        }
        if pid_idx.is_some_and(|i| fds[i].revents != 0) {
            sleep_backoff(until, backoff);
            return false;
        }
        if let Some(i) = dir_idx && fds[i].revents != 0 {
            if fds[i].revents & libc::POLLIN == 0 {
                sleep_backoff(until, backoff);
                return false;
            }
            if let Some(ref fd) = ifd {
                loop {
                    // SAFETY: `fd` is an open non-blocking inotify fd; `buf` is writable.
                    let r = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                    if r <= 0 { break; }
                }
            }
        }
    }
}

/// Waits until `path` is unlinked/replaced, `pid` exits, or `until` elapses. Returns `true`
/// when `pid` was observed exiting (so callers do not spin if it lingers as a zombie).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn wait_for_release(path: &Path, pid: Option<u32>, until: Instant, backoff: &mut Duration) -> bool {
    let Some(ino) = path_ino(path) else { return false };
    // SAFETY: `kqueue(2)` takes no arguments and returns a new fd or `-1`.
    let raw_kq = unsafe { libc::kqueue() };
    if raw_kq < 0 {
        sleep_backoff(until, backoff);
        return false;
    }
    // SAFETY: `raw_kq` is a newly opened kqueue fd owned exclusively by `OwnedFd`.
    let kq = unsafe { OwnedFd::from_raw_fd(raw_kq) };
    let register = |ident: libc::uintptr_t, filter: i16, flags: u16, fflags: u32| -> Result<(), Option<i32>> {
        let change = libc::kevent {
            ident, filter, flags: flags | libc::EV_RECEIPT, fflags, data: 0, udata: std::ptr::null_mut(),
        };
        // SAFETY: `libc::kevent` is a plain C struct; zero-initialization is valid.
        let mut receipt: libc::kevent = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: `kq` is open; `change` and `receipt` are valid single-element pointers.
            let n = unsafe { libc::kevent(kq.as_raw_fd(), &change, 1, &mut receipt, 1, std::ptr::null()) };
            if n < 0 {
                let err = io::Error::last_os_error().raw_os_error();
                if err == Some(libc::EINTR) && crate::time::now() < until { continue; }
                return Err(err);
            }
            if n == 0 { return Err(None); }
            if (receipt.flags & libc::EV_ERROR) != 0 && receipt.data != 0 {
                return Err(Some(receipt.data as i32));
            }
            return Ok(());
        }
    };
    let has_pid = match pid.and_then(|p| libc::pid_t::try_from(p).ok().filter(|&p| p > 0)) {
        None => false,
        Some(pid_t) => match register(
            pid_t as libc::uintptr_t, libc::EVFILT_PROC, libc::EV_ADD | libc::EV_ONESHOT, libc::NOTE_EXIT,
        ) {
            Ok(()) => true,
            Err(Some(libc::ESRCH)) => return true,
            Err(_) => false,
        },
    };
    let dir_fd = parent_cstring(path).and_then(|dir| {
        // SAFETY: `dir` is NUL-terminated; `O_EVTONLY | O_CLOEXEC` takes no mode argument.
        let raw = unsafe { libc::open(dir.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
        if raw < 0 { return None; }
        // SAFETY: `raw` is a newly opened descriptor owned exclusively by `OwnedFd`.
        Some(unsafe { OwnedFd::from_raw_fd(raw) })
    });
    let has_dir = dir_fd.as_ref().is_some_and(|fd| {
        register(
            fd.as_raw_fd() as libc::uintptr_t,
            libc::EVFILT_VNODE,
            libc::EV_ADD | libc::EV_CLEAR,
            libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE,
        ).is_ok()
    });
    if !has_pid && !has_dir {
        sleep_backoff(until, backoff);
        return false;
    }
    // Post-register race check in case `pid` exited right around filter registration.
    if has_pid && pid.is_some_and(|p| !crate::relaunch::alive(p)) { return true; }
    let both = has_pid && has_dir;
    // SAFETY: `libc::kevent` is a plain C struct; zero-initialization is valid.
    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
    loop {
        if path_ino(path) != Some(ino) { return false; }
        let rem = until.saturating_duration_since(crate::time::now());
        if rem.is_zero() { return false; }
        let slice = if both { rem } else { (*backoff).min(rem) };
        let ts = libc::timespec {
            tv_sec: slice.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
            tv_nsec: slice.subsec_nanos() as libc::c_long,
        };
        // SAFETY: `kq` is open; `event` and `ts` are valid single-element pointers.
        let n = unsafe { libc::kevent(kq.as_raw_fd(), std::ptr::null(), 0, &mut event, 1, &ts) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) { continue; }
            sleep_backoff(until, backoff);
            return false;
        }
        if n == 0 {
            if !both { *backoff = (*backoff * 2).min(MAX_BACKOFF); return false; }
            continue;
        }
        if event.filter == libc::EVFILT_PROC { return true; }
    }
}
