//! Linux notifications over D-Bus on a dedicated connection and background worker thread:
//! - Inside a Flatpak sandbox (`FLATPAK_ID` or `/.flatpak-info`), uses the XDG Notification
//!   portal (`org.freedesktop.portal.Notification`), gating v2-only keys such as `sound` on
//!   `version >= 2`, and falls back to `org.freedesktop.Notifications` if the portal is
//!   unavailable (preserving `Permission::Denied` when the portal explicitly denies access).
//! - Outside a sandbox, talks directly to `org.freedesktop.Notifications`.
//!
//! All public entry points are non-blocking: the first call spawns the background worker, which
//! observes `org.freedesktop.DBus::NameOwnerChanged` to connect when a daemon starts later,
//! reconnect and re-query `GetCapabilities` when a daemon restarts, retries transient probe
//! timeouts and session-bus drops with bounded exponential backoff, and preserves explicit
//! `AccessDenied` without retrying.

mod backend;
mod session;

use crate::linux_format::{
    BackendStatus, DbusErrorKind, FdoSound, apply_status_transition, classify_dbus_error_name,
    fdo_sound_for, fdo_urgency, portal_payload, resolve_fdo_app_icon,
};
use crate::{
    DeliveredNotification, Identity, Notification, NotificationImage, Permission, caught,
    deliver_permission,
};
use async_channel::{Sender, unbounded};
use futures_lite::FutureExt;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use zbus::zvariant::{OwnedValue, StructureBuilder, Value};

/// How long a single session-bus connect or backend probe waits before timing out.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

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

type DeliveredCallback = Box<dyn FnOnce(Vec<DeliveredNotification>) + Send + 'static>;

enum Command {
    Post(Post),
    Remove(Vec<String>),
    RemoveGroup(String),
    Delivered(DeliveredCallback),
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
            .spawn(move || async_io::block_on(session::run(receiver)))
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

pub(crate) fn remove_group(group: &str) {
    if group.is_empty() {
        return;
    }
    if let Some(commands) = ensure_started() {
        drop(commands.try_send(Command::RemoveGroup(group.to_owned())));
    }
}

pub(crate) fn delivered(cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static) {
    let Some(commands) = ensure_started() else {
        caught("a delivered-notifications callback", (), || cb(Vec::new()));
        return;
    };
    if let Err(err) = commands.try_send(Command::Delivered(Box::new(cb))) {
        let cmd = match err {
            async_channel::TrySendError::Full(cmd) | async_channel::TrySendError::Closed(cmd) => cmd,
        };
        if let Command::Delivered(cb) = cmd {
            caught("a delivered-notifications callback", (), || cb(Vec::new()));
        }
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

/// Builds the FDO `Notify` hints dictionary for `n`.
pub(crate) fn fdo_hints<'a>(
    n: &'a Notification,
    desktop_entry: Option<&'a str>,
) -> HashMap<&'static str, Value<'a>> {
    let mut hints: HashMap<&'static str, Value<'a>> = HashMap::new();
    hints.insert("urgency", Value::from(fdo_urgency(n.urgency)));
    match fdo_sound_for(n.sound, n.urgency) {
        FdoSound::Suppress => {
            hints.insert("suppress-sound", Value::from(true));
        }
        FdoSound::Name(name) => {
            hints.insert("sound-name", Value::from(name));
        }
    }
    if let Some(group) = n.group.as_deref().filter(|g| !g.is_empty()) {
        hints.insert("category", Value::from(group));
        hints.insert("x-canonical-private-synchronous", Value::from(group));
    }
    if let Some(entry) = desktop_entry {
        hints.insert("desktop-entry", Value::from(entry));
    }
    if let Some(img) = n.image.as_ref().or(n.avatar.as_ref()) {
        insert_fdo_image_hint(&mut hints, img);
    }
    hints
}

fn insert_fdo_image_hint(
    hints: &mut HashMap<&'static str, Value<'_>>,
    img: &NotificationImage,
) {
    match img {
        NotificationImage::Rgba { width, height, pixels } => {
            if crate::image::validate_rgba(*width, *height, pixels).is_some()
                && let (Ok(w), Ok(h)) = (i32::try_from(*width), i32::try_from(*height))
                && let Some(rowstride) = w.checked_mul(4)
                && let Ok(structure) = StructureBuilder::new()
                    .append_field(Value::from(w))
                    .append_field(Value::from(h))
                    .append_field(Value::from(rowstride))
                    .append_field(Value::from(true))
                    .append_field(Value::from(8i32))
                    .append_field(Value::from(4i32))
                    .append_field(Value::from(pixels.clone()))
                    .build()
            {
                hints.insert("image-data", Value::Structure(structure));
            }
        }
        NotificationImage::Path(_) | NotificationImage::Encoded { .. } => {
            if let Some(path) = crate::image::resolve_local_file_path(img)
                && let Some(path_str) = path.to_str()
            {
                hints.insert("image-path", Value::from(path_str.to_owned()));
            }
        }
    }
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
    map.insert("priority", Value::from(payload.priority));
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
    if let Some(category) = payload.category {
        map.insert("category", Value::from(category));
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
