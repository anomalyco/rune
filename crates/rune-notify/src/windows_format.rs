//! Platform-independent Windows notification helpers: XML 1.0 escaping, permission-error mapping,
//! post gating, WinRT apartment-init balancing, `AppUserModelId` registry value updates, event
//! registration token detachment, and bounded toast click-handler retention. Compiled on Windows
//! and in tests on every host so logic runs deterministically without WinRT or registry mutation.

use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::marker::PhantomData;

use super::{Action, DEFAULT_CLICK_RETENTION, Identity, MAX_CLICK_RETENTION, Notification, Permission, Urgency};

/// Default Windows toast group for notifications without an explicit [`Notification::group`].
pub(crate) const DEFAULT_GROUP: &str = "rune";
/// Namespace prefix for caller-supplied Windows toast groups so user groups (including `"rune"`)
/// never collide with [`DEFAULT_GROUP`].
pub(crate) const USER_GROUP_PREFIX: &str = "g:";
/// Windows caps both `ToastNotification.Tag` and `ToastNotification.Group` at 64 characters.
pub(crate) const TOAST_KEY_MAX: usize = 64;
/// Maximum unhashed character length for a caller-supplied group key once prefixed with
/// [`USER_GROUP_PREFIX`].
const USER_GROUP_MAX: usize = TOAST_KEY_MAX - USER_GROUP_PREFIX.len();
/// The host of a protocol-activated notification link.
pub(crate) const LINK_HOST: &str = "notification";
/// The user-info key a button's arguments carry the notification's id under.
pub(crate) const ARG_ID: &str = "rune.id";

