//! Linux screen capture via the XDG Desktop Portal (`org.freedesktop.portal.ScreenCast`) over
//! `rune-dbus` and runtime-loaded (`dlopen`) GStreamer 1.0 (`pipewiresrc` -> `appsink`).
//!
//! - Uses `ScreenPickerKind::SystemOwned` because the Wayland compositor/portal owns the source
//!   picker dialog. `ScreenSource::list` returns an empty list, `ScreenSource::thumbnail` returns
//!   `None`, and `ScreenCapture::start` accepts only `ScreenTarget::SystemPicker`.
//! - Reports `MediaPermission::Undetermined` (the portal grants access per session inside its
//!   interactive picker) and invokes `request_permission` callbacks immediately with
//!   `MediaPermission::Undetermined` without spawning a stray picker dialog.
//! - Runs the `CreateSession` -> `SelectSources` -> `Start` -> `OpenPipeWireRemote` handshake and
//!   the GStreamer streaming loop on a dedicated background worker thread so the caller/UI thread
//!   is never blocked. Dropping the session cancels the worker's pollable wakeup without joining.
//! - Reuses `crate::video::linux`'s `dlopen` GStreamer bindings, zero-copy `memory:DMABuf`
//!   extraction (`DMA_DRM` explicit modifiers + legacy linear with `DmabufLifecycle` quarantine),
//!   and pooled CPU fallback into [`NativeSurface`](crate::NativeSurface).
//! - **Exclusion note:** `org.freedesktop.portal.ScreenCast.SelectSources` does not support
//!   excluding individual windows or the application's own windows. `ScreenCaptureConfig::exclude_self`
//!   is therefore ignored by the portal, and passing a non-empty
//!   `ScreenCaptureConfig::exclude_window_numbers` fails closed with
//!   [`ScreenCaptureError::Unsupported`].

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
mod pipeline;
#[cfg(target_os = "linux")]
mod portal;

use super::{ScreenCaptureConfig, ScreenCaptureError, ScreenTarget};
use crate::video::linux::caps::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
};
use crate::video::linux::lifecycle::DmabufLifecycle;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Well-known D-Bus name hosting the XDG desktop portal.
pub(in crate::screen) const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
/// D-Bus object path for the XDG desktop portal.
#[cfg(target_os = "linux")]
pub(super) const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
/// D-Bus interface for the XDG ScreenCast portal.
#[cfg(target_os = "linux")]
pub(super) const SCREENCAST_INTERFACE: &str = "org.freedesktop.portal.ScreenCast";
/// D-Bus interface for XDG portal `Request` handles.
#[cfg(target_os = "linux")]
pub(super) const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
/// Object-path namespace containing all XDG portal `Request` handles.
pub(in crate::screen) const REQUEST_PATH_NAMESPACE: &str =
    "/org/freedesktop/portal/desktop/request";
/// D-Bus interface for XDG portal `Session` handles.
#[cfg(target_os = "linux")]
pub(super) const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";
/// D-Bus bus daemon well-known name.
pub(in crate::screen) const DBUS_NAME: &str = "org.freedesktop.DBus";
/// D-Bus bus daemon object path.
#[cfg(target_os = "linux")]
pub(super) const DBUS_PATH: &str = "/org/freedesktop/DBus";

/// `org.freedesktop.portal.ScreenCast` source-type bit: physical or logical monitors.
pub(in crate::screen) const SOURCE_TYPE_MONITOR: u32 = 1;
/// `org.freedesktop.portal.ScreenCast` source-type bit: individual application windows.
pub(in crate::screen) const SOURCE_TYPE_WINDOW: u32 = 2;
/// `org.freedesktop.portal.ScreenCast` source-type bit: virtual monitors.
#[cfg(test)]
pub(in crate::screen) const SOURCE_TYPE_VIRTUAL: u32 = 4;

/// `org.freedesktop.portal.ScreenCast` cursor-mode bit: cursor omitted from the stream.
pub(in crate::screen) const CURSOR_MODE_HIDDEN: u32 = 1;
/// `org.freedesktop.portal.ScreenCast` cursor-mode bit: cursor composited into stream frames.
pub(in crate::screen) const CURSOR_MODE_EMBEDDED: u32 = 2;
/// `org.freedesktop.portal.ScreenCast` cursor-mode bit: cursor delivered as PipeWire metadata.
#[cfg(test)]
pub(in crate::screen) const CURSOR_MODE_METADATA: u32 = 4;

