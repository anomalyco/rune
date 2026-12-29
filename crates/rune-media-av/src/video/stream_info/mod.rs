//! Per-stream video, audio, color, and HDR metadata for [`MediaInfo`](super::MediaInfo) and
//! [`Player::video_streams`].
//!
//! Metadata is populated from platform format descriptions (`CMFormatDescription` on macOS/iOS,
//! `IMFMediaType` on Windows, GStreamer `GstStreamCollection` caps/tags on Linux) and merged with
//! a bounded, zero-dependency, pure-Rust container header reader for local MP4/MOV/M4A and
//! Matroska/WebM files, local `file://` URLs, and non-live [`MediaStream`]s. Unknown or
//! unexposed fields are always left `None` (or empty) without failing probing.

#![forbid(unsafe_code)]

pub(super) mod codec;
mod color;
mod mkv;

pub use color::{
    ColorPrimaries, ColorRange, ColorTransfer, ContentLightLevel, DolbyVisionInfo, HdrMetadata,
    MasteringDisplayInfo, MatrixCoefficients, VideoColorInfo,
};
mod mp4;
#[cfg(test)]
mod tests;

use super::{AudioTrackInfo, Kind, MediaInfo, MediaSource, MediaStream, Player, Shared};
use crate::clock::FrameRate;
use crate::lock::lock;
use rune_image::ColorGamut;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::fs::File;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::io::{Read as _, Seek as _, SeekFrom};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::path::Path;
use std::sync::{Arc, Weak};

/// Total byte budget across all reads while scanning one container's headers.
const MAX_TOTAL_READ_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of random-access read operations while scanning one container.
const MAX_READ_OPS: usize = 16_384;
/// Maximum number of tracks inspected per media kind.
pub(super) const MAX_STREAMS: usize = 64;
/// Maximum size of a single header box or EBML element loaded into memory.
pub(super) const MAX_BOX_BYTES: usize = 1024 * 1024;

/// Metadata describing one video stream in a container or opened [`Player`].
///
/// Unknown or backend-unexposed fields are `None`. Additional fields may be added over time
/// (`#[non_exhaustive]`).
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct VideoStreamInfo {
    /// Zero-based ordinal among the container's video streams.
    pub index: usize,
    /// Backend or container track/stream identifier.
    pub id: u64,
    /// Short lowercase codec name (for example `"h264"`, `"hevc"`, `"av1"`, `"vp9"`, `"vp8"`, or
    /// `"prores"`), when reported.
    pub codec: Option<String>,
    /// Short lowercase codec profile (for example `"baseline"`, `"main"`, `"high"`, `"main10"`,
    /// `"0"`, `"2"`, or `"422-hq"`), when reported.
    pub profile: Option<String>,
    /// Luma bit depth in bits per sample (for example `8`, `10`, or `12`), when reported.
    pub bit_depth: Option<u8>,
    /// Encoded `(width, height)` in pixels before pixel-aspect-ratio scaling or rotation.
    pub coded_size: Option<(u32, u32)>,
    /// Upright display `(width, height)` in pixels with pixel aspect ratio and rotation applied.
    pub display_size: Option<(u32, u32)>,
    /// Exact reduced rational frame rate in frames per second, when reported.
    pub frame_rate: Option<FrameRate>,
    /// Average or estimated stream bitrate in bits per second, when reported.
    pub bitrate: Option<u64>,
    /// Color primaries, transfer function, matrix coefficients, and sample range.
    pub color: VideoColorInfo,
    /// Static HDR metadata (SMPTE ST 2086 mastering display, MaxCLL/MaxFALL, HDR10+, Dolby Vision).
    pub hdr: HdrMetadata,
}