/// Win32/COM `S_OK` (`0x0000_0000`).
pub(crate) const HRESULT_S_OK: i32 = 0;
/// Win32/COM `S_FALSE` (`0x0000_0001`).
pub(crate) const HRESULT_S_FALSE: i32 = 1;
/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)` (`0x8007_0490`), returned by `ToastNotifier::Setting()`
/// when a newly registered `AppUserModelID` has no per-app `Notifications\Settings\<AUMID>` key
/// yet.
pub(crate) const HRESULT_ERROR_NOT_FOUND: i32 = 0x8007_0490_u32 as i32;
/// `RPC_E_CHANGED_MODE` (`0x8001_0106`), returned by `RoInitialize` / `CoInitializeEx` when the
/// calling thread already belongs to an apartment with a different concurrency model.
pub(crate) const HRESULT_RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;

/// Maps an error `HRESULT` from `ToastNotifier::Setting()` to [`Permission`].
///
/// Windows creates `HKCU\...\Notifications\Settings\<AUMID>` lazily on the first toast delivery,
/// so a newly registered sender (fresh install, dev build, or secondary profile) yields
/// `ERROR_NOT_FOUND` (`0x8007_0490`). Because Windows enables notifications by default for a
/// registered `AppUserModelID`, `ERROR_NOT_FOUND` maps to [`Permission::Allowed`] while every
/// other failure maps to [`Permission::Unavailable`].
pub(crate) const fn permission_from_setting_error_code(hr: i32) -> Permission {
    if hr == HRESULT_ERROR_NOT_FOUND {
        Permission::Allowed
    } else {
        Permission::Unavailable
    }
}

/// Outcome of calling `RoInitialize` (or `CoInitializeEx`) on the current thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApartmentInit {
    /// Returned `S_OK` or `S_FALSE` (non-negative `HRESULT`); caller incremented the thread's
    /// apartment reference count and must balance with a matching uninitialize call.
    InitializedNeedsUninit,
    /// Returned `RPC_E_CHANGED_MODE`; the thread already has an active apartment in another
    /// concurrency model, so WinRT calls can proceed and caller must NOT uninitialize.
    AlreadyInitializedOtherMode,
    /// Initialization failed with another error `HRESULT`; WinRT is unavailable and caller must
    /// NOT uninitialize.
    Failed,
}

/// Classifies a `RoInitialize` / `CoInitializeEx` `HRESULT` under COM/WinRT's balancing contract.
pub(crate) const fn classify_apartment_init(hr: i32) -> ApartmentInit {
    if hr >= 0 {
        ApartmentInit::InitializedNeedsUninit
    } else if hr == HRESULT_RPC_E_CHANGED_MODE {
        ApartmentInit::AlreadyInitializedOtherMode
    } else {
        ApartmentInit::Failed
    }
}

/// RAII guard that runs `uninit` on drop only when the matching apartment initialization returned
/// `S_OK` or `S_FALSE` (non-negative `HRESULT`).
///
/// `!Send` via `PhantomData<*const ()>` so uninitialization always runs on the thread that
/// initialized the apartment.
#[must_use = "dropping the apartment guard immediately uninitializes the WinRT apartment"]
pub(crate) struct ApartmentGuard<F: FnOnce()> {
    uninit: Option<F>,
    _not_send: PhantomData<*const ()>,
}

impl<F: FnOnce()> ApartmentGuard<F> {
    /// Enters the calling thread's apartment via `init` (returning a raw `HRESULT` value) and
    /// schedules `uninit` on drop only for `S_OK` / `S_FALSE`.
    ///
    /// Returns `Some` with no teardown callback on `RPC_E_CHANGED_MODE`, and `None` on any other
    /// failure `HRESULT`.
    pub(crate) fn enter(init: impl FnOnce() -> i32, uninit: F) -> Option<Self> {
        match classify_apartment_init(init()) {
            ApartmentInit::InitializedNeedsUninit => Some(Self {
                uninit: Some(uninit),
                _not_send: PhantomData,
            }),
            ApartmentInit::AlreadyInitializedOtherMode => Some(Self {
                uninit: None,
                _not_send: PhantomData,
            }),
            ApartmentInit::Failed => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn needs_uninit(&self) -> bool {
        self.uninit.is_some()
    }
}

impl<F: FnOnce()> Drop for ApartmentGuard<F> {
    fn drop(&mut self) {
        if let Some(uninit) = self.uninit.take() {
            uninit();
        }
    }
}

/// Returns the display name recorded for `identity`, falling back to `identity.id` when empty.
pub(crate) fn display_name(identity: &Identity) -> &str {
    if identity.name.is_empty() {
        identity.id.as_str()
    } else {
        identity.name.as_str()
    }
}

/// Writes `DisplayName` and, when `identity.icon` is `Some`, updates `IconUri`.
///
/// When `identity.icon` is `None`, any existing `IconUri` registry value (for example one written
/// by an installer) is left untouched instead of being removed.
pub(crate) fn write_app_id_values<E>(
    identity: &Identity,
    mut set_string: impl FnMut(&str, &str) -> Result<(), E>,
    format_err: impl Fn(&str, E) -> String,
) -> Result<(), String> {
    set_string("DisplayName", display_name(identity)).map_err(|e| format_err("DisplayName", e))?;
    if let Some(icon) = &identity.icon {
        let uri = icon.to_string_lossy();
        set_string("IconUri", uri.as_ref()).map_err(|e| format_err("IconUri", e))?;
    }
    Ok(())
}

/// Minimum configurable Windows toast click-handler retention cap.
const MIN_CLICK_RETENTION: usize = 1;

/// Returns whether `post()` should proceed to `ToastNotifier::Show` for the mapped [`Permission`]
/// from `ToastNotifier::Setting()`.
///
/// Only `Allowed` (including `ERROR_NOT_FOUND` for freshly registered `AppUserModelID`s that have
/// no per-app settings key yet) and `Provisional` proceed; `Denied` and `Unavailable` return
/// `false` so callers can distinguish suppressed notifications from delivered ones.
pub(crate) const fn should_post_for_permission(permission: Permission) -> bool {
    permission.is_allowed()
}

/// Returns whether `c` is a legal XML 1.0 `Char` (W3C XML 1.0 §2.2:
/// `#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`).
///
/// Rust `char` already excludes UTF-16 surrogates (`U+D800..=U+DFFF`) and code points above
/// `U+10FFFF`, leaving illegal C0 controls (below `0x20` except `\t`, `\n`, `\r`) and the BMP
/// noncharacters `U+FFFE` and `U+FFFF`.
pub(crate) const fn is_xml_1_0_char(c: char) -> bool {
    matches!(
        c as u32,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x1_0000..=0x10_FFFF
    )
}

