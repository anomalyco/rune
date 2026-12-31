//! Synchronous Linux `MediaInfo::probe` backed by runtime-loaded (`dlopen`) GStreamer plus the
//! bounded pure-Rust container header reader (MP4/MOV and Matroska/WebM).

use super::super::probe::MediaInfo;
use super::super::stream_info::{self, AudioStreamInfo, ContainerStreams};
use super::super::{Kind, MediaSource, Meta};
use super::abi::{GstState, GstStateChange, gst_api};
use super::ffi::{BusEvent, GstStreamInfo, legacy_playbin_tracks};
use super::lifecycle::{
    STILL_TIMEOUT, StillPrerollEvent, drive_still_preroll, is_local_seekable_source,
};
use super::orient::upright_size;
use super::pipeline::{GstPipeline, POLL_NS};
use crate::native_surface::Orient;
use std::cell::Cell;
use super::state::{ResolvedSource, normalize_duration_ns, resolve_source_for_open};
use rune_image::ColorGamut;

/// Synchronously probes `source` on Linux using GStreamer when available and merging static
/// container headers for local MP4/MOV/MKV/WebM sources.
///
/// When GStreamer is not installed or lacks a codec plugin to preroll, a valid local MP4/MOV or
/// Matroska/WebM container still succeeds from its parsed headers alone; missing, corrupt, or
/// unreadable sources return `Err`.
pub(in crate::video) fn probe_info(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<MediaInfo, String> {
    let resolved = resolve_source_for_open(source, headers)?;
    let container = stream_info::read_source_streams(source);
    match probe_with_gstreamer(&resolved, headers, &container) {
        Ok(mut info) => {
            stream_info::apply_container_streams(&mut info, &container);
            Ok(info)
        }
        Err(err) => {
            if container.has_streams() {
                let mut info = MediaInfo::default();
                stream_info::apply_container_streams(&mut info, &container);
                Ok(info)
            } else {
                Err(err)
            }
        }
    }
}

fn probe_with_gstreamer(
    resolved: &ResolvedSource,
    headers: &[(String, String)],
    container: &ContainerStreams,
) -> Result<MediaInfo, String> {
    let api = gst_api()?;
    let local_seekable = is_local_seekable_source(resolved);
    let kind = if container.video.is_empty() && !container.audio.is_empty() {
        Kind::Audio
    } else {
        Kind::Video
    };
    let mut collected = GstStreamInfo::default();
    let mut saw_collection = false;
    let tag_orient = Cell::new(None);
    let (pipe, stream_has_audio) = drive_still_preroll(
        STILL_TIMEOUT,
        local_seekable,
        rune_core::time::now,
        |choice| {
            tag_orient.set(None);
            let pipe = GstPipeline::build(api, resolved, headers, kind, true, choice)?;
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
                    collected = streams;
                    saw_collection = true;
                    StillPrerollEvent::StreamCollection { has_audio }
                }
                BusEvent::ImageOrientation(o) => {
                    tag_orient.set(Some(o));
                    StillPrerollEvent::Other
                }
                _ => StillPrerollEvent::Other,
            })
        },
    )?;

    let duration = normalize_duration_ns(pipe.playbin().query_duration_ns());
    let has_audio = pipe.detect_has_audio(kind, stream_has_audio) || !collected.audio.is_empty();
    let mut size = collected
        .video
        .first()
        .and_then(|v| v.display_size.or(v.coded_size));
    let mut frame = collected
        .video
        .first()
        .and_then(|v| v.frame_rate)
        .map(|fps| f64::from(fps.den()) / f64::from(fps.num()));

    // On legacy `playbin` (no `stream-collection`), inspect a non-blocking preroll sample if one
    // is already queued on the video `appsink`.
    if collected.video_orient.is_none()
        && let Some(orient) = tag_orient.get()
        && let Some((w, h)) = size
    {
        size = Some(upright_size(w, h, orient));
    }
    if size.is_none()
        && let Some(sink) = pipe.appsink.as_ref()
        && let Some(sample) = sink.appsink_try_pull_preroll(0)
        && let Ok((_, caps, _)) = sample.unpack(None)
    {
        let orient = tag_orient.get().or(collected.video_orient).unwrap_or(Orient::UP);
        size = Some(upright_size(caps.width, caps.height, orient));
        frame = frame.or(caps.frame_duration);
    }

    if size.is_none() && !has_audio && !container.has_streams() {
        return Err("no playable video or audio track".into());
    }

    let mut info = MediaInfo::from_meta(
        Meta { duration, size, frame, sound: has_audio },
        ColorGamut::Srgb,
    );
    info.video_streams = collected.video;
    if saw_collection {
        info.audio_streams =
            collected.audio.into_iter().map(|(t, _)| AudioStreamInfo::from(t)).collect();
    } else if !pipe.used_playbin3 {
        let (tracks, _) = legacy_playbin_tracks(pipe.playbin());
        info.audio_streams = tracks.into_iter().map(AudioStreamInfo::from).collect();
    }
    Ok(info)
}
