//! Observes D-Bus owners and dispatches notifications for the lifetime of a session bus.

use super::backend::{
    ActiveBackend, FDO_NAME, PORTAL_NAME, ProbeResult, handle_delivered, handle_post,
    handle_remove, handle_remove_group, probe_backend, probe_fdo,
};
use super::{
    Command, PROBE_TIMEOUT, WorkerGuard, classify_zbus_error, portal_activation_token,
    publish_status, timeout,
};
use crate::linux_format::{
    BackendStatus, OwnerChange, PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS,
    PortalShown, ProbeRetry, classify_owner_change, click_for, in_flatpak, next_backoff,
    portal_action_unwire, should_ignore_fdo_owner, status_from_error_kind,
};
use crate::{caught, deliver};
use async_channel::Receiver;
use futures_lite::{FutureExt, StreamExt};
use std::path::Path;
use std::pin::Pin;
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
            Some(Ok(conn)) => match Box::pin(run_session(&commands, conn, sandboxed)).await {
                SessionExit::Closed => return,
                SessionExit::Reconnect { reset_backoff, publish_unavailable } => {
                    if reset_backoff {
                        backoff = RECONNECT_INITIAL;
                    }
                    if publish_unavailable {
                        publish_status(BackendStatus::Unavailable);
                    }
                }
            },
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

enum SessionExit {
    Closed,
    Reconnect {
        reset_backoff: bool,
        publish_unavailable: bool,
    },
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

type ProbeFuture = Pin<Box<dyn Future<Output = ProbeResult>>>;

enum ProbeState {
    Idle,
    Waiting {
        target: ProbeTarget,
        schedule: ProbeRetry,
        timer: async_io::Timer,
    },
    Running {
        target: ProbeTarget,
        schedule: ProbeRetry,
        future: ProbeFuture,
    },
}

impl ProbeState {
    fn target(&self) -> Option<ProbeTarget> {
        match self {
            Self::Idle => None,
            Self::Waiting { target, .. } | Self::Running { target, .. } => Some(*target),
        }
    }
}

fn default_probe_retry() -> ProbeRetry {
    ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS)
}

fn start_probe(
    conn: &Connection,
    sandboxed: bool,
    target: ProbeTarget,
    portal_shown: Option<PortalShown>,
    schedule: ProbeRetry,
) -> ProbeState {
    let conn = conn.clone();
    let future: ProbeFuture = match target {
        ProbeTarget::Backend => {
            Box::pin(async move { probe_backend(&conn, sandboxed, portal_shown).await })
        }
        ProbeTarget::Fdo => Box::pin(async move { probe_fdo(&conn).await }),
    };
    ProbeState::Running { target, schedule, future }
}

enum ProbeEvent {
    RetryTick,
    Completed(ProbeResult),
}

async fn next_probe_event(probe: &mut ProbeState) -> ProbeEvent {
    match probe {
        ProbeState::Idle => std::future::pending().await,
        ProbeState::Waiting { timer, .. } => {
            timer.await;
            ProbeEvent::RetryTick
        }
        ProbeState::Running { future, .. } => ProbeEvent::Completed(future.await),
    }
}

enum SessionEvent {
    Command(Option<Command>),
    FdoOwner(Option<zbus::Message>),
    PortalOwner(Option<zbus::Message>),
    PortalSignal(Option<zbus::Message>),
    FdoSignal(Option<zbus::Result<zbus::Message>>),
    Probe(ProbeEvent),
}

async fn next_backend_event(active: &mut ActiveBackend) -> SessionEvent {
    match active {
        ActiveBackend::None => std::future::pending().await,
        ActiveBackend::Portal { signals, .. } => SessionEvent::PortalSignal(signals.next().await),
        ActiveBackend::Fdo { signals, .. } => SessionEvent::FdoSignal(signals.next().await),
    }
}

