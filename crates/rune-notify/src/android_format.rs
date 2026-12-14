//! Platform-independent Android notification mapping: channel configuration, priority/importance
//! tables, API-level 33 `POST_NOTIFICATIONS` permission resolution, length-prefixed tap-activation
//! payload encoding/decoding, Recents/recreation intent filtering, and bounded click buffering.
//!
//! Compiled on Android and under `#[cfg(test)]` on every host so channel IDs, priority mapping,
//! runtime permission rules, payload roundtrips, and FIFO deduplication are deterministically
//! verified without an Android device or emulator.

use std::ffi::c_char;
use std::time::Duration;

use super::{Permission, Urgency};

mod payload;
mod tap;

#[cfg(test)]
pub(crate) use self::payload::decode_payload;
pub(crate) use self::payload::encode_payload;
#[cfg(test)]
pub(crate) use self::tap::tap_dedup_key;
pub(crate) use self::tap::{IntentTapInput, TapInbox, extract_tap};

/// Android 4.4W (API 20): `Notification.Builder.setGroup(String)` introduced.
pub(crate) const API_NOTIFICATION_GROUPS: i32 = 20;
/// Android 6.0 (Marshmallow): `PendingIntent.FLAG_IMMUTABLE` and
/// `NotificationManager.getActiveNotifications()` introduced.
pub(crate) const API_PENDING_INTENT_IMMUTABLE: i32 = 23;
/// Android 6.0 (Marshmallow): `NotificationManager.getActiveNotifications()` introduced.
pub(crate) const API_ACTIVE_NOTIFICATIONS: i32 = 23;
/// Android 7.0 (Nougat): `NotificationManager.areNotificationsEnabled()` introduced.
pub(crate) const API_ARE_NOTIFICATIONS_ENABLED: i32 = 24;
/// Android 8.0 (Oreo): `NotificationChannel` required for posting notifications.
pub(crate) const API_NOTIFICATION_CHANNELS: i32 = 26;
/// Android 10 (Q): `Intent.setIdentifier(String)` introduced for PendingIntent matching.
pub(crate) const API_INTENT_IDENTIFIER: i32 = 29;

/// Returns whether `Notification.Builder.setTimeoutAfter(long)` is available (Android 8.0 / API 26+).
pub(crate) const fn supports_timeout_after(api: i32) -> bool {
    api >= API_NOTIFICATION_CHANNELS
}

/// Clamps `Notification::expires_after` into positive milliseconds for
/// `Notification.Builder.setTimeoutAfter(long)`, returning `None` when omitted or zero.
pub(crate) fn timeout_after_ms(expires_after: Option<Duration>) -> Option<i64> {
    crate::image::expiry_millis_i64(expires_after)
}

/// Returns whether `BitmapFactory.Options` `outWidth` and `outHeight` are positive and within
/// [`MAX_IMAGE_DIMENSION`](crate::MAX_IMAGE_DIMENSION).
pub(crate) const fn bitmap_bounds_within_limit(out_width: i32, out_height: i32) -> bool {
    out_width > 0
        && out_height > 0
        && (out_width as u32) <= crate::MAX_IMAGE_DIMENSION
        && (out_height as u32) <= crate::MAX_IMAGE_DIMENSION
}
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
/// Stable channel ID for urgent / time-sensitive audible notifications (`IMPORTANCE_HIGH`).
pub const CHANNEL_ID_URGENT: &str = "rune.notifications.urgent";
/// Stable channel ID for urgent / time-sensitive silent notifications (`IMPORTANCE_HIGH`, muted).
pub const CHANNEL_ID_URGENT_SILENT: &str = "rune.notifications.urgent.silent";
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

    /// Selects the channel/legacy priority from both `sound` and [`Urgency`].
    pub(crate) const fn from_sound_and_urgency(sound: bool, urgency: Urgency) -> Self {
        match urgency {
            Urgency::Low => Self::Low,
            Urgency::Normal => Self::from_sound(sound),
            Urgency::TimeSensitive | Urgency::Critical => Self::High,
        }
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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const fn default_channel_id(sound: bool) -> &'static str {
    if sound { CHANNEL_ID_DEFAULT } else { CHANNEL_ID_SILENT }
}

/// Returns the stable Android notification channel ID for `sound` and [`Urgency`].
pub(crate) const fn channel_id_for(sound: bool, urgency: Urgency) -> &'static str {
    match urgency {
        Urgency::Low => CHANNEL_ID_SILENT,
        Urgency::Normal => {
            if sound {
                CHANNEL_ID_DEFAULT
            } else {
                CHANNEL_ID_SILENT
            }
        }
        Urgency::TimeSensitive | Urgency::Critical => {
            if sound {
                CHANNEL_ID_URGENT
            } else {
                CHANNEL_ID_URGENT_SILENT
            }
        }
    }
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

