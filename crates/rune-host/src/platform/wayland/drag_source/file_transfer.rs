//! XDG Documents portal (`org.freedesktop.portal.FileTransfer`) support for Wayland drag sources.
//!
//! Sandboxed Linux receivers (Flatpak and Snap apps) cannot open raw host paths received over
//! `text/uri-list` directly. Offering `application/vnd.portal.filetransfer` alongside
//! `text/uri-list` lets those receivers read the transfer key and call
//! `org.freedesktop.portal.FileTransfer.RetrieveFiles` to receive document-portal bind mounts.
//!
//! The portal probe runs once in the background after [`PROBE_DELAY`] when drag-out is registered
//! under a Wayland session, and transfer sessions are opened lazily on the pipe-writer thread only
//! when a drop target actually reads `application/vnd.portal.filetransfer`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::mime::LazyPayload;

/// D-Bus destination hosting `org.freedesktop.portal.FileTransfer`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub const DEST: &str = "org.freedesktop.portal.Documents";

/// D-Bus object path for `org.freedesktop.portal.FileTransfer`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub const PATH: &str = "/org/freedesktop/portal/documents";

/// D-Bus interface name for the FileTransfer portal.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub const INTERFACE: &str = "org.freedesktop.portal.FileTransfer";

/// Wayland MIME type carrying a FileTransfer session key for sandboxed drop receivers.
#[doc(hidden)] pub const MIME_PORTAL_FILETRANSFER: &str = "application/vnd.portal.filetransfer";

/// Delay after drag-out registration before probing the Documents portal off the UI thread.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub const PROBE_DELAY: Duration = Duration::from_secs(2);

/// How long to hold the D-Bus connection open after a drag offer drops so receivers finishing
/// `RetrieveFiles` after `wl_data_source.dnd_finished` still succeed.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub const HOLD_AFTER_DROP: Duration = Duration::from_secs(10);

/// Per-RPC timeout for Documents portal calls.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub const RPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum file descriptors sent in one `AddFiles` D-Bus call.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub const FD_BATCH_LIMIT: usize = 16;

/// Cached session-wide availability of `org.freedesktop.portal.FileTransfer`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub enum Check {
    /// Probe has not run yet (or a previous probe hit a transient error).
    #[default]
    Unchecked,
    /// Delayed background probe scheduled or in flight for `attempt`.
    Checking { attempt: u32 },
    /// Portal responded with `version >= 1`.
    Available,
    /// Portal is absent or became unavailable during a live transfer.
    Unavailable,
}

impl Check {
    /// Returns `true` only once the Documents portal confirmed `version >= 1`.
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    #[doc(hidden)] pub const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }
}

/// Outcome of one `org.freedesktop.DBus.Properties.Get(INTERFACE, "version")` probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub enum ProbeOutcome {
    /// Portal answered with `version >= 1`.
    Available,
    /// Portal service, object, interface, or property is absent, or `version == 0`.
    Unavailable,
    /// Transient transport or timeout error; leaves the probe eligible to run again later.
    TransientError,
}

/// Events advancing the [`Check`] availability state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub enum CheckEvent {
    /// Request scheduling the delayed background availability probe.
    Schedule,
    /// The delayed probe timer for `attempt` fired.
    ProbeDue { attempt: u32 },
    /// The D-Bus probe for `attempt` completed.
    ProbeAnswered { attempt: u32, outcome: ProbeOutcome },
    /// A live `FileTransfer` RPC failed with an unavailable D-Bus error.
    TransferUnavailable,
}

/// Side effect emitted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub enum CheckEffect {
    /// Schedule a [`PROBE_DELAY`] timer carrying `attempt`.
    ScheduleProbe { attempt: u32 },
    /// Execute the `Properties.Get(INTERFACE, "version")` RPC for `attempt`.
    RunProbe { attempt: u32 },
}

/// Pure transition function for [`Check`].
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut Check, event: CheckEvent) -> Option<CheckEffect> {
    match (*state, event) {
        (Check::Unchecked, CheckEvent::Schedule) => {
            let attempt = 1;
            *state = Check::Checking { attempt };
            Some(CheckEffect::ScheduleProbe { attempt })
        }
        (Check::Checking { attempt: cur }, CheckEvent::ProbeDue { attempt }) if cur == attempt => {
            Some(CheckEffect::RunProbe { attempt })
        }
        (Check::Checking { attempt: cur }, CheckEvent::ProbeAnswered { attempt, outcome })
            if cur == attempt =>
        {
            *state = match outcome {
                ProbeOutcome::Available => Check::Available,
                ProbeOutcome::Unavailable => Check::Unavailable,
                ProbeOutcome::TransientError => Check::Unchecked,
            };
            None
        }
        (_, CheckEvent::TransferUnavailable) => {
            *state = Check::Unavailable;
            None
        }
        _ => None,
    }
}

