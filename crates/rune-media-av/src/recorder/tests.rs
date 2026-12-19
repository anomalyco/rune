use super::control::Phase;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// A temporary directory, removed on drop.
struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rune-recorder-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Drives this thread's virtual clock like a headless `Runtime`.
struct HeadlessClock(f64);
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

fn runtime() -> HeadlessClock {
    HeadlessClock::new()
}

#[track_caller]
fn near(got: f64, want: f64, tolerance: f64) {
    assert!((got - want).abs() <= tolerance, "got {got}, want {want}");
}

#[test]
fn a_recording_starts_pauses_resumes_and_stops() {
    FakeMicrophone::silence().install();
    let dir = Scratch::new("states");
    let rec = Recorder::to_file(dir.join("note.wav"));
    let mut rt = runtime();
    assert_eq!(rec.state(), RecorderState::Idle);
    assert_eq!(rec.stop(), Err("not recording".into()));
    rec.start();
    assert_eq!(rec.state(), RecorderState::Recording);
    assert!(rec.is_recording());
    rt.frame(0.25);
    near(rec.elapsed(), 0.25, 1e-9);
    rec.pause();
    assert_eq!(rec.state(), RecorderState::Paused);
    rt.frame(0.5);
    near(rec.elapsed(), 0.25, 1e-9);
    rec.resume();
    rec.start(); // Already recording: nothing happens.
    rt.frame(0.1);
    near(rec.elapsed(), 0.35, 1e-9);
    let note = rec.stop().unwrap();
    assert_eq!(note.path, dir.join("note.wav"));
    near(note.duration, 0.35, 1e-9);
    assert_eq!(rec.state(), RecorderState::Stopped);
    rt.frame(0.2);
    near(rec.elapsed(), 0.35, 1e-9);
    assert_eq!(rec.stop(), Err("not recording".into()));
    rec.start();
    assert_eq!(rec.elapsed(), 0.0, "a new recording starts from zero");
    rt.frame(0.1);
    near(rec.elapsed(), 0.1, 1e-9);
}

#[test]
fn a_new_runtime_restarts_elapsed_from_its_own_clock() {
    FakeMicrophone::silence().install();
    let dir = Scratch::new("clock");
    let mut old = runtime();
    old.frame(5.0);
    let rec = Recorder::to_file(dir.join("note.wav"));
    rec.start();
    let mut rt = runtime();
    rt.frame(0.1);
    rt.frame(0.1);
    near(rec.elapsed(), 0.2, 1e-9);
}

#[test]
fn a_known_sine_reads_its_known_peak_and_rms() {
    let dir = Scratch::new("sine");
    FakeMicrophone::sine(1000.0, 0.5).install();
    let rec = Recorder::to_file(dir.join("a.wav"));
    let mut rt = runtime();
    assert_eq!(rec.level(), Level::SILENT);
    rec.start();
    rt.frame(1.0);
    let level = rec.level();
    // Peak 0.5 is -6.02 dBFS; a sine's RMS is 3.01 dB below its peak.
    near(level.peak_db() as f64, 20.0 * 0.5f64.log10(), 0.01);
    near(level.rms_db() as f64, 20.0 * (0.5 / 2f64.sqrt()).log10(), 0.01);
    near(level.meter() as f64, (60.0 - 9.0309) / 60.0, 0.001);
    assert_eq!(rec.live_level().get(), level.meter());
    rec.pause();
    assert_eq!(rec.level(), Level::SILENT, "a paused recorder hears nothing");
    assert_eq!(rec.live_level().get(), 0.0);
    rec.stop().unwrap();

    // The same second in 64 frames reads exactly the same: levels don't depend on frame rate.
    let rec = Recorder::to_file(dir.join("b.wav"));
    let mut rt = runtime();
    rec.start();
    for _ in 0..64 {
        rt.frame(1.0 / 64.0);
    }
    assert_eq!(rec.level(), level);

    FakeMicrophone::silence().install();
    let quiet = Recorder::to_file(dir.join("c.wav"));
    quiet.start();
    rt.frame(0.5);
    assert_eq!(quiet.level(), Level::SILENT);
    assert_eq!(quiet.level().meter(), 0.0);
}

