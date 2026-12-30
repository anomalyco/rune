//! Pure-Rust formatting for GStreamer bus errors and `missing-plugin` element messages.

use super::super::Kind;
use super::state::{MISSING_GSTREAMER_HINT, is_gst_not_negotiated};

/// Maximum distinct missing-plugin descriptions retained per `GstBusRef`.
const MAX_MISSING_PLUGINS: usize = 8;

fn contains_ascii_ignore_case(haystack: &str, needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Returns `true` when a GStreamer error message or debug string indicates a missing plugin or
/// codec (matching both `plugin` and GStreamer's hyphenated `plug-in` wording).
pub(super) fn is_missing_plugin_text(text: &str) -> bool {
    (contains_ascii_ignore_case(text, b"missing")
        && (contains_ascii_ignore_case(text, b"plugin")
            || contains_ascii_ignore_case(text, b"plug-in")))
        || contains_ascii_ignore_case(text, b"no suitable plugins")
        || contains_ascii_ignore_case(text, b"no decoder available")
}

/// Records a human-readable label from a GStreamer `missing-plugin` element message, deduplicated
/// and bounded to [`MAX_MISSING_PLUGINS`].
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn record_missing_plugin(
    list: &mut Vec<String>,
    name: Option<&str>,
    detail: Option<&str>,
    kind: Option<&str>,
) {
    fn clean(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|s| !s.is_empty())
    }
    if list.len() >= MAX_MISSING_PLUGINS {
        return;
    }
    let label = match (clean(name), clean(detail), clean(kind)) {
        (Some(n), _, _) => n.to_owned(),
        (None, Some(d), Some(k)) => format!("{d} {k}"),
        (None, Some(d), None) => d.to_owned(),
        (None, None, _) => return,
    };
    if !list.iter().any(|existing| existing == &label) {
        list.push(label);
    }
}

/// Formats a GStreamer bus error message concisely without leaking raw multiline debug dumps,
/// appending any recorded `missing-plugin` descriptions and [`MISSING_GSTREAMER_HINT`].
#[cold]
#[inline(never)]
pub(super) fn format_gst_error_with_missing(
    message: &str,
    debug: Option<&str>,
    missing_plugins: &[String],
) -> String {
    let msg = message.trim();
    let base = if msg.is_empty() { "GStreamer playback error" } else { msg };
    if !missing_plugins.is_empty() {
        let names = missing_plugins.join(", ");
        format!("{base} (missing GStreamer plugin: {names}; {MISSING_GSTREAMER_HINT})")
    } else if is_missing_plugin_text(base) || debug.is_some_and(is_missing_plugin_text) {
        format!("{base} (missing GStreamer codec plugin; {MISSING_GSTREAMER_HINT})")
    } else if is_gst_not_negotiated(base, debug) && !is_gst_not_negotiated(base, None) {
        format!("{base} (not-negotiated)")
    } else {
        base.to_owned()
    }
}

/// Returns `true` when a GStreamer bus error should trigger a single pipeline rebuild with
/// `memory:DMABuf` disabled (system-memory `appsink` caps only).
///
/// Only retries non-live video pipelines that currently advertise dmabuf caps when the error
/// reports failed caps or allocation negotiation (such as a VA-API decoder rejecting `DMA_DRM`
/// with `not-negotiated`) rather than a missing plugin.
pub(super) fn should_retry_without_dmabuf(
    kind: Kind,
    dmabuf_disabled: bool,
    is_live_stream: bool,
    not_negotiated: bool,
    message: &str,
) -> bool {
    kind == Kind::Video
        && !dmabuf_disabled
        && !is_live_stream
        && not_negotiated
        && !is_missing_plugin_text(message)
}
