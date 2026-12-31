//! Synchronous, silent GStreamer still-frame decoder for Linux headless (`Clock::Virtual`)
//! `probe` and `decode`, and for off-main-thread video thumbnails (`Thumbnails`).

use std::cell::Cell;
use std::time::Duration;

use super::super::thumbnails::{DecodedFrame, ThumbnailPrecision};
use super::super::{DEFAULT_FRAME, Kind, MediaSource, Meta};
use super::abi::{GstApi, GstState, GstStateChange, gst_api};
use super::ffi::{BusEvent, GstElementRef};
use super::lifecycle::{
    STILL_TIMEOUT, StillPrerollEvent, StillScanEvent, drive_still_preroll, drive_still_scan,
    is_local_seekable_source, seek_preroll_with_retry,
};
use super::pipeline::{GstPipeline, POLL_NS};
use super::state::{
    GST_SECOND, normalize_duration_ns, resolve_source_for_open, sanitize_time, secs_to_gst_ns,
};
use super::thumbnail::{
    DecodeAttempt, NO_FRAME, clamp_thumbnail_target, convert_thumbnail_frame,
    decode_with_eos_fallback, effective_video_duration,
};
use super::orient::upright_size;
use crate::native_surface::{ByteFrame, Orient};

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
    orient: Orient,
}

/// Attaches GStreamer's optional `videoflip` element in automatic orientation mode while `playbin`
/// is still in `GST_STATE_NULL` so rotated clips (such as phone portrait videos) decode upright.
/// When the `videofilter` plugin is not installed, leaves the pipeline unchanged without error.
fn attach_auto_orient_filter(api: GstApi, playbin: &GstElementRef) {
    if !playbin.has_property(c"video-filter") {
        return;
    }
    let Ok(flip) = GstElementRef::make(api, c"videoflip") else {
        return;
    };
    if flip.has_property(c"video-direction") {
        flip.set_arg(c"video-direction", c"auto");
        playbin.set_element_prop(c"video-filter", &flip);
    } else if flip.has_property(c"method") {
        flip.set_arg(c"method", c"automatic");
        playbin.set_element_prop(c"video-filter", &flip);
    }
}

impl StillDecoder {
    pub(super) fn orient(&self) -> Orient {
        self.orient
    }

    pub(super) fn open(
        source: &MediaSource,
        headers: &[(String, String)],
        kind: Kind,
    ) -> Result<(Option<Self>, Meta), String> {
        Self::open_inner(source, headers, kind, false)
    }

