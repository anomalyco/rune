//! Linux notifications over D-Bus on a dedicated connection and background worker thread:
//! - Inside a Flatpak sandbox (`FLATPAK_ID` or `/.flatpak-info`), uses the XDG Notification
//!   portal (`org.freedesktop.portal.Notification`), gating v2-only keys such as `sound` on
//!   `version >= 2`, and falls back to `org.freedesktop.Notifications` if the portal is
//!   unavailable (preserving `Permission::Denied` when the portal explicitly denies access).
//! - Outside a sandbox, talks directly to `org.freedesktop.Notifications`.
//!
//! All public entry points are non-blocking: the first call spawns the background worker, which
//! observes `org.freedesktop.DBus::NameOwnerChanged` to connect when a daemon starts later,
//! reconnect and re-query `GetCapabilities` when a daemon restarts, and retry session-bus
//! connections with bounded exponential backoff if the bus drops.

use super::linux_format::{
    BackendStatus, Caps, DbusErrorKind, FdoShown, FdoSound, OwnerChange, PortalProbeFallback,
    PortalShown, actions_for, apply_status_transition, body_for, classify_dbus_error_name,
    classify_owner_change, click_for, fdo_sound, in_flatpak, next_backoff, portal_action_unwire,
    portal_payload, portal_probe_fallback, resolve_fdo_app_icon, status_from_error_kind,
};
use super::{Identity, Notification, Permission, caught, deliver, deliver_permission};
use async_channel::{Receiver, Sender, unbounded};
use futures_lite::{FutureExt, StreamExt};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use zbus::proxy::SignalStream;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy, message::Type};

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const FDO_NAME: &str = "org.freedesktop.Notifications";
const FDO_PATH: &str = "/org/freedesktop/Notifications";
const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INTERFACE: &str = "org.freedesktop.portal.Notification";
/// How long a single session-bus connect or backend probe waits before timing out.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_INITIAL: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct RegisteredIdentity {
    id: String,
    name: String,
    app_icon: String,
}

/// Who posts, from `register`: the FDO server shows the name, passes any validated themed icon
/// name or local icon path/URI as `app_icon`, and reads the desktop entry (`<id>.desktop`) hint.
static IDENTITY: Mutex<Option<RegisteredIdentity>> = Mutex::new(None);

pub(crate) fn register(identity: &Identity) {
    let app_icon = resolve_fdo_app_icon(
        identity.icon_name.as_deref(),
        identity.icon.as_deref(),
        Path::exists,
    );
    *IDENTITY.lock().unwrap_or_else(|e| e.into_inner()) = Some(RegisteredIdentity {
        id: identity.id.clone(),
        name: identity.name.clone(),
        app_icon,
    });
}

struct Post {
    n: Notification,
    app_name: String,
    app_icon: String,
    desktop_entry: Option<String>,
}

enum Command {
    Post(Post),
    Remove(Vec<String>),
}

type PermissionCallback = Box<dyn FnOnce(Permission) + Send + 'static>;

#[derive(Default)]
struct SharedState {
    commands: Option<Sender<Command>>,
    status: Option<BackendStatus>,
    waiters: Vec<PermissionCallback>,
}

fn state() -> &'static Mutex<SharedState> {
    static STATE: OnceLock<Mutex<SharedState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(SharedState::default()))
}

fn finish_status_update(
    next: BackendStatus,
    changed: Option<Permission>,
    waiters: Vec<PermissionCallback>,
) {
    let perm = next.permission();
    for cb in waiters {
        caught("a permission callback", (), || cb(perm));
    }
    if let Some(updated) = changed {
        deliver_permission(updated);
    }
}

fn publish_status(next: BackendStatus) {
    let (changed, waiters) = {
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        let changed = apply_status_transition(&mut s.status, next);
        let waiters = std::mem::take(&mut s.waiters);
        (changed, waiters)
    };
    finish_status_update(next, changed, waiters);
}

/// Ensures the background worker is cleared out and any pending waiters resolve if the worker
/// thread exits or unwinds.
struct WorkerGuard;

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let (changed, waiters, next) = {
            let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
            s.commands = None;
            let next = match s.status {
                Some(BackendStatus::Denied) => BackendStatus::Denied,
                _ => BackendStatus::Unavailable,
            };
            let changed = apply_status_transition(&mut s.status, next);
            let waiters = std::mem::take(&mut s.waiters);
            (changed, waiters, next)
        };
        finish_status_update(next, changed, waiters);
    }
}

