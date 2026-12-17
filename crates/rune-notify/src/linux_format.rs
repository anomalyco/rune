//! Platform-independent Linux notification formatting, backend selection, error classification,
//! owner-change decoding, icon validation, and bounded shown-notification tracking.
//! Compiled on Linux and in tests on every host so formatting, sandbox detection, reconnect state
//! transitions, and eviction run in unit tests without a D-Bus daemon.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::{ACTION, Action, Click, DeliveredNotification, Notification, Permission, TOKEN, Urgency};

/// The action key invoked for a click on the notification itself (both FDO and portal).
pub(crate) const DEFAULT_ACTION: &str = "default";
/// Themeable freedesktop sound name used on `org.freedesktop.Notifications` when sound is enabled.
pub(crate) const FDO_SOUND_NAME: &str = "message-new-instant";
/// Portal v2 `sound` value for the desktop's default notification sound.
pub(crate) const PORTAL_SOUND_DEFAULT: &str = "default";
/// Portal v2 `sound` value for a silent notification.
pub(crate) const PORTAL_SOUND_SILENT: &str = "silent";
/// Minimum `org.freedesktop.portal.Notification` version that accepts v2 keys such as `sound`.
pub(crate) const PORTAL_V2: u32 = 2;
/// Maximum portal notifications kept in memory to pair `ActionInvoked` clicks with user info.
pub(crate) const PORTAL_KEEP: usize = 256;
/// Maximum FDO notifications kept in memory to pair signals and `replaces_id` lookups with user
/// info when a daemon omits `NotificationClosed`.
pub(crate) const FDO_KEEP: usize = 256;
/// Prefix escaping `default`, `app.*`, and `rune.action.*` portal button ids injectively.
const PORTAL_ACTION_PREFIX: &str = "rune.action.";
/// Wire-id prefixes separating untagged (`""`) portal posts from user-tagged ids.
const PORTAL_ANON_ID_PREFIX: &str = "rune-anon:";
const PORTAL_TAG_ID_PREFIX: &str = "rune-id:";
static PORTAL_ANON_SEQ: AtomicU64 = AtomicU64::new(1);
/// Maximum byte length accepted for a freedesktop themed icon name (POSIX filename cap).
const MAX_ICON_NAME_LEN: usize = 255;
/// Maximum byte length accepted for an absolute icon file path or `file:///` URI.
const MAX_ICON_PATH_LEN: usize = 4096;
/// Bare filename extensions that indicate an image or executable file rather than a freedesktop
/// themed icon name.
const NON_THEMED_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".svg", ".svgz", ".xpm", ".ico", ".icns", ".bmp", ".webp", ".gif",
    ".exe",
];

/// Whether the process is running inside a Flatpak sandbox: either `FLATPAK_ID` is non-empty or
/// `/.flatpak-info` exists.
pub(crate) fn in_flatpak(flatpak_id: Option<&OsStr>, flatpak_info_exists: bool) -> bool {
    flatpak_id.is_some_and(|id| !id.is_empty()) || flatpak_info_exists
}

/// Live readiness state of the Linux D-Bus notification backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackendStatus {
    /// A notification backend (portal or FDO) answered and can accept posts.
    Ready,
    /// The session bus, daemon, or portal explicitly denied access (`AccessDenied` / `NotAllowed`).
    Denied,
    /// No notification backend is reachable right now (bus unreachable, no daemon owns the bus
    /// name, probe timed out, or another non-denial D-Bus error occurred).
    Unavailable,
}

impl BackendStatus {
    /// Maps backend status to public [`Permission`].
    pub(crate) const fn permission(self) -> Permission {
        match self {
            Self::Ready => Permission::Allowed,
            Self::Denied => Permission::Denied,
            Self::Unavailable => Permission::Unavailable,
        }
    }

