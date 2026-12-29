//! Pure-Rust state machine, source validation, URI encoding, timing helpers, and diagnostics for
//! the Linux GStreamer playback backend.
//!
//! Kept free of `unsafe` and Linux-only FFI so every unit test runs on Linux, macOS, and Windows.

use super::super::phases::{Effect, Event, Item, LOAD_PATIENCE, Stage, step};
use super::super::{Control, Kind, MediaSource, MediaStream, Meta};
use crate::native_surface::ByteFrame;
use rune_core::time::Instant;
use std::ffi::CStr;
use std::path::Path;
use std::time::Duration;

/// Nanoseconds per second in GStreamer's `GstClockTime`.
pub(super) const GST_SECOND: u64 = 1_000_000_000;
/// Sentinel value for an unset `GstClockTime` (`GST_CLOCK_TIME_NONE`).
pub(super) const GST_CLOCK_TIME_NONE: u64 = u64::MAX;

/// Safety heartbeat while playing or waiting on a seek. The GStreamer worker thread wakes windows
/// immediately when a new frame, seek completion, EOS, or error arrives; this only guarantees
/// progress if a stream stalls.
const HEARTBEAT: Duration = Duration::from_millis(250);

/// Grace duration a paused or muted-undrawn pipeline stays in `GST_STATE_PAUSED` before parking
/// to `GST_STATE_NULL` (tearing down demux, multiqueue, and decoder threads while keeping `Meta`
/// and the last presented frame).
pub(super) const PARK_IDLE: Duration = Duration::from_secs(3);

/// Duration without a UI `pull()` before a playing video treats itself as undrawn (off-tree,
/// occluded, minimized, or DPMS-off).
pub(super) const UNDRAWN_PAUSE: Duration = Duration::from_millis(250);

/// Maximum time the post-preroll / post-restart `pts == 0` frame is held in `latest_frame` before
/// releasing if the UI never consumes it.
pub(super) const FIRST_FRAME_HOLD_MAX: Duration = Duration::from_millis(500);

/// Hint appended to runtime errors when GStreamer shared libraries or core plugins are absent.
pub(super) const MISSING_GSTREAMER_HINT: &str =
    "install GStreamer 1.0 runtime libraries (libgstreamer-1.0, libgstapp-1.0, libgstvideo-1.0) \
     and plugins (gst-plugins-base, gst-plugins-good, gst-plugins-bad, gst-libav)";

/// Formats a clear diagnostic when a required GStreamer shared library cannot be loaded via
/// `dlopen` on a minimal Linux host.
#[cold]
#[inline(never)]
pub(super) fn format_missing_library_error(library: &str, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("GStreamer runtime library {library} is unavailable ({MISSING_GSTREAMER_HINT})")
    } else {
        format!(
            "GStreamer runtime library {library} is unavailable ({detail}); {MISSING_GSTREAMER_HINT}"
        )
    }
}

/// Formats a clear diagnostic when a required GStreamer plugin element factory is missing.
#[cold]
#[inline(never)]
pub(super) fn format_missing_element_error(element: &str) -> String {
    format!("GStreamer element '{element}' is not installed; {MISSING_GSTREAMER_HINT}")
}

fn contains_ascii_ignore_case(haystack: &str, needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Formats a GStreamer bus error message concisely without leaking raw multiline debug dumps.
#[cfg_attr(not(test), allow(dead_code))]
#[cold]
#[inline(never)]
pub(super) fn format_gst_error(message: &str, debug: Option<&str>) -> String {
    super::diagnostics::format_gst_error_with_missing(message, debug, &[])
}

/// Returns `true` when a GStreamer error message or debug string reports failed caps negotiation.
pub(crate) fn is_gst_not_negotiated(message: &str, debug: Option<&str>) -> bool {
    let has = |s: &str| {
        [b"not-negotiated".as_slice(), b"could not negotiate", b"failed to negotiate"]
            .iter()
            .any(|n| contains_ascii_ignore_case(s, n))
    };
    has(message) || debug.is_some_and(has)
}

/// `playbin`/`playbin3` `flags` property string for a playback session.
///
/// Video-only and headless video pipelines omit `audio` and `soft-volume` so `playbin` never
/// instantiates or probes a system audio sink (`pulsesink`/`alsasink`).
pub(super) const fn playbin_flags(kind: Kind, headless: bool, video_only: bool) -> &'static CStr {
    match (kind, headless, video_only) {
        (Kind::Video, true, _) | (Kind::Video, false, true) => c"video",
        (Kind::Video, false, false) => c"video+audio+soft-volume",
        (Kind::Audio, true, _) => c"audio",
        (Kind::Audio, false, _) => c"audio+soft-volume",
    }
}

