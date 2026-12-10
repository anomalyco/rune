//! Platform-independent Android notification mapping: channel configuration, priority/importance
//! tables, API-level 33 `POST_NOTIFICATIONS` permission resolution, length-prefixed tap-activation
//! payload encoding/decoding, Recents/recreation intent filtering, and bounded click buffering.
//!
//! Compiled on Android and under `#[cfg(test)]` on every host so channel IDs, priority mapping,
//! runtime permission rules, payload roundtrips, and FIFO deduplication are deterministically
//! verified without an Android device or emulator.

use std::collections::VecDeque;
use std::fmt::Write as _;

use super::{ACTION, Click, Permission};

/// Android 6.0 (Marshmallow): `PendingIntent.FLAG_IMMUTABLE` introduced.
pub(crate) const API_PENDING_INTENT_IMMUTABLE: i32 = 23;
/// Android 7.0 (Nougat): `NotificationManager.areNotificationsEnabled()` introduced.
pub(crate) const API_ARE_NOTIFICATIONS_ENABLED: i32 = 24;
/// Android 8.0 (Oreo): `NotificationChannel` required for posting notifications.
pub(crate) const API_NOTIFICATION_CHANNELS: i32 = 26;
/// Android 10 (Q): `Intent.setIdentifier(String)` introduced for PendingIntent matching.
pub(crate) const API_INTENT_IDENTIFIER: i32 = 29;
/// Android 13 (Tiramisu): `android.permission.POST_NOTIFICATIONS` runtime permission introduced.
pub(crate) const API_POST_NOTIFICATIONS: i32 = 33;

/// Runtime permission required to post notifications on Android 13 (API 33) and later.
pub const POST_NOTIFICATIONS_PERMISSION: &str = "android.permission.POST_NOTIFICATIONS";
/// `android.content.pm.PackageManager.PERMISSION_GRANTED` (`0`).
pub(crate) const PERMISSION_GRANTED: i32 = 0;
/// `android.content.pm.PackageManager.PERMISSION_DENIED` (`-1`).
#[cfg(test)]
pub(crate) const PERMISSION_DENIED: i32 = -1;
/// Default `Activity.requestPermissions` request code for `POST_NOTIFICATIONS`
/// (`0x5257`, following `RuneActivity`'s `0x5255` document picker and `0x5256` user presence codes).
pub const REQUEST_CODE_POST_NOTIFICATIONS: i32 = 0x5257;

/// Stable channel ID for silent notifications (`Notification::sound(false)`, the default).
pub const CHANNEL_ID_SILENT: &str = "rune.notifications.silent";
/// Stable channel ID for audible notifications (`Notification::sound(true)`).
pub const CHANNEL_ID_DEFAULT: &str = "rune.notifications.default";
/// Default user-visible notification channel label when `register` has not provided an app name.
pub(crate) const DEFAULT_CHANNEL_NAME: &str = "Notifications";

/// `android.app.NotificationManager.IMPORTANCE_NONE` (`0`).
#[cfg(test)]
pub(crate) const IMPORTANCE_NONE: i32 = 0;
/// `android.app.NotificationManager.IMPORTANCE_MIN` (`1`).
pub(crate) const IMPORTANCE_MIN: i32 = 1;
/// `android.app.NotificationManager.IMPORTANCE_LOW` (`2`): silent, shown in shade without sound.
pub(crate) const IMPORTANCE_LOW: i32 = 2;
/// `android.app.NotificationManager.IMPORTANCE_DEFAULT` (`3`): plays default notification sound.
pub(crate) const IMPORTANCE_DEFAULT: i32 = 3;
/// `android.app.NotificationManager.IMPORTANCE_HIGH` (`4`): makes sound and appears as heads-up.
pub(crate) const IMPORTANCE_HIGH: i32 = 4;