/// Metadata describing one audio stream returned by [`MediaInfo::probe`](super::MediaInfo::probe).
///
/// Where deterministic, [`id`](Self::id) matches [`AudioTrackInfo::id`] returned by
/// [`Player::audio_tracks`]. Unknown or backend-unexposed fields are `None`. Additional fields may
/// be added over time (`#[non_exhaustive]`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AudioStreamInfo {
    /// Stream identifier aligned with [`AudioTrackInfo::id`] where deterministic (Media Foundation
    /// stream index on Windows, AVFoundation selection-group option index or tagged `trackID` on
    /// macOS/iOS, zero-based audio ordinal on Linux `playbin3`, or container track number on
    /// header-only probes).
    pub id: u64,
    /// Human-readable track title or display label, when reported.
    pub label: Option<String>,
    /// Language tag (typically BCP 47 or ISO 639, such as `"en"`, `"ja"`, or `"eng"`), when
    /// reported.
    pub language: Option<String>,
    /// Short lowercase codec name (for example `"aac"`, `"mp3"`, `"opus"`, `"ac3"`, `"eac3"`,
    /// `"flac"`, `"alac"`, or `"pcm"`), when reported.
    pub codec: Option<String>,
    /// Short lowercase codec profile (for example `"lc"`, `"he-aac"`, or `"he-aac-v2"`), when
    /// reported.
    pub profile: Option<String>,
    /// Channel count (for example `2` for stereo or `6` for 5.1), when reported.
    pub channels: Option<u32>,
    /// Short channel-layout label (for example `"mono"`, `"stereo"`, `"5.1"`, or `"7.1"`), when
    /// explicitly reported by the container or backend (never guessed from channel count alone).
    pub channel_layout: Option<String>,
    /// Sample rate in Hz (for example `44100` or `48000`), when reported.
    pub sample_rate: Option<u32>,
    /// Average or estimated bitrate in bits per second, when reported.
    pub bitrate: Option<u64>,
    /// Whether the container or backend marks this stream as the default audio selection.
    pub is_default: bool,
}

impl From<AudioTrackInfo> for AudioStreamInfo {
    fn from(track: AudioTrackInfo) -> Self {
        Self {
            id: track.id,
            label: track.label,
            language: track.language,
            codec: track.codec,
            profile: track.profile,
            channels: track.channels,
            channel_layout: track.channel_layout,
            sample_rate: track.sample_rate,
            bitrate: track.bitrate,
            is_default: track.is_default,
        }
    }
}

impl Player {
    /// Returns metadata for the video streams discovered once this clip opens.
    ///
    /// Returns an empty `Vec` before the clip opens, for [`Player::audio`], or when the backend
    /// and container do not expose video-stream metadata. Never performs file I/O on the calling
    /// thread; when stream metadata arrives or is enriched, [`set_waker`](Self::set_waker) and
    /// windows drawing the clip are woken (matching [`audio_tracks`](Self::audio_tracks) and
    /// [`chapters`](Self::chapters)).
    ///
    /// - **macOS and iOS (`AVFoundation`):** reads `AVAssetTrack` and `CMFormatDescription`
    ///   extensions (codec, profile, bit depth, dimensions, rational fps, bitrate, CICP color,
    ///   `mdcv`/`clli`, and `dvcC`/`dvvC`/`dvwC`), merged with MP4/MOV container headers for local
    ///   files and non-live [`MediaSource::Stream`]s.
    /// - **Windows (Media Foundation):** reads `IMFMediaType` attributes on the decoder thread
    ///   (codec, profile, dimensions, rational fps, bitrate, primaries/transfer/matrix/range,
    ///   mastering luminance, custom primaries, `MaxCLL`/`MaxFALL`), merged with MP4/MOV and
    ///   Matroska/WebM container headers for local sources.
    /// - **Linux (GStreamer):** reads `playbin3` `stream-collection` caps and tags (including
    ///   `colorimetry`, `mastering-display-info`, `content-light-level`, and `hdr-format`), merged
    ///   with MP4/MOV and Matroska/WebM container headers for local sources.
    /// - **Android:** populated from MP4/MOV and Matroska/WebM container headers for local files,
    ///   local `file://` URLs, and non-live [`MediaSource::Stream`]s.
    /// - **Web (`wasm32`) and unsupported targets:** returns an empty `Vec` (`HTMLVideoElement`
    ///   does not expose codec, bitrate, or HDR stream metadata).
    pub fn video_streams(&self) -> Vec<VideoStreamInfo> {
        if self.shared.kind == Kind::Audio {
            return Vec::new();
        }
        lock(&self.shared.ctl).video_streams.clone()
    }
}

/// Streams and optional duration parsed strictly from static container headers.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ContainerStreams {
    pub(super) duration: Option<f64>,
    pub(super) video: Vec<VideoStreamInfo>,
    pub(super) audio: Vec<AudioStreamInfo>,
}