/// Whether a direct child element name of `playbin`/`playbin3` identifies its `playsink`
/// child (which owns the audio sink that may block inside ALSA/PipeWire `prepare()`).
pub(super) fn is_playsink_element_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("playsink") else {
        return false;
    };
    rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit())
}

/// Validated playback target passed to the GStreamer pipeline builder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ResolvedSource {
    /// A `file://`, `http(s)://`, or streaming URI understood by `playbin3` / `playbin`.
    Uri(String),
    /// An in-memory byte stream served via `appsrc://`.
    AppSrc(MediaStream),
}

/// Validates HTTP request headers so neither names nor values contain NUL/CRLF characters.
/// Header values are never included in returned error messages.
pub(super) fn validate_headers(headers: &[(String, String)]) -> Result<(), String> {
    for (name, value) in headers {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n' || b == b':')
        {
            return Err("invalid HTTP request header name".into());
        }
        if value.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
            return Err(invalid(format_args!("invalid HTTP request header value for '{trimmed}'")));
        }
    }
    Ok(())
}

/// Fast, side-effect-free syntax validation run when a [`Player`](super::super::Player) is
/// constructed. Never touches the filesystem or loads GStreamer.
pub(in crate::video) fn validate_source_syntax(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<(), String> {
    validate_headers(headers)?;
    match source {
        MediaSource::File(path) => {
            let Some(raw) = path.to_str() else {
                return Err("media path is not valid UTF-8".into());
            };
            if raw.trim().is_empty() {
                return Err("media path is empty".into());
            }
            if raw.bytes().any(|b| b == 0) {
                return Err("media path contains a NUL byte".into());
            }
            Ok(())
        }
        MediaSource::Url(url) => validate_url(url).map(|_| ()),
        MediaSource::Stream(stream) => {
            if stream.is_live_segments() { return Err("segment-based live streams (MediaStream::live_segments) are currently supported on macOS and iOS; use MediaStream::live on Linux".into()); }
            if stream.is_empty() {
                return Err("media stream is empty".into());
            }
            Ok(())
        }
    }
}

/// Validates a URL string for GStreamer playback. Rejects empty URLs, control characters,
/// unsupported schemes, and remote `file://` hosts.
pub(super) fn validate_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("media URL is empty".into());
    }
    if trimmed.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err("media URL contains invalid control characters".into());
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err("media URL is missing a scheme".into());
    };
    if scheme.eq_ignore_ascii_case("http")
        || scheme.eq_ignore_ascii_case("https")
        || scheme.eq_ignore_ascii_case("rtsp")
        || scheme.eq_ignore_ascii_case("rtsps")
        || scheme.eq_ignore_ascii_case("rtp")
        || scheme.eq_ignore_ascii_case("udp")
    {
        if rest.is_empty() {
            return Err("media URL has an empty host".into());
        }
        Ok(trimmed.to_owned())
    } else if scheme.eq_ignore_ascii_case("file") {
        // Only local file URLs (`file:///...` or `file://localhost/...`) are permitted.
        if rest.starts_with('/') {
            Ok(trimmed.to_owned())
        } else if let Some(after) = rest.strip_prefix("localhost/") {
            Ok(format!("file:///{after}"))
        } else {
            Err("unsupported file URL host (only local file:/// URLs are allowed)".into())
        }
    } else {
        Err(invalid(format_args!("unsupported media URL scheme '{}'", scheme.to_ascii_lowercase())))
    }
}

/// Percent-encodes an absolute POSIX path into a `file://` URI.
pub(super) fn percent_encode_file_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity("file://".len() + path.len() + 16);
    out.push_str("file://");
    if !path.starts_with('/') {
        out.push('/');
    }
    for &b in path.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Resolves a local filesystem path into a validated `file://` URI, verifying the target exists