    /// Whether notifications can currently be posted.
    pub(crate) const fn is_available(self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Updates `*slot` to `next` and returns `Some(permission)` when the reported [`Permission`]
/// changed (including the initial transition from `None` to `Some(next)`).
pub(crate) fn apply_status_transition(
    slot: &mut Option<BackendStatus>,
    next: BackendStatus,
) -> Option<Permission> {
    let prev = slot.replace(next);
    let next_perm = next.permission();
    if prev.map(BackendStatus::permission) != Some(next_perm) {
        Some(next_perm)
    } else {
        None
    }
}

/// Classification of a D-Bus error returned by the session bus, `org.freedesktop.Notifications`, or
/// `org.freedesktop.portal.Notification`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DbusErrorKind {
    /// Policy, daemon, or portal explicitly denied access (`Permission::Denied`).
    AccessDenied,
    /// The target service, object, or interface is absent or failed activation
    /// (`Permission::Unavailable`).
    ServiceUnavailable,
    /// Any other transport, timeout, or method error.
    Other,
}

/// Classifies a D-Bus error name string into [`DbusErrorKind`].
pub(crate) fn classify_dbus_error_name(name: &str) -> DbusErrorKind {
    match name {
        "org.freedesktop.DBus.Error.AccessDenied"
        | "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired"
        | "org.freedesktop.portal.Error.NotAllowed" => DbusErrorKind::AccessDenied,
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.UnknownInterface"
        | "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.UnknownObject"
        | "org.freedesktop.DBus.Error.Spawn.ExecFailed"
        | "org.freedesktop.DBus.Error.Spawn.ForkFailed"
        | "org.freedesktop.DBus.Error.Spawn.ChildExited"
        | "org.freedesktop.DBus.Error.Spawn.ChildSignaled"
        | "org.freedesktop.DBus.Error.Spawn.Failed"
        | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound" => DbusErrorKind::ServiceUnavailable,
        _ => DbusErrorKind::Other,
    }
}

/// Maps a D-Bus probe error classification to [`BackendStatus`].
pub(crate) const fn status_from_error_kind(kind: DbusErrorKind) -> BackendStatus {
    match kind {
        DbusErrorKind::AccessDenied => BackendStatus::Denied,
        DbusErrorKind::ServiceUnavailable | DbusErrorKind::Other => BackendStatus::Unavailable,
    }
}

/// How the Flatpak sandbox probe handles a portal connection error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortalProbeFallback {
    /// Portal explicitly denied access; preserve `Permission::Denied` instead of masking it with
    /// an FDO fallback error.
    ReportDenied,
    /// Portal is unavailable or failed with a non-denial error; fall back to FDO.
    TryFdo,
}

pub(crate) const fn portal_probe_fallback(kind: DbusErrorKind) -> PortalProbeFallback {
    match kind {
        DbusErrorKind::AccessDenied => PortalProbeFallback::ReportDenied,
        DbusErrorKind::ServiceUnavailable | DbusErrorKind::Other => PortalProbeFallback::TryFdo,
    }
}

/// Classification of an `org.freedesktop.DBus::NameOwnerChanged(name, old_owner, new_owner)` signal
/// for a watched well-known bus name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerChange {
    /// Signal targets a different bus name, or `old_owner == new_owner`.
    Ignored,
    /// The watched service lost its owner (`new_owner` is empty).
    Lost,
    /// A new owner claimed the watched service where none held it (`old_owner` empty).
    Acquired,
    /// A different owner replaced the previous one (`old_owner` and `new_owner` both non-empty).
    Replaced,
}

pub(crate) fn classify_owner_change(
    name: &str,
    old_owner: &str,
    new_owner: &str,
    expected: &str,
) -> OwnerChange {
    if name != expected || old_owner == new_owner {
        return OwnerChange::Ignored;
    }
    if new_owner.is_empty() {
        OwnerChange::Lost
    } else if old_owner.is_empty() {
        OwnerChange::Acquired
    } else {
        OwnerChange::Replaced
    }
}

/// Doubles `current` reconnect backoff delay, clamping at `max`.
pub(crate) fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

/// Bounded retry parameters for transient Linux D-Bus backend probe timeouts.
pub(crate) const PROBE_RETRY_INITIAL: Duration = Duration::from_secs(1);
pub(crate) const PROBE_RETRY_MAX: Duration = Duration::from_secs(8);
pub(crate) const PROBE_RETRY_MAX_ATTEMPTS: u32 = 5;

/// Outcome of a single portal or FDO backend probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeOutcome { Ready, Denied, ServiceUnavailable, Transient }

impl ProbeOutcome {
    pub(crate) const fn from_error_kind(kind: DbusErrorKind) -> Self {
        match kind {
            DbusErrorKind::AccessDenied => Self::Denied,
            DbusErrorKind::ServiceUnavailable => Self::ServiceUnavailable,
            DbusErrorKind::Other => Self::Transient,
        }
    }
    pub(crate) const fn status(self) -> BackendStatus {
        match self {
            Self::Ready => BackendStatus::Ready,
            Self::Denied => BackendStatus::Denied,
            Self::ServiceUnavailable | Self::Transient => BackendStatus::Unavailable,
        }
    }
}

