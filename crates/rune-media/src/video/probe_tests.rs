use super::probe::gamut_from_cicp_primaries;
use super::{MediaInfo, MediaSource, Meta, probe_media};
use rune_image::ColorGamut;
use std::path::{Path, PathBuf};

#[test]
fn default_media_info_is_empty_srgb() {
    let info = MediaInfo::default();
    assert_eq!(info.duration, None);
    assert_eq!(info.frame_duration, None);
    assert_eq!(info.natural_size, None);
    assert!(!info.has_sound);
    assert_eq!(info.gamut, ColorGamut::Srgb);
    assert_eq!(info.clone(), info);
    let dbg = format!("{info:?}");
    assert!(dbg.contains("MediaInfo"), "{dbg}");
}

#[test]
fn from_meta_normalizes_duration_frame_and_size() {
    let video = MediaInfo::from_meta(
        Meta { duration: 12.5, size: Some((1920, 1080)), frame: Some(1.0 / 60.0), sound: true },
        ColorGamut::DisplayP3,
    );
    assert_eq!(video.duration, Some(12.5));
    assert_eq!(video.natural_size, Some((1920, 1080)));
    assert_eq!(video.frame_duration, Some(1.0 / 60.0));
    assert!(video.has_sound);
    assert_eq!(video.gamut, ColorGamut::DisplayP3);

    let audio = MediaInfo::from_meta(
        Meta { duration: 3.25, size: None, frame: None, sound: true },
        ColorGamut::Srgb,
    );
    assert_eq!(audio.duration, Some(3.25));
    assert_eq!(audio.natural_size, None);
    assert_eq!(audio.frame_duration, None);
    assert!(audio.has_sound);
    assert_eq!(audio.gamut, ColorGamut::Srgb);

    for bad_duration in [0.0, -0.0, -1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let info = MediaInfo::from_meta(
            Meta { duration: bad_duration, size: Some((640, 360)), frame: Some(0.04), sound: false },
            ColorGamut::Srgb,
        );
        assert_eq!(info.duration, None, "duration {bad_duration:?} must normalize to None");
    }

    for bad_frame in [0.0, -0.0, -0.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let info = MediaInfo::from_meta(
            Meta { duration: 1.0, size: Some((640, 360)), frame: Some(bad_frame), sound: false },
            ColorGamut::Srgb,
        );
        assert_eq!(info.frame_duration, None, "frame_duration {bad_frame:?} must normalize to None");
    }

    for bad_size in [(0, 0), (0, 720), (1280, 0)] {
        let info = MediaInfo::from_meta(
            Meta { duration: 1.0, size: Some(bad_size), frame: None, sound: false },
            ColorGamut::Srgb,
        );
        assert_eq!(info.natural_size, None, "size {bad_size:?} must normalize to None");
    }
}

#[test]
fn cicp_primaries_classify_wide_gamut_and_standard() {
    for wide in [9, 11, 12] {
        assert_eq!(
            gamut_from_cicp_primaries(wide),
            ColorGamut::DisplayP3,
            "CICP primaries {wide} should map to DisplayP3"
        );
    }
    for standard in [-1, 0, 1, 2, 4, 5, 6, 7, 8, 10, 22, 999] {
        assert_eq!(
            gamut_from_cicp_primaries(standard),
            ColorGamut::Srgb,
            "CICP primaries {standard} should map to Srgb"
        );
    }
}

#[test]
fn probe_media_accepts_all_media_source_conversions() {
    let missing = "rune_probe_nonexistent_fixture_3819.mp4";
    let via_method = MediaInfo::probe(missing);
    let via_fn = probe_media(missing);
    assert!(via_method.is_err());
    assert_eq!(via_fn, via_method);
    assert_eq!(probe_media(missing.to_string()), via_method);
    assert_eq!(probe_media(Path::new(missing)), via_method);
    assert_eq!(probe_media(PathBuf::from(missing)), via_method);
    assert_eq!(probe_media(MediaSource::File(PathBuf::from(missing))), via_method);
}

