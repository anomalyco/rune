//! Where a clip comes from: a file path, a URL, or in-memory bytes, optionally with request
//! headers.

use super::{Kind, Player, ThumbnailRequest};
use crate::lock::lock;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type CancelCallback = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct ReadCancelState {
    next_id: u64,
    waiters: Vec<(u64, CancelCallback)>,
}

#[derive(Default)]
struct ReadCancelInner {
    cancelled: AtomicBool,
    state: Mutex<ReadCancelState>,
}

/// Per-read cancellation token passed to [`ByteStream::read_at_cancellable`].
///
/// A playback backend cancels the token when a seek, restart, or close supersedes an in-flight
/// read. Each read gets its own token, so cancelling one player's read never interrupts another
/// player reading a cloned [`MediaStream`].
#[derive(Clone, Default)]
pub struct ReadCancel {
    inner: Arc<ReadCancelInner>,
}

impl ReadCancel {
    /// Creates a new, uncancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether this read has been cancelled.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Marks this read as cancelled and runs every registered wake callback once.
    ///
    /// Callbacks run outside the token's internal lock. Calling `cancel` more than once is a no-op.
    pub fn cancel(&self) {
        let waiters = {
            let mut state = lock(&self.inner.state);
            if self.inner.cancelled.swap(true, Ordering::AcqRel) {
                return;
            }
            std::mem::take(&mut state.waiters)
        };
        for (_, callback) in waiters {
            callback();
        }
    }

    /// Registers `callback` to run when this token is cancelled, returning a guard that
    /// unregisters it when dropped.
    ///
    /// If the token is already cancelled, `callback` runs inline before `on_cancel` returns, so
    /// register before locking any mutex that `callback` also acquires. Keep `callback` minimal
    /// (for example, notifying a `Condvar`); it may run while a seek or close is in progress and
    /// must not call back into [`Player`].
    pub fn on_cancel(&self, callback: impl FnOnce() + Send + 'static) -> ReadCancelGuard {
        self.on_cancel_boxed(Box::new(callback))
    }

    fn on_cancel_boxed(&self, callback: CancelCallback) -> ReadCancelGuard {
        if self.is_cancelled() {
            callback();
            return ReadCancelGuard { inner: None, id: 0 };
        }
        let id = {
            let mut state = lock(&self.inner.state);
            if self.inner.cancelled.load(Ordering::Acquire) {
                drop(state);
                callback();
                return ReadCancelGuard { inner: None, id: 0 };
            }
            let id = state.next_id;
            state.next_id = id.wrapping_add(1);
            state.waiters.push((id, callback));
            id
        };
        ReadCancelGuard { inner: Some(Arc::clone(&self.inner)), id }
    }
}

impl std::fmt::Debug for ReadCancel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadCancel").field("cancelled", &self.is_cancelled()).finish()
    }
}

/// Guard returned by [`ReadCancel::on_cancel`] that removes the registered callback on drop.
pub struct ReadCancelGuard {
    inner: Option<Arc<ReadCancelInner>>,
    id: u64,
}

impl Drop for ReadCancelGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else { return };
        let mut state = lock(&inner.state);
        state.waiters.retain(|(id, _)| *id != self.id);
    }
}

impl std::fmt::Debug for ReadCancelGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadCancelGuard").field("active", &self.inner.is_some()).finish()
    }
}

/// A random-access, read-only byte stream for in-memory or container-embedded media.
///
/// Implementations can borrow bytes that already exist (a decoded asset, a container
/// sub-resource), synthesize them, or wait for a progressive download; Rune asks only for ranges
/// it needs.
pub trait ByteStream: Send + Sync {
    /// Total byte length of the media stream.
    fn len(&self) -> u64;

    /// Whether the stream holds no bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// MIME type hint (e.g. `"video/mp4"`, `"audio/wav"`).
    fn mime(&self) -> &str;

