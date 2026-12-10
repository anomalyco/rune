//! Web (`wasm32`) media playback via hidden `<video>` and `<audio>` elements, driven through
//! Rune's [`phases::step`](super::phases::step) state machine.
//!
//! Video draws into a pooled `Rgba8Unorm` GPU texture via
//! `Queue::copy_external_image_to_texture` (WebGPU and WebGL2), uploading only when
//! `requestVideoFrameCallback` or a media frame event (`loadeddata`, `seeked`, `resize`)
//! reports a new frame. Paused and off-screen clips re-arm no callbacks and upload nothing.
//!
//! Pure-Rust validation, error mapping, metadata parsing, frame-upload deduplication and turn
//! driving live here unconditionally under `cfg(test)` so native test runs verify the state
//! machine without a browser.

use super::super::phases::{Effect, Event, Item, LOAD_PATIENCE, Run, Stage, step};
use super::super::{Control, Kind, MediaSource, MediaStream, Meta};
use rune_core::time::Instant;
use std::time::Duration;

/// Safety heartbeat while playing with `requestVideoFrameCallback` (or waiting on a paused seek):
/// `requestVideoFrameCallback` and DOM events (`seeked`, `ended`, `error`) wake immediately,
/// while this keeps `time()` and timeouts advancing without spinning 120 Hz rAF.
const HEARTBEAT: Duration = Duration::from_millis(250);

/// Minimum `HTMLMediaElement.readyState` for metadata (`HAVE_METADATA`).
pub(super) const HAVE_METADATA: u16 = 1;
/// Minimum `HTMLMediaElement.readyState` for a decodable current video frame (`HAVE_CURRENT_DATA`).
pub(super) const HAVE_CURRENT_DATA: u16 = 2;

/// Validates a clip's source and headers for web playback, returning the URL string to assign to
/// `HTMLMediaElement.src`.
///
/// Custom HTTP request headers fail loudly because `<video>` and `<audio>` elements cannot send
/// request headers. `file://` URLs and local filesystem paths are rejected; relative asset paths
/// (such as `Player::audio("sounds/tap.m4a")`) resolve against the document base URL. In-memory
/// streams validate to a synthetic `rune-stream:` URL; the browser host replaces it with a Blob
/// object URL before creating the element.
pub(super) fn validate_source(
    source: &MediaSource,
    headers: &[(String, String)],
    _kind: Kind,
) -> Result<String, String> {
    if !headers.is_empty() {
        return Err(
            "HTTP request headers aren't supported for web media playback (HTML media elements cannot send custom headers)"
                .into(),
        );
    }
    match source {
        MediaSource::Url(url) => {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                return Err("media URL is empty".into());
            }
            if trimmed.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:")) {
                return Err("local file:// URLs aren't supported on web".into());
            }
            Ok(trimmed.to_owned())
        }
        MediaSource::File(path) => {
            let Some(raw) = path.to_str() else {
                return Err("media path is not valid UTF-8".into());
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("media path is empty".into());
            }
            let has_windows_drive = trimmed.as_bytes().get(1) == Some(&b':')
                && trimmed.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
            if has_windows_drive || trimmed.contains('\\') {
                return Err(
                    "local filesystem paths aren't supported on web; pass an http(s) or relative URL"
                        .into(),
                );
            }
            Ok(trimmed.to_owned())
        }
        MediaSource::Stream(stream) => Ok(format!("rune-stream://{}.{}", stream.id(), stream.ext())),
    }
}

/// Maps an HTML `MediaError` code (1..=4) and optional browser diagnostic message to a clear
/// user-facing error string.
#[cold]
#[inline(never)]
pub(super) fn map_media_error(code: u16, message: &str) -> String {
    let base = match code {
        1 => "media loading aborted",
        2 => "network error while loading media",
        3 => "media decoding failed",
        4 => "media source or format is not supported (or blocked by CORS)",
        _ => "media playback failed",
    };
    let detail = message.trim();
    if detail.is_empty() {
        base.into()
    } else {
        format!("{base}: {detail}")
    }
}

/// Parses `HTMLMediaElement` metadata into Rune's [`Meta`], returning `None` until required
/// facts (valid duration and, for video, non-zero intrinsic dimensions) are available.
pub(super) fn parse_metadata(duration: f64, width: u32, height: u32, kind: Kind) -> Option<Meta> {
    if duration.is_nan() || duration < 0.0 {
        return None;
    }
    match kind {
        Kind::Video => {
            if width == 0 || height == 0 {
                return None;
            }
            Some(Meta { duration, size: Some((width, height)), frame: None, sound: true })
        }
        Kind::Audio => Some(Meta { duration, size: None, frame: None, sound: true }),
    }
}

