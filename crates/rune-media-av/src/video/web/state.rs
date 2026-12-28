//! Web (`wasm32`) media playback via hidden `<video>` and `<audio>` elements, driven through
//! Rune's [`step`](crate::video::phases::step) state machine.
//!
//! Video draws into a pooled `Rgba8Unorm` GPU texture via
//! `Queue::copy_external_image_to_texture` (WebGPU and WebGL2), uploading only when
//! `requestVideoFrameCallback` or a media frame event (`loadeddata`, `seeked`, `resize`)
//! reports a new frame. Paused and off-screen clips re-arm no callbacks and upload nothing.
//!
//! Pure-Rust validation, error mapping, metadata parsing, frame-upload deduplication and turn
//! driving live here unconditionally under `cfg(test)` so native test runs verify the state
//! machine without a browser.

mod playback;

pub(super) use playback::*;

use crate::video::Kind;

/// Minimum `HTMLMediaElement.readyState` for metadata (`HAVE_METADATA`).
pub(super) const HAVE_METADATA: u16 = 1;
/// Minimum `HTMLMediaElement.readyState` for a decodable current video frame (`HAVE_CURRENT_DATA`).
pub(super) const HAVE_CURRENT_DATA: u16 = 2;
/// Minimum `HTMLMediaElement.readyState` to advance playback past the current frame (`HAVE_FUTURE_DATA`).
pub(super) const HAVE_FUTURE_DATA: u16 = 3;

/// Snapshot of a `<video>` element's frame readiness and callback tokens for upload deduplication.
#[derive(Clone, Copy, Debug)]
pub(super) struct FrameSample {
    pub(super) ready_state: u16,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rvfc_token: u64,
    pub(super) rvfc_media_time: Option<f64>,
    pub(super) event_token: u64,
    pub(super) current_time: f64,
}

/// Tracks whether the current `<video>` frame differs from the last frame uploaded to
/// `NativeSurface`, avoiding redundant GPU texture copies while paused or between video frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct FrameUploadTracker {
    rvfc_supported: bool,
    last_rvfc_token: u64,
    last_event_token: u64,
    last_uploaded_time: Option<f64>,
    uploaded_once: bool,
}

impl FrameUploadTracker {
    pub(super) fn new(rvfc_supported: bool) -> Self {
        Self { rvfc_supported, ..Self::default() }
    }

    pub(super) fn rvfc_supported(&self) -> bool {
        self.rvfc_supported
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")), allow(dead_code))]
    pub(super) fn has_uploaded(&self) -> bool {
        self.uploaded_once
    }

    /// Returns `Some(pts)` when the current video frame should be pushed to `NativeSurface` and
    /// uploaded to the GPU texture, or `None` when the cached texture is still up to date.
    pub(super) fn should_upload(&self, sample: FrameSample) -> Option<f64> {
        if sample.ready_state < HAVE_CURRENT_DATA || sample.width == 0 || sample.height == 0 {
            return None;
        }
        let current = sanitize_time(sample.current_time);
        let rvfc_new = sample.rvfc_token > self.last_rvfc_token;
        let event_new = sample.event_token > self.last_event_token;
        let time_moved = !self.rvfc_supported
            && self.last_uploaded_time.is_none_or(|prev| (current - prev).abs() > 1e-6);
        if !self.uploaded_once || rvfc_new || event_new || time_moved {
            let pts = if rvfc_new {
                sample.rvfc_media_time.map(sanitize_time).unwrap_or(current)
            } else {
                current
            };
            Some(pts)
        } else {
            None
        }
    }

    /// Records that a frame was pushed to `NativeSurface`.
    pub(super) fn mark_uploaded(&mut self, rvfc_token: u64, event_token: u64, pts: f64) {
        self.last_rvfc_token = rvfc_token;
        self.last_event_token = event_token;
        self.last_uploaded_time = Some(sanitize_time(pts));
        self.uploaded_once = true;
    }
}

/// Whether pausing playback (`rate == 0.0`) should cancel a pending `requestVideoFrameCallback`.
///
/// Keeps a one-shot callback armed while the element is still waiting on its initial frame or an
/// in-flight seek so the browser populates the video frame backing resource; once that single
/// callback fires while paused, it clears its handle without re-arming.
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")), allow(dead_code))]
pub(super) const fn should_cancel_rvfc_on_pause(has_uploaded: bool, seeking: bool) -> bool {
    has_uploaded && !seeking
}

pub(super) fn sanitize_time(t: f64) -> f64 {
    if t.is_finite() && t >= 0.0 { t } else { 0.0 }
}

/// Result of checking whether a web media element should be exposed for `Player::js_element`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ElementAccess {
    /// Headless run (playback not enabled) or failed clip: return `None`.
    Unavailable,
    /// Underlying `<video>` / `<audio>` element already exists: return it without driving.
    Ready,
    /// Active playback, non-failed clip, no element yet: drive once to validate and create lazily.
    Create,
}