/// `android.app.Notification.PRIORITY_MIN` (`-2`, pre-API 26).
pub(crate) const PRIORITY_MIN: i32 = -2;
/// `android.app.Notification.PRIORITY_LOW` (`-1`, pre-API 26).
pub(crate) const PRIORITY_LOW: i32 = -1;
/// `android.app.Notification.PRIORITY_DEFAULT` (`0`, pre-API 26).
pub(crate) const PRIORITY_DEFAULT: i32 = 0;
/// `android.app.Notification.PRIORITY_HIGH` (`1`, pre-API 26).
pub(crate) const PRIORITY_HIGH: i32 = 1;

/// `android.app.Notification.DEFAULT_SOUND` (`1`, pre-API 26).
pub(crate) const DEFAULT_SOUND: i32 = 1;
/// No legacy notification defaults (`0`, pre-API 26 silent notification).
pub(crate) const DEFAULT_NONE: i32 = 0;

/// `android.app.PendingIntent.FLAG_IMMUTABLE` (`1 << 26`, required on Android 12 / API 31+).
pub(crate) const PENDING_INTENT_FLAG_IMMUTABLE: i32 = 0x0400_0000;
/// `android.app.PendingIntent.FLAG_UPDATE_CURRENT` (`1 << 27`).
pub(crate) const PENDING_INTENT_FLAG_UPDATE_CURRENT: i32 = 0x0800_0000;

/// `android.content.Intent.FLAG_ACTIVITY_CLEAR_TOP` (`0x0400_0000`).
pub(crate) const INTENT_FLAG_ACTIVITY_CLEAR_TOP: i32 = 0x0400_0000;
/// `android.content.Intent.FLAG_ACTIVITY_NEW_TASK` (`0x1000_0000`).
pub(crate) const INTENT_FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
/// `android.content.Intent.FLAG_ACTIVITY_SINGLE_TOP` (`0x2000_0000`).
pub(crate) const INTENT_FLAG_ACTIVITY_SINGLE_TOP: i32 = 0x2000_0000;
/// `android.content.Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY` (`0x0010_0000`).
pub(crate) const FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY: u32 = 0x0010_0000;

/// `android.app.ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND` (`100`).
pub(crate) const IMPORTANCE_FOREGROUND: i32 = 100;

/// `android.R.drawable.sym_def_app_icon` (`0x0108_0093`), frozen framework fallback small icon.
pub(crate) const FALLBACK_SMALL_ICON_RES_ID: i32 = 0x0108_0093;

/// Fixed integer ID paired with `tag = Notification::id` in `NotificationManager.notify(tag, id, n)`
/// and `NotificationManager.cancel(tag, id)` so string IDs never suffer 32-bit hash collisions.
pub(crate) const NOTIFICATION_TAG_ID: i32 = 0;

/// `SharedPreferences` file name used to remember whether `POST_NOTIFICATIONS` was requested.
pub(crate) const PREFS_NAME: &str = "dev.rune.notify";
/// `SharedPreferences` boolean key recording that `POST_NOTIFICATIONS` has been requested at least once.
pub(crate) const PREF_POST_NOTIFICATIONS_REQUESTED: &str = "post_notifications_requested";

/// Optional `Intent` action marker for Rune notification tap intents.
pub const ACTION_NOTIFICATION_CLICK: &str = "dev.rune.notify.ACTION_CLICK";
/// `Intent` string extra carrying the notification's `id` (also accepted standalone by custom hosts).
pub const EXTRA_NOTIFICATION_ID: &str = "dev.rune.notify.NOTIFICATION_ID";
/// `Intent` string extra carrying the versioned length-prefixed `id` + `user_info` payload.
pub const EXTRA_NOTIFICATION_PAYLOAD: &str = "dev.rune.notify.NOTIFICATION_PAYLOAD";
/// `Intent` string extra carrying an optional action button ID (`Click::action`).
pub const EXTRA_NOTIFICATION_ACTION: &str = "dev.rune.notify.NOTIFICATION_ACTION";
/// `Intent` string extra carrying a per-post unique nonce for cold/warm tap deduplication.
pub const EXTRA_NOTIFICATION_NONCE: &str = "dev.rune.notify.NOTIFICATION_NONCE";

