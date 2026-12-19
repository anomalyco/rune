//! Observes D-Bus owners and dispatches notifications for the lifetime of a session bus.

use super::backend::{
    ActiveBackend, FDO_NAME, PORTAL_NAME, clear_backend, handle_delivered, handle_post,
    handle_remove, handle_remove_group, probe_backend, probe_fdo, query_fdo_inhibited,
};
use super::{
    Command, PROBE_TIMEOUT, WorkerGuard, classify_dbus_error, portal_activation_token,
    publish_interruptions, publish_status,
};
use crate::interruptions::{
    FDO_INHIBITED_PROP, LinuxPropertyUpdate, classify_linux_inhibited_change, from_linux_inhibited,
};
use crate::linux_format::{
    BackendStatus, OwnerChange, PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS,
    PortalShown, ProbeRetry, classify_owner_change, in_flatpak, next_backoff,
    portal_action_unwire, should_ignore_fdo_owner, status_from_error_kind,
};
use crate::{caught, deliver};
use rune_core::time::{Instant, now};
use rune_dbus::{
    Connection, Error, MatchRule, PollSource, TryRecv, Value, VarDict, WakeReceiver, poll_until,
};
use std::path::Path;
use std::time::Duration;

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const RECONNECT_INITIAL: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(60);

fn wait_or_closed(commands: &WakeReceiver<Command>, delay: Duration) -> bool {
    let deadline = now() + delay;
    loop {
        commands.clear_wakeup();
        loop {
            match commands.try_recv() {
                TryRecv::Item(Command::Delivered(cb)) => {
                    caught("a delivered-notifications callback", (), || cb(Vec::new()));
                }
                TryRecv::Item(_) => {}
                TryRecv::Empty => break,
                TryRecv::Closed => return false,
            }
        }
        let mut sources = [PollSource::read(commands.as_fd())];
        match poll_until(&mut sources, Some(deadline)) {
            Ok(false) => return true,
            Ok(true) => continue,
            Err(_) => return false,
        }
    }
}