/// Zero-allocation `Display` adapter that XML-escapes text for Windows Toast elements and
/// attributes while stripping XML 1.0 illegal characters and DEL/C1 controls.
pub(crate) struct XmlEscaped<'a>(pub(crate) &'a str);

impl fmt::Display for XmlEscaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Kept characters are written as whole runs; only an escape or a stripped character
        // breaks a run, so plain text costs one `write_str` instead of one `write_char` each.
        let s = self.0;
        let mut start = 0;
        for (i, c) in s.char_indices() {
            let replacement = match c {
                '&' => "&amp;",
                '<' => "&lt;",
                '>' => "&gt;",
                '"' => "&quot;",
                '\'' => "&apos;",
                c if is_xml_1_0_char(c) && (!c.is_control() || matches!(c, '\t' | '\n' | '\r')) => continue,
                _ => "",
            };
            f.write_str(&s[start..i])?;
            f.write_str(replacement)?;
            start = i + c.len_utf8();
        }
        f.write_str(&s[start..])
    }
}

/// Escapes text for Windows Toast XML elements and attributes, stripping XML 1.0 illegal
/// characters (`U+FFFE`, `U+FFFF`, and illegal C0 controls) as well as DEL / C1 control characters
/// (`U+007F..=U+009F`), while preserving `\t`, `\n`, and `\r`.
#[cfg(test)]
pub(crate) fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    write!(out, "{}", XmlEscaped(s)).ok();
    out
}

fn hash_toast_key(raw: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Deterministic Windows toast tag key: returns `raw` verbatim when it is at most
/// [`TOAST_KEY_MAX`] characters, otherwise returns a 16-character hex digest matching the
/// pre-existing `DefaultHasher` encoding so upgrades can still cancel previously delivered
/// >64-character toasts by original id.
pub(crate) fn toast_key(raw: &str) -> String {
    // At most `TOAST_KEY_MAX` bytes is at most `TOAST_KEY_MAX` chars; past that, stop counting at
    // the first char beyond the limit instead of walking the whole id.
    if raw.len() <= TOAST_KEY_MAX || raw.chars().nth(TOAST_KEY_MAX).is_none() {
        return raw.to_owned();
    }
    hash_toast_key(raw)
}

/// Maps an optional [`Notification::group`] to the Windows `ToastNotification.Group` string:
/// ungrouped notifications use [`DEFAULT_GROUP`] (`"rune"`), while non-empty user groups are
/// namespaced with [`USER_GROUP_PREFIX`] (`"g:"`) so a caller group named `"rune"` never
/// collides with ungrouped notifications.
pub(crate) fn toast_group(group: Option<&str>) -> String {
    match group.filter(|g| !g.is_empty()) {
        Some(g) => {
            if g.len() <= USER_GROUP_MAX || g.chars().nth(USER_GROUP_MAX).is_none() {
                [USER_GROUP_PREFIX, g].concat()
            } else {
                format!("{USER_GROUP_PREFIX}{}", hash_toast_key(g))
            }
        }
        None => DEFAULT_GROUP.to_owned(),
    }
}

/// Maps a Windows `ToastNotification.Group` string read from `ToastNotificationHistory` back to
/// an optional group key, treating empty strings and [`DEFAULT_GROUP`] as ungrouped and
/// stripping [`USER_GROUP_PREFIX`] from namespaced user groups.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn group_from_toast(raw: &str) -> Option<String> {
    if raw.is_empty() || raw == DEFAULT_GROUP {
        return None;
    }
    let name = raw.strip_prefix(USER_GROUP_PREFIX).unwrap_or(raw);
    (!name.is_empty()).then(|| name.to_owned())
}

