//! Drives one web media element through the shared playback state machine.

use super::{HAVE_FUTURE_DATA, HAVE_METADATA, sanitize_time};
use crate::video::phases::{Effect, Event, Item, LOAD_PATIENCE, Run, Stage, step};
use crate::video::{Control, Kind, MediaSource, MediaStream, Meta};
use rune_core::time::Instant;
use std::time::Duration;

/// Safety heartbeat while playing with `requestVideoFrameCallback` (or waiting on a paused seek):
/// `requestVideoFrameCallback` and DOM events (`seeked`, `ended`, `error`) wake immediately,
/// while this keeps `time()` and timeouts advancing without spinning 120 Hz rAF.
const HEARTBEAT: Duration = Duration::from_millis(250);

/// Fallback liveness poll interval for a live `MediaStream` while paused or loading.
///
/// Per the W3C Media Capture specification, programmatic `MediaStreamTrack.stop()` does not
/// dispatch `ended` and `MediaStream.removeTrack()` does not dispatch `removetrack`, so a paused
/// or loading stream with a remaining live audio track would otherwise stay alive indefinitely.
pub(in crate::video::web) const LIVE_LIVENESS_POLL: Duration = Duration::from_millis(1000);

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
const WEB_VIDEO_SUPPORTED: bool = false;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"))))]
const WEB_VIDEO_SUPPORTED: bool = true;

/// Returns the `crossOrigin` attribute to assign before `src` on a web media element.
///
/// Only `<video>` sets `"anonymous"` so cross-origin frames can be uploaded to WebGPU/WebGL2
/// without tainting the texture. `<audio>` omits `crossOrigin` so cross-origin audio served
/// without `Access-Control-Allow-Origin` plays like a plain HTML `<audio>` element.
pub(in crate::video::web) const fn element_cross_origin(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Video => Some("anonymous"),
        Kind::Audio => None,
    }
}

/// Returns the `crossOrigin` attribute to assign for `kind`, omitting it for live `MediaStream`
/// sources bound via `srcObject` (where `crossOrigin` does not apply).
pub(in crate::video::web) const fn element_cross_origin_for_source(
    kind: Kind,
    live_stream: bool,
) -> Option<&'static str> {
    if live_stream { None } else { element_cross_origin(kind) }
}

/// Normalizes `HTMLMediaElement.duration` before [`parse_metadata`].
///
/// Live `MediaStream` sources have no finite length; browsers report `+Infinity` (or `NaN` in some
/// states even once dimensions arrive). Mapping live streams to `+Infinity` lets metadata resolve
/// as soon as `readyState >= HAVE_METADATA` and dimensions are non-zero while `Control::open`
/// maps non-finite durations to `duration() == None`.
pub(in crate::video::web) const fn effective_duration(duration: f64, live_stream: bool) -> f64 {
    if live_stream { f64::INFINITY } else { duration }
}

/// Structural probe of a `JsValue` passed to `Player::web_media_stream`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video::web) struct StreamProbe {
    pub(in crate::video::web) is_object: bool,
    /// Result of `MediaStream.prototype.isPrototypeOf(value)`, or `None` when `window.MediaStream`
    /// is unavailable.
    pub(in crate::video::web) is_instance: Option<bool>,
    pub(in crate::video::web) has_get_video_tracks: bool,
    pub(in crate::video::web) has_active_bool: bool,
}

/// Validates a probed `JsValue` for `Player::web_media_stream`.
pub(in crate::video::web) fn validate_media_stream_probe(
    probe: StreamProbe,
) -> Result<(), &'static str> {
    if !probe.is_object {
        return Err("expected a non-null browser MediaStream object");
    }
    if probe.is_instance == Some(false) {
        return Err("expected a browser MediaStream instance");
    }
    if !probe.has_get_video_tracks || !probe.has_active_bool {
        return Err("expected a browser MediaStream with getVideoTracks() and active");
    }
    Ok(())
}

/// Point-in-time snapshot of a browser `MediaStream`'s liveness and video track counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::video::web) struct StreamTrackSnapshot {
    pub(in crate::video::web) active: Option<bool>,
    pub(in crate::video::web) video_total: u32,
    pub(in crate::video::web) video_live: u32,
}

