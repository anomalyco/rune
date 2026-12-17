//! [`HttpRangeStream`] ([`crate::ByteStream`]) runtime combining bounded chunk caching,
//! seek/lookahead coalescing, partial-read retries, and offline/reconnect resilience.

use super::RemoteError;
use super::cache::{ChunkCache, ChunkCacheStats};
use super::fetch::{HttpRangeConfig, RangeFetcher};
use super::prefetch::SeekCoalescer;
use super::probe::HttpRangeStreamBuilder;
use super::protocol::{ByteRange, ResourceValidators};
use super::state::{RemoteClock, TransportMachine, TransportSnapshot, TransportState};
use super::url::ValidatedUrl;
use crate::lock::lock;
use crate::{ByteStream, MediaSource, MediaStream, Player, ThumbnailRequest};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod reconnect;
mod span;

/// Chunk-cached, reconnecting HTTP `Range` media stream implementing [`ByteStream`].
///
/// Cheap to clone: all clones share the same chunk cache, transport state machine, validators,
/// and cancellation flag so UI code can inspect [`Self::transport_state`] and [`Self::cache_stats`]
/// while [`Player`] or [`crate::Thumbnails`] reads from it on background decoder threads.
#[derive(Clone)]
pub struct HttpRangeStream {
    inner: Arc<StreamInner>,
}

struct StreamInner {
    fetcher: Arc<dyn RangeFetcher>,
    clock: Arc<dyn RemoteClock>,
    config: HttpRangeConfig,
    initial_url: ValidatedUrl,
    total_len: u64,
    mime: String,
    ext: String,
    waker: Option<rune_core::Waker>,
    cancelled: AtomicBool,
    state: Mutex<MutableState>,
}

struct MutableState {
    current_url: ValidatedUrl,
    headers: Vec<(String, String)>,
    validators: ResourceValidators,
    cache: ChunkCache,
    transport: TransportMachine,
    coalescer: SeekCoalescer,
}

