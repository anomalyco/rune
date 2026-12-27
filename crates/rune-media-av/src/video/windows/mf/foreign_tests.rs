use super::*;

#[test]
fn recognizes_foreign_audio_extensions_case_insensitively() {
    for ext in ["ogg", "OGG", "oga", "opus", "Opus", "webm", "weba", "mka", "mkv"] {
        assert!(is_foreign_audio_ext(ext), "expected foreign audio ext: {ext}");
    }
    for ext in ["", "wav", "mp3", "m4a", "flac", "mp4", "ogv", "spx", "ogg.mp3"] {
        assert!(!is_foreign_audio_ext(ext), "unexpected foreign audio ext: {ext}");
    }
}

#[cfg(not(feature = "ogg-audio"))]
mod ogg_disabled {
    use super::*;
    use crate::video::MediaStream;
    use crate::video::windows::mf::error::UNSUPPORTED_FORMAT;
    use std::sync::Arc;

    #[test]
    fn hints_ogg_audio_feature_only_for_unsupported_foreign_audio() {
        let ogg = Target::Stream {
            stream: MediaStream::from_bytes(Arc::from(&b"OggS"[..]), "audio/ogg", "ogg"),
            ext: "ogg".into(),
        };
        let hinted = hint_ogg_audio_feature(&ogg, UNSUPPORTED_FORMAT.to_owned());
        assert!(hinted.contains("ogg-audio"), "{hinted}");

        let codec_err =
            "no audio decoder for this codec (Media Foundation has none installed)".to_owned();
        let hinted_codec = hint_ogg_audio_feature(&ogg, codec_err);
        assert!(hinted_codec.contains("ogg-audio"), "{hinted_codec}");

        let other_err = "access to the clip was denied".to_owned();
        assert_eq!(hint_ogg_audio_feature(&ogg, other_err.clone()), other_err);

        let mp3 = Target::Stream {
            stream: MediaStream::from_bytes(Arc::from(&b"ID3"[..]), "audio/mpeg", "mp3"),
            ext: "mp3".into(),
        };
        assert_eq!(
            hint_ogg_audio_feature(&mp3, UNSUPPORTED_FORMAT.to_owned()),
            UNSUPPORTED_FORMAT
        );

        let remote = Target::Remote(crate::win_com::wide_nul("https://example.com/clip.ogg"));
        assert_eq!(
            hint_ogg_audio_feature(&remote, UNSUPPORTED_FORMAT.to_owned()),
            UNSUPPORTED_FORMAT
        );
    }
}

#[cfg(feature = "ogg-audio")]
mod ogg_enabled {
    use super::*;
    use crate::video::windows::mf::{self, Sound};
    use crate::video::windows::still::ComGuard;
    use crate::video::{MediaSource, MediaStream};
    use crate::win_com::mf::MF_SOURCE_READERF_ENDOFSTREAM;
    use std::sync::Arc;

    fn fixture_path(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rune/tests/fixtures")
            .join(name)
    }