/// Returns the active command sender, spawning the background D-Bus worker without blocking if no
/// worker is currently running.
fn ensure_started() -> Option<Sender<Command>> {
    let spawn_failed = {
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = s.commands.as_ref()
            && !tx.is_closed()
        {
            return Some(tx.clone());
        }
        let (commands, receiver) = unbounded();
        match std::thread::Builder::new()
            .name("rune-notify".into())
            .spawn(move || async_io::block_on(run(receiver)))
        {
            Ok(_) => {
                s.commands = Some(commands.clone());
                return Some(commands);
            }
            Err(_) => {
                s.commands = None;
                let changed = apply_status_transition(&mut s.status, BackendStatus::Unavailable);
                let waiters = std::mem::take(&mut s.waiters);
                (changed, waiters)
            }
        }
    };
    finish_status_update(BackendStatus::Unavailable, spawn_failed.0, spawn_failed.1);
    None
}

/// Starts the background D-Bus probe and `NameOwnerChanged` observer without blocking.
pub(crate) fn prepare() {
    drop(ensure_started());
}

/// Whether a notification backend is currently ready. Never blocks on D-Bus: kicks off the
/// background worker on first call and reports `false` until a backend answers.
pub(crate) fn available() -> bool {
    if ensure_started().is_none() {
        return false;
    }
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .status
        .is_some_and(BackendStatus::is_available)
}

/// Reports notification permission without blocking the calling thread: if the D-Bus backend has
/// already been probed, answers immediately; otherwise queues `cb` until the background worker's
/// initial probe completes.
pub(crate) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    let resolved = {
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(status) = s.status
            && s.commands.as_ref().is_some_and(|tx| !tx.is_closed())
        {
            Some((cb, status.permission()))
        } else {
            s.waiters.push(Box::new(cb));
            None
        }
    };
    if let Some((cb, perm)) = resolved {
        cb(perm);
        return;
    }
    drop(ensure_started());
}

pub(crate) fn post(n: &Notification) -> bool {
    let Some(commands) = ensure_started() else {
        return false;
    };
    let is_ready = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .status
        .is_some_and(BackendStatus::is_available);
    if !is_ready {
        return false;
    }
    let identity = IDENTITY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (app_name, app_icon, desktop_entry) = match identity {
        Some(id) => (id.name, id.app_icon, Some(id.id)),
        None => (program_name(), String::new(), None),
    };
    commands
        .try_send(Command::Post(Post { n: n.clone(), app_name, app_icon, desktop_entry }))
        .is_ok()
}

pub(crate) fn remove(ids: &[&str]) {
    if let Some(commands) = ensure_started() {
        drop(commands.try_send(Command::Remove(ids.iter().map(|id| (*id).to_owned()).collect())));
    }
}

/// The executable's file name, for a process that never called `register`.
fn program_name() -> String {
    std::env::args_os()
        .next()
        .and_then(|arg| std::path::Path::new(&arg).file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

async fn timeout<T>(limit: Duration, future: impl Future<Output = T>) -> Option<T> {
    async { Some(future.await) }
        .or(async {
            async_io::Timer::after(limit).await;
            None
        })
        .await
}

/// Classifies a `zbus::Error` so `AccessDenied` / portal `NotAllowed` map to `Permission::Denied`
/// instead of `Permission::Unavailable`.
pub(crate) fn classify_zbus_error(err: &zbus::Error) -> DbusErrorKind {
    match err {
        zbus::Error::FDO(fdo) => match **fdo {
            zbus::fdo::Error::AccessDenied(_)
            | zbus::fdo::Error::InteractiveAuthorizationRequired(_) => DbusErrorKind::AccessDenied,
            zbus::fdo::Error::ServiceUnknown(_)
            | zbus::fdo::Error::NameHasNoOwner(_)
            | zbus::fdo::Error::UnknownInterface(_)
            | zbus::fdo::Error::UnknownMethod(_)
            | zbus::fdo::Error::UnknownObject(_)
            | zbus::fdo::Error::SpawnExecFailed(_)
            | zbus::fdo::Error::SpawnForkFailed(_)
            | zbus::fdo::Error::SpawnChildExited(_)
            | zbus::fdo::Error::SpawnChildSignaled(_)
            | zbus::fdo::Error::SpawnFailed(_)
            | zbus::fdo::Error::SpawnServiceNotFound(_) => DbusErrorKind::ServiceUnavailable,
            _ => DbusErrorKind::Other,
        },
        zbus::Error::MethodError(name, _, _) => classify_dbus_error_name(name.as_str()),
        _ => DbusErrorKind::Other,
    }
}

enum ActiveBackend {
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

async fn probe_fdo(conn: &Connection) -> (ActiveBackend, BackendStatus) {
    match timeout(PROBE_TIMEOUT, Box::pin(connect_fdo(conn))).await {
        Some(Ok((proxy, signals, caps))) => (
            ActiveBackend::Fdo { proxy, signals, caps, shown: FdoShown::new() },
            BackendStatus::Ready,
        ),
        Some(Err(err)) => (ActiveBackend::None, status_from_error_kind(classify_zbus_error(&err))),
        None => (ActiveBackend::None, BackendStatus::Unavailable),
    }
}

async fn probe_backend(
    conn: &Connection,
    sandboxed: bool,
    portal_shown: Option<PortalShown>,
) -> (ActiveBackend, BackendStatus) {
    if sandboxed {
        match timeout(PROBE_TIMEOUT, Box::pin(connect_portal(conn))).await {
            Some(Ok((proxy, signals, version))) => {
                return (
                    ActiveBackend::Portal {
                        proxy,
                        signals,
                        version,
                        shown: portal_shown.unwrap_or_else(PortalShown::new),
                    },
                    BackendStatus::Ready,
                );
            }
            Some(Err(err)) => {
                if portal_probe_fallback(classify_zbus_error(&err))
                    == PortalProbeFallback::ReportDenied
                {
                    return (ActiveBackend::None, BackendStatus::Denied);
                }
            }
            None => {}
        }
    }
    probe_fdo(conn).await
}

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
            Wait::Command(Some(_)) => {}
        }
    }
}