/// Maps DOM media element state into a [`phases::Item`] report.
pub(super) fn item_from_dom(
    error: Option<(u16, &str)>,
    ready_state: u16,
    duration: f64,
    width: u32,
    height: u32,
    kind: Kind,
) -> Item {
    if let Some((code, msg)) = error {
        return Item::Failed(map_media_error(code, msg));
    }
    if ready_state >= HAVE_METADATA && parse_metadata(duration, width, height, kind).is_some() {
        Item::Ready
    } else {
        Item::Loading
    }
}

/// How to respond when `HTMLMediaElement.play()` rejects its promise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PlayErrorAction {
    /// Normal interruption (e.g. `pause()` or `load()` superseded `play()`).
    Ignore,
    /// Browser autoplay policy blocked playback: revert to paused so a later user gesture works.
    Pause,
    /// Unrecoverable source/codec failure.
    Fail(String),
}

/// Classifies a rejected `HTMLMediaElement.play()` DOMException by its `name` and `message`.
pub(super) fn classify_play_error(name: &str, message: &str) -> PlayErrorAction {
    match name {
        "AbortError" => PlayErrorAction::Ignore,
        "NotAllowedError" => PlayErrorAction::Pause,
        "NotSupportedError" => {
            let detail = message.trim();
            if detail.is_empty() {
                PlayErrorAction::Fail("media format is not supported by this browser".into())
            } else {
                PlayErrorAction::Fail(format!("media format is not supported: {detail}"))
            }
        }
        _ => PlayErrorAction::Ignore,
    }
}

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

/// Abstract host for one web media element (`<video>` or `<audio>`), implemented by the DOM
/// wrapper on `wasm32` and by a fake host in cross-platform unit tests.
pub(super) trait WebMediaHost {
    fn has_element(&self) -> bool;
    fn create_element(&mut self, url: &str, kind: Kind, muted: bool, volume: f32) -> Result<(), String>;
    /// The URL to hand `create_element` for an in-memory stream. Hosts that can serve bytes
    /// produce an object URL; the default refuses.
    fn stream_url(&mut self, _stream: &MediaStream) -> Result<String, String> {
        Err("in-memory media streams aren't supported here".into())
    }
    fn drop_element(&mut self);
    fn item(&mut self, kind: Kind) -> Item;
    fn meta(&self, kind: Kind) -> Option<Meta>;
    fn set_muted(&mut self, muted: bool);
    fn set_volume(&mut self, volume: f32);
    fn seek_to(&mut self, at: f64, exact: bool);
    fn set_rate(&mut self, rate: f32);
    fn restart(&mut self, rate: f32);
    /// Starts playback while still in `Stage::Loading` so `play()` runs synchronously inside a
    /// user gesture (browser autoplay policy).
    fn prime_play(&mut self, rate: f32);
    fn cancel_prime_play(&mut self);
    fn current_time(&self) -> f64;
    fn seeking(&self) -> bool;
    fn ended(&self) -> bool;
    /// Arms `requestVideoFrameCallback` when playing on screen; no-op for audio or when armed.
    fn arm_video_frame(&mut self);
    /// Pushes the current `<video>` frame to `NativeSurface` if a new frame is available,
    /// returning `Ok(Some(pts))` when pushed or `Ok(None)` when unchanged.
    fn maybe_push_frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String>;
}

/// Applies one batch of [`phases::Effect`]s to `host`, recursively forwarding `SnapForStep` as
/// an exact-seek fallback (web has no native frame-step API).
fn carry_effects(c: &mut Control, host: &mut impl WebMediaHost, effects: rune_core::machine::Effects<Effect>) {
    for effect in effects {
        match effect {
            Effect::Placeholder | Effect::AskPoster(..) | Effect::ShowPoster | Effect::Orient | Effect::SetOutputDevice => {}
            Effect::MakePlayer => {}
            Effect::DropPlayer => host.drop_element(),
            Effect::ReadFacts => {
                if let Some(meta) = host.meta(c.kind) {
                    c.open(Ok(meta));
                }
            }
            Effect::SetMuted(muted) => host.set_muted(muted),
            Effect::SetVolume(volume) => host.set_volume(volume),
            Effect::SeekTo { at, exact } => host.seek_to(at, exact),
            Effect::SnapForStep { attempt, .. } => {
                let next = step(c, Event::SnapDone { attempt, finished: false });
                carry_effects(c, host, next);
            }
            Effect::StepBy { fallback, .. } => host.seek_to(fallback, true),
            Effect::SetRate(rate) => host.set_rate(rate),
            Effect::Restart(rate) => host.restart(rate),
        }
    }
}

