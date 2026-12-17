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

fn normalize_label(label: Option<&str>) -> Option<String> {
    label.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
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

/// Normalized description of a registered WebVTT subtitle track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TextTrackSpec {
    pub(super) id: u64,
    pub(super) revision: u64,
    pub(super) url: String,
    pub(super) language: String,
    pub(super) label: Option<String>,
}

/// Outcome of [`TextTrackRegistry::replace`] when the target track ID and URL are valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrackReplaceOutcome {
    /// Whether the underlying DOM `<track>` element must be recreated.
    pub(super) dom_dirty: bool,
    /// Whether previously displayed active cue text was cleared and views must re-run.
    pub(super) view_dirty: bool,
}

/// Filters empty cue strings while preserving internal newlines and DOM ordering.
pub(super) fn normalize_cue_texts(cues: impl IntoIterator<Item = String>) -> Vec<String> {
    cues.into_iter().filter(|s| !s.is_empty()).collect()
}

/// Joins active cue texts with newlines, returning `None` when no cues are active.
pub(super) fn join_active_cues(cues: &[String]) -> Option<String> {
    (!cues.is_empty()).then(|| cues.join("\n"))
}

/// Pure-Rust WebVTT text-track registry and active-cue cache for a web `Player`.
///
/// The first track added to an empty registry is selected automatically so single-track callers can
/// read active cues immediately. Adding additional tracks preserves the current selection,
/// including an explicit `None` disable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TextTrackRegistry {
    next_id: u64,
    next_revision: u64,
    tracks: Vec<TextTrackSpec>,
    active: Option<u64>,
    active_cues: Vec<String>,
}

impl TextTrackRegistry {
    pub(super) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub(super) fn tracks(&self) -> &[TextTrackSpec] {
        &self.tracks
    }

    pub(super) fn active(&self) -> Option<u64> {
        self.active
    }

    pub(super) fn active_cues(&self) -> &[String] {
        &self.active_cues
    }

    pub(super) fn has_revision(&self, id: u64, revision: u64) -> bool {
        self.tracks.iter().any(|t| t.id == id && t.revision == revision)
    }

    pub(super) fn mode_for(&self, id: u64, in_pip: bool, pip_native_captions: bool) -> TrackMode {
        desired_track_mode(self.active == Some(id), in_pip, pip_native_captions)
    }

    /// Registers a WebVTT track. Returns `Some((id, view_dirty))`, or `None` for an invalid URL.
    pub(super) fn add(&mut self, url: &str, language: &str, label: Option<&str>) -> Option<(u64, bool)> {
        let url = validate_track_url(url).ok()?;
        let id = self.next_id.checked_add(1)?;
        self.next_id = id;
        self.next_revision = self.next_revision.wrapping_add(1);
        let was_empty = self.tracks.is_empty();
        self.tracks.push(TextTrackSpec {
            id,
            revision: self.next_revision,
            url,
            language: language.trim().to_owned(),
            label: normalize_label(label),
        });
        if was_empty {
            self.active = Some(id);
            self.active_cues.clear();
            Some((id, true))
        } else {
            Some((id, false))
        }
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
        let language = language.trim().to_owned();
        let label = normalize_label(label);
        let track = self.tracks.iter_mut().find(|t| t.id == id)?;
        if track.url == url && track.language == language && track.label == label {
            return Some(TrackReplaceOutcome { dom_dirty: false, view_dirty: false });
        }
        self.next_revision = self.next_revision.wrapping_add(1);
        track.revision = self.next_revision;
        track.url = url;
        track.language = language;
        track.label = label;
        let view_dirty = if self.active == Some(id) {
            let had_cues = !self.active_cues.is_empty();
            self.active_cues.clear();
            had_cues
        } else {
            false
        };
        Some(TrackReplaceOutcome { dom_dirty: true, view_dirty })
    }

    /// Removes track `id`. Returns `Some(view_dirty)` if removed, or `None` if unknown.
    pub(super) fn remove(&mut self, id: u64) -> Option<bool> {
        let pos = self.tracks.iter().position(|t| t.id == id)?;
        self.tracks.remove(pos);
        if self.active == Some(id) {
            self.active = None;
            self.active_cues.clear();
            Some(true)
        } else {
            Some(false)
        }
    }

    /// Removes all tracks and clears active state. Returns `(dom_dirty, view_dirty)`.
    pub(super) fn clear(&mut self) -> (bool, bool) {
        let dom_dirty = !self.tracks.is_empty();
        let view_dirty = self.active.is_some() || !self.active_cues.is_empty();
        self.tracks.clear();
        self.active = None;
        self.active_cues.clear();
        (dom_dirty, view_dirty)
    }

    /// Selects track `id` (or disables all tracks when `None`).
    /// Returns `Some(changed)` if valid, or `None` when `Some(id)` does not match a track.
    pub(super) fn select(&mut self, id: Option<u64>) -> Option<bool> {
        if let Some(target) = id
            && !self.tracks.iter().any(|t| t.id == target)
        {
            return None;
        }
        if self.active == id {
            return Some(false);
        }
        self.active = id;
        self.active_cues.clear();
        Some(true)
    }

    /// Replaces the cached active cues after normalization, returning `true` if they changed.
    pub(super) fn set_active_cues(&mut self, cues: Vec<String>) -> bool {
        let normalized = normalize_cue_texts(cues);
        if self.active_cues == normalized {
            return false;
        }
        self.active_cues = normalized;
        true
    }

    /// Clears cached active cues, returning `true` if any were present.
    pub(super) fn clear_active_cues(&mut self) -> bool {
        if self.active_cues.is_empty() {
            return false;
        }
        self.active_cues.clear();
        true
    }
}
