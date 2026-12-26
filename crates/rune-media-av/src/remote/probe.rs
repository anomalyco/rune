//! Origin metadata probing (`HEAD` with `GET Range: bytes=0-0` fallback) and
//! [`HttpRangeStreamBuilder`] construction for [`super::HttpRangeStream`].

use super::RemoteError;
use super::cache::{ChunkCache, ChunkCacheConfig};
use super::fetch::{
    FetchErrorKind, FetchMethod, HttpRangeConfig, RangeFetcher, RedirectOutcome, StepError,
    fetch_following_redirects, is_retryable_status,
};
use super::prefetch::{PrefetchConfig, SeekCoalescer};
use super::protocol::{
    ByteRange, ResourceValidators, ValidatedRangeBody, infer_mime_and_ext, parse_content_length,
    parse_retry_after_secs, validate_range_response,
};
use super::state::{
    CancelSignal, ReconnectDecision, ReconnectPolicy, RemoteClock, SystemClock, TransportMachine,
    sleep_with_cancel,
};
use super::stream::{HttpRangeStream, populate_cache_from_span};
use super::url::{
    MAX_VALIDATOR_HEADER_BYTES, UrlPolicy, ValidatedUrl, has_invalid_header_value_bytes,
    validate_custom_header,
};
use std::fmt;
use std::sync::Arc;

/// Builder for [`HttpRangeStream`].
pub struct HttpRangeStreamBuilder {
    url: String,
    fetcher: Arc<dyn RangeFetcher>,
    mime: Option<String>,
    ext: Option<String>,
    total_len: Option<u64>,
    expected_etag: Option<String>,
    headers: Vec<(String, String)>,
    config: HttpRangeConfig,
    clock: Option<Arc<dyn RemoteClock>>,
    waker: Option<rune_core::Waker>,
}

impl fmt::Debug for HttpRangeStreamBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("HttpRangeStreamBuilder")
            .field("url", &self.url)
            .field("mime", &self.mime)
            .field("ext", &self.ext)
            .field("total_len", &self.total_len)
            .field("expected_etag", &self.expected_etag)
            .field("headers", &header_names)
            .field("config", &self.config)
            .finish()
    }
}

impl HttpRangeStreamBuilder {
    pub(super) fn new(url: String, fetcher: Arc<dyn RangeFetcher>) -> Self {
        Self {
            url,
            fetcher,
            mime: None,
            ext: None,
            total_len: None,
            expected_etag: None,
            headers: Vec::new(),
            config: HttpRangeConfig::default(),
            clock: None,
            waker: None,
        }
    }

    /// Overrides the MIME type hint reported by [`crate::ByteStream::mime`].
    #[must_use]
    pub fn mime(mut self, mime: impl Into<String>) -> Self {
        self.mime = Some(mime.into());
        self
    }

    /// Overrides the container extension reported by [`crate::ByteStream::ext`].
    #[must_use]
    pub fn ext(mut self, ext: impl Into<String>) -> Self {
        self.ext = Some(ext.into());
        self
    }

    /// Supplies a known total byte length (e.g. from a content-addressed manifest). When
    /// `probe_on_open` is `false`, skips the initial network probe.
    #[must_use]
    pub fn total_len(mut self, total_len: u64) -> Self {
        self.total_len = Some(total_len);
        self
    }

    /// Pins an expected `ETag` up front; any response with a conflicting `ETag` fails cleanly.
    #[must_use]
    pub fn etag(mut self, etag: impl Into<String>) -> Self {
        self.expected_etag = Some(etag.into());
        self
    }

