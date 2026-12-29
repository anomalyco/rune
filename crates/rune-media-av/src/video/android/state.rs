//! Pure-Rust Android playback state machine, source validation, PTS sync/clamping, and JNI
//! session lifecycle transitions.
//!
//! Free of `unsafe` and JNI calls so every unit test runs unconditionally on Linux, macOS, and
//! Windows CI.

use super::super::phases::{Effect, Event, Item, LOAD_PATIENCE, Stage, step};
use super::super::{Control, Kind, MediaSource, Meta};
use super::bridge::{
    AndroidAudioFocusState, AndroidDecodedFrame, AndroidFramePixels, AndroidSessionStatus,
    AndroidSourceSpec,
};
use super::yuv::{
    Yuv420Planes, rgba8_to_bgra_frame, rgba8_to_bgra_pooled, validate_frame_dimensions,
    yuv420_888_to_bgra_frame, yuv420_888_to_bgra_pooled,
};
use crate::frame::plane_pool::{PlaneBufferPool, PooledByteFrame};
use crate::native_surface::{ByteFrame, Orient};
use rune_core::time::Instant;
use std::path::Path;
use std::time::Duration;

/// Microseconds per second in Android `MediaExtractor` / `MediaCodec` presentation timestamps.
pub(crate) const US_PER_SEC: f64 = 1_000_000.0;

/// Maximum late presentation skew before a video frame is dropped to catch up to the audio clock.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const LATE_DROP_THRESHOLD_US: i64 = 45_000;

/// Safety heartbeat while playing or awaiting a seek. The Kotlin worker invokes `nativeOnEvent`
/// whenever a frame lands, a seek finishes, EOS fires, or an error occurs; this ensures progress
/// even if a stream stalls silently.
const HEARTBEAT: Duration = Duration::from_millis(250);

/// Converts seconds into a non-negative Android microsecond timestamp.
pub(crate) fn secs_to_us(seconds: f64) -> i64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    let us = (seconds * US_PER_SEC).round();
    if us >= (i64::MAX as f64) { i64::MAX } else { us as i64 }
}

/// Converts a non-negative Android microsecond timestamp into seconds.
pub(crate) fn us_to_secs(us: i64) -> Option<f64> {
    if us < 0 { None } else { Some((us as f64) / US_PER_SEC) }
}

/// Sanitizes a playback timestamp in seconds to a finite non-negative value.
pub(crate) fn sanitize_time(t: f64) -> f64 {
    if t.is_finite() && t >= 0.0 { t } else { 0.0 }
}

/// Clamps a presentation timestamp in seconds to `[0.0, duration]` when `duration` is finite and
/// positive, or sanitizes to `>= 0.0` for live/unknown-length streams.
pub(crate) fn clamp_pts(pts_secs: f64, duration: Option<f64>) -> f64 {
    let clean = sanitize_time(pts_secs);
    match duration {
        Some(dur) if dur.is_finite() && dur > 0.0 => clean.min(dur),
        _ => clean,
    }
}

/// Normalizes a `MediaFormat.KEY_DURATION` microsecond value into `Meta.duration`.
///
/// Unknown or non-positive durations map to `f64::INFINITY` so `phases::step` does not mistake
/// live or untagged streams for immediate end-of-stream.
pub(crate) fn normalize_duration_us(duration_us: i64) -> f64 {
    if duration_us > 0 { (duration_us as f64) / US_PER_SEC } else { f64::INFINITY }
}

/// Converts a reported video frame rate (`MediaFormat.KEY_FRAME_RATE`) into nominal seconds per
/// frame, rejecting non-finite, non-positive, or absurd values.
pub(crate) fn frame_duration_from_fps(fps: f32) -> Option<f64> {
    if !fps.is_finite() || fps <= 0.0 || fps > 1000.0 {
        return None;
    }
    let step = 1.0 / f64::from(fps);
    (step.is_finite() && step > 0.0).then_some(step)
}

