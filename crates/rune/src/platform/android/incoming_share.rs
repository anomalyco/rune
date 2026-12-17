//! Android incoming `Intent.ACTION_SEND` / `Intent.ACTION_SEND_MULTIPLE` validation, strict
//! UTF-16 JNI decoding, and read-only `content://` [`FileHandle`](crate::FileHandle) construction
//! into [`App::on_share`](crate::App::on_share).
//!
//! Intent filtering, URI/MIME/name validation, deduplication, and UTF-16 decoding are pure Rust
//! and compile on every test target so cold-launch buffering, rotation/Recents deduplication,
//! warm-launch delivery, multi-file shares, and malformed-payload rejection are unit-tested off
//! device too.

#![cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]

#[cfg(test)]
use crate::open_url::incoming::Inbox;
use crate::open_url::incoming::sanitize_incoming_url;
use crate::{FileHandle, SharedContent};

#[cfg_attr(not(test), allow(dead_code))]
use super::links::{FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY, IntentSource};

/// Android `Intent.ACTION_SEND` action string.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ACTION_SEND: &str = "android.intent.action.SEND";

/// Android `Intent.ACTION_SEND_MULTIPLE` action string.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ACTION_SEND_MULTIPLE: &str = "android.intent.action.SEND_MULTIPLE";

/// Upper bound in UTF-8 bytes on shared plain text or HTML received over JNI (4 MiB).
pub(crate) const MAX_SHARED_TEXT_LEN: usize = 4 * 1024 * 1024;

/// Upper bound in UTF-8 bytes on an incoming share subject (`Intent.EXTRA_SUBJECT`).
pub(crate) const MAX_SHARED_SUBJECT_LEN: usize = 4_096;

/// Upper bound in UTF-8 bytes on an incoming MIME type string.
pub(crate) const MAX_SHARED_MIME_LEN: usize = 256;

/// Upper bound on the number of stream URIs accepted from a single share intent.
pub(crate) const MAX_SHARED_FILES: usize = 256;

/// One unvalidated shared stream entry extracted from `Intent.EXTRA_STREAM` or `ClipData`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawSharedFile {
    pub(crate) uri: String,
    pub(crate) name: String,
    pub(crate) mime: Option<String>,
    pub(crate) size: Option<u64>,
}

/// Pure-Rust mirror of an Android `ACTION_SEND` / `ACTION_SEND_MULTIPLE` intent delivered by
/// `RuneActivity` / `RuneView.handleShareIntent`.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct RawShareIntent<'a> {
    pub(crate) source: IntentSource,
    pub(crate) action: Option<&'a str>,
    pub(crate) flags: u32,
    pub(crate) text: Option<&'a str>,
    pub(crate) subject: Option<&'a str>,
    pub(crate) html: Option<&'a str>,
    pub(crate) mime: Option<&'a str>,
    pub(crate) files: &'a [RawSharedFile],
}

/// One validated `content://` stream entry ready to wrap in a read-only [`FileHandle`].
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedSharedFile {
    pub(crate) uri: String,
    pub(crate) name: String,
    pub(crate) mime: Option<String>,
    pub(crate) size: Option<u64>,
}

/// Sanitized payload from an Android share intent before `content://` providers are attached.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedShare {
    pub(crate) text: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) html: Option<String>,
    pub(crate) mime: Option<String>,
    pub(crate) files: Vec<ValidatedSharedFile>,
}

/// Validates and trims an incoming shared stream URI.
///
/// Only `content://` URIs are accepted from external share intents so untrusted apps cannot pass
/// `file://` paths pointing into this app's private storage directory.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn sanitize_shared_uri(raw: &str) -> Option<String> {
    let clean = sanitize_incoming_url(raw)?;
    let prefix = clean.get(..10)?;
    if !prefix.eq_ignore_ascii_case("content://") {
        return None;
    }
    let after = clean.get(10..)?;
    if after.is_empty() || after.starts_with('/') {
        return None;
    }
    Some(clean)
}