/// and is a regular file.
pub(super) fn path_to_file_uri(path: &Path) -> Result<String, String> {
    let Some(raw) = path.to_str() else {
        return Err("media path is not valid UTF-8".into());
    };
    if raw.trim().is_empty() {
        return Err("media path is empty".into());
    }
    if raw.bytes().any(|b| b == 0) {
        return Err("media path contains a NUL byte".into());
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| invalid(format_args!("could not resolve current directory: {e}")))?
            .join(path)
    };
    let meta = std::fs::metadata(&abs).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("no such file: {}", path.display())
        } else {
            format!("cannot read {}: {e}", path.display())
        }
    })?;
    if !meta.is_file() {
        return Err(invalid(format_args!("not a file: {}", path.display())));
    }
    let canonical = std::fs::canonicalize(&abs).unwrap_or(abs);
    let Some(s) = canonical.to_str() else {
        return Err("resolved media path is not valid UTF-8".into());
    };
    Ok(percent_encode_file_path(s))
}

/// Resolves a [`MediaSource`] into a [`ResolvedSource`] right before opening a GStreamer pipeline.
pub(super) fn resolve_source_for_open(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<ResolvedSource, String> {
    validate_headers(headers)?;
    match source {
        MediaSource::File(path) => path_to_file_uri(path).map(ResolvedSource::Uri),
        MediaSource::Url(url) => validate_url(url).map(ResolvedSource::Uri),
        MediaSource::Stream(stream) => {
            if stream.is_live_segments() { return Err("segment-based live streams (MediaStream::live_segments) are currently supported on macOS and iOS; use MediaStream::live on Linux".into()); }
            if stream.is_empty() {
                return Err("media stream is empty".into());
            }
            Ok(ResolvedSource::AppSrc(stream.clone()))
        }
    }
}

/// Converts seconds into a non-negative GStreamer nanosecond timestamp.
pub(super) fn secs_to_gst_ns(seconds: f64) -> i64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    let ns = (seconds * (GST_SECOND as f64)).round();
    if ns >= (i64::MAX as f64) { i64::MAX } else { ns as i64 }
}

/// Converts a GStreamer `GstClockTime` (nanoseconds) into seconds, returning `None` for
/// `GST_CLOCK_TIME_NONE`.
pub(super) fn gst_ns_to_secs(ns: u64) -> Option<f64> {
    if ns == GST_CLOCK_TIME_NONE {
        None
    } else {
        Some((ns as f64) / (GST_SECOND as f64))
    }
}

/// Sanitizes a playback timestamp in seconds to a finite non-negative value.
pub(super) fn sanitize_time(t: f64) -> f64 {
    if t.is_finite() && t >= 0.0 { t } else { 0.0 }
}

/// Normalizes a queried GStreamer duration in nanoseconds into a `Meta.duration` value.
/// Returns `f64::INFINITY` for live/unknown-length streams so `phases::step` does not mistake a
/// zero duration for immediate EOS.
pub(super) fn normalize_duration_ns(dur_ns: Option<i64>) -> f64 {
    match dur_ns {
        Some(ns) if ns > 0 => (ns as f64) / (GST_SECOND as f64),
        _ => f64::INFINITY,
    }
}

/// Cross-platform stand-in payload for [`DecodedFrame::Dmabuf`] so `LinuxMediaHost` turn tests
/// exercise both delivery variants on non-Linux hosts.
#[cfg(not(target_os = "linux"))]
pub(crate) struct StubDmabuf {
    pub(super) size: [u32; 2],
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
}

/// One decoded video frame ready to push into [`NativeSurface`](crate::NativeSurface).
pub(crate) enum DecodedFrame {
    /// System-memory frame unpacked on CPU (`push_bytes`).
    #[cfg_attr(not(test), allow(dead_code))]
    Bytes(ByteFrame),
    /// System-memory frame unpacked into reusable pooled plane buffers.
    PooledBytes(crate::frame::plane_pool::PooledByteFrame),
    /// System-memory frame borrowing directly from a read-mapped `GstBuffer`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    MappedBytes(crate::native_surface::MappedByteFrame),
    /// Zero-copy Linux dmabuf frame imported on the Vulkan GPU (`push_dmabuf`).
    #[cfg(target_os = "linux")]
    Dmabuf(crate::native_surface::linux::Dmabuf),
    /// Cross-platform stand-in for a dmabuf frame on non-Linux test hosts.
    #[cfg(not(target_os = "linux"))]
    Dmabuf(StubDmabuf),
}