    /// Lowercase container extension without leading dot (e.g. `"mp4"`, `"mov"`, `"mp3"`,
    /// `"wav"`).
    fn ext(&self) -> &str;

    /// Reads up to `dst.len()` bytes starting at `offset`. Returns 0 at or past EOF.
    ///
    /// Implementations may block while waiting for bytes to arrive (for example, a progressive
    /// download). Without overriding [`read_at_cancellable`](Self::read_at_cancellable), a
    /// blocked read delays pending seeks and player close until it returns.
    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize>;

    /// Reads up to `dst.len()` bytes starting at `offset`, returning
    /// [`io::ErrorKind::Interrupted`] if `cancel` fires while waiting for bytes.
    ///
    /// Backends that support read cancellation (currently Android) treat an
    /// [`io::ErrorKind::Interrupted`] result when `cancel.is_cancelled()` as a signal to handle a
    /// pending seek, restart, or close — never as EOF or a playback failure. The default
    /// implementation checks `cancel` and delegates to [`read_at`](Self::read_at).
    fn read_at_cancellable(
        &self,
        offset: u64,
        dst: &mut [u8],
        cancel: &ReadCancel,
    ) -> io::Result<usize> {
        if cancel.is_cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        self.read_at(offset, dst)
    }
}

/// A cheap, cloneable handle to a [`ByteStream`], for [`MediaSource::Stream`].
///
/// Clones share the same bytes and identity: two handles made from one [`MediaStream`] compare
/// equal, while separately built handles are distinct even with identical contents.
#[derive(Clone)]
pub struct MediaStream {
    id: u64,
    stream: Arc<dyn ByteStream>,
    live: Option<super::live::LiveStreamReader>,
    live_segments: Option<super::live_segments::LiveSegmentReader>,
}

static NEXT_STREAM: AtomicU64 = AtomicU64::new(1);

impl MediaStream {
    /// Wraps `stream` in a handle with a fresh identity.
    pub fn new(stream: Arc<dyn ByteStream>) -> Self {
        Self { id: NEXT_STREAM.fetch_add(1, Ordering::Relaxed), stream, live: None, live_segments: None }
    }

    /// Creates a bounded, appendable, sequential live byte stream (4 MiB default capacity) and its
    /// [`LiveStreamWriter`](super::LiveStreamWriter) producer handle.
    ///
    /// Pass the returned [`MediaStream`] to [`Player::stream`] or [`Player::audio_stream`] and
    /// push container bytes as they arrive from an app-owned demuxer or transmuxer. Live players
    /// report `duration() == None`, treat `seek`, `seek_fast`, `step`, and `set_looping` as
    /// no-ops, and do not restart after [`PlayerState::Ended`](super::PlayerState::Ended).
    ///
    /// Platform support:
    /// - **Linux (GStreamer):** sequential `appsrc` (`GST_APP_STREAM_TYPE_STREAM`, unknown size)
    ///   for locally demuxable containers supported by installed plugins (such as fMP4, MPEG-TS,
    ///   and FLV), keeping the local-only `autoplug-select` restriction active (playlists,
    ///   adaptive manifests, SDP, and network/URI-handler elements remain blocked).
    /// - **Windows (Media Foundation):** non-seekable, unknown-length `IMFByteStream` for
    ///   streaming containers accepted by Media Foundation (such as MPEG-TS, MP3, and ADTS/AAC).
    ///   FLV and seek-requiring containers (such as MP4/MOV/M4A/3GP) fail immediately with a
    ///   clear error.
    /// - **macOS and iOS:** fail immediately in `PlayerState::Failed` (use
    ///   [`MediaStream::live_segments`] for app-fed fMP4/MPEG-TS segments, or [`Player::url`]
    ///   with HLS).
    /// - **Android (`MediaExtractor`, API 23+):** unknown-length `MediaDataSource` backed by a
    ///   bounded 4 MiB sliding lookback window for MPEG-TS (`.ts`/`.m2ts`/`.mts`), MP3 (`.mp3`),
    ///   and ADTS AAC (`.aac`/`.adts`). FLV (no platform demuxer) and seek-requiring containers
    ///   (such as MP4/MOV/M4A/3GP/WebM/MKV/Ogg) fail immediately with a clear error.
    /// - **Web:** fails immediately in `PlayerState::Failed` (use `Player::web_custom` /
    ///   `Player::web_media_stream`).
    ///
    /// Synchronous metadata probing ([`probe_media`](super::probe_media)), thumbnails, and
    /// headless virtual-clock stills reject live streams immediately instead of blocking.
    pub fn live(
        mime: impl Into<String>,
        ext: impl Into<String>,
    ) -> (Self, super::live::LiveStreamWriter) {
        Self::live_with_capacity(mime, ext, super::live::DEFAULT_LIVE_CAPACITY)
    }

