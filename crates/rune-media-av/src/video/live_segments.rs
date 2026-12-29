//! Bounded, segment-based live media input ([`MediaStream::live_segments`]).
//!
//! Apps that own their own demuxer or transmuxer push an optional initialization segment and
//! discrete, timed fMP4 or MPEG-TS media segments into a [`LiveSegmentWriter`]. On macOS and iOS,
//! `AVAssetResourceLoader` serves those segments from a synthetic in-memory HLS playlist
//! (`rune-hls://<id>/playlist.m3u8`) with no loopback socket, temporary file, or manifest parser.

#![cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        test
    )),
    allow(dead_code)
)]

use super::live::LiveStreamError;
use super::source::{ByteStream, ReadCancel};
use crate::lock::lock;
use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Default maximum number of media segments retained in the sliding window before
/// [`LiveSegmentWriter::push`] blocks on unconsumed segments.
pub(super) const DEFAULT_LIVE_SEGMENT_CAPACITY: usize = 8;

/// Default maximum total media-segment payload bytes retained in the sliding window (64 MiB).
///
/// A single segment larger than this limit is still accepted once the window is empty so a
/// producer cannot deadlock on an oversized keyframe segment.
pub(super) const DEFAULT_LIVE_SEGMENT_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Custom URI scheme routed to Rune's in-memory HLS `AVAssetResourceLoaderDelegate`.
pub(super) const HLS_SCHEME: &str = "rune-hls";

/// Poll interval while waiting for the first segment on a playlist request so per-request
/// `AVAssetResourceLoadingRequest::isCancelled` is noticed even on a serial delegate queue.
const PLAYLIST_WAIT_POLL: Duration = Duration::from_millis(100);

/// Container format of discrete media segments fed to
/// [`MediaStream::live_segments`](super::MediaStream::live_segments).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiveSegmentFormat {
    /// Fragmented MP4 / CMAF media segments (`.m4s`), normally paired with an initialization
    /// segment (`ftyp` + `moov`) emitted as `#EXT-X-MAP`.
    Fmp4,
    /// Self-contained MPEG-2 Transport Stream media segments (`.ts`).
    MpegTs,
}

impl LiveSegmentFormat {
    /// MIME type hint exposed by [`MediaStream::mime`](super::MediaStream::mime).
    pub(super) const fn mime(self) -> &'static str {
        match self {
            Self::Fmp4 => "video/mp4",
            Self::MpegTs => "video/mp2t",
        }
    }

    /// Lowercase container extension exposed by [`MediaStream::ext`](super::MediaStream::ext).
    pub(super) const fn ext(self) -> &'static str {
        match self {
            Self::Fmp4 => "mp4",
            Self::MpegTs => "ts",
        }
    }

    pub(super) const fn init_filename(self) -> &'static str {
        match self {
            Self::Fmp4 => "init.mp4",
            Self::MpegTs => "init.ts",
        }
    }

    pub(super) const fn segment_suffix(self) -> &'static str {
        match self {
            Self::Fmp4 => ".m4s",
            Self::MpegTs => ".ts",
        }
    }

}

/// Validated resource identifier addressed by a synthetic `rune-hls://` URI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HlsResource {
    Playlist,
    Init,
    Segment(u64),
}

/// Builds the canonical synthetic playlist URI for `stream_id`.
pub(super) fn playlist_url(stream_id: u64) -> String {
    format!("{HLS_SCHEME}://{stream_id}/playlist.m3u8")
}