/// Wire-format prefix for [`encode_payload`] / [`decode_payload`].
pub(crate) const PAYLOAD_VERSION_PREFIX: &str = "rn1:";
/// Upper bound on encoded `Intent` tap payload size (64 KiB, well under Android's 1 MiB Binder cap).
pub(crate) const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
/// Upper bound on `user_info` key/value entries decoded from a tap payload.
pub(crate) const MAX_INFO_ENTRIES: usize = 256;
/// Maximum notification taps buffered before [`super::on_click`] is installed.
pub(crate) const PENDING_CLICKS_MAX: usize = 32;
/// Maximum concurrent in-flight `request_permission` callbacks queued for one system dialog.
pub(crate) const PENDING_PERMISSION_CBS_MAX: usize = 32;
/// Maximum Unicode scalar characters kept in a sanitized notification channel display name.
pub(crate) const MAX_CHANNEL_NAME_LEN: usize = 80;

/// Semantic notification channel priority mapped to API 26+ `NotificationManager.IMPORTANCE_*`
/// and pre-API 26 `Notification.PRIORITY_*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum ChannelPriority {
    Min,
    Low,
    Default,
    High,
}

impl ChannelPriority {
    /// Selects the default channel priority for a notification's `sound` flag.
    pub(crate) const fn from_sound(sound: bool) -> Self {
        if sound { Self::Default } else { Self::Low }
    }

    /// Maps to `android.app.NotificationManager.IMPORTANCE_*` (API 26+).
    pub(crate) const fn importance(self) -> i32 {
        match self {
            Self::Min => IMPORTANCE_MIN,
            Self::Low => IMPORTANCE_LOW,
            Self::Default => IMPORTANCE_DEFAULT,
            Self::High => IMPORTANCE_HIGH,
        }
    }

    /// Maps to `android.app.Notification.PRIORITY_*` (pre-API 26 fallback).
    pub(crate) const fn legacy_priority(self) -> i32 {
        match self {
            Self::Min => PRIORITY_MIN,
            Self::Low => PRIORITY_LOW,
            Self::Default => PRIORITY_DEFAULT,
            Self::High => PRIORITY_HIGH,
        }
    }

    /// Whether this priority level permits default notification sound.
    #[cfg(test)]
    pub(crate) const fn allows_sound(self) -> bool {
        matches!(self, Self::Default | Self::High)
    }
}

/// Complete specification of one Android `NotificationChannel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChannelConfig {
    pub id: &'static str,
    pub name: String,
    pub description: &'static str,
    pub priority: ChannelPriority,
    pub sound: bool,
    pub vibration: bool,
    pub show_badge: bool,
}

/// Returns the stable default channel ID for a notification's `sound` setting.
///
/// Channel IDs stay constant even if `register` updates the app's display name so calling
/// `createNotificationChannel` again renames the existing channel in-place instead of stranding
/// orphan channels in Android Settings.
pub(crate) const fn default_channel_id(sound: bool) -> &'static str {
    if sound { CHANNEL_ID_DEFAULT } else { CHANNEL_ID_SILENT }
}

/// Sanitizes an optional app display name for use in Android notification channel labels.
///
/// Strips control characters, trims surrounding whitespace, caps to [`MAX_CHANNEL_NAME_LEN`]
/// Unicode scalars, and falls back to [`DEFAULT_CHANNEL_NAME`] when empty.
pub(crate) fn sanitize_channel_name(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return DEFAULT_CHANNEL_NAME.to_owned();
    };
    // One allocation: drop controls and leading whitespace while collecting, then trim the end
    // and cap the scalar count in place (the same result as `filter → trim → take`).
    let mut cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .skip_while(|c| c.is_whitespace())
        .collect();
    cleaned.truncate(cleaned.trim_end().len());
    if let Some((cut, _)) = cleaned.char_indices().nth(MAX_CHANNEL_NAME_LEN) {
        cleaned.truncate(cut);
    }
    if cleaned.is_empty() { DEFAULT_CHANNEL_NAME.to_owned() } else { cleaned }
}