#[test]
fn the_meter_rises_fast_and_falls_slowly() {
    let mut m = Meter::default();
    for _ in 0..3 {
        m.push(0.5, 0.125, 0.01);
    }
    let rising = m.level();
    assert!(rising.rms_db() > -12.0, "30 ms in, the RMS is close: {rising:?}");
    for _ in 0..10 {
        m.push(0.0, 0.0, 0.01);
    }
    let falling = m.level();
    assert!(falling.rms_db() > -13.0 && falling.rms_db() < rising.rms_db(), "100 ms of silence: {falling:?}");
    near(falling.peak_db() as f64, -6.0206 - 2.0, 0.01);
    m.push(f64::NAN, f64::INFINITY, 0.01);
    assert!(m.level().rms_db().is_finite(), "bad samples never poison the meter");
}

#[test]
fn stopping_writes_a_wav_of_the_recorded_length() {
    let dir = Scratch::new("length");
    FakeMicrophone::sine(1000.0, 0.5).install();
    let rec = Recorder::to_file(dir.join("note.wav"));
    let mut rt = runtime();
    rec.start();
    rt.frame(1.5);
    let note = rec.stop().unwrap();
    near(note.duration, 1.5, 1e-9);
    let (rate, samples) = fake::read_wav(&note.path).unwrap();
    assert_eq!((rate, samples.len()), (48_000, 72_000));
    near(samples[12] as f64, 0.5, 1.0 / 32_000.0);
    near(samples[36] as f64, -0.5, 1.0 / 32_000.0);
    // Players open it.
    #[cfg(target_os = "macos")]
    {
        let clip = crate::Player::audio(note.path.clone());
        near(clip.duration().expect("the recording opens"), 1.5, 0.01);
    }
}

#[test]
fn an_aac_recorder_on_a_fake_microphone_writes_wav_beside_its_path() {
    let dir = Scratch::new("aac");
    FakeMicrophone::silence().install();
    let rec = Recorder::to_file(dir.join("note.m4a"));
    let mut rt = runtime();
    rec.start();
    rt.frame(0.2);
    let note = rec.stop().unwrap();
    assert_eq!(note.path, dir.join("note.wav"));
    assert!(note.path.exists());
    assert!(!dir.join("note.m4a").exists());
    assert_eq!(rec.path(), dir.join("note.m4a"), "a device would write the m4a");
}

/// The format picks the extension, so AVAudioRecorder (which picks its container by the
/// extension) never gets a mismatch, and a fake never writes RIFF into an `.m4a`.
#[test]
fn the_format_decides_the_file_extension() {
    let dir = Scratch::new("extension");
    FakeMicrophone::silence().install();
    let path = |rec: Recorder| rec.path().strip_prefix(&dir.0).unwrap().to_path_buf();
    assert_eq!(path(Recorder::to_file(dir.join("x.wav")).format(RecordFormat::Aac)), PathBuf::from("x.m4a"));
    assert_eq!(path(Recorder::to_file(dir.join("x.m4a")).format(RecordFormat::Wav)), PathBuf::from("x.wav"));
    assert_eq!(path(Recorder::to_file(dir.join("x"))), PathBuf::from("x.m4a"));
    assert_eq!(path(Recorder::to_file(dir.join("x.mp3"))), PathBuf::from("x.m4a"));
    assert_eq!(path(Recorder::to_file(dir.join("x.MP4"))), PathBuf::from("x.MP4"));
    assert_eq!(path(Recorder::to_file(dir.join("x.WAV"))), PathBuf::from("x.WAV"));

    let wav = Recorder::to_file(dir.join("note.m4a")).format(RecordFormat::Wav);
    wav.start();
    let note = wav.stop().unwrap();
    assert_eq!(note.path, dir.join("note.wav"));
    assert_eq!(&std::fs::read(&note.path).unwrap()[..4], b"RIFF");
    assert!(!dir.join("note.m4a").exists(), "no RIFF bytes behind an .m4a name");
}

