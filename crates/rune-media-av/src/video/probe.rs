//! Synchronous, zero-player-overhead container metadata probing.
//!
//! Call [`MediaInfo::probe`] (or [`probe_media`], or
//! [`MediaRequest::probe`](super::MediaRequest::probe) for URLs with HTTP headers) from a
//! background worker thread during asset import or indexing to inspect duration, frame duration,
//! upright display dimensions, audio presence, and wide-gamut color primaries without creating a
//! [`Player`](super::Player) or image generator.

use super::MediaSource;
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", target_os = "android", test))]
use super::Meta;
use rune_image::ColorGamut;

#[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", target_os = "android")))]
pub(super) const UNSUPPORTED: &str = "media probing isn't supported on this platform yet";

/// Container metadata returned by [`MediaInfo::probe`] (and [`probe_media`]) without creating a
/// [`Player`](super::Player) or decoder session.
///
/// Additional fields may be added over time (`#[non_exhaustive]`).
///
/// ```no_run
/// use rune_media_av::MediaInfo;
///
/// let info = MediaInfo::probe("clip.mp4")?;
/// if let Some((w, h)) = info.natural_size {
///     println!("{w}x{h} duration={:?} sound={} gamut={:?}", info.duration, info.has_sound, info.gamut);
/// }
/// # Ok::<(), String>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct MediaInfo {
    /// Total duration in seconds when reported as a finite positive length, or `None` when
    /// unknown (for example live streams or untagged containers).
    pub duration: Option<f64>,
    /// Nominal duration of one video frame in seconds when the first video track reports a finite
    /// positive rate; `None` for audio-only media or streams without a reported rate.
    pub frame_duration: Option<f64>,
    /// Upright display dimensions `(width, height)` in pixels with track transform / rotation and
    /// pixel aspect ratio applied, or `None` for audio-only media.
    pub natural_size: Option<(u32, u32)>,
    /// Whether the media contains a playable audio track.
    pub has_sound: bool,
    /// Color gamut derived from the first video track's color primaries:
    /// [`ColorGamut::DisplayP3`] when the track reports Display P3, DCI-P3, or Rec.2020 primaries;
    /// otherwise [`ColorGamut::Srgb`].
    pub gamut: ColorGamut,
    /// Chapter markers embedded in the container, sorted by [`Chapter::start`](super::Chapter::start)
    /// in seconds on the same clock as [`duration`](Self::duration). Empty when the media has no
    /// chapters or when chapter metadata cannot be read (probing still succeeds).
    pub chapters: Vec<super::Chapter>,
    /// Per-stream video metadata (codec, profile, bit depth, coded/display size, exact rational
    /// frame rate, bitrate, CICP color, and static HDR metadata). Empty for audio-only media or
    /// when unavailable; unknown individual fields stay `None` without failing probing.
    pub video_streams: Vec<super::VideoStreamInfo>,
    /// Per-stream audio metadata (ID aligned with [`Player::audio_tracks`](super::Player::audio_tracks)
    /// where deterministic, label, language, codec, profile, channels, channel layout, sample rate,
    /// bitrate, and default flag). Empty when the media has no audio or when unavailable.
    pub audio_streams: Vec<super::AudioStreamInfo>,
}