impl ContainerStreams {
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(super) fn has_streams(&self) -> bool {
        !self.video.is_empty() || !self.audio.is_empty()
    }
}

/// Merges missing fields from `fallback` into `primary`, preserving `primary`'s IDs and values.
pub(super) fn merge_video_streams(
    primary: &mut Vec<VideoStreamInfo>,
    fallback: &[VideoStreamInfo],
) {
    if fallback.is_empty() {
        return;
    }
    if primary.is_empty() {
        primary.extend_from_slice(fallback);
        return;
    }
    for (i, dst) in primary.iter_mut().enumerate() {
        let src = fallback
            .iter()
            .find(|s| s.id == dst.id && dst.id != 0)
            .or_else(|| fallback.get(i));
        let Some(src) = src else { continue };
        if dst.codec.is_none() {
            dst.codec.clone_from(&src.codec);
        }
        if dst.profile.is_none() {
            dst.profile.clone_from(&src.profile);
        }
        if dst.bit_depth.is_none() {
            dst.bit_depth = src.bit_depth;
        }
        if dst.coded_size.is_none() {
            dst.coded_size = src.coded_size;
        }
        if dst.display_size.is_none() {
            dst.display_size = src.display_size;
        }
        if dst.frame_rate.is_none() {
            dst.frame_rate = src.frame_rate;
        }
        if dst.bitrate.is_none() {
            dst.bitrate = src.bitrate;
        }
        dst.color.merge_from(&src.color);
        dst.hdr.merge_from(&src.hdr);
    }
}

/// Merges missing fields from `fallback` into `primary`, preserving `primary`'s backend IDs.
pub(super) fn merge_audio_streams(
    primary: &mut Vec<AudioStreamInfo>,
    fallback: &[AudioStreamInfo],
) {
    if fallback.is_empty() {
        return;
    }
    if primary.is_empty() {
        primary.extend_from_slice(fallback);
        return;
    }
    if primary.len() != fallback.len() {
        return;
    }
    for (dst, src) in primary.iter_mut().zip(fallback.iter()) {
        if dst.label.is_none() {
            dst.label.clone_from(&src.label);
        }
        if dst.language.is_none() {
            dst.language.clone_from(&src.language);
        }
        if dst.codec.is_none() {
            dst.codec.clone_from(&src.codec);
        }
        if dst.profile.is_none() {
            dst.profile.clone_from(&src.profile);
        }
        if dst.channels.is_none() {
            dst.channels = src.channels;
        }
        if dst.channel_layout.is_none() {
            dst.channel_layout.clone_from(&src.channel_layout);
        }
        if dst.sample_rate.is_none() {
            dst.sample_rate = src.sample_rate;
        }
        if dst.bitrate.is_none() {
            dst.bitrate = src.bitrate;
        }
    }
}

/// Fills missing metadata on backend-discovered [`AudioTrackInfo`]s from container headers when
/// track counts match in order.
#[cfg_attr(
    not(any(all(target_os = "windows", feature = "windows-media"), test)),
    allow(dead_code)
)]
pub(super) fn merge_audio_tracks(tracks: &mut [AudioTrackInfo], fallback: &[AudioStreamInfo]) {
    if tracks.is_empty() || tracks.len() != fallback.len() {
        return;
    }
    for (dst, src) in tracks.iter_mut().zip(fallback.iter()) {
        if dst.label.is_none() {
            dst.label.clone_from(&src.label);
        }
        if dst.language.is_none() {
            dst.language.clone_from(&src.language);
        }
        if dst.codec.is_none() {
            dst.codec.clone_from(&src.codec);
        }
        if dst.profile.is_none() {
            dst.profile.clone_from(&src.profile);
        }
        if dst.channels.is_none() {
            dst.channels = src.channels;
        }
        if dst.channel_layout.is_none() {
            dst.channel_layout.clone_from(&src.channel_layout);
        }
        if dst.sample_rate.is_none() {
            dst.sample_rate = src.sample_rate;
        }
        if dst.bitrate.is_none() {
            dst.bitrate = src.bitrate;
        }
    }
}

/// Enriches `info` with parsed container-header streams and upgrades `info.gamut` when the first
/// video stream reports wide-gamut primaries.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        target_os = "android",
        test,
    )),
    allow(dead_code)
)]
pub(super) fn enrich_media_info(info: &mut MediaInfo, source: &MediaSource) {
    let parsed = read_source_streams(source);
    apply_container_streams(info, &parsed);
}