/// System-memory `appsink` caps accepted for PipeWire screen-capture streams.
///
/// Includes opaque desktop formats (`BGRx`, `RGBx`) commonly advertised by Wayland compositors
/// alongside `BGRA`, `RGBA`, and `NV12`.
pub(in crate::screen) const SCREEN_SYSTEM_APPSINK_CAPS: &str =
    "video/x-raw,format=(string){BGRA,BGRx,RGBA,RGBx,NV12}";

/// Ordered DRM `(fourcc, drm_format_tag, gst_legacy_format)` preference table for screen capture.
///
/// Prefers packed single-plane RGB (`AR24`, `XR24`, `AB24`, `XB24`) ahead of YUV (`NV12`, `P010`)
/// so desktop compositor frames land on `NativeSurface`'s direct-sampled zero-copy Vulkan path.
const SCREEN_DRM_FORMATS: &[(u32, &str, &str)] = &[
    (DRM_FORMAT_ARGB8888, "AR24", "BGRA"),
    (DRM_FORMAT_XRGB8888, "XR24", "BGRx"),
    (DRM_FORMAT_ABGR8888, "AB24", "RGBA"),
    (DRM_FORMAT_XBGR8888, "XB24", "RGBx"),
    (DRM_FORMAT_NV12, "NV12", "NV12"),
    (DRM_FORMAT_P010, "P010", "P010_10LE"),
];

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Validates that `target` and `config` can be honored by `org.freedesktop.portal.ScreenCast`.
pub(in crate::screen) fn validate_start(
    target: &ScreenTarget,
    config: &ScreenCaptureConfig,
) -> Result<(), ScreenCaptureError> {
    if !matches!(target, ScreenTarget::SystemPicker) {
        return Err(ScreenCaptureError::Unsupported(
            "linux screen capture requires ScreenTarget::SystemPicker".into(),
        ));
    }
    if !config.exclude_window_numbers.is_empty() {
        return Err(ScreenCaptureError::Unsupported(
            "excluding windows via exclude_window_numbers is not supported by org.freedesktop.portal.ScreenCast"
                .into(),
        ));
    }
    Ok(())
}

/// Returns a process-unique XDG portal `handle_token` or `session_handle_token` safe for use as a
/// D-Bus object path element (`[A-Za-z0-9_]+`).
pub(in crate::screen) fn next_handle_token(prefix: &str) -> String {
    let n = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    format!("rune_screen_{prefix}_{n}")
}

/// Builds the predicted `org.freedesktop.portal.Request` object path from the session bus's unique
/// connection name (for example `:1.42`) and a `handle_token`.
///
/// Returns `None` if either component is empty or contains characters outside `[A-Za-z0-9_]` after
/// removing the leading `:` and replacing `.` with `_`.
pub(in crate::screen) fn request_path(unique_name: &str, token: &str) -> Option<String> {
    let sender = unique_name.trim_start_matches(':');
    if sender.is_empty()
        || token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let sender = sender.replace('.', "_");
    if !sender
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    Some(format!("{REQUEST_PATH_NAMESPACE}/{sender}/{token}"))
}

/// Selects the `SelectSources` `types` bitmask given the portal's `AvailableSourceTypes` property
/// (`None` when the property could not be read on an older portal).
pub(in crate::screen) fn select_source_types(
    available: Option<u32>,
) -> Result<u32, ScreenCaptureError> {
    let wanted = SOURCE_TYPE_MONITOR | SOURCE_TYPE_WINDOW;
    match available {
        None => Ok(wanted),
        Some(bits) => {
            let masked = bits & wanted;
            if masked != 0 {
                Ok(masked)
            } else {
                Err(ScreenCaptureError::Unsupported(
                    "screen cast portal does not advertise monitor or window sources".into(),
                ))
            }
        }
    }
}

