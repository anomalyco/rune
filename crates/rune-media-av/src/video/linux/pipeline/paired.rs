//! Single-clock GStreamer `GstPipeline` pairing two `uridecodebin` legs (video + audio) for
//! `Player::tracks`.
//!
//! Contains zero `unsafe` code: all FFI calls and GObject references stay in [`super::super::ffi`].

use super::super::super::{Kind, TrackSource};
use super::super::abi::{GstApi, GstState, GstStateChange};
use super::super::audio_sink::normalize_gst_audio_device;
use super::super::caps::build_appsink_caps;
use super::super::ffi::{BusEvent, GstCapsRef, GstElementRef};
use super::super::lifecycle::{DmabufLifecycle, MediaStreamSlot, PlaybinChoice};
use super::super::state::{GST_CLOCK_TIME_NONE, ResolvedSource, resolve_source_for_open};
use super::{GstPipeline, make_audio_sink};
use crate::frame::plane_pool::PlaneBufferPool;
use std::ffi::CString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Resolved audio leg stored by the Linux playback worker for paired `Player::tracks` clips.
pub(super) type ResolvedAudio = (ResolvedSource, Vec<(String, String)>);

/// Extra elements and stream state owned by a paired `GstPipeline`.
pub(super) struct PairedState {
    pub(super) volume: GstElementRef,
    pub(super) audio_stream_slot: Option<MediaStreamSlot>,
    video_missing: Arc<AtomicBool>,
    audio_missing: Arc<AtomicBool>,
}

impl PairedState {
    /// Returns an error once either `uridecodebin` finishes exposing pads without a matching
    /// raw video or audio pad.
    pub(super) fn missing_track_error(&self) -> Option<&'static str> {
        if self.video_missing.load(Ordering::Acquire) {
            Some("video source has no playable video track")
        } else if self.audio_missing.load(Ordering::Acquire) {
            Some("audio source has no playable audio track")
        } else {
            None
        }
    }

    pub(super) fn clear_stream(&mut self) {
        if let Some(slot) = self.audio_stream_slot.take() {
            slot.clear();
        }
    }
}

/// Resolves an optional paired audio [`TrackSource`] before opening the GStreamer pipeline.
pub(super) fn resolve_audio(audio: Option<&TrackSource>) -> Result<Option<ResolvedAudio>, String> {
    let Some(audio) = audio else {
        return Ok(None);
    };
    let resolved = resolve_source_for_open(&audio.source, &audio.headers)?;
    Ok(Some((resolved, audio.headers.clone())))
}

/// Starts either a paired dual-`uridecodebin` pipeline (when `audio` is `Some`) or the standard
/// single-source `playbin`/`playbin3` pipeline.
#[allow(clippy::too_many_arguments)]
pub(super) fn start_live_or_paired(
    api: GstApi,
    source: &ResolvedSource,
    headers: &[(String, String)],
    audio: Option<&ResolvedAudio>,
    kind: Kind,
    video_only: bool,
    muted: bool,
    volume: f32,
    allow_dmabuf: bool,
    output_device: Option<&str>,
    playbin_choice: PlaybinChoice,
) -> Result<GstPipeline, String> {
    let Some((audio_src, audio_headers)) = audio else {
        return GstPipeline::start_live(
            api, source, headers, kind, video_only, muted, volume, allow_dmabuf, output_device,
            playbin_choice,
        );
    };
    let mut pipe = build_paired(api, source, headers, audio_src, audio_headers, output_device)?;
    pipe.audio_control().set_bool_prop(c"mute", muted);
    pipe.audio_control().set_double_prop(c"volume", f64::from(volume.clamp(0.0, 1.0)));
    if pipe.playbin().set_state(GstState::Paused) == GstStateChange::Failure {
        let mut msg = "failed to start paired GStreamer pipeline".to_owned();
        while let Some(ev) = pipe.bus().pop() {
            if let BusEvent::Error { message, .. } = ev {
                msg = message;
                break;
            }
        }
        pipe.teardown(false);
        return Err(msg);
    }
    Ok(pipe)
}