/// Runs one pull (video) or drive tick (audio) through [`phases::step`] against `host`.
///
/// Returns `true` when the clip is still active (playing, seeking, or loading).
pub(super) fn run_web_turn(
    c: &mut Control,
    source: &MediaSource,
    headers: &[(String, String)],
    host: &mut impl WebMediaHost,
    now: Instant,
    push_video: bool,
) -> bool {
    if c.failed() {
        let eff = step(c, Event::Release);
        carry_effects(c, host, eff);
        if host.has_element() {
            host.drop_element();
        }
        return false;
    }

    if !c.stage.has_player() || !host.has_element() {
        let url = match source {
            MediaSource::Stream(stream) => match host.stream_url(stream) {
                Ok(url) => url,
                Err(err) => {
                    c.fail(err);
                    return false;
                }
            },
            _ => match validate_source(source, headers, c.kind) {
                Ok(url) => url,
                Err(err) => {
                    c.fail(err);
                    return false;
                }
            },
        };
        if let Err(err) = host.create_element(&url, c.kind, c.muted, c.volume) {
            c.fail(err);
            return false;
        }
        let eff = step(c, Event::PlayerMade { created: now });
        carry_effects(c, host, eff);
    }

    let item = host.item(c.kind);
    let eff = step(c, Event::Item { item, now });
    carry_effects(c, host, eff);
    if !c.stage.has_player() || c.failed() {
        return false;
    }
    if c.stage.ready() && let Some(meta) = host.meta(c.kind) && c.meta != Some(meta) {
        c.open(Ok(meta));
    }
    if !c.playing() {
        host.cancel_prime_play();
    }

    let eff = step(c, Event::Reconcile { now });
    carry_effects(c, host, eff);

    // If the user already pressed play while metadata is still loading, prime `play()` right now
    // so it runs synchronously within the user gesture stack.
    if !c.stage.ready() {
        if c.playing() {
            host.prime_play(c.rate);
        }
        return true;
    }

    let seeking = host.seeking();
    if c.kind == Kind::Video && push_video && !seeking {
        match host.maybe_push_frame(&mut || c.next_frame_id()) {
            Ok(Some(shown)) => {
                let eff = step(c, Event::Framed { shown });
                carry_effects(c, host, eff);
            }
            Ok(None) => {}
            Err(err) => {
                c.fail(err);
                let eff = step(c, Event::Release);
                carry_effects(c, host, eff);
                return false;
            }
        }
        if c.playing() {
            host.arm_video_frame();
        }
    }

    if !seeking {
        let current = sanitize_time(host.current_time());
        let ended = host.ended();
        let eff = step(c, Event::WebFollow { current, ended, now });
        carry_effects(c, host, eff);
    }

    let eff = step(c, Event::Finish { now });
    carry_effects(c, host, eff);

    c.active() && !c.failed()
}

/// Computes the next wake deadline for a web clip so paused clips sleep indefinitely and
/// rVFC-driven playing clips don't spin at 120 Hz.
pub(super) fn next_due(c: &Control, rvfc_supported: bool, now: Instant) -> Option<Instant> {
    if c.failed() {
        return None;
    }
    match c.stage {
        Stage::Loading { created, .. } => Some(created + LOAD_PATIENCE),
        Stage::Ready { settle, .. } => {
            if c.playing() {
                rvfc_supported.then(|| now + HEARTBEAT)
            } else if settle.waiting() {
                Some(now + HEARTBEAT)
            } else {
                None
            }
        }
        _ => None,
    }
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
/// Applies a rejected `play()` promise outcome to `Control`, guarded by `playing`.
/// Returns `true` if state changed and callers should settle/wake listeners.
pub(super) fn apply_play_error(c: &mut Control, action: PlayErrorAction) -> bool {
    match action {
        PlayErrorAction::Ignore => false,
        PlayErrorAction::Pause => {
            if matches!(c.run, Run::Playing { .. }) {
                c.run = Run::Paused;
                if let Stage::Ready { rate, .. } = &mut c.stage {
                    *rate = 0.0;
                }
                c.generation += 1;
                true
            } else {
                false
            }
        }
        PlayErrorAction::Fail(err) => {
            if !c.failed() {
                c.fail(err);
                true
            } else {
                false
            }
        }
    }
}