    /// Like [`MediaStream::live`], with an explicit bounded buffer `capacity` in bytes (clamped
    /// to at least 1 byte).
    pub fn live_with_capacity(
        mime: impl Into<String>,
        ext: impl Into<String>,
        capacity: usize,
    ) -> (Self, super::live::LiveStreamWriter) {
        let buf = super::live::LiveBuffer::new(mime.into(), normalize_ext(ext.into()), capacity);
        let stream = Self {
            id: NEXT_STREAM.fetch_add(1, Ordering::Relaxed),
            stream: Arc::new(super::live::LiveByteStream::new(Arc::clone(&buf))),
            live: Some(super::live::LiveStreamReader::new(Arc::clone(&buf))),
            live_segments: None,
        };
        (stream, super::live::LiveStreamWriter::new(buf))
    }

    /// Creates a bounded, segment-based live media stream (8-segment / 64 MiB default sliding
    /// window) and its [`LiveSegmentWriter`](super::LiveSegmentWriter) producer handle.
    ///
    /// Pass an optional initialization segment (such as an fMP4 `ftyp` + `moov` header; it can
    /// also be supplied later via [`LiveSegmentWriter::set_init`](super::LiveSegmentWriter::set_init)
    /// before pushing the first media segment) and push discrete, timed fMP4 or MPEG-TS segments
    /// as they arrive from an app-owned demuxer or transmuxer. Live players report
    /// `duration() == None`, treat `seek`, `seek_fast`, `step`, and `set_looping` as no-ops, and
    /// do not restart after [`PlayerState::Ended`](super::PlayerState::Ended).
    ///
    /// Platform support:
    /// - **macOS and iOS (AVFoundation):** served through a synthetic in-memory live HLS playlist
    ///   (`rune-hls://<id>/playlist.m3u8`) via `AVAssetResourceLoaderDelegate` with no loopback
    ///   socket or temporary file. Calling [`LiveSegmentWriter::finish`](super::LiveSegmentWriter::finish)
    ///   (or dropping the writer) appends `#EXT-X-ENDLIST`.
    /// - **Linux and Windows:** fail immediately in `PlayerState::Failed`; use
    ///   [`MediaStream::live`] for sequential app-fed byte streams on those platforms.
    /// - **Android (`MediaExtractor`, API 23+):** supports
    ///   [`LiveSegmentFormat::MpegTs`](super::LiveSegmentFormat::MpegTs) by streaming the optional
    ///   init segment and media segments sequentially through a bounded 4 MiB `MediaDataSource`
    ///   window (no loopback socket or temporary file).
    ///   [`LiveSegmentFormat::Fmp4`](super::LiveSegmentFormat::Fmp4) fails immediately in
    ///   `PlayerState::Failed` because neither `MediaExtractor` nor framework `MediaPlayer` HLS
    ///   supports streaming fMP4 without a bundled demuxer.
    /// - **Web:** fails immediately in `PlayerState::Failed` (use `Player::web_custom` /
    ///   `Player::web_media_stream`).
    ///
    /// Synchronous metadata probing ([`probe_media`](super::probe_media)), thumbnails, and
    /// headless virtual-clock stills reject live segment streams immediately instead of blocking.
    pub fn live_segments(
        format: super::live_segments::LiveSegmentFormat,
        init: Option<Arc<[u8]>>,
    ) -> (Self, super::live_segments::LiveSegmentWriter) {
        Self::live_segments_with_capacity(
            format,
            init,
            super::live_segments::DEFAULT_LIVE_SEGMENT_CAPACITY,
        )
    }

