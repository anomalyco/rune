//! Pure-Rust helpers for the Linux GStreamer [`Thumbnails`](super::super::Thumbnails) backend.
//!
//! Kept free of GStreamer FFI so duration clamping, end-of-stream fallback planning, pipeline
//! poison tracking, and frame conversion run in unit tests on every platform.

use super::super::thumbnails::DecodedFrame;
use super::super::{DEFAULT_FRAME, nv12};
use super::state::sanitize_time;
use crate::native_surface::{ByteFrame, Orient};
use rune_image::ColorGamut;

/// Error returned when a seek succeeded cleanly but produced no video frame (for example, at or
/// past the end of the video track).
pub(super) const NO_FRAME: &str = "no video frame at that time";

/// One decode attempt issued by [`decode_with_eos_fallback`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum DecodeAttempt {
    /// Initial decode at the clamped target timestamp.
    Primary(f64),
    /// End-of-stream fallback seeking to `seek_to` (and scanning up to `max_time` for exact mode).
    Fallback { seek_to: f64, max_time: f64 },
}

/// Picks the shorter positive finite duration between `playbin` and the video `appsink` so clips
/// whose audio track outlasts the video track clamp to the video stream when GStreamer reports it.
pub(super) fn effective_video_duration(pipeline_duration: f64, sink_duration: f64) -> f64 {
    let pipe_ok = pipeline_duration.is_finite() && pipeline_duration > 0.0;
    let sink_ok = sink_duration.is_finite() && sink_duration > 0.0;
    match (pipe_ok, sink_ok) {
        (true, true) => pipeline_duration.min(sink_duration),
        (true, false) => pipeline_duration,
        (false, true) => sink_duration,
        (false, false) => pipeline_duration,
    }
}

/// Sanitizes `at` to a finite non-negative timestamp and clamps it to `duration` when known.
pub(super) fn clamp_thumbnail_target(at: f64, duration: f64) -> f64 {
    let at = sanitize_time(at);
    if duration.is_finite() && duration > 0.0 {
        at.min(duration)
    } else {
        at
    }
}

/// Returns up to two fallback seek targets (without duplicates) after a seek to `target` returned
/// [`NO_FRAME`]: first one frame before `duration` (when strictly earlier than `target`), then
/// `0.0` (when `target > 0.0`, covering clips whose video ends well before the container duration,
/// such as audio longer than video).
pub(super) fn eos_fallback_times(target: f64, duration: f64, frame_step: f64) -> [Option<f64>; 2] {
    let step = if frame_step.is_finite() && frame_step > 0.0 {
        frame_step
    } else {
        DEFAULT_FRAME
    };
    let first = if duration.is_finite() && duration > 0.0 {
        let last = (duration - step).max(0.0);
        (last < target).then_some(last)
    } else {
        None
    };
    let second = (target > 0.0 && first != Some(0.0)).then_some(0.0);
    [first, second]
}

/// Runs a thumbnail decode at `target`, retrying [`eos_fallback_times`] only when an attempt
/// returns [`NO_FRAME`]. Any other error (bus error, seek failure, timeout) stops immediately and
/// marks `poisoned` so the caller can reopen the GStreamer pipeline before the next timestamp in
/// the batch.
pub(super) fn decode_with_eos_fallback<T>(
    target: f64,
    duration: f64,
    frame_step: f64,
    poisoned: &mut bool,
    mut attempt: impl FnMut(DecodeAttempt) -> Result<T, String>,
) -> Result<T, String> {
    let mut last = attempt(DecodeAttempt::Primary(target));
    if matches!(&last, Err(err) if err == NO_FRAME) {
        for seek_to in eos_fallback_times(target, duration, frame_step).into_iter().flatten() {
            last = attempt(DecodeAttempt::Fallback { seek_to, max_time: target });
            if !matches!(&last, Err(err) if err == NO_FRAME) {
                break;
            }
        }
    }
    if matches!(&last, Err(err) if err != NO_FRAME) {
        *poisoned = true;
    }
    last
}

/// Computes the thumbnail output `(width, height)` fitting `natural` inside `max_size` while never
/// upscaling past the decoded upright frame dimensions and preserving aspect ratio.
pub(super) fn thumbnail_target_size(
    upright: [u32; 2],
    natural: (u32, u32),
    max_size: u32,
) -> (u32, u32) {
    let [uw, uh] = upright;
    let (nw, nh) = natural;
    let (tw, th) = rune_image::scaled_dimensions(nw.max(1), nh.max(1), max_size);
    if uw > 0 && uh > 0 && (tw > uw || th > uh) {
        let scale = (f64::from(uw) / f64::from(tw)).min(f64::from(uh) / f64::from(th));
        (
            (f64::from(tw) * scale).round().clamp(1.0, f64::from(uw)) as u32,
            (f64::from(th) * scale).round().clamp(1.0, f64::from(uh)) as u32,
        )
    } else {
        (tw, th)
    }
}

/// Converts an already-upright decoded [`ByteFrame`] into an sRGB RGBA8 [`DecodedFrame`] scaled to
/// fit `max_size` with linear-light downsampling and no upscaling.
pub(super) fn convert_thumbnail_frame(
    frame: &ByteFrame,
    pts: f64,
    natural: (u32, u32),
    max_size: u32,
) -> Result<DecodedFrame, String> {
    if frame.width == 0 || frame.height == 0 {
        return Err("decoded an empty frame".into());
    }
    let (uw, uh, rgba) = nv12::byte_frame_to_rgba(frame, Orient::UP)?;
    let (tw, th) = thumbnail_target_size([uw, uh], natural, max_size);
    let (width, height, rgba) = if (tw, th) == (uw, uh) {
        (uw, uh, rgba)
    } else {
        let out = rune_image::downsample_rgba(uw, uh, &rgba, tw, th).map_err(|e| e.to_string())?;
        (tw, th, out)
    };
    // `nv12::byte_frame_to_rgba` always converts wide-gamut and HDR inputs into sRGB.
    Ok(DecodedFrame {
        width,
        height,
        rgba,
        gamut: ColorGamut::Srgb,
        actual_time: sanitize_time(pts),
    })
}

/// Returns `true` when an error string reports a missing GStreamer runtime library, element, or
/// codec plugin rather than a decode/logic failure.
#[cfg(test)]
pub(super) fn is_missing_gstreamer_error(message: &str) -> bool {
    message.contains("GStreamer runtime library")
        || message.contains("is not installed; install GStreamer 1.0")
        || message.contains("missing GStreamer plugin:")
        || message.contains("missing GStreamer codec plugin")
        || super::diagnostics::is_missing_plugin_text(message)
}
