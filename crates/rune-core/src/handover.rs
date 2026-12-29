//! Live, window-preserving update handover coordination (`rune-update` <-> `rune-host`).
//!
//! Keeps the old process's single visible window on screen (with user input frozen) while the
//! replacement bundle is swapped in place and the new process opens directly underneath at the
//! same AppKit frame, restores app-versioned state, and presents its first frame.
//!
//! # Private channel protocol (macOS)
//!
//! The old process passes one end of a private `AF_UNIX` `SOCK_STREAM` `socketpair(2)` to the
//! replacement via `RUNE_UPDATE_HANDOVER_FD` (alongside `RUNE_UPDATE_READY_FD`):
//!
//! 1. **Old -> New:** [`HandoverEnvelope`] encoded with the 56-byte `RHO1` header followed by up
//!    to [`MAX_HANDOVER_STATE_BYTES`] of opaque, app-versioned state.
//! 2. **New -> Old (on `RUNE_UPDATE_READY_FD`):** `'M'` when `main` enters, then `'R'` once
//!    Frame 1 is presented.
//! 3. **Old -> New:** [`SIGNAL_PROMOTE`] (`b'P'`) after committing the swap, yielding activation,
//!    and dropping the old Dock tile, or [`SIGNAL_ABORT`] (`b'A'`) if handover is aborted.
//! 4. **New -> Old:** [`SIGNAL_PROMOTED_ACK`] (`b'K'`) once the replacement promotes its
//!    activation policy and brings its already-drawn window to the front.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[cfg(target_os = "macos")]
use std::io;
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicI32;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{HandoverPipe, HandoverPipeServer, is_valid_pipe_name};

/// Environment variable carrying the inherited handover `socketpair` descriptor (macOS).
pub const HANDOVER_FD_ENV: &str = "RUNE_UPDATE_HANDOVER_FD";

/// Suffix under `RUNE_UPDATE_*` for [`HANDOVER_FD_ENV`].
pub const HANDOVER_FD_SUFFIX: &str = "HANDOVER_FD";

/// Environment variable carrying the local duplex named pipe name (Windows).
pub const HANDOVER_PIPE_ENV: &str = "RUNE_UPDATE_HANDOVER_PIPE";

/// Suffix under `RUNE_UPDATE_*` for [`HANDOVER_PIPE_ENV`].
pub const HANDOVER_PIPE_SUFFIX: &str = "HANDOVER_PIPE";

/// Maximum opaque application state payload passed across a live handover (1 MiB).
pub const MAX_HANDOVER_STATE_BYTES: usize = 1024 * 1024;

/// Wire magic identifying a version-1 handover envelope.
pub const ENVELOPE_MAGIC: &[u8; 4] = b"RHO1";

/// Fixed byte length of the `RHO1` envelope header.
pub const ENVELOPE_HEADER_LEN: usize = 56;

/// Control byte sent by the replacement once `main` reads the handover envelope (Windows).
pub const SIGNAL_MAIN: u8 = b'M';

/// Control byte sent by the replacement once Frame 1 is presented (Windows).
pub const SIGNAL_READY: u8 = b'R';

/// Control byte sent by the old process telling the replacement to promote and take focus.
pub const SIGNAL_PROMOTE: u8 = b'P';

/// Control byte sent by the old process telling the replacement to exit because handover aborted.
pub const SIGNAL_ABORT: u8 = b'A';

/// Control byte sent by the replacement acknowledging promotion before the old process quits.
pub const SIGNAL_PROMOTED_ACK: u8 = b'K';

const FLAG_WAS_ACTIVE: u8 = 1 << 0;

/// Single-window placement snapshot captured from the outgoing process (AppKit screen points on
/// macOS; physical screen pixels on Windows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandoverWindow {
    /// Outgoing native window identifier (`NSWindow.windowNumber` on macOS, `HWND` on Windows).
    pub window_number: i64,
    /// Outer frame origin X in global screen coordinates (points on macOS, pixels on Windows).
    pub x: f64,
    /// Outer frame origin Y in global screen coordinates (points on macOS, pixels on Windows).
    pub y: f64,
    /// Outer frame width (must be finite and `> 0.0`).
    pub width: f64,
    /// Outer frame height (must be finite and `> 0.0`).
    pub height: f64,
    /// Whether the outgoing application was active (focused) when handover began.
    pub was_active: bool,
}

