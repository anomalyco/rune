//! Linux system sleep/wake and session-lock watcher over systemd-logind D-Bus
//! (`org.freedesktop.login1.Manager::PrepareForSleep` and the current session's
//! `org.freedesktop.login1.Session` `LockedHint` property). Falls back cleanly to a no-op when
//! the system D-Bus or `org.freedesktop.login1` is unavailable.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use futures_lite::{FutureExt, StreamExt};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use super::{
    PowerEmit, linux_mutter_idle_from_ms, linux_screensaver_idle_from_secs,
    map_logind_prepare_for_sleep, step_logind_locked_hint,
};
use crate::platform::portal;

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
}

static IDLE_SESSION: Mutex<IdleSession> = Mutex::new(IdleSession::new());

enum ProbeOutcome {
    Ok(Duration),
    Unavailable,
    ConnectionLost,
}

fn is_connection_error(err: &zbus::Error) -> bool {
    matches!(err, zbus::Error::InputOutput(_) | zbus::Error::Connection(_, _))
}

async fn query_screensaver(conn: &Connection, path: &str) -> ProbeOutcome {
    let reply = portal::timeout(
        IDLE_RPC_TIMEOUT,
        conn.call_method(
            Some(SCREENSAVER_DEST),
            path,
            Some(SCREENSAVER_IFACE),
            "GetSessionIdleTime",
            &(),
        ),
    )
    .await;
    match reply {
        Some(Ok(msg)) => match msg.body().deserialize::<u32>() {
            Ok(secs) => ProbeOutcome::Ok(linux_screensaver_idle_from_secs(secs)),
            Err(_) => ProbeOutcome::Unavailable,
        },
        Some(Err(err)) if is_connection_error(&err) => ProbeOutcome::ConnectionLost,
        Some(Err(_)) | None => ProbeOutcome::Unavailable,
    }
}

async fn query_backend(conn: &Connection, backend: IdleBackend) -> ProbeOutcome {
    match backend {
        IdleBackend::Mutter => {
            let reply = portal::timeout(
                IDLE_RPC_TIMEOUT,
                conn.call_method(
                    Some(MUTTER_IDLE_DEST),
                    MUTTER_IDLE_PATH,
                    Some(MUTTER_IDLE_IFACE),
                    "GetIdletime",
                    &(),
                ),
            )
            .await;
            match reply {
                Some(Ok(msg)) => match msg.body().deserialize::<u64>() {
                    Ok(ms) => ProbeOutcome::Ok(linux_mutter_idle_from_ms(ms)),
                    Err(_) => ProbeOutcome::Unavailable,
                },
                Some(Err(err)) if is_connection_error(&err) => ProbeOutcome::ConnectionLost,
                Some(Err(_)) | None => ProbeOutcome::Unavailable,
            }
        }
        IdleBackend::ScreenSaverPrimary => query_screensaver(conn, SCREENSAVER_PRIMARY_PATH).await,
        IdleBackend::ScreenSaverFallback => query_screensaver(conn, SCREENSAVER_FALLBACK_PATH).await,
    }
}

async fn query_system_idle_time() -> Option<Duration> {
    let (cached_conn, preferred) = {
        let session = crate::sync::lock_unpoisoned(&IDLE_SESSION);
        (session.conn.clone(), session.backend)
    };

    let conn = match cached_conn {
        Some(conn) => conn,
        None => {
            let conn = portal::timeout(IDLE_RPC_TIMEOUT, Box::pin(Connection::session()))
                .await?
                .ok()?;
            let mut session = crate::sync::lock_unpoisoned(&IDLE_SESSION);
            session.conn = Some(conn.clone());
            conn
        }
    };

    if let Some(backend) = preferred {
        match query_backend(&conn, backend).await {
            ProbeOutcome::Ok(idle) => return Some(idle),
            ProbeOutcome::Unavailable => {}
            ProbeOutcome::ConnectionLost => {
                let mut session = crate::sync::lock_unpoisoned(&IDLE_SESSION);
                session.conn = None;
                session.backend = None;
                return None;
            }
        }
    }

    for backend in ALL_IDLE_BACKENDS {
        if preferred == Some(backend) {
            continue;
        }
        match query_backend(&conn, backend).await {
            ProbeOutcome::Ok(idle) => {
                let mut session = crate::sync::lock_unpoisoned(&IDLE_SESSION);
                session.backend = Some(backend);
                return Some(idle);
            }
            ProbeOutcome::Unavailable => {}
            ProbeOutcome::ConnectionLost => {
                let mut session = crate::sync::lock_unpoisoned(&IDLE_SESSION);
                session.conn = None;
                session.backend = None;
                return None;
            }
        }
    }

    let mut session = crate::sync::lock_unpoisoned(&IDLE_SESSION);
    session.backend = None;
    None
}

