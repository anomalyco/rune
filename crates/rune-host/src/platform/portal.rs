//! Shared XDG desktop portal helpers for Linux D-Bus clients (`portal_appearance`,
//! `shortcuts::wayland`, `file_dialog::portal`): monotonic request tokens, Request object path
//! construction, host app-id registration, portal availability classification,
//! subscribe-before-call Request/Response round-trips, and a shared background worker for
//! one-shot portal calls.

use std::sync::atomic::{AtomicU64, Ordering};

#[doc(hidden)] pub const PATH: &str = "/org/freedesktop/portal/desktop";
#[doc(hidden)] pub const REGISTRY_INTERFACE: &str = "org.freedesktop.host.portal.Registry";
#[doc(hidden)] pub const REGISTRY_METHOD: &str = "Register";

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Returns a process-unique XDG portal `handle_token` / `session_handle_token` so repeated or
/// concurrent portal requests never collide on `/org/freedesktop/portal/desktop/request/...`.
#[doc(hidden)] pub fn next_token(prefix: &str) -> String {
    let n = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    format!("rune_{prefix}_{n}")
}

/// Builds the `org.freedesktop.portal.Request` object path from the D-Bus connection's unique
/// name (`:1.42`) and a request `token`. Returns `None` if either component is empty or contains
/// characters outside `[A-Za-z0-9_]` after sanitizing the sender name.
#[doc(hidden)] pub fn request_path(unique_name: &str, token: &str) -> Option<String> {
    let sender = unique_name.trim_start_matches(':');
    if sender.is_empty()
        || token.is_empty()
        || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let sender = sender.replace('.', "_");
    if !sender.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some([PATH, "/request/", sender.as_str(), "/", token].concat())
}

/// Whether the Settings portal watcher should keep its thread alive listening for
/// `SettingChanged`: keep watching when the initial read succeeded or failed for a reason other
/// than the portal being absent; exit cleanly when the portal service itself is unavailable.
#[doc(hidden)] pub fn should_watch_settings(read_ok: bool, unavailable: bool) -> bool {
    read_ok || !unavailable
}

/// The application id to send to `org.freedesktop.host.portal.Registry.Register`, or `None`
/// when unset or blank.
#[doc(hidden)] pub fn registry_app_id(app_id: Option<&str>) -> Option<&str> {
    app_id.map(str::trim).filter(|id| !id.is_empty())
}

