//! Connects to the notification portal or FDO daemon and sends notification requests.

use super::{
    DeliveredCallback, PROBE_TIMEOUT, Post, classify_dbus_error, fdo_hints, portal_notification,
    publish_interruptions, publish_status,
};
use crate::caught;
use crate::interruptions::{FDO_INHIBITED_PROP, FDO_NOTIFICATIONS_IFACE, from_linux_inhibited};
use crate::linux_format::{
    BackendStatus, Caps, DbusErrorKind, FdoShown, PortalProbeFallback, PortalShown, ProbeOutcome,
    actions_for, body_for, combine_sandboxed_probe, fdo_expire_timeout, portal_alloc_wire_id,
    portal_id_wire, portal_probe_fallback,
};
use rune_dbus::{Connection, Error, MatchRule, SubscriptionId};
use std::time::Duration;

pub(super) const FDO_NAME: &str = FDO_NOTIFICATIONS_IFACE;
const FDO_PATH: &str = "/org/freedesktop/Notifications";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
pub(super) const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INTERFACE: &str = "org.freedesktop.portal.Notification";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) enum ActiveBackend {
    None,
    Portal {
        signals: SubscriptionId,
        owner: Option<String>,
        version: u32,
        shown: PortalShown,
    },
    Fdo {
        signals: SubscriptionId,
        props_signals: Option<SubscriptionId>,
        owner: Option<String>,
        caps: Caps,
        shown: FdoShown,
    },
}

impl ActiveBackend {
    pub(super) fn fdo_owner(&self) -> Option<&str> {
        match self {
            Self::Fdo { owner, .. } => owner.as_deref(),
            Self::None | Self::Portal { .. } => None,
        }
    }

    pub(super) fn portal_owner(&self) -> Option<&str> {
        match self {
            Self::Portal { owner, .. } => owner.as_deref(),
            Self::None | Self::Fdo { .. } => None,
        }
    }
}

pub(super) fn clear_backend(conn: &Connection, active: &mut ActiveBackend) {
    publish_interruptions(None);
    match std::mem::replace(active, ActiveBackend::None) {
        ActiveBackend::None => {}
        ActiveBackend::Portal { signals, .. } => {
            conn.unsubscribe(signals);
        }
        ActiveBackend::Fdo { signals, props_signals, .. } => {
            conn.unsubscribe(signals);
            if let Some(sub) = props_signals {
                conn.unsubscribe(sub);
            }
        }
    }
}

fn query_name_owner(conn: &Connection, bus_name: &str) -> Option<String> {
    conn.call::<_, String>(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetNameOwner",
        &(bus_name,),
        PROBE_TIMEOUT,
    )
    .ok()
    .filter(|owner| !owner.is_empty())
}

fn connect_portal(conn: &Connection) -> rune_dbus::Result<(SubscriptionId, Option<String>, u32)> {
    let version: u32 = conn.get_property(
        PORTAL_NAME,
        PORTAL_PATH,
        PORTAL_INTERFACE,
        "version",
        PROBE_TIMEOUT,
    )?;
    if version == 0 {
        return Err(Error::Protocol("notification portal reported version 0".into()));
    }
    let rule = MatchRule::signal()
        .sender(PORTAL_NAME)
        .path(PORTAL_PATH)
        .interface(PORTAL_INTERFACE)
        .member("ActionInvoked");
    let signals = conn.subscribe(rule, PROBE_TIMEOUT)?;
    let owner = query_name_owner(conn, PORTAL_NAME);
    Ok((signals, owner, version))
}

pub(super) fn query_fdo_inhibited(conn: &Connection) -> Option<bool> {
    conn.get_property::<bool>(FDO_NAME, FDO_PATH, FDO_NAME, FDO_INHIBITED_PROP, PROBE_TIMEOUT)
        .ok()
        .and_then(from_linux_inhibited)
}

struct FdoConnection {
    signals: SubscriptionId,
    props_signals: Option<SubscriptionId>,
    owner: Option<String>,
    caps: Caps,
    interruptions: Option<bool>,
}

fn connect_fdo(conn: &Connection) -> rune_dbus::Result<FdoConnection> {
    // One subscription for every signal, so `ActivationToken` stays ahead of its `ActionInvoked`;
    // only the server's, so no other peer on the bus can fake a click.
    let rule = MatchRule::signal()
        .sender(FDO_NAME)
        .interface(FDO_NAME)
        .path(FDO_PATH);
    let signals = conn.subscribe(rule, PROBE_TIMEOUT)?;
    let caps: Vec<String> = match conn.call(
        Some(FDO_NAME),
        FDO_PATH,
        Some(FDO_NAME),
        "GetCapabilities",
        &(),
        PROBE_TIMEOUT,
    ) {
        Ok(caps) => caps,
        Err(err) => {
            conn.unsubscribe(signals);
            return Err(err);
        }
    };
    let owner = query_name_owner(conn, FDO_NAME);
    // Subscribe before reading `Inhibited` so a toggle during the RPC is never lost. If the
    // subscription is refused (for example by a strict bus proxy), avoid caching a one-shot value
    // that could never be updated.
    let props_rule = MatchRule::signal()
        .sender(FDO_NAME)
        .path(FDO_PATH)
        .interface(DBUS_PROPS_IFACE)
        .member("PropertiesChanged")
        .arg(0, FDO_NAME);
    let (props_signals, interruptions) = match conn.subscribe(props_rule, PROBE_TIMEOUT) {
        Ok(sub) => (Some(sub), query_fdo_inhibited(conn)),
        Err(_) => (None, None),
    };
    Ok(FdoConnection {
        signals,
        props_signals,
        owner,
        caps: Caps::from_list(&caps),
        interruptions,
    })
}

