//! Synchronous, silent GStreamer still-frame decoder for Linux headless (`Clock::Virtual`)
//! `probe` and `decode`.

use std::time::Duration;

use super::super::{Kind, MediaSource, Meta};
use super::abi::{GstState, GstStateChange, gst_api};
use super::ffi::BusEvent;
use super::lifecycle::{
    STILL_TIMEOUT, StillPrerollEvent, StillScanEvent, drive_still_preroll, drive_still_scan,
    is_local_seekable_source, seek_preroll_with_retry,
};
use super::pipeline::{GstPipeline, POLL_NS};
use super::state::{
    GST_SECOND, normalize_duration_ns, resolve_source_for_open, sanitize_time, secs_to_gst_ns,
};
use crate::native_surface::ByteFrame;

/// Maximum frames scanned forward in headless `decode_at` before stopping.
const MAX_STILL_SCAN: usize = 512;
/// Poll interval while waiting for `gstbaseparse` to estimate a headerless audio duration.
const AUDIO_DURATION_POLL_NS: u64 = 2_000_000;
/// Delay before issuing one flushing seek to zero to nudge longer headerless streams (e.g. ADTS AAC).
const AUDIO_DURATION_SEEK_AFTER: Duration = Duration::from_millis(50);
/// Upper bound on retrying an unknown duration before dropping a headless audio pipeline.
const AUDIO_DURATION_TIMEOUT: Duration = Duration::from_secs(1);

/// Briefly retries `query_duration_ns` for headless audio when preroll finishes before
/// `gstbaseparse` publishes an estimate (common for headerless MP3 and raw ADTS AAC).
/// If still unknown after [`AUDIO_DURATION_SEEK_AFTER`], attempts a single flushing seek to zero
/// so longer ADTS streams estimate duration, stopping immediately if the stream is not seekable.
fn poll_audio_duration(pipe: &GstPipeline) -> f64 {
    let start = rune_core::time::now();
    let mut sought = false;
    while start.elapsed() < AUDIO_DURATION_TIMEOUT {
        if let Some(BusEvent::Error { .. }) = pipe.bus().timed_pop(AUDIO_DURATION_POLL_NS) {
            break;
        }
        let d = normalize_duration_ns(pipe.playbin().query_duration_ns());
        if d.is_finite() {
            return d;
        }
        if !sought && start.elapsed() >= AUDIO_DURATION_SEEK_AFTER {
            sought = true;
            if !pipe.playbin().seek(1.0, 0, true) {
                break;
            }
        }
    }
    normalize_duration_ns(pipe.playbin().query_duration_ns())
}

/// Synchronous, silent GStreamer decoder for headless (`Clock::Virtual`) runs.
pub(super) struct StillDecoder {
    pipe: GstPipeline,
    current: Option<(f64, ByteFrame)>,
    next: Option<(f64, ByteFrame)>,
}

impl StillDecoder {
    pub(super) fn open(
        source: &MediaSource,
        headers: &[(String, String)],
        kind: Kind,
    ) -> Result<(Option<Self>, Meta), String> {
        if source.is_live() {
            return Err("live media streams cannot be decoded as headless stills".into());
        }
        let api = gst_api()?;
        let resolved = resolve_source_for_open(source, headers)?;
        let local_seekable = is_local_seekable_source(&resolved);
        let (pipe, stream_has_audio) = drive_still_preroll(
            STILL_TIMEOUT,
            local_seekable,
            rune_core::time::now,
            |choice| {
                let pipe = GstPipeline::build(api, &resolved, headers, kind, true, choice)?;
                if pipe.playbin().set_state(GstState::Paused) == GstStateChange::Failure {
                    let mut msg = "failed to open media with GStreamer".to_owned();
                    while let Some(ev) = pipe.bus().pop() {
                        if let BusEvent::Error { message, .. } = ev {
                            msg = message;
                            break;
                        }
                    }
                    return Err(msg);
                }
                let used_playbin3 = pipe.used_playbin3;
                Ok((pipe, used_playbin3))
            },
            |pipe| {
                pipe.bus().timed_pop(POLL_NS).map(|ev| match ev {
                    BusEvent::AsyncDone => StillPrerollEvent::AsyncDone,
                    BusEvent::Error { message, .. } => StillPrerollEvent::Error(message),
                    BusEvent::StreamCollection { has_audio, .. } => {
                        StillPrerollEvent::StreamCollection { has_audio }
                    }
                    _ => StillPrerollEvent::Other,
                })
            },
        )?;

        let mut duration = normalize_duration_ns(pipe.playbin().query_duration_ns());
        let sound = pipe.detect_has_audio(kind, stream_has_audio);
        if kind == Kind::Audio {
            if !duration.is_finite() {
                duration = poll_audio_duration(&pipe);
            }
            return Ok((None, Meta { duration, size: None, frame: None, sound: true }));
        }

        let sink = pipe
            .appsink
            .as_ref()
            .ok_or_else(|| "missing GStreamer video appsink".to_owned())?;
        let sample = sink
            .appsink_try_pull_preroll(GST_SECOND)
            .ok_or_else(|| "GStreamer did not produce a preroll video frame".to_owned())?;
        let (frame, caps, pts) = sample.unpack(None)?;
        let meta = Meta {
            duration,
            size: Some((caps.width, caps.height)),
            frame: caps.frame_duration,
            sound,
        };
        let still = Self {
            pipe,
            current: Some((sanitize_time(pts.unwrap_or(0.0)), frame)),
            next: None,
        };
        Ok((Some(still), meta))
    }

