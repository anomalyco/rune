//! Observes D-Bus owners and dispatches notifications for the lifetime of a session bus.

use super::backend::{
    ActiveBackend, FDO_NAME, PORTAL_NAME, handle_delivered, handle_post, handle_remove,
    handle_remove_group, probe_backend, probe_fdo,
};
use super::{
    Command, PROBE_TIMEOUT, WorkerGuard, classify_zbus_error, portal_activation_token,
    publish_status, timeout,
};
use crate::{caught, deliver};
use crate::linux_format::{
    BackendStatus, OwnerChange, PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS,
    ProbeOutcome, ProbeRetry, classify_owner_change, click_for, in_flatpak, next_backoff,
    portal_action_unwire, status_from_error_kind,
};
use async_channel::Receiver;
use futures_lite::{FutureExt, StreamExt};
use std::path::Path;
use std::time::Duration;
use zbus::proxy::SignalStream;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, Proxy};

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const RECONNECT_INITIAL: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(60);

async fn wait_or_closed(commands: &Receiver<Command>, delay: Duration) -> bool {
    let mut timer = async_io::Timer::after(delay);
    enum Wait {
        Tick,
        Command(Option<Command>),
    }
    loop {
        let step = async {
            (&mut timer).await;
            Wait::Tick
        }
        .or(async { Wait::Command(commands.recv().await.ok()) })
        .await;
        match step {
            Wait::Tick => return true,
            Wait::Command(None) => return false,
            Wait::Command(Some(Command::Delivered(cb))) => {
                caught("a delivered-notifications callback", (), || cb(Vec::new()));
            }
            Wait::Command(Some(_)) => {}
        }
    }
}

pub(super) async fn run(commands: Receiver<Command>) {
    let _guard = WorkerGuard;
    let sandboxed = in_flatpak(
        std::env::var_os("FLATPAK_ID").as_deref(),
        Path::new("/.flatpak-info").exists(),
    );
    let mut backoff = RECONNECT_INITIAL;
    loop {
        if commands.is_closed() {
            return;
        }
        match timeout(PROBE_TIMEOUT, Box::pin(Connection::session())).await {
            Some(Ok(conn)) => {
                backoff = RECONNECT_INITIAL;
                if !Box::pin(run_session(&commands, conn, sandboxed)).await {
                    return;
                }
                publish_status(BackendStatus::Unavailable);
            }
            Some(Err(err)) => {
                publish_status(status_from_error_kind(classify_zbus_error(&err)));
            }
            None => {
                publish_status(BackendStatus::Unavailable);
            }
        }
        if !wait_or_closed(&commands, backoff).await {
            return;
        }
        backoff = next_backoff(backoff, RECONNECT_MAX);
    }
}

async fn next_owner_signal(stream: &mut Option<SignalStream<'static>>) -> Option<zbus::Message> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeTarget {
    Backend,
    Fdo,
}

struct PendingProbeRetry {
    target: ProbeTarget,
    schedule: ProbeRetry,
    timer: async_io::Timer,
}

fn schedule_probe_retry(target: ProbeTarget, outcome: ProbeOutcome) -> Option<PendingProbeRetry> {
    let mut schedule =
        ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS);
    let delay = schedule.on_outcome(outcome)?;
    Some(PendingProbeRetry { target, schedule, timer: async_io::Timer::after(delay) })
}

async fn next_probe_retry(pending: &mut Option<PendingProbeRetry>) {
    match pending {
        Some(retry) => {
            (&mut retry.timer).await;
        }
        None => std::future::pending().await,
    }
}

enum SessionEvent {
    Command(Option<Command>),
    FdoOwner(Option<zbus::Message>),
    PortalOwner(Option<zbus::Message>),
    PortalSignal(Option<zbus::Message>),
    FdoSignal(Option<zbus::Result<zbus::Message>>),
    ProbeRetry,
}

async fn next_backend_event(active: &mut ActiveBackend) -> SessionEvent {
    match active {
        ActiveBackend::None => std::future::pending().await,
        ActiveBackend::Portal { signals, .. } => SessionEvent::PortalSignal(signals.next().await),
        ActiveBackend::Fdo { signals, .. } => SessionEvent::FdoSignal(signals.next().await),
    }
}