pub(super) struct ProbeResult {
    pub(super) active: ActiveBackend,
    pub(super) outcome: ProbeOutcome,
    pub(super) portal_denied: bool,
}

pub(super) fn probe_fdo(conn: &Connection) -> ProbeResult {
    match connect_fdo(conn) {
        Ok(fdo) => {
            publish_interruptions(fdo.interruptions);
            ProbeResult {
                active: ActiveBackend::Fdo {
                    signals: fdo.signals,
                    props_signals: fdo.props_signals,
                    owner: fdo.owner,
                    caps: fdo.caps,
                    shown: FdoShown::new(),
                },
                outcome: ProbeOutcome::Ready,
                portal_denied: false,
            }
        }
        Err(Error::TimedOut) => ProbeResult {
            active: ActiveBackend::None,
            outcome: ProbeOutcome::Transient,
            portal_denied: false,
        },
        Err(err) => ProbeResult {
            active: ActiveBackend::None,
            outcome: ProbeOutcome::from_error_kind(classify_dbus_error(&err)),
            portal_denied: false,
        },
    }
}

pub(super) fn probe_backend(
    conn: &Connection,
    sandboxed: bool,
    portal_shown: Option<PortalShown>,
) -> ProbeResult {
    let mut portal_outcome = None;
    if sandboxed {
        match connect_portal(conn) {
            Ok((signals, owner, version)) => {
                return ProbeResult {
                    active: ActiveBackend::Portal {
                        signals,
                        owner,
                        version,
                        shown: portal_shown.unwrap_or_else(PortalShown::new),
                    },
                    outcome: ProbeOutcome::Ready,
                    portal_denied: false,
                };
            }
            Err(Error::TimedOut) => {
                portal_outcome = Some(ProbeOutcome::Transient);
            }
            Err(err) => {
                let kind = classify_dbus_error(&err);
                if portal_probe_fallback(kind) == PortalProbeFallback::ReportDenied {
                    return ProbeResult {
                        active: ActiveBackend::None,
                        outcome: ProbeOutcome::Denied,
                        portal_denied: true,
                    };
                }
                portal_outcome = Some(ProbeOutcome::from_error_kind(kind));
            }
        }
    }
    let mut result = probe_fdo(conn);
    if let Some(portal) = portal_outcome {
        result.outcome = combine_sandboxed_probe(portal, result.outcome);
    }
    result
}

fn apply_rpc_error(
    conn: &Connection,
    active: &mut ActiveBackend,
    portal_denied: &mut bool,
    kind: DbusErrorKind,
) {
    match kind {
        DbusErrorKind::AccessDenied => {
            if matches!(active, ActiveBackend::Portal { .. }) {
                *portal_denied = true;
            }
            publish_status(BackendStatus::Denied);
        }
        DbusErrorKind::ServiceUnavailable => {
            clear_backend(conn, active);
            publish_status(BackendStatus::Unavailable);
        }
        DbusErrorKind::Other => {}
    }
}

pub(super) fn handle_post(
    conn: &Connection,
    active: &mut ActiveBackend,
    portal_denied: &mut bool,
    post: Post,
) {
    let outcome = match active {
        ActiveBackend::None => return,
        ActiveBackend::Portal { version, shown, .. } => {
            let wire_id = portal_alloc_wire_id(&post.n.id);
            let notification = portal_notification(&post.n, *version);
            let args = (wire_id.as_str(), notification);
            match conn.call::<_, ()>(
                Some(PORTAL_NAME),
                PORTAL_PATH,
                Some(PORTAL_INTERFACE),
                "AddNotification",
                &args,
                RPC_TIMEOUT,
            ) {
                Ok(()) => {
                    shown.record_wire(
                        wire_id,
                        post.n.id,
                        post.n.group,
                        post.n.title,
                        post.n.info,
                    );
                    Some(Ok(()))
                }
                Err(Error::TimedOut) => None,
                Err(err) => Some(Err(classify_dbus_error(&err))),
            }
        }
        ActiveBackend::Fdo { caps, shown, .. } => {
            let replaces = shown.replaces_id(&post.n.id);
            let actions = actions_for(&post.n, *caps);
            let body = body_for(&post.n.body, *caps);
            let avatar_icon = if post.n.image.is_some() {
                post.n
                    .avatar
                    .as_ref()
                    .and_then(crate::image::resolve_local_file_path)
                    .and_then(|p| p.into_os_string().into_string().ok())
            } else {
                None
            };
            let app_icon = avatar_icon.as_deref().unwrap_or(post.app_icon.as_str());
            let hints = fdo_hints(&post.n, post.desktop_entry.as_deref());
            let expire_timeout = fdo_expire_timeout(post.n.expires_after);
            let args = (
                post.app_name.as_str(),
                replaces,
                app_icon,
                post.n.title.as_str(),
                body.as_str(),
                actions,
                hints,
                expire_timeout,
            );
            match conn.call::<_, u32>(
                Some(FDO_NAME),
                FDO_PATH,
                Some(FDO_NAME),
                "Notify",
                &args,
                RPC_TIMEOUT,
            ) {
                Ok(server) => {
                    shown.record_with_meta(
                        post.n.id,
                        server,
                        post.n.group,
                        post.n.title,
                        post.n.info,
                    );
                    Some(Ok(()))
                }
                Err(Error::TimedOut) => None,
                Err(err) => Some(Err(classify_dbus_error(&err))),
            }
        }
    };
    match outcome {
        Some(Ok(())) => {
            if matches!(active, ActiveBackend::Portal { .. }) {
                *portal_denied = false;
            }
            publish_status(BackendStatus::Ready);
        }
        Some(Err(kind)) => apply_rpc_error(conn, active, portal_denied, kind),
        None => {}
    }
}

