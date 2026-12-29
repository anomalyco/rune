//! Pure-Rust autoplugging policy for Linux GStreamer `appsrc://` in-memory byte streams.
//!
//! Caller-supplied bytes must only be demuxed and decoded locally; they must never trigger
//! GStreamer to autoplug adaptive-streaming, playlist, SDP, network, file, or URI-handler
//! elements that could follow embedded URIs to remote hosts or local paths.

use std::ffi::c_int;

/// `GstURIType::GST_URI_UNKNOWN` (`<gst/gsturi.h>`): factory is not a `GstURIHandler`.
pub(super) const URI_TYPE_UNKNOWN: c_int = 0;

/// `GstAutoplugSelectResult::GST_AUTOPLUG_SELECT_TRY` (GStreamer `playback` plugin ABI).
pub(super) const AUTOPLUG_SELECT_TRY: c_int = 0;

/// `GstAutoplugSelectResult::GST_AUTOPLUG_SELECT_SKIP` (GStreamer `playback` plugin ABI).
pub(super) const AUTOPLUG_SELECT_SKIP: c_int = 2;

/// Factory name prefixes that parse playlists, adaptive manifests, SDP/RTSP/RTP sessions, or
/// external-reference lists and must never be autoplugged on an `appsrc://` byte stream.
const BLOCKED_FACTORY_PREFIXES: &[&str] = &[
    "hlsdemux",
    "dashdemux",
    "mssdemux",
    "sdpdemux",
    "adaptivedemux",
    "rtsp",
    "uridecodebin",
    "urisourcebin",
    "playbin",
    "avdemux_hls",
    "avdemux_applehttp",
    "avdemux_dash",
    "avdemux_sdp",
    "avdemux_rtsp",
    "avdemux_rtp",
    "avdemux_sap",
    "avdemux_concat",
    "avdemux_image2",
    "avdemux_m3u8",
    "avdemux_http",
    "avdemux_mmsh",
    "avdemux_mmst",
    "avdemux_gopher",
    "avdemux_icecast",
];

/// `GstCaps` structure media types representing playlists, adaptive manifests, SDP descriptions,
/// or network-transport streams that must never be autoplugged on an `appsrc://` byte stream.
const BLOCKED_CAPS_MEDIA_TYPES: &[&str] = &[
    "application/x-hls",
    "application/vnd.apple.mpegurl",
    "audio/mpegurl",
    "audio/x-mpegurl",
    "application/dash+xml",
    "application/vnd.ms-sstr+xml",
    "application/sdp",
    "application/x-rtp",
    "application/x-rtcp",
    "application/x-srtp",
    "application/x-srtcp",
    "application/x-rtsp",
    "application/xspf+xml",
    "application/smil",
    "application/smil+xml",
    "audio/x-scpls",
    "audio/x-ms-asx",
    "video/x-ms-asx",
    "text/uri-list",
];

/// Returns `true` when `factory_name` identifies a known playlist, adaptive-streaming, SDP,
/// network, or nested URI-bin element factory that must be skipped for `appsrc://` streams.
pub(super) fn is_blocked_appsrc_factory_name(factory_name: &str) -> bool {
    if factory_name.is_empty() {
        return true;
    }
    BLOCKED_FACTORY_PREFIXES.iter().any(|prefix| {
        factory_name
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

/// Returns `true` when a `GstElementFactory` `klass` metadata string (`/`-separated tokens, such
/// as `"Codec/Demuxer/Adaptive"` or `"Codec/Demuxer/Network/RTP"`) indicates an element that may
/// perform adaptive fetching, network I/O, file I/O, playlist resolution, or act as a source.
pub(super) fn is_blocked_appsrc_factory_klass(klass: &str) -> bool {
    if klass.trim().is_empty() {
        return true;
    }
    klass.split('/').any(|part| {
        let token = part.trim();
        token.eq_ignore_ascii_case("Adaptive")
            || token.eq_ignore_ascii_case("Network")
            || token.eq_ignore_ascii_case("Source")
            || token.eq_ignore_ascii_case("Playlist")
            || token.eq_ignore_ascii_case("File")
    })
}

/// Returns `true` when a `GstCaps` structure media type represents a playlist, adaptive manifest,
/// SDP session description, or network-transport stream that must not be autoplugged from an
/// `appsrc://` byte stream.
pub(super) fn is_blocked_appsrc_caps_media_type(media_type: &str) -> bool {
    if media_type.is_empty() {
        return true;
    }
    BLOCKED_CAPS_MEDIA_TYPES
        .iter()
        .any(|blocked| media_type.eq_ignore_ascii_case(blocked))
}

/// Whether a GLib `GType` name belongs to a `playbin3`-style bin that does not expose
/// `autoplug-select` directly and must never receive `appsrc://` bytes.
#[inline]
pub(super) fn is_forbidden_appsrc_bin_type_name(name: &str) -> bool {
    matches!(name, "GstURIDecodeBin3" | "GstDecodeBin3" | "GstURISourceBin" | "GstPlayBin3")
}

/// Decides whether `decodebin` / `uridecodebin` / `parsebin` may try `factory` for `caps` on an
/// `appsrc://` byte stream.
///
/// Fails closed ([`AUTOPLUG_SELECT_SKIP`]) on missing or invalid metadata, empty caps, any
/// `GstURIHandler` factory, or any blocked factory name, `klass`, or caps media type.
pub(super) fn appsrc_autoplug_select_decision<'a>(
    factory_name: Option<&str>,
    factory_klass: Option<&str>,
    uri_type: c_int,
    caps_media_types: impl IntoIterator<Item = Option<&'a str>>,
) -> c_int {
    if uri_type != URI_TYPE_UNKNOWN {
        return AUTOPLUG_SELECT_SKIP;
    }
    let Some(name) = factory_name else {
        return AUTOPLUG_SELECT_SKIP;
    };
    if is_blocked_appsrc_factory_name(name) {
        return AUTOPLUG_SELECT_SKIP;
    }
    let Some(klass) = factory_klass else {
        return AUTOPLUG_SELECT_SKIP;
    };
    if is_blocked_appsrc_factory_klass(klass) {
        return AUTOPLUG_SELECT_SKIP;
    }
    let mut count = 0usize;
    for media_type in caps_media_types {
        count += 1;
        let Some(media_type) = media_type else {
            return AUTOPLUG_SELECT_SKIP;
        };
        if is_blocked_appsrc_caps_media_type(media_type) {
            return AUTOPLUG_SELECT_SKIP;
        }
    }
    if count == 0 {
        return AUTOPLUG_SELECT_SKIP;
    }
    AUTOPLUG_SELECT_TRY
}