/// Encodes `bytes` as a single-allocation RFC 2397 `data:<mime>;base64,<payload>` URI.
pub(super) fn encode_data_uri(mime: &str, bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let encoded_len = bytes.len().div_ceil(3) * 4;
    let mut out = String::with_capacity(5 + mime.len() + 8 + encoded_len);
    out.push_str("data:");
    out.push_str(mime);
    out.push_str(";base64,");
    let chunks = bytes.chunks_exact(3);
    let rem = chunks.remainder();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match rem {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push_str("==");
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Strictly parses a synthetic `rune-hls://<expected_id>/<resource>` URI.
///
/// Rejects foreign schemes, mismatched stream IDs, userinfo, ports, query strings, fragments,
/// percent-encoding, extra path separators, dot segments, leading zeros, and extensions that do
/// not match `format`.
pub(super) fn parse_hls_uri(
    uri: &str,
    expected_id: u64,
    format: LiveSegmentFormat,
) -> Option<HlsResource> {
    let rest = uri.strip_prefix("rune-hls://")?;
    let (host, name) = rest.split_once('/')?;
    if parse_canonical_u64(host)? != expected_id {
        return None;
    }
    if name == "playlist.m3u8" {
        return Some(HlsResource::Playlist);
    }
    if name == format.init_filename() {
        return Some(HlsResource::Init);
    }
    let seq_str = name.strip_prefix("seg-")?.strip_suffix(format.segment_suffix())?;
    parse_canonical_u64(seq_str).map(HlsResource::Segment)
}

fn parse_canonical_u64(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    s.parse::<u64>().ok()
}

struct SegmentEntry {
    seq: u64,
    bytes: Arc<[u8]>,
    duration: Duration,
    served: bool,
}

struct SegmentState {
    init: Option<Arc<[u8]>>,
    segments: VecDeque<SegmentEntry>,
    buffered_bytes: usize,
    next_seq: u64,
    highest_served_seq: Option<u64>,
    target_duration_secs: u64,
    finished: bool,
    cancelled: bool,
    readers: usize,
}

impl SegmentState {
    fn is_write_closed(&self) -> bool {
        self.finished || self.cancelled || self.readers == 0
    }

    fn is_evictable(&self, entry: &SegmentEntry) -> bool {
        entry.served || self.highest_served_seq.is_some_and(|highest| entry.seq <= highest)
    }

    /// Returns whether `incoming_len` fits after evicting only already-consumed front segments.
    fn can_accept(&self, incoming_len: usize, max_segments: usize, max_bytes: usize) -> bool {
        let mut count = self.segments.len();
        let mut bytes = self.buffered_bytes;
        let fits = |c: usize, b: usize| {
            c < max_segments && (c == 0 || b.saturating_add(incoming_len) <= max_bytes)
        };
        if fits(count, bytes) {
            return true;
        }
        for entry in &self.segments {
            if !self.is_evictable(entry) {
                break;
            }
            count -= 1;
            bytes = bytes.saturating_sub(entry.bytes.len());
            if fits(count, bytes) {
                return true;
            }
        }
        false
    }

    /// Evicts the minimum number of already-consumed front segments needed for `incoming_len`,
    /// returning the retired buffers so callers can drop them outside the mutex.
    fn evict_consumed_for(
        &mut self,
        incoming_len: usize,
        max_segments: usize,
        max_bytes: usize,
    ) -> Vec<Arc<[u8]>> {
        let mut retired = Vec::new();
        while self.segments.len() >= max_segments
            || (!self.segments.is_empty()
                && self.buffered_bytes.saturating_add(incoming_len) > max_bytes)
        {
            let can_pop = self.segments.front().is_some_and(|front| self.is_evictable(front));
            if !can_pop {
                break;
            }
            if let Some(front) = self.segments.pop_front() {
                self.buffered_bytes = self.buffered_bytes.saturating_sub(front.bytes.len());
                retired.push(front.bytes);
            }
        }
        retired
    }

    fn append(&mut self, bytes: Arc<[u8]>, duration: Duration) {
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        let len = bytes.len();
        let ceil_secs = duration.as_secs().saturating_add(u64::from(duration.subsec_nanos() > 0));
        self.target_duration_secs = self.target_duration_secs.max(ceil_secs.max(1));
        self.buffered_bytes = self.buffered_bytes.saturating_add(len);
        self.segments.push_back(SegmentEntry { seq, bytes, duration, served: false });
    }

    fn render_playlist(&self, stream_id: u64, format: LiveSegmentFormat) -> String {
        let version = if format == LiveSegmentFormat::Fmp4 || self.init.is_some() { 7 } else { 3 };
        let target = self.target_duration_secs.max(1);
        let media_seq = self.segments.front().map_or(self.next_seq, |s| s.seq);
        let mut out = String::with_capacity(192 + self.segments.len() * 64);
        out.push_str("#EXTM3U\n");
        writeln!(out, "#EXT-X-VERSION:{version}").ok();
        writeln!(out, "#EXT-X-TARGETDURATION:{target}").ok();
        writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{media_seq}").ok();
        if self.init.is_some() {
            writeln!(
                out,
                "#EXT-X-MAP:URI=\"{HLS_SCHEME}://{stream_id}/{}\"",
                format.init_filename()
            )
            .ok();
        }
        let suffix = format.segment_suffix();
        for seg in &self.segments {
            let secs = seg.duration.as_secs_f64().max(0.001);
            writeln!(out, "#EXTINF:{secs:.3},").ok();
            writeln!(out, "{HLS_SCHEME}://{stream_id}/seg-{}{suffix}", seg.seq).ok();
        }
        if self.finished {
            out.push_str("#EXT-X-ENDLIST\n");
        }
        out
    }

    fn drain_all(&mut self) -> (Option<Arc<[u8]>>, VecDeque<SegmentEntry>) {
        self.buffered_bytes = 0;
        (self.init.take(), std::mem::take(&mut self.segments))
    }
}

pub(super) struct LiveSegmentBuffer {
    state: Mutex<SegmentState>,
    not_empty: Condvar,
    not_full: Condvar,
    format: LiveSegmentFormat,
    max_segments: usize,
    max_bytes: usize,
}

impl LiveSegmentBuffer {
    pub(super) fn new(
        format: LiveSegmentFormat,
        init: Option<Arc<[u8]>>,
        max_segments: usize,
        max_bytes: usize,
    ) -> Arc<Self> {
        let max_segments = max_segments.max(1);
        let max_bytes = max_bytes.max(1);
        let init = init.filter(|bytes| !bytes.is_empty());
        Arc::new(Self {
            state: Mutex::new(SegmentState {
                init,
                segments: VecDeque::with_capacity(max_segments.min(16)),
                buffered_bytes: 0,
                next_seq: 0,
                highest_served_seq: None,
                target_duration_secs: 0,
                finished: false,
                cancelled: false,
                readers: 1,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            format,
            max_segments,
            max_bytes,
        })
    }

    fn wait_playlist(
        self: &Arc<Self>,
        stream_id: u64,
        cancel: &ReadCancel,
        is_request_cancelled: impl Fn() -> bool,
    ) -> io::Result<String> {
        // Register before locking `state` so an already-cancelled token never deadlocks when
        // running its callback inline, and acquire `state` inside the callback to avoid a lost
        // wakeup between checking `is_cancelled()` and waiting on `not_empty`.
        let wake = Arc::clone(self);
        let _guard = cancel.on_cancel(move || {
            let _state = lock(&wake.state);
            wake.not_empty.notify_all();
        });
        let mut state = lock(&self.state);
        loop {
            if cancel.is_cancelled() || is_request_cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if state.cancelled {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "live segment stream was cancelled",
                ));
            }
            if !state.segments.is_empty() {
                return Ok(state.render_playlist(stream_id, self.format));
            }
            if state.finished {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "live segment stream ended without any segments",
                ));
            }
            state = self
                .not_empty
                .wait_timeout(state, PLAYLIST_WAIT_POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    fn wait_next_segment(
        self: &Arc<Self>,
        min_seq: u64,
        cancel: &ReadCancel,
    ) -> io::Result<Option<(u64, Arc<[u8]>)>> {
        let wake = Arc::clone(self);
        let _guard = cancel.on_cancel(move || {
            let _state = lock(&wake.state);
            wake.not_empty.notify_all();
        });
        let mut state = lock(&self.state);
        loop {
            if cancel.is_cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if state.cancelled {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "live segment stream was cancelled",
                ));
            }
            if let Some(entry) = state.segments.iter().find(|entry| entry.seq >= min_seq) {
                return Ok(Some((entry.seq, Arc::clone(&entry.bytes))));
            }
            if state.finished {
                return Ok(None);
            }
            state = self.not_empty.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn init_bytes(&self) -> io::Result<Arc<[u8]>> {
        let state = lock(&self.state);
        if state.cancelled {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "live segment stream was cancelled",
            ));
        }
        state
            .init
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "live stream has no init segment"))
    }

    fn segment_bytes(&self, seq: u64) -> io::Result<Arc<[u8]>> {
        let state = lock(&self.state);
        if state.cancelled {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "live segment stream was cancelled",
            ));
        }
        state
            .segments
            .iter()
            .find(|entry| entry.seq == seq)
            .map(|entry| Arc::clone(&entry.bytes))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("live segment {seq} is unavailable"))
            })
    }

    fn mark_segment_served(&self, seq: u64) {
        let mut state = lock(&self.state);
        let mut changed = false;
        if let Some(entry) = state.segments.iter_mut().find(|entry| entry.seq == seq)
            && !entry.served
        {
            entry.served = true;
            changed = true;
        }
        if state.highest_served_seq.is_none_or(|prev| seq > prev) {
            state.highest_served_seq = Some(seq);
            changed = true;
        }
        drop(state);
        if changed {
            self.not_full.notify_all();
        }
    }

    fn finish(&self) {
        let mut state = lock(&self.state);
        if state.finished {
            return;
        }
        state.finished = true;
        drop(state);
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }

    fn cancel(&self) {
        let mut state = lock(&self.state);
        if state.cancelled {
            return;
        }
        state.cancelled = true;
        let retired = state.drain_all();
        drop(state);
        drop(retired);
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }
}

