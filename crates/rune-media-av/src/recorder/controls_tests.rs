#[cfg(not(target_arch = "wasm32"))]
use super::container::{
    AudioSink, OPUS_DEFAULT_PRE_SKIP, OPUS_SAMPLE_RATE, WavFileWriter, WebmFileWriter,
};
use super::control::{Control, Effect, Event, FakeOutput, FakeSession, Phase, Source, StoppedDevice};
#[cfg(not(target_arch = "wasm32"))]
use super::fake;
use super::format::max_frames_for;
#[cfg(not(target_arch = "wasm32"))]
use super::pcm;
use super::web::classify_get_user_media_recorder_error;
use super::{
    FakeMicrophone, MicPermission, RecordFormat, Recorder, RecorderConfig, RecorderError,
    RecorderState,
};
use crate::audio::AudioInputError;
#[cfg(not(target_arch = "wasm32"))]
use crate::audio::{AudioInputConfig, AudioInputStream};
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
struct Scratch(PathBuf);

#[cfg(not(target_arch = "wasm32"))]
impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rune-recorder-ctrl-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn join(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct HeadlessClock(f64);

#[cfg(not(target_arch = "wasm32"))]
impl HeadlessClock {
    fn new() -> Self {
        crate::recorder::headless_reset();
        crate::video::headless_reset();
        Self(0.0)
    }

    fn frame(&mut self, dt: f64) {
        self.0 += dt;
        crate::video::headless_frame(self.0);
        crate::recorder::headless_frame(self.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn wait_drained(stream: &AudioInputStream) {
    for _ in 0..200 {
        if stream.available_samples() == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn wait_stopped(rec: &Recorder) {
    for _ in 0..400 {
        if rec.state() == RecorderState::Stopped {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "recorder did not reach Stopped; state={:?}, error={:?}",
        rec.state(),
        rec.error()
    );
}

fn dummy_fake_source() -> Source {
    Source::Fake(FakeSession::new(
        FakeMicrophone::silence().open().unwrap(),
        FakeOutput::Memory,
        None,
        None,
    ))
}

#[test]
fn config_production_control_defaults_builders_and_frame_limits() {
    let default = RecorderConfig::default();
    assert!(!default.require_device);
    assert!(!default.private_file);
    assert_eq!(default.max_duration, None);

    let cfg = RecorderConfig::new(RecordFormat::Wav)
        .require_device(true)
        .private_file(true)
        .max_duration(Duration::from_secs(60));
    assert!(cfg.require_device);
    assert!(cfg.private_file);
    assert_eq!(cfg.max_duration, Some(Duration::from_secs(60)));
    assert!(cfg.validate().is_ok());

    // Zero duration is rejected by `validate()`.
    assert!(
        RecorderConfig::default()
            .max_duration(Duration::ZERO)
            .validate()
            .is_err()
    );
    assert!(
        Recorder::to_memory_with_config(RecorderConfig::default().max_duration(Duration::ZERO))
            .is_err()
    );

    let rec = Recorder::to_memory_with_config(cfg.clone()).unwrap();
    assert_eq!(rec.config(), cfg);
    assert!(rec.path().as_os_str().is_empty());

    let chained = Recorder::to_file("voice.wav")
        .require_device(true)
        .private_file(true)
        .max_duration(Duration::from_millis(250));
    assert!(chained.config().require_device);
    assert!(chained.config().private_file);
    assert_eq!(
        chained.config().max_duration,
        Some(Duration::from_millis(250))
    );

    // Exact integer frame caps without floating-point drift.
    assert_eq!(max_frames_for(Duration::ZERO, 48_000), 0);
    assert_eq!(max_frames_for(Duration::from_secs(1), 0), 0);
    assert_eq!(max_frames_for(Duration::from_millis(100), 44_100), 4_410);
    assert_eq!(max_frames_for(Duration::from_millis(100), 48_000), 4_800);
    assert_eq!(max_frames_for(Duration::from_secs(60), 48_000), 2_880_000);
    assert_eq!(max_frames_for(Duration::from_micros(62_500), 16_000), 1_000);
    assert_eq!(max_frames_for(Duration::from_nanos(1), 48_000), 0);
    assert_eq!(max_frames_for(Duration::MAX, 48_000), u64::MAX);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pcm_max_duration_truncates_partial_stereo_buffer_and_auto_stops_in_memory() {
    let rec = Recorder::to_memory().sample_rate(16_000).channels(2);
    let attempt = {
        let mut c = rec.shared.ctl.lock().unwrap();
        let attempt = c.seq.next();
        c.phase = Phase::Recording {
            attempt,
            source: dummy_fake_source(),
            anchor: None,
        };
        attempt
    };
    let (stream, feeder) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 2)).unwrap();
    let stream_obs = stream.clone();
    let sink = WavFileWriter::create_memory(16_000, 2);
    let session = pcm::start_with(
        &rec.shared,
        attempt,
        None,
        Some(Duration::from_millis(100)), // exact 1_600 stereo frames = 3_200 samples
        move || {
            let sink: Box<dyn AudioSink> = Box::new(sink);
            Ok((stream, sink))
        },
    )
    .unwrap();

    // First 1_000 stereo frames: [0.25, -0.25].
    let mut first = Vec::with_capacity(2_000);
    for _ in 0..1_000 {
        first.extend_from_slice(&[0.25, -0.25]);
    }
    feeder.push_samples(&first);
    wait_drained(&stream_obs);

    // Next 1_200 stereo frames straddle the 1_600-frame cap: 600 valid + 600 sentinel.
    let mut second = Vec::with_capacity(2_400);
    for _ in 0..600 {
        second.extend_from_slice(&[0.5, 0.5]);
    }
    for _ in 0..600 {
        second.extend_from_slice(&[-1.0, -1.0]);
    }
    feeder.push_samples(&second);

    wait_stopped(&rec);
    assert_eq!(rec.error(), None);
    let recording = rec
        .recording()
        .expect("auto-stopped recording must be stored");
    assert!(recording.path.as_os_str().is_empty());
    assert!(
        (recording.duration - 0.1).abs() < 1e-12,
        "got {}",
        recording.duration
    );
    assert!((rec.elapsed() - 0.1).abs() < 1e-12, "got {}", rec.elapsed());

    let bytes = recording
        .bytes
        .expect("in-memory recording must return encoded WAV bytes");
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2);
    assert_eq!(
        u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
        16_000
    );
    assert_eq!(
        u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
        1_600 * 4
    );
    assert_eq!(bytes.len(), 44 + 1_600 * 4);

    // Final kept stereo frame (index 1_599) must match +0.5 on both channels, not -1.0 sentinel.
    let last_offset = 44 + 1_599 * 4;
    let last_l = i16::from_le_bytes([bytes[last_offset], bytes[last_offset + 1]]);
    let last_r = i16::from_le_bytes([bytes[last_offset + 2], bytes[last_offset + 3]]);
    assert!(
        last_l > 15_000 && last_r > 15_000,
        "last frame was ({last_l}, {last_r})"
    );

    let (rate, mono) = fake::parse_wav(&bytes).unwrap();
    assert_eq!((rate, mono.len()), (16_000, 1_600));
    assert!(
        mono.iter().all(|&s| s > -0.1),
        "sentinel samples leaked past max_duration"
    );
    drop(session);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pcm_max_duration_excludes_paused_samples_and_handles_zero_frame_cap() {
    let rec = Recorder::to_memory().sample_rate(16_000).channels(1);
    let attempt = {
        let mut c = rec.shared.ctl.lock().unwrap();
        let attempt = c.seq.next();
        c.phase = Phase::Recording {
            attempt,
            source: dummy_fake_source(),
            anchor: None,
        };
        attempt
    };
    let (stream, feeder) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 1)).unwrap();
    let stream_obs = stream.clone();
    let sink = WavFileWriter::create_memory(16_000, 1);
    let session = pcm::start_with(
        &rec.shared,
        attempt,
        None,
        Some(Duration::from_millis(50)), // 800 mono frames
        move || {
            let sink: Box<dyn AudioSink> = Box::new(sink);
            Ok((stream, sink))
        },
    )
    .unwrap();

    feeder.push_samples(&[0.25; 400]);
    wait_drained(&stream_obs);
    pcm::pause(&session);
    pcm::sync(&session);
    feeder.push_samples(&[-0.75; 1_000]);
    wait_drained(&stream_obs);
    assert_eq!(
        rec.state(),
        RecorderState::Recording,
        "paused samples must not trigger cap"
    );
    pcm::resume(&session);
    pcm::sync(&session);
    feeder.push_samples(&[0.5; 600]);

    wait_stopped(&rec);
    let bytes = rec.recording().unwrap().bytes.unwrap();
    let (rate, samples) = fake::parse_wav(&bytes).unwrap();
    assert_eq!((rate, samples.len()), (16_000, 800));
    assert!(samples[..400].iter().all(|&s| (s - 0.25).abs() < 1e-2));
    assert!(samples[400..].iter().all(|&s| (s - 0.5).abs() < 1e-2));
    drop(session);

    // Zero-frame cap stops cleanly without panicking and produces a valid empty WAV header.
    let zero = Recorder::to_memory().sample_rate(16_000).channels(1);
    let z_attempt = {
        let mut c = zero.shared.ctl.lock().unwrap();
        let attempt = c.seq.next();
        c.phase = Phase::Recording {
            attempt,
            source: dummy_fake_source(),
            anchor: None,
        };
        attempt
    };
    let (z_stream, _z_feeder) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 1)).unwrap();
    let z_sink = WavFileWriter::create_memory(16_000, 1);
    let z_session = pcm::start_with(
        &zero.shared,
        z_attempt,
        None,
        Some(Duration::from_nanos(1)),
        move || {
            let z_sink: Box<dyn AudioSink> = Box::new(z_sink);
            Ok((z_stream, z_sink))
        },
    )
    .unwrap();
    wait_stopped(&zero);
    let z_rec = zero.recording().unwrap();
    assert_eq!(z_rec.duration, 0.0);
    assert_eq!(z_rec.bytes.unwrap().len(), 44);
    assert_eq!(zero.error(), None);
    drop(z_session);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn to_memory_and_fake_max_duration_write_no_files_and_clamp_exactly() {
    let signal: Vec<f32> = (0..4_000)
        .map(|i| if i < 800 { 0.5 } else { -0.5 })
        .collect();
    let rec = Recorder::to_memory()
        .fake(FakeMicrophone::samples(8_000, signal))
        .max_duration(Duration::from_millis(100)); // 800 frames
    assert!(rec.path().as_os_str().is_empty());

    let mut rt = HeadlessClock::new();
    rec.start();
    assert_eq!(rec.state(), RecorderState::Recording);
    rt.frame(0.25);
    assert_eq!(rec.state(), RecorderState::Stopped);
    assert_eq!(rec.error(), None);
    assert!((rec.elapsed() - 0.1).abs() < 1e-12);

    let finished = rec.recording().unwrap();
    assert!(finished.path.as_os_str().is_empty());
    let bytes = finished.bytes.unwrap();
    let (rate, samples) = fake::parse_wav(&bytes).unwrap();
    assert_eq!((rate, samples.len()), (8_000, 800));
    assert!(samples.iter().all(|&s| (s - 0.5).abs() < 1e-2));

    // In-memory cancel returns cleanly to Idle without panicking on an empty path.
    rec.start();
    rec.cancel();
    assert_eq!(rec.state(), RecorderState::Idle);
    assert_eq!(rec.error(), None);

    // Zero-frame fake cap auto-stops immediately with a 44-byte WAV.
    let instant = Recorder::to_memory()
        .fake(FakeMicrophone::silence())
        .max_duration(Duration::ZERO);
    instant.start();
    assert_eq!(instant.state(), RecorderState::Stopped);
    assert_eq!(instant.recording().unwrap().bytes.unwrap().len(), 44);

    // Unplug before max_duration yields Interrupted with DeviceLost; after yields Stopped.
    let early_unplug = Recorder::to_memory()
        .fake(FakeMicrophone::samples(8_000, vec![0.25; 8_000]).unplug_after(0.05))
        .max_duration(Duration::from_millis(100));
    let mut rt2 = HeadlessClock::new();
    early_unplug.start();
    rt2.frame(0.2);
    assert!(matches!(
        early_unplug.state(),
        RecorderState::Interrupted(_)
    ));
    assert!(matches!(
        early_unplug.error(),
        Some(RecorderError::DeviceLost(_))
    ));
    let partial = early_unplug.stop().unwrap();
    assert_eq!(
        fake::parse_wav(&partial.bytes.unwrap()).unwrap().1.len(),
        400
    );
    assert_eq!(early_unplug.error(), None);

    // In-memory WebM container framing works without touching the filesystem.
    let mut webm =
        WebmFileWriter::create_memory(OPUS_SAMPLE_RATE, 1, OPUS_DEFAULT_PRE_SKIP).unwrap();
    webm.write_packet(0, &[0xFC, 0x11, 0x22]).unwrap();
    let webm_bytes = webm.finalize(20.0).unwrap().unwrap();
    assert_eq!(&webm_bytes[0..4], &[0x1A, 0x45, 0xDF, 0xA3]);
    assert!(webm_bytes.windows(6).any(|w| w == b"A_OPUS"));
    assert!(webm_bytes.windows(8).any(|w| w == 20.0f64.to_be_bytes()));
}

#[cfg(unix)]
#[test]
fn private_file_enforces_0o600_on_unix_without_truncating_or_following_symlinks() {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

    let mode_of =
        |p: &std::path::Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    let entries_in = |d: &std::path::Path| -> Vec<PathBuf> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    };

    // Staged WAV and WebM sibling files are created 0o600 and atomically renamed on finalize.
    let wav_dir = Scratch::new("unix-mode-wav");
    let wav_path = wav_dir.join("private-wav.wav");
    let wav = WavFileWriter::create_with_privacy(&wav_path, 16_000, 1, true).unwrap();
    assert!(!wav_path.exists());
    let staged = entries_in(&wav_dir.0);
    assert_eq!(staged.len(), 1);
    assert_eq!(mode_of(&staged[0]), 0o600);
    wav.finalize().unwrap();
    assert_eq!(mode_of(&wav_path), 0o600);
    assert_eq!(entries_in(&wav_dir.0).len(), 1);

    // Dropping an unfinished private writer removes its staged sibling file.
    let drop_dir = Scratch::new("unix-mode-drop");
    let abandoned =
        WavFileWriter::create_with_privacy(&drop_dir.join("abandoned.wav"), 16_000, 1, true)
            .unwrap();
    drop(abandoned);
    assert!(entries_in(&drop_dir.0).is_empty());

    let webm_dir = Scratch::new("unix-mode-webm");
    let webm_path = webm_dir.join("private-webm.webm");
    let webm = WebmFileWriter::create_with_privacy(
        &webm_path,
        OPUS_SAMPLE_RATE,
        1,
        OPUS_DEFAULT_PRE_SKIP,
        true,
    )
    .unwrap();
    assert!(!webm_path.exists());
    assert!(webm.is_staged());
    let staged = entries_in(&webm_dir.0);
    assert_eq!(staged.len(), 1);
    assert_eq!(mode_of(&staged[0]), 0o600);
    webm.finalize(0.0).unwrap();
    assert_eq!(mode_of(&webm_path), 0o600);
    assert_eq!(entries_in(&webm_dir.0).len(), 1);

    // Pre-existing 0o644 file is replaced with a fresh 0o600 inode; an existing reader FD never
    // observes the new private audio.
    let dir = Scratch::new("unix-mode-replace");
    let existing = dir.join("existing.wav");
    std::fs::write(&existing, b"old").unwrap();
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut old_reader = std::fs::File::open(&existing).unwrap();
    let old_ino = old_reader.metadata().unwrap().ino();

    let mut rt = HeadlessClock::new();
    let rec = Recorder::to_file(&existing)
        .fake(FakeMicrophone::sine(440.0, 0.5))
        .private_file(true);
    rec.start();
    // Atomic replacement is deferred until finalize; only the 0o600 staged sibling is created.
    assert_eq!(mode_of(&existing), 0o644);
    assert_eq!(std::fs::symlink_metadata(&existing).unwrap().ino(), old_ino);
    let staged: Vec<_> = entries_in(&dir.0)
        .into_iter()
        .filter(|p| p != &existing)
        .collect();
    assert_eq!(staged.len(), 1);
    assert_eq!(mode_of(&staged[0]), 0o600);
    rt.frame(0.05);
    rec.stop().unwrap();
    assert_eq!(mode_of(&existing), 0o600);
    assert_ne!(std::fs::symlink_metadata(&existing).unwrap().ino(), old_ino);
    assert_eq!(entries_in(&dir.0), vec![existing.clone()]);
    let mut old_bytes = Vec::new();
    old_reader.read_to_end(&mut old_bytes).unwrap();
    assert_eq!(old_bytes, b"old");

    // Pre-existing symlink is replaced atomically without following or modifying its target.
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"untouched").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
    let link = dir.join("link.wav");
    symlink(&victim, &link).unwrap();
    let link_rec = Recorder::to_file(&link)
        .fake(FakeMicrophone::silence())
        .private_file(true);
    link_rec.start();
    link_rec.stop().unwrap();
    let link_meta = std::fs::symlink_metadata(&link).unwrap();
    assert!(link_meta.file_type().is_file());
    assert!(!link_meta.file_type().is_symlink());
    assert_eq!(link_meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
    assert_eq!(mode_of(&victim), 0o644);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cancelling_private_recording_preserves_existing_destination() {
    let sentinel = b"existing-destination-bytes-9261";
    let entries_in = |d: &std::path::Path| -> Vec<PathBuf> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    };

    // 1. Private fake recording: neither start nor cancel (recording or paused) touches `dest`.
    let fake_dir = Scratch::new("cancel-private-fake");
    let fake_dest = fake_dir.join("keep.wav");
    std::fs::write(&fake_dest, sentinel).unwrap();
    let mut rt = HeadlessClock::new();
    let rec = Recorder::to_file(&fake_dest)
        .fake(FakeMicrophone::sine(440.0, 0.5))
        .private_file(true);
    rec.start();
    assert_eq!(rec.state(), RecorderState::Recording);
    assert_eq!(std::fs::read(&fake_dest).unwrap(), sentinel);
    assert_eq!(entries_in(&fake_dir.0).len(), 2);
    rt.frame(0.05);
    rec.cancel();
    assert_eq!(rec.state(), RecorderState::Idle);
    assert_eq!(std::fs::read(&fake_dest).unwrap(), sentinel);
    assert_eq!(entries_in(&fake_dir.0), vec![fake_dest.clone()]);

    rec.start();
    rt.frame(0.05);
    rec.pause();
    assert_eq!(rec.state(), RecorderState::Paused);
    rec.cancel();
    assert_eq!(rec.state(), RecorderState::Idle);
    assert_eq!(std::fs::read(&fake_dest).unwrap(), sentinel);
    assert_eq!(entries_in(&fake_dir.0), vec![fake_dest]);

    // 2. Private PCM recording: cancel unlinks only the staged sibling file and keeps `dest`.
    let pcm_dir = Scratch::new("cancel-private-pcm");
    let pcm_dest = pcm_dir.join("keep-pcm.wav");
    std::fs::write(&pcm_dest, sentinel).unwrap();
    let pcm_rec = Recorder::to_file(&pcm_dest);
    let attempt = pcm_rec.shared.ctl.lock().unwrap().seq.next();
    let (stream, feeder) =
        AudioInputStream::open_synthetic(AudioInputConfig::new(16_000, 1)).unwrap();
    let stream_obs = stream.clone();
    let sink = WavFileWriter::create_with_privacy(&pcm_dest, 16_000, 1, true).unwrap();
    assert!(sink.is_staged());
    let session = pcm::start_with(
        &pcm_rec.shared,
        attempt,
        Some(pcm_dest.clone()),
        None,
        move || {
            let sink: Box<dyn AudioSink> = Box::new(sink);
            Ok((stream, sink))
        },
    )
    .unwrap();
    feeder.push_samples(&[0.5f32; 800]);
    wait_drained(&stream_obs);
    assert_eq!(std::fs::read(&pcm_dest).unwrap(), sentinel);
    assert_eq!(entries_in(&pcm_dir.0).len(), 2);
    pcm::cancel(session);
    assert_eq!(std::fs::read(&pcm_dest).unwrap(), sentinel);
    assert_eq!(entries_in(&pcm_dir.0), vec![pcm_dest]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn require_device_suppresses_implicit_fake_fallback_and_surfaces_typed_error() {
    let dir = Scratch::new("require-device");
    FakeMicrophone::sine(440.0, 0.5).install();

    let default_rec = Recorder::to_file(dir.join("default.wav"));
    assert!(default_rec.shared.fake_mic().is_some());

    let strict_path = dir.join("strict-missing.wav");
    let strict_cfg = RecorderConfig::new(RecordFormat::Wav)
        .require_device(true)
        .device_id("rune-definitely-missing-device-9261");
    let strict = Recorder::with_config(&strict_path, strict_cfg).unwrap();
    assert!(
        strict.shared.fake_mic().is_none(),
        "require_device must skip installed headless fake"
    );

    // Explicit per-recorder `.fake(...)` still overrides `require_device`.
    let explicit = Recorder::to_memory()
        .require_device(true)
        .fake(FakeMicrophone::silence());
    assert!(explicit.shared.fake_mic().is_some());

    // Avoid firing an interactive macOS TCC prompt when permission is still Undetermined.
    if !cfg!(target_os = "macos") || super::backend::permission() != MicPermission::Undetermined {
        strict.start();
        for _ in 0..400 {
            if strict.state() != RecorderState::Starting {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matches!(strict.state(), RecorderState::Failed(_)),
            "expected Failed without fake fallback, got {:?}",
            strict.state()
        );
        assert!(
            matches!(
                strict.error(),
                Some(
                    RecorderError::DeviceNotFound(_)
                        | RecorderError::Backend(_)
                        | RecorderError::Unsupported(_)
                        | RecorderError::PermissionDenied(_)
                )
            ),
            "unexpected typed error: {:?}",
            strict.error()
        );
        assert!(
            !strict_path.exists(),
            "failed device open must not create an output file"
        );
    }

    FakeMicrophone::uninstall();
}

#[test]
fn typed_recorder_error_accessor_covers_categories_and_concurrent_stop_race() {
    let denied =
        Recorder::to_memory().fake(FakeMicrophone::silence().permission(MicPermission::Denied));
    denied.start();
    assert!(matches!(
        denied.error(),
        Some(RecorderError::PermissionDenied(_))
    ));
    assert_eq!(
        denied.state(),
        RecorderState::Failed(denied.error().unwrap().to_string())
    );
    denied.cancel();
    assert!(matches!(
        denied.error(),
        Some(RecorderError::PermissionDenied(_))
    ));

    #[cfg(not(target_arch = "wasm32"))]
    {
        let dir = Scratch::new("errors");

        let missing_wav = Recorder::to_memory().fake(FakeMicrophone::wav(dir.join("missing.wav")));
        missing_wav.start();
        assert!(matches!(missing_wav.error(), Some(RecorderError::Io(_))));

        let bad_dir = dir.join("no-such-dir");
        let bad_path = Recorder::to_file(bad_dir.join("clip.wav")).fake(FakeMicrophone::silence());
        bad_path.start();
        assert!(matches!(bad_path.error(), Some(RecorderError::Io(_))));
        std::fs::create_dir_all(&bad_dir).unwrap();
        bad_path.start();
        assert_eq!(bad_path.error(), None);
        bad_path.cancel();
    }

    // Mapping from AudioInputError and web DOMException names preserves variant and wording.
    assert!(matches!(
        RecorderError::from_input(AudioInputError::DeviceNotFound("x".into()), Some("usb-1")),
        RecorderError::DeviceNotFound(ref m) if m.contains("usb-1")
    ));
    assert!(matches!(
        RecorderError::from(AudioInputError::PermissionDenied("blocked".into())),
        RecorderError::PermissionDenied(_)
    ));
    assert!(matches!(
        RecorderError::from(AudioInputError::InvalidConfig("bad rate".into())),
        RecorderError::InvalidConfig(_)
    ));
    assert!(matches!(
        RecorderError::from(AudioInputError::Unsupported),
        RecorderError::Unsupported(_)
    ));
    assert!(matches!(
        RecorderError::from(AudioInputError::OpenFailed("busy".into())),
        RecorderError::Backend(_)
    ));
    assert!(matches!(
        classify_get_user_media_recorder_error("NotAllowedError", ""),
        RecorderError::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_get_user_media_recorder_error("NotFoundError", ""),
        RecorderError::DeviceNotFound(_)
    ));
    assert!(matches!(
        classify_get_user_media_recorder_error("NotReadableError", ""),
        RecorderError::Backend(_)
    ));

    // Concurrent `stop()` racing with an automatic `max_duration` completion receives `Ok(rec)`.
    let mut ctl = Control::new(None);
    let stale = ctl.seq.next();
    let attempt = ctl.seq.next();
    ctl.phase = Phase::Recording {
        attempt,
        source: dummy_fake_source(),
        anchor: None,
    };
    let auto_done = StoppedDevice {
        duration: 0.1,
        path: None,
        bytes: Some(vec![1, 2, 3]),
    };
    drop(ctl.step(
        Event::Stopped {
            attempt,
            result: Ok(Box::new(auto_done)),
        },
        None,
    ));
    assert_eq!(ctl.status(), RecorderState::Stopped);

    let late_reply: Vec<_> = ctl
        .step(
            Event::Stopped {
                attempt,
                result: Err(Box::new(RecorderError::Backend(
                    "the recording already ended".into(),
                ))),
            },
            None,
        )
        .into_iter()
        .collect();
    assert!(matches!(
        late_reply.as_slice(),
        [Effect::Reply(Ok(r))] if r.duration == 0.1 && r.bytes.as_deref() == Some(&[1, 2, 3][..])
    ));

    // A stale older attempt's completion produces no effects.
    assert!(
        ctl.step(
            Event::Stopped {
                attempt: stale,
                result: Ok(Box::new(StoppedDevice::from_duration(9.0))),
            },
            None,
        )
        .into_iter()
        .next()
        .is_none()
    );
}