/// Builds the two default notification channel specs (silent + sound) registered on API 26+.
pub(crate) fn default_channels(app_name: Option<&str>) -> [ChannelConfig; 2] {
    let base = sanitize_channel_name(app_name);
    [
        ChannelConfig {
            id: CHANNEL_ID_SILENT,
            name: format!("{base} (Silent)"),
            description: "Silent notifications",
            priority: ChannelPriority::from_sound(false),
            sound: false,
            vibration: false,
            show_badge: true,
        },
        ChannelConfig {
            id: CHANNEL_ID_DEFAULT,
            name: base,
            description: "Notifications with default sound",
            priority: ChannelPriority::from_sound(true),
            sound: true,
            vibration: true,
            show_badge: true,
        },
    ]
}

/// Whether `NotificationChannel` creation and `Notification.Builder(Context, String)` apply.
pub(crate) const fn needs_notification_channel(api_level: i32) -> bool {
    api_level >= API_NOTIFICATION_CHANNELS
}

/// Whether `NotificationManager.areNotificationsEnabled()` exists on this Android API level.
pub(crate) const fn supports_are_notifications_enabled(api_level: i32) -> bool {
    api_level >= API_ARE_NOTIFICATIONS_ENABLED
}

/// Whether `android.permission.POST_NOTIFICATIONS` runtime permission exists (Android 13 / API 33+).
pub(crate) const fn requires_runtime_post_permission(api_level: i32) -> bool {
    api_level >= API_POST_NOTIFICATIONS
}

/// Whether `Intent.setIdentifier(String)` is available (Android 10 / API 29+).
pub(crate) const fn supports_intent_identifier(api_level: i32) -> bool {
    api_level >= API_INTENT_IDENTIFIER
}

/// Computes `PendingIntent.getActivity` flags, adding `FLAG_IMMUTABLE` on API 23+ (required on API 31+).
pub(crate) const fn pending_intent_flags(api_level: i32) -> i32 {
    if api_level >= API_PENDING_INTENT_IMMUTABLE {
        PENDING_INTENT_FLAG_UPDATE_CURRENT | PENDING_INTENT_FLAG_IMMUTABLE
    } else {
        PENDING_INTENT_FLAG_UPDATE_CURRENT
    }
}

/// Computes `Intent` launch flags for notification tap activation.
pub(crate) const fn tap_intent_flags(from_activity: bool) -> i32 {
    let base = INTENT_FLAG_ACTIVITY_SINGLE_TOP | INTENT_FLAG_ACTIVITY_CLEAR_TOP;
    if from_activity { base } else { base | INTENT_FLAG_ACTIVITY_NEW_TASK }
}

/// Computes pre-API 26 `Notification.Builder.setDefaults` flags.
pub(crate) const fn legacy_defaults(sound: bool) -> i32 {
    if sound { DEFAULT_SOUND } else { DEFAULT_NONE }
}

/// Picks the first valid (`> 0`) Android drawable resource ID for `setSmallIcon`, falling back to
/// [`FALLBACK_SMALL_ICON_RES_ID`] (`android.R.drawable.sym_def_app_icon`).
pub(crate) const fn resolve_small_icon(
    override_id: i32,
    app_info_icon: i32,
    system_fallback: i32,
) -> i32 {
    if override_id > 0 {
        override_id
    } else if app_info_icon > 0 {
        app_info_icon
    } else if system_fallback > 0 {
        system_fallback
    } else {
        FALLBACK_SMALL_ICON_RES_ID
    }
}

/// Deterministic non-negative 32-bit FNV-1a request code for `PendingIntent.getActivity`.
pub(crate) fn request_code_for_id(id: &str) -> i32 {
    const OFFSET: u32 = 0x811c_9dc5;
    const PRIME: u32 = 0x0100_0193;
    let mut hash = OFFSET;
    for &b in id.as_bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    (hash & 0x7fff_ffff) as i32
}

