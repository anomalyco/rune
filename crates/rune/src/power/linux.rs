//! Linux system sleep/wake and session-lock watcher over systemd-logind D-Bus
//! (`org.freedesktop.login1.Manager::PrepareForSleep` and the current session's
//! `org.freedesktop.login1.Session` `LockedHint` property). Falls back cleanly to a no-op when
//! the system D-Bus or `org.freedesktop.login1` is unavailable.

use std::collections::HashMap;
use std::time::Duration;

use futures_lite::{FutureExt, StreamExt};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use super::{PowerEmit, map_logind_prepare_for_sleep, step_logind_locked_hint};
use crate::platform::portal;

const LOGIN1_DEST: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const LOGIN1_SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const RPC_TIMEOUT: Duration = Duration::from_secs(10);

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
            let _ = stop_rx.recv().await;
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
