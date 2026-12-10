//! [`HttpRangeStream`] ([`crate::ByteStream`]) runtime combining bounded chunk caching,
//! seek/lookahead coalescing, partial-read retries, and offline/reconnect resilience.

use super::RemoteError;
use super::cache::{ChunkCache, ChunkCacheStats};
use super::fetch::{
    FetchErrorKind, FetchMethod, HttpRangeConfig, RangeFetcher, StepError,
    fetch_following_redirects, is_retryable_status,
};
use super::prefetch::SeekCoalescer;
use super::probe::HttpRangeStreamBuilder;
use super::protocol::{
    ByteRange, ResourceValidators, ValidatedRangeBody, parse_retry_after_secs,
    validate_range_response,
};
use super::state::{
    ReconnectDecision, RemoteClock, TransportMachine, TransportSnapshot, TransportState,
};
use super::url::ValidatedUrl;
use crate::lock::lock;
use crate::{ByteStream, MediaSource, MediaStream, Player, ThumbnailRequest};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

    /// Probes origin reachability after an offline drop, transitioning [`TransportState`] back to
    /// [`TransportState::Connected`] on success.
    pub fn probe_reconnect(&self) -> Result<TransportState, RemoteError> {
        if self.is_cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let now_ms = self.inner.clock.now_ms();
        let (url, headers, if_range, changed) = {
            let mut st = lock(&self.inner.state);
            let changed = st.transport.begin_reconnect_probe(now_ms);
            (
                st.current_url.clone(),
                st.headers.clone(),
                st.validators.if_range_value().map(str::to_owned),
                changed,
            )
        };
        if changed {
            self.wake();
        }

        let probe_range = if self.inner.total_len > 0 {
            Some(ByteRange::new(0, 0)?)
        } else {
            None
        };
        let method = if probe_range.is_some() { FetchMethod::Get } else { FetchMethod::Head };

        match fetch_following_redirects(
            self.inner.fetcher.as_ref(),
            &self.inner.config,
            method,
            probe_range,
            url,
            headers,
            if_range,
        ) {
            Ok(outcome) => {
                if is_retryable_status(outcome.response.status) {
                    let retry_after = outcome.response.header("retry-after").and_then(|v| {
                        parse_retry_after_secs(v, self.inner.config.reconnect.max_retry_after)
                    });
                    let mut st = lock(&self.inner.state);
                    let cached_avail = st.cache.has_cached_chunks();
                    let _decision = st.transport.on_transient_failure(
                        self.inner.clock.now_ms(),
                        now_ms,
                        1,
                        retry_after,
                        cached_avail,
                    );
                    let state = st.transport.state().clone();
                    drop(st);
                    self.wake();
                    return Ok(state);
                }

                if let Some(range) = probe_range {
                    let (validated, incoming) = validate_range_response(
                        outcome.response.status,
                        &outcome.response.headers,
                        outcome.response.body,
                        range,
                        Some(self.inner.total_len),
                        self.inner.config.max_single_fetch_bytes,
                        self.inner.config.max_full_response_bytes,
                        self.inner.config.require_range_support,
                    )?;
                    let mut st = lock(&self.inner.state);
                    if let Err(mismatch) = st.validators.verify_and_merge(&incoming) {
                        st.cache.invalidate_all();
                        let _changed = st.transport.on_fatal_error(mismatch.to_string());
                        drop(st);
                        self.wake();
                        return Err(mismatch);
                    }
                    let got = match &validated {
                        ValidatedRangeBody::Partial { bytes, .. }
                        | ValidatedRangeBody::Full { bytes } => bytes.len() as u64,
                        ValidatedRangeBody::Unsatisfiable { .. } => 0,
                    };
                    let _changed = st.transport.on_success(got);
                    let state = st.transport.state().clone();
                    drop(st);
                    self.wake();
                    Ok(state)
                } else if outcome.response.status == 200 {
                    let incoming = ResourceValidators::from_headers(&outcome.response.headers);
                    let mut st = lock(&self.inner.state);
                    if let Err(mismatch) = st.validators.verify_and_merge(&incoming) {
                        st.cache.invalidate_all();
                        let _changed = st.transport.on_fatal_error(mismatch.to_string());
                        drop(st);
                        self.wake();
                        return Err(mismatch);
                    }
                    let _changed = st.transport.on_success(0);
                    let state = st.transport.state().clone();
                    drop(st);
                    self.wake();
                    Ok(state)
                } else {
                    Err(RemoteError::HttpStatus { status: outcome.response.status })
                }
            }
            Err(StepError::Fatal(err)) => {
                let err = *err;
                let _changed = lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                self.wake();
                Err(err)
            }
            Err(StepError::Transport(fetch_err)) => {
                let fetch_err = *fetch_err;
                if !fetch_err.retryable {
                    let err = if fetch_err.kind == FetchErrorKind::Cancelled {
                        RemoteError::Cancelled
                    } else {
                        RemoteError::Transport(fetch_err.message)
                    };
                    let _changed =
                        lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                    self.wake();
                    return Err(err);
                }
                let mut st = lock(&self.inner.state);
                let cached_avail = st.cache.has_cached_chunks();
                let _decision = st.transport.on_transient_failure(
                    self.inner.clock.now_ms(),
                    now_ms,
                    1,
                    None,
                    cached_avail,
                );
                let state = st.transport.state().clone();
                drop(st);
                self.wake();
                Ok(state)
            }
        }
    }

    fn wake(&self) {
        if let Some(waker) = &self.inner.waker {
            waker();
        }
    }

    fn fetch_and_cache_range(&self, range: ByteRange) -> Result<FetchedSpan, RemoteError> {
        let max_fetch = self.inner.config.max_single_fetch_bytes as u64;
        if range.len() > max_fetch {
            return Err(RemoteError::PayloadTooLarge { actual: range.len(), limit: max_fetch });
        }

        let total_needed = usize::try_from(range.len())
            .map_err(|_| RemoteError::PayloadTooLarge { actual: range.len(), limit: max_fetch })?;
        let mut assembled = Vec::with_capacity(total_needed);
        let mut cursor = range.start();
        let mut partial_segments: u32 = 0;
        let max_partial_segments: u32 =
            u32::try_from((range.len() / 1024).clamp(16, 256)).unwrap_or(256);
        let mut read_attempt: u32 = 0;
        let read_started_ms = self.inner.clock.now_ms();

        while cursor <= range.end() {
            if self.is_cancelled() {
                return Err(RemoteError::Cancelled);
            }

            let sub_range = ByteRange::new(cursor, range.end())?;
            let (url, headers, if_range, changed) = {
                let mut st = lock(&self.inner.state);
                let changed = st.transport.begin_fetch();
                (
                    st.current_url.clone(),
                    st.headers.clone(),
                    st.validators.if_range_value().map(str::to_owned),
                    changed,
                )
            };
            if changed {
                self.wake();
            }

            let step = fetch_following_redirects(
                self.inner.fetcher.as_ref(),
                &self.inner.config,
                FetchMethod::Get,
                Some(sub_range),
                url,
                headers,
                if_range,
            );

            let transient: Option<(String, Option<Duration>)> = match step {
                Ok(outcome) => {
                    if is_retryable_status(outcome.response.status) {
                        let retry_after = outcome.response.header("retry-after").and_then(|v| {
                            parse_retry_after_secs(v, self.inner.config.reconnect.max_retry_after)
                        });
                        Some((format!("HTTP {}", outcome.response.status), retry_after))
                    } else {
                        let validated_res = validate_range_response(
                            outcome.response.status,
                            &outcome.response.headers,
                            outcome.response.body,
                            sub_range,
                            Some(self.inner.total_len),
                            self.inner.config.max_single_fetch_bytes,
                            self.inner.config.max_full_response_bytes,
                            self.inner.config.require_range_support,
                        );
                        let (validated, incoming) = match validated_res {
                            Ok(pair) => pair,
                            Err(err) => {
                                let mut st = lock(&self.inner.state);
                                if matches!(
                                    err,
                                    RemoteError::ValidatorMismatch { .. }
                                        | RemoteError::SizeMismatch { .. }
                                ) {
                                    st.cache.invalidate_all();
                                }
                                let _changed = st.transport.on_fatal_error(err.to_string());
                                drop(st);
                                self.wake();
                                return Err(err);
                            }
                        };

                        {
                            let mut st = lock(&self.inner.state);
                            if let Err(mismatch) = st.validators.verify_and_merge(&incoming) {
                                st.cache.invalidate_all();
                                let _changed = st.transport.on_fatal_error(mismatch.to_string());
                                drop(st);
                                self.wake();
                                return Err(mismatch);
                            }
                            if let Some(perm_url) = outcome.permanent_url {
                                st.current_url = perm_url;
                                st.headers = outcome.effective_headers;
                            }
                        }

                        match validated {
                            ValidatedRangeBody::Partial { bytes, truncated, .. } => {
                                if bytes.is_empty() {
                                    Some(("empty 206 partial payload".into(), None))
                                } else {
                                    let got = bytes.len() as u64;
                                    assembled.extend_from_slice(&bytes);
                                    cursor = cursor.saturating_add(got);
                                    partial_segments = partial_segments.saturating_add(1);

                                    if truncated {
                                        Some((
                                            "truncated 206 partial response; retrying remainder"
                                                .into(),
                                            None,
                                        ))
                                    } else {
                                        read_attempt = 0;
                                        let changed =
                                            lock(&self.inner.state).transport.on_success(got);
                                        if changed {
                                            self.wake();
                                        }
                                        if cursor <= range.end()
                                            && partial_segments >= max_partial_segments
                                        {
                                            let err = RemoteError::InvalidRange(format!(
                                                "exceeded {max_partial_segments} partial-range segments"
                                            ));
                                            let _changed = lock(&self.inner.state)
                                                .transport
                                                .on_fatal_error(err.to_string());
                                            self.wake();
                                            return Err(err);
                                        }
                                        None
                                    }
                                }
                            }
                            ValidatedRangeBody::Full { bytes } => {
                                let changed = {
                                    let mut st = lock(&self.inner.state);
                                    populate_cache_from_span(&mut st.cache, 0, &bytes);
                                    st.transport.on_success(bytes.len() as u64)
                                };
                                if changed {
                                    self.wake();
                                }
                                return Ok(FetchedSpan { start: 0, bytes });
                            }
                            ValidatedRangeBody::Unsatisfiable { .. } => {
                                let err = RemoteError::InvalidRange(format!(
                                    "server returned 416 Range Not Satisfiable for {sub_range}"
                                ));
                                let _changed = lock(&self.inner.state)
                                    .transport
                                    .on_fatal_error(err.to_string());
                                self.wake();
                                return Err(err);
                            }
                        }
                    }
                }
                Err(StepError::Fatal(err)) => {
                    let err = *err;
                    let _changed =
                        lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                    self.wake();
                    return Err(err);
                }
                Err(StepError::Transport(fetch_err)) => {
                    let fetch_err = *fetch_err;
                    if fetch_err.kind == FetchErrorKind::Cancelled {
                        return Err(RemoteError::Cancelled);
                    }
                    if !fetch_err.retryable {
                        let err = RemoteError::Transport(fetch_err.message);
                        let _changed =
                            lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                        self.wake();
                        return Err(err);
                    }
                    Some((fetch_err.message, None))
                }
            };

            if let Some((reason, retry_after)) = transient {
                read_attempt = read_attempt.saturating_add(1);
                let now_ms = self.inner.clock.now_ms();
                let decision = {
                    let mut st = lock(&self.inner.state);
                    let cached_avail = st.cache.has_cached_chunks();
                    st.transport.on_transient_failure(
                        now_ms,
                        read_started_ms,
                        read_attempt,
                        retry_after,
                        cached_avail,
                    )
                };
                self.wake();

                match decision {
                    ReconnectDecision::Retry { backoff, .. } => {
                        if !self.inner.clock.sleep_cancellable(backoff, &self.inner.cancelled) {
                            return Err(RemoteError::Cancelled);
                        }
                    }
                    ReconnectDecision::GiveUp { offline_elapsed_ms } => {
                        return Err(RemoteError::Offline { reason, offline_elapsed_ms });
                    }
                }
            }
        }

        {
            let mut st = lock(&self.inner.state);
            populate_cache_from_span(&mut st.cache, range.start(), &assembled);
        }

        Ok(FetchedSpan { start: range.start(), bytes: assembled })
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