pub(super) fn handle_remove(
    conn: &Connection,
    active: &mut ActiveBackend,
    portal_denied: &mut bool,
    ids: Vec<String>,
) {
    let mut rpc_err = None;
    match active {
        ActiveBackend::None => return,
        ActiveBackend::Portal { shown, .. } => {
            for id in ids {
                if id.is_empty() {
                    continue;
                }
                let wire = portal_id_wire(&id);
                let wire_id: &str = &wire;
                shown.remove(wire_id);
                if let Err(err) = conn.call::<_, ()>(
                    Some(PORTAL_NAME),
                    PORTAL_PATH,
                    Some(PORTAL_INTERFACE),
                    "RemoveNotification",
                    &(wire_id,),
                    RPC_TIMEOUT,
                ) && !matches!(err, Error::TimedOut)
                {
                    let kind = classify_dbus_error(&err);
                    if kind != DbusErrorKind::Other {
                        rpc_err = Some(kind);
                        break;
                    }
                }
            }
        }
        ActiveBackend::Fdo { shown, .. } => {
            for id in ids {
                if let Some(server) = shown.remove_by_id(&id)
                    && let Err(err) = conn.call::<_, ()>(
                        Some(FDO_NAME),
                        FDO_PATH,
                        Some(FDO_NAME),
                        "CloseNotification",
                        &(server,),
                        RPC_TIMEOUT,
                    )
                    && !matches!(err, Error::TimedOut)
                {
                    let kind = classify_dbus_error(&err);
                    if kind != DbusErrorKind::Other {
                        rpc_err = Some(kind);
                        break;
                    }
                }
            }
        }
    }
    if let Some(kind) = rpc_err {
        apply_rpc_error(conn, active, portal_denied, kind);
    }
}

pub(super) fn handle_remove_group(
    conn: &Connection,
    active: &mut ActiveBackend,
    portal_denied: &mut bool,
    group: String,
) {
    let mut rpc_err = None;
    match active {
        ActiveBackend::None => return,
        ActiveBackend::Portal { shown, .. } => {
            for id in shown.group_ids(&group) {
                match conn.call::<_, ()>(
                    Some(PORTAL_NAME),
                    PORTAL_PATH,
                    Some(PORTAL_INTERFACE),
                    "RemoveNotification",
                    &(id.as_str(),),
                    RPC_TIMEOUT,
                ) {
                    Ok(()) => shown.remove(&id),
                    Err(Error::TimedOut) => {}
                    Err(err) => {
                        let kind = classify_dbus_error(&err);
                        if kind != DbusErrorKind::Other {
                            rpc_err = Some(kind);
                            break;
                        }
                    }
                }
            }
        }
        ActiveBackend::Fdo { shown, .. } => {
            for (id, server) in shown.group_members(&group) {
                match conn.call::<_, ()>(
                    Some(FDO_NAME),
                    FDO_PATH,
                    Some(FDO_NAME),
                    "CloseNotification",
                    &(server,),
                    RPC_TIMEOUT,
                ) {
                    Ok(()) => shown.remove_entry(&id, server),
                    Err(Error::TimedOut) => {}
                    Err(err) => {
                        let kind = classify_dbus_error(&err);
                        if kind != DbusErrorKind::Other {
                            rpc_err = Some(kind);
                            break;
                        }
                    }
                }
            }
        }
    }
    if let Some(kind) = rpc_err {
        apply_rpc_error(conn, active, portal_denied, kind);
    }
}

pub(super) fn handle_delivered(active: &ActiveBackend, cb: DeliveredCallback) {
    let list = match active {
        ActiveBackend::None => Vec::new(),
        ActiveBackend::Portal { shown, .. } => shown.delivered(),
        ActiveBackend::Fdo { shown, .. } => shown.delivered(),
    };
    caught("a delivered-notifications callback", (), || cb(list));
}