/// Abstract host for one Linux GStreamer playback session, implemented by the live GStreamer
/// worker wrapper on Linux and by a mock host in cross-platform unit tests.
pub(super) trait LinuxMediaHost {
    fn has_worker(&self) -> bool;
    fn start_worker(
        &mut self,
        source: &MediaSource,
        headers: &[(String, String)],
        kind: Kind,
        video_only: bool,
        muted: bool, volume: f32, output_device: Option<&str>,
    ) -> Result<(), String>;
    fn stop_worker(&mut self);
    fn item(&self) -> Item;
    fn meta(&self) -> Option<Meta>;
    fn set_muted(&mut self, muted: bool);
    fn set_volume(&mut self, volume: f32);
    fn set_output_device(&mut self, _device_id: Option<&str>) {}
    fn seek_to(&mut self, at: f64, exact: bool, rate: f32);
    fn set_rate(&mut self, rate: f32);
    fn restart(&mut self, rate: f32);
    fn current_time(&self) -> f64;
    fn seeking(&self) -> bool;
    fn ended(&self) -> bool;
    fn buffering(&self) -> bool { false }
    fn note_pulled(&mut self, now: Instant);
    fn take_frame(&mut self, alloc_id: &mut dyn FnMut() -> u64) -> Option<(DecodedFrame, f64, u64)>;
    fn push_frame(&mut self, frame: DecodedFrame, frame_id: u64) -> Result<(), String>;
}

/// Whether a seek targets the start of the clip (`pts ~ 0`) whose first frame must be held in
/// `latest_frame` until consumed by the UI.
#[inline]
pub(super) fn is_start_seek(at: f64, restart: bool) -> bool {
    restart || sanitize_time(at) <= 0.001
}

/// Result of evaluating the `hold_first_frame` latch before advancing playback or pulling a newer
/// sample from `appsink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FirstFrameHold {
    /// No `pts == 0` frame is currently being held; playback and pulls proceed normally.
    Inactive,
    /// The `pts == 0` frame is queued in `latest_frame`; wait up to the remaining timeout until
    /// `take_frame()` consumes it.
    Hold(Duration),
    /// The safety timeout elapsed without UI consumption; clear the latch and continue.
    Expired,
}

/// Evaluates whether the worker should hold the `pts == 0` first frame (while queued in
/// `latest_frame` or pushed to `NativeSurface` awaiting its first GPU submit) instead of
/// advancing to frame 1/2 before frame 0 is drawn.
pub(super) fn check_first_frame_hold(
    hold_first_frame: bool,
    held_since: Option<Instant>,
    awaiting_first_present: bool,
    now: Instant,
) -> FirstFrameHold {
    if !hold_first_frame {
        return FirstFrameHold::Inactive;
    }
    let Some(since) = held_since else {
        return FirstFrameHold::Inactive;
    };
    if !awaiting_first_present {
        return FirstFrameHold::Inactive;
    }
    let elapsed = now.saturating_duration_since(since);
    if elapsed >= FIRST_FRAME_HOLD_MAX {
        FirstFrameHold::Expired
    } else {
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - elapsed)
    }
}

/// Pure-Rust latch tracking the `pts == 0` first-frame hold lifecycle across initial start,
/// start/loop seeks, UI frame consumption (`take_frame`), GPU submit (`note_frame_submitted`),
/// and bounded timeout expiry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FirstFrameLatch {
    armed: bool,
    held_since: Option<Instant>,
    held_frame_id: Option<u64>,
}

impl FirstFrameLatch {
    pub(super) const fn new(kind: Kind) -> Self {
        Self { armed: matches!(kind, Kind::Video), held_since: None, held_frame_id: None }
    }

