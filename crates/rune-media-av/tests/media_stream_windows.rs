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

    /// Minimal ISO BMFF container carrying `frames` silent 16 kHz mono AAC-LC packets.
    fn aac_lc_16k_mono_mp4(frames: u32) -> Vec<u8> {
        fn mp4_box(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + body.len());
            out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(body);
            out
        }
        fn full_box(tag: &[u8; 4], ver_flags: u32, body: &[u8]) -> Vec<u8> {
            mp4_box(tag, &[ver_flags.to_be_bytes().as_slice(), body].concat())
        }
        const FRAME: [u8; 4] = [0x00, 0x00, 0x00, 0x07];
        const RATE: u32 = 16_000;
        let dur = frames * 1024;
        let mut unity = [0u8; 36];
        unity[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        unity[16..20].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        unity[32..36].copy_from_slice(&0x4000_0000u32.to_be_bytes());
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isomiso2mp41");
        let mvhd_b = [
            &[0u8; 8][..], &RATE.to_be_bytes(), &dur.to_be_bytes(), &0x0001_0000u32.to_be_bytes(),
            &0x0100u16.to_be_bytes(), &[0u8; 10], &unity, &[0u8; 24], &2u32.to_be_bytes(),
        ].concat();
        let tkhd_b = [
            &[0u8; 8][..], &1u32.to_be_bytes(), &[0u8; 4], &dur.to_be_bytes(), &[0u8; 12],
            &0x0100u16.to_be_bytes(), &[0u8; 2], &unity, &[0u8; 8],
        ].concat();
        let mdhd_b = [&[0u8; 8][..], &RATE.to_be_bytes(), &dur.to_be_bytes(), &[0x55, 0xC4, 0, 0]].concat();
        let hdlr_b = [&[0u8; 4][..], b"soun", &[0u8; 12], b"SoundHandler\0"].concat();
        let dref_b = [&1u32.to_be_bytes()[..], &full_box(b"url ", 1, &[])].concat();
        let esds = full_box(
            b"esds",
            0,
            &[
                0x03, 0x19, 0x00, 0x01, 0x00, 0x04, 0x11, 0x40, 0x15, 0x00, 0x03, 0x00, 0x00,
                0x00, 0x7D, 0x00, 0x00, 0x00, 0x3E, 0x80, 0x05, 0x02, 0x14, 0x08, 0x06, 0x01,
                0x02,
            ],
        );
        let mp4a_b = [
            &[0u8; 6][..], &1u16.to_be_bytes(), &[0u8; 8], &1u16.to_be_bytes(),
            &16u16.to_be_bytes(), &[0u8; 4], &(RATE << 16).to_be_bytes(), &esds,
        ].concat();
        let stsd_b = [&1u32.to_be_bytes()[..], &mp4_box(b"mp4a", &mp4a_b)].concat();
        let stts = full_box(b"stts", 0, &[1u32.to_be_bytes(), frames.to_be_bytes(), 1024u32.to_be_bytes()].concat());
        let stsc = full_box(b"stsc", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes(), frames.to_be_bytes(), 1u32.to_be_bytes()].concat());
        let stsz = full_box(b"stsz", 0, &[(FRAME.len() as u32).to_be_bytes(), frames.to_be_bytes()].concat());
        let stco = full_box(b"stco", 0, &[1u32.to_be_bytes(), 0u32.to_be_bytes()].concat());
        let stbl = mp4_box(b"stbl", &[full_box(b"stsd", 0, &stsd_b), stts, stsc, stsz, stco].concat());
        let minf = mp4_box(b"minf", &[full_box(b"smhd", 0, &[0u8; 4]), mp4_box(b"dinf", &full_box(b"dref", 0, &dref_b)), stbl].concat());
        let mdia = mp4_box(b"mdia", &[full_box(b"mdhd", 0, &mdhd_b), full_box(b"hdlr", 0, &hdlr_b), minf].concat());
        let trak = mp4_box(b"trak", &[full_box(b"tkhd", 3, &tkhd_b), mdia].concat());
        let mut moov = mp4_box(b"moov", &[full_box(b"mvhd", 0, &mvhd_b), trak].concat());
        let mdat_off = (ftyp.len() + moov.len() + 8) as u32;
        let tail = moov.len() - 4;
        moov[tail..].copy_from_slice(&mdat_off.to_be_bytes());
        let mdat_b: Vec<u8> = std::iter::repeat_n(FRAME, frames as usize).flatten().collect();
        [ftyp, moov, mp4_box(b"mdat", &mdat_b)].concat()
    }

    // 16 kHz mono AAC-LC MP4 exercises Media Foundation's first-packet CURRENTMEDIATYPECHANGED.
    let aac_stream = MediaStream::from_bytes(
        Arc::from(aac_lc_16k_mono_mp4(4).into_boxed_slice()),
        "audio/mp4",
        "mp4",
    );
    let aac_clip = Player::audio_stream(aac_stream);
    aac_clip.play();
    let start = rune_core::time::now();
    while aac_clip.state() == PlayerState::Loading && start.elapsed() < Duration::from_secs(5) {
        pump(0.01);
    }
    assert_eq!(aac_clip.state(), PlayerState::Playing, "AAC after loading: {:?}", aac_clip.state());
    let aac_dur = aac_clip.duration().expect("AAC loaded duration");
    assert!((aac_dur - 0.256).abs() < 0.02, "AAC loaded duration {aac_dur}");
    let start = rune_core::time::now();
    while start.elapsed() < Duration::from_secs(5) {
        pump(0.01);
        if aac_clip.state() == PlayerState::Ended {
            break;
        }
    }
    assert_eq!(aac_clip.state(), PlayerState::Ended, "AAC ended: time {:.3}", aac_clip.time());
    assert!((aac_clip.time() - aac_dur).abs() < 0.08, "AAC ended at {:.3} of {aac_dur}", aac_clip.time());

    #[cfg(feature = "ogg-audio")]
    {
        use std::path::Path;

        fn decoded_audio_dirs() -> Vec<String> {
            let prefix = format!("rune-audio-{}-", std::process::id());
            let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
                return Vec::new();
            };
            let mut names: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.starts_with(&prefix).then_some(name)
                })
                .collect();
            names.sort();
            names
        }

        let before = decoded_audio_dirs();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures");
        for (name, mime, ext) in [
            ("sine-opus.ogg", "audio/ogg", "ogg"),
            ("sine-vorbis.ogg", "audio/ogg", "ogg"),
            ("sine-opus.webm", "audio/webm", "webm"),
        ] {
            let path = fixtures.join(name);
            let bytes: Arc<[u8]> = Arc::from(
                std::fs::read(&path)
                    .unwrap_or_else(|e| panic!("read {name}: {e}"))
                    .into_boxed_slice(),
            );
            for (label, clip) in [
                ("file", Player::audio(path)),
                ("stream", Player::audio_stream(MediaStream::from_bytes(bytes, mime, ext))),
            ] {
                clip.play();
                let start = rune_core::time::now();
                while clip.state() == PlayerState::Loading && start.elapsed() < Duration::from_secs(10) {
                    pump(0.01);
                }
                assert!(
                    matches!(clip.state(), PlayerState::Playing | PlayerState::Ended),
                    "{name} ({label}) after loading: {:?}",
                    clip.state()
                );
                let dur = clip.duration().unwrap_or_else(|| panic!("{name} ({label}) duration"));
                assert!((dur - 0.5).abs() < 0.05, "{name} ({label}) duration {dur}");
                let start = rune_core::time::now();
                while clip.state() != PlayerState::Ended && start.elapsed() < Duration::from_secs(10) {
                    pump(0.01);
                }
                assert_eq!(
                    clip.state(),
                    PlayerState::Ended,
                    "{name} ({label}) ended: time {:.3}",
                    clip.time()
                );
            }
        }
        let start = rune_core::time::now();
        while decoded_audio_dirs() != before && start.elapsed() < Duration::from_secs(5) {
            pump(0.02);
        }
        assert_eq!(decoded_audio_dirs(), before, "decoded temp WAV dirs removed after drop");
    }
}
