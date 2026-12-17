//! Linux system-sleep and standalone display idle-inhibit backends over D-Bus (`dbus` feature).
//!
//! Runs on lazily spawned synchronous background workers (one per scope) so D-Bus I/O never blocks
//! the UI thread, with independent reference counts for `System` and `Display` holds:
//!
//! - **[`KeepAwakeScope::System`]:** acquires a `systemd-logind` block inhibitor via
//!   `org.freedesktop.login1.Manager.Inhibit("sleep", who, why, "block")` on the system bus
//!   (holding the returned `OwnedFd` open until the last `System` guard drops). When `logind` is
//!   unavailable or denied (for example inside a Flatpak/Snap sandbox or on non-systemd Linux),
//!   falls back to the XDG desktop portal `org.freedesktop.portal.Inhibit` (`suspend` flag, `4`)
//!   on the session bus and releases it via `org.freedesktop.portal.Request.Close`. Never asserts
//!   display/idle inhibition.
//! - **[`KeepAwakeScope::Display`]:** acquires `org.freedesktop.ScreenSaver.Inhibit` on the
//!   session bus (retrying the legacy `/ScreenSaver` path), falling back to
//!   `org.freedesktop.portal.Inhibit` (`suspend | idle` flags, `12`).

use super::KeepAwakeScope;

/// systemd-logind D-Bus destination.
#[doc(hidden)] pub const LOGIN1_DEST: &str = "org.freedesktop.login1";
/// systemd-logind D-Bus object path.
#[doc(hidden)] pub const LOGIN1_PATH: &str = "/org/freedesktop/login1";
/// systemd-logind Manager interface.
#[doc(hidden)] pub const LOGIN1_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
/// systemd-logind `Inhibit` `what` argument for system-only sleep inhibition.
#[doc(hidden)] pub const LOGIN1_WHAT_SLEEP: &str = "sleep";
/// systemd-logind `Inhibit` `mode` argument that holds the lock until the returned FD closes.
#[doc(hidden)] pub const LOGIN1_MODE_BLOCK: &str = "block";

/// XDG Desktop Portal Inhibit interface.
#[doc(hidden)] pub const PORTAL_INHIBIT_IFACE: &str = "org.freedesktop.portal.Inhibit";
/// XDG Desktop Portal Request interface used to close an active portal inhibition.
#[doc(hidden)] pub const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
/// XDG Desktop Portal Inhibit flag: Logout (`1`).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const PORTAL_INHIBIT_LOGOUT: u32 = 1;
/// XDG Desktop Portal Inhibit flag: User Switch (`2`).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const PORTAL_INHIBIT_USER_SWITCH: u32 = 2;
/// XDG Desktop Portal Inhibit flag: Suspend / system sleep (`4`).
#[doc(hidden)] pub const PORTAL_INHIBIT_SUSPEND: u32 = 4;
/// XDG Desktop Portal Inhibit flag: Idle / display sleep (`8`).
#[doc(hidden)] pub const PORTAL_INHIBIT_IDLE: u32 = 8;

/// Returns the `org.freedesktop.portal.Inhibit` bitmask for `scope`.
///
/// - [`KeepAwakeScope::System`] -> `PORTAL_INHIBIT_SUSPEND` (`4`), allowing the display to sleep
///   and lock normally.
/// - [`KeepAwakeScope::Display`] -> `PORTAL_INHIBIT_SUSPEND | PORTAL_INHIBIT_IDLE` (`12`).
#[doc(hidden)] pub const fn portal_inhibit_flags(scope: KeepAwakeScope) -> u32 {
    match scope {
        KeepAwakeScope::System => PORTAL_INHIBIT_SUSPEND,
        KeepAwakeScope::Display => PORTAL_INHIBIT_SUSPEND | PORTAL_INHIBIT_IDLE,
    }
}

/// Returns the `systemd-logind` `Inhibit` `what` argument for `scope`, or `None` when display
/// inhibition should use `org.freedesktop.ScreenSaver` / portal `IDLE` instead.
#[doc(hidden)] pub const fn logind_inhibit_what(scope: KeepAwakeScope) -> Option<&'static str> {
    match scope {
        KeepAwakeScope::System => Some(LOGIN1_WHAT_SLEEP),
        KeepAwakeScope::Display => None,
    }
}