/// Reader-side reference count guard attached to a segment-based live
/// [`MediaStream`](super::MediaStream).
///
/// When the last cloned reader drops (for example after the [`Player`](super::Player) closes),
/// buffered segments and the init segment are released and any blocked
/// [`LiveSegmentWriter::push`] wakes with [`LiveStreamError::Closed`].
pub(super) struct LiveSegmentReader {
    inner: Arc<LiveSegmentBuffer>,
}

impl LiveSegmentReader {
    pub(super) fn new(inner: Arc<LiveSegmentBuffer>) -> Self {
        Self { inner }
    }

    pub(super) fn format(&self) -> LiveSegmentFormat {
        self.inner.format
    }

    pub(super) fn wait_playlist(
        &self,
        stream_id: u64,
        cancel: &ReadCancel,
        is_request_cancelled: impl Fn() -> bool,
    ) -> io::Result<String> {
        self.inner.wait_playlist(stream_id, cancel, is_request_cancelled)
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(super) fn wait_next_segment(
        &self,
        min_seq: u64,
        cancel: &ReadCancel,
    ) -> io::Result<Option<(u64, Arc<[u8]>)>> {
        self.inner.wait_next_segment(min_seq, cancel)
    }

    pub(super) fn init_bytes(&self) -> io::Result<Arc<[u8]>> {
        self.inner.init_bytes()
    }

    pub(super) fn segment_bytes(&self, seq: u64) -> io::Result<Arc<[u8]>> {
        self.inner.segment_bytes(seq)
    }

    pub(super) fn mark_segment_served(&self, seq: u64) {
        self.inner.mark_segment_served(seq);
    }
}

impl Clone for LiveSegmentReader {
    fn clone(&self) -> Self {
        let mut state = lock(&self.inner.state);
        state.readers = state.readers.saturating_add(1);
        drop(state);
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl Drop for LiveSegmentReader {
    fn drop(&mut self) {
        let mut state = lock(&self.inner.state);
        state.readers = state.readers.saturating_sub(1);
        let closed = state.readers == 0;
        let retired = closed.then(|| state.drain_all());
        drop(state);
        drop(retired);
        if closed {
            self.inner.not_empty.notify_all();
            self.inner.not_full.notify_all();
        }
    }
}

/// [`ByteStream`] metadata adapter backing a segment-based live
/// [`MediaStream`](super::MediaStream).
pub(super) struct LiveSegmentByteStream {
    format: LiveSegmentFormat,
}

impl LiveSegmentByteStream {
    pub(super) fn new(format: LiveSegmentFormat) -> Self {
        Self { format }
    }
}

impl ByteStream for LiveSegmentByteStream {
    fn len(&self) -> u64 {
        0
    }

    fn is_empty(&self) -> bool {
        false
    }

    fn mime(&self) -> &str {
        self.format.mime()
    }

    fn ext(&self) -> &str {
        self.format.ext()
    }

    fn read_at(&self, _offset: u64, _dst: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "segment-based live media streams are served as discrete segments, not raw byte offsets",
        ))
    }
}

/// Producer handle returned by [`MediaStream::live_segments`](super::MediaStream::live_segments)
/// and
/// [`MediaStream::live_segments_with_capacity`](super::MediaStream::live_segments_with_capacity).
///
/// Push discrete, timed fMP4 or MPEG-TS media segments as they arrive from an app-owned demuxer or
/// transmuxer. Segments remain in a bounded sliding window until consumed and displaced by newer
/// segments. Dropping the writer cleanly signals end-of-stream (equivalent to
/// [`finish`](Self::finish)), appending `#EXT-X-ENDLIST` to the synthetic HLS playlist while
/// keeping already-buffered segments readable.
pub struct LiveSegmentWriter {
    inner: Arc<LiveSegmentBuffer>,
}

impl LiveSegmentWriter {
    pub(super) fn new(inner: Arc<LiveSegmentBuffer>) -> Self {
        Self { inner }
    }