/// Selects the `SelectSources` `cursor_mode` value for `show_cursor` strictly from the bitmask
/// advertised by `AvailableCursorModes`.
///
/// Returns `None` when `AvailableCursorModes` is absent or does not advertise the requested mode,
/// because passing an unadvertised `cursor_mode` causes the portal to close the session.
pub(in crate::screen) const fn select_cursor_mode(
    show_cursor: bool,
    available: Option<u32>,
) -> Option<u32> {
    let Some(bits) = available else {
        return None;
    };
    let desired = if show_cursor {
        CURSOR_MODE_EMBEDDED
    } else {
        CURSOR_MODE_HIDDEN
    };
    if (bits & desired) != 0 {
        Some(desired)
    } else {
        None
    }
}

/// Maps an `org.freedesktop.portal.Request::Response` status code (`0`, `1`, `2`, ...) to a
/// structured [`ScreenCaptureError`].
pub(in crate::screen) fn map_response_code(response: u32) -> Result<(), ScreenCaptureError> {
    match response {
        0 => Ok(()),
        1 => Err(ScreenCaptureError::Cancelled(
            "screen picker was cancelled".into(),
        )),
        2 => Err(ScreenCaptureError::Backend(
            "screen cast portal request failed".into(),
        )),
        other => Err(ScreenCaptureError::Backend(format!(
            "screen cast portal returned unexpected response code {other}"
        ))),
    }
}

/// Normalized shape of one element in the `Start` response `streams: a(ua{sv})` array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::screen) enum StreamTupleShape {
    /// Struct whose first field is a `u32` PipeWire node ID.
    NodeId(u32),
    /// Struct missing its first field or holding a non-`u32` first field.
    MissingOrWrongField,
    /// Array element that is not a D-Bus struct.
    NotAStruct,
}

/// Extracts the first PipeWire `node_id` from normalized `streams: a(ua{sv})` entries.
pub(in crate::screen) fn extract_first_stream_node_id(
    entries: &[StreamTupleShape],
) -> Result<u32, ScreenCaptureError> {
    match entries.first() {
        None => Err(ScreenCaptureError::SourceNotFound(
            "screen cast portal returned no streams".into(),
        )),
        Some(StreamTupleShape::NodeId(id)) => Ok(*id),
        Some(StreamTupleShape::MissingOrWrongField) => Err(ScreenCaptureError::Backend(
            "screen cast stream entry missing node id".into(),
        )),
        Some(StreamTupleShape::NotAStruct) => Err(ScreenCaptureError::Backend(
            "screen cast stream entry had unexpected shape".into(),
        )),
    }
}

/// Whether `name` is a syntactically valid D-Bus unique connection name (for example `:1.42`).
pub(in crate::screen) fn is_unique_bus_name(name: &str) -> bool {
    if name.len() > 255 {
        return false;
    }
    let Some(rest) = name.strip_prefix(':') else {
        return false;
    };
    let mut parts = rest.split('.');
    let (Some(first), Some(second)) = (parts.next(), parts.next()) else {
        return false;
    };
    std::iter::once(first)
        .chain(std::iter::once(second))
        .chain(parts)
        .all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// Whether `path` sits strictly beneath [`REQUEST_PATH_NAMESPACE`].
pub(in crate::screen) fn is_request_path_in_namespace(path: &str) -> bool {
    path.strip_prefix(REQUEST_PATH_NAMESPACE)
        .is_some_and(|rest| rest.len() > 1 && rest.starts_with('/'))
}

/// Whether an incoming `Request::Response` or `Session::Closed` signal originated from the exact
/// resolved unique portal bus name `portal_owner` and targets `expected_path`.
///
/// Rejects missing senders, well-known names (which cannot match wire signal headers directly),
/// spoofed peers, and signals addressed to a different object path.
pub(in crate::screen) fn matches_portal_signal(
    sender: Option<&str>,
    path: Option<&str>,
    portal_owner: &str,
    expected_path: &str,
) -> bool {
    is_unique_bus_name(portal_owner) && sender == Some(portal_owner) && path == Some(expected_path)
}

/// Explicit teardown lifecycle state for the Linux GStreamer screen-capture pipeline.
///
/// Keeps explicit teardown and `Drop` strictly idempotent so a second teardown call can never
/// drain quarantined DMA-BUF samples or drop a quarantined PipeWire FD after a failed
/// `GST_STATE_NULL` transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::screen) enum TeardownState {
    /// Pipeline has not been torn down yet.
    Active,
    /// `set_null()` confirmed `GST_STATE_NULL`; quarantined samples and PipeWire FD were released.
    Stopped,
    /// `set_null()` failed to confirm `GST_STATE_NULL`; quarantined samples and PipeWire FD were
    /// permanently retained/forgotten so they cannot be recycled while a pipeline may still run.
    Quarantined,
}