    /// Like [`MediaStream::live_segments`], with an explicit sliding-window `max_segments`
    /// capacity (clamped to at least 1 segment; total buffered segment bytes remain capped at
    /// 64 MiB, always allowing one segment when the window is empty).
    pub fn live_segments_with_capacity(
        format: super::live_segments::LiveSegmentFormat,
        init: Option<Arc<[u8]>>,
        max_segments: usize,
    ) -> (Self, super::live_segments::LiveSegmentWriter) {
        let buf = super::live_segments::LiveSegmentBuffer::new(
            format,
            init,
            max_segments,
            super::live_segments::DEFAULT_LIVE_SEGMENT_MAX_BYTES,
        );
        let stream = Self {
            id: NEXT_STREAM.fetch_add(1, Ordering::Relaxed),
            stream: Arc::new(super::live_segments::LiveSegmentByteStream::new(format)),
            live: None,
            live_segments: Some(super::live_segments::LiveSegmentReader::new(Arc::clone(&buf))),
        };
        (stream, super::live_segments::LiveSegmentWriter::new(buf))
    }

    /// Whether this handle is an appendable, unknown-length live stream created by
    /// [`MediaStream::live`], [`MediaStream::live_with_capacity`],
    /// [`MediaStream::live_segments`], or [`MediaStream::live_segments_with_capacity`].
    pub fn is_live(&self) -> bool {
        self.live.is_some() || self.live_segments.is_some()
    }