impl HandoverWindow {
    /// Returns `true` when the window number is positive and the frame is finite and non-empty.
    pub fn is_valid(&self) -> bool {
        self.window_number > 0
            && self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// Complete payload transferred from the outgoing process to the replacement at startup.
#[derive(Clone, Debug, PartialEq)]
pub struct HandoverEnvelope {
    /// POSIX PID of the outgoing process.
    pub old_pid: u32,
    /// Placement of the outgoing window to open directly beneath.
    pub window: HandoverWindow,
    /// Opaque, app-versioned state bytes (bounded by [`MAX_HANDOVER_STATE_BYTES`]).
    pub state: Vec<u8>,
}

/// Outcome of waiting for the outgoing process's post-frame promotion decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromoteSignal {
    /// Outgoing process committed the swap and yielded activation; promote and take focus.
    Promote,
    /// Outgoing process aborted handover; exit cleanly without taking over.
    Abort,
    /// Channel closed, timed out, or was absent without an explicit abort byte.
    Closed,
}

/// Window-host callbacks registered by `rune-host` so `rune-update` stays free of windowing deps.
#[derive(Clone, Copy)]
pub struct HandoverHost {
    /// Inspects open windows on the main thread; if eligible (single visible, non-fullscreen,
    /// non-minimized window), freezes user input and returns its [`HandoverWindow`].
    pub prepare: fn() -> Option<HandoverWindow>,
    /// Cooperatively yields activation to `child_pid` (when `was_active`) and releases the
    /// outgoing process's Dock tile right before the replacement promotes.
    pub yield_activation: fn(child_pid: i32, was_active: bool),
    /// Restores user input on the outgoing window when handover is aborted.
    pub abort: fn(),
}

/// One-shot callback invoked when the active macOS Space changes.
pub type ActiveSpaceCallback = Box<dyn FnOnce() + Send + 'static>;

/// Optional active-Space query and zero-polling observer callbacks registered by `rune-host` on
/// macOS so live handover can wait until the outgoing window's Space is active.
#[derive(Clone, Copy)]
pub struct HandoverSpaceHost {
    /// Returns `true` when a single handover-eligible window is open and is currently on an
    /// inactive Space (`!NSWindow.isOnActiveSpace`).
    pub is_on_inactive_space: fn() -> bool,
    /// Installs or replaces a one-shot callback invoked on the next active-Space change
    /// (`NSWorkspaceActiveSpaceDidChangeNotification`), or removes the observer when `None`.
    pub watch_active_space: fn(Option<ActiveSpaceCallback>),
}

static HOST: OnceLock<HandoverHost> = OnceLock::new();
static SPACE_HOST: OnceLock<HandoverSpaceHost> = OnceLock::new();
static INPUT_FROZEN: AtomicBool = AtomicBool::new(false);
static INCOMING: AtomicBool = AtomicBool::new(false);
static INCOMING_WINDOW: Mutex<Option<(u32, HandoverWindow)>> = Mutex::new(None);
static INCOMING_STATE: Mutex<Option<Vec<u8>>> = Mutex::new(None);

#[cfg(target_os = "macos")]
static CAPTURED_FD: AtomicI32 = AtomicI32::new(-1);
#[cfg(target_os = "macos")]
static CONTROL_FD: AtomicI32 = AtomicI32::new(-1);

/// Encodes `envelope` into the binary `RHO1` wire format.
pub fn encode_envelope(envelope: &HandoverEnvelope) -> Result<Vec<u8>, String> {
    if !envelope.window.is_valid() {
        return Err("handover window placement is invalid".to_owned());
    }
    if envelope.state.len() > MAX_HANDOVER_STATE_BYTES {
        return Err(format!(
            "handover state is {} bytes, exceeding the {MAX_HANDOVER_STATE_BYTES}-byte limit",
            envelope.state.len()
        ));
    }
    let state_len = u32::try_from(envelope.state.len())
        .map_err(|_| "handover state length overflow".to_owned())?;
    let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + envelope.state.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&envelope.old_pid.to_le_bytes());
    out.extend_from_slice(&envelope.window.window_number.to_le_bytes());
    out.extend_from_slice(&envelope.window.x.to_le_bytes());
    out.extend_from_slice(&envelope.window.y.to_le_bytes());
    out.extend_from_slice(&envelope.window.width.to_le_bytes());
    out.extend_from_slice(&envelope.window.height.to_le_bytes());
    let flags = if envelope.window.was_active {
        FLAG_WAS_ACTIVE
    } else {
        0
    };
    out.push(flags);
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(&state_len.to_le_bytes());
    out.extend_from_slice(&envelope.state);
    Ok(out)
}