fn configure_uridecodebin(
    elem: &GstElementRef,
    source: &ResolvedSource,
    headers: &[(String, String)],
) -> Result<Option<MediaStreamSlot>, String> {
    match source {
        ResolvedSource::Uri(uri) => {
            let c_uri = CString::new(uri.as_str())
                .map_err(|_| "media URI contains a NUL byte".to_owned())?;
            elem.set_string_prop(c"uri", &c_uri);
            if !headers.is_empty() {
                elem.connect_source_setup_headers(headers.to_vec());
            }
            Ok(None)
        }
        ResolvedSource::AppSrc(stream) => {
            let slot = MediaStreamSlot::new(stream.clone());
            // Attach the fail-closed local-only autoplug guard BEFORE assigning `appsrc://`.
            if !elem.connect_restrict_appsrc_autoplug(slot.clone()) {
                return Err(
                    "could not restrict GStreamer autoplugging for in-memory media stream"
                        .to_owned(),
                );
            }
            elem.set_string_prop(c"uri", c"appsrc://");
            elem.connect_source_setup_stream(slot.clone());
            Ok(Some(slot))
        }
    }
}

fn build_paired(
    api: GstApi,
    video: &ResolvedSource,
    video_headers: &[(String, String)],
    audio: &ResolvedSource,
    audio_headers: &[(String, String)],
    output_device: Option<&str>,
) -> Result<GstPipeline, String> {
    let pipeline = GstElementRef::make_pipeline(api, c"rune-paired-player")?;
    let v_src = GstElementRef::make(api, c"uridecodebin")?;
    let a_src = GstElementRef::make(api, c"uridecodebin")?;
    v_src.connect_skip_audio_autoplug();

    let stream_slot = configure_uridecodebin(&v_src, video, video_headers)?;
    let audio_stream_slot = configure_uridecodebin(&a_src, audio, audio_headers)?;

    let v_queue = GstElementRef::make(api, c"queue")?;
    let v_conv = GstElementRef::make(api, c"videoconvert")?;
    let appsink = GstElementRef::make(api, c"appsink")?;
    let caps_str = build_appsink_caps(&[], false);
    let c_caps = CString::new(caps_str).map_err(|_| "invalid appsink caps literal".to_owned())?;
    let caps = GstCapsRef::from_str(api, &c_caps)?;
    appsink.appsink_configure(&caps, true, true, 2);

    let a_queue = GstElementRef::make(api, c"queue")?;
    let a_conv = GstElementRef::make(api, c"audioconvert")?;
    let a_resamp = GstElementRef::make(api, c"audioresample")?;
    let a_vol = GstElementRef::make(api, c"volume")?;
    let a_sink = match normalize_gst_audio_device(output_device) {
        Some(device) => make_audio_sink(api, &device)?,
        None => GstElementRef::make(api, c"autoaudiosink")?,
    };

    for child in [&v_src, &a_src, &v_queue, &v_conv, &appsink, &a_queue, &a_conv, &a_resamp, &a_vol, &a_sink] {
        if !pipeline.bin_add(child) {
            return Err("failed to add element to paired GStreamer pipeline".to_owned());
        }
    }
    if !v_queue.link(&v_conv) || !v_conv.link(&appsink) {
        return Err("failed to link paired GStreamer video branch".to_owned());
    }
    if !a_queue.link(&a_conv) || !a_conv.link(&a_resamp) || !a_resamp.link(&a_vol) || !a_vol.link(&a_sink) {
        return Err("failed to link paired GStreamer audio branch".to_owned());
    }

    let video_missing = Arc::new(AtomicBool::new(false));
    let audio_missing = Arc::new(AtomicBool::new(false));
    if !v_src.connect_pad_added_link(&v_queue, "video/x-raw", Arc::clone(&video_missing))
        || !a_src.connect_pad_added_link(&a_queue, "audio/x-raw", Arc::clone(&audio_missing))
    {
        return Err("required GStreamer pad-linking symbols are unavailable for paired tracks".to_owned());
    }

    let bus = pipeline
        .bus()
        .ok_or_else(|| "GStreamer pipeline did not provide a message bus".to_owned())?;

    Ok(GstPipeline {
        appsink: Some(appsink),
        bus: Some(bus),
        playbin: Some(pipeline),
        stream_slot,
        paired: Some(PairedState { volume: a_vol, audio_stream_slot, video_missing, audio_missing }),
        import_formats: Vec::new(),
        dmabuf_disabled: true,
        used_playbin3: false,
        dmabuf_lifecycle: Arc::new(DmabufLifecycle::new()),
        plane_pool: PlaneBufferPool::new(),
        last_exact_seek_ns: AtomicU64::new(GST_CLOCK_TIME_NONE),
    })
}