    /// Whether this handle is a segment-based live stream created by
    /// [`MediaStream::live_segments`] or [`MediaStream::live_segments_with_capacity`].
    pub fn is_live_segments(&self) -> bool {
        self.live_segments.is_some()
    }

    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            test
        )),
        allow(dead_code)
    )]
    pub(super) fn live_segments_reader(&self) -> Option<&super::live_segments::LiveSegmentReader> {
        self.live_segments.as_ref()
    }

    #[cfg_attr(
        not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)),
        allow(dead_code)
    )]
    pub(crate) fn read_live(&self, dst: &mut [u8], cancel: &ReadCancel) -> io::Result<usize> {
        match &self.live {
            Some(reader) => reader.read(dst, cancel),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "media stream is not live")),
        }
    }

    #[cfg_attr(not(any(all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
    pub(crate) fn try_read_live(&self, dst: &mut [u8]) -> io::Result<usize> {
        match &self.live {
            Some(reader) => reader.try_read(dst),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "media stream is not live")),
        }
    }

    #[cfg_attr(not(any(all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
    pub(crate) fn is_live_eof(&self) -> bool {
        self.live.as_ref().is_some_and(super::live::LiveStreamReader::is_eof)
    }

    /// A handle over an owned byte slice, described by its `mime` type hint and `ext`ension.
    ///
    /// ```no_run
    /// use rune_media_av::MediaStream;
    /// use std::sync::Arc;
    ///
    /// let bytes: Arc<[u8]> = Arc::from(std::fs::read("clip.mp4").unwrap());
    /// let stream = MediaStream::from_bytes(bytes, "video/mp4", "mp4");
    /// assert_eq!(stream.ext(), "mp4");
    /// ```
    pub fn from_bytes(bytes: Arc<[u8]>, mime: impl Into<String>, ext: impl Into<String>) -> Self {
        Self::new(Arc::new(MemoryStream { bytes, mime: mime.into(), ext: normalize_ext(ext.into()) }))
    }

    /// This handle's stable identity: unique per construction, shared by clones.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Total byte length of the stream.
    pub fn len(&self) -> u64 {
        self.stream.len()
    }

    /// Whether the stream holds no bytes.
    pub fn is_empty(&self) -> bool {
        self.stream.is_empty()
    }

    /// The stream's MIME type hint.
    pub fn mime(&self) -> &str {
        self.stream.mime()
    }

    /// The stream's lowercase container extension.
    pub fn ext(&self) -> &str {
        self.stream.ext()
    }

    /// Reads up to `dst.len()` bytes starting at `offset`, returning 0 at or past EOF.
    pub fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        self.stream.read_at(offset, dst)
    }

    /// Reads up to `dst.len()` bytes starting at `offset`, aborting with
    /// [`io::ErrorKind::Interrupted`] when `cancel` fires (see
    /// [`ByteStream::read_at_cancellable`]).
    pub fn read_at_cancellable(
        &self,
        offset: u64,
        dst: &mut [u8],
        cancel: &ReadCancel,
    ) -> io::Result<usize> {
        self.stream.read_at_cancellable(offset, dst, cancel)
    }

    /// The whole stream.
    #[cfg_attr(not(any(all(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media")), feature = "ogg-audio"), all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))), allow(dead_code))]
    pub(crate) fn read_to_end(&self) -> io::Result<Vec<u8>> {
        let len = self.len();
        let mut out = vec![0u8; usize::try_from(len).map_err(|_| io::Error::other("media stream is too long"))?];
        let mut at = 0u64;
        while at < len {
            let read = self.read_at(at, &mut out[at as usize..])?;
            if read == 0 {
                break;
            }
            at += read as u64;
        }
        out.truncate(at as usize);
        Ok(out)
    }

    #[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))), allow(dead_code))]
    pub(crate) fn byte_stream(&self) -> &Arc<dyn ByteStream> {
        &self.stream
    }
}

impl From<Arc<dyn ByteStream>> for MediaStream {
    fn from(stream: Arc<dyn ByteStream>) -> Self {
        Self::new(stream)
    }
}

impl std::fmt::Debug for MediaStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaStream")
            .field("id", &self.id)
            .field("len", &self.len())
            .field("mime", &self.mime())
            .field("ext", &self.ext())
            .finish()
    }
}

impl PartialEq for MediaStream {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for MediaStream {}

/// An owned byte slice behind [`MediaStream::from_bytes`].
struct MemoryStream {
    bytes: Arc<[u8]>,
    mime: String,
    ext: String,
}

impl ByteStream for MemoryStream {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn mime(&self) -> &str {
        &self.mime
    }

    fn ext(&self) -> &str {
        &self.ext
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(self.bytes.len());
        if start == self.bytes.len() {
            return Ok(0);
        }
        let len = dst.len().min(self.bytes.len() - start);
        dst[..len].copy_from_slice(&self.bytes[start..start + len]);
        Ok(len)
    }
}

fn normalize_ext(mut ext: String) -> String {
    let trimmed = ext.trim().trim_start_matches('.');
    if trimmed.len() == ext.len() {
        ext.make_ascii_lowercase();
        ext
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Where media comes from. Strings containing `://` are URLs; anything else is a file path.
///
/// Local file sources ([`MediaSource::File`] and `file:` URLs) open strictly as self-contained
/// local media files: macOS forbids external references (`AVAssetReferenceRestrictions::ForbidAll`),
/// and Windows requires a plain local disk path with a direct media container extension and
/// resolves it from a local byte stream without wildcard handler fallback. Network `http(s)://`
/// URLs keep URL resolution unchanged.
///
/// [`MediaSource::Stream`] plays bytes already in memory ([`Player::stream`],
/// [`Player::audio_stream`]) without a temporary file on any platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaSource {
    File(PathBuf),
    Url(String),
    /// In-memory media described by a [`MediaStream`].
    Stream(MediaStream),
}

impl MediaSource {
    /// Whether this source is an appendable live [`MediaStream`].
    pub(crate) fn is_live(&self) -> bool {
        matches!(self, Self::Stream(stream) if stream.is_live())
    }

    /// Whether this source is a segment-based live [`MediaStream`].
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            test
        )),
        allow(dead_code)
    )]
    pub(crate) fn is_live_segments(&self) -> bool {
        matches!(self, Self::Stream(stream) if stream.is_live_segments())
    }
}