/// Maps `MediaFormat.KEY_ROTATION` clockwise degrees (`0`, `90`, `180`, `270`, including negative
/// or multi-turn equivalents) into Rune's [`Orient`].
pub(crate) fn orient_from_rotation_degrees(degrees: i32) -> Orient {
    match degrees.rem_euclid(360) {
        90 => Orient::ROTATE_90_CW,
        180 => Orient::ROTATE_180,
        270 => Orient::ROTATE_270_CW,
        _ => Orient::UP,
    }
}

/// A/V presentation pacing decision for one decoded video frame relative to the media clock.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameTimingDecision {
    /// Present the frame immediately (on time or slightly behind within tolerance).
    PresentNow,
    /// Sleep `ms` wall-clock milliseconds before presenting the frame.
    WaitMs(u64),
    /// Frame is farther behind the media clock than [`LATE_DROP_THRESHOLD_US`]; skip rendering.
    DropLate,
}

/// Computes how long to wait (in wall-clock milliseconds) before rendering a video frame at
/// `pts_us` when the current media clock is `media_clock_us` playing at `rate`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn compute_frame_delay_ms(
    pts_us: i64,
    media_clock_us: i64,
    rate: f32,
) -> FrameTimingDecision {
    let delta_us = pts_us.saturating_sub(media_clock_us);
    if delta_us < -LATE_DROP_THRESHOLD_US {
        return FrameTimingDecision::DropLate;
    }
    if delta_us <= 2_000 {
        return FrameTimingDecision::PresentNow;
    }
    let speed = f64::from(sanitize_playback_rate(rate));
    let wall_ms = ((delta_us as f64) / speed / 1000.0).round();
    if !wall_ms.is_finite() || wall_ms <= 0.0 {
        FrameTimingDecision::PresentNow
    } else {
        FrameTimingDecision::WaitMs((wall_ms as u64).min(5_000))
    }
}

/// Resolves effective audio gain in `[0.0, 1.0]`, returning `0.0` when muted or non-finite.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn effective_gain(muted: bool, volume: f32) -> f32 {
    if muted || !volume.is_finite() { 0.0 } else { volume.clamp(0.0, 1.0) }
}

/// Clamps playback rate to `[0.01, 64.0]`, falling back to `1.0` for non-finite or non-positive
/// inputs.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn sanitize_playback_rate(rate: f32) -> f32 {
    if rate.is_finite() && rate > 0.0 { rate.clamp(0.01, 64.0) } else { 1.0 }
}