/// Normalizes a D-Bus caller application id (`"rune"` when empty or blank).
#[doc(hidden)] pub fn normalize_app_name(app: &str) -> String {
    let trimmed = app.trim();
    if trimmed.is_empty() { "rune".to_owned() } else { trimmed.to_owned() }
}

/// Normalizes a D-Bus human-readable inhibit reason for `scope`.
#[doc(hidden)] pub fn normalize_reason(scope: KeepAwakeScope, reason: &str) -> String {
    let trimmed = reason.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    match scope {
        KeepAwakeScope::System => "Keeping system awake".to_owned(),
        KeepAwakeScope::Display => "Keeping display awake".to_owned(),
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
mod imp {
    use std::collections::HashMap;
    use std::os::fd::OwnedFd;
    use std::sync::{Mutex, OnceLock, mpsc};
    use std::time::Duration;

    use rune_dbus::{Connection, ObjectPath, Value};

    use super::{
        KeepAwakeScope, LOGIN1_DEST, LOGIN1_MANAGER_IFACE, LOGIN1_MODE_BLOCK, LOGIN1_PATH,
        PORTAL_INHIBIT_IFACE, PORTAL_REQUEST_IFACE, logind_inhibit_what, normalize_app_name,
        normalize_reason, portal_inhibit_flags,
    };
    use crate::platform::idle_inhibit::machine::{
        RefCountEffect, RefCountEvent, RefCountState, step_refcount,
    };
    use crate::platform::portal;

    const SCREENSAVER_DEST: &str = "org.freedesktop.ScreenSaver";
    const SCREENSAVER_PRIMARY_PATH: &str = "/org/freedesktop/ScreenSaver";
    const SCREENSAVER_FALLBACK_PATH: &str = "/ScreenSaver";
    const SCREENSAVER_IFACE: &str = "org.freedesktop.ScreenSaver";
    const RPC_TIMEOUT: Duration = Duration::from_secs(5);

    enum Cmd {
        Acquire { app: String, reason: String },
        Release,
    }

    struct ScopeWorker {
        state: Mutex<RefCountState>,
        tx: OnceLock<Option<mpsc::Sender<Cmd>>>,
    }

    impl ScopeWorker {
        const fn new() -> Self {
            Self {
                state: Mutex::new(RefCountState::Idle),
                tx: OnceLock::new(),
            }
        }
    }

    static SYSTEM_WORKER: ScopeWorker = ScopeWorker::new();
    static DISPLAY_WORKER: ScopeWorker = ScopeWorker::new();

    fn worker(scope: KeepAwakeScope) -> &'static ScopeWorker {
        match scope {
            KeepAwakeScope::System => &SYSTEM_WORKER,
            KeepAwakeScope::Display => &DISPLAY_WORKER,
        }
    }

    fn sender(scope: KeepAwakeScope) -> Option<&'static mpsc::Sender<Cmd>> {
        worker(scope)
            .tx
            .get_or_init(|| {
                let (tx, rx) = mpsc::channel::<Cmd>();
                let name = match scope {
                    KeepAwakeScope::System => "rune-inhibit-sys",
                    KeepAwakeScope::Display => "rune-inhibit-dsp",
                };
                let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
                    match scope {
                        KeepAwakeScope::System => run_system_worker(rx),
                        KeepAwakeScope::Display => run_display_worker(rx),
                    }
                });
                spawned.ok().map(|_| tx)
            })
            .as_ref()
    }

    enum ActiveSystemHold {
        Logind(#[allow(dead_code)] OwnedFd),
        Portal(ObjectPath),
    }

    enum ActiveDisplayHold {
        ScreenSaver { cookie: u32, path: &'static str },
        Portal(ObjectPath),
    }

    fn ensure_session_conn(session_conn: &mut Option<Connection>) -> Option<&Connection> {
        if session_conn.is_none() {
            let conn = Connection::session_timeout(RPC_TIMEOUT).ok()?;
            portal::register_app_id(&conn);
            *session_conn = Some(conn);
        }
        session_conn.as_ref()
    }

    fn acquire_logind(
        sys_conn: &mut Option<Connection>,
        app: &str,
        reason: &str,
    ) -> Option<OwnedFd> {
        let what = logind_inhibit_what(KeepAwakeScope::System)?;
        if sys_conn.is_none() {
            *sys_conn = Connection::system_timeout(RPC_TIMEOUT).ok();
        }
        let conn = sys_conn.as_ref()?;
        match conn.call::<_, OwnedFd>(
            Some(LOGIN1_DEST),
            LOGIN1_PATH,
            Some(LOGIN1_MANAGER_IFACE),
            "Inhibit",
            &(what, app, reason, LOGIN1_MODE_BLOCK),
            RPC_TIMEOUT,
        ) {
            Ok(fd) => Some(fd),
            Err(_) => {
                *sys_conn = None;
                None
            }
        }
    }

    fn acquire_portal(
        session_conn: &mut Option<Connection>,
        scope: KeepAwakeScope,
        reason: &str,
    ) -> Option<ObjectPath> {
        let conn = ensure_session_conn(session_conn)?.clone();
        let token = portal::next_token("inhibit");
        let options: HashMap<&str, Value> = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("reason", Value::from(reason)),
        ]);
        let flags = portal_inhibit_flags(scope);
        match conn.call::<_, ObjectPath>(
            Some(portal::DEST),
            portal::PATH,
            Some(PORTAL_INHIBIT_IFACE),
            "Inhibit",
            &("", flags, options),
            RPC_TIMEOUT,
        ) {
            Ok(handle) => Some(handle),
            Err(_) => {
                *session_conn = None;
                None
            }
        }
    }

    fn release_portal(session_conn: &Option<Connection>, handle: ObjectPath) {
        let Some(conn) = session_conn.as_ref() else { return };
        conn.call::<_, ()>(
            Some(portal::DEST),
            handle.as_str(),
            Some(PORTAL_REQUEST_IFACE),
            "Close",
            &(),
            RPC_TIMEOUT,
        )
        .ok();
    }

    fn acquire_screensaver(
        session_conn: &mut Option<Connection>,
        app: &str,
        reason: &str,
    ) -> Option<(u32, &'static str)> {
        let conn = ensure_session_conn(session_conn)?.clone();
        for path in [SCREENSAVER_PRIMARY_PATH, SCREENSAVER_FALLBACK_PATH] {
            if let Ok(cookie) = conn.call::<_, u32>(
                Some(SCREENSAVER_DEST),
                path,
                Some(SCREENSAVER_IFACE),
                "Inhibit",
                &(app, reason),
                RPC_TIMEOUT,
            ) {
                return Some((cookie, path));
            }
        }
        None
    }

    fn release_screensaver(
        session_conn: &Option<Connection>,
        cookie: u32,
        path: &'static str,
    ) {
        let Some(conn) = session_conn.as_ref() else { return };
        conn.call::<_, ()>(
            Some(SCREENSAVER_DEST),
            path,
            Some(SCREENSAVER_IFACE),
            "UnInhibit",
            &(cookie,),
            RPC_TIMEOUT,
        )
        .ok();
    }

    fn run_system_worker(rx: mpsc::Receiver<Cmd>) {
        let mut sys_conn: Option<Connection> = None;
        let mut session_conn: Option<Connection> = None;
        let mut active: Option<ActiveSystemHold> = None;
        let mut logged_failure = false;

        while let Ok(mut cmd) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                cmd = newer;
            }
            match cmd {
                Cmd::Acquire { app, reason } => {
                    if active.is_some() {
                        continue;
                    }
                    if let Some(fd) = acquire_logind(&mut sys_conn, &app, &reason) {
                        active = Some(ActiveSystemHold::Logind(fd));
                        continue;
                    }
                    if let Some(handle) =
                        acquire_portal(&mut session_conn, KeepAwakeScope::System, &reason)
                    {
                        active = Some(ActiveSystemHold::Portal(handle));
                        continue;
                    }
                    if !logged_failure {
                        logged_failure = true;
                        eprintln!(
                            "rune: keep_awake (system) unavailable: org.freedesktop.login1 and org.freedesktop.portal.Inhibit D-Bus services unavailable"
                        );
                    }
                }
                Cmd::Release => {
                    if let Some(hold) = active.take() {
                        match hold {
                            ActiveSystemHold::Logind(fd) => drop(fd),
                            ActiveSystemHold::Portal(handle) => {
                                release_portal(&session_conn, handle);
                            }
                        }
                    }
                }
            }
        }
    }

    fn run_display_worker(rx: mpsc::Receiver<Cmd>) {
        let mut session_conn: Option<Connection> = None;
        let mut active: Option<ActiveDisplayHold> = None;
        let mut logged_failure = false;

        while let Ok(mut cmd) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                cmd = newer;
            }
            match cmd {
                Cmd::Acquire { app, reason } => {
                    if active.is_some() {
                        continue;
                    }
                    if let Some((cookie, path)) =
                        acquire_screensaver(&mut session_conn, &app, &reason)
                    {
                        active = Some(ActiveDisplayHold::ScreenSaver { cookie, path });
                        continue;
                    }
                    if let Some(handle) =
                        acquire_portal(&mut session_conn, KeepAwakeScope::Display, &reason)
                    {
                        active = Some(ActiveDisplayHold::Portal(handle));
                        continue;
                    }
                    if !logged_failure {
                        logged_failure = true;
                        eprintln!(
                            "rune: keep_awake (display) unavailable: org.freedesktop.ScreenSaver and org.freedesktop.portal.Inhibit D-Bus services unavailable"
                        );
                    }
                }
                Cmd::Release => {
                    if let Some(hold) = active.take() {
                        match hold {
                            ActiveDisplayHold::ScreenSaver { cookie, path } => {
                                release_screensaver(&session_conn, cookie, path);
                            }
                            ActiveDisplayHold::Portal(handle) => {
                                release_portal(&session_conn, handle);
                            }
                        }
                    }
                }
            }
        }
    }

    /// RAII hold contributing one reference to the shared Linux D-Bus inhibitor for its scope.
    #[doc(hidden)] pub struct LinuxGuard {
        scope: KeepAwakeScope,
        active: bool,
    }

    impl LinuxGuard {
        #[doc(hidden)] pub fn acquire_scope(
            scope: KeepAwakeScope,
            app: &str,
            reason: &str,
        ) -> Result<Self, &'static str> {
            let mut state = crate::sync::lock_unpoisoned(&worker(scope).state);
            let mut engage = false;
            for effect in step_refcount(&mut state, RefCountEvent::Acquire) {
                if effect == RefCountEffect::Engage {
                    engage = true;
                }
            }
            if engage {
                let Some(tx) = sender(scope) else {
                    let _effects = step_refcount(&mut state, RefCountEvent::AcquireFailed);
                    return Err("could not start Linux idle-inhibit D-Bus worker");
                };
                let cmd = Cmd::Acquire {
                    app: normalize_app_name(app),
                    reason: normalize_reason(scope, reason),
                };
                if tx.send(cmd).is_err() {
                    let _effects = step_refcount(&mut state, RefCountEvent::AcquireFailed);
                    return Err("Linux idle-inhibit D-Bus worker closed");
                }
            }
            Ok(Self { scope, active: true })
        }

        #[doc(hidden)] pub fn release(&mut self) {
            if !std::mem::take(&mut self.active) {
                return;
            }
            let mut state = crate::sync::lock_unpoisoned(&worker(self.scope).state);
            let mut disengage = false;
            for effect in step_refcount(&mut state, RefCountEvent::Release) {
                if effect == RefCountEffect::Disengage {
                    disengage = true;
                }
            }
            if disengage && let Some(tx) = sender(self.scope) {
                tx.send(Cmd::Release).ok();
            }
        }
    }

    impl Drop for LinuxGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_counts() -> (usize, usize) {
        let sys = crate::sync::lock_unpoisoned(&SYSTEM_WORKER.state).count();
        let disp = crate::sync::lock_unpoisoned(&DISPLAY_WORKER.state).count();
        (sys, disp)
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use imp::LinuxGuard;
#[cfg(all(any(test, feature = "test-hooks"), target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use imp::active_counts;