/// Snapshot of Android permission and notification toggle signals read via JNI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PermissionProbe {
    /// `Build.VERSION.SDK_INT`.
    pub api_level: i32,
    /// `NotificationManager.areNotificationsEnabled()` (`true` on API < 24).
    pub notifications_enabled: bool,
    /// On API 33+, `Context.checkSelfPermission(POST_NOTIFICATIONS) == PERMISSION_GRANTED`.
    pub post_permission_granted: bool,
    /// On API 33+, `Activity.shouldShowRequestPermissionRationale(POST_NOTIFICATIONS)`.
    pub should_show_rationale: bool,
    /// Whether this app has previously requested `POST_NOTIFICATIONS` (in-process or persisted).
    pub previously_requested: bool,
}

/// Maps an Android [`PermissionProbe`] to cross-platform [`Permission`].
///
/// - **API < 33:** no runtime permission exists; returns `Allowed` when `notifications_enabled` is
///   `true` and `Denied` otherwise.
/// - **API 33+:** on a fresh install Android reports `areNotificationsEnabled() == false` until
///   `POST_NOTIFICATIONS` is granted, so an ungranted state must inspect `should_show_rationale`
///   and `previously_requested` instead of collapsing directly to `Denied`.
pub(crate) const fn resolve_permission(probe: PermissionProbe) -> Permission {
    if !requires_runtime_post_permission(probe.api_level) {
        return if probe.notifications_enabled {
            Permission::Allowed
        } else {
            Permission::Denied
        };
    }
    if probe.post_permission_granted {
        if probe.notifications_enabled {
            Permission::Allowed
        } else {
            Permission::Denied
        }
    } else if probe.should_show_rationale || probe.previously_requested {
        Permission::Denied
    } else {
        Permission::NotDetermined
    }
}

/// Decision for [`super::request_permission`] on Android.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermissionRequestAction {
    /// Invoke the callback immediately with this status without launching a system dialog.
    ReturnImmediate(Permission),
    /// Invoke `Activity.requestPermissions` for `POST_NOTIFICATIONS` and queue the callback.
    PromptRuntimePermission,
}

/// Determines whether `request_permission` should return synchronously or display the Android 13+
/// runtime permission dialog.
pub(crate) const fn plan_permission_request(
    probe: PermissionProbe,
    has_activity: bool,
) -> PermissionRequestAction {
    if !requires_runtime_post_permission(probe.api_level) || probe.post_permission_granted {
        return PermissionRequestAction::ReturnImmediate(resolve_permission(probe));
    }
    if !has_activity {
        return PermissionRequestAction::ReturnImmediate(resolve_permission(probe));
    }
    // User already requested and denied permanently ("Don't ask again"): avoid stalling if the
    // host Activity does not forward an auto-denied callback. If `should_show_rationale` is true,
    // Android permits one more prompt.
    if probe.previously_requested && !probe.should_show_rationale {
        return PermissionRequestAction::ReturnImmediate(Permission::Denied);
    }
    PermissionRequestAction::PromptRuntimePermission
}

/// Maps an `Activity.onRequestPermissionsResult` invocation to `Some(Permission)` when
/// `request_code` matches [`REQUEST_CODE_POST_NOTIFICATIONS`], or `None` for unrelated requests.
pub(crate) fn permission_from_request_result(
    request_code: i32,
    permissions: &[&str],
    grant_results: &[i32],
    notifications_enabled: bool,
) -> Option<Permission> {
    if request_code != REQUEST_CODE_POST_NOTIFICATIONS {
        return None;
    }
    let granted = permissions
        .iter()
        .position(|p| *p == POST_NOTIFICATIONS_PERMISSION)
        .and_then(|idx| grant_results.get(idx))
        .is_some_and(|&res| res == PERMISSION_GRANTED);
    if granted && notifications_enabled {
        Some(Permission::Allowed)
    } else {
        Some(Permission::Denied)
    }
}