/// Validates HTTP request headers so neither names nor values contain NUL or CRLF bytes.
/// Header values are never echoed in error strings.
pub(crate) fn validate_headers(headers: &[(String, String)]) -> Result<(), String> {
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

/// Validates a media URL accepted by Android `MediaExtractor` (`http://`, `https://`, `content://`,
/// and local `file:///...` / `file://localhost/...`).
pub(crate) fn validate_url(url: &str) -> Result<String, String> {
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
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        if rest.is_empty() {
            return Err("media URL has an empty host".into());
        }
        Ok(trimmed.to_owned())
    } else if scheme.eq_ignore_ascii_case("content") {
        if rest.is_empty() {
            return Err("content:// URI is missing an authority and path".into());
        }
        Ok(trimmed.to_owned())
    } else if scheme.eq_ignore_ascii_case("file") {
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

/// Fast side-effect-free source validation run when `Player` is constructed.
pub(crate) fn validate_source_syntax(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<(), String> {
    validate_headers(headers)?;
    match source {
        MediaSource::File(path) => validate_file_path_syntax(path).map(|_| ()),
        MediaSource::Url(url) => validate_url(url).map(|_| ()),
        MediaSource::Stream(stream) => {
            if stream.is_live_segments() {
                return Err("segment-based live streams (MediaStream::live_segments) aren't supported on Android yet; use Player::url with HLS or a finite MediaStream".into());
            }
            if stream.is_live() {
                return Err("live byte streams aren't supported on Android yet; use Player::url with HLS or a finite MediaStream".into());
            }
            if stream.is_empty() {
                return Err("media stream is empty".into());
            }
            Ok(())
        }
    }
}

fn validate_file_path_syntax(path: &Path) -> Result<&str, String> {
    let Some(raw) = path.to_str() else {
        return Err("media path is not valid UTF-8".into());
    };
    if raw.trim().is_empty() {
        return Err("media path is empty".into());
    }
    if raw.bytes().any(|b| b == 0) {
        return Err("media path contains a NUL byte".into());
    }
    Ok(raw)
}

/// Resolves a [`MediaSource`] into an [`AndroidSourceSpec`] immediately prior to opening a
/// `MediaExtractor` session.
pub(crate) fn resolve_source_for_open(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<AndroidSourceSpec, String> {
    validate_headers(headers)?;
    match source {
        MediaSource::File(path) => {
            let raw = validate_file_path_syntax(path)?;
            let meta = std::fs::metadata(path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    invalid(format_args!("no such file: {}", path.display()))
                } else {
                    invalid(format_args!("cannot read {}: {e}", path.display()))
                }
            })?;
            if !meta.is_file() {
                return Err(invalid(format_args!("not a file: {}", path.display())));
            }
            Ok(AndroidSourceSpec::FilePath(raw.to_owned()))
        }
        MediaSource::Url(url) => validate_url(url).map(AndroidSourceSpec::Uri),
        MediaSource::Stream(stream) => {
            if stream.is_live_segments() {
                return Err("segment-based live streams (MediaStream::live_segments) aren't supported on Android yet; use Player::url with HLS or a finite MediaStream".into());
            }
            if stream.is_live() {
                return Err("live byte streams aren't supported on Android yet; use Player::url with HLS or a finite MediaStream".into());
            }
            if stream.is_empty() {
                return Err("media stream is empty".into());
            }
            Ok(AndroidSourceSpec::Stream(stream.clone()))
        }
    }
}

/// Converts a ready [`AndroidSessionStatus`] into Rune's [`Meta`], enforcing video dimension
/// limits and applying track rotation metadata so `natural_size` reports upright dimensions.
pub(crate) fn meta_from_status(
    status: &AndroidSessionStatus,
    kind: Kind,
) -> Result<Meta, String> {
    let duration = normalize_duration_us(status.duration_us);
    let (size, frame) = match kind {
        Kind::Video => {
            validate_frame_dimensions(status.width, status.height)?;
            let orient = orient_from_rotation_degrees(status.rotation_degrees);
            let [uw, uh] = orient.upright([status.width, status.height]);
            (Some((uw, uh)), frame_duration_from_fps(status.fps))
        }
        Kind::Audio => (None, None),
    };
    Ok(Meta { duration, size, frame, sound: status.has_audio })
}

enum DecodedPixels<'a> {
    Yuv(Yuv420Planes<'a>),
    Rgba(&'a [u8], usize),
}

fn decoded_pixels(frame: &AndroidDecodedFrame) -> DecodedPixels<'_> {
    match &frame.pixels {
        AndroidFramePixels::Yuv420 {
            y,
            y_row_stride,
            u,
            u_row_stride,
            u_pixel_stride,
            v,
            v_row_stride,
            v_pixel_stride,
        } => DecodedPixels::Yuv(Yuv420Planes {
            width: frame.width,
            height: frame.height,
            y,
            y_row_stride: *y_row_stride,
            u,
            u_row_stride: *u_row_stride,
            u_pixel_stride: *u_pixel_stride,
            v,
            v_row_stride: *v_row_stride,
            v_pixel_stride: *v_pixel_stride,
            full_range: frame.full_range,
            matrix: frame.color.matrix,
        }),
        AndroidFramePixels::Rgba8 { data, row_stride } => DecodedPixels::Rgba(data, *row_stride),
    }
}

/// Converts an [`AndroidDecodedFrame`] delivered by JNI into a bounds-validated [`ByteFrame`],
/// display [`Orient`], and presentation timestamp in seconds.
pub(crate) fn decode_frame_to_byte_frame(
    frame: AndroidDecodedFrame,
) -> Result<(ByteFrame, Orient, f64), String> {
    let orient = orient_from_rotation_degrees(frame.rotation_degrees);
    let pts = us_to_secs(frame.pts_us).unwrap_or(0.0);
    let byte_frame = match decoded_pixels(&frame) {
        DecodedPixels::Yuv(planes) => yuv420_888_to_bgra_frame(&planes, frame.color)?,
        DecodedPixels::Rgba(data, row_stride) => {
            rgba8_to_bgra_frame(frame.width, frame.height, data, row_stride, frame.color)?
        }
    };
    Ok((byte_frame, orient, pts))
}

/// Converts an [`AndroidDecodedFrame`] delivered by JNI into a bounds-validated
/// [`PooledByteFrame`] backed by `pool`, display [`Orient`], and presentation timestamp in seconds.
pub(crate) fn decode_frame_to_pooled_frame(
    frame: AndroidDecodedFrame,
    pool: &PlaneBufferPool,
) -> Result<(PooledByteFrame, Orient, f64), String> {
    let orient = orient_from_rotation_degrees(frame.rotation_degrees);
    let pts = us_to_secs(frame.pts_us).unwrap_or(0.0);
    let pooled = match decoded_pixels(&frame) {
        DecodedPixels::Yuv(planes) => yuv420_888_to_bgra_pooled(&planes, frame.color, pool)?,
        DecodedPixels::Rgba(data, row_stride) => {
            rgba8_to_bgra_pooled(frame.width, frame.height, data, row_stride, frame.color, pool)?
        }
    };
    Ok((pooled, orient, pts))
}

/// Explicit JNI playback session lifecycle state machine.
///
/// Mirrors the Kotlin `RuneMediaPlayer` worker states and guarantees deterministic, idempotent
/// teardown without double-releasing hardware `MediaCodec`, `MediaExtractor`, `AudioTrack`, or
/// `ImageReader` handles.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum JniSessionState {
    #[default]
    Idle,
    Opening,
    Ready {
        playing: bool,
        seeking: bool,
    },
    BackgroundPaused {
        resume_playing: bool,
    },
    Ended,
    Failed,
    Closed,
}

/// Events driving [`step_jni_session`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum JniSessionEvent {
    Open,
    Prepared,
    SetRate(f32),
    SeekStart(i64),
    SeekComplete,
    EndOfStream,
    BackgroundStop,
    ForegroundResume,
    Fail,
    Close,
}