/// Dropping the last handle mid-recording keeps what was captured, whether recording or
/// paused; a clone keeps the recording going.
#[test]
fn dropping_the_last_handle_keeps_the_recording() {
    let dir = Scratch::new("drop");
    FakeMicrophone::sine(1000.0, 0.5).install();
    let mut rt = runtime();
    let rec = Recorder::to_file(dir.join("a.wav"));
    rec.start();
    rt.frame(0.25);
    let clone = rec.clone();
    drop(rec);
    rt.frame(0.25);
    assert!(clone.is_recording());
    drop(clone);
    let (_, samples) = fake::read_wav(&dir.join("a.wav")).unwrap();
    assert_eq!(samples.len(), 24_000);

    let rec = Recorder::to_file(dir.join("b.wav"));
    rec.start();
    rt.frame(0.1);
    rec.pause();
    rt.frame(0.5);
    drop(rec);
    assert_eq!(fake::read_wav(&dir.join("b.wav")).unwrap().1.len(), 4_800);

    // A cancelled or stopped recorder leaves nothing more to do.
    let rec = Recorder::to_file(dir.join("c.wav"));
    rec.start();
    rt.frame(0.1);
    rec.cancel();
    drop(rec);
    assert!(!dir.join("c.wav").exists());
}

/// Cancelling a start that hasn't opened anything (still waiting on permission, say) leaves
/// an earlier recording at the same path alone.
#[test]
fn cancelling_a_pending_start_keeps_an_earlier_file() {
    let dir = Scratch::new("pending");
    FakeMicrophone::silence().install();
    let path = dir.join("note.wav");
    let rec = Recorder::to_file(&path);
    let mut rt = runtime();
    rec.start();
    rt.frame(0.2);
    rec.stop().unwrap();
    // A device start waiting on a permission answer: Starting, with no input open.
    {
        let mut c = rec.shared.ctl.lock().unwrap();
        let attempt = c.seq.next();
        c.phase = Phase::Asking { attempt };
    }
    rec.cancel();
    assert_eq!(rec.state(), RecorderState::Idle);
    assert!(path.exists(), "the earlier recording stays");
}

/// 60 frames of 1/60 s sum to just under 1 s; that mustn't drop the last block's level, a
/// sample, or move an unplug to a later frame.
#[test]
fn frame_rate_never_moves_a_sample_level_or_unplug() {
    let dir = Scratch::new("rate");
    FakeMicrophone::default().install();
    let mut rt = runtime();
    let one = Recorder::to_file(dir.join("one.wav"));
    one.start();
    rt.frame(1.0);
    let (level, note) = (one.level(), one.stop().unwrap());

    let mut rt = runtime();
    let sixty = Recorder::to_file(dir.join("sixty.wav"));
    sixty.start();
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(sixty.level(), level);
    let other = sixty.stop().unwrap();
    assert_eq!(other.duration, note.duration);
    assert_eq!(fake::read_wav(&other.path).unwrap().1.len(), 48_000);

    FakeMicrophone::silence().unplug_after(0.3).install();
    let mut rt = runtime();
    let rec = Recorder::to_file(dir.join("unplug.wav"));
    rec.start();
    for _ in 0..18 {
        rt.frame(1.0 / 60.0);
    }
    assert!(matches!(rec.state(), RecorderState::Interrupted(_)), "unplugs on the 18th frame: {:?}", rec.state());
    assert_eq!(rec.stop().unwrap().duration, 0.3);
}

/// Restarting a recorder doesn't follow it more than once a frame.
#[test]
fn a_restarted_recorder_is_followed_once() {
    let dir = Scratch::new("restart");
    FakeMicrophone::silence().install();
    let mut rt = runtime();
    let rec = Recorder::to_file(dir.join("note.wav"));
    for _ in 0..3 {
        rec.start();
        rt.frame(0.1);
        rec.stop().unwrap();
    }
    let followed = HEADLESS.with_borrow(|h| h.iter().filter(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(&rec.shared))).count());
    assert_eq!(followed, 1);
}

#[test]
fn levels_pack_into_one_word() {
    for level in [Level::SILENT, Level::new(-6.0, -9.0), Level::new(0.0, -160.0)] {
        assert_eq!(unpack(pack(level)), level);
    }
}