/// Validates that a `MediaStream` passed to `Player::web_media_stream` has at least one live video
/// track (`readyState == "live"`).
///
/// `Player::web_media_stream` drives a `Kind::Video` element and waits for non-zero intrinsic
/// dimensions before becoming ready, so rejecting streams with zero live video tracks (audio-only,
/// empty, or already-ended) fails immediately instead of hanging until `LOAD_PATIENCE` expires.
pub(in crate::video::web) fn validate_initial_stream_tracks(
    snapshot: StreamTrackSnapshot,
) -> Result<(), &'static str> {
    if snapshot.video_total == 0 {
        return Err(
            "expected a browser MediaStream with at least one live video track (stream has no video tracks)",
        );
    }
    if snapshot.video_live == 0 {
        return Err(
            "expected a browser MediaStream with at least one live video track (all video tracks have ended)",
        );
    }
    Ok(())
}

/// Returns `true` when an accepted live `MediaStream` should transition to terminal
/// `PlayerState::Ended`.
///
/// `Player::web_media_stream` requires at least one live video track at construction, so once
/// `video_live == 0` (even if a remaining audio track keeps `stream.active == true`) or
/// `stream.active == false`, the stream has ended. Transient `MediaStreamTrack` `mute`/`unmute`
/// events leave `readyState == "live"`, so muted tracks continue counting as live and hold the
/// last frame in `PlayerState::Playing`.
pub(in crate::video::web) fn evaluate_stream_ended(
    snapshot: StreamTrackSnapshot,
    media_ended: bool,
    inactive_fired: bool,
) -> bool {
    media_ended || inactive_fired || snapshot.video_live == 0 || snapshot.active == Some(false)
}

/// Rejects `Kind::Video` with a clear error when only `web-audio` is enabled on `wasm32`.
pub(in crate::video::web) fn check_kind_supported(
    kind: Kind,
    video_supported: bool,
) -> Result<(), String> {
    if kind == Kind::Video && !video_supported {
        Err(
            "video playback on web requires the `web-video` feature (only `web-audio` is enabled)"
                .into(),
        )
    } else {
        Ok(())
    }
}

/// Validates a clip's source and headers for web playback, returning the URL string to assign to
/// `HTMLMediaElement.src`.
///
/// Custom HTTP request headers fail loudly because `<video>` and `<audio>` elements cannot send
/// request headers. `file://` URLs and local filesystem paths are rejected; relative asset paths
/// (such as `Player::audio("sounds/tap.m4a")`) resolve against the document base URL. In-memory
/// streams validate to a synthetic `rune-stream:` URL; the browser host replaces it with a Blob
/// object URL before creating the element.
pub(in crate::video::web) fn validate_source(
    source: &MediaSource,
    headers: &[(String, String)],
    kind: Kind,
) -> Result<String, String> {
    check_kind_supported(kind, WEB_VIDEO_SUPPORTED)?;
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
        MediaSource::Stream(stream) => {
            if stream.is_live_segments() {
                return Err("segment-based live streams aren't supported via MediaStream::live_segments on web; use Player::web_custom (MediaSource/MSE) or Player::web_media_stream".into());
            }
            if stream.is_live() {
                return Err("live byte streams aren't supported via MediaStream::live on web; use Player::web_custom (MediaSource/MSE) or Player::web_media_stream".into());
            }
            Ok(format!("rune-stream://{}.{}", stream.id(), stream.ext()))
        }
    }
}