/// Validates and trims a MIME type string (such as `"text/plain"`, `"image/png"`, or `"image/*"`).
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn sanitize_mime(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() || trimmed.len() > MAX_SHARED_MIME_LEN {
        return None;
    }
    if trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let (ty, sub) = trimmed.split_once('/')?;
    if ty.is_empty() || sub.is_empty() || sub.contains('/') {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Validates shared text/subject/HTML while preserving meaningful whitespace and newlines.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn sanitize_text(raw: &str, max_len: usize) -> Option<String> {
    if raw.is_empty() || raw.len() > max_len || raw.contains('\0') {
        return None;
    }
    Some(raw.to_owned())
}

/// Sanitizes an untrusted display name from `OpenableColumns.DISPLAY_NAME`, stripping control
/// characters and directory separators and falling back to the URI's final segment or `"document"`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn sanitize_display_name(raw: &str, uri: &str) -> String {
    let clean_raw = clean_filename_segment(raw);
    if !clean_raw.is_empty() {
        return clean_raw;
    }
    let without_query = uri.split(['?', '#']).next().unwrap_or(uri);
    let candidate = without_query
        .rsplit(['/', ':'])
        .find(|seg| !seg.is_empty())
        .unwrap_or("");
    let clean_fallback = clean_filename_segment(candidate);
    if clean_fallback.is_empty() {
        "document".to_owned()
    } else {
        clean_fallback
    }
}

fn clean_filename_segment(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let filtered: String = base.chars().filter(|c| !c.is_control()).collect();
    let trimmed = filtered.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

/// Strictly decodes UTF-16 code units from a JNI `jstring` (rejecting unpaired surrogates, empty
/// strings, NULs, and strings exceeding `max_len` UTF-8 bytes).
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn decode_utf16_text(units: &[u16], max_len: usize) -> Option<String> {
    if units.is_empty() || units.len() > max_len {
        return None;
    }
    let decoded = String::from_utf16(units).ok()?;
    sanitize_text(&decoded, max_len)
}

/// Validates and normalizes the raw fields of an Android share payload, deduplicating `content://`
/// URIs in arrival order and returning `None` when nothing shareable remains.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn validate_share_payload(
    text: Option<&str>,
    subject: Option<&str>,
    html: Option<&str>,
    mime: Option<&str>,
    raw_files: &[RawSharedFile],
) -> Option<ValidatedShare> {
    let text = text.and_then(|s| sanitize_text(s, MAX_SHARED_TEXT_LEN));
    let subject = subject.and_then(|s| sanitize_text(s, MAX_SHARED_SUBJECT_LEN));
    let html = html.and_then(|s| sanitize_text(s, MAX_SHARED_TEXT_LEN));
    let mime = mime.and_then(sanitize_mime);

    let mut files = Vec::new();
    for entry in raw_files {
        if files.len() >= MAX_SHARED_FILES {
            break;
        }
        let Some(uri) = sanitize_shared_uri(&entry.uri) else {
            continue;
        };
        if files.iter().any(|existing: &ValidatedSharedFile| existing.uri == uri) {
            continue;
        }
        let name = sanitize_display_name(&entry.name, &uri);
        let file_mime = entry.mime.as_deref().and_then(sanitize_mime);
        files.push(ValidatedSharedFile {
            uri,
            name,
            mime: file_mime,
            size: entry.size,
        });
    }

    if text.is_none() && subject.is_none() && html.is_none() && files.is_empty() {
        return None;
    }

    Some(ValidatedShare {
        text,
        subject,
        html,
        mime,
        files,
    })
}

/// Pure mirror of `RuneActivity` + `RuneView.handleShareIntent`: filters out recreated activities
/// (`savedInstanceState != null`), Recents relaunches (`FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`),
/// non-`ACTION_SEND`/`ACTION_SEND_MULTIPLE` actions, and empty/invalid payloads.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn extract_share_intent(intent: &RawShareIntent<'_>) -> Option<ValidatedShare> {
    if matches!(intent.source, IntentSource::Create { recreated: true }) {
        return None;
    }
    if (intent.flags & FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0 {
        return None;
    }
    if !matches!(intent.action, Some(ACTION_SEND | ACTION_SEND_MULTIPLE)) {
        return None;
    }
    validate_share_payload(
        intent.text,
        intent.subject,
        intent.html,
        intent.mime,
        intent.files,
    )
}

/// Converts a [`ValidatedShare`] into a public [`SharedContent`], materializing each file with
/// `make_handle`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn build_shared_content(
    validated: ValidatedShare,
    mut make_handle: impl FnMut(ValidatedSharedFile) -> FileHandle,
) -> SharedContent {
    let mut content = SharedContent::new();
    if let Some(text) = validated.text {
        content = content.with_text(text);
    }
    if let Some(subject) = validated.subject {
        content = content.with_subject(subject);
    }
    if let Some(html) = validated.html {
        content = content.with_html(html);
    }
    if let Some(mime) = validated.mime {
        content = content.with_mime(mime);
    }
    content.with_files(validated.files.into_iter().map(&mut make_handle))
}