/// A late failure from an earlier attempt leaves the current attempt's session alone.
#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn a_stale_failure_leaves_the_current_session() {
    let rec = Recorder::to_file(std::env::temp_dir().join("rune-recorder-stale.m4a"));
    let (session, _commands) = macos::idle_session();
    let (stale, attempt) = {
        let mut c = rec.shared.ctl.lock().unwrap();
        let (stale, attempt) = (c.seq.next(), c.seq.next());
        c.phase = Phase::Opening { attempt, session };
        (stale, attempt)
    };
    rec.shared.failed(stale, RecorderError::Backend("late".into()));
    assert!(matches!(rec.shared.ctl.lock().unwrap().phase, Phase::Opening { .. }));
    rec.shared.failed(attempt, RecorderError::Backend("now".into()));
    assert!(matches!(rec.shared.ctl.lock().unwrap().phase, Phase::Failed(_)));
}

/// A second `stop` (or a `cancel`) while the device finishes its file changes nothing: the
/// first `stop` gets the file. It used to mark the recorder `Failed("not recording")`.
#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn a_second_stop_while_the_device_finishes_changes_nothing() {
    let rec = Recorder::to_file(std::env::temp_dir().join("rune-recorder-second-stop.m4a"));
    let (session, commands) = macos::idle_session();
    {
        let mut c = rec.shared.ctl.lock().unwrap();
        let attempt = c.seq.next();
        c.phase = Phase::Recording { attempt, source: super::control::Source::Device(session), anchor: None };
    }
    let first = std::thread::spawn({
        let rec = rec.clone();
        move || rec.stop()
    });
    let Ok(macos::Command::Stop(reply)) = commands.recv() else { panic!("the device was asked to stop") };
    assert_eq!(rec.stop(), Err("not recording".into()));
    rec.cancel();
    assert_eq!(rec.state(), RecorderState::Recording, "still finishing the first stop's file");
    reply.send(Ok(1.5)).unwrap();
    assert_eq!(first.join().unwrap().map(|r| r.duration), Ok(1.5));
    assert_eq!(rec.state(), RecorderState::Stopped);
}

/// Dropping the last handle on the recorder thread itself (the last handle went while it
/// reported) disconnects its session at once instead of sending `Command::Stop` and waiting on
/// itself.
#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn finishing_on_the_recorder_thread_doesnt_wait_on_itself() {
    let (session, commands) = macos::idle_session();
    let handle = std::thread::spawn(move || {
        macos::mark_recorder_thread();
        macos::finish(session);
    });
    match commands.recv_timeout(std::time::Duration::from_secs(30)) {
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
        Ok(_) => panic!("finish on the recorder thread must not send a stop command to itself"),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("finish on the recorder thread hung instead of disconnecting its session");
        }
    }
    handle.join().unwrap();
}

#[test]
fn cancel_deletes_the_file_of_a_recording_in_progress() {
    let dir = Scratch::new("cancel");
    FakeMicrophone::silence().install();
    let path = dir.join("note.wav");
    let rec = Recorder::to_file(&path);
    let mut rt = runtime();
    rec.start();
    assert!(path.exists(), "the file exists from the start");
    rt.frame(0.3);
    rec.cancel();
    assert!(!path.exists());
    assert_eq!(rec.state(), RecorderState::Idle);
    assert!(rec.stop().is_err());

    rec.start();
    rt.frame(0.3);
    rec.pause();
    rec.cancel();
    assert!(!path.exists(), "paused counts as in progress");

    rec.start();
    rt.frame(0.3);
    rec.stop().unwrap();
    rec.cancel();
    assert!(path.exists(), "a stopped recording is the app's");
    assert_eq!(rec.state(), RecorderState::Stopped);
}

