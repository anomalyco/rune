//! Media Foundation audio-stream enumeration and live switching.

#![allow(unsafe_code)]

use super::{Reader, Sound, current_sound, sound};
use crate::video::audio_track::{AudioTrackInfo, clean_opt};
use crate::video::stream_info::codec::{
    aac_profile_level_indication, channel_layout_from_wave_mask,
};
use crate::win_com::Guid;
use crate::win_com::mf::{
    IMFSourceReader, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_CHANNEL_MASK, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_SUBTYPE, MF_SD_LANGUAGE, MF_SD_STREAM_NAME, MFAudioFormat_AAC,
    MFAudioFormat_ALAC, MFAudioFormat_DTS, MFAudioFormat_Dolby_AC3, MFAudioFormat_Dolby_DDPlus,
    MFAudioFormat_FLAC, MFAudioFormat_Float, MFAudioFormat_MP3, MFAudioFormat_Opus,
    MFAudioFormat_PCM, MFAudioFormat_Vorbis, MFAudioFormat_WMAudioV8, MFAudioFormat_WMAudioV9,
    MFMediaType_Audio,
};

/// Enumerates all audio streams exposed by `reader` and returns `(tracks, active_id)`.
pub(in crate::video::windows) fn list_audio_tracks(
    reader: &Reader,
) -> (Vec<AudioTrackInfo>, Option<u64>) {
    let Some(raw) = reader.reader.as_ref() else {
        return (Vec::new(), None);
    };
    let tracks = list_audio_tracks_raw(raw);
    let active = reader.audio.map(u64::from);
    (tracks, active)
}

/// Enumerates all audio streams exposed by a raw `IMFSourceReader`, using stream indices as IDs.
pub(in crate::video::windows) fn list_audio_tracks_raw(
    raw: &IMFSourceReader,
) -> Vec<AudioTrackInfo> {
    let mut tracks = Vec::new();
    for index in 0..64u32 {
        // SAFETY: `raw` is a live `IMFSourceReader` uniquely owned by the calling thread; an
        // index past the last stream returns an error and ends the scan.
        let Ok(media_type) = (unsafe { raw.GetNativeMediaType(index, 0) }) else {
            break;
        };
        // SAFETY: `media_type` is a live `IMFMediaType`.
        let is_audio = unsafe { media_type.GetMajorType() }.is_ok_and(|m| m == MFMediaType_Audio);
        if !is_audio {
            continue;
        }
        let label = presentation_string(raw, index, &MF_SD_STREAM_NAME);
        let language = presentation_string(raw, index, &MF_SD_LANGUAGE);
        // SAFETY: `media_type` is a live `IMFMediaType`.
        let (channels, sample_rate, channel_mask, avg_bytes, avg_bits, subtype, aac_pli) = unsafe {
            (
                media_type.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok().filter(|&c| c > 0),
                media_type.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok().filter(|&r| r > 0),
                media_type.GetUINT32(&MF_MT_AUDIO_CHANNEL_MASK).ok(),
                media_type.GetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND).ok().filter(|&b| b > 0),
                media_type.GetUINT32(&MF_MT_AVG_BITRATE).ok().filter(|&b| b > 0),
                media_type.GetGUID(&MF_MT_SUBTYPE).ok(),
                media_type.GetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION).ok(),
            )
        };
        let codec = subtype.and_then(mf_codec_name);
        let profile = if codec.as_deref() == Some("aac") {
            aac_pli.and_then(aac_profile_level_indication)
        } else {
            None
        };
        let channel_layout = channel_mask.and_then(channel_layout_from_wave_mask);
        let bitrate = avg_bytes.map(|b| u64::from(b) * 8).or_else(|| avg_bits.map(u64::from));
        let is_default = tracks.is_empty();
        tracks.push(AudioTrackInfo {
            id: u64::from(index),
            label,
            language,
            channels,
            codec,
            profile,
            channel_layout,
            sample_rate,
            bitrate,
            is_default,
        });
    }
    tracks
}

/// Switches `reader`'s selected audio stream to `index`, negotiating 32-bit float PCM output.
/// Restores the previously selected audio stream (best-effort) if `index` cannot be configured.
pub(in crate::video::windows) fn select_audio_stream(
    reader: &mut Reader,
    index: u32,
) -> Result<Sound, String> {
    let raw = reader.reader.as_ref().ok_or("no active source reader")?;
    if reader.audio == Some(index) {
        // SAFETY: `raw` is live and owned by this thread; `index` is the active audio stream.
        return unsafe { current_sound(raw, index) };
    }
    let prev = reader.audio;
    if let Some(old) = prev {
        // SAFETY: `raw` is live and owned by this thread.
        unsafe { raw.SetStreamSelection(old, false) }.ok();
    }
    // SAFETY: `raw` is live and owned by this thread; `sound` deselects `index` on error.
    match unsafe { sound(reader.lib, raw, index) } {
        Ok(next) => {
            reader.audio = Some(index);
            Ok(next)
        }
        Err(err) => {
            if let Some(old) = prev {
                // SAFETY: `raw` is live and owned by this thread; restore the prior stream.
                unsafe { sound(reader.lib, raw, old) }.ok();
            }
            Err(err)
        }
    }
}

fn presentation_string(reader: &IMFSourceReader, stream: u32, key: &Guid) -> Option<String> {
    // SAFETY: `reader` is a live `IMFSourceReader`; returned `PropVariant` clears itself on drop.
    let pv = unsafe { reader.GetPresentationAttribute(stream, key) }.ok()?;
    pv.as_wide_string().and_then(clean_opt)
}

fn mf_codec_name(subtype: Guid) -> Option<String> {
    let name = if subtype == MFAudioFormat_AAC {
        "aac"
    } else if subtype == MFAudioFormat_MP3 {
        "mp3"
    } else if subtype == MFAudioFormat_PCM || subtype == MFAudioFormat_Float {
        "pcm"
    } else if subtype == MFAudioFormat_FLAC {
        "flac"
    } else if subtype == MFAudioFormat_ALAC {
        "alac"
    } else if subtype == MFAudioFormat_Opus {
        "opus"
    } else if subtype == MFAudioFormat_Vorbis {
        "vorbis"
    } else if subtype == MFAudioFormat_Dolby_AC3 {
        "ac3"
    } else if subtype == MFAudioFormat_Dolby_DDPlus {
        "eac3"
    } else if subtype == MFAudioFormat_DTS {
        "dts"
    } else if subtype == MFAudioFormat_WMAudioV8 || subtype == MFAudioFormat_WMAudioV9 {
        "wma"
    } else {
        return None;
    };
    Some(name.to_owned())
}