/// Decodes and validates the fixed 56-byte `RHO1` header, returning `(old_pid, window, state_len)`.
pub fn decode_header(
    header: &[u8; ENVELOPE_HEADER_LEN],
) -> Result<(u32, HandoverWindow, usize), String> {
    if &header[0..4] != ENVELOPE_MAGIC {
        return Err("invalid handover envelope magic".to_owned());
    }
    let read_u32 = |off: usize| {
        let mut b = [0u8; 4];
        b.copy_from_slice(&header[off..off + 4]);
        u32::from_le_bytes(b)
    };
    let read_i64 = |off: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&header[off..off + 8]);
        i64::from_le_bytes(b)
    };
    let read_f64 = |off: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&header[off..off + 8]);
        f64::from_le_bytes(b)
    };
    let old_pid = read_u32(4);
    let window = HandoverWindow {
        window_number: read_i64(8),
        x: read_f64(16),
        y: read_f64(24),
        width: read_f64(32),
        height: read_f64(40),
        was_active: (header[48] & FLAG_WAS_ACTIVE) != 0,
    };
    if !window.is_valid() {
        return Err("invalid handover window placement in header".to_owned());
    }
    let state_len = read_u32(52) as usize;
    if state_len > MAX_HANDOVER_STATE_BYTES {
        return Err(format!(
            "handover state length {state_len} exceeds {MAX_HANDOVER_STATE_BYTES}-byte limit"
        ));
    }
    Ok((old_pid, window, state_len))
}

/// Decodes a complete `RHO1` envelope slice.
pub fn decode_envelope(bytes: &[u8]) -> Result<HandoverEnvelope, String> {
    let header_slice = bytes
        .get(..ENVELOPE_HEADER_LEN)
        .ok_or_else(|| "truncated handover envelope header".to_owned())?;
    let mut header = [0u8; ENVELOPE_HEADER_LEN];
    header.copy_from_slice(header_slice);
    let (old_pid, window, state_len) = decode_header(&header)?;
    let body = &bytes[ENVELOPE_HEADER_LEN..];
    if body.len() != state_len {
        return Err(format!(
            "handover envelope state length mismatch (expected {state_len}, got {})",
            body.len()
        ));
    }
    Ok(HandoverEnvelope {
        old_pid,
        window,
        state: body.to_vec(),
    })
}

/// Registers the process's window-host handover callbacks (first registration wins).
pub fn register_host(host: HandoverHost) {
    HOST.set(host).ok();
}

/// Registers the process's active-Space handover callbacks (first registration wins).
pub fn register_space_host(host: HandoverSpaceHost) {
    SPACE_HOST.set(host).ok();
}

/// Returns `true` when a single handover-eligible window is open on an inactive macOS Space.
/// Always returns `false` when no space host is registered or on non-macOS targets.
pub fn is_window_on_inactive_space() -> bool {
    SPACE_HOST.get().is_some_and(|h| (h.is_on_inactive_space)())
}

/// Installs, replaces, or clears (`None`) a one-shot callback invoked when the active macOS Space
/// changes. No-op when no space host is registered or on non-macOS targets.
pub fn watch_active_space(callback: Option<ActiveSpaceCallback>) {
    if let Some(host) = SPACE_HOST.get() {
        (host.watch_active_space)(callback);
    }
}

/// Asks the registered window host to freeze input and capture the single eligible window.
/// Returns `None` when no host is registered or when the app must fall back to a normal restart.
pub fn prepare_host() -> Option<HandoverWindow> {
    let host = HOST.get()?;
    (host.prepare)()
}