    pub(super) fn on_seek(&mut self, at: f64, restart: bool) {
        self.armed = is_start_seek(at, restart);
        self.held_since = None;
        self.held_frame_id = None;
    }

    pub(super) fn arm(&mut self) {
        self.armed = true;
        self.held_since = None;
        self.held_frame_id = None;
    }

    pub(super) fn clear(&mut self) {
        self.armed = false;
        self.held_since = None;
        self.held_frame_id = None;
    }

    pub(super) const fn is_holding(&self) -> bool {
        self.armed && self.held_since.is_some()
    }

    pub(super) fn on_frame_queued(&mut self, now: Instant) -> bool {
        if !self.armed {
            return false;
        }
        if self.held_since.is_none() {
            self.held_since = Some(now);
        }
        true
    }

    pub(super) fn on_frame_taken(&mut self, frame_id: u64, now: Instant) {
        if self.armed && self.held_since.is_some() {
            self.held_frame_id = Some(frame_id);
            self.held_since = Some(now);
        }
    }

    pub(super) fn on_frame_submitted(&mut self, frame_id: u64) -> bool {
        if self.armed && self.held_frame_id.is_some_and(|id| frame_id >= id) {
            self.clear();
            true
        } else {
            false
        }
    }

    pub(super) const fn is_awaiting_present(&self, has_latest_frame: bool) -> bool {
        self.is_holding() && (has_latest_frame || self.held_frame_id.is_some())
    }

    pub(super) fn poll(&mut self, has_latest_frame: bool, now: Instant) -> FirstFrameHold {
        let hold = check_first_frame_hold(
            self.armed,
            self.held_since,
            has_latest_frame || self.held_frame_id.is_some(),
            now,
        );
        if hold == FirstFrameHold::Expired {
            self.clear();
        }
        hold
    }
}

/// Pure-Rust decision for how the Linux GStreamer worker drives, suppresses, or parks its
/// pipeline on each loop turn once initial preroll has completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkerDrive {
    /// Playing video while drawn: unpack `appsink` samples and wake windows when needed.
    PlayUnpack,
    /// Playing unmuted audible video while undrawn: keep audio playing while pulling and dropping
    /// `GstSampleRef` without `sample.unpack()` or `wake_windows()`.
    PlayDropVideo,
    /// Playing audio-only clip.
    PlayAudio,
    /// Transition an active `Playing` pipeline to `GST_STATE_PAUSED` (either because the user
    /// paused or because a muted/silent video became undrawn) and start the `PARK_IDLE` timer.
    PausePipeline { undrawn: bool },
    /// Pipeline is `Paused` within the `PARK_IDLE` (3 s) grace window: sleep once for the
    /// remaining duration on `cv.wait_timeout`. `undrawn` is true when a muted/silent playing
    /// clip entered paused wait without going through `PausePipeline` (for example after
    /// `hold_first_frame` expired while off-screen), so the worker marks `undrawn_suppressed`
    /// before sleeping and wakes immediately on `note_pulled()`.
    WaitBeforePark { remaining: Duration, undrawn: bool },
    /// `PARK_IDLE` (3 s) elapsed while paused or muted-undrawn: drop the pipeline to
    /// `GST_STATE_NULL` so GStreamer tears down demux, multiqueue, and decoder threads.
    ParkToNull,
    /// Pipeline is parked (`None` / `GST_STATE_NULL`): block indefinitely on `cv.wait` (0
    /// wakeups/s) until resumed, seeked, or poked by `note_pulled()`.
    WaitParkedForever,
    /// Pipeline is parked (`None`) and must rebuild, re-preroll, and seek to its target position.
    Unpark,
}

/// Snapshot of worker state passed to [`decide_worker_drive`].
#[derive(Clone, Copy, Debug)]
pub(super) struct WorkerDriveInput {
    pub(super) kind: Kind,
    pub(super) want_playing: bool,
    pub(super) has_pending_seek: bool,
    pub(super) seeking: bool,
    pub(super) eos: bool,
    pub(super) want_muted: bool,
    pub(super) has_audio: bool,
    pub(super) is_parked: bool,
    pub(super) applied_playing: bool,
    pub(super) paused_since: Option<Instant>,
    pub(super) last_pulled_at: Instant,
    pub(super) now: Instant,
}