/// Maps [`Urgency`] to the Windows Toast XML `<toast scenario="...">` attribute value, or `None`
/// for the default scenario.
pub(crate) const fn toast_scenario(urgency: Urgency) -> Option<&'static str> {
    match urgency {
        Urgency::Low | Urgency::Normal => None,
        Urgency::TimeSensitive | Urgency::Critical => Some("urgent"),
    }
}

/// Whether a Windows toast emits `<audio silent="true"/>`.
pub(crate) const fn toast_is_silent(sound: bool, urgency: Urgency) -> bool {
    matches!(urgency, Urgency::Low) || !sound
}

fn push_percent(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
}

/// Appends user info as `key=value&key=value`, each part percent-encoded.
pub(crate) fn encode_args_into(out: &mut String, info: &[(String, String)], extra: &[(&str, &str)]) {
    let mut first = true;
    for (k, v) in info
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(extra.iter().copied())
    {
        if !first {
            out.push('&');
        }
        first = false;
        push_percent(out, k);
        out.push('=');
        push_percent(out, v);
    }
}

fn write_protocol_link(out: &mut String, scheme: &str, n: &Notification) {
    out.push_str(scheme);
    out.push_str("://");
    out.push_str(LINK_HOST);
    out.push('/');
    push_percent(out, &n.id);
    out.push('?');
    encode_args_into(out, &n.info, &[]);
}

/// Appends optional `<image>` elements for avatar (`appLogoOverride` with circular crop hint) and
/// inline/hero picture (`hero`) inside a Windows `<binding template="ToastGeneric">`.
///
/// Both URIs are XML-attribute-escaped through [`XmlEscaped`] so quotes, ampersands, angle
/// brackets, and illegal XML 1.0 control characters cannot inject attributes or elements.
pub(crate) fn write_toast_images(
    out: &mut String,
    avatar_uri: Option<&str>,
    image_uri: Option<&str>,
) {
    if let Some(uri) = avatar_uri {
        write!(
            out,
            "<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"{}\"/>",
            XmlEscaped(uri),
        )
        .ok();
    }
    if let Some(uri) = image_uri {
        write!(out, "<image placement=\"hero\" src=\"{}\"/>", XmlEscaped(uri)).ok();
    }
}

/// Builds Windows Toast XML for `n` without per-notification image overrides.
#[cfg(test)]
pub(crate) fn format_toast_xml(n: &Notification, scheme: Option<&str>, has_activator: bool) -> String {
    format_toast_xml_with_images(n, scheme, has_activator, None, None)
}