/// Preserves explicit denial and transient portal timeouts across Flatpak's FDO fallback.
pub(crate) const fn combine_sandboxed_probe(portal: ProbeOutcome, fdo: ProbeOutcome) -> ProbeOutcome {
    match (portal, fdo) {
        (ProbeOutcome::Ready, _) | (_, ProbeOutcome::Ready) => ProbeOutcome::Ready,
        (ProbeOutcome::Denied, _) | (_, ProbeOutcome::Denied) => ProbeOutcome::Denied,
        (ProbeOutcome::Transient, ProbeOutcome::ServiceUnavailable) => ProbeOutcome::Transient,
        (_, outcome) => outcome,
    }
}

/// Ignores FDO owner changes while the portal is active or explicitly denied access.
pub(crate) const fn should_ignore_fdo_owner(portal_active: bool, portal_denied: bool) -> bool { portal_active || portal_denied }

/// Bounded exponential-backoff schedule for retrying transient backend probe timeouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProbeRetry { attempts: u32, max_attempts: u32, next_delay: Duration, max_delay: Duration }

impl ProbeRetry {
    pub(crate) const fn new(initial: Duration, max: Duration, max_attempts: u32) -> Self { Self { attempts: 0, max_attempts, next_delay: initial, max_delay: max } }
    pub(crate) fn on_outcome(&mut self, outcome: ProbeOutcome) -> Option<Duration> {
        if outcome == ProbeOutcome::Transient && self.attempts < self.max_attempts {
            let delay = self.next_delay.min(self.max_delay);
            self.attempts += 1;
            self.next_delay = next_backoff(delay, self.max_delay);
            return Some(delay);
        }
        self.attempts = self.max_attempts;
        None
    }
}

/// Returns whether `name` is a safe freedesktop icon-theme name (for example
/// `dialog-information`, `mail-unread-symbolic`, or `com.example.App`).
///
/// Rejects empty strings, names longer than 255 bytes, control characters, whitespace, path
/// separators (`/` or `\`), URI colons (`:`), leading hyphens or dots, trailing dots, `..`
/// sequences, and bare filenames with common image/executable extensions.
pub(crate) fn is_valid_themed_icon_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_ICON_NAME_LEN {
        return false;
    }
    let Some(first) = name.bytes().next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || name.ends_with('.') || name.contains("..") {
        return false;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
    {
        return false;
    }
    !NON_THEMED_EXTENSIONS.iter().any(|ext| {
        name.len() >= ext.len()
            && name.as_bytes()[name.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
    })
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn has_unsafe_percent_escape(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return true;
            }
            let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) else {
                return true;
            };
            let decoded = (hi << 4) | lo;
            if decoded < 0x20 || decoded == 0x7f || matches!(decoded, b'.' | b'/' | b'\\') {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn has_safe_posix_abs_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() > 1
        && path.len() <= MAX_ICON_PATH_LEN
        && !path.chars().any(char::is_control)
        && !path.contains('\\')
        && path.split('/').all(|seg| seg != "..")
}

/// Resolves the `app_icon` argument for `org.freedesktop.Notifications.Notify` from an
/// identity's optional themed `icon_name` and optional `icon` path.
///
/// - When `icon_name` is `Some`, accepts it if and only if [`is_valid_themed_icon_name`] holds,
///   without consulting the filesystem.
/// - Otherwise when `icon_path` is `Some`:
///   - A valid freedesktop themed icon name is accepted directly without calling `path_exists`.
///   - A safe local `file:///...` URI is accepted (verified via `path_exists` when unescaped).
///   - A safe POSIX absolute path (`/…`) is accepted when `path_exists` returns `true`.
///   - Relative paths, missing files, Windows paths, and non-file URIs resolve to `""`.
pub(crate) fn resolve_fdo_app_icon(
    icon_name: Option<&str>,
    icon_path: Option<&Path>,
    path_exists: impl Fn(&Path) -> bool,
) -> String {
    if let Some(name) = icon_name {
        return if is_valid_themed_icon_name(name) {
            name.to_owned()
        } else {
            String::new()
        };
    }
    let Some(path) = icon_path else {
        return String::new();
    };
    let Some(raw) = path.to_str() else {
        return String::new();
    };
    if is_valid_themed_icon_name(raw) {
        return raw.to_owned();
    }
    if let Some(uri_path) = raw.strip_prefix("file://") {
        if raw.len() <= MAX_ICON_PATH_LEN
            && has_safe_posix_abs_path(uri_path)
            && !has_unsafe_percent_escape(uri_path)
            && (uri_path.contains('%') || path_exists(Path::new(uri_path)))
        {
            return raw.to_owned();
        }
        return String::new();
    }
    if has_safe_posix_abs_path(raw) && path_exists(path) {
        return raw.to_owned();
    }
    String::new()
}

/// What the `org.freedesktop.Notifications` server can do, from `GetCapabilities`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Caps {
    /// Clicks and buttons: without it the notification posts without either.
    pub(crate) actions: bool,
    /// The body is read as a small markup language, so it is escaped.
    pub(crate) markup: bool,
}

