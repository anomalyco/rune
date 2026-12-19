use super::container::{
    AudioSink, OPUS_DEFAULT_PRE_SKIP, OPUS_SAMPLE_RATE, WavFileWriter, WebmFileWriter, encode_vint,
    encode_vint_fixed_8, f32_to_i16, opus_head, resample_interleaved, wav_header,
};
use super::control::{Control, Event, Phase, StoppedDevice};
use super::fake;
use super::pcm;
use super::web::{
    classify_get_user_media_error, compute_time_domain_rms_peak, map_permission_state,
    select_web_mime_type,
};
use super::{
    DEFAULT_RECORD_CHANNELS, DEFAULT_RECORD_SAMPLE_RATE, MAX_RECORD_CHANNELS,
    MAX_RECORD_SAMPLE_RATE, MIN_RECORD_SAMPLE_RATE, MicPermission, RecordFormat, Recorder,
    RecorderConfig, RecorderState,
};
use crate::audio::{AudioInputConfig, AudioInputError, AudioInputStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rune-recorder-fmt-{}-{name}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn join(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn record_format_extensions_mimes_and_path_inference() {
    assert_eq!(RecordFormat::Aac.extension(), "m4a");
    assert_eq!(RecordFormat::Wav.extension(), "wav");
    assert_eq!(RecordFormat::OpusWebM.extension(), "webm");

    assert_eq!(RecordFormat::Aac.mime_type(), "audio/mp4");
    assert_eq!(RecordFormat::Wav.mime_type(), "audio/wav");
    assert_eq!(RecordFormat::OpusWebM.mime_type(), "audio/webm;codecs=opus");

    assert_eq!(RecordFormat::from_path(Path::new("clip.wav")), RecordFormat::Wav);
    assert_eq!(RecordFormat::from_path(Path::new("clip.WAV")), RecordFormat::Wav);
    assert_eq!(RecordFormat::from_path(Path::new("clip.webm")), RecordFormat::OpusWebM);
    assert_eq!(RecordFormat::from_path(Path::new("clip.WEBA")), RecordFormat::OpusWebM);
    assert_eq!(RecordFormat::from_path(Path::new("clip.m4a")), RecordFormat::Aac);
    assert_eq!(RecordFormat::from_path(Path::new("clip")), RecordFormat::Aac);

    assert_eq!(
        RecordFormat::OpusWebM.with_extension(Path::new("note.wav")),
        PathBuf::from("note.webm")
    );
    assert_eq!(
        RecordFormat::OpusWebM.with_extension(Path::new("note.WEBM")),
        PathBuf::from("note.WEBM")
    );
    assert_eq!(
        RecordFormat::OpusWebM.with_extension(Path::new("note.weba")),
        PathBuf::from("note.weba")
    );

    let rec = Recorder::to_file("voice.webm");
    assert_eq!(rec.config().format, RecordFormat::OpusWebM);
    assert_eq!(rec.path(), PathBuf::from("voice.webm"));
}

#[test]
fn recorder_config_validation_rejects_out_of_range_and_accepts_valid() {
    let default = RecorderConfig::default();
    assert_eq!(default.format, RecordFormat::Aac);
    assert_eq!(default.sample_rate, DEFAULT_RECORD_SAMPLE_RATE);
    assert_eq!(default.channels, DEFAULT_RECORD_CHANNELS);
    assert_eq!(default.device_id, None);
    assert!(default.validate().is_ok());

    let valid = RecorderConfig::new(RecordFormat::OpusWebM)
        .sample_rate(48_000)
        .channels(2)
        .device_id("  usb-mic-01\0  ");
    assert_eq!(valid.device_id.as_deref(), Some("usb-mic-01"));
    assert!(valid.validate().is_ok());

    let min_ok = RecorderConfig::new(RecordFormat::Wav)
        .sample_rate(MIN_RECORD_SAMPLE_RATE)
        .channels(1);
    assert!(min_ok.validate().is_ok());

    let max_ok = RecorderConfig::new(RecordFormat::Wav)
        .sample_rate(MAX_RECORD_SAMPLE_RATE)
        .channels(MAX_RECORD_CHANNELS);
    assert!(max_ok.validate().is_ok());

    assert!(RecorderConfig::default().sample_rate(0).validate().is_err());
    assert!(
        RecorderConfig::default()
            .sample_rate(MIN_RECORD_SAMPLE_RATE - 1)
            .validate()
            .is_err()
    );
    assert!(
        RecorderConfig::default()
            .sample_rate(MAX_RECORD_SAMPLE_RATE + 1)
            .validate()
            .is_err()
    );
    assert!(RecorderConfig::default().channels(0).validate().is_err());
    assert!(
        RecorderConfig::default()
            .channels(MAX_RECORD_CHANNELS + 1)
            .validate()
            .is_err()
    );

    let nul_id = RecorderConfig {
        device_id: Some("bad\0id".into()),
        ..RecorderConfig::default()
    };
    assert!(nul_id.validate().is_err());

    let blank_id = RecorderConfig {
        device_id: Some("   ".into()),
        ..RecorderConfig::default()
    };
    assert!(blank_id.validate().is_err());

    // Builder resets blank device IDs to None.
    assert_eq!(RecorderConfig::default().device_id("   ").device_id, None);

    // Recorder::with_config rejects invalid config and applies valid config.
    assert!(
        Recorder::with_config("note.wav", RecorderConfig::default().channels(0)).is_err()
    );
    let rec = Recorder::with_config("note", valid.clone()).unwrap();
    assert_eq!(rec.config(), valid);
    assert_eq!(rec.path(), PathBuf::from("note.webm"));
}

#[test]
fn wav_header_and_file_writer_round_trip_mono_and_stereo() {
    let stereo_hdr = wav_header(48_000, 2, 16);
    assert_eq!(&stereo_hdr[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes([stereo_hdr[4], stereo_hdr[5], stereo_hdr[6], stereo_hdr[7]]), 52);
    assert_eq!(&stereo_hdr[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([stereo_hdr[22], stereo_hdr[23]]), 2);
    assert_eq!(u32::from_le_bytes([stereo_hdr[24], stereo_hdr[25], stereo_hdr[26], stereo_hdr[27]]), 48_000);
    assert_eq!(u32::from_le_bytes([stereo_hdr[28], stereo_hdr[29], stereo_hdr[30], stereo_hdr[31]]), 48_000 * 4);
    assert_eq!(u16::from_le_bytes([stereo_hdr[32], stereo_hdr[33]]), 4);
    assert_eq!(&stereo_hdr[36..40], b"data");
    assert_eq!(u32::from_le_bytes([stereo_hdr[40], stereo_hdr[41], stereo_hdr[42], stereo_hdr[43]]), 16);

    assert_eq!(f32_to_i16(f32::NAN), 0);
    assert_eq!(f32_to_i16(2.0), 32_767);
    assert_eq!(f32_to_i16(-2.0), -32_767);

    let dir = ScratchDir::new("wav-writer");
    let path = dir.join("stereo.wav");
    let mut writer = Box::new(WavFileWriter::create(&path, 44_100, 2).unwrap());
    writer.write_pcm(&[0.5, -0.5, 1.0, 0.0, -0.5, -0.5]).unwrap();
    writer.finish().unwrap();

    let (rate, mono_mix) = fake::read_wav(&path).unwrap();
    assert_eq!(rate, 44_100);
    assert_eq!(mono_mix.len(), 3);
    assert!((mono_mix[0] - 0.0).abs() < 1e-3);
    assert!((mono_mix[1] - 0.5).abs() < 1e-3);
    assert!((mono_mix[2] + 0.5).abs() < 1e-3);
}

#[test]
fn opus_head_vint_and_webm_container_framing_match_specification() {
    let head = opus_head(2, 48_000, OPUS_DEFAULT_PRE_SKIP);
    assert_eq!(&head[0..8], b"OpusHead");
    assert_eq!(head[8], 1);
    assert_eq!(head[9], 2);
    assert_eq!(u16::from_le_bytes([head[10], head[11]]), OPUS_DEFAULT_PRE_SKIP);
    assert_eq!(u32::from_le_bytes([head[12], head[13], head[14], head[15]]), 48_000);
    assert_eq!(i16::from_le_bytes([head[16], head[17]]), 0);
    assert_eq!(head[18], 0);

    // EBML VINT boundary checks (all-ones data bits are reserved for unknown size).
    assert_eq!(encode_vint(0), [0x80]);
    assert_eq!(encode_vint(126), [0xFE]);
    assert_eq!(encode_vint(127), [0x40, 0x7F]);
    assert_eq!(encode_vint(16_382), [0x7F, 0xFE]);
    assert_eq!(encode_vint(16_383), [0x20, 0x3F, 0xFF]);
    assert_eq!(encode_vint_fixed_8(256), [0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00]);

    let dir = ScratchDir::new("webm-writer");
    let path = dir.join("voice.webm");
    let mut webm = WebmFileWriter::create(&path, OPUS_SAMPLE_RATE, 1, OPUS_DEFAULT_PRE_SKIP).unwrap();
    // Write packets across two 5-second clusters to verify cluster splitting and patching.
    webm.write_packet(0, &[0xFC, 0xFF, 0xFE]).unwrap();
    webm.write_packet(20, &[0xFC, 0xAA, 0xBB, 0xCC]).unwrap();
    webm.write_packet(5_020, &[0xFC, 0x11, 0x22]).unwrap();
    webm.finalize(5_040.0).unwrap();

    let bytes = std::fs::read(&path).unwrap();
    // EBML magic
    assert_eq!(&bytes[0..4], &[0x1A, 0x45, 0xDF, 0xA3]);
    // DocType "webm"
    assert!(bytes.windows(4).any(|w| w == b"webm"));
    // Segment ID
    assert!(bytes.windows(4).any(|w| w == [0x18, 0x53, 0x80, 0x67]));
    // CodecID "A_OPUS" and CodecPrivate "OpusHead"
    assert!(bytes.windows(6).any(|w| w == b"A_OPUS"));
    assert!(bytes.windows(8).any(|w| w == b"OpusHead"));
    // Two Cluster elements (at 0 ms and 5020 ms)
    let cluster_count = bytes.windows(4).filter(|w| *w == [0x1F, 0x43, 0xB6, 0x75]).count();
    assert_eq!(cluster_count, 2);
    // Patched duration (5040.0f64 big-endian)
    let dur_bytes = 5_040.0f64.to_be_bytes();
    assert!(bytes.windows(8).any(|w| w == dur_bytes));
    // Patched Segment size must not remain the unknown-size sentinel.
    let seg_pos = bytes.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).unwrap();
    let seg_size_field = &bytes[seg_pos + 4..seg_pos + 12];
    let expected_seg_payload = (bytes.len() - (seg_pos + 12)) as u64;
    assert_eq!(seg_size_field, &encode_vint_fixed_8(expected_seg_payload));
}

#[test]
fn resample_interleaved_preserves_length_ratio_and_channels() {
    let mono_44k: Vec<f32> = (0..441).map(|i| (i as f32 / 441.0).sin()).collect();
    let mono_48k = resample_interleaved(&mono_44k, 1, 44_100, 48_000);
    assert_eq!(mono_48k.len(), 480);

    let stereo = vec![0.25, -0.25, 0.5, -0.5, 0.75, -0.75, 1.0, -1.0];
    assert_eq!(resample_interleaved(&stereo, 2, 48_000, 48_000), stereo);
    assert!(resample_interleaved(&[], 1, 44_100, 48_000).is_empty());
}

#[test]
fn web_mime_negotiation_error_classification_and_metering_helpers() {
    // OpusWebM falls back: audio/webm;codecs=opus -> audio/webm -> audio/mp4 -> None.
    assert_eq!(
        select_web_mime_type(RecordFormat::OpusWebM, |m| m == "audio/webm;codecs=opus"),
        Some("audio/webm;codecs=opus")
    );
    assert_eq!(
        select_web_mime_type(RecordFormat::OpusWebM, |m| m == "audio/webm" || m == "audio/mp4"),
        Some("audio/webm")
    );
    assert_eq!(
        select_web_mime_type(RecordFormat::OpusWebM, |m| m == "audio/mp4"),
        Some("audio/mp4")
    );
    assert_eq!(select_web_mime_type(RecordFormat::OpusWebM, |_| false), None);

    assert_eq!(map_permission_state("granted"), MicPermission::Granted);
    assert_eq!(map_permission_state("denied"), MicPermission::Denied);
    assert_eq!(map_permission_state("prompt"), MicPermission::Undetermined);
    assert_eq!(map_permission_state("unknown"), MicPermission::Undetermined);

    assert!(classify_get_user_media_error("NotAllowedError", "").contains("denied"));
    assert!(classify_get_user_media_error("NotFoundError", "no mic").contains("no microphone"));
    assert!(classify_get_user_media_error("NotReadableError", "").contains("in use"));
    assert!(classify_get_user_media_error("SecurityError", "").contains("HTTPS"));

    let (peak, ms) = compute_time_domain_rms_peak(&[0.5, -0.5, 0.5, -0.5]);
    assert!((peak - 0.5).abs() < 1e-6);
    assert!((ms - 0.25).abs() < 1e-6);
    assert_eq!(compute_time_domain_rms_peak(&[]), (0.0, 0.0));
}

#[test]
fn pcm_input_error_mapping_and_recorder_thread_drop_safety() {
    assert!(pcm::map_input_error(AudioInputError::DeviceNotFound("no default audio input device".into()), None).contains("no microphone"));
    assert!(pcm::map_input_error(AudioInputError::DeviceNotFound("missing".into()), Some("usb-1")).contains("usb-1"));
    assert!(pcm::map_input_error(AudioInputError::PermissionDenied("blocked".into()), None).contains("denied"));
    assert!(pcm::map_input_error(AudioInputError::Unsupported, None).contains("supported"));

    // Dropping a PCM session on the recorder thread itself disconnects immediately without deadlocking.
    let (session, commands) = pcm::idle_session();
    let handle = std::thread::spawn(move || {
        pcm::mark_recorder_thread();
        pcm::finish(session);
    });
    match commands.recv_timeout(Duration::from_secs(5)) {
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
        Ok(_) => panic!("finish on the recorder thread must not send a stop command to itself"),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("finish on the recorder thread hung instead of disconnecting its session");
        }
    }
    handle.join().unwrap();
}

fn wait_drained(stream: &AudioInputStream) {
    for _ in 0..100 {
        if stream.available_samples() == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn pcm_driver_records_pauses_resumes_stops_cancels_and_handles_device_loss() {
    let dir = ScratchDir::new("pcm-driver");

    // 1. Start -> push samples -> pause (ignored samples) -> resume -> stop -> valid WAV.
    let wav_path = dir.join("captured.wav");
    let rec = Recorder::to_file(&wav_path);
    let attempt = rec.shared.ctl.lock().unwrap().seq.next();
    let (stream, feeder) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 1)).unwrap();
    let stream_obs = stream.clone();
    let sink = WavFileWriter::create(&wav_path, 16_000, 1).unwrap();
    let session = pcm::start_with(&rec.shared, attempt, Some(wav_path.clone()), None, move || {
        let sink: Box<dyn AudioSink> = Box::new(sink);
        Ok((stream, sink))
    })
    .unwrap();

    // Feed 1600 samples (0.1 s at 16 kHz) and wait for the recorder thread to drain them.
    feeder.push_samples(&[0.5f32; 1_600]);
    wait_drained(&stream_obs);
    pcm::pause(&session);
    pcm::sync(&session);
    // Samples pushed while paused must be discarded before resume.
    feeder.push_samples(&[0.25f32; 1_600]);
    wait_drained(&stream_obs);
    pcm::resume(&session);
    pcm::sync(&session);
    feeder.push_samples(&[-0.5f32; 800]);
    wait_drained(&stream_obs);

    let stopped = pcm::stop(session).unwrap();
    assert_eq!(stopped.path, None);
    assert!((stopped.duration - 0.15).abs() < 1e-6, "got {}", stopped.duration);
    let (rate, samples) = fake::read_wav(&wav_path).unwrap();
    assert_eq!((rate, samples.len()), (16_000, 2_400));

    // 2. Cancel removes the in-progress file cleanly.
    let cancel_path = dir.join("cancelled.wav");
    let rec2 = Recorder::to_file(&cancel_path);
    let attempt2 = rec2.shared.ctl.lock().unwrap().seq.next();
    let (stream2, _feeder2) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 1)).unwrap();
    let sink2 = WavFileWriter::create(&cancel_path, 16_000, 1).unwrap();
    let session2 = pcm::start_with(&rec2.shared, attempt2, Some(cancel_path.clone()), None, move || {
        let sink2: Box<dyn AudioSink> = Box::new(sink2);
        Ok((stream2, sink2))
    })
    .unwrap();
    assert!(cancel_path.exists());
    pcm::cancel(session2);
    assert!(!cancel_path.exists());

    // 3. Dropping the session keeps and finalizes the recorded WAV file.
    let drop_path = dir.join("dropped.wav");
    let rec3 = Recorder::to_file(&drop_path);
    let attempt3 = rec3.shared.ctl.lock().unwrap().seq.next();
    let (stream3, feeder3) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 1)).unwrap();
    let stream3_obs = stream3.clone();
    let sink3 = WavFileWriter::create(&drop_path, 16_000, 1).unwrap();
    let session3 = pcm::start_with(&rec3.shared, attempt3, Some(drop_path.clone()), None, move || {
        let sink3: Box<dyn AudioSink> = Box::new(sink3);
        Ok((stream3, sink3))
    })
    .unwrap();
    feeder3.push_samples(&[0.25f32; 800]);
    wait_drained(&stream3_obs);
    pcm::finish(session3);
    let (rate3, samples3) = fake::read_wav(&drop_path).unwrap();
    assert_eq!((rate3, samples3.len()), (16_000, 800));

    // 4. Device loss finalizes what was captured and reports `Interrupted`.
    let lost_path = dir.join("lost.wav");
    let rec4 = Recorder::to_file(&lost_path);
    let attempt4 = {
        let mut c = rec4.shared.ctl.lock().unwrap();
        let a = c.seq.next();
        c.path = Some(lost_path.clone());
        a
    };
    let (stream4, feeder4) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 1)).unwrap();
    let stream4_obs = stream4.clone();
    let sink4 = WavFileWriter::create(&lost_path, 16_000, 1).unwrap();
    let session4 = pcm::start_with(&rec4.shared, attempt4, Some(lost_path.clone()), None, move || {
        let sink4: Box<dyn AudioSink> = Box::new(sink4);
        Ok((stream4, sink4))
    })
    .unwrap();
    {
        let mut c = rec4.shared.ctl.lock().unwrap();
        c.phase = Phase::Recording {
            attempt: attempt4,
            source: super::control::Source::Fake(super::control::FakeSession::new(
                super::FakeMicrophone::silence().open().unwrap(),
                super::control::FakeOutput::Direct(lost_path.clone()),
                None,
                None,
            )),
            anchor: None,
        };
    }
    feeder4.push_samples(&[0.5f32; 1_600]);
    wait_drained(&stream4_obs);
    feeder4.disconnect("USB mic unplugged");
    for _ in 0..100 {
        if matches!(rec4.state(), RecorderState::Interrupted(_)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(rec4.state(), RecorderState::Interrupted(ref msg) if msg.contains("USB mic unplugged")),
        "expected Interrupted, got {:?}",
        rec4.state()
    );
    drop(session4);
    let (rate4, samples4) = fake::read_wav(&lost_path).unwrap();
    assert_eq!((rate4, samples4.len()), (16_000, 1_600));
}

