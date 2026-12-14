//! Pure-Rust state machine, source validation, URI encoding, timing helpers, and diagnostics for
//! the Linux GStreamer playback backend.
//!
//! Kept free of `unsafe` and Linux-only FFI so every unit test runs on Linux, macOS, and Windows.

use super::super::phases::{Effect, Event, Item, LOAD_PATIENCE, Stage, step};
use super::super::{Control, Kind, MediaSource, MediaStream, Meta};
use crate::native_surface::ByteFrame;
use rune_core::time::Instant;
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
#[cold]
#[inline(never)]
pub(super) fn format_gst_error(message: &str, debug: Option<&str>) -> String {
    let msg = message.trim();
    let base = if msg.is_empty() { "GStreamer playback error" } else { msg };
    let hint = debug
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .and_then(|d| {
            if contains_ascii_ignore_case(d, b"missing") && contains_ascii_ignore_case(d, b"plugin") {
                Some("missing GStreamer codec plugin")
            } else {
                None
            }
        });
    match hint {
        Some(extra) => format!("{base} ({extra}; {MISSING_GSTREAMER_HINT})"),
        None => base.to_owned(),
    }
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
pub(super) fn validate_source_syntax(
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
pub(super) struct StubDmabuf {
    pub(super) size: [u32; 2],
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
}

/// Number of timed-out / incomplete GPU-read dmabuf samples quarantined before automatically
/// downgrading the pipeline to system-memory caps so the hardware decoder pool never starves.
pub(super) const QUARANTINE_DOWNGRADE_CAP: usize = 8;
/// Hard upper bound on quarantined samples per pipeline (covers any in-flight samples already
/// pulled before the downgrade takes effect).
const QUARANTINE_HARD_CAP: usize = QUARANTINE_DOWNGRADE_CAP * 2;

/// Classification of a `Dmabuf::on_read` completion result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadCompletionKind {
    /// Vulkan provably finished reading/copying the dmabuf (`Ok(())`): safe to return the
    /// `GstSample` to the decoder's `GstBufferPool` immediately.
    Completed,
    /// Deferred Vulkan import failed before any GPU submission: safe to drop the `GstSample`
    /// immediately and downgrade the pipeline to system-memory caps.
    ImportFailed,
    /// GPU wait timed out, device was lost, or the read thread stopped while a GPU copy was in
    /// flight: quarantine the `GstSample` until the pipeline tears down to `GST_STATE_NULL`.
    IncompleteGpuRead,
}

/// Classifies a `Dmabuf::on_read` callback result into [`ReadCompletionKind`].
pub(super) fn classify_read_result(result: &Result<(), String>) -> ReadCompletionKind {
    match result {
        Ok(()) => ReadCompletionKind::Completed,
        Err(msg) if msg.starts_with("wait for the dmabuf copy:") => {
            ReadCompletionKind::IncompleteGpuRead
        }
        Err(_) => ReadCompletionKind::ImportFailed,
    }
}

struct QuarantineInner<T> {
    stopped: bool,
    samples: Vec<T>,
}

/// Per-pipeline dmabuf downgrade signal and bounded sample quarantine.
///
/// Prevents a hardware decoder's `GstBufferPool` from overwriting a dmabuf whose GPU read timed
/// out or was abandoned during read-thread shutdown while the pipeline is still live, and signals
/// the worker thread to downgrade `appsink` to system-memory caps on deferred Vulkan import
/// failure or quarantine pressure.
pub(super) struct DmabufLifecycle<T> {
    downgrade_requested: std::sync::atomic::AtomicBool,
    quarantine: std::sync::Mutex<QuarantineInner<T>>,
}

impl<T> Default for DmabufLifecycle<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> DmabufLifecycle<T> {
    pub(super) fn new() -> Self {
        Self {
            downgrade_requested: std::sync::atomic::AtomicBool::new(false),
            quarantine: std::sync::Mutex::new(QuarantineInner {
                stopped: false,
                samples: Vec::new(),
            }),
        }
    }

    pub(super) fn request_downgrade(&self) {
        self.downgrade_requested.store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn is_downgrade_requested(&self) -> bool {
        self.downgrade_requested.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Processes a completed, failed, or timed-out `Dmabuf::on_read` callback for `sample`.
    pub(super) fn handle_read_result(&self, sample: T, result: &Result<(), String>) {
        match classify_read_result(result) {
            ReadCompletionKind::Completed => drop(sample),
            ReadCompletionKind::ImportFailed => {
                self.request_downgrade();
                drop(sample);
            }
            ReadCompletionKind::IncompleteGpuRead => {
                let overflow = {
                    let mut q = crate::lock::lock(&self.quarantine);
                    if q.stopped {
                        Some(sample)
                    } else if q.samples.len() < QUARANTINE_HARD_CAP {
                        q.samples.push(sample);
                        if q.samples.len() >= QUARANTINE_DOWNGRADE_CAP {
                            self.request_downgrade();
                        }
                        None
                    } else {
                        self.request_downgrade();
                        Some(sample)
                    }
                };
                drop(overflow);
            }
        }
    }

    /// Called strictly AFTER the GStreamer pipeline has transitioned to `GST_STATE_NULL` so
    /// quarantined samples release only once the hardware decoder is stopped.
    pub(super) fn mark_pipeline_stopped(&self) {
        let drained = {
            let mut q = crate::lock::lock(&self.quarantine);
            q.stopped = true;
            std::mem::take(&mut q.samples)
        };
        drop(drained);
    }

    #[cfg(test)]
    pub(super) fn quarantined_len(&self) -> usize {
        crate::lock::lock(&self.quarantine).samples.len()
    }
}

/// One decoded video frame ready to push into [`NativeSurface`](crate::NativeSurface).
pub(super) enum DecodedFrame {
    /// System-memory frame unpacked on CPU (`push_bytes`).
    Bytes(ByteFrame),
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
        source: &ResolvedSource,
        headers: &[(String, String)],
        kind: Kind,
        muted: bool,
        volume: f32,
    ) -> Result<(), String>;
    fn stop_worker(&mut self);
    fn item(&self) -> Item;
    fn meta(&self) -> Option<Meta>;
    fn set_muted(&mut self, muted: bool);
    fn set_volume(&mut self, volume: f32);
    fn seek_to(&mut self, at: f64, exact: bool, rate: f32);
    fn set_rate(&mut self, rate: f32);
    fn restart(&mut self, rate: f32);
    fn current_time(&self) -> f64;
    fn seeking(&self) -> bool;
    fn ended(&self) -> bool;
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

/// Applies one batch of [`phases::Effect`]s to `host`, converting `SnapForStep` and `StepBy` into
/// exact seeks (GStreamer `playbin3` steps frame-accurately via `GST_SEEK_FLAG_ACCURATE`).
fn carry_effects(
    c: &mut Control,
    host: &mut impl LinuxMediaHost,
    effects: rune_core::machine::Effects<Effect>,
) {
    for effect in effects {
        match effect {
            Effect::Placeholder
            | Effect::AskPoster(..)
            | Effect::ShowPoster
            | Effect::Orient
            | Effect::SetOutputDevice
            | Effect::MakePlayer => {}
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
        let resolved = match resolve_source_for_open(source, headers) {
            Ok(resolved) => resolved,
            Err(err) => {
                c.fail(err);
                return false;
            }
        };
        if let Err(err) = host.start_worker(&resolved, headers, c.kind, c.muted, c.volume) {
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