    /// Sets or replaces the initialization segment (for example an fMP4 `ftyp` + `moov` header)
    /// when it becomes available after constructing the stream.
    ///
    /// Call this before pushing the first media segment so the initial playlist emits
    /// `#EXT-X-MAP`. Empty slices are ignored.
    pub fn set_init(&self, bytes: impl Into<Arc<[u8]>>) -> Result<(), LiveStreamError> {
        self.set_init_inner(bytes.into())
    }

    fn set_init_inner(&self, bytes: Arc<[u8]>) -> Result<(), LiveStreamError> {
        let mut state = lock(&self.inner.state);
        if state.is_write_closed() {
            return Err(LiveStreamError::Closed);
        }
        let prev = if bytes.is_empty() { None } else { state.init.replace(bytes) };
        drop(state);
        drop(prev);
        Ok(())
    }

    /// Appends one discrete media segment with its nominal `duration`, blocking when the sliding
    /// window is full of unconsumed segments until the player finishes reading an older segment or
    /// the stream closes.
    ///
    /// Already-consumed segments at the front of the window (and any older segments skipped when
    /// the player starts near the live edge) are evicted automatically to make room. Empty slices
    /// are ignored after checking whether the stream is still open.
    pub fn push(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        duration: Duration,
    ) -> Result<(), LiveStreamError> {
        self.push_inner(bytes.into(), duration)
    }