/// Runs one D-Bus session-bus lifetime. Returns `false` when `commands` closes (worker should
/// exit) and `true` when the bus disconnects (caller should reconnect with backoff).
async fn run_session(commands: &Receiver<Command>, conn: Connection, sandboxed: bool) -> bool {
    let bus = match timeout(
        PROBE_TIMEOUT,
        Box::pin(Proxy::new(&conn, DBUS_NAME, DBUS_PATH, DBUS_NAME)),
    )
    .await
    {
        Some(Ok(bus)) => bus,
        Some(Err(err)) => {
            publish_status(status_from_error_kind(classify_zbus_error(&err)));
            return true;
        }
        None => {
            publish_status(BackendStatus::Unavailable);
            return true;
        }
    };

    // Subscribe to `NameOwnerChanged` before probing so a daemon starting mid-probe is never
    // missed. Inside Flatpak, allow the portal to proceed even if a strict bus proxy blocks one
    // of the owner-watch match rules.
    let mut fdo_owners = match timeout(
        PROBE_TIMEOUT,
        Box::pin(bus.receive_signal_with_args("NameOwnerChanged", &[(0, FDO_NAME)])),
    )
    .await
    {
        Some(Ok(stream)) => Some(stream),
        Some(Err(_)) | None if sandboxed => None,
        Some(Err(err)) => {
            publish_status(status_from_error_kind(classify_zbus_error(&err)));
            return true;
        }
        None => {
            publish_status(BackendStatus::Unavailable);
            return true;
        }
    };
    let mut portal_owners = if sandboxed {
        timeout(
            PROBE_TIMEOUT,
            Box::pin(bus.receive_signal_with_args("NameOwnerChanged", &[(0, PORTAL_NAME)])),
        )
        .await
        .and_then(Result::ok)
    } else {
        None
    };
    drop(bus);

    let (mut active, initial_outcome) = Box::pin(probe_backend(&conn, sandboxed, None)).await;
    publish_status(initial_outcome.status());
    if fdo_owners.is_none() && portal_owners.is_none() && matches!(active, ActiveBackend::None) {
        return true;
    }
    let mut probe_retry = schedule_probe_retry(ProbeTarget::Backend, initial_outcome);

    loop {
        let event = async { SessionEvent::Command(commands.recv().await.ok()) }
            .or(async { SessionEvent::FdoOwner(next_owner_signal(&mut fdo_owners).await) })
            .or(async { SessionEvent::PortalOwner(next_owner_signal(&mut portal_owners).await) })
            .or(next_backend_event(&mut active))
            .or(async {
                next_probe_retry(&mut probe_retry).await;
                SessionEvent::ProbeRetry
            })
            .await;

        match event {
            SessionEvent::Command(None) => return false,
            SessionEvent::FdoOwner(None)
            | SessionEvent::PortalOwner(None)
            | SessionEvent::PortalSignal(None)
            | SessionEvent::FdoSignal(None) => return true,
            SessionEvent::Command(Some(Command::Post(post))) => Box::pin(handle_post(&mut active, post)).await,
            SessionEvent::Command(Some(Command::Remove(ids))) => Box::pin(handle_remove(&mut active, ids)).await,
            SessionEvent::Command(Some(Command::RemoveGroup(group))) => Box::pin(handle_remove_group(&mut active, group)).await,
            SessionEvent::Command(Some(Command::Delivered(cb))) => handle_delivered(&active, cb),
            SessionEvent::ProbeRetry => {
                let Some(mut retry) = probe_retry.take() else {
                    continue;
                };
                if !matches!(active, ActiveBackend::None) {
                    continue;
                }
                let (next_active, outcome) = match retry.target {
                    ProbeTarget::Backend => Box::pin(probe_backend(&conn, sandboxed, None)).await,
                    ProbeTarget::Fdo => Box::pin(probe_fdo(&conn)).await,
                };
                active = next_active;
                if let Some(delay) = retry.schedule.on_outcome(outcome) {
                    retry.timer = async_io::Timer::after(delay);
                    probe_retry = Some(retry);
                }
                publish_status(outcome.status());
            }
            SessionEvent::FdoOwner(Some(message)) => {
                let Ok((name, old_owner, new_owner)) =
                    message.body().deserialize::<(String, String, String)>()
                else {
                    continue;
                };
                if matches!(active, ActiveBackend::Portal { .. }) {
                    continue;
                }
                match classify_owner_change(&name, &old_owner, &new_owner, FDO_NAME) {
                    OwnerChange::Ignored => {}
                    OwnerChange::Lost => {
                        active = ActiveBackend::None;
                        if !sandboxed
                            || probe_retry
                                .as_ref()
                                .is_some_and(|r| r.target == ProbeTarget::Fdo)
                        {
                            probe_retry = None;
                        }
                        publish_status(BackendStatus::Unavailable);
                    }
                    OwnerChange::Acquired | OwnerChange::Replaced => {
                        {
                            let _prev = std::mem::replace(&mut active, ActiveBackend::None);
                        }
                        let (next_active, outcome) = Box::pin(probe_fdo(&conn)).await;
                        active = next_active;
                        probe_retry = schedule_probe_retry(ProbeTarget::Fdo, outcome);
                        publish_status(outcome.status());
                    }
                }
            }
            SessionEvent::PortalOwner(Some(message)) => {
                let Ok((name, old_owner, new_owner)) =
                    message.body().deserialize::<(String, String, String)>()
                else {
                    continue;
                };
                match classify_owner_change(&name, &old_owner, &new_owner, PORTAL_NAME) {
                    OwnerChange::Ignored => {}
                    OwnerChange::Lost => {
                        if matches!(active, ActiveBackend::Portal { .. })
                            || probe_retry
                                .as_ref()
                                .is_some_and(|r| r.target == ProbeTarget::Backend)
                        {
                            {
                                let _prev = std::mem::replace(&mut active, ActiveBackend::None);
                            }
                            let (next_active, outcome) = Box::pin(probe_fdo(&conn)).await;
                            active = next_active;
                            probe_retry = schedule_probe_retry(ProbeTarget::Fdo, outcome);
                            publish_status(outcome.status());
                        }
                    }
                    OwnerChange::Acquired | OwnerChange::Replaced => {
                        let prev_shown = match std::mem::replace(&mut active, ActiveBackend::None) {
                            ActiveBackend::Portal { shown, .. } => Some(shown),
                            _ => None,
                        };
                        let (next_active, outcome) =
                            Box::pin(probe_backend(&conn, true, prev_shown)).await;
                        active = next_active;
                        probe_retry = schedule_probe_retry(ProbeTarget::Backend, outcome);
                        publish_status(outcome.status());
                    }
                }
            }
            SessionEvent::PortalSignal(Some(message)) => {
                let ActiveBackend::Portal { shown, .. } = &active else {
                    continue;
                };
                let Ok((id, action, params)) =
                    message.body().deserialize::<(String, String, Vec<OwnedValue>)>()
                else {
                    continue;
                };
                let key = portal_action_unwire(&action);
                let token = portal_activation_token(&params);
                deliver(click_for(&id, shown.info(&id), key, token));
            }
            // A message the stream couldn't read; the connection carries on.
            SessionEvent::FdoSignal(Some(Err(_))) => {}
            SessionEvent::FdoSignal(Some(Ok(message))) => {
                let ActiveBackend::Fdo { shown, .. } = &mut active else {
                    continue;
                };
                let header = message.header();
                let body = message.body();
                match header.member().map(|m| m.as_str()) {
                    // Arrives just before the `ActionInvoked` it belongs to; other apps' signals
                    // match none of our tracked server ids.
                    Some("ActivationToken") => {
                        if let Ok((server, token)) = body.deserialize::<(u32, String)>() {
                            shown.set_token(server, token);
                        }
                    }
                    Some("ActionInvoked") => {
                        if let Ok((server, key)) = body.deserialize::<(u32, String)>()
                            && let Some(click) = shown.take_click(server, &key)
                        {
                            deliver(click);
                        }
                    }
                    Some("NotificationClosed") => {
                        if let Ok((server, _reason)) = body.deserialize::<(u32, u32)>() {
                            shown.remove_by_server(server);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