/// Whether a D-Bus error name indicates that the target service, object, interface, or method is
/// absent or failed D-Bus activation on this desktop.
#[doc(hidden)] pub fn is_unavailable_error_name(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.Spawn.ExecFailed"
            | "org.freedesktop.DBus.Error.Spawn.ForkFailed"
            | "org.freedesktop.DBus.Error.Spawn.ChildExited"
            | "org.freedesktop.DBus.Error.Spawn.ChildSignaled"
            | "org.freedesktop.DBus.Error.Spawn.Failed"
            | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound"
            | "org.freedesktop.DBus.Error.Spawn.FileInvalid"
            | "org.freedesktop.DBus.Error.Spawn.PermissionsInvalid"
    )
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod dbus {
    use std::collections::HashMap;
    use std::os::fd::BorrowedFd;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use rune_dbus::{
        Connection, EncodeBody, Error, MatchRule, ObjectPath, SubscriptionId, Value, VarDict,
        Wakeup,
    };

    use super::{
        PATH, REGISTRY_INTERFACE, REGISTRY_METHOD, is_unavailable_error_name, registry_app_id,
        request_path,
    };

    #[doc(hidden)] pub const DEST: &str = "org.freedesktop.portal.Desktop";
    const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
    const REGISTRY_TIMEOUT: Duration = Duration::from_secs(5);
    const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
    const MAX_CONCURRENT_JOBS: usize = 32;

    /// Thread-safe cancellation latch paired with a pollable [`Wakeup`] FD so callers can check
    /// cancellation before issuing an RPC without a syscall and abort an in-flight wait at once.
    #[doc(hidden)] pub struct CancelToken {
        cancelled: AtomicBool,
        wakeup: Wakeup,
    }

    impl CancelToken {
        #[doc(hidden)] pub fn new() -> std::io::Result<Self> {
            Ok(Self { cancelled: AtomicBool::new(false), wakeup: Wakeup::new()? })
        }

        #[doc(hidden)] pub fn cancel(&self) {
            self.cancelled.store(true, Ordering::Release);
            self.wakeup.wake();
        }

        #[doc(hidden)] pub fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire)
        }

        #[doc(hidden)] pub fn as_fd(&self) -> BorrowedFd<'_> {
            self.wakeup.as_fd()
        }
    }

    /// Timeouts for an XDG portal `Request`/`Response` round-trip.
    #[doc(hidden)] pub struct RequestTimeouts {
        #[doc(hidden)] pub rpc: Duration,
        #[doc(hidden)] pub response: Option<Duration>,
    }

    /// Failure from [`request`].
    #[doc(hidden)] pub enum RequestError {
        Dbus(Error),
        Unavailable,
        TimedOut,
        Disconnected,
        Cancelled,
    }

    #[doc(hidden)] pub struct SubGuard<'a> {
        conn: &'a Connection,
        sub: Option<SubscriptionId>,
    }

    impl<'a> SubGuard<'a> {
        fn new(conn: &'a Connection, sub: SubscriptionId) -> Self {
            Self { conn, sub: Some(sub) }
        }

        fn replace(&mut self, next: SubscriptionId) {
            if let Some(prev) = self.sub.replace(next) {
                self.conn.unsubscribe(prev);
            }
        }

        fn id(&self) -> SubscriptionId {
            self.sub.expect("SubGuard holds active subscription")
        }
    }

    impl Drop for SubGuard<'_> {
        fn drop(&mut self) {
            if let Some(sub) = self.sub.take() {
                self.conn.unsubscribe(sub);
            }
        }
    }

    fn map_rpc_error(err: Error) -> RequestError {
        match err {
            Error::TimedOut => RequestError::TimedOut,
            Error::Cancelled => RequestError::Cancelled,
            other => RequestError::Dbus(other),
        }
    }

    fn close_request(conn: &Connection, req_path: &str, rpc_timeout: Duration) {
        conn.call::<_, ()>(
            Some(DEST),
            req_path,
            Some(REQUEST_INTERFACE),
            "Close",
            &(),
            rpc_timeout,
        )
        .ok();
    }

    fn response_rule(req_path: &str) -> MatchRule {
        MatchRule::signal()
            .sender(DEST)
            .path(req_path)
            .interface(REQUEST_INTERFACE)
            .member("Response")
    }

    /// Registers the process's application id (`rune::set_app_id`) with
    /// `org.freedesktop.host.portal.Registry.Register` on a freshly opened portal connection.
    /// Must run before any other portal call on `conn`; errors (older portals without `Registry`,
    /// or sandboxed / systemd-scoped apps that already carry an app id) are ignored.
    #[doc(hidden)] pub fn register_app_id(conn: &Connection) {
        let Some(app_id) = registry_app_id(crate::app::app_id()) else { return };
        let options: HashMap<&str, Value> = HashMap::new();
        conn.call::<_, ()>(
            Some(DEST),
            PATH,
            Some(REGISTRY_INTERFACE),
            REGISTRY_METHOD,
            &(app_id, options),
            REGISTRY_TIMEOUT,
        )
        .ok();
    }

    /// Whether `e` indicates that the XDG desktop portal or D-Bus service, object, interface, or
    /// method is absent or failed D-Bus activation on this desktop.
    #[doc(hidden)] pub fn is_unavailable(e: &Error) -> bool {
        e.error_name().is_some_and(is_unavailable_error_name)
    }

    /// Runs a standard XDG portal `Request`/`Response` round-trip synchronously: subscribes to the
    /// predicted `org.freedesktop.portal.Request::Response` signal before invoking `method`, falls
    /// back to the returned path on pre-`handle_token` portals, honours `cancel_fd` at every step,
    /// and calls `Request::Close` on cancellation or timeout.
    #[doc(hidden)] pub fn request<B: EncodeBody>(
        conn: &Connection,
        interface: &str,
        token: &str,
        method: &str,
        body: &B,
        timeouts: RequestTimeouts,
        cancel: Option<&CancelToken>,
    ) -> Result<(u32, VarDict), RequestError> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(RequestError::Cancelled);
        }
        let cancel_fd = cancel.map(CancelToken::as_fd);
        let close_timeout = timeouts.rpc.min(CLOSE_TIMEOUT);
        let unique = conn.unique_name().ok_or(RequestError::Unavailable)?;
        let mut req_path = request_path(unique, token).ok_or(RequestError::Unavailable)?;

        // Subscribe before calling: a portal can emit `Response` before the method returns.
        let initial_sub = conn
            .subscribe(response_rule(&req_path), timeouts.rpc)
            .map_err(map_rpc_error)?;
        let mut sub_guard = SubGuard::new(conn, initial_sub);

        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(RequestError::Cancelled);
        }
        let handle: ObjectPath = match conn.call_with_options(
            Some(DEST),
            PATH,
            Some(interface),
            method,
            body,
            timeouts.rpc,
            cancel_fd,
            false,
        ) {
            Ok(handle) => handle,
            Err(Error::Cancelled) => {
                close_request(conn, &req_path, close_timeout);
                return Err(RequestError::Cancelled);
            }
            Err(Error::TimedOut) => {
                close_request(conn, &req_path, close_timeout);
                return Err(RequestError::TimedOut);
            }
            Err(err) => return Err(map_rpc_error(err)),
        };

        if handle.as_str() != req_path {
            // Portals older than `handle_token` support pick their own request object path.
            req_path = handle.into_inner();
            if cancel.is_some_and(CancelToken::is_cancelled) {
                close_request(conn, &req_path, close_timeout);
                return Err(RequestError::Cancelled);
            }
            let fallback_sub = match conn.subscribe(response_rule(&req_path), timeouts.rpc) {
                Ok(sub) => sub,
                Err(err) => {
                    close_request(conn, &req_path, close_timeout);
                    return Err(map_rpc_error(err));
                }
            };
            sub_guard.replace(fallback_sub);
        }

        if cancel.is_some_and(CancelToken::is_cancelled) {
            drop(sub_guard);
            close_request(conn, &req_path, close_timeout);
            return Err(RequestError::Cancelled);
        }
        let result = match conn.wait_signal(sub_guard.id(), timeouts.response, cancel_fd) {
            Ok(message) => message.decode_body::<(u32, VarDict)>().map_err(RequestError::Dbus),
            Err(Error::TimedOut) => Err(RequestError::TimedOut),
            Err(Error::Cancelled) => Err(RequestError::Cancelled),
            Err(err) if err.is_disconnect() => Err(RequestError::Disconnected),
            Err(err) => Err(RequestError::Dbus(err)),
        };
        drop(sub_guard);
        if result.is_err() && !matches!(result, Err(RequestError::Disconnected)) {
            close_request(conn, &req_path, close_timeout);
        }
        result
    }

    /// Runs a one-shot blocking portal job on its own short-lived background thread (bounded to
    /// [`MAX_CONCURRENT_JOBS`]) so an unanswered portal chooser (such as `OpenURI`) never stalls
    /// subsequent open or reveal requests, and zero threads stay parked while idle.
    #[doc(hidden)] pub fn spawn<F>(job: F) -> Result<(), String>
    where
        F: FnOnce() + Send + 'static,
    {
        static ACTIVE: AtomicUsize = AtomicUsize::new(0);
        struct ActiveGuard;
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                ACTIVE.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let reserved = ACTIVE.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_CONCURRENT_JOBS).then_some(n + 1)
        });
        if reserved.is_err() {
            return Err("too many concurrent portal requests".to_owned());
        }
        let spawned = std::thread::Builder::new()
            .name("rune-portal-worker".into())
            .spawn(move || {
                let _guard = ActiveGuard;
                job();
            });
        if let Err(err) = spawned {
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
            return Err(err.to_string());
        }
        Ok(())
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use dbus::{
    CancelToken, DEST, RequestError, RequestTimeouts, is_unavailable, register_app_id, request,
    spawn,
};