    /// Adds or replaces a custom HTTP request header (validated on [`Self::open`]).
    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        let value = value.into();
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
        self.headers.push((name, value));
        self
    }

    /// Replaces the entire [`HttpRangeConfig`].
    #[must_use]
    pub fn config(mut self, config: HttpRangeConfig) -> Self {
        self.config = config;
        self
    }

    /// Sets the [`UrlPolicy`].
    #[must_use]
    pub fn url_policy(mut self, policy: UrlPolicy) -> Self {
        self.config.url_policy = policy;
        self
    }

    /// Sets the [`ChunkCacheConfig`].
    #[must_use]
    pub fn cache_config(mut self, cache: ChunkCacheConfig) -> Self {
        self.config.cache = cache;
        self
    }

    /// Sets the [`ReconnectPolicy`].
    #[must_use]
    pub fn reconnect_policy(mut self, reconnect: ReconnectPolicy) -> Self {
        self.config.reconnect = reconnect;
        self
    }

    /// Sets the [`PrefetchConfig`].
    #[must_use]
    pub fn prefetch_config(mut self, prefetch: PrefetchConfig) -> Self {
        self.config.prefetch = prefetch;
        self
    }

    /// Injects a custom [`RemoteClock`] (for deterministic testing).
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn RemoteClock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Registers a [`rune_core::Waker`] invoked whenever [`super::TransportState`] transitions.
    #[must_use]
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    /// Validates configuration, URL, and headers, optionally probes the origin for length and
    /// entity validators, and constructs a ready [`HttpRangeStream`].
    pub fn open(self) -> Result<HttpRangeStream, RemoteError> {
        self.config.validate()?;
        let initial_url = ValidatedUrl::parse(&self.url, &self.config.url_policy)?;
        for (name, value) in &self.headers {
            validate_custom_header(name, value)?;
        }

        let expected_etag = match self.expected_etag {
            Some(raw) => {
                if has_invalid_header_value_bytes(&raw) {
                    return Err(RemoteError::InvalidHeader(
                        "ETag value contains forbidden ASCII control characters".into(),
                    ));
                }
                let trimmed = raw.trim();
                if trimmed.len() > MAX_VALIDATOR_HEADER_BYTES {
                    return Err(RemoteError::InvalidHeader(format!(
                        "ETag length {} exceeds {MAX_VALIDATOR_HEADER_BYTES}-byte limit",
                        trimmed.len()
                    )));
                }
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            None => None,
        };

        let clock = self.clock.unwrap_or_else(|| Arc::new(SystemClock::new()));
        let mut validators = ResourceValidators {
            etag: expected_etag,
            last_modified: None,
            accept_ranges_bytes: None,
        };
        let mut transport = TransportMachine::new(self.config.reconnect);
        let mut current_url = initial_url.clone();
        let mut current_headers = self.headers;
        let mut seeded_full_body: Option<Vec<u8>> = None;
        let mut probed_content_type: Option<String> = None;

        let total_len = if let Some(len) = self.total_len
            && !self.config.probe_on_open
        {
            len
        } else {
            let probe = probe_origin(
                self.fetcher.as_ref(),
                clock.as_ref(),
                &self.config,
                &current_url,
                &current_headers,
                self.total_len,
                &mut validators,
                &mut transport,
            )?;
            if let Some(perm_url) = probe.permanent_url {
                current_url = perm_url;
                current_headers = probe.effective_headers;
            }
            probed_content_type = probe.content_type;
            seeded_full_body = probe.full_body;
            probe.total_len
        };

        let (mime, ext) = infer_mime_and_ext(
            self.mime.as_deref(),
            self.ext.as_deref(),
            probed_content_type.as_deref(),
            current_url.path(),
        );

        let mut cache = ChunkCache::new(self.config.cache.clone(), current_url.as_str())?;
        if let Some(body) = seeded_full_body {
            populate_cache_from_span(&mut cache, 0, &body);
        }

        let coalescer = SeekCoalescer::new(self.config.prefetch);
        Ok(HttpRangeStream::from_parts(
            self.fetcher,
            clock,
            self.config,
            initial_url,
            current_url,
            current_headers,
            total_len,
            mime,
            ext,
            self.waker,
            validators,
            cache,
            transport,
            coalescer,
        ))
    }
}

struct ProbeOutcome {
    total_len: u64,
    content_type: Option<String>,
    permanent_url: Option<ValidatedUrl>,
    effective_headers: Vec<(String, String)>,
    full_body: Option<Vec<u8>>,
}