#[test]
fn starting_without_permission_fails_clearly() {
    let dir = Scratch::new("permission");
    let path = dir.join("note.wav");
    FakeMicrophone::silence().permission(MicPermission::Denied).install();
    assert_eq!(Recorder::permission(), MicPermission::Denied);
    let rec = Recorder::to_file(&path);
    rec.start();
    let RecorderState::Failed(message) = rec.state() else { panic!("{:?}", rec.state()) };
    assert!(message.contains("denied"), "{message}");
    assert!(!rec.is_recording());
    assert!(!path.exists(), "nothing is written without permission");
    assert_eq!(rec.stop(), Err(message));

    FakeMicrophone::silence().permission(MicPermission::Restricted).install();
    rec.start();
    assert!(matches!(rec.state(), RecorderState::Failed(m) if m.contains("restricted")));

    // Undetermined: starting asks, and the answer sticks.
    FakeMicrophone::silence().permission(MicPermission::Undetermined).answers(MicPermission::Denied).install();
    rec.start();
    assert!(matches!(rec.state(), RecorderState::Failed(m) if m.contains("denied")));
    assert_eq!(Recorder::permission(), MicPermission::Denied);

    FakeMicrophone::silence().permission(MicPermission::Undetermined).install();
    let answer = Arc::new(Mutex::new(None));
    let heard = answer.clone();
    Recorder::request_permission(move |p| *heard.lock().unwrap() = Some(p));
    assert_eq!(*answer.lock().unwrap(), Some(MicPermission::Granted));
    assert_eq!(Recorder::permission(), MicPermission::Granted);
    rec.start();
    assert_eq!(rec.state(), RecorderState::Recording);

    // A recorder's own fake microphone decides for it.
    let own = Recorder::to_file(dir.join("own.wav")).fake(FakeMicrophone::silence().permission(MicPermission::Undetermined).answers(MicPermission::Granted));
    own.start();
    assert_eq!(own.state(), RecorderState::Recording);
}

#[test]
fn an_unplugged_microphone_keeps_what_was_captured() {
    let dir = Scratch::new("unplug");
    FakeMicrophone::sine(440.0, 0.25).unplug_after(0.5).install();
    let rec = Recorder::to_file(dir.join("note.wav"));
    let changes = Arc::new(AtomicUsize::new(0));
    let count = changes.clone();
    rec.set_waker(Arc::new(move || {
        count.fetch_add(1, SeqCst);
    }));
    let mut rt = runtime();
    rec.start();
    rt.frame(0.3);
    assert_eq!(rec.state(), RecorderState::Recording);
    let before = changes.load(SeqCst);
    rt.frame(0.4);
    assert_eq!(changes.load(SeqCst), before + 1, "the frame that unplugs wakes the app");
    assert_eq!(rec.state(), RecorderState::Interrupted("the microphone went away".into()));
    near(rec.elapsed(), 0.5, 1e-9);
    assert_eq!(rec.level(), Level::SILENT);
    let note = rec.stop().unwrap();
    near(note.duration, 0.5, 1e-9);
    assert_eq!(fake::read_wav(&note.path).unwrap().1.len(), 24_000);
    assert_eq!(rec.state(), RecorderState::Stopped);

    rec.start();
    rt.frame(0.6);
    assert!(matches!(rec.state(), RecorderState::Interrupted(_)));
    rec.cancel();
    assert!(!note.path.exists(), "cancel deletes an interrupted recording");
}

#[test]
fn the_waker_hears_state_changes_not_progress() {
    let dir = Scratch::new("waker");
    FakeMicrophone::silence().install();
    let rec = Recorder::to_file(dir.join("note.wav"));
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    rec.set_waker(Arc::new(move || {
        count.fetch_add(1, SeqCst);
    }));
    assert_eq!(calls.load(SeqCst), 0, "nothing happened yet");
    let mut rt = runtime();
    rec.start();
    assert_eq!(calls.load(SeqCst), 1);
    rt.frame(0.1);
    rt.frame(0.1);
    let _ = (rec.elapsed(), rec.level());
    assert_eq!(calls.load(SeqCst), 1, "elapsed time and levels don't wake");
    rec.pause();
    rec.resume();
    rec.stop().unwrap();
    assert_eq!(calls.load(SeqCst), 4);
}