impl From<&str> for MediaSource {
    fn from(s: &str) -> Self {
        if s.contains("://") { Self::Url(s.into()) } else { Self::File(s.into()) }
    }
}
impl From<String> for MediaSource {
    fn from(s: String) -> Self {
        if s.contains("://") { Self::Url(s) } else { Self::File(s.into()) }
    }
}
impl From<PathBuf> for MediaSource {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}
impl From<&Path> for MediaSource {
    fn from(path: &Path) -> Self {
        Self::File(path.into())
    }
}
impl From<MediaStream> for MediaSource {
    fn from(stream: MediaStream) -> Self {
        Self::Stream(stream)
    }
}

/// One leg (video or audio) passed to [`Player::tracks`], carrying its own [`MediaSource`] and
/// optional HTTP request headers.
///
/// Convert from a path, URL, [`MediaSource`], [`MediaStream`], or [`MediaRequest`] (for per-leg
/// authentication headers). Header values never appear in `Debug` output or logs.
#[derive(Clone)]
pub struct TrackSource {
    pub(super) source: MediaSource,
    pub(super) headers: Vec<(String, String)>,
}

impl TrackSource {
    /// The underlying [`MediaSource`] for this leg.
    pub fn source(&self) -> &MediaSource {
        &self.source
    }
}

impl std::fmt::Debug for TrackSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("TrackSource")
            .field("source", &self.source)
            .field("headers", &names)
            .finish()
    }
}

impl From<MediaSource> for TrackSource {
    fn from(source: MediaSource) -> Self {
        Self { source, headers: Vec::new() }
    }
}
impl From<MediaRequest> for TrackSource {
    fn from(req: MediaRequest) -> Self {
        Self { source: MediaSource::Url(req.url), headers: req.headers }
    }
}
impl From<MediaStream> for TrackSource {
    fn from(stream: MediaStream) -> Self {
        Self::from(MediaSource::Stream(stream))
    }
}
impl From<&str> for TrackSource {
    fn from(s: &str) -> Self {
        Self::from(MediaSource::from(s))
    }
}
impl From<String> for TrackSource {
    fn from(s: String) -> Self {
        Self::from(MediaSource::from(s))
    }
}
impl From<PathBuf> for TrackSource {
    fn from(path: PathBuf) -> Self {
        Self::from(MediaSource::File(path))
    }
}
impl From<&Path> for TrackSource {
    fn from(path: &Path) -> Self {
        Self::from(MediaSource::File(path.into()))
    }
}

/// A media URL with HTTP request headers, for clips behind authentication. Build it with
/// [`Player::request`], then make the player with [`audio`](Self::audio) or
/// [`video`](Self::video). Every request the player makes for the clip sends the headers.
/// Header values never appear in `Debug` output or logs. On the web, a request with headers
/// produces a failed player: HTML media elements cannot send custom headers.
///
/// ```no_run
/// let token = "…";
/// let clip = rune_media_av::Player::request("https://example.com/media/clip.m4a")
///     .header("Authorization", format!("Bearer {token}"))
///     .audio();
/// clip.play();
/// ```
#[derive(Clone)]
pub struct MediaRequest {
    url: String,
    headers: Vec<(String, String)>,
}

