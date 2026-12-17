use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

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
    let handed = crate::relaunch::handed_from().map(|pid| (pid, crate::time::now() + HANDED_WAIT));
    // One launch at a time decides: between finding the socket stale (or its process hung) and
    // binding its own, no other launch looks. The kernel lets go of a killed holder's lock.
    let Ok(lock) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock")) else { return true };
    if lock.lock().is_err() {
        return true;
    }
    let deadline = crate::time::now() + REACH_FOR;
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
            std::thread::sleep(Duration::from_millis(1));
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

/// `<temp>/rune-<uid>`, made 0700; none when it's someone else's or others may write to it.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn own_temp_dir() -> Option<PathBuf> {
    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    // macOS's per-user temporary folder (`/var/folders/…/T`) leaves too little of a socket's
    // 104 bytes for its name: `/tmp`, where the folder's owner and mode keep it the user's.
    #[cfg(target_os = "macos")]
    let temp = std::path::PathBuf::from("/tmp");
    #[cfg(not(target_os = "macos"))]
    let temp = std::env::temp_dir();
    let dir = temp.join(format!("rune-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    (meta.is_dir() && meta.uid() == uid && meta.permissions().mode() & 0o077 == 0).then_some(dir)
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
    while crate::time::now() < until {
        match UnixStream::connect(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => break,
            _ => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    std::fs::remove_file(path).ok();
}
