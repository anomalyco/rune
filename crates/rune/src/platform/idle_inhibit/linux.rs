//! Linux system-sleep and standalone display idle-inhibit backends over D-Bus (`dbus` feature).
//!
//! Runs on lazily spawned `async-io` background workers (one per scope) so D-Bus I/O never blocks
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
pub(crate) const LOGIN1_DEST: &str = "org.freedesktop.login1";
/// systemd-logind D-Bus object path.
pub(crate) const LOGIN1_PATH: &str = "/org/freedesktop/login1";
/// systemd-logind Manager interface.
pub(crate) const LOGIN1_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
/// systemd-logind `Inhibit` `what` argument for system-only sleep inhibition.
pub(crate) const LOGIN1_WHAT_SLEEP: &str = "sleep";
/// systemd-logind `Inhibit` `mode` argument that holds the lock until the returned FD closes.
pub(crate) const LOGIN1_MODE_BLOCK: &str = "block";

/// XDG Desktop Portal Inhibit interface.
pub(crate) const PORTAL_INHIBIT_IFACE: &str = "org.freedesktop.portal.Inhibit";
/// XDG Desktop Portal Request interface used to close an active portal inhibition.
pub(crate) const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
/// XDG Desktop Portal Inhibit flag: Logout (`1`).
#[cfg(test)]
pub(crate) const PORTAL_INHIBIT_LOGOUT: u32 = 1;
/// XDG Desktop Portal Inhibit flag: User Switch (`2`).
#[cfg(test)]
pub(crate) const PORTAL_INHIBIT_USER_SWITCH: u32 = 2;
/// XDG Desktop Portal Inhibit flag: Suspend / system sleep (`4`).
pub(crate) const PORTAL_INHIBIT_SUSPEND: u32 = 4;
/// XDG Desktop Portal Inhibit flag: Idle / display sleep (`8`).
pub(crate) const PORTAL_INHIBIT_IDLE: u32 = 8;

/// Returns the `org.freedesktop.portal.Inhibit` bitmask for `scope`.
///
/// - [`KeepAwakeScope::System`] -> `PORTAL_INHIBIT_SUSPEND` (`4`), allowing the display to sleep
///   and lock normally.
/// - [`KeepAwakeScope::Display`] -> `PORTAL_INHIBIT_SUSPEND | PORTAL_INHIBIT_IDLE` (`12`).
pub(crate) const fn portal_inhibit_flags(scope: KeepAwakeScope) -> u32 {
    match scope {
        KeepAwakeScope::System => PORTAL_INHIBIT_SUSPEND,
        KeepAwakeScope::Display => PORTAL_INHIBIT_SUSPEND | PORTAL_INHIBIT_IDLE,
    }
}

/// Returns the `systemd-logind` `Inhibit` `what` argument for `scope`, or `None` when display
/// inhibition should use `org.freedesktop.ScreenSaver` / portal `IDLE` instead.
pub(crate) const fn logind_inhibit_what(scope: KeepAwakeScope) -> Option<&'static str> {
    match scope {
        KeepAwakeScope::System => Some(LOGIN1_WHAT_SLEEP),
        KeepAwakeScope::Display => None,
    }
}

/// Normalizes a D-Bus caller application id (`"rune"` when empty or blank).
pub(crate) fn normalize_app_name(app: &str) -> String {
    let trimmed = app.trim();
    if trimmed.is_empty() { "rune".to_owned() } else { trimmed.to_owned() }
}

