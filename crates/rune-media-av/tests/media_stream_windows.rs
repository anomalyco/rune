//! Off-screen Media Foundation verification of `MediaSource::Stream`: a WAV synthesized in
//! memory is probed and played straight from its bytes, with no temporary file and accurate
//! duration/state.

mod common;

#[cfg(not(target_os = "windows"))]
fn main() {
    let _ = common::should_run_test("media_stream_windows", false);
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn main() {
    use rune_media_av::video::enable_playback;
    use rune_media_av::{MediaSource, MediaStream, Player, PlayerState, probe_media};
    use std::sync::Arc;
    use std::time::Duration;

    #[link(name = "ole32")]
    unsafe extern "system" {
        /// `CoInitializeEx(NULL, COINIT_MULTITHREADED)`, the apartment Media Foundation wants.
        fn CoInitializeEx(reserved: *const core::ffi::c_void, coinit: u32) -> i32;
    }

    if !common::should_run_test("media_stream_windows", true) {
        return;
    }

    // SAFETY: the first COM initialisation on this process's main thread; Media Foundation uses
    // multithreaded apartments. Leaving it initialised is what the process's clips expect.
    unsafe { CoInitializeEx(std::ptr::null(), 0) };

    /// 16-bit mono PCM at 48 kHz: a 44-byte RIFF header and a 440 Hz sine.
    fn wav(seconds: f64) -> Vec<u8> {
        const RATE: u32 = 48_000;
        let samples = (seconds * f64::from(RATE)).round() as u32;
        let data = samples * 2;
        let mut out = Vec::with_capacity(44 + data as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&RATE.to_le_bytes());
        out.extend_from_slice(&(RATE * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data.to_le_bytes());
        for i in 0..samples {
            let t = f64::from(i) / f64::from(RATE);
            let sample = (f64::sin(std::f64::consts::TAU * 440.0 * t) * 0.25 * 32_767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    /// Sound needs no message pump: its decoder thread reports and the clip folds that in there.
    fn pump(secs: f64) {
        std::thread::sleep(Duration::from_secs_f64(secs));
    }

    let bytes: Arc<[u8]> = Arc::from(wav(0.2).into_boxed_slice());
    let stream = MediaStream::from_bytes(bytes, "audio/wav", "wav");
    assert_eq!(stream.ext(), "wav");
    assert_eq!(stream.mime(), "audio/wav");
    assert_eq!(stream.len(), 44 + 9_600 * 2);

    // Probing reads the container straight from the stream.
    let info = probe_media(MediaSource::Stream(stream.clone())).expect("probe an in-memory WAV");
    assert!(info.has_sound, "the WAV has a PCM track");
    assert_eq!(info.natural_size, None, "audio has no picture");
    let probed = info.duration.expect("the WAV reports its duration");
    assert!((probed - 0.2).abs() < 0.01, "probed duration {probed}");

    enable_playback();
    let clip = Player::audio_stream(stream);
    clip.play();

    let start = rune_core::time::now();
    while clip.state() == PlayerState::Loading && start.elapsed() < Duration::from_secs(5) {
        pump(0.01);
    }
    assert_eq!(clip.state(), PlayerState::Playing, "after loading: {:?}", clip.state());
    let duration = clip.duration().expect("loaded duration");
    assert!((duration - 0.2).abs() < 0.01, "loaded duration {duration}");

    let mut advanced = false;
    let start = rune_core::time::now();
    while start.elapsed() < Duration::from_secs(5) {
        pump(0.01);
        if clip.time() > 0.05 {
            advanced = true;
        }
        if clip.state() == PlayerState::Ended {
            break;
        }
    }
    assert!(advanced, "playback advanced: time {:.3}", clip.time());
    assert_eq!(clip.state(), PlayerState::Ended, "ended: time {:.3}", clip.time());
    assert!((clip.time() - duration).abs() < 0.05, "ended at {:.3} of {duration}", clip.time());
}