/// Builds Windows Toast XML for `n`, setting `scenario="urgent"` for time-sensitive/critical
/// notifications, optional avatar/hero images, and `<audio silent="true"/>` when silent or low
/// urgency.
pub(crate) fn format_toast_xml_with_images(
    n: &Notification,
    scheme: Option<&str>,
    has_activator: bool,
    avatar_uri: Option<&str>,
    image_uri: Option<&str>,
) -> String {
    let mut out = String::with_capacity(224 + n.title.len() + n.body.len() + n.actions.len() * 128);
    let mut scratch = String::new();
    out.push_str("<toast ");
    if let Some(scenario) = toast_scenario(n.urgency) {
        write!(out, "scenario=\"{scenario}\" ").ok();
    }
    match scheme {
        Some(scheme) => {
            write_protocol_link(&mut scratch, scheme, n);
            write!(out, "activationType=\"protocol\" launch=\"{}\"", XmlEscaped(&scratch)).ok();
        }
        None => {
            encode_args_into(&mut scratch, &n.info, &[]);
            write!(out, "launch=\"{}\"", XmlEscaped(&scratch)).ok();
        }
    }
    write!(out, "><visual><binding template=\"ToastGeneric\"><text>{}</text>", XmlEscaped(&n.title)).ok();
    if !n.body.is_empty() {
        write!(out, "<text>{}</text>", XmlEscaped(&n.body)).ok();
    }
    write_toast_images(&mut out, avatar_uri, image_uri);
    out.push_str("</binding></visual>");
    if !n.actions.is_empty() {
        let activation = if has_activator { "background" } else { "foreground" };
        out.push_str("<actions>");
        // Inputs come before buttons in the schema.
        for a in n.actions.iter().take(5) {
            if let Action::Reply { id, placeholder, .. } = a {
                write!(
                    out,
                    "<input id=\"{}\" type=\"text\" placeHolderContent=\"{}\"/>",
                    XmlEscaped(id),
                    XmlEscaped(placeholder),
                )
                .ok();
            }
        }
        for a in n.actions.iter().take(5) {
            match a {
                Action::Button { id, label } => {
                    scratch.clear();
                    encode_args_into(&mut scratch, &n.info, &[(crate::ACTION, id.as_str()), (ARG_ID, n.id.as_str())]);
                    write!(
                        out,
                        "<action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\"/>",
                        XmlEscaped(label),
                        XmlEscaped(&scratch),
                    )
                    .ok();
                }
                Action::Reply { id, label, .. } => {
                    scratch.clear();
                    encode_args_into(&mut scratch, &n.info, &[(crate::ACTION, id.as_str()), (ARG_ID, n.id.as_str())]);
                    write!(
                        out,
                        "<action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\" hint-inputId=\"{}\"/>",
                        XmlEscaped(label),
                        XmlEscaped(&scratch),
                        XmlEscaped(id),
                    )
                    .ok();
                }
            }
        }
        out.push_str("</actions>");
    }
    if toast_is_silent(n.sound, n.urgency) {
        out.push_str("<audio silent=\"true\"/>");
    }
    out.push_str("</toast>");
    out
}

/// Renders the `<visual><binding template="ToastGeneric">...</binding></visual>` fragment for
/// cross-platform unit testing of Windows Toast text and image XML escaping.
#[cfg(test)]
pub(crate) fn toast_binding_xml(
    title: &str,
    body: &str,
    avatar_uri: Option<&str>,
    image_uri: Option<&str>,
) -> String {
    let mut out = String::with_capacity(128 + title.len() + body.len());
    write!(out, "<visual><binding template=\"ToastGeneric\"><text>{}</text>", XmlEscaped(title))
        .ok();
    if !body.is_empty() {
        write!(out, "<text>{}</text>", XmlEscaped(body)).ok();
    }
    write_toast_images(&mut out, avatar_uri, image_uri);
    out.push_str("</binding></visual>");
    out
}

/// Computes Windows `DateTime.UniversalTime` for `ToastNotification::SetExpirationTime`.
pub(crate) fn expiration_universal_time(
    now_filetime_100ns: i64,
    ttl: Option<std::time::Duration>,
) -> Option<i64> {
    crate::image::expiration_universal_time(now_filetime_100ns, ttl)
}
/// Clamps a requested Windows click-handler retention limit into `1..=MAX_CLICK_RETENTION`.
pub(crate) const fn clamp_click_retention(limit: usize) -> usize {
    if limit < MIN_CLICK_RETENTION {
        MIN_CLICK_RETENTION
    } else if limit > MAX_CLICK_RETENTION {
        MAX_CLICK_RETENTION
    } else {
        limit
    }
}

/// Tracks a WinRT event registration token (`i64` in `windows` 0.62) so `Activated` is detached at
/// most once across explicit cleanup and `Drop`.
#[derive(Debug)]
pub(crate) struct EventToken {
    token: Option<i64>,
}

impl EventToken {
    pub(crate) const fn new(token: i64) -> Self {
        Self { token: Some(token) }
    }

