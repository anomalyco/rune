//! Linux system sleep/wake and session-lock watcher over systemd-logind D-Bus
//! (`org.freedesktop.login1.Manager::PrepareForSleep` and the current session's
//! `org.freedesktop.login1.Session` `LockedHint` property). Falls back cleanly to a no-op when
//! the system D-Bus or `org.freedesktop.login1` is unavailable.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rune_dbus::{Connection, MatchRule, ObjectPath, PollSource, SubscriptionId, Value, VarDict, Wakeup, poll_until};

use super::{
    AsyncIdleCache, PowerEmit, linux_mutter_idle_from_ms, linux_screensaver_idle_from_secs,
    map_logind_prepare_for_sleep, step_logind_locked_hint,
};

const LOGIN1_DEST: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const LOGIN1_SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const RPC_TIMEOUT: Duration = Duration::from_secs(10);

const MUTTER_IDLE_DEST: &str = "org.gnome.Mutter.IdleMonitor";
const MUTTER_IDLE_PATH: &str = "/org/gnome/Mutter/IdleMonitor/Core";
const MUTTER_IDLE_IFACE: &str = "org.gnome.Mutter.IdleMonitor";

const SCREENSAVER_DEST: &str = "org.freedesktop.ScreenSaver";
const SCREENSAVER_PRIMARY_PATH: &str = "/org/freedesktop/ScreenSaver";
const SCREENSAVER_FALLBACK_PATH: &str = "/ScreenSaver";
const SCREENSAVER_IFACE: &str = "org.freedesktop.ScreenSaver";

const IDLE_RPC_TIMEOUT: Duration = Duration::from_millis(500);
const IDLE_CACHE_REFRESH: Duration = Duration::from_millis(250);
const IDLE_CACHE_UNAVAILABLE_RETRY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdleBackend {
    Mutter,
    ScreenSaverPrimary,
    ScreenSaverFallback,
}

const ALL_IDLE_BACKENDS: [IdleBackend; 3] = [
    IdleBackend::Mutter,
    IdleBackend::ScreenSaverPrimary,
    IdleBackend::ScreenSaverFallback,
];

struct IdleSession {
    conn: Option<Connection>,
    backend: Option<IdleBackend>,
}

impl IdleSession {
    const fn new() -> Self {
        Self { conn: None, backend: None }
    }

    fn reset(&mut self) {
        if let Some(conn) = self.conn.take() {
            conn.close();
        }
        self.backend = None;
    }
}

enum ProbeOutcome {
    Ok(Duration),
    Unavailable,
    ConnectionLost,
}

fn query_screensaver(conn: &Connection, path: &str) -> ProbeOutcome {
    match conn.call::<_, u32>(
        Some(SCREENSAVER_DEST),
        path,
        Some(SCREENSAVER_IFACE),
        "GetSessionIdleTime",
        &(),
        IDLE_RPC_TIMEOUT,
    ) {
        Ok(secs) => ProbeOutcome::Ok(linux_screensaver_idle_from_secs(secs)),
        Err(err) if err.is_disconnect() => ProbeOutcome::ConnectionLost,
        Err(_) => ProbeOutcome::Unavailable,
    }
}

fn query_backend(conn: &Connection, backend: IdleBackend) -> ProbeOutcome {
    match backend {
        IdleBackend::Mutter => match conn.call::<_, u64>(
            Some(MUTTER_IDLE_DEST),
            MUTTER_IDLE_PATH,
            Some(MUTTER_IDLE_IFACE),
            "GetIdletime",
            &(),
            IDLE_RPC_TIMEOUT,
        ) {
            Ok(ms) => ProbeOutcome::Ok(linux_mutter_idle_from_ms(ms)),
            Err(err) if err.is_disconnect() => ProbeOutcome::ConnectionLost,
            Err(_) => ProbeOutcome::Unavailable,
        },
        IdleBackend::ScreenSaverPrimary => query_screensaver(conn, SCREENSAVER_PRIMARY_PATH),
        IdleBackend::ScreenSaverFallback => query_screensaver(conn, SCREENSAVER_FALLBACK_PATH),
    }
}

fn query_system_idle_time(session: &mut IdleSession) -> Option<Duration> {
    if session.conn.is_none() {
        let conn = Connection::session_timeout(IDLE_RPC_TIMEOUT).ok()?;
        session.conn = Some(conn);
    }
    let conn = session.conn.clone()?;
    let preferred = session.backend;

    if let Some(backend) = preferred {
        match query_backend(&conn, backend) {
            ProbeOutcome::Ok(idle) => return Some(idle),
            ProbeOutcome::Unavailable => {}
            ProbeOutcome::ConnectionLost => {
                session.reset();
                return None;
            }
        }
    }

    for backend in ALL_IDLE_BACKENDS {
        if preferred == Some(backend) {
            continue;
        }
        match query_backend(&conn, backend) {
            ProbeOutcome::Ok(idle) => {
                session.backend = Some(backend);
                return Some(idle);
            }
            ProbeOutcome::Unavailable => {}
            ProbeOutcome::ConnectionLost => {
                session.reset();
                return None;
            }
        }
    }

    session.backend = None;
    None
}