#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "android"
)))]
#[test]
fn unsupported_platform_returns_clean_error() {
    let err = MediaInfo::probe("clip.mp4").unwrap_err();
    assert_eq!(err, super::probe::UNSUPPORTED);
    assert_eq!(probe_media("clip.mov").unwrap_err(), super::probe::UNSUPPORTED);

    let req_err = super::Player::request("https://example.com/clip.mp4")
        .header("Authorization", "Bearer super-secret-token")
        .probe()
        .unwrap_err();
    assert_eq!(req_err, super::probe::UNSUPPORTED);
    assert!(!req_err.contains("super-secret-token"));
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media")))]
struct TempFile(PathBuf);

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media")))]
impl TempFile {
    fn new(ext: &str, bytes: &[u8]) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rune_media_probe_{}_{id}.{ext}", std::process::id()));
        std::fs::write(&path, bytes).expect("write temporary probe fixture");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media")))]
impl Drop for TempFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

/// Builds a valid uncompressed 16-bit PCM mono `RIFF`/`WAVE` buffer of `frames` silent samples.
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media")))]
fn synthetic_pcm_wav(sample_rate: u32, frames: u32) -> Vec<u8> {
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_bytes = frames * u32::from(block_align);
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    out.resize(out.len() + data_bytes as usize, 0);
    out
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
#[test]
fn macos_unsupported_extensions_fail_immediately() {
    for source in [
        "clip.webm",
        "clip.WEBM",
        "clip.mkv",
        "clip.mka",
        "clip.ogg",
        "clip.oga",
        "clip.ogv",
        "clip.opus",
        "clip.spx",
        "https://example.com/media/clip.webm?v=1#t=2",
    ] {
        let err = probe_media(source).unwrap_err();
        let expected = if cfg!(target_os = "ios") { "isn't supported on iOS" } else { "isn't supported on macOS" };
        assert!(err.contains(expected), "{source}: {err}");
    }
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
#[test]
fn macos_missing_directory_remote_file_url_and_corrupt_files_fail() {
    let missing = std::env::temp_dir().join(format!("rune_missing_probe_{}.mp4", std::process::id()));
    let err = MediaInfo::probe(missing.as_path()).unwrap_err();
    assert!(err.contains("no such file"), "{err}");

    let dir_err = MediaInfo::probe(std::env::temp_dir()).unwrap_err();
    assert!(dir_err.contains("not a file"), "{dir_err}");

    let host_err = MediaInfo::probe("file://example.com/clip.mp4").unwrap_err();
    assert!(host_err.contains("unsupported file URL host"), "{host_err}");

    let corrupt = TempFile::new("mp4", b"not a valid mp4 container payload");
    assert!(MediaInfo::probe(corrupt.path()).is_err());
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
#[test]
fn macos_probes_synthetic_wav_concurrently_on_worker_threads() {
    let wav = TempFile::new("wav", &synthetic_pcm_wav(44_100, 4_410));
    let path = wav.path().to_path_buf();
    let handles: Vec<_> = (0usize..4)
        .map(|i| {
            let p = path.clone();
            std::thread::spawn(move || if i.is_multiple_of(2) { MediaInfo::probe(p.as_path()) } else { probe_media(p.as_path()) })
        })
        .collect();
    for handle in handles {
        let info = handle.join().expect("worker did not panic").expect("wav probe succeeds");
        let duration = info.duration.expect("wav has duration");
        assert!((duration - 0.1).abs() < 0.01, "expected ~0.1s duration, got {duration}");
        assert_eq!(info.frame_duration, None);
        assert_eq!(info.natural_size, None);
        assert!(info.has_sound);
        assert_eq!(info.gamut, ColorGamut::Srgb);
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn windows_rejects_headers_and_unsafe_or_missing_sources() {
    let header_err = super::Player::request("https://example.com/clip.mp4")
        .header("Authorization", "Bearer super-secret-token")
        .probe()
        .unwrap_err();
    assert!(header_err.contains("request headers"), "{header_err}");
    assert!(!header_err.contains("super-secret-token"));

    let missing = std::env::temp_dir().join(format!("rune_missing_probe_{}.mp4", std::process::id()));
    let missing_err = MediaInfo::probe(missing.as_path()).unwrap_err();
    assert!(missing_err.contains("no such file"), "{missing_err}");

    assert!(MediaInfo::probe(std::env::temp_dir()).is_err());
    assert!(MediaInfo::probe("playlist.m3u8").is_err());
    assert!(MediaInfo::probe(r"\\server\share\clip.mp4").is_err());
    assert!(MediaInfo::probe("file://example.com/clip.mp4").is_err());

    let corrupt = TempFile::new("mp4", b"not a valid mp4 container payload");
    assert!(MediaInfo::probe(corrupt.path()).is_err());
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn windows_probes_synthetic_wav_concurrently_on_worker_threads() {
    let wav = TempFile::new("wav", &synthetic_pcm_wav(44_100, 4_410));
    match MediaInfo::probe(wav.path()) {
        Err(err) if err.contains("Media Foundation isn't installed") => return,
        Err(err) => panic!("unexpected wav probe error: {err}"),
        Ok(_) => {}
    }
    let path = wav.path().to_path_buf();
    let handles: Vec<_> = (0usize..4)
        .map(|i| {
            let p = path.clone();
            std::thread::spawn(move || if i.is_multiple_of(2) { MediaInfo::probe(p.as_path()) } else { probe_media(p.as_path()) })
        })
        .collect();
    for handle in handles {
        let info = handle.join().expect("worker did not panic").expect("wav probe succeeds");
        let duration = info.duration.expect("wav has duration");
        assert!((duration - 0.1).abs() < 0.01, "expected ~0.1s duration, got {duration}");
        assert_eq!(info.frame_duration, None);
        assert_eq!(info.natural_size, None);
        assert!(info.has_sound);
        assert_eq!(info.gamut, ColorGamut::Srgb);
    }
}
