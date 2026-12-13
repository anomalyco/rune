//! Connects to the notification portal or FDO daemon and sends notification requests.

use super::{
    DeliveredCallback, PROBE_TIMEOUT, Post, classify_zbus_error, fdo_hints, portal_notification,
    publish_status, timeout,
};
use crate::caught;
use crate::linux_format::{
    BackendStatus, Caps, DbusErrorKind, FdoShown, PortalProbeFallback, PortalShown, ProbeOutcome,
    actions_for, body_for, combine_sandboxed_probe, fdo_expire_timeout, portal_probe_fallback,
};
use std::time::Duration;
use zbus::proxy::SignalStream;
use zbus::{Connection, MatchRule, MessageStream, Proxy, message::Type};

pub(super) const FDO_NAME: &str = "org.freedesktop.Notifications";
const FDO_PATH: &str = "/org/freedesktop/Notifications";
pub(super) const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INTERFACE: &str = "org.freedesktop.portal.Notification";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) enum ActiveBackend {
    None,
    Portal {
        proxy: Proxy<'static>,
        signals: Box<SignalStream<'static>>,
        version: u32,
        shown: PortalShown,
    },
    Fdo {
        proxy: Proxy<'static>,
        signals: Box<MessageStream>,
        caps: Caps,
        shown: FdoShown,
    },
}

async fn connect_portal(
    conn: &Connection,
) -> zbus::Result<(Proxy<'static>, Box<SignalStream<'static>>, u32)> {
    let proxy = Proxy::new(conn, PORTAL_NAME, PORTAL_PATH, PORTAL_INTERFACE).await?;
    let version: u32 = proxy.get_property("version").await?;
    if version == 0 {
        return Err(zbus::Error::Failure("notification portal reported version 0".into()));
    }
    let signals = Box::new(proxy.receive_signal("ActionInvoked").await?);
    Ok((proxy, signals, version))
}

async fn connect_fdo(
    conn: &Connection,
) -> zbus::Result<(Proxy<'static>, Box<MessageStream>, Caps)> {
    let proxy = Proxy::new(conn, FDO_NAME, FDO_PATH, FDO_NAME).await?;
    // One stream for every signal, so `ActivationToken` stays ahead of its `ActionInvoked`;
    // only the server's, so no other peer on the bus can fake a click.
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(FDO_NAME)?
        .interface(FDO_NAME)?
        .path(FDO_PATH)?
        .build();
    let signals = Box::new(MessageStream::for_match_rule(rule, conn, None).await?);
    let caps: Vec<String> = proxy.call("GetCapabilities", &()).await?;
    Ok((proxy, signals, Caps::from_list(&caps)))
}

pub(super) struct ProbeResult {
    pub(super) active: ActiveBackend,
    pub(super) outcome: ProbeOutcome,
    pub(super) portal_denied: bool,
}

pub(super) async fn probe_fdo(conn: &Connection) -> ProbeResult {
    match timeout(PROBE_TIMEOUT, Box::pin(connect_fdo(conn))).await {
        Some(Ok((proxy, signals, caps))) => ProbeResult {
            active: ActiveBackend::Fdo { proxy, signals, caps, shown: FdoShown::new() },
            outcome: ProbeOutcome::Ready,
            portal_denied: false,
        },
        Some(Err(err)) => ProbeResult {
            active: ActiveBackend::None,
            outcome: ProbeOutcome::from_error_kind(classify_zbus_error(&err)),
            portal_denied: false,
        },
        None => ProbeResult {
            active: ActiveBackend::None,
            outcome: ProbeOutcome::Transient,
            portal_denied: false,
        },
    }
}

pub(super) async fn probe_backend(
    conn: &Connection,
    sandboxed: bool,
    portal_shown: Option<PortalShown>,
) -> ProbeResult {
    let mut portal_outcome = None;
    if sandboxed {
        match timeout(PROBE_TIMEOUT, Box::pin(connect_portal(conn))).await {
            Some(Ok((proxy, signals, version))) => {
                return ProbeResult {
                    active: ActiveBackend::Portal {
                        proxy,
                        signals,
                        version,
                        shown: portal_shown.unwrap_or_else(PortalShown::new),
                    },
                    outcome: ProbeOutcome::Ready,
                    portal_denied: false,
                };
            }
            Some(Err(err)) => {
                let kind = classify_zbus_error(&err);
                if portal_probe_fallback(kind) == PortalProbeFallback::ReportDenied {
                    return ProbeResult {
                        active: ActiveBackend::None,
                        outcome: ProbeOutcome::Denied,
                        portal_denied: true,
                    };
                }
                portal_outcome = Some(ProbeOutcome::from_error_kind(kind));
            }
            None => {
                portal_outcome = Some(ProbeOutcome::Transient);
            }
        }
    }
    let mut result = probe_fdo(conn).await;
    if let Some(portal) = portal_outcome {
        result.outcome = combine_sandboxed_probe(portal, result.outcome);
    }
    result
}