/// Returns whether `path` is valid for `org.freedesktop.portal.FileTransfer`: absolute, valid
/// UTF-8, non-empty, and free of interior NUL bytes.
#[doc(hidden)] pub fn is_valid_portal_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Some(text) = path.to_str() else {
        return false;
    };
    !text.is_empty() && !text.as_bytes().contains(&0)
}

/// Returns whether a drag item may advertise `application/vnd.portal.filetransfer`:
///
/// - neither `text/uri-list` nor `application/vnd.portal.filetransfer` is supplied explicitly via
///   custom `DragItem::data`,
/// - at least one file path or promised file is present, and
/// - every known path is absolute, valid UTF-8, and free of interior NUL bytes.
#[doc(hidden)] pub fn paths_eligible_for_portal(
    paths: &[PathBuf],
    has_promises: bool,
    has_custom_uri_list: bool,
    has_custom_portal_mime: bool,
) -> bool {
    if has_custom_uri_list || has_custom_portal_mime {
        return false;
    }
    if paths.is_empty() && !has_promises {
        return false;
    }
    paths.iter().all(|p| is_valid_portal_path(p))
}

/// Returns whether the Documents portal `FileTransfer` interface has been confirmed available in
/// this session.
#[inline]
#[doc(hidden)] pub fn is_available() -> bool {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    {
        dbus::is_available()
    }
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        false
    }
}