/// Builds the default notification channel specs (silent, default, urgent, urgent-silent)
/// registered on API 26+.
pub(crate) fn default_channels(app_name: Option<&str>) -> [ChannelConfig; 4] {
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
            name: base.clone(),
            description: "Notifications with default sound",
            priority: ChannelPriority::from_sound(true),
            sound: true,
            vibration: true,
            show_badge: true,
        },
        ChannelConfig {
            id: CHANNEL_ID_URGENT,
            name: format!("{base} (Urgent)"),
            description: "Time-sensitive and critical notifications",
            priority: ChannelPriority::High,
            sound: true,
            vibration: true,
            show_badge: true,
        },
        ChannelConfig {
            id: CHANNEL_ID_URGENT_SILENT,
            name: format!("{base} (Urgent, Silent)"),
            description: "Silent time-sensitive and critical notifications",
            priority: ChannelPriority::High,
            sound: false,
            vibration: false,
            show_badge: true,
        },
    ]
}

/// Whether `Notification.Builder.setGroup(String)` is available (API 20+).
pub(crate) const fn supports_notification_groups(api_level: i32) -> bool {
    api_level >= API_NOTIFICATION_GROUPS
}

/// Whether `NotificationManager.getActiveNotifications()` is available (API 23+).
pub(crate) const fn supports_active_notifications(api_level: i32) -> bool {
    api_level >= API_ACTIVE_NOTIFICATIONS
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

/// Computes pre-API 26 `Notification.Builder.setDefaults` flags honoring [`Urgency::Low`].
pub(crate) const fn legacy_defaults_for(sound: bool, urgency: Urgency) -> i32 {
    if matches!(urgency, Urgency::Low) {
        DEFAULT_NONE
    } else {
        legacy_defaults(sound)
    }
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

/// Whether `ActivityManager.RunningAppProcessInfo.importance` indicates a foreground process.
pub(crate) const fn is_process_foreground(importance: i32) -> bool {
    importance == IMPORTANCE_FOREGROUND
}

/// Maximum non-NUL bytes the Linux kernel stores in `task_struct::comm` (`TASK_COMM_LEN - 1`).
const MAX_COMM_BYTES: usize = 15;

/// Encodes a raw 16-byte `prctl(PR_GET_NAME)` buffer into `out` as a NUL-terminated Modified
/// UTF-8 C string suitable for `JavaVMAttachArgs::name`.
///
/// Strips any incomplete trailing UTF-8 scalar truncated by the kernel at byte 15 and encodes
/// supplementary scalars (`U+10000..=U+10FFFF`) as 6-byte CESU-8 surrogate pairs so ART CheckJNI
/// never aborts on 4-byte standard UTF-8 sequences. Returns `None` when empty or invalid.
pub(crate) fn encode_modified_utf8_thread_name(
    raw_comm: &[u8; 16],
    out: &mut [u8; 32],
) -> Option<*mut c_char> {
    let raw_len = raw_comm[..MAX_COMM_BYTES]
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(MAX_COMM_BYTES);
    let raw = &raw_comm[..raw_len];

    let valid = match std::str::from_utf8(raw) {
        Ok(s) => s,
        Err(err) => std::str::from_utf8(&raw[..err.valid_up_to()]).unwrap_or(""),
    };
    if valid.is_empty() {
        return None;
    }

    let mut pos = 0usize;
    let mut utf8_buf = [0u8; 4];
    for ch in valid.chars() {
        let code = ch as u32;
        if code <= 0xFFFF {
            let encoded = ch.encode_utf8(&mut utf8_buf).as_bytes();
            if pos + encoded.len() >= out.len() {
                break;
            }
            out[pos..pos + encoded.len()].copy_from_slice(encoded);
            pos += encoded.len();
        } else {
            if pos + 6 >= out.len() {
                break;
            }
            let adjusted = code - 0x1_0000;
            let high = 0xD800 + (adjusted >> 10);
            let low = 0xDC00 + (adjusted & 0x3FF);
            out[pos] = 0xE0 | ((high >> 12) as u8);
            out[pos + 1] = 0x80 | (((high >> 6) & 0x3F) as u8);
            out[pos + 2] = 0x80 | ((high & 0x3F) as u8);
            out[pos + 3] = 0xE0 | ((low >> 12) as u8);
            out[pos + 4] = 0x80 | (((low >> 6) & 0x3F) as u8);
            out[pos + 5] = 0x80 | ((low & 0x3F) as u8);
            pos += 6;
        }
    }

    if pos == 0 {
        return None;
    }
    out[pos] = 0;
    Some(out.as_mut_ptr().cast::<c_char>())
}