impl fmt::Debug for HttpRangeStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let snap = self.transport_snapshot();
        let stats = self.cache_stats();
        f.debug_struct("HttpRangeStream")
            .field("url", &self.inner.initial_url)
            .field("total_len", &self.inner.total_len)
            .field("mime", &self.inner.mime)
            .field("ext", &self.inner.ext)
            .field("transport_state", &snap.state)
            .field("cache_memory_bytes", &stats.memory_bytes)
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl HttpRangeStream {
    /// Starts building an [`HttpRangeStream`] for `url` backed by `fetcher`.
    #[must_use]
    pub fn builder(url: impl Into<String>, fetcher: Arc<dyn RangeFetcher>) -> HttpRangeStreamBuilder {
        HttpRangeStreamBuilder::new(url.into(), fetcher)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_parts(
        fetcher: Arc<dyn RangeFetcher>,
        clock: Arc<dyn RemoteClock>,
        config: HttpRangeConfig,
        initial_url: ValidatedUrl,
        current_url: ValidatedUrl,
        headers: Vec<(String, String)>,
        total_len: u64,
        mime: String,
        ext: String,
        waker: Option<rune_core::Waker>,
        validators: ResourceValidators,
        cache: ChunkCache,
        transport: TransportMachine,
        coalescer: SeekCoalescer,
    ) -> Self {
        let inner = Arc::new(StreamInner {
            fetcher,
            clock,
            config,
            initial_url,
            total_len,
            mime,
            ext,
            waker,
            cancelled: AtomicBool::new(false),
            state: Mutex::new(MutableState {
                current_url,
                headers,
                validators,
                cache,
                transport,
                coalescer,
            }),
        });
        Self { inner }
    }

    /// Wraps this stream in a [`MediaStream`] handle for [`Player::stream`],
    /// [`Player::audio_stream`], [`crate::Thumbnails`], or [`crate::probe_media`].
    #[must_use]
    pub fn media_stream(&self) -> MediaStream {
        MediaStream::new(Arc::new(self.clone()))
    }

    /// Wraps this stream as a [`MediaSource::Stream`].
    #[must_use]
    pub fn media_source(&self) -> MediaSource {
        MediaSource::Stream(self.media_stream())
    }

    /// Creates a video [`Player`] (muted, zero local file copy) backed by this range stream.
    #[must_use]
    pub fn video_player(&self) -> Player {
        Player::stream(self.media_stream())
    }

    /// Creates an audio [`Player`] (unmuted, zero local file copy) backed by this range stream.
    #[must_use]
    pub fn audio_player(&self) -> Player {
        Player::audio_stream(self.media_stream())
    }

    /// Starts a [`ThumbnailRequest`] backed by this range stream.
    #[must_use]
    pub fn thumbnails(&self) -> ThumbnailRequest {
        ThumbnailRequest::new(self.media_source())
    }

    /// Validated initial URL of the stream.
    #[must_use]
    pub fn url(&self) -> &ValidatedUrl {
        &self.inner.initial_url
    }

    /// Current transport state (`Idle`, `Connected`, `Buffering`, `Reconnecting`, `Offline`, or
    /// `Error`).
    #[must_use]
    pub fn transport_state(&self) -> TransportState {
        lock(&self.inner.state).transport.state().clone()
    }

    /// Full snapshot of transport state, retry counters, and fetched byte totals.
    #[must_use]
    pub fn transport_snapshot(&self) -> TransportSnapshot {
        let now_ms = self.inner.clock.now_ms();
        lock(&self.inner.state).transport.snapshot(now_ms)
    }

    /// Snapshot of chunk cache occupancy, hits, misses, and evictions.
    #[must_use]
    pub fn cache_stats(&self) -> ChunkCacheStats {
        lock(&self.inner.state).cache.stats()
    }

    /// Currently pinned entity validators (`ETag`, `Last-Modified`, `Accept-Ranges`).
    #[must_use]
    pub fn validators(&self) -> ResourceValidators {
        lock(&self.inner.state).validators.clone()
    }

    /// Records an explicit seek jump to `byte_offset`, advancing the seek generation so stale
    /// prefetch work is superseded.
    pub fn notify_seek(&self, byte_offset: u64) -> u64 {
        lock(&self.inner.state).coalescer.notify_seek(byte_offset)
    }

    /// Clears all cached chunks (in memory and optional disk spill).
    pub fn clear_cache(&self) {
        lock(&self.inner.state).cache.invalidate_all();
    }

    /// Signals cancellation, aborting any active retry backoff sleep immediately without wedging
    /// decoder threads.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::Release);
        self.wake();
    }

    /// Clears the cancellation flag so the stream can resume serving reads.
    pub fn reset_cancel(&self) {
        self.inner.cancelled.store(false, Ordering::Release);
    }

    /// Returns `true` if [`Self::cancel`] is active.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Proactively fetches and caches missing chunks covering `[offset, offset + len)`, returning
    /// the number of newly cached network bytes.
    pub fn prefetch_range(&self, offset: u64, len: usize) -> Result<usize, RemoteError> {
        if len == 0 || offset >= self.inner.total_len {
            return Ok(0);
        }
        if self.is_cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let chunk_size = self.inner.config.cache.chunk_size;
        let plan = {
            let mut guard = lock(&self.inner.state);
            let st = &mut *guard;
            st.coalescer.plan_read(
                offset,
                len,
                self.inner.total_len,
                chunk_size,
                self.inner.config.max_single_fetch_bytes,
                |idx| st.cache.contains(idx),
            )
        };
        let mut fetched_bytes = 0usize;
        for range in plan.fetch_ranges {
            let current_gen = lock(&self.inner.state).coalescer.generation();
            if current_gen != plan.generation {
                break;
            }
            let span = self.fetch_and_cache_range(range)?;
            fetched_bytes = fetched_bytes.saturating_add(span.bytes.len());
        }
        Ok(fetched_bytes)
    }

    fn wake(&self) {
        if let Some(waker) = &self.inner.waker {
            waker();
        }
    }
}

impl ByteStream for HttpRangeStream {
    fn len(&self) -> u64 {
        self.inner.total_len
    }

    fn mime(&self) -> &str {
        &self.inner.mime
    }