async fn run(commands: Receiver<Command>) {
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

enum SessionEvent {
    Command(Option<Command>),
    FdoOwner(Option<zbus::Message>),
    PortalOwner(Option<zbus::Message>),
    PortalSignal(Option<zbus::Message>),
    FdoSignal(Option<zbus::Result<zbus::Message>>),
}

async fn next_backend_event(active: &mut ActiveBackend) -> SessionEvent {
    match active {
        ActiveBackend::None => std::future::pending().await,
        ActiveBackend::Portal { signals, .. } => SessionEvent::PortalSignal(signals.next().await),
        ActiveBackend::Fdo { signals, .. } => SessionEvent::FdoSignal(signals.next().await),
    }
}

fn apply_rpc_error(active: &mut ActiveBackend, kind: DbusErrorKind) {
    match kind {
        DbusErrorKind::AccessDenied => publish_status(BackendStatus::Denied),
        DbusErrorKind::ServiceUnavailable => {
            *active = ActiveBackend::None;
            publish_status(BackendStatus::Unavailable);
        }
        DbusErrorKind::Other => {}
    }
}

async fn handle_post(active: &mut ActiveBackend, post: Post) {
    let outcome = match active {
        ActiveBackend::None => return,
        ActiveBackend::Portal { proxy, version, shown, .. } => {
            let notification = portal_notification(&post.n, *version);
            let args = (post.n.id.as_str(), notification);
            match timeout(RPC_TIMEOUT, proxy.call::<_, _, ()>("AddNotification", &args)).await {
                Some(Ok(())) => {
                    shown.record(post.n.id, post.n.info);
                    Some(Ok(()))
                }
                Some(Err(err)) => Some(Err(classify_zbus_error(&err))),
                None => None,
            }
        }
        ActiveBackend::Fdo { proxy, caps, shown, .. } => {
            let replaces = shown.replaces_id(&post.n.id);
            let actions = actions_for(&post.n, *caps);
            let body = body_for(&post.n.body, *caps);
            let hints = fdo_hints(&post.n, post.desktop_entry.as_deref());
            let args = (
                post.app_name.as_str(),
                replaces,
                post.app_icon.as_str(),
                post.n.title.as_str(),
                body.as_str(),
                actions,
                hints,
                -1i32,
            );
            match timeout(RPC_TIMEOUT, proxy.call::<_, _, u32>("Notify", &args)).await {
                Some(Ok(server)) => {
                    shown.record(post.n.id, server, post.n.info);
                    Some(Ok(()))
                }
                Some(Err(err)) => Some(Err(classify_zbus_error(&err))),
                None => None,
            }
        }
    };
    match outcome {
        Some(Ok(())) => publish_status(BackendStatus::Ready),
        Some(Err(kind)) => apply_rpc_error(active, kind),
        None => {}
    }
}

async fn handle_remove(active: &mut ActiveBackend, ids: Vec<String>) {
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
        apply_rpc_error(active, kind);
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

    let (mut active, initial_status) = Box::pin(probe_backend(&conn, sandboxed, None)).await;
    publish_status(initial_status);
    if fdo_owners.is_none() && portal_owners.is_none() && matches!(active, ActiveBackend::None) {
        return true;
    }

    loop {
        let event = async { SessionEvent::Command(commands.recv().await.ok()) }
            .or(async { SessionEvent::FdoOwner(next_owner_signal(&mut fdo_owners).await) })
            .or(async { SessionEvent::PortalOwner(next_owner_signal(&mut portal_owners).await) })
            .or(next_backend_event(&mut active))
            .await;

        match event {
            SessionEvent::Command(None) => return false,
            SessionEvent::FdoOwner(None)
            | SessionEvent::PortalOwner(None)
            | SessionEvent::PortalSignal(None)
            | SessionEvent::FdoSignal(None) => return true,
            SessionEvent::Command(Some(Command::Post(post))) => Box::pin(handle_post(&mut active, post)).await,
            SessionEvent::Command(Some(Command::Remove(ids))) => Box::pin(handle_remove(&mut active, ids)).await,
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
                        publish_status(BackendStatus::Unavailable);
                    }
                    OwnerChange::Acquired | OwnerChange::Replaced => {
                        {
                            let _prev = std::mem::replace(&mut active, ActiveBackend::None);
                        }
                        let (next_active, next_status) = Box::pin(probe_fdo(&conn)).await;
                        active = next_active;
                        publish_status(next_status);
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
                        if matches!(active, ActiveBackend::Portal { .. }) {
                            {
                                let _prev = std::mem::replace(&mut active, ActiveBackend::None);
                            }
                            let (next_active, next_status) = Box::pin(probe_fdo(&conn)).await;
                            active = next_active;
                            publish_status(next_status);
                        }
                    }
                    OwnerChange::Acquired | OwnerChange::Replaced => {
                        let prev_shown = match std::mem::replace(&mut active, ActiveBackend::None) {
                            ActiveBackend::Portal { shown, .. } => Some(shown),
                            _ => None,
                        };
                        let (next_active, next_status) =
                            Box::pin(probe_backend(&conn, true, prev_shown)).await;
                        active = next_active;
                        publish_status(next_status);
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

/// Builds the FDO `Notify` hints dictionary for `n`.
pub(crate) fn fdo_hints<'a>(
    n: &Notification,
    desktop_entry: Option<&'a str>,
) -> HashMap<&'static str, Value<'a>> {
    let mut hints: HashMap<&'static str, Value<'a>> = HashMap::new();
    match fdo_sound(n.sound) {
        FdoSound::Suppress => {
            hints.insert("suppress-sound", Value::from(true));
        }
        FdoSound::Name(name) => {
            hints.insert("sound-name", Value::from(name));
        }
    }
    if let Some(entry) = desktop_entry {
        hints.insert("desktop-entry", Value::from(entry));
    }
    hints
}

/// Builds the `org.freedesktop.portal.Notification.AddNotification` vardict for `n` at
/// `version`, omitting v2-only keys when `version < 2`.
pub(crate) fn portal_notification<'a>(
    n: &'a Notification,
    version: u32,
) -> HashMap<&'static str, Value<'a>> {
    let payload = portal_payload(n, version);
    let mut map: HashMap<&'static str, Value<'a>> = HashMap::new();
    map.insert("title", Value::from(payload.title));
    if let Some(body) = payload.body {
        map.insert("body", Value::from(body));
    }
    map.insert("default-action", Value::from(payload.default_action));
    if !payload.buttons.is_empty() {
        let buttons: Vec<HashMap<&'static str, Value<'a>>> = payload
            .buttons
            .into_iter()
            .map(|b| {
                let mut button: HashMap<&'static str, Value<'a>> = HashMap::new();
                button.insert("label", Value::from(b.label));
                let action = match b.action {
                    Cow::Borrowed(s) => Value::from(s),
                    Cow::Owned(s) => Value::from(s),
                };
                button.insert("action", action);
                button
            })
            .collect();
        map.insert("buttons", Value::from(buttons));
    }
    if let Some(sound) = payload.sound {
        map.insert("sound", Value::from(sound));
    }
    map
}

/// Extracts the XDG activation token from `org.freedesktop.portal.Notification::ActionInvoked`'s
/// `parameter` (`av`) array, where portal v2 places `platform-data` (`a{sv}`) containing
/// `activation-token` (`s`).
pub(crate) fn portal_activation_token(params: &[OwnedValue]) -> Option<String> {
    for param in params {
        let Ok(cloned) = param.try_clone() else { continue };
        let Ok(map) = HashMap::<String, OwnedValue>::try_from(cloned) else { continue };
        if let Some(token) = map.get("activation-token").and_then(|v| <&str>::try_from(v).ok())
            && !token.is_empty()
        {
            return Some(token.to_owned());
        }
    }
    None
}