/// Advances `state` out of [`TeardownState::Active`] at most once, releasing quarantined DMA-BUF
/// samples and `pw_fd` only when `confirmed_null` is `true` and quarantining them otherwise.
///
/// Returns `false` without touching `dmabuf_lifecycle` or `pw_fd` when teardown already ran.
pub(in crate::screen) fn finalize_teardown<S, F>(
    state: &mut TeardownState,
    confirmed_null: bool,
    dmabuf_lifecycle: &Arc<DmabufLifecycle<S>>,
    pw_fd: &mut Option<F>,
) -> bool {
    if *state != TeardownState::Active {
        return false;
    }
    if confirmed_null {
        *state = TeardownState::Stopped;
        dmabuf_lifecycle.mark_pipeline_stopped();
        drop(pw_fd.take());
    } else {
        *state = TeardownState::Quarantined;
        Arc::clone(dmabuf_lifecycle).retain_unstopped();
        if let Some(fd) = pw_fd.take() {
            std::mem::forget(fd);
        }
    }
    true
}

/// Whether `raw` is a syntactically valid D-Bus object path for a portal session handle.
pub(in crate::screen) fn is_valid_session_handle(raw: &str) -> bool {
    if raw.is_empty() || !raw.starts_with('/') || raw.contains("//") {
        return false;
    }
    if raw.len() > 1 && raw.ends_with('/') {
        return false;
    }
    raw.bytes()
        .all(|b| b == b'/' || b == b'_' || b.is_ascii_alphanumeric())
}

/// Whether an `org.freedesktop.DBus::NameOwnerChanged` signal means the portal instance serving
/// our active request or session disappeared or was replaced.
pub(in crate::screen) fn portal_owner_lost(
    active_owner: Option<&str>,
    sender: Option<&str>,
    name: &str,
    old_owner: &str,
    new_owner: &str,
) -> bool {
    if name != PORTAL_DEST || sender != Some(DBUS_NAME) {
        return false;
    }
    match active_owner.filter(|owner| !owner.is_empty()) {
        Some(active) => old_owner == active && new_owner != active,
        None => !old_owner.is_empty() && old_owner != new_owner,
    }
}

/// Whether a D-Bus error name indicates that the portal service, interface, or method is absent or
/// failed D-Bus activation on this desktop.
pub(in crate::screen) fn is_unavailable_error_name(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.NotSupported"
            | "org.freedesktop.DBus.Error.Spawn.ExecFailed"
            | "org.freedesktop.DBus.Error.Spawn.ForkFailed"
            | "org.freedesktop.DBus.Error.Spawn.ChildExited"
            | "org.freedesktop.DBus.Error.Spawn.ChildSignaled"
            | "org.freedesktop.DBus.Error.Spawn.Failed"
            | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound"
            | "org.freedesktop.DBus.Error.Spawn.FileInvalid"
            | "org.freedesktop.DBus.Error.Spawn.PermissionsInvalid"
            | "org.freedesktop.portal.Error.NotFound"
    )
}

fn format_error_detail(base: &str, message: &str) -> String {
    let detail = message.trim().trim_end_matches('.');
    if detail.is_empty() {
        base.to_owned()
    } else {
        format!("{base}: {detail}")
    }
}

/// Classifies a D-Bus error name and optional diagnostic message into a [`ScreenCaptureError`].
pub(in crate::screen) fn classify_dbus_error(
    name: Option<&str>,
    message: &str,
) -> ScreenCaptureError {
    match name {
        Some(
            "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.portal.Error.NotAllowed",
        ) => ScreenCaptureError::PermissionDenied(format_error_detail(
            "screen capture permission was denied",
            message,
        )),
        Some("org.freedesktop.portal.Error.Cancelled") => ScreenCaptureError::Cancelled(
            format_error_detail("screen picker was cancelled", message),
        ),
        Some(n) if is_unavailable_error_name(n) => ScreenCaptureError::Unsupported(
            format_error_detail(&format!("screen cast portal is unavailable ({n})"), message),
        ),
        Some(n) => ScreenCaptureError::Backend(format_error_detail(
            &format!("screen cast portal error ({n})"),
            message,
        )),
        None => ScreenCaptureError::Backend(format_error_detail(
            "screen cast portal request failed",
            message,
        )),
    }
}