static IDLE_CACHE: OnceLock<AsyncIdleCache> = OnceLock::new();

#[doc(hidden)] pub fn system_idle_time() -> Option<Duration> {
    IDLE_CACHE
        .get_or_init(|| {
            let mut session = IdleSession::new();
            AsyncIdleCache::new(IDLE_CACHE_REFRESH, IDLE_CACHE_UNAVAILABLE_RETRY, move || {
                query_system_idle_time(&mut session)
            })
        })
        .query()
}

struct StopSignal {
    stopped: AtomicBool,
    wakeup: Wakeup,
}

impl StopSignal {
    fn new() -> std::io::Result<Self> {
        Ok(Self { stopped: AtomicBool::new(false), wakeup: Wakeup::new()? })
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wakeup.wake();
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}

/// Background D-Bus watcher for systemd-logind sleep/wake and session-lock events.
/// Dropping signals the wakeup FD so the worker exits without blocking the UI thread.
#[doc(hidden)] pub struct LinuxPowerWatch {
    stop: Arc<StopSignal>,
}

impl Drop for LinuxPowerWatch {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

impl LinuxPowerWatch {
    #[doc(hidden)] pub fn new(emit: PowerEmit) -> Option<Self> {
        let stop = Arc::new(StopSignal::new().ok()?);
        let worker_stop = Arc::clone(&stop);
        let spawned = std::thread::Builder::new()
            .name("rune-power-watch".into())
            .spawn(move || watch(emit, worker_stop));
        spawned.ok().map(|_| Self { stop })
    }
}

fn setup_logind() -> Option<(Connection, SubscriptionId, Option<SubscriptionId>)> {
    let conn = Connection::system_timeout(RPC_TIMEOUT).ok()?;
    let sleep_rule = MatchRule::signal()
        .sender(LOGIN1_DEST)
        .path(LOGIN1_PATH)
        .interface(LOGIN1_MANAGER_IFACE)
        .member("PrepareForSleep");
    let sleep_sub = match conn.subscribe(sleep_rule, RPC_TIMEOUT) {
        Ok(sub) => sub,
        Err(_) => {
            conn.close();
            return None;
        }
    };

    // Session lock/unlock tracking is best-effort: containers or headless scopes may lack a
    // logind session while still receiving system-wide PrepareForSleep signals.
    let session_path: Option<ObjectPath> = conn
        .call(
            Some(LOGIN1_DEST),
            LOGIN1_PATH,
            Some(LOGIN1_MANAGER_IFACE),
            "GetSessionByPID",
            &(std::process::id(),),
            RPC_TIMEOUT,
        )
        .or_else(|_| {
            conn.call(
                Some(LOGIN1_DEST),
                LOGIN1_PATH,
                Some(LOGIN1_MANAGER_IFACE),
                "GetSession",
                &("auto",),
                RPC_TIMEOUT,
            )
        })
        .ok();
    let session_props = session_path.and_then(|path| {
        let rule = MatchRule::signal()
            .sender(LOGIN1_DEST)
            .path(path.as_str())
            .interface(DBUS_PROPS_IFACE)
            .member("PropertiesChanged");
        conn.subscribe(rule, RPC_TIMEOUT).ok()
    });
    Some((conn, sleep_sub, session_props))
}

fn watch(emit: PowerEmit, stop: Arc<StopSignal>) {
    let Some((conn, sleep_sub, session_props)) = setup_logind() else { return };
    let mut last_locked: Option<bool> = None;

    while !stop.is_stopped() {
        while let Some(message) = conn.try_next_signal(sleep_sub) {
            if let Ok(going_to_sleep) = message.decode_body::<bool>() {
                emit(map_logind_prepare_for_sleep(going_to_sleep));
            }
        }
        if let Some(sub) = session_props {
            while let Some(message) = conn.try_next_signal(sub) {
                let Ok((iface, changed, _invalidated)) =
                    message.decode_body::<(String, VarDict, Vec<String>)>()
                else {
                    continue;
                };
                if iface == LOGIN1_SESSION_IFACE
                    && let Some(locked) = changed.get("LockedHint").and_then(Value::as_bool)
                    && let Some(event) = step_logind_locked_hint(&mut last_locked, locked)
                {
                    emit(event);
                }
            }
        }

        let mut sources = [
            PollSource::read(conn.as_fd()),
            PollSource::read(stop.wakeup.as_fd()),
        ];
        if poll_until(&mut sources, None).is_err() || stop.is_stopped() {
            break;
        }
        if sources[0].is_readable() && conn.pump_incoming().is_err() {
            break;
        }
    }
    conn.close();
}