/// Single deterministic action produced by [`step_jni_session`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum JniSessionAction {
    None,
    StartOpen,
    ApplyRate(f32),
    BeginSeek(i64),
    FinishSeek,
    PauseAudioAndDecode,
    ResumeAfterBackground,
    StopAndRelease,
}

/// Advances [`JniSessionState`] on `event` and returns the side effect the JNI bridge must run.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn step_jni_session(
    state: &mut JniSessionState,
    event: JniSessionEvent,
) -> JniSessionAction {
    if *state == JniSessionState::Closed {
        return JniSessionAction::None;
    }
    match event {
        JniSessionEvent::Close => {
            *state = JniSessionState::Closed;
            JniSessionAction::StopAndRelease
        }
        JniSessionEvent::Fail => {
            *state = JniSessionState::Failed;
            JniSessionAction::StopAndRelease
        }
        JniSessionEvent::Open => {
            if *state == JniSessionState::Idle {
                *state = JniSessionState::Opening;
                JniSessionAction::StartOpen
            } else {
                JniSessionAction::None
            }
        }
        JniSessionEvent::Prepared => {
            if *state == JniSessionState::Opening {
                *state = JniSessionState::Ready { playing: false, seeking: false };
            }
            JniSessionAction::None
        }
        JniSessionEvent::SetRate(rate) => {
            let playing = rate.is_finite() && rate > 0.0;
            match *state {
                JniSessionState::Ready { seeking, .. } => {
                    *state = JniSessionState::Ready { playing, seeking };
                    JniSessionAction::ApplyRate(if playing {
                        sanitize_playback_rate(rate)
                    } else {
                        0.0
                    })
                }
                JniSessionState::Ended if playing => {
                    *state = JniSessionState::Ready { playing: true, seeking: false };
                    JniSessionAction::ApplyRate(sanitize_playback_rate(rate))
                }
                JniSessionState::BackgroundPaused { .. } => {
                    *state = JniSessionState::BackgroundPaused { resume_playing: playing };
                    JniSessionAction::None
                }
                _ => JniSessionAction::None,
            }
        }
        JniSessionEvent::SeekStart(target_us) => {
            let target_us = target_us.max(0);
            match *state {
                JniSessionState::Ready { playing, .. } => {
                    *state = JniSessionState::Ready { playing, seeking: true };
                    JniSessionAction::BeginSeek(target_us)
                }
                JniSessionState::Ended => {
                    *state = JniSessionState::Ready { playing: false, seeking: true };
                    JniSessionAction::BeginSeek(target_us)
                }
                _ => JniSessionAction::None,
            }
        }
        JniSessionEvent::SeekComplete => {
            if let JniSessionState::Ready { playing, seeking: true } = *state {
                *state = JniSessionState::Ready { playing, seeking: false };
                JniSessionAction::FinishSeek
            } else {
                JniSessionAction::None
            }
        }
        JniSessionEvent::EndOfStream => {
            if matches!(*state, JniSessionState::Ready { .. }) {
                *state = JniSessionState::Ended;
                JniSessionAction::PauseAudioAndDecode
            } else {
                JniSessionAction::None
            }
        }
        JniSessionEvent::BackgroundStop => match *state {
            JniSessionState::Ready { playing, .. } => {
                *state = JniSessionState::BackgroundPaused { resume_playing: playing };
                JniSessionAction::PauseAudioAndDecode
            }
            _ => JniSessionAction::None,
        },
        JniSessionEvent::ForegroundResume => match *state {
            JniSessionState::BackgroundPaused { resume_playing } => {
                *state = JniSessionState::Ready { playing: resume_playing, seeking: false };
                if resume_playing {
                    JniSessionAction::ResumeAfterBackground
                } else {
                    JniSessionAction::None
                }
            }
            _ => JniSessionAction::None,
        },
    }
}