    /// Consumes the stored registration token once, passing it to `remove` if still attached.
    pub(crate) fn detach_with(&mut self, remove: impl FnOnce(i64)) {
        if let Some(token) = self.token.take() {
            remove(token);
        }
    }

    #[cfg(test)]
    pub(crate) const fn is_attached(&self) -> bool {
        self.token.is_some()
    }
}

/// One tracked Windows toast handle paired with its notification id, tag, and group.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TrackedToast<T> {
    pub(crate) id: String,
    pub(crate) tag: String,
    pub(crate) group: String,
    pub(crate) handle: T,
}

/// Bounded FIFO store of active Windows toast handles kept alive for their `Activated` callbacks.
///
/// Mutating operations return displaced [`TrackedToast`] values instead of dropping them in place
/// so callers release mutex locks before invoking WinRT `RemoveActivated` / COM release (avoiding
/// deadlocks with in-flight `Activated` callbacks).
#[derive(Debug)]
pub(crate) struct PostedTracker<T> {
    entries: VecDeque<TrackedToast<T>>,
    limit: usize,
}

impl<T> PostedTracker<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            limit: DEFAULT_CLICK_RETENTION,
        }
    }

    #[cfg(test)]
    pub(crate) const fn limit(&self) -> usize {
        self.limit
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Updates the retention cap (clamped to `1..=MAX_CLICK_RETENTION`) and returns any oldest
    /// entries evicted by shrinking the cap, in FIFO eviction order.
    pub(crate) fn set_limit(&mut self, limit: usize) -> (usize, Vec<TrackedToast<T>>) {
        let clamped = clamp_click_retention(limit);
        self.limit = clamped;
        // The oldest entries past the cap, front first, collected into an exact-size `Vec`.
        let excess = self.entries.len().saturating_sub(clamped);
        let evicted = self.entries.drain(..excess).collect();
        (clamped, evicted)
    }

    /// Inserts a newly posted toast, replacing any existing entry with the same `tag` before
    /// enforcing the retention cap (so replacing a toast at capacity never evicts an unrelated
    /// older toast).
    ///
    /// Returns every displaced entry (replaced same-tag entries first, then oldest evicted
    /// entries) for post-lock detachment.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn insert(&mut self, id: String, tag: String, handle: T) -> Vec<TrackedToast<T>> {
        self.insert_grouped(id, tag, DEFAULT_GROUP.to_owned(), handle)
    }

    /// Inserts a newly posted toast with its Windows `group`, replacing any existing entry with
    /// the same `tag` before enforcing the retention cap.
    pub(crate) fn insert_grouped(
        &mut self,
        id: String,
        tag: String,
        group: String,
        handle: T,
    ) -> Vec<TrackedToast<T>> {
        let mut displaced = self.remove_tag(&tag);
        while self.entries.len() >= self.limit {
            if let Some(old) = self.entries.pop_front() {
                displaced.push(old);
            }
        }
        self.entries.push_back(TrackedToast { id, tag, group, handle });
        displaced
    }

    /// Removes and returns all tracked entries matching `tag`.
    pub(crate) fn remove_tag(&mut self, tag: &str) -> Vec<TrackedToast<T>> {
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].tag == tag {
                if let Some(old) = self.entries.remove(idx) {
                    removed.push(old);
                }
            } else {
                idx += 1;
            }
        }
        removed
    }

    /// Removes and returns all tracked entries matching `group`.
    pub(crate) fn remove_group(&mut self, group: &str) -> Vec<TrackedToast<T>> {
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].group == group {
                if let Some(old) = self.entries.remove(idx) {
                    removed.push(old);
                }
            } else {
                idx += 1;
            }
        }
        removed
    }

    /// Resolves the original notification `id` for `tag`, if still tracked.
    pub(crate) fn id_for_tag(&self, tag: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry.tag == tag)
            .map(|entry| entry.id.as_str())
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