/// Whether an `Activity.onRequestPermissionsResult` represents an interrupted/cancelled dialog
/// (empty arrays) rather than an explicit user choice.
pub(crate) fn is_interrupted_permission_result(
    permissions: &[&str],
    grant_results: &[i32],
) -> bool {
    permissions.is_empty() || grant_results.is_empty()
}

/// Encodes `(id, info)` into a versioned, lossless length-prefixed UTF-8 payload string suitable
/// for an Android `Intent` string extra:
/// `rn1:<id_len>:<id><entry_count>:<k0_len>:<k0><v0_len>:<v0>...`
///
/// Returns `None` if `info` exceeds [`MAX_INFO_ENTRIES`] or the serialized byte length would
/// exceed [`MAX_PAYLOAD_BYTES`].
pub(crate) fn encode_payload(id: &str, info: &[(String, String)]) -> Option<String> {
    if info.len() > MAX_INFO_ENTRIES {
        return None;
    }
    let mut out = String::with_capacity(
        PAYLOAD_VERSION_PREFIX.len()
            .saturating_add(id.len())
            .saturating_add(32),
    );
    out.push_str(PAYLOAD_VERSION_PREFIX);
    push_len_prefixed(&mut out, id)?;
    push_count(&mut out, info.len())?;
    for (k, v) in info {
        push_len_prefixed(&mut out, k)?;
        push_len_prefixed(&mut out, v)?;
    }
    Some(out)
}

/// Decimal digit count of `n`, so a length prefix is bounds-checked before it is written in
/// place (no temporary `String` per prefix).
const fn decimal_len(n: usize) -> usize {
    match n.checked_ilog10() {
        Some(d) => d as usize + 1,
        None => 1,
    }
}

fn push_count(out: &mut String, n: usize) -> Option<()> {
    if out.len().checked_add(decimal_len(n))?.checked_add(1)? > MAX_PAYLOAD_BYTES {
        return None;
    }
    write!(out, "{n}:").ok()
}

fn push_len_prefixed(out: &mut String, s: &str) -> Option<()> {
    let total = out
        .len()
        .checked_add(decimal_len(s.len()))?
        .checked_add(1)?
        .checked_add(s.len())?;
    if total > MAX_PAYLOAD_BYTES {
        return None;
    }
    write!(out, "{}:", s.len()).ok()?;
    out.push_str(s);
    Some(())
}

/// Decodes a payload produced by [`encode_payload`], strictly validating version prefix, size and
/// entry-count limits, ASCII decimal lengths, UTF-8 boundaries, and zero trailing bytes.
pub(crate) fn decode_payload(raw: &str) -> Option<Click> {
    if raw.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    let mut rest = raw.strip_prefix(PAYLOAD_VERSION_PREFIX)?;
    let (id, after_id) = take_len_prefixed(rest)?;
    rest = after_id;
    let (count, after_count) = take_decimal_prefix(rest)?;
    if count > MAX_INFO_ENTRIES {
        return None;
    }
    rest = after_count;
    let mut info = Vec::with_capacity(count);
    for _ in 0..count {
        let (key, after_key) = take_len_prefixed(rest)?;
        let (value, after_val) = take_len_prefixed(after_key)?;
        info.push((key.to_owned(), value.to_owned()));
        rest = after_val;
    }
    if !rest.is_empty() {
        return None;
    }
    Some(Click { id: id.to_owned(), info })
}

fn take_decimal_prefix(s: &str) -> Option<(usize, &str)> {
    let colon = s.find(':')?;
    let digits = &s[..colon];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = digits.parse::<usize>().ok()?;
    Some((value, &s[colon + 1..]))
}

fn take_len_prefixed(s: &str) -> Option<(&str, &str)> {
    let (len, rest) = take_decimal_prefix(s)?;
    if len > rest.len() || !rest.is_char_boundary(len) {
        return None;
    }
    Some((&rest[..len], &rest[len..]))
}