/// Abstract host for one Android playback session, implemented by the JNI session wrapper on
/// Android and by a mock host in cross-platform unit tests.
pub(crate) trait AndroidMediaHost {
    type Frame;

    fn has_session(&self) -> bool;
    fn start_session(
        &mut self,
        source: &AndroidSourceSpec,
        headers: &[(String, String)],
        kind: Kind,
        muted: bool,
        volume: f32,
    ) -> Result<(), String>;
    fn stop_session(&mut self);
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
    fn buffering(&self) -> bool {
        false
    }
    fn audio_focus(&self) -> AndroidAudioFocusState {
        AndroidAudioFocusState::Active
    }
    fn sync_audio_tracks(&mut self, _c: &mut Control) {}
    fn take_frame(&mut self) -> Option<Result<(Self::Frame, Orient, f64), String>>;
    fn push_frame(&mut self, frame: Self::Frame, orient: Orient, frame_id: u64) -> Result<(), String>;
}

fn carry_effects(
    c: &mut Control,
    host: &mut impl AndroidMediaHost,
    effects: rune_core::machine::Effects<Effect>,
) {
    for effect in effects {
        match effect {
            Effect::AskPoster(..)
            | Effect::ShowPoster
            | Effect::Orient
            | Effect::SetOutputDevice
            | Effect::MakePlayer => {}
            Effect::DropPlayer => host.stop_session(),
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
/// against `host`. Returns `true` while the clip remains active.
pub(crate) fn run_android_turn(
    c: &mut Control,
    source: &MediaSource,
    headers: &[(String, String)],
    host: &mut impl AndroidMediaHost,
    now: Instant,
    push_video: bool,
) -> bool {
    if c.failed() {
        let eff = step(c, Event::Release);
        carry_effects(c, host, eff);
        if host.has_session() {
            host.stop_session();
        }
        return false;
    }

    if !c.stage.has_player() || !host.has_session() {
        let resolved = match resolve_source_for_open(source, headers) {
            Ok(resolved) => resolved,
            Err(err) => {
                c.fail(err);
                return false;
            }
        };
        if let Err(err) = host.start_session(&resolved, headers, c.kind, c.muted, c.volume) {
            c.fail(err);
            return false;
        }
        let eff = step(c, Event::PlayerMade { created: now });
        carry_effects(c, host, eff);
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

    super::focus::sync_audio_focus(c, host);

    let eff = step(c, Event::Reconcile { now });
    carry_effects(c, host, eff);

    if !c.stage.ready() {
        return true;
    }

    host.sync_audio_tracks(c);

    let mut frame_landed = None;
    if c.kind == Kind::Video && push_video && !host.seeking() {
        match host.take_frame() {
            Some(Ok((frame, orient, pts))) => {
                let id = c.next_frame_id();
                match host.push_frame(frame, orient, id) {
                    Ok(()) => {
                        let clean_pts = clamp_pts(pts, c.duration);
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
            Some(Err(err)) => {
                c.fail(err);
                let eff = step(c, Event::Release);
                carry_effects(c, host, eff);
                return false;
            }
            None => {}
        }
    }

    if !host.seeking() {
        let current = clamp_pts(host.current_time(), c.duration);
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

    let next_buffering = c.playing() && !c.failed() && !c.ended() && host.buffering();
    if c.buffering != next_buffering {
        c.buffering = next_buffering;
        c.generation = c.generation.wrapping_add(1);
    }

    c.active() && !c.failed()
}

/// Applies an Activity `onStop` background pause to `Control` alongside pausing the native
/// Android session (`targetRate = 0f`).
///
/// Mirrors `web::state::playback::apply_play_error`'s externally-triggered pause:
/// - snapshots `live_position_us` into `Control.time` (clamped to `duration`) while live position
///   reads are still active and no seek is pending, so `Player::time()` does not jump backwards
///   once `Stage::Ready.rate` is cleared;
/// - steps `Event::Pause` and bumps `Control.generation` when playback was active so
///   `Shared::settle(true)` notifies the app's waker and windows;
/// - zeroes `Stage::Ready.rate` (even if `Run` was already `Paused` before a turn reconciled
///   `SetRate(0.0)`) so a subsequent `play()` before the next turn re-emits `Effect::SetRate`
///   instead of leaving the native session paused at `0f`.
///
/// Returns `true` when playback transitioned from playing to paused.
pub(crate) fn apply_background_pause(c: &mut Control, live_position_us: Option<i64>) -> bool {
    if c.live()
        && !c.is_seeking()
        && !c.failed()
        && !c.ended()
        && let Some(current) = live_position_us.and_then(us_to_secs)
    {
        c.time = clamp_pts(current, c.duration);
    }
    let was_playing = c.playing();
    if was_playing {
        let _ = step(c, Event::Pause);
        c.generation = c.generation.wrapping_add(1);
    } else {
        c.focus_interrupted = false;
        c.play_pending_focus_sync = false;
        c.buffering = false;
    }
    if let Stage::Ready { rate, .. } = &mut c.stage {
        *rate = 0.0;
    }
    was_playing
}

/// Whether an Android player should be paused when the hosting `Activity` enters `onStop`.
///
/// Audio players that opted into `Player::set_background_playback(true)` stay untouched; video
/// players and default audio players always pause.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) fn should_pause_for_background(c: &Control) -> bool {
    !(c.kind == Kind::Audio && c.background_playback)
}

/// Computes the next wake deadline for an Android video clip so paused clips sleep indefinitely
/// and active clips wake on a gentle heartbeat if the worker has not already woken the window.
pub(crate) fn next_due(c: &Control, now: Instant) -> Option<Instant> {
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

#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}