/// Classifies how `Player::js_element` should obtain the detached DOM media element.
pub(super) fn classify_element_access(
    playback_enabled: bool,
    failed: bool,
    has_element: bool,
) -> ElementAccess {
    if !playback_enabled || failed {
        ElementAccess::Unavailable
    } else if has_element {
        ElementAccess::Ready
    } else {
        ElementAccess::Create
    }
}

/// Classifies how `Player::request_picture_in_picture` should obtain the detached `<video>`.
///
/// Audio clips never support Picture-in-Picture and return [`ElementAccess::Unavailable`].
pub(super) fn classify_pip_access(
    kind: Kind,
    playback_enabled: bool,
    failed: bool,
    has_element: bool,
) -> ElementAccess {
    if kind != Kind::Video {
        return ElementAccess::Unavailable;
    }
    classify_element_access(playback_enabled, failed, has_element)
}

/// Whether a web clip can enter Picture-in-Picture given DOM capability flags.
pub(super) const fn can_enter_pip(
    kind: Kind,
    playback_enabled: bool,
    failed: bool,
    doc_pip_enabled: bool,
    video_pip_disabled: bool,
    has_request_method: bool,
) -> bool {
    matches!(kind, Kind::Video)
        && playback_enabled
        && !failed
        && doc_pip_enabled
        && !video_pip_disabled
        && has_request_method
}

/// Updates cached Picture-in-Picture state from a browser event, returning `true` when it changed.
pub(super) fn apply_pip_state(current: &mut bool, active: bool) -> bool {
    if *current == active {
        return false;
    }
    *current = active;
    true
}

/// Validates a WebVTT subtitle track URL for browser `<track src="...">` loading.
///
/// Accepts `http(s)://`, `blob:`, `data:`, and relative URLs; rejects empty strings, `file:` URLs,
/// and Windows local filesystem paths (matching [`validate_source`]).
pub(super) fn validate_track_url(url: &str) -> Result<String, &'static str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("text track URL is empty");
    }
    if trimmed.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:")) {
        return Err("local file:// text track URLs aren't supported on web");
    }
    let has_windows_drive = trimmed.as_bytes().get(1) == Some(&b':')
        && trimmed.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    if has_windows_drive || trimmed.contains('\\') {
        return Err("local filesystem text track paths aren't supported on web");
    }
    Ok(trimmed.to_owned())
}

pub(super) use crate::video::text_track::{
    TextTrackRegistry, TextTrackSpec, TrackReplaceOutcome, join_active_cues,
};

impl TextTrackRegistry {
    pub(super) fn mode_for(&self, id: u64, in_pip: bool, pip_native_captions: bool) -> TrackMode {
        desired_track_mode(self.active() == Some(id), in_pip, pip_native_captions)
    }

    /// Registers a WebVTT track. Returns `Some((id, view_dirty))`, or `None` for an invalid URL.
    pub(super) fn add(&mut self, url: &str, language: &str, label: Option<&str>) -> Option<(u64, bool)> {
        let url = validate_track_url(url).ok()?;
        self.add_validated(url, language, label)
    }

    /// Replaces track `id` in place, keeping its ID and whether it is active.
    /// Returns `None` if `url` is invalid or `id` does not exist.
    pub(super) fn replace(
        &mut self,
        id: u64,
        url: &str,
        language: &str,
        label: Option<&str>,
    ) -> Option<TrackReplaceOutcome> {
        let url = validate_track_url(url).ok()?;
        self.replace_validated(id, url, language, label, false)
    }
}

/// Desired DOM `TextTrack.mode` for a registered WebVTT subtitle track.
///
/// Active tracks default to `"hidden"` so the browser fetches the WebVTT resource, updates
/// `activeCues`, and fires `cuechange` for Rune-drawn overlays without double-rendering browser
/// captions. When `pip_native_captions` is opted in and the `<video>` element is in
/// Picture-in-Picture, the active track switches to `"showing"` so the PiP window renders native
/// captions while `activeCues` and `cuechange` continue updating per the HTML spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrackMode {
    Disabled,
    Hidden,
    Showing,
}

impl TrackMode {
    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")), allow(dead_code))]
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Hidden => "hidden",
            Self::Showing => "showing",
        }
    }
}

/// Computes the desired DOM `TextTrack.mode` for a registered WebVTT track.
///
/// Inactive tracks stay [`TrackMode::Disabled`]. Active tracks use [`TrackMode::Showing`] only
/// while in Picture-in-Picture with native PiP captions enabled; otherwise they use
/// [`TrackMode::Hidden`] so the main canvas surface never double-renders browser captions.
pub(super) fn desired_track_mode(
    is_active: bool,
    in_pip: bool,
    pip_native_captions: bool,
) -> TrackMode {
    if !is_active {
        TrackMode::Disabled
    } else if in_pip && pip_native_captions {
        TrackMode::Showing
    } else {
        TrackMode::Hidden
    }
}