#[test]
fn wav_and_sample_inputs_record_their_samples() {
    let dir = Scratch::new("wav");
    let ramp: Vec<f32> = (0..800).map(|i| i as f32 / 800.0 - 0.5).collect();
    let rec = Recorder::to_file(dir.join("ramp.wav")).fake(FakeMicrophone::samples(8_000, ramp.clone()));
    let mut rt = runtime();
    rec.start();
    rt.frame(0.25); // 2000 samples: the 800-sample ramp loops.
    let ramp_file = rec.stop().unwrap().path;
    let (rate, got) = fake::read_wav(&ramp_file).unwrap();
    assert_eq!((rate, got.len()), (8_000, 2_000));
    for (i, s) in got.iter().enumerate() {
        near(*s as f64, ramp[i % 800] as f64, 1.0 / 32_000.0);
    }

    let again = Recorder::to_file(dir.join("again.wav")).fake(FakeMicrophone::wav(&ramp_file));
    again.start();
    rt.frame(0.125);
    let (_, copy) = fake::read_wav(&again.stop().unwrap().path).unwrap();
    assert_eq!(copy.len(), 1_000);
    for (a, b) in copy.iter().zip(&got) {
        near(*a as f64, *b as f64, 1.0 / 32_000.0);
    }

    let missing = Recorder::to_file(dir.join("x.wav")).fake(FakeMicrophone::wav(dir.join("missing.wav")));
    missing.start();
    assert!(matches!(missing.state(), RecorderState::Failed(m) if m.contains("couldn't read")));
}

#[test]
fn an_unwritable_path_fails_to_start() {
    FakeMicrophone::silence().install();
    let rec = Recorder::to_file(std::env::temp_dir().join("rune-recorder-missing-dir").join("deeper").join("note.wav"));
    rec.start();
    assert!(matches!(rec.state(), RecorderState::Failed(m) if m.contains("couldn't write")), "{:?}", rec.state());
}

#[test]
fn wav_files_parse_formats_and_reject_others() {
    assert!(fake::parse_wav(b"RIFF\0\0\0\0WAVE").is_err());
    assert!(fake::parse_wav(b"not a wav").is_err());
    // Stereo 32-bit float, mixed to mono.
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&3u16.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&22_050u32.to_le_bytes());
    b.extend_from_slice(&(22_050u32 * 8).to_le_bytes());
    b.extend_from_slice(&8u16.to_le_bytes());
    b.extend_from_slice(&32u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&16u32.to_le_bytes());
    for s in [0.5f32, -0.5, 1.0, 0.0] {
        b.extend_from_slice(&s.to_le_bytes());
    }
    assert_eq!(fake::parse_wav(&b).unwrap(), (22_050, vec![0.0, 0.5]));
}

/// The real backend's recorder object builds for both formats without preparing or starting
/// it, so nothing is captured and no permission prompt appears.
#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn the_macos_recorder_builds_without_capturing() {
    let dir = Scratch::new("macos");
    for (name, format) in [("a.m4a", RecordFormat::Aac), ("b.wav", RecordFormat::Wav)] {
        let opts = Options::from_config(RecorderConfig::new(format));
        let recorder = macos::make_recorder(&dir.join(name), &opts).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!recorder.is_recording());
    }
    let opus_opts = Options::from_config(RecorderConfig::new(RecordFormat::OpusWebM));
    assert!(macos::make_recorder(&dir.join("c.webm"), &opus_opts).is_err());
    assert!(macos::preflight().is_ok(), "an unbundled test binary is attributed to its terminal");
    // Reading the status never prompts.
    let _ = macos::permission();
}

#[test]
fn stop_async_and_recording_deliver_finalized_recording() {
    let dir = Scratch::new("stop-async");
    FakeMicrophone::silence().install();
    let rec = Recorder::to_file(dir.join("clip.wav"));
    let mut rt = runtime();
    assert_eq!(rec.recording(), None);
    rec.start();
    rt.frame(0.25);

    let got = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&got);
    rec.stop_async(move |res| {
        *slot.lock().unwrap() = Some(res);
    });
    let delivered = got.lock().unwrap().take().unwrap().unwrap();
    assert_eq!(rec.state(), RecorderState::Stopped);
    assert_eq!(rec.recording(), Some(delivered.clone()));
    assert!(delivered.path.exists());

    rec.start();
    assert_eq!(rec.recording(), None);
    rec.cancel();
}