/// Raw fields extracted from an Android `Intent` for notification tap activation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IntentTapInput<'a> {
    /// `true` during `Activity.onCreate` when `savedInstanceState != null` (rotation/recreation).
    pub recreated: bool,
    /// Raw `Intent.getFlags()` bitmask.
    pub flags: u32,
    /// `EXTRA_NOTIFICATION_PAYLOAD` string extra, if present.
    pub payload: Option<&'a str>,
    /// `EXTRA_NOTIFICATION_ID` string extra fallback for custom hosts omitting the full payload.
    pub fallback_id: Option<&'a str>,
    /// Optional `EXTRA_NOTIFICATION_ACTION` button ID.
    pub action: Option<&'a str>,
    /// Optional `EXTRA_NOTIFICATION_NONCE` per-post deduplication token.
    pub nonce: Option<&'a str>,
}

/// Builds a canonical deduplication key when a non-empty tap nonce is present.
pub(crate) fn tap_dedup_key(id: &str, action: Option<&str>, nonce: Option<&str>) -> Option<String> {
    let nonce = nonce.filter(|n| !n.is_empty())?;
    Some(format!("{id}\0{}\0{nonce}", action.unwrap_or("")))
}

/// Validates and converts Android `Intent` tap fields into a `(Click, Option<dedup_key>)`.
///
/// Rejects recreated activities (`savedInstanceState != null`) and Recents relaunches
/// (`FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`) so stale notification taps are never replayed.
pub(crate) fn extract_tap(input: IntentTapInput<'_>) -> Option<(Click, Option<String>)> {
    if input.recreated || (input.flags & FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0 {
        return None;
    }
    let mut click = match input.payload {
        Some(raw) => decode_payload(raw)?,
        None => {
            let id = input.fallback_id.filter(|s| !s.is_empty())?;
            Click { id: id.to_owned(), info: Vec::new() }
        }
    };
    if let Some(action) = input.action.filter(|a| !a.is_empty())
        && click.action().is_none()
    {
        click.info.push((ACTION.to_owned(), action.to_owned()));
    }
    let dedup = tap_dedup_key(&click.id, click.action(), input.nonce);
    Some((click, dedup))
}

/// Whether `ActivityManager.RunningAppProcessInfo.importance` indicates a foreground process.
pub(crate) const fn is_process_foreground(importance: i32) -> bool {
    importance == IMPORTANCE_FOREGROUND
}

/// Bounded FIFO inbox for Android notification taps arriving before [`super::on_click`] is
/// installed (including cold-launch taps), paired with a bounded deduplication window.
#[derive(Debug)]
pub(crate) struct TapInbox {
    max_pending: usize,
    max_seen: usize,
    pending: VecDeque<Click>,
    seen_keys: VecDeque<String>,
}

impl TapInbox {
    pub(crate) fn new(max_pending: usize) -> Self {
        Self {
            max_pending,
            max_seen: max_pending.saturating_mul(2),
            pending: VecDeque::new(),
            seen_keys: VecDeque::new(),
        }
    }

    /// Records `key` in the deduplication window. Returns `false` if already seen recently.
    pub(crate) fn record_seen(&mut self, key: String) -> bool {
        if self.max_seen == 0 {
            return true;
        }
        if self.seen_keys.iter().any(|existing| existing == &key) {
            return false;
        }
        if self.seen_keys.len() >= self.max_seen {
            self.seen_keys.pop_front();
        }
        self.seen_keys.push_back(key);
        true
    }

    /// Buffers `click` for delivery once `on_click` is installed, evicting the oldest entry if full.
    pub(crate) fn push_unchecked(&mut self, click: Click) {
        if self.max_pending == 0 {
            return;
        }
        if self.pending.len() >= self.max_pending {
            self.pending.pop_front();
        }
        self.pending.push_back(click);
    }

    /// Drains all buffered clicks in FIFO arrival order.
    pub(crate) fn drain(&mut self) -> Vec<Click> {
        self.pending.drain(..).collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pending.len()
    }
}

impl Default for TapInbox {
    fn default() -> Self {
        Self::new(PENDING_CLICKS_MAX)
    }
}