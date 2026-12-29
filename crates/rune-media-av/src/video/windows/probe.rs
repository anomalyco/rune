//! Synchronous Media Foundation metadata probe without creating a `Player` or decoding frames.

#![allow(unsafe_code)]

use super::super::probe::MediaInfo;
use super::super::{MediaSource, Meta};
use super::mf::{self, Decode};
use super::still::ComGuard;
use rune_image::ColorGamut;
use crate::win_com::hr_message;
use crate::win_com::mf::{
    IMFMediaSource, IMFSourceReader, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ALL_STREAMS,
    MFMediaType_Video, MFVideoFormat_NV12,
};

/// Shuts down an `IMFMediaSource` after its `IMFSourceReader` drops.
struct SourceGuard(IMFMediaSource);

impl Drop for SourceGuard {
    fn drop(&mut self) {
        // SAFETY: `reader` is created with `MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN`
        // and declared after this guard so it releases first; shut down `IMFMediaSource` cleanly.
        unsafe { self.0.Shutdown() }.ok();
    }
}

/// Opens `source` via Media Foundation on the calling thread and reads container metadata without
/// creating a `Player` or spawning a decoder thread.
pub(in crate::video) fn probe_info(source: &MediaSource, headers: &[(String, String)]) -> Result<MediaInfo, String> {
    if !headers.is_empty() {
        return Err("request headers aren't supported for clips on Windows yet".into());
    }
    let target = mf::Target::from_source(source)?;
    // Reverse declaration drop order: `reader` -> `media_source.Shutdown()` -> `_com`.
    let _com = ComGuard::init_mta()?;
    let lib = mf::library()?;
    let media_source = SourceGuard(lib.resolve(&target)?);
    let reader = mf::create_raw_reader(lib, &media_source.0, Decode::Cpu)?;
    // SAFETY: `reader` is a live `IMFSourceReader` uniquely owned by this thread.
    let (video, audio) = unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok();
        mf::streams(&reader)
    };
    let (meta, gamut) = match (video, audio) {
        (Some(index), audio_index) => {
            let picture = probe_video_picture(lib, &reader, index)?;
            // SAFETY: `reader` is a live `IMFSourceReader` uniquely owned by this thread.
            let duration = unsafe { mf::duration(&reader) };
            (
                Meta {
                    duration,
                    size: Some(picture.natural),
                    frame: picture.frame_duration,
                    sound: audio_index.is_some(),
                },
                picture.color.gamut,
            )
        }
        (None, Some(_)) => {
            // SAFETY: `reader` is a live `IMFSourceReader` uniquely owned by this thread.
            let duration = unsafe { mf::duration(&reader) };
            (Meta { duration, size: None, frame: None, sound: true }, ColorGamut::Srgb)
        }
        (None, None) => return Err("no playable video or audio track".into()),
    };
    let initial_gamut = if gamut == ColorGamut::Srgb { ColorGamut::Srgb } else { ColorGamut::DisplayP3 };
    let mut info = MediaInfo::from_meta(meta, initial_gamut);
    info.video_streams = mf::list_video_streams_raw(&reader);
    info.audio_streams = mf::list_audio_tracks_raw(&reader)
        .into_iter()
        .map(super::super::AudioStreamInfo::from)
        .collect();
    if info
        .video_streams
        .first()
        .is_some_and(|v| v.color.primaries.is_some_and(super::super::ColorPrimaries::is_wide_gamut))
    {
        info.gamut = ColorGamut::DisplayP3;
    }
    Ok(info)
}

/// Reads the first video stream's picture facts directly from its native media type (avoiding
/// instantiating a software decoder MFT), falling back to NV12 negotiation only when the
/// container header omits frame dimensions.
fn probe_video_picture(lib: &mf::Library, reader: &IMFSourceReader, index: u32) -> Result<mf::Picture, String> {
    // SAFETY: `reader` is a live `IMFSourceReader` uniquely owned by this thread, and
    // `GetNativeMediaType` yields a live `IMFMediaType` on success.
    if let Some(pic) = unsafe { reader.GetNativeMediaType(index, 0).ok().and_then(|t| mf::picture(&t).ok()) } {
        return Ok(pic);
    }
    // SAFETY: `reader` is a live `IMFSourceReader` uniquely owned by this thread; negotiating
    // NV12 parses stream headers for containers that omit `MF_MT_FRAME_SIZE`.
    unsafe {
        reader.SetStreamSelection(index, true).map_err(hr_message)?;
        let wanted = lib.media_type()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(hr_message)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(hr_message)?;
        reader.SetCurrentMediaType(index, None, &wanted).map_err(|e| mf::no_decoder(e, "video"))?;
        mf::cap_decoder_threads(reader, index);
        let current = reader.GetCurrentMediaType(index).map_err(hr_message)?;
        mf::picture(&current)
    }
}