    fn push_inner(&self, bytes: Arc<[u8]>, duration: Duration) -> Result<(), LiveStreamError> {
        if bytes.is_empty() {
            return if lock(&self.inner.state).is_write_closed() {
                Err(LiveStreamError::Closed)
            } else {
                Ok(())
            };
        }
        let incoming = bytes.len();
        let mut state = lock(&self.inner.state);
        while !state.is_write_closed()
            && !state.can_accept(incoming, self.inner.max_segments, self.inner.max_bytes)
        {
            state = self.inner.not_full.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.is_write_closed() {
            return Err(LiveStreamError::Closed);
        }
        let retired =
            state.evict_consumed_for(incoming, self.inner.max_segments, self.inner.max_bytes);
        state.append(bytes, duration);
        drop(state);
        drop(retired);
        self.inner.not_empty.notify_all();
        Ok(())
    }

    /// Appends one discrete media segment without blocking.
    ///
    /// Returns [`LiveStreamError::Full`] when the sliding window is full of unconsumed segments,
    /// and [`LiveStreamError::Closed`] once the stream is finished, cancelled, or has no remaining
    /// readers. Empty slices are ignored after checking whether the stream is still open.
    pub fn try_push(
        &self,
        bytes: impl Into<Arc<[u8]>>,
        duration: Duration,
    ) -> Result<(), LiveStreamError> {
        self.try_push_inner(bytes.into(), duration)
    }

    fn try_push_inner(&self, bytes: Arc<[u8]>, duration: Duration) -> Result<(), LiveStreamError> {
        let mut state = lock(&self.inner.state);
        if state.is_write_closed() {
            return Err(LiveStreamError::Closed);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let incoming = bytes.len();
        if !state.can_accept(incoming, self.inner.max_segments, self.inner.max_bytes) {
            return Err(LiveStreamError::Full);
        }
        let retired =
            state.evict_consumed_for(incoming, self.inner.max_segments, self.inner.max_bytes);
        state.append(bytes, duration);
        drop(state);
        drop(retired);
        self.inner.not_empty.notify_all();
        Ok(())
    }

    /// Signals clean end-of-stream. Already-buffered segments remain readable, the synthetic HLS
    /// playlist appends `#EXT-X-ENDLIST`, and subsequent writes return [`LiveStreamError::Closed`].
    pub fn finish(&self) {
        self.inner.finish();
    }

    /// Aborts the stream immediately, discarding buffered segments and the init segment and waking
    /// any blocked reader or writer with an error.
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// Whether the stream is finished, cancelled, or has no remaining readers.
    pub fn is_closed(&self) -> bool {
        lock(&self.inner.state).is_write_closed()
    }

    /// Number of media segments currently retained in the sliding window.
    pub fn buffered_segments(&self) -> usize {
        lock(&self.inner.state).segments.len()
    }

    /// Total media-segment payload bytes currently retained in the sliding window.
    pub fn buffered_bytes(&self) -> usize {
        lock(&self.inner.state).buffered_bytes
    }

    /// Maximum number of media segments retained in the sliding window.
    pub fn capacity(&self) -> usize {
        self.inner.max_segments
    }

    /// Maximum total media-segment payload bytes retained in the sliding window.
    pub fn max_bytes(&self) -> usize {
        self.inner.max_bytes
    }

    /// Container format of segments accepted by this writer.
    pub fn format(&self) -> LiveSegmentFormat {
        self.inner.format
    }
}

impl Drop for LiveSegmentWriter {
    fn drop(&mut self) {
        self.inner.finish();
    }
}

impl fmt::Debug for LiveSegmentWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock(&self.inner.state);
        f.debug_struct("LiveSegmentWriter")
            .field("format", &self.inner.format)
            .field("buffered_segments", &state.segments.len())
            .field("buffered_bytes", &state.buffered_bytes)
            .field("capacity", &self.inner.max_segments)
            .field("closed", &state.is_write_closed())
            .finish()
    }
}