    fn open_inner(
        source: &MediaSource,
        headers: &[(String, String)],
        kind: Kind,
        auto_orient: bool,
    ) -> Result<(Option<Self>, Meta), String> {
        if source.is_live() {
            return Err("live media streams cannot be decoded as headless stills".into());
        }
        let api = gst_api()?;
        let resolved = resolve_source_for_open(source, headers)?;
        let local_seekable = is_local_seekable_source(&resolved);
        let track_orient = !auto_orient && kind == Kind::Video;
        let tag_orient = Cell::new(None);
        let stream_orient = Cell::new(None);
        let (pipe, stream_has_audio) = drive_still_preroll(
            STILL_TIMEOUT,
            local_seekable,
            rune_core::time::now,
            |choice| {
                tag_orient.set(None);
                stream_orient.set(None);
                let pipe = GstPipeline::build(api, &resolved, headers, kind, true, choice)?;
                if auto_orient && kind == Kind::Video {
                    attach_auto_orient_filter(api, pipe.playbin());
                }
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
                    BusEvent::StreamCollection { has_audio, streams } => {
                        if track_orient && let Some(o) = streams.video_orient {
                            stream_orient.set(Some(o));
                        }
                        StillPrerollEvent::StreamCollection { has_audio }
                    }
                    BusEvent::ImageOrientation(o) => {
                        if track_orient {
                            tag_orient.set(Some(o));
                        }
                        StillPrerollEvent::Other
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
        if track_orient {
            while let Some(ev) = pipe.bus().pop() {
                match ev {
                    BusEvent::ImageOrientation(o) => tag_orient.set(Some(o)),
                    BusEvent::Error { message, .. } => return Err(message),
                    _ => {}
                }
            }
        }
        let orient = if track_orient {
            tag_orient.get().or_else(|| stream_orient.get()).unwrap_or(Orient::UP)
        } else {
            Orient::UP
        };
        let (frame, caps, pts) = sample.unpack(None)?;
        let meta = Meta {
            duration,
            size: Some(upright_size(caps.width, caps.height, orient)),
            frame: caps.frame_duration,
            sound,
        };
        let still = Self {
            pipe,
            current: Some((sanitize_time(pts.unwrap_or(0.0)), frame)),
            next: None,
            orient,
        };
        Ok((Some(still), meta))
    }

    fn video_duration(&self, pipeline_duration: f64) -> f64 {
        let sink_duration = self
            .pipe
            .appsink
            .as_ref()
            .map_or(f64::INFINITY, |sink| normalize_duration_ns(sink.query_duration_ns()));
        effective_video_duration(pipeline_duration, sink_duration)
    }

    fn seek_preroll(&mut self, at: f64, exact: bool) -> Result<Option<(ByteFrame, f64)>, String> {
        self.current = None;
        self.next = None;
        let at_ns = secs_to_gst_ns(at);
        let sample = seek_preroll_with_retry(
            || {
                if !self.pipe.seek(1.0, at_ns, exact) {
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
        let Some(sample) = sample else {
            return Ok(None);
        };
        let seek_target = if exact { self.pipe.last_exact_seek() } else { None };
        let (frame, _, pts) = sample.unpack(seek_target)?;
        Ok(Some((frame, sanitize_time(pts.unwrap_or(at)))))
    }

    fn scan_forward_to(&mut self, at: f64) -> Result<(), String> {
        if let Some(sink) = &self.pipe.appsink {
            sink.appsink_set_max_buffers(1);
        }
        let _state = self.pipe.playbin().set_state(GstState::Playing);
        let scan_res = self.scan_until(at);
        if let Some(sink) = &self.pipe.appsink {
            sink.appsink_set_max_buffers(0);
        }
        let _state = self.pipe.playbin().set_state(GstState::Paused);
        scan_res
    }

    pub(super) fn decode_at(&mut self, at: f64) -> Result<(ByteFrame, f64), String> {
        let at = sanitize_time(at);
        let shows = |t: f64| t <= at + 1e-6;
        let reads_on = self.current.as_ref().is_some_and(|(t, _)| shows(*t) && at - *t < 1.0);
        if !reads_on
            && let Some((frame, pts)) = self.seek_preroll(at, true)?
        {
            self.current = Some((pts, frame));
        }
        if let Some((t, _)) = &self.next {
            if !shows(*t) {
                return self
                    .current
                    .as_ref()
                    .map(|(t, f)| (clone_byte_frame(f), *t))
                    .ok_or_else(|| NO_FRAME.to_owned());
            }
            self.current = self.next.take();
        }
        if self.current.as_ref().is_some_and(|(t, _)| shows(*t)) {
            self.scan_forward_to(at)?;
        }
        self.current
            .as_ref()
            .map(|(t, f)| (clone_byte_frame(f), *t))
            .ok_or_else(|| NO_FRAME.to_owned())
    }

    /// Seeks accurately to `seek_to` and scans forward up to `max_time`, returning the last
    /// decoded frame at or before `max_time` (used when a seek at/past video EOS yields no frame).
    fn seek_and_scan_last(
        &mut self,
        seek_to: f64,
        max_time: f64,
    ) -> Result<(ByteFrame, f64), String> {
        let seek_to = sanitize_time(seek_to);
        let max_time = sanitize_time(max_time);
        if let Some((frame, pts)) = self.seek_preroll(seek_to, true)? {
            self.current = Some((pts, frame));
        }
        if self.current.as_ref().is_some_and(|(t, _)| *t <= max_time + 1e-6) {
            self.scan_forward_to(max_time)?;
        }
        self.current
            .as_ref()
            .map(|(t, f)| (clone_byte_frame(f), *t))
            .ok_or_else(|| NO_FRAME.to_owned())
    }

    /// Performs a `KEY_UNIT` seek to `at` and returns the resulting preroll frame (typically the
    /// keyframe at or before `at`, matching the Windows Media Foundation backend).
    fn decode_keyframe_at(&mut self, at: f64) -> Result<(ByteFrame, f64), String> {
        let at = sanitize_time(at);
        if at <= 1e-6
            && let Some((t, f)) = &self.current
            && *t <= 1e-6
        {
            return Ok((clone_byte_frame(f), *t));
        }
        self.seek_preroll(at, false)?.ok_or_else(|| NO_FRAME.to_owned())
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

struct OpenedThumbnailStill {
    still: StillDecoder,
    duration: f64,
    frame_step: f64,
    natural: (u32, u32),
}

fn open_thumbnail_still(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<OpenedThumbnailStill, String> {
    let (still, meta) = StillDecoder::open_inner(source, headers, Kind::Video, true)?;
    let still = still.ok_or_else(|| "no playable video track".to_owned())?;
    let natural = meta.size.ok_or_else(|| "no playable video track".to_owned())?;
    let duration = still.video_duration(meta.duration);
    let frame_step = meta.frame.unwrap_or(DEFAULT_FRAME);
    Ok(OpenedThumbnailStill { still, duration, frame_step, natural })
}

/// CPU GStreamer still-frame decoder for a single [`Thumbnails`](super::super::Thumbnails) batch.
pub(in crate::video) struct ThumbnailDecoder {
    source: MediaSource,
    headers: Vec<(String, String)>,
    still: StillDecoder,
    duration: f64,
    frame_step: f64,
    natural: (u32, u32),
    /// Set after a non-EOS pipeline/seek error so the next timestamp in the batch reopens a fresh
    /// GStreamer pipeline instead of staying stuck in an error state.
    poisoned: bool,
}

/// Opens `source` once on the current worker thread for off-main-thread Linux thumbnail decoding.
pub(in crate::video) fn open_thumbnails(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<ThumbnailDecoder, String> {
    let opened = open_thumbnail_still(source, headers)?;
    Ok(ThumbnailDecoder {
        source: source.clone(),
        headers: headers.to_vec(),
        still: opened.still,
        duration: opened.duration,
        frame_step: opened.frame_step,
        natural: opened.natural,
        poisoned: false,
    })
}

impl ThumbnailDecoder {
    pub(in crate::video) fn decode(
        &mut self,
        at: f64,
        max_size: u32,
        precision: ThumbnailPrecision,
    ) -> Result<DecodedFrame, String> {
        if self.poisoned {
            let opened = open_thumbnail_still(&self.source, &self.headers)?;
            self.still = opened.still;
            self.duration = opened.duration;
            self.frame_step = opened.frame_step;
            self.natural = opened.natural;
            self.poisoned = false;
        }
        let target = clamp_thumbnail_target(at, self.duration);
        let still = &mut self.still;
        let (frame, pts) = decode_with_eos_fallback(
            target,
            self.duration,
            self.frame_step,
            &mut self.poisoned,
            |attempt| match (precision, attempt) {
                (ThumbnailPrecision::Exact, DecodeAttempt::Primary(t)) => still.decode_at(t),
                (ThumbnailPrecision::Exact, DecodeAttempt::Fallback { seek_to, max_time }) => {
                    still.seek_and_scan_last(seek_to, max_time)
                }
                (ThumbnailPrecision::NearestKeyframe, DecodeAttempt::Primary(t)) => {
                    still.decode_keyframe_at(t)
                }
                (
                    ThumbnailPrecision::NearestKeyframe,
                    DecodeAttempt::Fallback { seek_to, .. },
                ) => still.decode_keyframe_at(seek_to),
            },
        )?;
        convert_thumbnail_frame(&frame, pts, self.natural, max_size)
    }
}