#[test]
fn async_stopped_completion_populates_recording_and_invokes_pending_callback() {
    let rec = Recorder::to_file(std::env::temp_dir().join("rune-recorder-async-web.webm"));
    let attempt = {
        let mut c = rec.shared.ctl.lock().unwrap();
        let attempt = c.seq.next();
        c.phase = Phase::Stopping { attempt, paused: false };
        attempt
    };
    let got = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&got);
    rec.shared.register_pending_callback_for_test(
        attempt,
        Box::new(move |res| {
            *slot.lock().unwrap() = Some(res);
        }),
    );
    let blob = PathBuf::from("blob:https://example.test/finalized-onstop");
    rec.shared.stopped(
        attempt,
        Ok(super::control::StoppedDevice { duration: 0.42, path: Some(blob.clone()), bytes: None }),
    );
    assert_eq!(rec.state(), RecorderState::Stopped);
    let expected = Recording { path: blob, duration: 0.42, bytes: None };
    assert_eq!(rec.recording(), Some(expected.clone()));
    assert_eq!(got.lock().unwrap().take(), Some(Ok(expected)));
}

#[test]
fn interrupted_with_path_preserves_finalized_blob_url() {
    let rec = Recorder::to_file(std::env::temp_dir().join("rune-recorder-interrupted-web.webm"));
    let attempt = {
        let mut c = rec.shared.ctl.lock().unwrap();
        let attempt = c.seq.next();
        c.phase = Phase::Stopping { attempt, paused: false };
        attempt
    };
    let blob = PathBuf::from("blob:https://example.test/interrupted-onstop");
    rec.shared.interrupted_with_path(
        attempt,
        RecorderError::DeviceLost("the microphone went away".into()),
        0.75,
        Some(blob.clone()),
    );
    assert_eq!(rec.state(), RecorderState::Interrupted("the microphone went away".into()));
    let saved = rec.stop().unwrap();
    assert_eq!(saved, Recording { path: blob, duration: 0.75, bytes: None });
    assert_eq!(rec.recording(), Some(saved));
}

#[test]
fn unplug_after_level_and_meter_guard_non_finite_and_zero_rate() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(FakeMicrophone::silence().unplug_after(bad).unplug, None, "bad={bad:?}");
        assert_eq!(
            FakeMicrophone::silence().unplug_after(1.5).unplug_after(bad).unplug,
            Some(1.5),
            "bad={bad:?}"
        );
    }
    assert_eq!(FakeMicrophone::silence().unplug_after(-2.0).unplug, Some(0.0));

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let l = Level::new(bad, bad);
        assert_eq!(l.peak_db(), meter::FLOOR_DB, "bad={bad:?}");
        assert_eq!(l.rms_db(), meter::FLOOR_DB, "bad={bad:?}");
        assert_eq!(l.meter(), 0.0, "bad={bad:?}");
        assert_eq!(meter::to_meter(bad), 0.0, "bad={bad:?}");
    }
    assert_eq!(meter::to_meter(-60.0), 0.0);
    assert_eq!(meter::to_meter(0.0), 1.0);

    let mut m = Meter::default();
    m.push_samples([1.0, -1.0].into_iter(), 0);
    assert_eq!(m.level(), Level::SILENT);

    m.push(0.5, 0.25, 0.01);
    let before = m.level();
    for bad_dt in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.01] {
        m.push(1.0, 1.0, bad_dt);
        assert_eq!(m.level(), before, "bad_dt={bad_dt:?}");
    }
    m.push_samples([1.0, 1.0].into_iter(), 0);
    assert_eq!(m.level(), before);
}