/// Maps an HTML `MediaError` code (1..=4) and optional browser diagnostic message to a clear
/// user-facing error string.
#[cold]
#[inline(never)]
pub(in crate::video::web) fn map_media_error(code: u16, message: &str) -> String {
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
pub(in crate::video::web) fn parse_metadata(duration: f64, width: u32, height: u32, kind: Kind) -> Option<Meta> {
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

/// Maps DOM media element state into a [`Item`] report.
pub(in crate::video::web) fn item_from_dom(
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

/// Classifies whether an `HTMLMediaElement` is waiting for more media data to play.
///
/// Returns `false` once the element has errored or ended. Otherwise returns `true` while
/// `readyState < HAVE_FUTURE_DATA` (still loading or lacking the next frame, including after a
/// seek into unbuffered bytes) or while a `waiting` event has not yet been cleared by `playing`,
/// `canplay`, `canplaythrough`, `pause`, `ended`, or `error`.
pub(in crate::video::web) const fn classify_buffering(
    has_error: bool,
    ended: bool,
    ready_state: u16,
    waiting_event: bool,
) -> bool {
    !has_error && !ended && (waiting_event || ready_state < HAVE_FUTURE_DATA)
}

/// Updates the latched DOM `waiting` flag for a received `HTMLMediaElement` event name.
pub(in crate::video::web) fn next_waiting_flag(current: bool, event_type: &str) -> bool {
    match event_type {
        "waiting" => true,
        "playing" | "canplay" | "canplaythrough" | "pause" | "ended" | "error" => false,
        _ => current,
    }
}

/// How to respond when `HTMLMediaElement.play()` rejects its promise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::video::web) enum PlayErrorAction {
    /// Normal interruption (e.g. `pause()` or `load()` superseded `play()`).
    Ignore,
    /// Browser autoplay policy blocked playback: revert to paused so a later user gesture works.
    Pause,
    /// Unrecoverable source/codec failure.
    Fail(String),
}

/// Classifies a rejected `HTMLMediaElement.play()` DOMException by its `name` and `message`.
pub(in crate::video::web) fn classify_play_error(name: &str, message: &str) -> PlayErrorAction {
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

/// Abstract host for one web media element (`<video>` or `<audio>`), implemented by the DOM
/// wrapper on `wasm32` and by a fake host in cross-platform unit tests.
pub(in crate::video::web) trait WebMediaHost {
    fn has_element(&self) -> bool;
    /// Whether this clip is fed by a caller-supplied `Player::web_custom` attach hook rather than
    /// a URL, file, in-memory byte stream, or live `MediaStream`.
    fn is_custom_source(&self) -> bool {
        false
    }
    /// Whether a `Player::web_custom` attach callback is still pending or executing (including
    /// across reentrant `drive`/`pull` turns), so `prime_play` must wait until it returns.
    fn is_custom_attaching(&self) -> bool {
        false
    }
    fn create_element(&mut self, url: &str, kind: Kind, muted: bool, volume: f32) -> Result<(), String>;
    /// The URL to hand `create_element` for an in-memory stream. Hosts that can serve bytes
    /// produce an object URL; the default refuses.
    fn stream_url(&mut self, _stream: &MediaStream) -> Result<String, String> {
        Err("in-memory media streams aren't supported here".into())
    }
    fn drop_element(&mut self);
    /// Halts frame callbacks, timers, stream listeners, and playback when a ready live stream
    /// reaches terminal end while keeping the element alive to hold its last frame until drop.
    fn stop_live_ended(&mut self) {}
    /// Enables or disables the low-frequency fallback liveness timer ([`LIVE_LIVENESS_POLL`]) for
    /// an attached live `MediaStream`.
    fn set_live_liveness_poll(&mut self, _enabled: bool) {}
    fn item(&mut self, kind: Kind) -> Item;
    fn meta(&self, kind: Kind) -> Option<Meta>;
    fn set_muted(&mut self, muted: bool);
    fn set_volume(&mut self, volume: f32);
    fn set_output_device(&mut self, _uid: Option<&str>) {}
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
    /// Whether the media element is currently loading or stalled waiting for data to play.
    fn buffering(&self) -> bool {
        false
    }
    /// Arms `requestVideoFrameCallback` when playing on screen; no-op for audio or when armed.
    fn arm_video_frame(&mut self);
    /// Pushes the current `<video>` frame to `NativeSurface` if a new frame is available,
    /// returning `Ok(Some(pts))` when pushed or `Ok(None)` when unchanged.
    fn maybe_push_frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String>;
}

/// Applies one batch of [`Effect`]s to `host`, recursively forwarding `SnapForStep` as
/// an exact-seek fallback (web has no native frame-step API).
fn carry_effects(c: &mut Control, host: &mut impl WebMediaHost, effects: rune_core::machine::Effects<Effect>) {
    for effect in effects {
        match effect {
            Effect::AskPoster(..) | Effect::ShowPoster | Effect::Orient => {}
            Effect::SetOutputDevice => host.set_output_device(c.output_device.as_deref()),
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

fn finish_live_ended(c: &mut Control, host: &mut impl WebMediaHost) {
    let was_ended = c.ended();
    if c.stage.ready() {
        if !was_ended && host.has_element() {
            c.time = c.clamp_time(sanitize_time(host.current_time()));
        }
        c.end_live();
        if !was_ended && host.has_element() {
            host.stop_live_ended();
        }
    } else {
        c.end_live();
        let eff = step(c, Event::Release);
        carry_effects(c, host, eff);
        host.drop_element();
    }
}

/// Returns `true` when an attached live `MediaStream` needs the periodic [`LIVE_LIVENESS_POLL`]
/// timer to catch programmatic `track.stop()` or `removeTrack()` without spinning idle repaints.
///
/// Playing streams in `Stage::Ready` already poll on the playback heartbeat and frame loop;
/// detached, failed, and ended streams never keep a timer armed.
pub(in crate::video::web) fn needs_live_liveness_poll(c: &Control) -> bool {
    c.live_stream
        && c.stage.has_player()
        && !c.failed()
        && !c.ended()
        && !(c.stage.ready() && c.playing())
}

/// Runs one pull (video) or drive tick (audio) through [`step`] against `host`.
///
/// Returns `true` when the clip is still active (playing, seeking, or loading).
pub(in crate::video::web) fn run_web_turn(
    c: &mut Control,
    source: &MediaSource,
    headers: &[(String, String)],
    host: &mut impl WebMediaHost,
    now: Instant,
    push_video: bool,
) -> bool {
    let active = run_web_turn_inner(c, source, headers, host, now, push_video);
    c.sync_buffering(host.has_element() && host.buffering());
    if c.live_stream {
        host.set_live_liveness_poll(needs_live_liveness_poll(c));
    }
    active
}

fn run_web_turn_inner(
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
        if host.has_element() || c.live_stream || host.is_custom_source() {
            host.drop_element();
        }
        return false;
    }
    if c.live_stream && (c.ended() || host.ended()) {
        finish_live_ended(c, host);
        return false;
    }

    if !c.stage.has_player() || !host.has_element() {
        if let Err(err) = check_kind_supported(c.kind, WEB_VIDEO_SUPPORTED) {
            c.fail(err);
            return false;
        }
        let url = if c.live_stream || host.is_custom_source() {
            String::new()
        } else {
            match source {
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
            }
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
        if c.playing() && !host.is_custom_attaching() {
            host.prime_play(c.rate);
        }
        return true;
    }

    if c.live_stream && host.ended() {
        finish_live_ended(c, host);
        return false;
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
        let was_ended = c.ended();
        let eff = step(c, Event::WebFollow { current, ended, now });
        carry_effects(c, host, eff);
        if c.live_stream && !was_ended && c.ended() && host.has_element() {
            host.stop_live_ended();
        }
    }

    let eff = step(c, Event::Finish { now });
    carry_effects(c, host, eff);

    c.active() && !c.failed()
}

/// Computes the next wake deadline for a web clip so paused clips sleep indefinitely and
/// rVFC-driven playing clips don't spin at 120 Hz.
///
/// Paused live `MediaStream` clips also return `None` so they do not trigger idle frame repaints;
/// they rely on [`LIVE_LIVENESS_POLL`] while [`needs_live_liveness_poll`] is `true`.
pub(in crate::video::web) fn next_due(c: &Control, rvfc_supported: bool, now: Instant) -> Option<Instant> {
    if c.failed() || (c.live_stream && c.ended()) {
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

/// Applies a rejected `play()` promise outcome to `Control`, guarded by `playing`.
/// On `Pause`, sets `Run::Paused` (so a pre-metadata rejection cancels primed playback, stays
/// `PlayerState::Loading` with `autoplay_blocked == true`, and lands paused in `PlayerState::Ready`
/// once metadata arrives without retrying). Returns `true` if state changed and callers should
/// settle/wake listeners.
pub(in crate::video::web) fn apply_play_error(c: &mut Control, action: PlayErrorAction) -> bool {
    match action {
        PlayErrorAction::Ignore => false,
        PlayErrorAction::Pause => {
            if matches!(c.run, Run::Playing { .. }) {
                c.run = Run::Paused;
                if let Stage::Ready { rate, .. } = &mut c.stage {
                    *rate = 0.0;
                }
                c.autoplay_blocked = true;
                c.buffering = false;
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