/// Builds a lazy `application/vnd.portal.filetransfer` payload for static file `paths`.
///
/// Opens file descriptors and starts a portal transfer only if a drop target reads this MIME
/// type, caching the raw UTF-8 key across repeated reads and holding the portal connection open
/// for [`HOLD_AFTER_DROP`] after the offer drops.
#[doc(hidden)] pub fn lazy_portal_offer_for_paths(paths: Vec<PathBuf>) -> LazyPayload {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    {
        let hold = PortalSessionHold::new();
        LazyPayload::new(move || hold.key_for_paths(&paths))
    }
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    {
        LazyPayload::new(move || {
            let _ = &paths;
            None
        })
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
mod dbus {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use rune_dbus::{Connection, Error, Value};

    use super::{
        Check, CheckEffect, CheckEvent, DEST, FD_BATCH_LIMIT, HOLD_AFTER_DROP, INTERFACE, PATH,
        PROBE_DELAY, ProbeOutcome, RPC_TIMEOUT, is_valid_portal_path, step,
    };

    static CHECK: Mutex<Check> = Mutex::new(Check::Unchecked);

    #[cfg(any(test, feature = "test-hooks"))]
    thread_local! {
        static TEST_BUS_OVERRIDE: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
    }

    /// RAII test guard redirecting `PortalSessionHold::new()` on the current thread to an
    /// intentionally unreachable bus address so unit tests never contact the host session bus.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub struct TestBusGuard {
        prev: Option<String>,
    }

    #[cfg(any(test, feature = "test-hooks"))]
    impl TestBusGuard {
        #[doc(hidden)] pub fn unavailable() -> Self {
            let prev = TEST_BUS_OVERRIDE.with(|slot| {
                slot.borrow_mut()
                    .replace("unix:path=/nonexistent/rune-portal-filetransfer-test".to_owned())
            });
            Self { prev }
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    impl Drop for TestBusGuard {
        fn drop(&mut self) {
            TEST_BUS_OVERRIDE.with(|slot| {
                *slot.borrow_mut() = self.prev.take();
            });
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_available() -> bool {
        CHECK.lock().unwrap_or_else(|e| e.into_inner()).is_available()
    }

    fn has_wayland_display() -> bool {
        rune_core::env::var("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }

    /// Schedules the one-shot background probe for `org.freedesktop.portal.FileTransfer` when
    /// running under Wayland (`WAYLAND_DISPLAY` non-empty).
    #[doc(hidden)] pub fn schedule_initial_check() {
        if !has_wayland_display() {
            return;
        }
        let effect = {
            let mut state = CHECK.lock().unwrap_or_else(|e| e.into_inner());
            step(&mut state, CheckEvent::Schedule)
        };
        let Some(CheckEffect::ScheduleProbe { attempt }) = effect else {
            return;
        };
        let spawned = rune_core::task::spawn_after(
            "rune-portal-filetransfer-probe",
            PROBE_DELAY,
            move || run_scheduled_probe(attempt),
        );
        if spawned.is_err() {
            let mut state = CHECK.lock().unwrap_or_else(|e| e.into_inner());
            step(
                &mut state,
                CheckEvent::ProbeAnswered { attempt, outcome: ProbeOutcome::TransientError },
            );
        }
    }

    fn run_scheduled_probe(attempt: u32) {
        let should_run = {
            let mut state = CHECK.lock().unwrap_or_else(|e| e.into_inner());
            matches!(
                step(&mut state, CheckEvent::ProbeDue { attempt }),
                Some(CheckEffect::RunProbe { .. })
            )
        };
        if !should_run {
            return;
        }
        let outcome = probe_version_at(None, RPC_TIMEOUT);
        let mut state = CHECK.lock().unwrap_or_else(|e| e.into_inner());
        step(&mut state, CheckEvent::ProbeAnswered { attempt, outcome });
    }

    fn is_probe_unavailable(err: &Error) -> bool {
        if crate::platform::portal::is_unavailable(err) {
            return true;
        }
        matches!(
            err.error_name(),
            Some("org.freedesktop.DBus.Error.UnknownProperty" | "org.freedesktop.DBus.Error.InvalidArgs")
        )
    }

    fn connect_bus(address: Option<&str>, rpc_timeout: Duration) -> Result<Connection, Error> {
        match address {
            Some(addr) => Connection::connect_address(addr, rpc_timeout),
            None => Connection::session_timeout(rpc_timeout),
        }
    }

    /// Queries `org.freedesktop.DBus.Properties.Get(INTERFACE, "version")` (`u32 >= 1`) against
    /// `address` (or the session bus when `None`), closing the temporary connection before return.
    #[doc(hidden)] pub fn probe_version_at(address: Option<&str>, rpc_timeout: Duration) -> ProbeOutcome {
        let Ok(conn) = connect_bus(address, rpc_timeout) else {
            return ProbeOutcome::TransientError;
        };
        let outcome = match conn.call::<_, Value>(
            Some(DEST),
            PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(INTERFACE, "version"),
            rpc_timeout,
        ) {
            Ok(val) => match val.as_u32() {
                Some(version) if version >= 1 => ProbeOutcome::Available,
                Some(_) | None => ProbeOutcome::Unavailable,
            },
            Err(Error::Protocol(_)) => ProbeOutcome::Unavailable,
            Err(err) if is_probe_unavailable(&err) => ProbeOutcome::Unavailable,
            Err(_) => ProbeOutcome::TransientError,
        };
        conn.close();
        outcome
    }

    /// Lazily opens a `FileTransfer` session on first read, caches the raw UTF-8 transfer key
    /// across repeated reads, and keeps the D-Bus connection open for [`HOLD_AFTER_DROP`] after
    /// drop before calling `StopTransfer` and closing the connection.
    #[doc(hidden)] pub struct PortalSessionHold {
        address: Option<String>,
        hold_after_drop: Duration,
        rpc_timeout: Duration,
        #[cfg(any(test, feature = "test-hooks"))]
        check_override: Option<Arc<Mutex<Check>>>,
        session: OnceLock<Option<ActiveSession>>,
    }

    #[doc(hidden)] pub struct ActiveSession {
        live: Mutex<Option<(Connection, String)>>,
        key_bytes: Arc<[u8]>,
    }

    impl PortalSessionHold {
        #[doc(hidden)] pub fn new() -> Self {
            #[cfg(any(test, feature = "test-hooks"))]
            let (address, check_override) = match TEST_BUS_OVERRIDE.with(|s| s.borrow().clone()) {
                Some(addr) => (Some(addr), Some(Arc::new(Mutex::new(Check::Available)))),
                None => (None, None),
            };
            #[cfg(not(any(test, feature = "test-hooks")))]
            let address = None;
            Self {
                address,
                hold_after_drop: HOLD_AFTER_DROP,
                rpc_timeout: RPC_TIMEOUT,
                #[cfg(any(test, feature = "test-hooks"))]
                check_override,
                session: OnceLock::new(),
            }
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn new_for_test(
            address: String,
            hold_after_drop: Duration,
            rpc_timeout: Duration,
            check_override: Arc<Mutex<Check>>,
        ) -> Self {
            Self {
                address: Some(address),
                hold_after_drop,
                rpc_timeout,
                check_override: Some(check_override),
                session: OnceLock::new(),
            }
        }

        /// Opens every path in `paths`, starts one `FileTransfer` session (`writeable: false`,
        /// `autostop: false`), uploads descriptors in batches of at most [`FD_BATCH_LIMIT`], and
        /// returns the cached raw UTF-8 key bytes (no trailing NUL or newline).
        #[doc(hidden)] pub fn key_for_paths(&self, paths: &[PathBuf]) -> Option<Arc<[u8]>> {
            self.session
                .get_or_init(|| {
                    let fds = open_all_fds(paths)?;
                    start_and_add_files(
                        self.address.as_deref(),
                        fds,
                        self.rpc_timeout,
                        self.check_target(),
                    )
                })
                .as_ref()
                .map(|active| Arc::clone(&active.key_bytes))
        }

        fn check_target(&self) -> &Mutex<Check> {
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(ref custom) = self.check_override {
                return custom.as_ref();
            }
            &CHECK
        }
    }

    impl Drop for PortalSessionHold {
        fn drop(&mut self) {
            let Some(Some(active)) = self.session.take() else {
                return;
            };
            let Some((conn, key)) = active.live.into_inner().unwrap_or_else(|e| e.into_inner())
            else {
                return;
            };
            let rpc_timeout = self.rpc_timeout;
            let hold = self.hold_after_drop;
            rune_core::task::spawn_after("rune-portal-filetransfer-hold", hold, move || {
                close_transfer(conn, key, rpc_timeout);
            })
            .ok();
        }
    }

    #[allow(unsafe_code)]
    fn open_path_fd(path: &Path) -> Option<OwnedFd> {
        if !is_valid_portal_path(path) {
            return None;
        }
        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c_path` is a valid NUL-terminated path string. `O_PATH | O_CLOEXEC` opens a
        // path-only descriptor without creating a file (no mode argument required) and follows
        // symlinks (`O_NOFOLLOW` is intentionally omitted).
        let raw = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if raw < 0 {
            return None;
        }
        // SAFETY: `raw >= 0` is a freshly opened, uniquely owned file descriptor from `open(2)`.
        Some(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn open_all_fds(paths: &[PathBuf]) -> Option<Vec<OwnedFd>> {
        if paths.is_empty() {
            return None;
        }
        let mut fds = Vec::with_capacity(paths.len());
        for path in paths {
            fds.push(open_path_fd(path)?);
        }
        Some(fds)
    }

    fn mark_transfer_unavailable(check: &Mutex<Check>) {
        let mut state = check.lock().unwrap_or_else(|e| e.into_inner());
        step(&mut state, CheckEvent::TransferUnavailable);
    }

    fn close_transfer(conn: Connection, key: String, rpc_timeout: Duration) {
        conn.call::<_, ()>(
            Some(DEST),
            PATH,
            Some(INTERFACE),
            "StopTransfer",
            &(key.as_str(),),
            rpc_timeout,
        )
        .ok();
        conn.close();
    }

    fn start_and_add_files(
        address: Option<&str>,
        fds: Vec<OwnedFd>,
        rpc_timeout: Duration,
        check: &Mutex<Check>,
    ) -> Option<ActiveSession> {
        let conn = match connect_bus(address, rpc_timeout) {
            Ok(conn) => conn,
            Err(_) => {
                mark_transfer_unavailable(check);
                return None;
            }
        };

        let mut start_opts: HashMap<&str, Value> = HashMap::with_capacity(2);
        start_opts.insert("writeable", Value::from(false));
        start_opts.insert("autostop", Value::from(false));

        let key: String = match conn.call(
            Some(DEST),
            PATH,
            Some(INTERFACE),
            "StartTransfer",
            &(start_opts,),
            rpc_timeout,
        ) {
            Ok(key) => key,
            Err(Error::TimedOut) => {
                mark_transfer_unavailable(check);
                conn.close();
                return None;
            }
            Err(err) => {
                if crate::platform::portal::is_unavailable(&err) {
                    mark_transfer_unavailable(check);
                }
                conn.close();
                return None;
            }
        };

        if key.is_empty() || key.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
            if !key.is_empty() {
                close_transfer(conn, key, rpc_timeout);
            } else {
                conn.close();
            }
            return None;
        }

        let empty_opts: HashMap<&str, Value> = HashMap::new();
        for chunk in fds.chunks(FD_BATCH_LIMIT) {
            let fd_args: Vec<BorrowedFd<'_>> = chunk.iter().map(AsFd::as_fd).collect();
            match conn.call::<_, ()>(
                Some(DEST),
                PATH,
                Some(INTERFACE),
                "AddFiles",
                &(key.as_str(), fd_args, &empty_opts),
                rpc_timeout,
            ) {
                Ok(()) => {}
                Err(Error::TimedOut) => {
                    mark_transfer_unavailable(check);
                    close_transfer(conn, key, rpc_timeout);
                    return None;
                }
                Err(err) => {
                    if crate::platform::portal::is_unavailable(&err) {
                        mark_transfer_unavailable(check);
                    }
                    close_transfer(conn, key, rpc_timeout);
                    return None;
                }
            }
        }

        let key_bytes: Arc<[u8]> = Arc::from(key.as_bytes());
        Some(ActiveSession { live: Mutex::new(Some((conn, key))), key_bytes })
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use dbus::{PortalSessionHold, schedule_initial_check};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use dbus::{TestBusGuard, probe_version_at};