/// Asks the registered window host to yield activation to `child_pid` and release its Dock tile.
pub fn yield_activation_to_child(child_pid: i32, was_active: bool) {
    if let Some(host) = HOST.get() {
        (host.yield_activation)(child_pid, was_active);
    }
}

/// Unfreezes input on the outgoing process and notifies the registered window host of an abort.
pub fn abort_host() {
    set_input_frozen(false);
    if let Some(host) = HOST.get() {
        (host.abort)();
    }
}

/// Sets whether user input to the outgoing window is frozen during an active handover.
pub fn set_input_frozen(frozen: bool) {
    INPUT_FROZEN.store(frozen, Ordering::Release);
}

/// Returns `true` while user input to the outgoing window is frozen during an active handover.
#[inline]
pub fn is_input_frozen() -> bool {
    INPUT_FROZEN.load(Ordering::Acquire)
}

/// Returns `true` when this process was launched as the replacement side of a live handover.
#[inline]
pub fn is_incoming() -> bool {
    INCOMING.load(Ordering::Acquire)
}

/// Returns `true` when an incoming handover window placement has not yet been consumed.
pub fn has_pending_window() -> bool {
    if !is_incoming() {
        return false;
    }
    INCOMING_WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

/// Takes and clears the incoming `(old_pid, HandoverWindow)` placement snapshot, if present.
pub fn take_incoming_window() -> Option<(u32, HandoverWindow)> {
    if !is_incoming() {
        return None;
    }
    INCOMING_WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Takes and clears the incoming app-versioned handover state payload (at most once per process).
pub fn take_incoming_state() -> Option<Vec<u8>> {
    INCOMING_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Captures the handover channel environment variable before `handoff::enter_main` scrubs it.
pub(crate) fn capture_startup_fd() {
    #[cfg(target_os = "macos")]
    if let Some(fd) = crate::env::var_os(HANDOVER_FD_ENV)
        .and_then(|v| v.to_str().and_then(|s| s.parse::<i32>().ok()))
        .filter(|&fd| fd >= 3)
    {
        CAPTURED_FD.store(fd, Ordering::Release);
    }
    #[cfg(windows)]
    windows::capture_startup_pipe();
}

/// Reads the incoming `RHO1` envelope from the captured handover channel (if any), keeping it
/// open for the post-frame readiness/promotion handshake.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(crate) fn read_captured_fd() {
    #[cfg(target_os = "macos")]
    {
        let fd = CAPTURED_FD.swap(-1, Ordering::AcqRel);
        if fd < 3 {
            return;
        }
        secure_socket_fd(fd);
        match read_envelope_from_fd(fd, Duration::from_secs(5)) {
            Ok(env) => {
                *INCOMING_WINDOW.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((env.old_pid, env.window));
                *INCOMING_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(env.state);
                CONTROL_FD.store(fd, Ordering::Release);
                INCOMING.store(true, Ordering::Release);
            }
            Err(err) => {
                eprintln!("rune: ignoring invalid handover envelope: {err}");
                close_fd(fd);
            }
        }
    }
    #[cfg(windows)]
    windows::read_captured_pipe();
}

/// Signals Frame-1 readiness (`'R'`) over the Windows handover named pipe, if active.
#[cfg(windows)]
pub(crate) fn signal_frame_ready() {
    windows::signal_frame_ready();
}

/// Waits up to `timeout` for the outgoing process's promotion or abort byte on the handover
/// channel. Returns [`PromoteSignal::Closed`] on unsupported targets or when no channel is active.
pub fn wait_for_promote(timeout: Duration) -> PromoteSignal {
    #[cfg(target_os = "macos")]
    {
        let fd = CONTROL_FD.load(Ordering::Acquire);
        if fd < 3 {
            return PromoteSignal::Closed;
        }
        let mut byte = [0u8; 1];
        match read_exact_timeout(fd, &mut byte, timeout) {
            Ok(()) if byte[0] == SIGNAL_PROMOTE => PromoteSignal::Promote,
            Ok(()) if byte[0] == SIGNAL_ABORT => {
                close_control_fd();
                PromoteSignal::Abort
            }
            _ => {
                close_control_fd();
                PromoteSignal::Closed
            }
        }
    }
    #[cfg(windows)]
    {
        windows::wait_for_promote(timeout)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = timeout;
        PromoteSignal::Closed
    }
}

/// Sends [`SIGNAL_PROMOTED_ACK`] to the outgoing process and closes the handover channel.
pub fn send_promoted_ack() {
    #[cfg(target_os = "macos")]
    {
        let fd = CONTROL_FD.swap(-1, Ordering::AcqRel);
        if fd < 3 {
            return;
        }
        write_all_timeout(fd, &[SIGNAL_PROMOTED_ACK], Duration::from_millis(100)).ok();
        close_fd(fd);
    }
    #[cfg(windows)]
    windows::send_promoted_ack();
}

#[cfg(target_os = "macos")]
fn close_control_fd() {
    let fd = CONTROL_FD.swap(-1, Ordering::AcqRel);
    if fd >= 3 {
        close_fd(fd);
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn secure_socket_fd(fd: libc::c_int) {
    // SAFETY: `fd >= 3` was explicitly handed to this process via `RUNE_UPDATE_HANDOVER_FD`.
    unsafe {
        let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let one: libc::c_int = 1;
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const one).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn close_fd(fd: libc::c_int) {
    // SAFETY: `fd` is uniquely owned by this module and closed once here.
    unsafe {
        let _ = libc::close(fd);
    }
}

/// Reads and validates one `RHO1` envelope from an open non-blocking descriptor `fd` within
/// `timeout`.
#[cfg(target_os = "macos")]
pub fn read_envelope_from_fd(fd: i32, timeout: Duration) -> Result<HandoverEnvelope, String> {
    let start = crate::time::now();
    let mut header = [0u8; ENVELOPE_HEADER_LEN];
    read_exact_timeout(fd, &mut header, timeout)
        .map_err(|e| format!("reading handover header failed: {e}"))?;
    let (old_pid, window, state_len) = decode_header(&header)?;
    let mut state = vec![0u8; state_len];
    if state_len > 0 {
        let rem = timeout.saturating_sub(crate::time::now().saturating_duration_since(start));
        read_exact_timeout(fd, &mut state, rem)
            .map_err(|e| format!("reading handover state failed: {e}"))?;
    }
    Ok(HandoverEnvelope {
        old_pid,
        window,
        state,
    })
}

/// Writes `buf` completely to an open non-blocking descriptor `fd` within `timeout`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn write_all_timeout(fd: i32, mut buf: &[u8], timeout: Duration) -> io::Result<()> {
    let start = crate::time::now();
    while !buf.is_empty() {
        // SAFETY: `fd` is an open descriptor and `buf` is a valid non-empty byte slice.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
        if n > 0 {
            buf = &buf[n as usize..];
            continue;
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "handover write returned 0"));
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => {
                poll_fd(fd, libc::POLLOUT, start, timeout)?;
            }
            _ => return Err(err),
        }
    }
    Ok(())
}

/// Reads `buf.len()` bytes from an open non-blocking descriptor `fd` within `timeout`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn read_exact_timeout(fd: i32, mut buf: &mut [u8], timeout: Duration) -> io::Result<()> {
    let start = crate::time::now();
    while !buf.is_empty() {
        // SAFETY: `fd` is an open descriptor and `buf` is a valid writable byte slice.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            buf = &mut buf[n as usize..];
            continue;
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "handover channel closed"));
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => {
                poll_fd(fd, libc::POLLIN, start, timeout)?;
            }
            _ => return Err(err),
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn poll_fd(
    fd: i32,
    events: libc::c_short,
    start: crate::time::Instant,
    timeout: Duration,
) -> io::Result<()> {
    loop {
        let rem = timeout.saturating_sub(crate::time::now().saturating_duration_since(start));
        if rem.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "handover channel timed out"));
        }
        let timeout_ms = rem.as_nanos().div_ceil(1_000_000).clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid 1-element `pollfd` referencing the open `fd`.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "handover channel timed out"));
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "handover channel error"));
        }
        if (pfd.revents & events) != 0 {
            return Ok(());
        }
        if (pfd.revents & libc::POLLHUP) != 0 {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "handover peer closed"));
        }
    }
}

#[cfg(test)]
#[path = "handover_tests.rs"]
mod tests;