/// Pure decision function governing paused 3 s park-to-null, infinite parked wait, muted/silent
/// undrawn auto-pause, unmuted undrawn unpack suppression, and unpark resume.
pub(super) fn decide_worker_drive(input: WorkerDriveInput) -> WorkerDrive {
    let undrawn = input.kind == Kind::Video
        && input.now.saturating_duration_since(input.last_pulled_at) > UNDRAWN_PAUSE;
    let audible = !input.want_muted && input.has_audio;

    if input.has_pending_seek {
        return if input.is_parked {
            WorkerDrive::Unpark
        } else if input.kind == Kind::Video {
            WorkerDrive::PlayUnpack
        } else {
            WorkerDrive::PlayAudio
        };
    }

    if input.seeking && !input.is_parked {
        return if input.kind == Kind::Video {
            WorkerDrive::PlayUnpack
        } else {
            WorkerDrive::PlayAudio
        };
    }

    let should_play = input.want_playing && !input.eos && !(undrawn && !audible);
    if should_play {
        if input.is_parked {
            return WorkerDrive::Unpark;
        }
        return match input.kind {
            Kind::Audio => WorkerDrive::PlayAudio,
            Kind::Video if undrawn => WorkerDrive::PlayDropVideo,
            Kind::Video => WorkerDrive::PlayUnpack,
        };
    }

    if input.is_parked {
        return WorkerDrive::WaitParkedForever;
    }

    if input.applied_playing {
        return WorkerDrive::PausePipeline { undrawn: input.want_playing && !input.eos };
    }

    let since = input.paused_since.unwrap_or(input.now);
    let elapsed = input.now.saturating_duration_since(since);
    if elapsed >= PARK_IDLE {
        WorkerDrive::ParkToNull
    } else {
        WorkerDrive::WaitBeforePark {
            remaining: PARK_IDLE - elapsed,
            undrawn: input.want_playing && !input.eos,
        }
    }
}

/// Whether storing a newly unpacked video frame should call `wake_windows()`.
///
/// Suppresses redundant wakeups while an unconsumed `latest_frame` is already queued in
/// `WorkerState` or while the video is undrawn (unless metadata changed or an active seek just
/// completed).
#[inline]
pub(super) fn should_wake_on_video_frame(
    had_queued_frame: bool,
    undrawn: bool,
    meta_changed: bool,
    seek_cleared: bool,
) -> bool {
    if meta_changed || seek_cleared {
        return true;
    }
    !undrawn && !had_queued_frame
}

/// Whether pausing should discard an unconsumed `latest_frame` (preserves seeks, held first frame, EOS).
#[inline]
pub(super) const fn should_drop_queued_frame_on_pause(
    seeking: bool, has_pending_seek: bool, holding_first_frame: bool, eos: bool,
) -> bool {
    !seeking && !has_pending_seek && !holding_first_frame && !eos
}

/// Whether `AsyncDone` expects a preroll pull (snapshot before clearing `prerolling_unpark`).
#[inline]
pub(super) const fn should_finish_preroll_on_async_done(
    ready: bool, prerolling_unpark: bool, seeking: bool, awaiting_cpu_replacement: bool,
) -> bool {
    !ready || prerolling_unpark || seeking || awaiting_cpu_replacement
}

/// Whether a newly unpacked live sample should be queued and eligible to wake the owner.
#[inline]
pub(super) const fn should_keep_live_video_frame(
    want_playing: bool, seek_cleared: bool, seeking: bool,
) -> bool {
    want_playing || seek_cleared || seeking
}