#[test]
fn raw_level_and_live_raw_level_drop_immediately_with_fake_microphone() {
    let rec = Recorder::to_memory().fake(FakeMicrophone::sine(1000.0, 0.5));
    let live_raw = rec.live_raw_level();
    let mut rt = runtime();
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);

    rec.start();
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);

    // One 10 ms block (480 samples = 10 full 1 kHz cycles at 48 kHz): raw hits steady RMS at once.
    rt.frame(0.01);
    let raw = rec.raw_level();
    near(raw.peak_db() as f64, 20.0 * 0.5f64.log10(), 0.01);
    near(raw.rms_db() as f64, 20.0 * (0.5 / 2f64.sqrt()).log10(), 0.01);
    assert_eq!(live_raw.get(), raw.meter());
    assert!(raw.rms_db() > rec.level().rms_db() + 4.0, "raw={raw:?} smoothed={:?}", rec.level());

    rec.pause();
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);
    rec.resume();
    rt.frame(0.01);
    near(rec.raw_level().rms_db() as f64, 20.0 * (0.5 / 2f64.sqrt()).log10(), 0.01);
    assert_eq!(live_raw.get(), rec.raw_level().meter());
    rec.stop().unwrap();
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);

    // 200 ms at 0 dBFS followed by silence: raw drops to the floor on the next 10 ms block.
    let mut step = vec![1.0f32; 200];
    step.resize(400, 0.0);
    let rec = Recorder::to_memory().fake(FakeMicrophone::samples(1_000, step));
    let live_raw = rec.live_raw_level();
    let mut rt = runtime();
    rec.start();
    rt.frame(0.2);
    assert_eq!(rec.raw_level(), Level::new(0.0, 0.0));
    assert_eq!(live_raw.get(), 1.0);
    rt.frame(0.01);
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);
    assert!(rec.level().rms_db() > -5.0, "smoothed keeps release tail: {:?}", rec.level());
    assert_eq!(rec.live_level().get(), rec.level().meter());
    rec.cancel();

    // Cancel and unplug both clear raw_level and live_raw_level while loud.
    let rec = Recorder::to_memory().fake(FakeMicrophone::sine(1000.0, 0.5).unplug_after(0.05));
    let live_raw = rec.live_raw_level();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    rec.set_waker(Arc::new(move || {
        count.fetch_add(1, SeqCst);
    }));
    let mut rt = runtime();
    rec.start();
    rt.frame(0.02);
    let wakes = calls.load(SeqCst);
    assert!(rec.raw_level().rms_db() > -10.0);
    assert_eq!(calls.load(SeqCst), wakes, "reading raw_level never wakes");
    assert_eq!(live_raw.get(), rec.raw_level().meter());
    rt.frame(0.05);
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);

    let rec = Recorder::to_memory().fake(FakeMicrophone::sine(1000.0, 0.5));
    let live_raw = rec.live_raw_level();
    let mut rt = runtime();
    rec.start();
    rt.frame(0.02);
    assert!(live_raw.get() > 0.0);
    rec.cancel();
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);

    // Empty and non-finite fake sample buffers remain silent and never poison readings.
    for samples in [vec![], vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY]] {
        let rec = Recorder::to_memory().fake(FakeMicrophone::samples(1_000, samples));
        let mut rt = runtime();
        rec.start();
        rt.frame(0.05);
        assert_eq!(rec.raw_level(), Level::SILENT);
        assert_eq!(rec.live_raw_level().get(), 0.0);
        rec.cancel();
    }
}

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux"
))]
#[test]
fn device_metered_publishes_raw_level_and_ignores_stale_attempts() {
    let rec = Recorder::to_memory();
    let live_raw = rec.live_raw_level();
    let (session, commands) = backend::idle_session();
    let (stale, attempt) = {
        let mut c = rec.shared.ctl.lock().unwrap();
        let (stale, attempt) = (c.seq.next(), c.seq.next());
        c.phase = Phase::Recording { attempt, source: control::Source::Device(session), anchor: None };
        (stale, attempt)
    };
    drop(commands);

    let smoothed = Level::new(-3.0, -10.0);
    let raw = Level::new(-6.0, -6.0);
    rec.shared.metered(stale, smoothed, raw);
    assert_eq!(rec.level(), Level::SILENT);
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);

    rec.shared.metered(attempt, smoothed, raw);
    assert_eq!(rec.level(), smoothed);
    assert_eq!(rec.raw_level(), raw);
    assert_eq!(live_raw.get(), raw.meter());

    rec.shared.metered(attempt, smoothed, Level::SILENT);
    assert_eq!(rec.level(), smoothed);
    assert_eq!(rec.raw_level(), Level::SILENT);
    assert_eq!(live_raw.get(), 0.0);

    rec.shared.ctl.lock().unwrap().phase = Phase::Idle;
}
