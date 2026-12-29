//! Helpers for pairing a separate audio `mf::Reader` onto a Windows video [`Decoder`].

use super::super::mf;
use super::super::state::{Stream, clip_done};
use super::Decoder;
use crate::video::{MediaSource, ReadCancel};
use crate::win_com::mf::MF_SOURCE_READER_ANY_STREAM;

/// Opens the optional separate audio leg for `Player::tracks` and merges its metadata into the
/// primary video `Opened` result (audio duration wins when finite and positive so audio ending
/// drives `Ended`).
pub(super) fn open_paired_audio(
    lib: &'static mf::Library,
    audio_source: Option<&MediaSource>,
    opened: &mut mf::Opened,
    cancel: ReadCancel,
) -> Result<(Option<mf::Reader>, f64), String> {
    let video_duration = opened.duration;
    let Some(source) = audio_source else {
        return Ok((None, video_duration));
    };
    let target = mf::Target::from_source(source)?;
    let audio_opened = mf::open_audio_with_cancel(lib, &target, cancel)?;
    if audio_opened.audio.is_none() || !audio_opened.has_sound {
        return Err("audio source has no playable audio track".into());
    }
    if audio_opened.duration.is_finite() && audio_opened.duration > 0.0 {
        opened.duration = audio_opened.duration;
    }
    opened.audio = audio_opened.audio;
    opened.sound = audio_opened.sound;
    opened.has_sound = true;
    Ok((Some(audio_opened.reader), video_duration))
}

impl Decoder {
    /// Seeks the primary reader and, for paired clips, the separate audio reader.
    ///
    /// When a paired video leg is slightly shorter than the audio leg, the video seek target is
    /// clamped to the video leg's duration so seeking into the trailing audio does not fail.
    pub(super) fn seek_readers(&mut self, at: f64) -> Result<(), String> {
        let video_at = if self.audio_reader.is_some()
            && self.video_duration.is_finite()
            && self.video_duration > 0.0
        {
            at.min(self.video_duration)
        } else {
            at
        };
        mf::seek(&mut self.reader, video_at)?;
        if let Some(audio_reader) = self.audio_reader.as_mut() {
            mf::seek(audio_reader, at)?;
        }
        Ok(())
    }

    /// Reads the next sample from either the separate audio reader (for paired `Stream::Sound`) or
    /// the primary reader, returning `(read, is_video)`.
    pub(super) fn read_stream(
        &mut self,
        stream: Stream,
        index: Option<u32>,
    ) -> Result<(mf::Read, bool), String> {
        let idx = index.unwrap_or(MF_SOURCE_READER_ANY_STREAM.0 as u32);
        if stream == Stream::Sound
            && let Some(audio_reader) = self.audio_reader.as_mut()
        {
            return Ok((mf::read(audio_reader, idx)?, false));
        }
        let read = mf::read(&mut self.reader, idx)?;
        let is_video = self.video.matches_stream(read.stream);
        Ok((read, is_video))
    }

    /// Returns `true` when the clip has reached EOS. For paired clips, the audio leg ending drives
    /// completion (while a shorter video leg holds its last decoded frame until audio ends).
    pub(super) fn is_clip_done(&self) -> bool {
        if self.audio_reader.is_some() {
            self.audio.is_ended()
        } else {
            clip_done(self.video, self.audio, self.output.is_some())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::audio;
    use super::super::super::still::ComGuard;
    use super::super::{Decoder, Job};
    use super::*;
    use crate::video::Kind;
    use std::path::Path;
    use std::sync::Arc;

    fn fixture(name: &str) -> MediaSource {
        MediaSource::File(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures").join(name),
        )
    }

    #[test]
    fn opens_seeks_and_reads_paired_video_and_audio() {
        let _com = ComGuard::init_mta().expect("MTA COM");
        let job = Job {
            source: fixture("rgbw.mp4"),
            audio_source: Some(fixture("silence.wav")),
            kind: Kind::Video,
            start: 0.0,
            exact: true,
            generation: 0,
            looping: false,
            sound: None,
            output_device: None,
            notify: Box::new(|| {}),
            clock: Arc::new(audio::Clock::default()),
            started: rune_core::time::now(),
        };
        let mut d = Decoder::open(&job).expect("open paired decoder");
        assert!(d.audio_reader.is_some());
        assert!(d.facts.meta.sound);
        assert!(d.facts.picture.is_some());
        assert!(d.facts.sound.is_some());

        let (v_read, is_v) = d.read_stream(Stream::Picture, d.video.index()).expect("read video");
        assert!(is_v);
        drop(v_read);
        let (a_read, is_v) = d.read_stream(Stream::Sound, d.audio.index()).expect("read audio");
        assert!(!is_v);
        drop(a_read);

        d.seek_readers(0.0).expect("seek both readers");
    }

    #[test]
    fn fails_when_paired_audio_leg_is_missing() {
        let _com = ComGuard::init_mta().expect("MTA COM");
        let job = Job {
            source: fixture("rgbw.mp4"),
            audio_source: Some(fixture("does-not-exist.wav")),
            kind: Kind::Video,
            start: 0.0,
            exact: true,
            generation: 0,
            looping: false,
            sound: None,
            output_device: None,
            notify: Box::new(|| {}),
            clock: Arc::new(audio::Clock::default()),
            started: rune_core::time::now(),
        };
        assert!(Decoder::open(&job).is_err());
    }
}