/// Normalizes a D-Bus human-readable inhibit reason for `scope`.
pub(crate) fn normalize_reason(scope: KeepAwakeScope, reason: &str) -> String {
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
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use zbus::zvariant::{OwnedFd as ZOwnedFd, OwnedObjectPath, Value};
    use zbus::{Connection, Proxy};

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
        tx: OnceLock<Option<async_channel::Sender<Cmd>>>,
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

    fn sender(scope: KeepAwakeScope) -> Option<&'static async_channel::Sender<Cmd>> {
        worker(scope)
            .tx
            .get_or_init(|| {
                let (tx, rx) = async_channel::unbounded::<Cmd>();
                let name = match scope {
                    KeepAwakeScope::System => "rune-inhibit-sys",
                    KeepAwakeScope::Display => "rune-inhibit-dsp",
                };
                let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
                    match scope {
                        KeepAwakeScope::System => async_io::block_on(run_system_worker(rx)),
                        KeepAwakeScope::Display => async_io::block_on(run_display_worker(rx)),
                    }
                });
                spawned.ok().map(|_| tx)
            })
            .as_ref()
    }

    enum ActiveSystemHold {
        Logind(#[allow(dead_code)] OwnedFd),
        Portal(OwnedObjectPath),
    }

    enum ActiveDisplayHold {
        ScreenSaver { cookie: u32, path: &'static str },
        Portal(OwnedObjectPath),
    }

    async fn ensure_session_conn(session_conn: &mut Option<Connection>) -> Option<&Connection> {
        if session_conn.is_none() {
            let conn = portal::timeout(RPC_TIMEOUT, Box::pin(Connection::session())).await?.ok()?;
            Box::pin(portal::register_app_id(&conn)).await;
            *session_conn = Some(conn);
        }
        session_conn.as_ref()
    }

    async fn acquire_logind(
        sys_conn: &mut Option<Connection>,
        app: &str,
        reason: &str,
    ) -> Option<OwnedFd> {
        let what = logind_inhibit_what(KeepAwakeScope::System)?;
        if sys_conn.is_none() {
            *sys_conn = portal::timeout(RPC_TIMEOUT, Box::pin(Connection::system())).await?.ok();
        }
        let conn = sys_conn.clone()?;
        let proxy = match portal::timeout(
            RPC_TIMEOUT,
            Box::pin(Proxy::new(&conn, LOGIN1_DEST, LOGIN1_PATH, LOGIN1_MANAGER_IFACE)),
        )
        .await
        {
            Some(Ok(proxy)) => proxy,
            _ => {
                *sys_conn = None;
                return None;
            }
        };
        match portal::timeout(
            RPC_TIMEOUT,
            proxy.call::<_, _, ZOwnedFd>("Inhibit", &(what, app, reason, LOGIN1_MODE_BLOCK)),
        )
        .await
        {
            Some(Ok(fd)) => Some(OwnedFd::from(fd)),
            _ => {
                *sys_conn = None;
                None
            }
        }
    }

    async fn acquire_portal(
        session_conn: &mut Option<Connection>,
        scope: KeepAwakeScope,
        reason: &str,
    ) -> Option<OwnedObjectPath> {
        let conn = ensure_session_conn(session_conn).await?.clone();
        let proxy = match portal::timeout(
            RPC_TIMEOUT,
            Box::pin(Proxy::new(&conn, portal::DEST, portal::PATH, PORTAL_INHIBIT_IFACE)),
        )
        .await
        {
            Some(Ok(proxy)) => proxy,
            _ => {
                *session_conn = None;
                return None;
            }
        };
        let token = portal::next_token("inhibit");
        let options: HashMap<&str, Value<'_>> = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("reason", Value::from(reason)),
        ]);
        let flags = portal_inhibit_flags(scope);
        match portal::timeout(
            RPC_TIMEOUT,
            proxy.call::<_, _, OwnedObjectPath>("Inhibit", &("", flags, options)),
        )
        .await
        {
            Some(Ok(handle)) => Some(handle),
            _ => {
                *session_conn = None;
                None
            }
        }
    }

    async fn release_portal(session_conn: &Option<Connection>, handle: OwnedObjectPath) {
        let Some(conn) = session_conn.as_ref() else { return };
        if let Some(Ok(req)) = portal::timeout(
            RPC_TIMEOUT,
            Box::pin(Proxy::new(conn, portal::DEST, handle, PORTAL_REQUEST_IFACE)),
        )
        .await
        {
            match portal::timeout(RPC_TIMEOUT, req.call::<_, _, ()>("Close", &())).await {
                Some(Ok(())) | Some(Err(_)) | None => {}
            }
        }
    }

    async fn acquire_screensaver(
        session_conn: &mut Option<Connection>,
        app: &str,
        reason: &str,
    ) -> Option<(u32, &'static str)> {
        let conn = ensure_session_conn(session_conn).await?.clone();
        for path in [SCREENSAVER_PRIMARY_PATH, SCREENSAVER_FALLBACK_PATH] {
            if let Some(Ok(proxy)) = portal::timeout(
                RPC_TIMEOUT,
                Box::pin(Proxy::new(&conn, SCREENSAVER_DEST, path, SCREENSAVER_IFACE)),
            )
            .await
                && let Some(Ok(cookie)) = portal::timeout(
                    RPC_TIMEOUT,
                    proxy.call::<_, _, u32>("Inhibit", &(app, reason)),
                )
                .await
            {
                return Some((cookie, path));
            }
        }
        None
    }

    async fn release_screensaver(
        session_conn: &Option<Connection>,
        cookie: u32,
        path: &'static str,
    ) {
        let Some(conn) = session_conn.as_ref() else { return };
        if let Some(Ok(proxy)) = portal::timeout(
            RPC_TIMEOUT,
            Box::pin(Proxy::new(conn, SCREENSAVER_DEST, path, SCREENSAVER_IFACE)),
        )
        .await
        {
            match portal::timeout(RPC_TIMEOUT, proxy.call::<_, _, ()>("UnInhibit", &(cookie,))).await
            {
                Some(Ok(())) | Some(Err(_)) | None => {}
            }
        }
    }

    async fn run_system_worker(rx: async_channel::Receiver<Cmd>) {
        let mut sys_conn: Option<Connection> = None;
        let mut session_conn: Option<Connection> = None;
        let mut active: Option<ActiveSystemHold> = None;
        let mut logged_failure = false;

        while let Ok(mut cmd) = rx.recv().await {
            while let Ok(newer) = rx.try_recv() {
                cmd = newer;
            }
            match cmd {
                Cmd::Acquire { app, reason } => {
                    if active.is_some() {
                        continue;
                    }
                    if let Some(fd) = Box::pin(acquire_logind(&mut sys_conn, &app, &reason)).await {
                        active = Some(ActiveSystemHold::Logind(fd));
                        continue;
                    }
                    if let Some(handle) =
                        Box::pin(acquire_portal(&mut session_conn, KeepAwakeScope::System, &reason)).await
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
                                Box::pin(release_portal(&session_conn, handle)).await;
                            }
                        }
                    }
                }
            }
        }
    }

    async fn run_display_worker(rx: async_channel::Receiver<Cmd>) {
        let mut session_conn: Option<Connection> = None;
        let mut active: Option<ActiveDisplayHold> = None;
        let mut logged_failure = false;

        while let Ok(mut cmd) = rx.recv().await {
            while let Ok(newer) = rx.try_recv() {
                cmd = newer;
            }
            match cmd {
                Cmd::Acquire { app, reason } => {
                    if active.is_some() {
                        continue;
                    }
                    if let Some((cookie, path)) =
                        Box::pin(acquire_screensaver(&mut session_conn, &app, &reason)).await
                    {
                        active = Some(ActiveDisplayHold::ScreenSaver { cookie, path });
                        continue;
                    }
                    if let Some(handle) =
                        Box::pin(acquire_portal(&mut session_conn, KeepAwakeScope::Display, &reason)).await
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
                                Box::pin(release_screensaver(&session_conn, cookie, path)).await;
                            }
                            ActiveDisplayHold::Portal(handle) => {
                                Box::pin(release_portal(&session_conn, handle)).await;
                            }
                        }
                    }
                }
            }
        }
    }

    /// RAII hold contributing one reference to the shared Linux D-Bus inhibitor for its scope.
    pub(crate) struct LinuxGuard {
        scope: KeepAwakeScope,
        active: bool,
    }

    impl LinuxGuard {
        pub(crate) fn acquire_scope(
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
                if tx.try_send(cmd).is_err() {
                    let _effects = step_refcount(&mut state, RefCountEvent::AcquireFailed);
                    return Err("Linux idle-inhibit D-Bus worker closed");
                }
            }
            Ok(Self { scope, active: true })
        }

        pub(crate) fn release(&mut self) {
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
                tx.try_send(Cmd::Release).ok();
            }
        }
    }

    impl Drop for LinuxGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[cfg(test)]
    pub(crate) fn active_counts() -> (usize, usize) {
        let sys = crate::sync::lock_unpoisoned(&SYSTEM_WORKER.state).count();
        let disp = crate::sync::lock_unpoisoned(&DISPLAY_WORKER.state).count();
        (sys, disp)
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(crate) use imp::LinuxGuard;
#[cfg(all(test, target_os = "linux", feature = "dbus"))]
pub(crate) use imp::active_counts;