/// Runs one D-Bus session-bus lifetime. Returns [`SessionExit::Closed`] when `commands` closes
/// (worker should exit) and [`SessionExit::Reconnect`] when the bus disconnects or setup fails.
async fn run_session(commands: &Receiver<Command>, conn: Connection, sandboxed: bool) -> SessionExit {
    let bus = match timeout(
        PROBE_TIMEOUT,
        Box::pin(Proxy::new(&conn, DBUS_NAME, DBUS_PATH, DBUS_NAME)),
    )
    .await
    {
        Some(Ok(bus)) => bus,
        Some(Err(err)) => {
            publish_status(status_from_error_kind(classify_zbus_error(&err)));
            return SessionExit::Reconnect { reset_backoff: false, publish_unavailable: false };
        }
        None => {
            publish_status(BackendStatus::Unavailable);
            return SessionExit::Reconnect { reset_backoff: false, publish_unavailable: false };
        }
    };

    // Subscribe to `NameOwnerChanged` before probing so a daemon starting mid-probe is never
    // missed. Inside Flatpak, allow the portal to proceed even if a strict bus proxy blocks one
    // or both owner-watch match rules (transient probe timeouts stay bounded on this connection).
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
            return SessionExit::Reconnect { reset_backoff: false, publish_unavailable: false };
        }
        None => {
            publish_status(BackendStatus::Unavailable);
            return SessionExit::Reconnect { reset_backoff: false, publish_unavailable: false };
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

    let mut active = ActiveBackend::None;
    let mut portal_denied = false;
    let mut probe = start_probe(
        &conn,
        sandboxed,
        ProbeTarget::Backend,
        None,
        default_probe_retry(),
    );

    loop {
        let event = async { SessionEvent::Command(commands.recv().await.ok()) }
            .or(async { SessionEvent::FdoOwner(next_owner_signal(&mut fdo_owners).await) })
            .or(async { SessionEvent::PortalOwner(next_owner_signal(&mut portal_owners).await) })
            .or(next_backend_event(&mut active))
            .or(async { SessionEvent::Probe(next_probe_event(&mut probe).await) })
            .await;

        match event {
            SessionEvent::Command(None) => return SessionExit::Closed,
            SessionEvent::FdoOwner(None)
            | SessionEvent::PortalOwner(None)
            | SessionEvent::PortalSignal(None)
            | SessionEvent::FdoSignal(None) => {
                return SessionExit::Reconnect {
                    reset_backoff: true,
                    publish_unavailable: !portal_denied,
                };
            }
            SessionEvent::Command(Some(Command::Post(post))) => {
                Box::pin(handle_post(&mut active, &mut portal_denied, post)).await;
            }
            SessionEvent::Command(Some(Command::Remove(ids))) => {
                Box::pin(handle_remove(&mut active, &mut portal_denied, ids)).await;
            }
            SessionEvent::Command(Some(Command::RemoveGroup(group))) => {
                Box::pin(handle_remove_group(&mut active, &mut portal_denied, group)).await;
            }
            SessionEvent::Command(Some(Command::Delivered(cb))) => handle_delivered(&active, cb),
            SessionEvent::Probe(ProbeEvent::RetryTick) => {
                let ProbeState::Waiting { target, schedule, .. } =
                    std::mem::replace(&mut probe, ProbeState::Idle)
                else {
                    continue;
                };
                if matches!(active, ActiveBackend::None) {
                    probe = start_probe(&conn, sandboxed, target, None, schedule);
                }
            }
            SessionEvent::Probe(ProbeEvent::Completed(res)) => {
                let ProbeState::Running { target, mut schedule, .. } =
                    std::mem::replace(&mut probe, ProbeState::Idle)
                else {
                    continue;
                };
                active = res.active;
                if target == ProbeTarget::Backend {
                    portal_denied = res.portal_denied;
                }
                if let Some(delay) = schedule.on_outcome(res.outcome) {
                    probe = ProbeState::Waiting {
                        target,
                        schedule,
                        timer: async_io::Timer::after(delay),
                    };
                }
                publish_status(res.outcome.status());
            }
            SessionEvent::FdoOwner(Some(message)) => {
                let Ok((name, old_owner, new_owner)) =
                    message.body().deserialize::<(String, String, String)>()
                else {
                    continue;
                };
                if should_ignore_fdo_owner(
                    matches!(active, ActiveBackend::Portal { .. }),
                    portal_denied,
                ) {
                    continue;
                }
                match classify_owner_change(&name, &old_owner, &new_owner, FDO_NAME) {
                    OwnerChange::Ignored => {}
                    OwnerChange::Lost => {
                        active = ActiveBackend::None;
                        if !sandboxed || probe.target() == Some(ProbeTarget::Fdo) {
                            probe = ProbeState::Idle;
                        }
                        publish_status(BackendStatus::Unavailable);
                    }
                    OwnerChange::Acquired | OwnerChange::Replaced => {
                        let target = if sandboxed && probe.target() == Some(ProbeTarget::Backend) {
                            ProbeTarget::Backend
                        } else {
                            ProbeTarget::Fdo
                        };
                        active = ActiveBackend::None;
                        probe = start_probe(&conn, sandboxed, target, None, default_probe_retry());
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
                        if !portal_denied
                            && (matches!(active, ActiveBackend::Portal { .. })
                                || probe.target() == Some(ProbeTarget::Backend))
                        {
                            active = ActiveBackend::None;
                            probe = start_probe(
                                &conn,
                                sandboxed,
                                ProbeTarget::Fdo,
                                None,
                                default_probe_retry(),
                            );
                        }
                    }
                    OwnerChange::Acquired | OwnerChange::Replaced => {
                        let prev_shown = match std::mem::replace(&mut active, ActiveBackend::None) {
                            ActiveBackend::Portal { shown, .. } => Some(shown),
                            _ => None,
                        };
                        probe = start_probe(
                            &conn,
                            true,
                            ProbeTarget::Backend,
                            prev_shown,
                            default_probe_retry(),
                        );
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