impl Caps {
    pub(crate) fn from_list(caps: &[String]) -> Self {
        Caps {
            actions: caps.iter().any(|c| c == "actions"),
            markup: caps.iter().any(|c| c == "body-markup"),
        }
    }
}

/// Sound hint sent to `org.freedesktop.Notifications`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FdoSound {
    /// `suppress-sound: true` (default, silent).
    Suppress,
    /// `sound-name: "<name>"` without `suppress-sound`.
    Name(&'static str),
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn fdo_sound(sound: bool) -> FdoSound {
    if sound { FdoSound::Name(FDO_SOUND_NAME) } else { FdoSound::Suppress }
}

/// Sound hint for `org.freedesktop.Notifications`, forcing silent delivery for [`Urgency::Low`].
pub(crate) const fn fdo_sound_for(sound: bool, urgency: Urgency) -> FdoSound {
    if matches!(urgency, Urgency::Low) || !sound {
        FdoSound::Suppress
    } else {
        FdoSound::Name(FDO_SOUND_NAME)
    }
}

/// Maps [`Urgency`] to the freedesktop.org Desktop Notifications Specification `urgency` hint
/// byte (`0` = low, `1` = normal, `2` = critical).
pub(crate) const fn fdo_urgency(urgency: Urgency) -> u8 {
    match urgency {
        Urgency::Low => 0,
        Urgency::Normal => 1,
        Urgency::TimeSensitive | Urgency::Critical => 2,
    }
}

/// Maps [`Urgency`] to `org.freedesktop.portal.Notification.AddNotification`'s `priority` key
/// (`"low"`, `"normal"`, `"high"`, or `"urgent"`), supported from portal v1 onward.
pub(crate) const fn portal_priority(urgency: Urgency) -> &'static str {
    match urgency {
        Urgency::Low => "low",
        Urgency::Normal => "normal",
        Urgency::TimeSensitive => "high",
        Urgency::Critical => "urgent",
    }
}

/// Maps `Notification::expires_after` to `org.freedesktop.Notifications.Notify`'s
/// `expire_timeout` parameter in milliseconds: `-1` (server default) when omitted or zero, or
/// clamped into `1..=i32::MAX` ms so positive durations never turn into `0` ("never expire").
pub(crate) fn fdo_expire_timeout(expires_after: Option<Duration>) -> i32 {
    crate::image::expiry_millis_i32(expires_after).unwrap_or(-1)
}

/// `sound` entry for `org.freedesktop.portal.Notification.AddNotification`.
///
/// Only emitted when the portal reports `version >= 2`: v1 portals reject unknown keys.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn portal_sound(version: u32, sound: bool) -> Option<&'static str> {
    if version < PORTAL_V2 {
        return None;
    }
    Some(if sound { PORTAL_SOUND_DEFAULT } else { PORTAL_SOUND_SILENT })
}

/// `sound` entry for `org.freedesktop.portal.Notification.AddNotification` gated on `version >= 2`,
/// forcing silent delivery for [`Urgency::Low`].
pub(crate) const fn portal_sound_for(
    version: u32,
    sound: bool,
    urgency: Urgency,
) -> Option<&'static str> {
    if version < PORTAL_V2 {
        return None;
    }
    Some(if matches!(urgency, Urgency::Low) || !sound {
        PORTAL_SOUND_SILENT
    } else {
        PORTAL_SOUND_DEFAULT
    })
}