    fn assert_reads_pcm_and_seeks(opened: &mut Opened, name: &str) {
        let audio = opened.audio.expect("audio stream index");
        let mut saw_sample = false;
        for _ in 0..16 {
            let read = mf::read(&mut opened.reader, audio).expect("read decoded PCM sample");
            if read.sample.is_some() {
                saw_sample = true;
                break;
            }
            if read.flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                break;
            }
        }
        assert!(saw_sample, "{name}: expected at least one decoded PCM sample");
        mf::seek(&mut opened.reader, 0.25).unwrap_or_else(|e| panic!("{name}: seek failed: {e}"));
    }

    #[test]
    fn strip_verbatim_disk_normalizes_short_drive_paths_only() {
        assert_eq!(
            strip_verbatim_disk(Path::new(r"\\?\C:\Temp\rune-audio-1-0123456789abcdef\a.wav")),
            Path::new(r"C:\Temp\rune-audio-1-0123456789abcdef\a.wav")
        );
        assert_eq!(
            strip_verbatim_disk(Path::new(r"C:\Temp\a.wav")),
            Path::new(r"C:\Temp\a.wav")
        );
        assert_eq!(
            strip_verbatim_disk(Path::new(r"\\?\UNC\server\share\a.wav")),
            Path::new(r"\\?\UNC\server\share\a.wav")
        );
        let long = format!(r"\\?\C:\{}.wav", "a".repeat(260));
        assert_eq!(strip_verbatim_disk(Path::new(&long)), Path::new(&long));
    }

    #[test]
    fn open_decoded_wav_reads_seeks_and_removes_temp_file_on_drop() {
        let _com = ComGuard::init_mta().expect("MTA COM");
        let lib = mf::library().expect("Media Foundation library");
        for (name, rate, channels) in [
            ("sine-vorbis.ogg", 22_050, 2),
            ("sine-opus.ogg", 48_000, 1),
            ("sine-opus.webm", 48_000, 1),
        ] {
            let bytes = std::fs::read(fixture_path(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            let mut opened =
                open_decoded_wav(lib, bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(opened.has_sound, "{name}");
            assert_eq!(opened.sound, Some(Sound { channels, rate }), "{name}");
            assert!((opened.duration - 0.5).abs() < 0.03, "{name}: duration {}", opened.duration);
            let wav_path = opened.reader.decoded_path().expect("temp wav path").to_owned();
            let wav_dir = wav_path.parent().expect("temp wav dir").to_owned();
            assert!(wav_path.exists(), "{name}: temp wav exists while open");
            assert_reads_pcm_and_seeks(&mut opened, name);
            drop(opened);
            assert!(!wav_path.exists(), "{name}: temp wav removed after reader shutdown");
            assert!(!wav_dir.exists(), "{name}: private temp dir removed after reader shutdown");
        }
    }

    #[test]
    fn open_audio_opens_ogg_and_webm_files_and_streams() {
        let _com = ComGuard::init_mta().expect("MTA COM");
        let lib = mf::library().expect("Media Foundation library");
        for (name, mime, ext) in [
            ("sine-vorbis.ogg", "audio/ogg", "ogg"),
            ("sine-opus.ogg", "audio/ogg", "ogg"),
            ("sine-opus.webm", "audio/webm", "webm"),
        ] {
            let path = fixture_path(name);
            let file_target = Target::from_source(&MediaSource::File(path.clone()))
                .unwrap_or_else(|e| panic!("{name} target: {e}"));
            let mut from_file =
                open_audio(lib, &file_target).unwrap_or_else(|e| panic!("{name} file: {e}"));
            assert!(from_file.has_sound, "{name} file");
            assert!((from_file.duration - 0.5).abs() < 0.05, "{name} file: {}", from_file.duration);
            assert_reads_pcm_and_seeks(&mut from_file, name);

            let bytes: Arc<[u8]> = Arc::from(std::fs::read(&path).unwrap().into_boxed_slice());
            let stream_target =
                Target::from_source(&MediaSource::Stream(MediaStream::from_bytes(bytes, mime, ext)))
                    .unwrap_or_else(|e| panic!("{name} stream target: {e}"));
            let mut from_stream =
                open_audio(lib, &stream_target).unwrap_or_else(|e| panic!("{name} stream: {e}"));
            assert!(from_stream.has_sound, "{name} stream");
            assert!(
                (from_stream.duration - 0.5).abs() < 0.05,
                "{name} stream: {}",
                from_stream.duration
            );
            assert_reads_pcm_and_seeks(&mut from_stream, name);
        }
    }

    #[test]
    fn open_audio_sniffs_misnamed_ogg_and_reports_corrupt_ogg_error() {
        let _com = ComGuard::init_mta().expect("MTA COM");
        let lib = mf::library().expect("Media Foundation library");

        let opus: Arc<[u8]> =
            Arc::from(std::fs::read(fixture_path("sine-opus.ogg")).unwrap().into_boxed_slice());
        let misnamed = Target::Stream {
            stream: MediaStream::from_bytes(opus, "audio/mpeg", "mp3"),
            ext: "mp3".into(),
        };
        let opened = open_audio(lib, &misnamed).expect("sniff Ogg bytes behind .mp3 extension");
        assert!(opened.has_sound);
        assert!((opened.duration - 0.5).abs() < 0.03, "duration {}", opened.duration);

        let corrupt = Target::Stream {
            stream: MediaStream::from_bytes(
                Arc::from(&b"OggS but not really"[..]),
                "audio/ogg",
                "ogg",
            ),
            ext: "ogg".into(),
        };
        let err = match open_audio(lib, &corrupt) {
            Ok(_) => panic!("expected corrupt Ogg to fail"),
            Err(err) => err,
        };
        assert!(err.contains("can't decode this audio"), "unexpected error: {err}");
    }
}