pub(super) fn system_idle_time() -> Option<Duration> {
    async_io::block_on(query_system_idle_time())
}

/// Background D-Bus watcher for systemd-logind sleep/wake and session-lock events.
/// Dropping closes the stop channel so the worker exits without blocking the UI thread.
pub(super) struct LinuxPowerWatch {
    _stop: async_channel::Sender<()>,
}

impl LinuxPowerWatch {
    pub(super) fn new(emit: PowerEmit) -> Option<Self> {
        let (stop_tx, stop_rx) = async_channel::bounded::<()>(1);
        let spawned = std::thread::Builder::new()
            .name("rune-power-watch".into())
            .spawn(move || {
                async_io::block_on(watch(emit, stop_rx));
            });
        spawned.ok().map(|_| Self { _stop: stop_tx })
    }
}

fn bool_value(value: &Value<'_>) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Value(inner) => bool_value(inner),
        _ => None,
    }
}

enum Next {
    Stop,
    Sleep(Option<zbus::Message>),
    SessionProps(Option<zbus::Message>),
}

async fn watch(emit: PowerEmit, stop_rx: async_channel::Receiver<()>) {
    let setup = portal::timeout(RPC_TIMEOUT, async {
        let conn = Connection::system().await.ok()?;
        let manager = Proxy::new(&conn, LOGIN1_DEST, LOGIN1_PATH, LOGIN1_MANAGER_IFACE)
            .await
            .ok()?;
        let sleep_signals = manager.receive_signal("PrepareForSleep").await.ok()?;

        // Session lock/unlock tracking is best-effort: containers or headless scopes may lack a
        // logind session while still receiving system-wide PrepareForSleep signals.
        let session_path: Option<OwnedObjectPath> = match manager
            .call::<_, _, OwnedObjectPath>("GetSessionByPID", &(std::process::id(),))
            .await
        {
            Ok(path) => Some(path),
            Err(_) => manager
                .call::<_, _, OwnedObjectPath>("GetSession", &("auto",))
                .await
                .ok(),
        };
        let session_props = match session_path {
            Some(path) => match Proxy::new(&conn, LOGIN1_DEST, path, DBUS_PROPS_IFACE).await {
                Ok(proxy) => proxy.receive_signal("PropertiesChanged").await.ok(),
                Err(_) => None,
            },
            None => None,
        };
        Some((conn, sleep_signals, session_props))
    })
    .await
    .flatten();

    let Some((_conn, mut sleep_signals, mut session_props)) = setup else { return };
    let mut last_locked: Option<bool> = None;

    loop {
        let next = async {
            stop_rx.recv().await.ok();
            Next::Stop
        }
        .or(async { Next::Sleep(sleep_signals.next().await) })
        .or(async {
            match session_props.as_mut() {
                Some(stream) => Next::SessionProps(stream.next().await),
                None => std::future::pending().await,
            }
        })
        .await;

        match next {
            Next::Stop | Next::Sleep(None) => return,
            Next::Sleep(Some(message)) => {
                if let Ok(going_to_sleep) = message.body().deserialize::<bool>() {
                    emit(map_logind_prepare_for_sleep(going_to_sleep));
                }
            }
            Next::SessionProps(None) => {
                session_props = None;
            }
            Next::SessionProps(Some(message)) => {
                let Ok((iface, changed, _invalidated)) = message
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                if iface == LOGIN1_SESSION_IFACE
                    && let Some(val) = changed.get("LockedHint")
                    && let Some(locked) = bool_value(val)
                    && let Some(event) = step_logind_locked_hint(&mut last_locked, locked)
                {
                    emit(event);
                }
            }
        }
    }
}