#[allow(clippy::too_many_arguments)]
fn probe_origin(
    fetcher: &dyn RangeFetcher,
    clock: &dyn RemoteClock,
    config: &HttpRangeConfig,
    url: &ValidatedUrl,
    headers: &[(String, String)],
    expected_len: Option<u64>,
    validators: &mut ResourceValidators,
    transport: &mut TransportMachine,
) -> Result<ProbeOutcome, RemoteError> {
    let never_cancelled = CancelSignal::new();
    let head_outcome = run_probe_request(
        fetcher,
        clock,
        config,
        FetchMethod::Head,
        None,
        url,
        headers,
        validators.if_range_value().map(str::to_owned),
        transport,
        &never_cancelled,
    )?;

    if head_outcome.response.status == 200 || head_outcome.response.status == 206 {
        let incoming = ResourceValidators::from_headers(&head_outcome.response.headers);
        if config.require_range_support && incoming.accept_ranges_bytes == Some(false) {
            return Err(RemoteError::RangeUnsupported(
                "origin advertised Accept-Ranges: none".into(),
            ));
        }
        if let Some(cl) = parse_content_length(&head_outcome.response.headers)? {
            if let Some(expected) = expected_len
                && expected != cl
            {
                return Err(RemoteError::SizeMismatch { expected, actual: cl });
            }
            validators.verify_and_merge(&incoming)?;
            let _changed = transport.on_success(0);
            let content_type = head_outcome.response.header("content-type").map(str::to_owned);
            return Ok(ProbeOutcome {
                total_len: cl,
                content_type,
                permanent_url: head_outcome.permanent_url,
                effective_headers: head_outcome.effective_headers,
                full_body: None,
            });
        }
    } else if !matches!(head_outcome.response.status, 405 | 501) {
        return Err(RemoteError::HttpStatus { status: head_outcome.response.status });
    }

    // Fallback: GET Range: bytes=0-0 when HEAD is unsupported or omits Content-Length.
    let probe_range = ByteRange::new(0, 0)?;
    let get_outcome = run_probe_request(
        fetcher,
        clock,
        config,
        FetchMethod::Get,
        Some(probe_range),
        url,
        headers,
        validators.if_range_value().map(str::to_owned),
        transport,
        &never_cancelled,
    )?;

    let content_type = get_outcome.response.header("content-type").map(str::to_owned);
    let (validated, incoming) = validate_range_response(
        get_outcome.response.status,
        &get_outcome.response.headers,
        get_outcome.response.body,
        probe_range,
        expected_len,
        config.max_single_fetch_bytes,
        config.max_full_response_bytes,
        config.require_range_support,
    )?;
    validators.verify_and_merge(&incoming)?;

    match validated {
        ValidatedRangeBody::Partial { bytes, total_len, .. } => {
            let total = total_len.or(expected_len).ok_or_else(|| {
                RemoteError::InvalidRange(
                    "probe 206 Content-Range omitted total length ('*')".into(),
                )
            })?;
            let _changed = transport.on_success(bytes.len() as u64);
            Ok(ProbeOutcome {
                total_len: total,
                content_type,
                permanent_url: get_outcome.permanent_url,
                effective_headers: get_outcome.effective_headers,
                full_body: None,
            })
        }
        ValidatedRangeBody::Full { bytes } => {
            let total = bytes.len() as u64;
            let _changed = transport.on_success(total);
            Ok(ProbeOutcome {
                total_len: total,
                content_type,
                permanent_url: get_outcome.permanent_url,
                effective_headers: get_outcome.effective_headers,
                full_body: Some(bytes),
            })
        }
        ValidatedRangeBody::Unsatisfiable { total_len } => {
            if total_len == Some(0) {
                let _changed = transport.on_success(0);
                Ok(ProbeOutcome {
                    total_len: 0,
                    content_type,
                    permanent_url: get_outcome.permanent_url,
                    effective_headers: get_outcome.effective_headers,
                    full_body: None,
                })
            } else {
                Err(RemoteError::InvalidRange(
                    "probe GET bytes=0-0 returned 416 for non-empty resource".into(),
                ))
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_probe_request(
    fetcher: &dyn RangeFetcher,
    clock: &dyn RemoteClock,
    config: &HttpRangeConfig,
    method: FetchMethod,
    range: Option<ByteRange>,
    url: &ValidatedUrl,
    headers: &[(String, String)],
    if_range: Option<String>,
    transport: &mut TransportMachine,
    cancelled: &CancelSignal,
) -> Result<RedirectOutcome, RemoteError> {
    let mut attempt: u32 = 0;
    let started_ms = clock.now_ms();
    loop {
        let _changed = transport.begin_fetch();
        let step = fetch_following_redirects(
            fetcher,
            config,
            method,
            range,
            url.clone(),
            headers.to_vec(),
            if_range.clone(),
        );
        let (reason, retry_after) = match step {
            Ok(outcome) if is_retryable_status(outcome.response.status) => {
                let retry_after = outcome
                    .response
                    .header("retry-after")
                    .and_then(|v| parse_retry_after_secs(v, config.reconnect.max_retry_after));
                (format!("HTTP {}", outcome.response.status), retry_after)
            }
            Ok(outcome) => return Ok(outcome),
            Err(StepError::Fatal(err)) => {
                let err = *err;
                let _changed = transport.on_fatal_error(err.to_string());
                return Err(err);
            }
            Err(StepError::Transport(fetch_err)) => {
                let fetch_err = *fetch_err;
                if fetch_err.kind == FetchErrorKind::Cancelled {
                    return Err(RemoteError::Cancelled);
                }
                if !fetch_err.retryable {
                    let err = RemoteError::Transport(fetch_err.message);
                    let _changed = transport.on_fatal_error(err.to_string());
                    return Err(err);
                }
                (fetch_err.message, None)
            }
        };

        attempt = attempt.saturating_add(1);
        match transport.on_transient_failure(clock.now_ms(), started_ms, attempt, retry_after, false)
        {
            ReconnectDecision::Retry { backoff, .. } => {
                if !sleep_with_cancel(clock, backoff, cancelled) {
                    return Err(RemoteError::Cancelled);
                }
            }
            ReconnectDecision::GiveUp { offline_elapsed_ms } => {
                return Err(RemoteError::Offline { reason, offline_elapsed_ms });
            }
        }
    }
}