    pub(super) fn decode_at(&mut self, at: f64) -> Result<(ByteFrame, f64), String> {
        let at = sanitize_time(at);
        let shows = |t: f64| t <= at + 1e-6;
        let reads_on = self.current.as_ref().is_some_and(|(t, _)| shows(*t) && at - *t < 1.0);
        if !reads_on {
            self.current = None;
            self.next = None;
            let at_ns = secs_to_gst_ns(at);
            let sample = seek_preroll_with_retry(
                || {
                    if !self.pipe.seek(1.0, at_ns, true) {
                        return Err("GStreamer seek failed".into());
                    }
                    self.wait_async_done()
                },
                || {
                    self.pipe
                        .appsink
                        .as_ref()
                        .and_then(|sink| sink.appsink_try_pull_preroll(GST_SECOND))
                },
            )?;
            if let Some(sample) = sample {
                let (frame, _, pts) = sample.unpack(self.pipe.last_exact_seek())?;
                self.current = Some((sanitize_time(pts.unwrap_or(at)), frame));
            }
        }
        if let Some((t, _)) = &self.next {
            if !shows(*t) {
                return self
                    .current
                    .as_ref()
                    .map(|(t, f)| (clone_byte_frame(f), *t))
                    .ok_or_else(|| "no video frame at that time".to_owned());
            }
            self.current = self.next.take();
        }
        if self.current.as_ref().is_some_and(|(t, _)| shows(*t)) {
            if let Some(sink) = &self.pipe.appsink {
                sink.appsink_set_max_buffers(1);
            }
            let _state = self.pipe.playbin().set_state(GstState::Playing);
            let scan_res = self.scan_until(at);
            if let Some(sink) = &self.pipe.appsink {
                sink.appsink_set_max_buffers(0);
            }
            let _state = self.pipe.playbin().set_state(GstState::Paused);
            scan_res?;
        }
        self.current
            .as_ref()
            .map(|(t, f)| (clone_byte_frame(f), *t))
            .ok_or_else(|| "no video frame at that time".to_owned())
    }

    fn wait_async_done(&self) -> Result<(), String> {
        let start = rune_core::time::now();
        loop {
            if start.elapsed() > STILL_TIMEOUT {
                return Err("timed out waiting for GStreamer seek".into());
            }
            if let Some(ev) = self.pipe.bus().timed_pop(POLL_NS) {
                match ev {
                    BusEvent::AsyncDone => return Ok(()),
                    BusEvent::Error { message, .. } => return Err(message),
                    _ => {}
                }
            }
        }
    }

    fn scan_until(&mut self, max_time: f64) -> Result<(), String> {
        let sink = self
            .pipe
            .appsink
            .as_ref()
            .ok_or_else(|| "missing GStreamer video appsink".to_owned())?;
        let bus = self.pipe.bus();
        let last_exact_seek = self.pipe.last_exact_seek();
        drive_still_scan(
            MAX_STILL_SCAN,
            max_time,
            250_000_000,
            &mut self.current,
            &mut self.next,
            || {
                bus.pop().map(|ev| match ev {
                    BusEvent::Error { message, .. } => StillScanEvent::Error(message),
                    BusEvent::Eos => StillScanEvent::Eos,
                    _ => StillScanEvent::Other,
                })
            },
            |timeout_ns| {
                let Some(sample) = sink.appsink_try_pull_sample(timeout_ns) else {
                    return Ok(None);
                };
                let (frame, _, pts) = sample.unpack(last_exact_seek)?;
                Ok(Some((sanitize_time(pts.unwrap_or(max_time)), frame)))
            },
        )
    }
}

fn clone_byte_frame(f: &ByteFrame) -> ByteFrame {
    ByteFrame {
        width: f.width,
        height: f.height,
        format: f.format,
        color: f.color,
        planes: f.planes.clone(),
    }
}