#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        target_os = "android",
        test,
    )),
    allow(dead_code)
)]
pub(super) fn apply_container_streams(info: &mut MediaInfo, parsed: &ContainerStreams) {
    merge_video_streams(&mut info.video_streams, &parsed.video);
    merge_audio_streams(&mut info.audio_streams, &parsed.audio);
    if info.duration.is_none() {
        info.duration = parsed.duration.filter(|d| d.is_finite() && *d > 0.0);
    }
    if let Some(first) = info.video_streams.first() {
        if info.natural_size.is_none() {
            info.natural_size = first.display_size.or(first.coded_size).filter(|&(w, h)| w > 0 && h > 0);
        }
        if info.frame_duration.is_none()
            && let Some(fps) = first.frame_rate
        {
            let secs = f64::from(fps.den()) / f64::from(fps.num());
            if secs.is_finite() && secs > 0.0 {
                info.frame_duration = Some(secs);
            }
        }
        if first.color.primaries.is_some_and(ColorPrimaries::is_wide_gamut) {
            info.gamut = ColorGamut::DisplayP3;
        }
    }
    if !info.audio_streams.is_empty() {
        info.has_sound = true;
    }
}

/// Stores/merges `streams` on `shared` and wakes observers when changed.
/// Call with no clip locks held.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "linux",
        target_os = "android",
        test,
    )),
    allow(dead_code)
)]
pub(super) fn publish(shared: &Shared, streams: Vec<VideoStreamInfo>, mark_loaded: bool) {
    if shared.kind == Kind::Audio {
        return;
    }
    let changed = {
        let mut c = lock(&shared.ctl);
        if mark_loaded {
            c.video_streams_loaded = true;
        }
        c.merge_video_streams(streams)
    };
    if changed {
        shared.settle(true);
    }
}

/// Publishes backend-discovered video streams from a background worker thread, keeping any
/// already-loaded container-header fields as fallback. Call with no clip locks held.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn publish_backend(weak: &Weak<Shared>, mut streams: Vec<VideoStreamInfo>) {
    if streams.is_empty() {
        return;
    }
    let Some(shared) = weak.upgrade() else { return };
    if shared.kind == Kind::Audio {
        return;
    }
    let changed = {
        let mut c = lock(&shared.ctl);
        merge_video_streams(&mut streams, &c.video_streams);
        c.set_video_streams(streams)
    };
    if changed {
        shared.settle(true);
    }
}

/// Reads container-header video streams from `source` on the calling background thread and merges
/// them into `weak` if the clip is still alive.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn publish_source(weak: &Weak<Shared>, source: &MediaSource) {
    let Some(shared) = weak.upgrade() else { return };
    if shared.kind == Kind::Audio || lock(&shared.ctl).video_streams_loaded {
        return;
    }
    drop(shared);
    let parsed = read_source_streams(source);
    if let Some(shared) = weak.upgrade() {
        publish(&shared, parsed.video, true);
    }
}

#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "android",
    )),
    allow(dead_code)
)]
fn is_readable_source(source: &MediaSource) -> bool {
    match source {
        MediaSource::Stream(stream) => !stream.is_live(),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::File(_) => true,
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::Url(url) => super::text_track::parse_file_url_to_path(url).is_some(),
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        MediaSource::File(_) | MediaSource::Url(_) => false,
    }
}

/// Spawns a one-shot background container-header read once a video clip has opened, avoiding file
/// I/O on the UI thread when the backend did not already read headers on its own worker thread.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "android",
    )),
    allow(dead_code)
)]
pub(super) fn spawn_if_needed(shared: &Arc<Shared>) {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        if shared.kind == Kind::Audio {
            return;
        }
        {
            let mut c = lock(&shared.ctl);
            if c.video_streams_loaded || !c.opened() || c.failed() {
                return;
            }
            c.video_streams_loaded = true;
        }
        if !is_readable_source(&shared.source) {
            return;
        }
        let source = shared.source.clone();
        let weak = Arc::downgrade(shared);
        drop(std::thread::Builder::new().name("rune-streams".into()).spawn(move || {
            let parsed = read_source_streams(&source);
            if let Some(shared) = weak.upgrade() {
                publish(&shared, parsed.video, true);
            }
        }));
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let _ = shared;
}