/// Builds the GStreamer `appsink` caps string for Linux screen capture.
///
/// Prefers explicit-modifier `memory:DMABuf` (`DMA_DRM`) RGB formats ahead of YUV, followed by
/// legacy linear `memory:DMABuf` formats (when supported) and [`SCREEN_SYSTEM_APPSINK_CAPS`].
pub(in crate::screen) fn build_screen_appsink_caps(
    import_formats: &[(u32, u64)],
    allow_dmabuf: bool,
) -> String {
    if !allow_dmabuf || import_formats.is_empty() {
        return SCREEN_SYSTEM_APPSINK_CAPS.to_owned();
    }

    let mut drm_entries: Vec<String> = Vec::new();
    let mut legacy_linear: Vec<&'static str> = Vec::new();

    for &(fourcc, drm_tag, gst_legacy) in SCREEN_DRM_FORMATS {
        for &(cand_fourcc, modifier) in import_formats {
            if cand_fourcc != fourcc || modifier == DRM_FORMAT_MOD_INVALID {
                continue;
            }
            let entry = if modifier == DRM_FORMAT_MOD_LINEAR {
                if !legacy_linear.contains(&gst_legacy) {
                    legacy_linear.push(gst_legacy);
                }
                drm_tag.to_owned()
            } else {
                format!("{drm_tag}:0x{modifier:016x}")
            };
            if !drm_entries.contains(&entry) {
                drm_entries.push(entry);
            }
        }
    }

    if drm_entries.is_empty() {
        return SCREEN_SYSTEM_APPSINK_CAPS.to_owned();
    }

    let mut out = format!(
        "video/x-raw(memory:DMABuf),format=(string)DMA_DRM,drm-format=(string){{{}}}",
        drm_entries.join(","),
    );
    if !legacy_linear.is_empty() {
        out.push_str("; video/x-raw(memory:DMABuf),format=(string){");
        out.push_str(&legacy_linear.join(","));
        out.push('}');
    }
    out.push_str("; ");
    out.push_str(SCREEN_SYSTEM_APPSINK_CAPS);
    out
}

/// Minimum interval in nanoseconds between published frames for `fps`.
pub(in crate::screen) const fn min_frame_interval_nanos(fps: u32) -> u64 {
    let clamped = if fps == 0 { 1 } else { fps };
    1_000_000_000 / clamped as u64
}

#[cfg(target_os = "linux")]
mod live {
    use super::super::{
        ListCallback, MediaPermission, PermissionCallback, ScreenListOptions, ScreenPickerKind,
        ThumbnailCallback,
    };

    pub(in crate::screen) const IS_SUPPORTED: bool = true;
    pub(in crate::screen) const PICKER_KIND: ScreenPickerKind = ScreenPickerKind::SystemOwned;

    pub(in crate::screen) fn permission() -> MediaPermission {
        MediaPermission::Undetermined
    }

    pub(in crate::screen) fn request_permission(callback: PermissionCallback) {
        callback(MediaPermission::Undetermined);
    }

    pub(in crate::screen) fn list(_options: ScreenListOptions, callback: ListCallback) {
        callback(Vec::new());
    }

    pub(in crate::screen) fn thumbnail(
        _source_id: &str,
        _max_size: u32,
        callback: ThumbnailCallback,
    ) {
        callback(None);
    }
}

#[cfg(target_os = "linux")]
pub(in crate::screen) use live::{
    IS_SUPPORTED, PICKER_KIND, list, permission, request_permission, thumbnail,
};
#[cfg(target_os = "linux")]
pub(in crate::screen) use pipeline::{LinuxSession, start};
#[cfg(all(target_os = "linux", test))]
pub(in crate::screen) use portal::{
    parse_session_handle, parse_streams_node_id, response_rule, session_closed_rule,
};