/// `category` entry for `org.freedesktop.portal.Notification.AddNotification`, gated on portal
/// `version >= 2` because v1 portals reject unknown keys.
pub(crate) fn portal_category(version: u32, group: Option<&str>) -> Option<&str> {
    if version < PORTAL_V2 {
        return None;
    }
    group.filter(|g| !g.is_empty())
}

/// Wire action name for a portal button: prefixes `default`, `app.*`, and `rune.action.*` ids so
/// body clicks stay distinct, `app.*` never D-Bus-activates the app, and decoding is injective.
pub(crate) fn portal_action_wire(id: &str) -> Cow<'_, str> {
    if id == DEFAULT_ACTION || id.starts_with("app.") || id.starts_with(PORTAL_ACTION_PREFIX) { Cow::Owned([PORTAL_ACTION_PREFIX, id].concat()) } else { Cow::Borrowed(id) }
}

/// Restores the Rune button id from a portal `ActionInvoked` action, or `None` for body clicks.
pub(crate) fn portal_action_unwire(wire: &str) -> Option<&str> {
    (wire != DEFAULT_ACTION).then(|| wire.strip_prefix(PORTAL_ACTION_PREFIX).unwrap_or(wire))
}

/// Encodes a non-empty user notification id into an injective portal wire id.
pub(crate) fn portal_id_wire(id: &str) -> Cow<'_, str> {
    if id.starts_with(PORTAL_ANON_ID_PREFIX) || id.starts_with(PORTAL_TAG_ID_PREFIX) { Cow::Owned([PORTAL_TAG_ID_PREFIX, id].concat()) } else { Cow::Borrowed(id) }
}

/// Returns the portal wire id to send for `id`, allocating a unique `rune-anon:<seq>` for `""`.
pub(crate) fn portal_alloc_wire_id(id: &str) -> String {
    if id.is_empty() { format!("{PORTAL_ANON_ID_PREFIX}{}", PORTAL_ANON_SEQ.fetch_add(1, Ordering::Relaxed)) } else { portal_id_wire(id).into_owned() }
}

/// Restores the original user notification id (`""` for anonymous posts) from a portal wire id.
pub(crate) fn portal_id_unwire(wire: &str) -> &str {
    if wire.starts_with(PORTAL_ANON_ID_PREFIX) { "" } else { wire.strip_prefix(PORTAL_TAG_ID_PREFIX).unwrap_or(wire) }
}

/// One serialized button in `org.freedesktop.portal.Notification.AddNotification`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortalButton<'a> {
    pub(crate) label: &'a str,
    pub(crate) action: Cow<'a, str>,
}

/// Structured `AddNotification` payload prior to `rune_dbus::Value` encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortalPayload<'a> {
    pub(crate) id: &'a str,
    pub(crate) title: &'a str,
    pub(crate) body: Option<&'a str>,
    pub(crate) priority: &'static str,
    pub(crate) default_action: &'static str,
    pub(crate) buttons: Vec<PortalButton<'a>>,
    pub(crate) sound: Option<&'static str>,
    pub(crate) category: Option<&'a str>,
}

/// Builds the portal `AddNotification` payload for `n` at portal interface `version`.
///
/// Text boxes (`Action::Reply`) are omitted, matching the `org.freedesktop.Notifications` backend.
/// The body is sent as plain text (`body`), never HTML-escaped.
pub(crate) fn portal_payload(n: &Notification, version: u32) -> PortalPayload<'_> {
    let buttons = n
        .actions
        .iter()
        .filter_map(|action| match action {
            Action::Button { id, label } => Some(PortalButton {
                label: label.as_str(),
                action: portal_action_wire(id),
            }),
            Action::Reply { .. } => None,
        })
        .collect();
    PortalPayload {
        id: &n.id,
        title: &n.title,
        body: (!n.body.is_empty()).then_some(n.body.as_str()),
        priority: portal_priority(n.urgency),
        default_action: DEFAULT_ACTION,
        buttons,
        sound: portal_sound_for(version, n.sound, n.urgency),
        category: portal_category(version, n.group.as_deref()),
    }
}