impl MediaInfo {
    /// Synchronously probes container metadata for `source` on the calling thread without
    /// creating a [`Player`](super::Player) or image generator.
    ///
    /// This call performs blocking file or network I/O and is safe to run concurrently from
    /// background worker threads without touching main-thread UI state. Unknown per-stream fields
    /// are left `None` without failing the probe. For live streams or already-open players, read
    /// [`Player::video_streams`](super::Player::video_streams) and
    /// [`Player::audio_tracks`](super::Player::audio_tracks) instead.
    ///
    /// - **macOS and iOS (`AVURLAsset`):** opens local files with
    ///   `AVAssetReferenceRestrictions::ForbidAll`, rejects unsupported containers (such as
    ///   `.webm`, `.mkv`, or `.ogg`) immediately without opening `AVFoundation`, reads upright
    ///   dimensions with `preferredTransform` applied, and inspects `CMFormatDescription`
    ///   extensions (codec, profile, bit depth, CICP color, `mdcv`/`clli`, `dvcC`/`dvvC`/`dvwC`,
    ///   and audio `ASBD`/channel layout), merged with MP4/MOV container headers for local sources.
    /// - **Windows (Media Foundation):** validates plain local disk paths and direct media
    ///   container extensions, inspects `IMFMediaType` attributes (codec, profile, rational fps,
    ///   bitrate, primaries/transfer/matrix/range, mastering luminance, custom primaries,
    ///   `MaxCLL`/`MaxFALL`, and audio sample rate/bitrate/channel mask) without spawning a player
    ///   thread, merged with MP4/MOV and Matroska/WebM container headers for local sources.
    /// - **Linux (GStreamer + container headers):** probes via runtime-loaded (`dlopen`) GStreamer
    ///   `playbin3`/`playbin` `stream-collection` caps and tags merged with the bounded MP4/MOV
    ///   and Matroska/WebM container header reader (falling back to container headers alone for
    ///   valid local MP4/MOV/MKV/WebM files when GStreamer or a codec plugin is unavailable).
    /// - **Android:** reads summary metadata via the `MediaExtractor` bridge, enriched with
    ///   MP4/MOV and Matroska/WebM container headers for local files and non-live streams.
    /// - **Web (`wasm32`) and other unsupported platforms:** returns `Err(...)` cleanly without
    ///   panicking.
    ///
    /// ```no_run
    /// use rune_media_av::MediaInfo;
    ///
    /// let info = MediaInfo::probe("capture.mov")?;
    /// assert!(info.natural_size.is_some() || info.has_sound);
    /// # Ok::<(), String>(())
    /// ```
    pub fn probe(source: impl Into<MediaSource>) -> Result<Self, String> {
        let source = source.into();
        probe_with_headers(&source, &[])
    }

    #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", target_os = "android", test))]
    pub(super) fn from_meta(meta: Meta, gamut: ColorGamut) -> Self {
        Self {
            duration: normalize_duration(meta.duration),
            frame_duration: normalize_frame_duration(meta.frame),
            natural_size: meta.size.filter(|&(w, h)| w > 0 && h > 0),
            has_sound: meta.sound,
            gamut,
            chapters: Vec::new(),
            video_streams: Vec::new(),
            audio_streams: Vec::new(),
        }
    }
}

/// Synchronously probes container metadata for `source` without creating a
/// [`Player`](super::Player).
///
/// Convenience free-function alias for [`MediaInfo::probe`].
///
/// ```no_run
/// let info = rune_media_av::probe_media("clip.mp4")?;
/// # let _ = info;
/// # Ok::<(), String>(())
/// ```
pub fn probe_media(source: impl Into<MediaSource>) -> Result<MediaInfo, String> {
    MediaInfo::probe(source)
}

pub(super) fn probe_with_headers(source: &MediaSource, headers: &[(String, String)]) -> Result<MediaInfo, String> {
    if source.is_live() {
        return Err("live media streams cannot be probed synchronously".into());
    }
    #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
    {
        super::macos::probe_info(source, headers)
    }
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    {
        let mut info = super::windows::probe_info(source, headers)?;
        super::stream_info::enrich_media_info(&mut info, source);
        info.chapters = super::chapters::read_source_chapters(source);
        Ok(info)
    }
    #[cfg(target_os = "linux")]
    {
        let mut info = super::linux::probe_info(source, headers)?;
        info.chapters = super::chapters::read_source_chapters(source);
        Ok(info)
    }
    #[cfg(target_os = "android")]
    {
        let mut info = super::android::probe_info(source, headers)?;
        super::stream_info::enrich_media_info(&mut info, source);
        info.chapters = super::chapters::read_source_chapters(source);
        Ok(info)
    }
    #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", target_os = "android")))]
    {
        let _ = (source, headers);
        Err(UNSUPPORTED.into())
    }
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", target_os = "android", test))]
fn normalize_duration(seconds: f64) -> Option<f64> {
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", target_os = "android", test))]
fn normalize_frame_duration(seconds: Option<f64>) -> Option<f64> {
    seconds.filter(|s| s.is_finite() && *s > 0.0)
}

/// Maps an ITU-T H.273 Table 2 (CICP) color-primaries integer code point to [`ColorGamut`].
///
/// Rec.2020 (`9`), SMPTE RP 431-2 / DCI-P3 (`11`), and SMPTE EG 432-1 / Display P3 (`12`) map to
/// [`ColorGamut::DisplayP3`]; all other values (including BT.709 `1` and unspecified `2`) map to
/// [`ColorGamut::Srgb`].
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), test))]
pub(super) fn gamut_from_cicp_primaries(code: i32) -> ColorGamut {
    match code {
        9 | 11 | 12 => ColorGamut::DisplayP3,
        _ => ColorGamut::Srgb,
    }
}