#[test]
fn control_state_machine_rejects_stop_when_idle_and_double_start() {
    let mut c = Control::new(Some(PathBuf::from("voice.webm")));
    assert_eq!(c.status(), RecorderState::Idle);
    let err_effects: Vec<_> = c.step(Event::Stop, Some(0.0)).into_iter().collect();
    assert!(matches!(err_effects.as_slice(), [super::control::Effect::Reply(Err(_))]));
    assert_eq!(c.status(), RecorderState::Idle);

    let start_effects: Vec<_> = c
        .step(Event::Start { path: Some(PathBuf::from("voice.webm")), virtual_clock: false }, Some(0.0))
        .into_iter()
        .collect();
    assert_eq!(start_effects.len(), 2);
    assert_eq!(c.status(), RecorderState::Starting);

    // Double start while active is a no-op.
    assert!(
        c.step(Event::Start { path: Some(PathBuf::from("other.wav")), virtual_clock: false }, Some(0.5))
            .into_iter()
            .next()
            .is_none()
    );
    assert_eq!(c.path, Some(PathBuf::from("voice.webm")));

    // Cleanly stopping during Asking abandons start back to Idle.
    let early: Vec<_> = c.step(Event::Stop, Some(0.6)).into_iter().collect();
    assert!(matches!(early.as_slice(), [super::control::Effect::Reply(Err(_))]));
    assert_eq!(c.status(), RecorderState::Idle);

    // `Recorder::supported()` reflects the active platform backend.
    let expected_supported = cfg!(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
    ));
    assert_eq!(Recorder::supported(), expected_supported);

    // Ensure StoppedDevice helper stays clean.
    assert_eq!(StoppedDevice::from_duration(2.5), StoppedDevice { duration: 2.5, path: None, bytes: None });
}