impl std::fmt::Debug for MediaRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("MediaRequest").field("url", &self.url).field("headers", &names).finish()
    }
}

pub(super) fn set_header(headers: &mut Vec<(String, String)>, name: impl Into<String>, value: impl Into<String>) {
    let (name, value) = (name.into(), value.into());
    headers.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
    headers.push((name, value));
}

impl MediaRequest {
    /// A request for `url` with no headers yet.
    pub(super) fn new(url: impl Into<String>) -> Self {
        Self { url: url.into(), headers: Vec::new() }
    }
    /// Adds a header sent with every request for the clip. A repeated name replaces the earlier
    /// value.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        set_header(&mut self.headers, name, value);
        self
    }
    /// An audio clip, as [`Player::audio`].
    pub fn audio(self) -> Player {
        Player::create(MediaSource::Url(self.url), Kind::Audio, self.headers, false)
    }
    /// A video, muted, as [`Player::url`].
    pub fn video(self) -> Player {
        Player::create(MediaSource::Url(self.url), Kind::Video, self.headers, false)
    }
    /// A video-only player (no audio track opened or routed), permanently muted, as
    /// [`Player::video_only`].
    pub fn video_only(self) -> Player {
        Player::create(MediaSource::Url(self.url), Kind::Video, self.headers, true)
    }
    /// Starts a [`ThumbnailRequest`] for this URL, carrying the configured request headers.
    ///
    /// ```no_run
    /// let strip = rune_media_av::Player::request("https://example.com/clip.mp4")
    ///     .header("Authorization", "Bearer token")
    ///     .thumbnails()
    ///     .times([0.0, 2.0])
    ///     .start();
    /// assert_eq!(strip.len(), 2);
    /// ```
    pub fn thumbnails(self) -> ThumbnailRequest {
        ThumbnailRequest::with_headers(MediaSource::Url(self.url), self.headers)
    }
    /// Synchronously probes container metadata for this URL, sending the configured request
    /// headers without creating a [`Player`].
    ///
    /// Returns an error on Windows when headers are non-empty (Media Foundation's network source
    /// does not accept custom headers), and on platforms without a metadata probe backend.
    ///
    /// ```no_run
    /// let info = rune_media_av::Player::request("https://example.com/clip.mp4")
    ///     .header("Authorization", "Bearer token")
    ///     .probe()?;
    /// # let _ = info;
    /// # Ok::<(), String>(())
    /// ```
    pub fn probe(self) -> Result<super::MediaInfo, String> {
        super::probe::probe_with_headers(&MediaSource::Url(self.url), &self.headers)
    }
}

/// Returns `true` when `source` looks like an HLS playlist URL or local `.m3u8` path.
///
/// Strips query (`?`) and fragment (`#`) suffixes before checking the final path segment for an
/// ASCII case-insensitive `.m3u8` extension, while rejecting control characters and bare
/// hostnames ending in `.m3u8` (for example `https://example.m3u8`).
#[cfg_attr(
    not(any(
        target_os = "android",
        all(target_os = "windows", feature = "windows-media"),
        test,
    )),
    allow(dead_code)
)]
pub(crate) fn looks_like_hls_url(source: &str) -> bool {
    if source.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
        return false;
    }
    let trimmed = source.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x1F || b == 0x7F) {
        return false;
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);

    let path = if let Some((scheme, rest)) = without_query.split_once("://") {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            let Some((_, path_part)) = rest.split_once('/') else {
                return false;
            };
            path_part
        } else if scheme.eq_ignore_ascii_case("file") || scheme.eq_ignore_ascii_case("content") {
            rest
        } else {
            return false;
        }
    } else {
        without_query
    };

    let segment = path.rsplit(['/', '\\']).next().unwrap_or("");
    let segment = segment.split(';').next().unwrap_or(segment);
    segment.len() > 5
        && segment
            .get(segment.len() - 5..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".m3u8"))
}