pub(super) fn run(commands: WakeReceiver<Command>) {
    let _guard = WorkerGuard;
    let sandboxed = in_flatpak(
        rune_core::env::var_os("FLATPAK_ID").as_deref(),
        Path::new("/.flatpak-info").exists(),
    );
    let mut backoff = RECONNECT_INITIAL;
    loop {
        match Connection::session_timeout(PROBE_TIMEOUT) {
            Ok(conn) => match run_session(&commands, &conn, sandboxed) {
                SessionExit::Closed => {
                    conn.close();
                    return;
                }
                SessionExit::Reconnect { reset_backoff, publish_unavailable } => {
                    publish_interruptions(None);
                    conn.close();
                    if reset_backoff {
                        backoff = RECONNECT_INITIAL;
                    }
                    if publish_unavailable {
                        publish_status(BackendStatus::Unavailable);
                    }
                }
            },
            Err(Error::TimedOut) => {
                publish_status(BackendStatus::Unavailable);
            }
            Err(err) => {
                publish_status(status_from_error_kind(classify_dbus_error(&err)));
            }
        }
        if !wait_or_closed(&commands, backoff) {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeTarget {
    Backend,
    Fdo,
}

enum ProbeState {
    Idle,
    Waiting {
        target: ProbeTarget,
        schedule: ProbeRetry,
        deadline: Instant,
    },
}

impl ProbeState {
    fn target(&self) -> Option<ProbeTarget> {
        match self {
            Self::Idle => None,
            Self::Waiting { target, .. } => Some(*target),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Idle => None,
            Self::Waiting { deadline, .. } => Some(*deadline),
        }
    }
}

fn default_probe_retry() -> ProbeRetry {
    ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS)
}

fn execute_probe(
    conn: &Connection,
    sandboxed: bool,
    target: ProbeTarget,
    portal_shown: Option<PortalShown>,
    mut schedule: ProbeRetry,
    active: &mut ActiveBackend,
    portal_denied: &mut bool,
) -> ProbeState {
    clear_backend(conn, active);
    let res = match target {
        ProbeTarget::Backend => probe_backend(conn, sandboxed, portal_shown),
        ProbeTarget::Fdo => probe_fdo(conn),
    };
    *active = res.active;
    if target == ProbeTarget::Backend {
        *portal_denied = res.portal_denied;
    }
    let next = match schedule.on_outcome(res.outcome) {
        Some(delay) => ProbeState::Waiting { target, schedule, deadline: now() + delay },
        None => ProbeState::Idle,
    };
    publish_status(res.outcome.status());
    next
}

/// Returns `true` when a `NameOwnerChanged` transition should trigger clearing or reprobing the
/// backend whose currently connected unique bus owner is `active_owner`.
///
/// Ignores stale `Acquired`/`Replaced` signals emitted while D-Bus auto-activated the exact owner
/// we already connected to (preventing a redundant reprobe that would wipe `FdoShown` entries), as
/// well as stale `Lost` signals naming an older owner.
pub(crate) fn should_apply_owner_change(
    active_owner: Option<&str>,
    old_owner: &str,
    new_owner: &str,
    change: OwnerChange,
) -> bool {
    match change {
        OwnerChange::Ignored => false,
        OwnerChange::Lost => active_owner.is_none_or(|cur| cur == old_owner),
        OwnerChange::Acquired | OwnerChange::Replaced => active_owner != Some(new_owner),
    }
}

fn owner_watch_rule(bus_name: &str) -> MatchRule {
    MatchRule::signal()
        .sender(DBUS_NAME)
        .path(DBUS_PATH)
        .interface(DBUS_NAME)
        .member("NameOwnerChanged")
        .arg(0, bus_name)
}

/// Runs one D-Bus session-bus lifetime. Returns [`SessionExit::Closed`] when `commands` closes
/// (worker should exit) and [`SessionExit::Reconnect`] when the bus disconnects or setup fails.
fn run_session(commands: &WakeReceiver<Command>, conn: &Connection, sandboxed: bool) -> SessionExit {
    // Subscribe to `NameOwnerChanged` before probing so a daemon starting mid-probe is never
    // missed. Inside Flatpak, allow the portal to proceed even if a strict bus proxy blocks one
    // or both owner-watch match rules (transient probe timeouts stay bounded on this connection).
    let fdo_owners = match conn.subscribe(owner_watch_rule(FDO_NAME), PROBE_TIMEOUT) {
        Ok(sub) => Some(sub),
        Err(_) if sandboxed => None,
        Err(Error::TimedOut) => {
            publish_status(BackendStatus::Unavailable);
            return SessionExit::Reconnect { reset_backoff: false, publish_unavailable: false };
        }
        Err(err) => {
            publish_status(status_from_error_kind(classify_dbus_error(&err)));
            return SessionExit::Reconnect { reset_backoff: false, publish_unavailable: false };
        }
    };
    let portal_owners = if sandboxed {
        conn.subscribe(owner_watch_rule(PORTAL_NAME), PROBE_TIMEOUT).ok()
    } else {
        None
    };

    let mut active = ActiveBackend::None;
    let mut portal_denied = false;
    let mut probe = execute_probe(
        conn,
        sandboxed,
        ProbeTarget::Backend,
        None,
        default_probe_retry(),
        &mut active,
        &mut portal_denied,
    );

    loop {
        let mut did_rpc = false;

        // 1. Drain `NameOwnerChanged` BEFORE commands so signals queued during initial D-Bus
        //    auto-activation probing are settled before recording any new posted notifications.
        if let Some(sub) = fdo_owners {
            while let Some(message) = conn.try_next_signal(sub) {
                let Ok((name, old_owner, new_owner)) =
                    message.decode_body::<(String, String, String)>()
                else {
                    continue;
                };
                if should_ignore_fdo_owner(
                    matches!(active, ActiveBackend::Portal { .. }),
                    portal_denied,
                ) {
                    continue;
                }
                let change = classify_owner_change(&name, &old_owner, &new_owner, FDO_NAME);
                if !should_apply_owner_change(active.fdo_owner(), &old_owner, &new_owner, change) {
                    continue;
                }
                match change {
                    OwnerChange::Ignored => {}
                    OwnerChange::Lost => {
                        clear_backend(conn, &mut active);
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
                        did_rpc = true;
                        probe = execute_probe(
                            conn,
                            sandboxed,
                            target,
                            None,
                            default_probe_retry(),
                            &mut active,
                            &mut portal_denied,
                        );
                    }
                }
            }
        }

        if let Some(sub) = portal_owners {
            while let Some(message) = conn.try_next_signal(sub) {
                let Ok((name, old_owner, new_owner)) =
                    message.decode_body::<(String, String, String)>()
                else {
                    continue;
                };
                let change = classify_owner_change(&name, &old_owner, &new_owner, PORTAL_NAME);
                if !should_apply_owner_change(active.portal_owner(), &old_owner, &new_owner, change) {
                    continue;
                }
                match change {
                    OwnerChange::Ignored => {}
                    OwnerChange::Lost => {
                        if !portal_denied
                            && (matches!(active, ActiveBackend::Portal { .. })
                                || probe.target() == Some(ProbeTarget::Backend))
                        {
                            did_rpc = true;
                            probe = execute_probe(
                                conn,
                                sandboxed,
                                ProbeTarget::Fdo,
                                None,
                                default_probe_retry(),
                                &mut active,
                                &mut portal_denied,
                            );
                        }
                    }
                    OwnerChange::Acquired | OwnerChange::Replaced => {
                        let prev_shown = match std::mem::replace(&mut active, ActiveBackend::None) {
                            ActiveBackend::Portal { signals, shown, .. } => {
                                conn.unsubscribe(signals);
                                Some(shown)
                            }
                            ActiveBackend::Fdo { signals, props_signals, .. } => {
                                conn.unsubscribe(signals);
                                if let Some(sub) = props_signals {
                                    conn.unsubscribe(sub);
                                }
                                publish_interruptions(None);
                                None
                            }
                            ActiveBackend::None => None,
                        };
                        did_rpc = true;
                        probe = execute_probe(
                            conn,
                            true,
                            ProbeTarget::Backend,
                            prev_shown,
                            default_probe_retry(),
                            &mut active,
                            &mut portal_denied,
                        );
                    }
                }
            }
        }

        // 2. Drain commands from app threads.
        commands.clear_wakeup();
        loop {
            match commands.try_recv() {
                TryRecv::Item(Command::Post(post)) => {
                    did_rpc = true;
                    handle_post(conn, &mut active, &mut portal_denied, post);
                }
                TryRecv::Item(Command::Remove(ids)) => {
                    did_rpc = true;
                    handle_remove(conn, &mut active, &mut portal_denied, ids);
                }
                TryRecv::Item(Command::RemoveGroup(group)) => {
                    did_rpc = true;
                    handle_remove_group(conn, &mut active, &mut portal_denied, group);
                }
                TryRecv::Item(Command::Delivered(cb)) => handle_delivered(&active, cb),
                TryRecv::Empty => break,
                TryRecv::Closed => return SessionExit::Closed,
            }
        }

        // 3. Drain active backend signals (clicks, activation tokens, closures).
        match &mut active {
            ActiveBackend::None => {}
            ActiveBackend::Portal { signals, shown, .. } => {
                while let Some(message) = conn.try_next_signal(*signals) {
                    let Ok((wire_id, action, params)) =
                        message.decode_body::<(String, String, Vec<Value>)>()
                    else {
                        continue;
                    };
                    let key = portal_action_unwire(&action);
                    let token = portal_activation_token(&params);
                    deliver(shown.take_click(&wire_id, key, token));
                }
            }
            ActiveBackend::Fdo { signals, props_signals, shown, .. } => {
                while let Some(message) = conn.try_next_signal(*signals) {
                    match message.header.member.as_deref() {
                        // Arrives just before the `ActionInvoked` it belongs to; other apps' signals
                        // match none of our tracked server ids.
                        Some("ActivationToken") => {
                            if let Ok((server, token)) = message.decode_body::<(u32, String)>() {
                                shown.set_token(server, token);
                            }
                        }
                        Some("ActionInvoked") => {
                            if let Ok((server, key)) = message.decode_body::<(u32, String)>()
                                && let Some(click) = shown.take_click(server, &key)
                            {
                                deliver(click);
                            }
                        }
                        Some("NotificationClosed") => {
                            if let Ok((server, _reason)) = message.decode_body::<(u32, u32)>() {
                                shown.remove_by_server(server);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(sub) = *props_signals {
                    while let Some(message) = conn.try_next_signal(sub) {
                        let Ok((iface, changed, invalidated)) =
                            message.decode_body::<(String, VarDict, Vec<String>)>()
                        else {
                            continue;
                        };
                        let changed_inhibited =
                            changed.get(FDO_INHIBITED_PROP).and_then(Value::as_bool);
                        match classify_linux_inhibited_change(
                            &iface,
                            changed_inhibited,
                            &invalidated,
                        ) {
                            LinuxPropertyUpdate::Set(inhibited) => {
                                publish_interruptions(from_linux_inhibited(inhibited));
                            }
                            LinuxPropertyUpdate::Invalidated => {
                                did_rpc = true;
                                publish_interruptions(query_fdo_inhibited(conn));
                            }
                            LinuxPropertyUpdate::Unchanged => {}
                        }
                    }
                }
            }
        }

        // 5. Run scheduled probe retry if its deadline has elapsed.
        if let ProbeState::Waiting { deadline, .. } = &probe
            && now() >= *deadline
        {
            let ProbeState::Waiting { target, schedule, .. } =
                std::mem::replace(&mut probe, ProbeState::Idle)
            else {
                unreachable!();
            };
            if matches!(active, ActiveBackend::None) {
                probe = execute_probe(
                    conn,
                    sandboxed,
                    target,
                    None,
                    schedule,
                    &mut active,
                    &mut portal_denied,
                );
            }
            continue;
        }

        // Synchronous probe/command RPCs may have buffered new signals inside `conn`; re-drain
        // before sleeping on `poll(2)`.
        if did_rpc {
            continue;
        }

        // 6. Sleep in `poll(2)` across `[commands, conn]` until work or retry deadline.
        let mut sources = [PollSource::read(commands.as_fd()), PollSource::read(conn.as_fd())];
        match poll_until(&mut sources, probe.deadline()) {
            Ok(_) => {}
            Err(_) => {
                return SessionExit::Reconnect {
                    reset_backoff: true,
                    publish_unavailable: !portal_denied,
                };
            }
        }
        if sources[1].is_readable() && conn.pump_incoming().is_err() {
            return SessionExit::Reconnect {
                reset_backoff: true,
                publish_unavailable: !portal_denied,
            };
        }
    }
}