/// Synchronously reads stream and HDR metadata from a local file, local `file://` URL, or non-live
/// [`MediaSource::Stream`]. Returns empty [`ContainerStreams`] on unsupported sources, remote
/// URLs, or any I/O/parse error.
pub(super) fn read_source_streams(source: &MediaSource) -> ContainerStreams {
    match source {
        MediaSource::Stream(stream) if !stream.is_live() => {
            let mut reader = Budgeted::new(StreamReader(stream));
            parse_container(&mut reader)
        }
        MediaSource::Stream(_) => ContainerStreams::default(),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::File(path) => read_file_streams(path),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::Url(url) => super::text_track::parse_file_url_to_path(url)
            .map_or_else(ContainerStreams::default, |path| read_file_streams(&path)),
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        MediaSource::File(_) | MediaSource::Url(_) => ContainerStreams::default(),
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn read_file_streams(path: &Path) -> ContainerStreams {
    let Ok(file) = File::open(path) else { return ContainerStreams::default() };
    let Ok(meta) = file.metadata() else { return ContainerStreams::default() };
    if !meta.is_file() {
        return ContainerStreams::default();
    }
    let mut reader = Budgeted::new(FileReader { file, len: meta.len() });
    parse_container(&mut reader)
}

#[cfg(test)]
pub(super) fn parse_bytes(bytes: &[u8]) -> ContainerStreams {
    let mut reader = Budgeted::new(SliceReader(bytes));
    parse_container(&mut reader)
}

fn parse_container<R: ReadAt>(r: &mut Budgeted<R>) -> ContainerStreams {
    let mut magic = [0u8; 8];
    if !r.read_exact(0, &mut magic) {
        return ContainerStreams::default();
    }
    if magic[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return mkv::parse_matroska(r);
    }
    if matches!(&magic[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pdin" | b"uuid") {
        return mp4::parse_mp4(r);
    }
    ContainerStreams::default()
}

pub(super) trait ReadAt {
    fn len(&self) -> u64;
    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> bool;
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct FileReader {
    file: File,
    len: u64,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl ReadAt for FileReader {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> bool {
        self.file.seek(SeekFrom::Start(offset)).is_ok() && self.file.read_exact(dst).is_ok()
    }
}

struct StreamReader<'a>(&'a MediaStream);

impl ReadAt for StreamReader<'_> {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_exact_at(&mut self, mut offset: u64, mut dst: &mut [u8]) -> bool {
        while !dst.is_empty() {
            let Ok(n) = self.0.read_at(offset, dst) else { return false };
            if n == 0 || n > dst.len() {
                return false;
            }
            let Some(next) = offset.checked_add(n as u64) else { return false };
            offset = next;
            dst = &mut dst[n..];
        }
        true
    }
}

#[cfg(test)]
struct SliceReader<'a>(&'a [u8]);

#[cfg(test)]
impl ReadAt for SliceReader<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> bool {
        let Ok(start) = usize::try_from(offset) else { return false };
        let Some(end) = start.checked_add(dst.len()) else { return false };
        let Some(src) = self.0.get(start..end) else { return false };
        dst.copy_from_slice(src);
        true
    }
}

pub(super) struct Budgeted<R> {
    inner: R,
    pub(super) len: u64,
    bytes_left: u64,
    ops_left: usize,
}

impl<R: ReadAt> Budgeted<R> {
    fn new(inner: R) -> Self {
        let len = inner.len();
        Self { inner, len, bytes_left: MAX_TOTAL_READ_BYTES, ops_left: MAX_READ_OPS }
    }

    pub(super) fn read_exact(&mut self, offset: u64, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return offset <= self.len;
        }
        let n = dst.len() as u64;
        if self.ops_left == 0 || n > self.bytes_left {
            return false;
        }
        if offset.checked_add(n).is_none_or(|end| end > self.len) {
            return false;
        }
        self.ops_left -= 1;
        self.bytes_left -= n;
        self.inner.read_exact_at(offset, dst)
    }

    pub(super) fn read_vec(&mut self, offset: u64, size: u64, cap: usize) -> Option<Vec<u8>> {
        let len = usize::try_from(size).ok()?;
        if len > cap {
            return None;
        }
        let mut buf = vec![0u8; len];
        self.read_exact(offset, &mut buf).then_some(buf)
    }
}
