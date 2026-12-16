//! Android incoming `Intent.ACTION_VIEW` URL validation and strict UTF-16 JNI decoding into
//! [`App::on_open_url`](crate::App::on_open_url).
//!
//! Intent filtering and UTF-16/UTF-8 URL sanitization are pure Rust and compile on every test
//! target so cold-launch buffering, rotation/Recents single-delivery deduplication, warm-launch
//! dispatch, and malformed-URI rejection are unit-tested without an Android device.

#[cfg(test)]
use crate::open_url::incoming::Inbox;
pub(crate) use crate::open_url::incoming::{MAX_INCOMING_URL_LEN, sanitize_incoming_url};

/// Android `Intent.ACTION_VIEW` action string.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ACTION_VIEW: &str = "android.intent.action.VIEW";

/// Android `Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY` (`0x0010_0000`).
///
/// Set by Android when reopening a task from Recents so an app does not replay a stale deep link
/// that originally launched the activity.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY: u32 = 0x0010_0000;

/// Lifecycle callback delivering an Android `Intent` (mirrors `dev.rune.RuneActivity`).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntentSource {
    /// `Activity.onCreate(savedInstanceState)` where `recreated` is `savedInstanceState != null`.
    Create { recreated: bool },
    /// `Activity.onNewIntent(intent)` on a running `singleTask` / `singleTop` activity.
    NewIntent,
}

/// Pure mirror of `RuneActivity` + `RuneView.handleViewIntent`: extracts and sanitizes the data
/// URI of an `ACTION_VIEW` intent, returning `None` on recreation (`savedInstanceState != null`),
/// Recents relaunch (`FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`), non-`VIEW` actions, or null/empty/
/// malformed URIs.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn extract_view_intent_url(
    source: IntentSource,
    action: Option<&str>,
    flags: u32,
    data: Option<&str>,
) -> Option<String> {
    if matches!(source, IntentSource::Create { recreated: true }) {
        return None;
    }
    if (flags & FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0 {
        return None;
    }
    if action != Some(ACTION_VIEW) {
        return None;
    }
    sanitize_incoming_url(data?)
}

/// Decodes UTF-16 code units from a JNI `jstring` strictly (rejecting unpaired surrogates that
/// have no valid UTF-8 encoding) and validates the resulting incoming URL.
pub(crate) fn decode_utf16_url(units: &[u16]) -> Option<String> {
    let start = units.iter().position(|&u| !matches!(u, 0x09..=0x0D | 0x20))?;
    let end = units.iter().rposition(|&u| !matches!(u, 0x09..=0x0D | 0x20))? + 1;
    let trimmed = &units[start..end];
    // Every UTF-16 code unit encodes to at least one UTF-8 byte.
    if trimmed.len() > MAX_INCOMING_URL_LEN {
        return None;
    }
    let decoded = String::from_utf16(trimmed).ok()?;
    sanitize_incoming_url(&decoded)
}

/// Decodes raw UTF-8 bytes strictly (rejecting invalid UTF-8) and validates the resulting URL.
#[cfg(test)]
pub(crate) fn decode_utf8_url(bytes: &[u8]) -> Option<String> {
    let raw = std::str::from_utf8(bytes).ok()?;
    sanitize_incoming_url(raw)
}

/// Filters `intent` via [`extract_view_intent_url`] and delivers any valid URL into `inbox`.
#[cfg(test)]
pub(crate) fn dispatch_view_intent(
    inbox: &Inbox<String>,
    source: IntentSource,
    action: Option<&str>,
    flags: u32,
    data: Option<&str>,
) -> bool {
    let Some(url) = extract_view_intent_url(source, action, flags, data) else {
        return false;
    };
    inbox.try_receive(url)
}

/// Strictly decodes and validates a JNI `jstring` passed to `RuneView.nativeOpenUrl`.
///
/// Rejects null handles, empty/blank strings, oversize strings before pinning UTF-16 chars,
/// unpaired UTF-16 surrogates (invalid Unicode/UTF-8), control characters, embedded whitespace,
/// and strings without a valid RFC 3986 scheme and non-empty body.
///
/// # Safety
/// `env` must be a valid attached `JNIEnv*` (or null), and `jstr` must be a valid local/global
/// `java.lang.String` reference (or null) for `env`.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub(super) unsafe fn from_jstring_url(
    env: *mut rune_core::android_ffi::JNIEnv,
    jstr: rune_core::android_ffi::jstring,
) -> Option<String> {
    if env.is_null() || jstr.is_null() {
        return None;
    }
    // SAFETY: `env` and `jstr` are valid JNI handles; `GetStringChars` is paired with
    // `ReleaseStringChars` on every non-null return path.
    unsafe {
        let len = (**env).GetStringLength?(env, jstr);
        if super::bridge::jni_clear_exception(env) || len <= 0 {
            return None;
        }
        let len_usize = usize::try_from(len).ok()?;
        if len_usize > MAX_INCOMING_URL_LEN.saturating_mul(2) {
            return None;
        }
        let chars = (**env).GetStringChars?(env, jstr, std::ptr::null_mut());
        if chars.is_null() {
            super::bridge::jni_clear_exception(env);
            return None;
        }
        let slice = std::slice::from_raw_parts(chars, len_usize);
        let decoded = decode_utf16_url(slice);
        if let Some(release) = (**env).ReleaseStringChars {
            release(env, jstr, chars);
        }
        decoded
    }
}