fn apply_rpc_error(active: &mut ActiveBackend, portal_denied: &mut bool, kind: DbusErrorKind) {
    match kind {
        DbusErrorKind::AccessDenied => {
            if matches!(active, ActiveBackend::Portal { .. }) {
                *portal_denied = true;
            }
            publish_status(BackendStatus::Denied);
        }
        DbusErrorKind::ServiceUnavailable => {
            *active = ActiveBackend::None;
            publish_status(BackendStatus::Unavailable);
        }
        DbusErrorKind::Other => {}
    }
}

pub(super) async fn handle_post(active: &mut ActiveBackend, portal_denied: &mut bool, post: Post) {
    let outcome = match active {
        ActiveBackend::None => return,
        ActiveBackend::Portal { proxy, version, shown, .. } => {
            let res = {
                let notification = portal_notification(&post.n, *version);
                let args = (post.n.id.as_str(), notification);
                timeout(RPC_TIMEOUT, proxy.call::<_, _, ()>("AddNotification", &args)).await
            };
            match res {
                Some(Ok(())) => {
                    shown.record_with_meta(post.n.id, post.n.group, post.n.title, post.n.info);
                    Some(Ok(()))
                }
                Some(Err(err)) => Some(Err(classify_zbus_error(&err))),
                None => None,
            }
        }
        ActiveBackend::Fdo { proxy, caps, shown, .. } => {
            let res = {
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
                timeout(RPC_TIMEOUT, proxy.call::<_, _, u32>("Notify", &args)).await
            };
            match res {
                Some(Ok(server)) => {
                    shown.record_with_meta(
                        post.n.id,
                        server,
                        post.n.group,
                        post.n.title,
                        post.n.info,
                    );
                    Some(Ok(()))
                }
                Some(Err(err)) => Some(Err(classify_zbus_error(&err))),
                None => None,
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
        Some(Err(kind)) => apply_rpc_error(active, portal_denied, kind),
        None => {}
    }
}

pub(super) async fn handle_remove(
    active: &mut ActiveBackend,
    portal_denied: &mut bool,
    ids: Vec<String>,
) {
    let mut rpc_err = None;
    match active {
        ActiveBackend::None => return,
        ActiveBackend::Portal { proxy, shown, .. } => {
            for id in ids {
                shown.remove(&id);
                if let Some(Err(err)) = timeout(
                    RPC_TIMEOUT,
                    proxy.call::<_, _, ()>("RemoveNotification", &(id.as_str(),)),
                )
                .await
                {
                    let kind = classify_zbus_error(&err);
                    if kind != DbusErrorKind::Other {
                        rpc_err = Some(kind);
                        break;
                    }
                }
            }
        }
        ActiveBackend::Fdo { proxy, shown, .. } => {
            for id in ids {
                if let Some(server) = shown.remove_by_id(&id)
                    && let Some(Err(err)) = timeout(
                        RPC_TIMEOUT,
                        proxy.call::<_, _, ()>("CloseNotification", &(server,)),
                    )
                    .await
                {
                    let kind = classify_zbus_error(&err);
                    if kind != DbusErrorKind::Other {
                        rpc_err = Some(kind);
                        break;
                    }
                }
            }
        }
    }
    if let Some(kind) = rpc_err {
        apply_rpc_error(active, portal_denied, kind);
    }
}

pub(super) async fn handle_remove_group(
    active: &mut ActiveBackend,
    portal_denied: &mut bool,
    group: String,
) {
    let mut rpc_err = None;
    match active {
        ActiveBackend::None => return,
        ActiveBackend::Portal { proxy, shown, .. } => {
            for id in shown.group_ids(&group) {
                match timeout(
                    RPC_TIMEOUT,
                    proxy.call::<_, _, ()>("RemoveNotification", &(id.as_str(),)),
                )
                .await
                {
                    Some(Ok(())) => shown.remove(&id),
                    Some(Err(err)) => {
                        let kind = classify_zbus_error(&err);
                        if kind != DbusErrorKind::Other {
                            rpc_err = Some(kind);
                            break;
                        }
                    }
                    None => {}
                }
            }
        }
        ActiveBackend::Fdo { proxy, shown, .. } => {
            for (id, server) in shown.group_members(&group) {
                match timeout(
                    RPC_TIMEOUT,
                    proxy.call::<_, _, ()>("CloseNotification", &(server,)),
                )
                .await
                {
                    Some(Ok(())) => shown.remove_entry(&id, server),
                    Some(Err(err)) => {
                        let kind = classify_zbus_error(&err);
                        if kind != DbusErrorKind::Other {
                            rpc_err = Some(kind);
                            break;
                        }
                    }
                    None => {}
                }
            }
        }
    }
    if let Some(kind) = rpc_err {
        apply_rpc_error(active, portal_denied, kind);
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