/// The `Notify` action list: key, label pairs, flattened. A click on the notification itself
/// invokes `default`; each button its own id. Text boxes have no equivalent and are left out.
pub(crate) fn actions_for(n: &Notification, caps: Caps) -> Vec<&str> {
    if !caps.actions {
        return Vec::new();
    }
    let mut list = Vec::with_capacity(2 + 2 * n.actions.len());
    list.extend([DEFAULT_ACTION, ""]);
    for action in &n.actions {
        if let Action::Button { id, label } = action {
            list.extend([id.as_str(), label.as_str()]);
        }
    }
    list
}

/// The body as the FDO server reads it: escaped where it would take it for markup.
pub(crate) fn body_for(body: &str, caps: Caps) -> String {
    if !caps.markup {
        return body.to_owned();
    }
    let mut out = String::with_capacity(body.len());
    for c in body.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// Builds a [`Click`] for `id` with its user info, optional button `action`, and optional `token`.
pub(crate) fn click_with_action(id: &str, info: &[(String, String)], action: Option<&str>, token: Option<String>) -> Click {
    let mut out = Vec::with_capacity(info.len() + 2);
    out.extend_from_slice(info);
    if let Some(action) = action { out.push((ACTION.to_owned(), action.to_owned())); }
    if let Some(token) = token { out.push((TOKEN.to_owned(), token)); }
    Click { id: id.to_owned(), info: out }
}

/// The click for FDO action `key` on notification `id`, mapping `DEFAULT_ACTION` to `None`.
pub(crate) fn click_for(id: &str, info: &[(String, String)], key: &str, token: Option<String>) -> Click {
    click_with_action(id, info, (key != DEFAULT_ACTION).then_some(key), token)
}

#[derive(Debug, PartialEq, Eq)]
struct PortalShownEntry { wire_id: String, id: String, group: Option<String>, title: String, info: Vec<(String, String)> }

/// Bounded map keyed by injective portal `wire_id` holding original metadata and user info.
/// The portal has no `NotificationClosed` signal, so entries are capped to prevent unbounded growth.
#[derive(Debug)]
pub(crate) struct PortalShown { entries: VecDeque<PortalShownEntry>, cap: usize }

impl PortalShown {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn new() -> Self { Self::with_cap(PORTAL_KEEP) }
    pub(crate) fn with_cap(cap: usize) -> Self { Self { entries: VecDeque::new(), cap } }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn record(&mut self, id: String, info: Vec<(String, String)>) -> String {
        self.record_with_meta(id, None, String::new(), info)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn record_with_meta(&mut self, id: String, group: Option<String>, title: String, info: Vec<(String, String)>) -> String {
        let wire_id = portal_alloc_wire_id(&id);
        self.record_wire(wire_id.clone(), id, group, title, info);
        wire_id
    }

    /// Records a posted portal notification under its already-allocated `wire_id`.
    pub(crate) fn record_wire(&mut self, wire_id: String, id: String, group: Option<String>, title: String, info: Vec<(String, String)>) {
        if self.cap == 0 { return; }
        self.entries.retain(|e| e.wire_id != wire_id);
        if self.entries.len() >= self.cap { self.entries.pop_front(); }
        self.entries.push_back(PortalShownEntry { wire_id, id, group, title, info });
    }

    pub(crate) fn remove(&mut self, wire_id: &str) { self.entries.retain(|e| e.wire_id != wire_id); }

    /// Wire ids of tracked notifications in `group` (callers remove each after portal confirms).
    pub(crate) fn group_ids(&self, group: &str) -> Vec<String> {
        self.entries.iter().filter(|e| e.group.as_deref() == Some(group)).map(|e| e.wire_id.clone()).collect()
    }

    /// Lists currently tracked active portal notifications using their original user ids.
    pub(crate) fn delivered(&self) -> Vec<DeliveredNotification> {
        self.entries.iter().map(|e| DeliveredNotification { id: e.id.clone(), group: e.group.clone(), title: e.title.clone() }).collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn info(&self, wire_id: &str) -> &[(String, String)] {
        self.entries.iter().rev().find(|e| e.wire_id == wire_id).map_or(&[], |e| e.info.as_slice())
    }

    /// Builds a [`Click`] for `ActionInvoked(wire_id, ...)`, removing the tracked entry if present.
    pub(crate) fn take_click(&mut self, wire_id: &str, action: Option<&str>, token: Option<String>) -> Click {
        let pos = self.entries.iter().rposition(|e| e.wire_id == wire_id);
        match pos.and_then(|i| self.entries.remove(i)) {
            Some(e) => click_with_action(&e.id, &e.info, action, token),
            None => click_with_action(portal_id_unwire(wire_id), &[], action, token),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct FdoShownEntry {
    id: String,
    server: u32,
    group: Option<String>,
    title: String,
    info: Vec<(String, String)>,
    token: Option<String>,
}

/// Bounded map from posted `org.freedesktop.Notifications` notification id to its server id, user
/// info, and buffered XDG activation token. Evicts the oldest entry deterministically once at
/// capacity so daemons that omit `NotificationClosed` cannot grow memory without bound.
#[derive(Debug)]
pub(crate) struct FdoShown {
    entries: VecDeque<FdoShownEntry>,
    cap: usize,
}

impl FdoShown {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn new() -> Self {
        Self::with_cap(FDO_KEEP)
    }

    pub(crate) fn with_cap(cap: usize) -> Self {
        Self { entries: VecDeque::new(), cap }
    }

    /// Server id to pass as `replaces_id` for `id`, or `0` when untagged (`""`) or not tracked.
    pub(crate) fn replaces_id(&self, id: &str) -> u32 {
        if id.is_empty() {
            return 0;
        }
        self.entries.iter().rev().find(|e| e.id == id).map_or(0, |e| e.server)
    }

    /// Records a posted notification, replacing matching non-empty `id`s and deduplicating any
    /// recycled non-zero `server` id, evicting the oldest entry if already at capacity.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn record(&mut self, id: String, server: u32, info: Vec<(String, String)>) {
        self.record_with_meta(id, server, None, String::new(), info);
    }

    /// Records a posted notification with its optional group key and title.
    pub(crate) fn record_with_meta(
        &mut self,
        id: String,
        server: u32,
        group: Option<String>,
        title: String,
        info: Vec<(String, String)>,
    ) {
        if self.cap == 0 {
            return;
        }
        self.entries
            .retain(|e| (id.is_empty() || e.id != id) && (server == 0 || e.server != server));
        while self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back(FdoShownEntry { id, server, group, title, info, token: None });
    }

    /// Removes `id` (for `CloseNotification`), returning its server id if tagged and tracked.
    pub(crate) fn remove_by_id(&mut self, id: &str) -> Option<u32> {
        if id.is_empty() { return None; }
        let pos = self.entries.iter().rposition(|e| e.id == id)?;
        self.entries.remove(pos).map(|e| e.server)
    }

    /// Returns `(id, server)` pairs for all tracked notifications belonging to `group` without
    /// removing them (callers remove each entry via [`Self::remove_entry`] only after D-Bus
    /// `CloseNotification` succeeds).
    pub(crate) fn group_members(&self, group: &str) -> Vec<(String, u32)> {
        self.entries
            .iter()
            .filter(|e| e.group.as_deref() == Some(group))
            .map(|e| (e.id.clone(), e.server))
            .collect()
    }

    /// Removes the tracked entry matching both `id` and `server` (used after D-Bus
    /// `CloseNotification` succeeds so failed or unattempted group removals stay tracked).
    pub(crate) fn remove_entry(&mut self, id: &str, server: u32) {
        self.entries.retain(|e| !(e.id == id && e.server == server));
    }

    /// Lists currently tracked active FDO notifications.
    pub(crate) fn delivered(&self) -> Vec<DeliveredNotification> {
        self.entries
            .iter()
            .map(|e| DeliveredNotification {
                id: e.id.clone(),
                group: e.group.clone(),
                title: e.title.clone(),
            })
            .collect()
    }

    /// Removes entries associated with `server` (on `NotificationClosed`).
    pub(crate) fn remove_by_server(&mut self, server: u32) {
        self.entries.retain(|e| e.server != server);
    }

    /// Stores the latest XDG `ActivationToken` sent for `server`.
    pub(crate) fn set_token(&mut self, server: u32, token: String) {
        if let Some(entry) = self.entries.iter_mut().rev().find(|e| e.server == server) {
            entry.token = Some(token);
        }
    }

    /// Builds a [`Click`] for `ActionInvoked(server, key)`, consuming any buffered activation
    /// token while keeping the entry until `NotificationClosed`, `remove_by_id`, or eviction.
    pub(crate) fn take_click(&mut self, server: u32, key: &str) -> Option<Click> {
        let entry = self.entries.iter_mut().rev().find(|e| e.server == server)?;
        Some(click_for(&entry.id, &entry.info, key, entry.token.take()))
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