/// Applies one batch of [`phases::Effect`]s to `host`, converting `SnapForStep` and `StepBy` into
/// exact seeks (GStreamer `playbin3` steps frame-accurately via `GST_SEEK_FLAG_ACCURATE`).
fn carry_effects(
    c: &mut Control,
    host: &mut impl LinuxMediaHost,
    effects: rune_core::machine::Effects<Effect>,
) {
    for effect in effects {
        match effect {
            Effect::AskPoster(..)
            | Effect::ShowPoster
            | Effect::Orient | Effect::MakePlayer => {}
            Effect::SetOutputDevice => host.set_output_device(c.output_device.as_deref()),
            Effect::DropPlayer => host.stop_worker(),
            Effect::ReadFacts => {
                if let Some(meta) = host.meta() {
                    c.open(Ok(meta));
                }
            }
            Effect::SetMuted(muted) => host.set_muted(muted),
            Effect::SetVolume(volume) => host.set_volume(volume),
            Effect::SeekTo { at, exact } => host.seek_to(at, exact, c.rate),
            Effect::SnapForStep { attempt, .. } => {
                let next = step(c, Event::SnapDone { attempt, finished: false });
                carry_effects(c, host, next);
            }
            Effect::StepBy { fallback, .. } => host.seek_to(fallback, true, c.rate),
            Effect::SetRate(rate) => host.set_rate(rate),
            Effect::Restart(rate) => host.restart(rate),
        }
    }
}

/// Runs one pull (video) or drive turn (audio / edit reconciliation) through [`phases::step`]
/// against `host`.
///
/// Returns `true` while the clip remains active (loading, playing, or awaiting a seek).
pub(super) fn run_linux_turn(
    c: &mut Control,
    source: &MediaSource,
    headers: &[(String, String)],
    host: &mut impl LinuxMediaHost,
    now: Instant,
    push_video: bool,
) -> bool {
    if c.failed() {
        let eff = step(c, Event::Release);
        carry_effects(c, host, eff);
        if host.has_worker() {
            host.stop_worker();
        }
        return false;
    }

    if !c.stage.has_player() || !host.has_worker() {
        let dev = c.output_device.as_deref();
        if let Err(err) = host.start_worker(source, headers, c.kind, c.video_only, c.muted, c.volume, dev) {
            c.fail(err);
            return false;
        }
        let eff = step(c, Event::PlayerMade { created: now });
        carry_effects(c, host, eff);
    }

    if c.kind == Kind::Video && push_video && host.has_worker() {
        host.note_pulled(now);
    }

    let item = host.item();
    let eff = step(c, Event::Item { item, now });
    carry_effects(c, host, eff);
    if !c.stage.has_player() || c.failed() {
        return false;
    }
    if c.stage.ready()
        && let Some(meta) = host.meta()
        && c.meta != Some(meta)
    {
        c.open(Ok(meta));
    }

    let eff = step(c, Event::Reconcile { now });
    carry_effects(c, host, eff);

    if !c.stage.ready() {
        c.sync_buffering(host.buffering());
        return true;
    }

    let mut frame_landed = None;
    if c.kind == Kind::Video
        && push_video
        && !host.seeking()
        && let Some((frame, pts, id)) = host.take_frame(&mut || c.next_frame_id())
    {
        match host.push_frame(frame, id) {
            Ok(()) => {
                let clean_pts = sanitize_time(pts);
                frame_landed = Some(clean_pts);
                let eff = step(c, Event::Framed { shown: clean_pts });
                carry_effects(c, host, eff);
            }
            Err(err) => {
                c.fail(err);
                let eff = step(c, Event::Release);
                carry_effects(c, host, eff);
                return false;
            }
        }
    }

    if !host.seeking() {
        let current = sanitize_time(host.current_time());
        let stopped = host.ended();
        let frame_time = if c.kind == Kind::Video {
            Some(frame_landed.or(c.presented).unwrap_or(current))
        } else {
            None
        };
        let eff = step(c, Event::Follow { current, stopped, frame_time, now });
        carry_effects(c, host, eff);
    }

    let eff = step(c, Event::Finish { now });
    carry_effects(c, host, eff);
    c.sync_buffering(host.has_worker() && host.buffering());
    c.active() && !c.failed()
}

/// Computes the next wake deadline for a Linux video clip so paused clips sleep indefinitely and
/// active clips wake on a gentle heartbeat if the worker has not already woken the window.
pub(super) fn next_due(c: &Control, now: Instant) -> Option<Instant> {
    if c.failed() {
        return None;
    }
    match c.stage {
        Stage::Loading { created, .. } => Some(created + LOAD_PATIENCE),
        Stage::Ready { settle, .. } => {
            if c.playing() || settle.waiting() {
                Some(now + HEARTBEAT)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