    fn ext(&self) -> &str {
        &self.inner.ext
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() || offset >= self.inner.total_len {
            return Ok(0);
        }

        let chunk_size = self.inner.config.cache.chunk_size;
        let chunk_u64 = chunk_size as u64;
        let target_end = offset.saturating_add(dst.len() as u64).min(self.inner.total_len);
        let target_len = (target_end - offset) as usize;

        let mut cursor = offset;
        let mut written = 0usize;

        while cursor < target_end {
            let chunk_idx = cursor / chunk_u64;
            let chunk_start = chunk_idx * chunk_u64;
            let in_chunk_off = (cursor - chunk_start) as usize;

            let cached = {
                let mut st = lock(&self.inner.state);
                let allow_cache = self.inner.config.cache.stale_while_offline
                    || !st.transport.state().is_offline();
                if allow_cache {
                    let hit = st.cache.get(chunk_idx);
                    if let Some(ref chunk) = hit {
                        let avail = chunk.len().saturating_sub(in_chunk_off);
                        let take = avail.min(target_len - written);
                        st.coalescer.record_cache_hit(cursor, take, chunk_size);
                    }
                    hit
                } else {
                    None
                }
            };

            if let Some(chunk) = cached {
                let avail = chunk.len().saturating_sub(in_chunk_off);
                if avail == 0 {
                    break;
                }
                let take = avail.min(target_len - written);
                dst[written..written + take]
                    .copy_from_slice(&chunk[in_chunk_off..in_chunk_off + take]);
                written += take;
                cursor += take as u64;
                continue;
            }

            if self.is_cancelled() {
                return Err(RemoteError::Cancelled.into_io_error());
            }

            let range = {
                let mut guard = lock(&self.inner.state);
                let st = &mut *guard;
                let plan = st.coalescer.plan_read(
                    cursor,
                    target_len - written,
                    self.inner.total_len,
                    chunk_size,
                    self.inner.config.max_single_fetch_bytes,
                    |idx| st.cache.contains(idx),
                );
                match plan.fetch_ranges.first().copied() {
                    Some(planned) if planned.start() <= cursor && planned.end() >= cursor => {
                        planned
                    }
                    _ => {
                        let single_end =
                            (chunk_start + chunk_u64).min(self.inner.total_len).saturating_sub(1);
                        ByteRange::new(chunk_start, single_end)
                            .map_err(RemoteError::into_io_error)?
                    }
                }
            };

            let fetched =
                self.fetch_and_cache_range(range).map_err(RemoteError::into_io_error)?;
            let copied = copy_overlap(
                fetched.start,
                &fetched.bytes,
                cursor,
                &mut dst[written..target_len],
            );
            if copied == 0 {
                break;
            }
            written += copied;
            cursor += copied as u64;
        }

        Ok(written)
    }
}

impl From<HttpRangeStream> for MediaStream {
    fn from(stream: HttpRangeStream) -> Self {
        stream.media_stream()
    }
}

impl From<HttpRangeStream> for MediaSource {
    fn from(stream: HttpRangeStream) -> Self {
        stream.media_source()
    }
}

struct FetchedSpan {
    start: u64,
    bytes: Vec<u8>,
}

pub(super) fn populate_cache_from_span(cache: &mut ChunkCache, span_start: u64, bytes: &[u8]) {
    let chunk_size = cache.chunk_size();
    let chunk_u64 = chunk_size as u64;
    if chunk_size == 0 || bytes.is_empty() || !span_start.is_multiple_of(chunk_u64) {
        return;
    }
    let first_chunk = span_start / chunk_u64;
    for (idx_offset, slice) in bytes.chunks(chunk_size).enumerate() {
        let chunk_idx = first_chunk.saturating_add(idx_offset as u64);
        let _outcome = cache.insert(chunk_idx, Arc::from(slice));
    }
}

fn copy_overlap(span_start: u64, span_bytes: &[u8], read_offset: u64, dst: &mut [u8]) -> usize {
    if dst.is_empty() || read_offset < span_start {
        return 0;
    }
    let rel = read_offset - span_start;
    let Ok(rel_usize) = usize::try_from(rel) else {
        return 0;
    };
    if rel_usize >= span_bytes.len() {
        return 0;
    }
    let take = (span_bytes.len() - rel_usize).min(dst.len());
    dst[..take].copy_from_slice(&span_bytes[rel_usize..rel_usize + take]);
    take
}