/// Filters `intent` via [`extract_share_intent`], materializes file handles with `make_handle`,
/// and delivers the resulting [`SharedContent`] into `inbox`.
#[cfg(test)]
pub(crate) fn dispatch_share_intent(
    inbox: &Inbox<SharedContent>,
    intent: &RawShareIntent<'_>,
    make_handle: impl FnMut(ValidatedSharedFile) -> FileHandle,
) -> bool {
    let Some(validated) = extract_share_intent(intent) else {
        return false;
    };
    let content = build_shared_content(validated, make_handle);
    inbox.try_receive(content)
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
unsafe fn from_jstring_strict(
    env: *mut rune_core::android_ffi::JNIEnv,
    jstr: rune_core::android_ffi::jstring,
    max_len: usize,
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
        if len_usize > max_len {
            return None;
        }
        let chars = (**env).GetStringChars?(env, jstr, std::ptr::null_mut());
        if chars.is_null() {
            super::bridge::jni_clear_exception(env);
            return None;
        }
        let slice = std::slice::from_raw_parts(chars, len_usize);
        let decoded = decode_utf16_text(slice, max_len);
        if let Some(release) = (**env).ReleaseStringChars {
            release(env, jstr, chars);
        }
        decoded
    }
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
unsafe fn read_jlong_array(env: *mut rune_core::android_ffi::JNIEnv, arr: rune_core::android_ffi::jlongArray) -> Vec<i64> {
    if env.is_null() || arr.is_null() {
        return Vec::new();
    }
    // SAFETY: `env` and `arr` are valid JNI handles; `GetLongArrayRegion` writes `count` longs.
    unsafe {
        let Some(get_len) = (**env).GetArrayLength else {
            return Vec::new();
        };
        let len = get_len(env, arr);
        if super::bridge::jni_clear_exception(env) || len <= 0 {
            return Vec::new();
        }
        let count = (len as usize).min(MAX_SHARED_FILES);
        let mut buf = vec![0i64; count];
        let Some(get_region) = (**env).GetLongArrayRegion else {
            return Vec::new();
        };
        get_region(env, arr, 0, count as rune_core::android_ffi::jsize, buf.as_mut_ptr());
        if super::bridge::jni_clear_exception(env) {
            return Vec::new();
        }
        buf
    }
}

/// Native JNI entry point for `RuneView.nativeReceiveShare`.
///
/// # Safety
/// `env`, `this`, and each non-null JNI handle must be valid for the calling UI thread.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "system" fn native_receive_share(
    env: *mut rune_core::android_ffi::JNIEnv,
    this: rune_core::android_ffi::jobject,
    text: rune_core::android_ffi::jstring,
    subject: rune_core::android_ffi::jstring,
    html: rune_core::android_ffi::jstring,
    mime: rune_core::android_ffi::jstring,
    file_uris: rune_core::android_ffi::jobjectArray,
    file_names: rune_core::android_ffi::jobjectArray,
    file_mimes: rune_core::android_ffi::jobjectArray,
    file_sizes: rune_core::android_ffi::jlongArray,
) -> rune_core::android_ffi::jboolean {
    use std::sync::Arc;

    use rune_core::android_ffi::{JNI_FALSE, JNI_TRUE};

    super::bridge::jni_guard(JNI_FALSE, || {
        // SAFETY: `env` and each handle (possibly null) are valid JNI refs from `RuneView`.
        let (text, subject, html, mime, uris, names, mimes, sizes) = unsafe {
            (
                from_jstring_strict(env, text, MAX_SHARED_TEXT_LEN),
                from_jstring_strict(env, subject, MAX_SHARED_SUBJECT_LEN),
                from_jstring_strict(env, html, MAX_SHARED_TEXT_LEN),
                from_jstring_strict(env, mime, MAX_SHARED_MIME_LEN),
                super::document::read_jstring_array(env, file_uris),
                super::document::read_jstring_array(env, file_names),
                super::document::read_jstring_array(env, file_mimes),
                read_jlong_array(env, file_sizes),
            )
        };

        let raw_files: Vec<RawSharedFile> = uris
            .into_iter()
            .take(MAX_SHARED_FILES)
            .enumerate()
            .map(|(i, uri)| {
                let name = names.get(i).cloned().unwrap_or_default();
                let file_mime = mimes.get(i).filter(|m| !m.is_empty()).cloned();
                let size = sizes.get(i).copied().and_then(|n| u64::try_from(n).ok());
                RawSharedFile {
                    uri,
                    name,
                    mime: file_mime,
                    size,
                }
            })
            .collect();

        let Some(mut validated) = validate_share_payload(
            text.as_deref(),
            subject.as_deref(),
            html.as_deref(),
            mime.as_deref(),
            &raw_files,
        ) else {
            return JNI_FALSE;
        };

        let bridge = if validated.files.is_empty() {
            None
        } else {
            super::host::current_bridge()
        };
        if bridge.is_none() && !validated.files.is_empty() {
            validated.files.clear();
            if validated.text.is_none()
                && validated.subject.is_none()
                && validated.html.is_none()
            {
                return JNI_FALSE;
            }
        }

        let content = build_shared_content(validated, |file| {
            let view_bridge = Arc::clone(
                bridge
                    .as_ref()
                    .expect("bridge checked non-empty before building file handles"),
            );
            FileHandle::from_provider(
                file.name,
                super::document::Document::read_only(view_bridge, file.uri, file.mime, file.size),
            )
        });

        if crate::share::incoming::try_receive(content) {
            super::host::wake_from_jni(env, this);
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}
