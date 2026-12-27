//! Pluggable synchronous HTTP transport trait ([`RangeFetcher`]), request/response types,
//! [`HttpRangeConfig`], and redirect-following helper.

use super::RemoteError;
use super::cache::{ChunkCacheConfig, invalid_config};
use super::prefetch::PrefetchConfig;
use super::protocol::{ByteRange, find_header};
use super::state::ReconnectPolicy;
use super::url::{
    RedirectGuard, UrlPolicy, ValidatedUrl, sanitize_validator_value, strip_sensitive_headers,
};
use std::fmt;
use std::time::Duration;

/// Default per-request HTTP timeout (10 seconds).
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Default ceiling for a single `206 Partial Content` range payload (4 MiB).
const DEFAULT_MAX_SINGLE_FETCH_BYTES: usize = 4 * 1024 * 1024;

/// Default ceiling for an unrequested `200 OK` full-body fallback payload (8 MiB).
const DEFAULT_MAX_FULL_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// HTTP method issued by [`super::HttpRangeStream`] through [`RangeFetcher`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FetchMethod {
    /// Metadata probe (`HEAD`).
    Head,
    /// Byte-range or fallback read (`GET`).
    Get,
}

impl FetchMethod {
    /// Canonical uppercase HTTP method name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Head => "HEAD",
            Self::Get => "GET",
        }
    }
}

/// One HTTP request issued to [`RangeFetcher::fetch`].
///
/// Custom header values are redacted from `Debug` output so credentials never leak into logs.
#[derive(Clone)]
pub struct FetchRequest {
    /// HTTP method (`HEAD` or `GET`).
    pub method: FetchMethod,
    /// Validated target URL.
    pub url: ValidatedUrl,
    /// Optional byte range to request via `Range: bytes=<start>-<end>`.
    pub range: Option<ByteRange>,
    /// Caller-supplied headers (validated; sensitive headers stripped on cross-origin redirects).
    pub headers: Vec<(String, String)>,
    /// Optional `If-Range` validator value (strong `ETag` or `Last-Modified`).
    pub if_range: Option<String>,
    /// Per-request timeout budget.
    pub timeout: Duration,
    /// Hard maximum response body bytes the fetcher should buffer before aborting.
    ///
    /// Always `0` for `HEAD` requests. For `GET` requests, implementations should cap body reads
    /// at `max_body_bytes + 1` bytes (or fail early) so a misbehaving origin cannot force
    /// unbounded memory allocation prior to response validation.
    pub max_body_bytes: usize,
}

impl FetchRequest {
    /// Materializes the complete HTTP header list for this request, including `Range` and
    /// `If-Range` when present (omitting `If-Range` if its value contains forbidden control
    /// characters or exceeds the validator length cap).
    #[must_use]
    pub fn to_http_headers(&self) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(self.headers.len() + 2);
        out.extend_from_slice(&self.headers);
        if let Some(range) = self.range {
            out.push(("Range".to_owned(), range.to_header_value()));
            if let Some(if_range) = self.if_range.as_deref().and_then(sanitize_validator_value) {
                out.push(("If-Range".to_owned(), if_range.to_owned()));
            }
        }
        out
    }
}

impl fmt::Debug for FetchRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("FetchRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("range", &self.range)
            .field("headers", &header_names)
            .field("if_range", &self.if_range)
            .field("timeout", &self.timeout)
            .field("max_body_bytes", &self.max_body_bytes)
            .finish()
    }
}

/// Raw HTTP response returned by [`RangeFetcher::fetch`].
///
/// Fetchers should NOT automatically follow redirects when they want [`super::HttpRangeStream`]
/// to enforce [`UrlPolicy`] SSRF, scheme-downgrade, and cross-origin credential-stripping rules
/// on every hop; instead, return the `3xx` status with its `Location` header.
#[derive(Clone, Debug)]
pub struct FetchResponse {
    /// HTTP status code (e.g. `206`, `200`, `302`, `416`, `503`).
    pub status: u16,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes (empty for `HEAD` and redirect responses).
    pub body: Vec<u8>,
}

impl FetchResponse {
    /// Builds a `206 Partial Content` response with `Accept-Ranges: bytes` and `Content-Range`.
    #[must_use]
    pub fn partial(range: ByteRange, total: u64, body: Vec<u8>) -> Self {
        Self {
            status: 206,
            headers: vec![
                ("Accept-Ranges".to_owned(), "bytes".to_owned()),
                (
                    "Content-Range".to_owned(),
                    format!("bytes {}-{}/{total}", range.start(), range.end()),
                ),
                ("Content-Length".to_owned(), body.len().to_string()),
            ],
            body,
        }
    }

    /// Builds a `200 OK` full-body response with `Content-Length`.
    #[must_use]
    pub fn ok(body: Vec<u8>) -> Self {
        let len = body.len();
        Self {
            status: 200,
            headers: vec![("Content-Length".to_owned(), len.to_string())],
            body,
        }
    }

    /// Builds a `200 OK` `HEAD` response advertising `total_len` and `Accept-Ranges: bytes`.
    #[must_use]
    pub fn head_ok(total_len: u64) -> Self {
        Self {
            status: 200,
            headers: vec![
                ("Accept-Ranges".to_owned(), "bytes".to_owned()),
                ("Content-Length".to_owned(), total_len.to_string()),
            ],
            body: Vec::new(),
        }
    }

    /// Builds a `3xx` redirect response pointing at `location`.
    #[must_use]
    pub fn redirect(status: u16, location: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![("Location".to_owned(), location.into())],
            body: Vec::new(),
        }
    }

    /// Builds a `416 Range Not Satisfiable` response advertising `total`.
    #[must_use]
    pub fn not_satisfiable(total: u64) -> Self {
        Self {
            status: 416,
            headers: vec![("Content-Range".to_owned(), format!("bytes */{total}"))],
            body: Vec::new(),
        }
    }

    /// Appends or replaces a response header (case-insensitive).
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        let value = value.into();
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
        self.headers.push((name, value));
        self
    }

    /// Sets the `ETag` response header.
    #[must_use]
    pub fn with_etag(self, etag: impl Into<String>) -> Self {
        self.with_header("ETag", etag)
    }

    /// Sets the `Last-Modified` response header.
    #[must_use]
    pub fn with_last_modified(self, last_modified: impl Into<String>) -> Self {
        self.with_header("Last-Modified", last_modified)
    }

    /// Sets the `Accept-Ranges` response header.
    #[must_use]
    pub fn with_accept_ranges(self, value: impl Into<String>) -> Self {
        self.with_header("Accept-Ranges", value)
    }

    /// Sets the `Content-Type` response header.
    #[must_use]
    pub fn with_content_type(self, value: impl Into<String>) -> Self {
        self.with_header("Content-Type", value)
    }

    /// Sets the `Retry-After` response header in seconds.
    #[must_use]
    pub fn with_retry_after(self, secs: u64) -> Self {
        self.with_header("Retry-After", secs.to_string())
    }

    /// Looks up the first header matching `name` (ASCII case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }
}

/// Classification of a transport-level [`FetchError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FetchErrorKind {
    /// Request or socket read timed out (retryable).
    Timeout,
    /// Connection dropped, reset, or network unavailable (retryable).
    Disconnected,
    /// DNS lookup failed transiently (retryable).
    DnsFailure,
    /// TLS certificate or handshake verification failed (fatal).
    TlsFailure,
    /// Caller cancelled the in-flight request (fatal/abort).
    Cancelled,
    /// Low-level HTTP framing or protocol error (fatal).
    Protocol,
    /// Other transport failure (retryability controlled by [`FetchError::retryable`]).
    Other,
}

/// Transport error returned by [`RangeFetcher::fetch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    /// Error classification.
    pub kind: FetchErrorKind,
    /// Diagnostic detail.
    pub message: String,
    /// Whether [`super::HttpRangeStream`] should retry with exponential backoff.
    pub retryable: bool,
}

impl FetchError {
    /// Creates a retryable timeout error.
    #[must_use]
    pub fn timeout(msg: impl Into<String>) -> Self {
        Self { kind: FetchErrorKind::Timeout, message: msg.into(), retryable: true }
    }

    /// Creates a retryable disconnect / network-down error.
    #[must_use]
    pub fn disconnected(msg: impl Into<String>) -> Self {
        Self { kind: FetchErrorKind::Disconnected, message: msg.into(), retryable: true }
    }

    /// Creates a retryable DNS error.
    #[must_use]
    pub fn dns(msg: impl Into<String>) -> Self {
        Self { kind: FetchErrorKind::DnsFailure, message: msg.into(), retryable: true }
    }

    /// Creates a fatal TLS verification error.
    #[must_use]
    pub fn tls(msg: impl Into<String>) -> Self {
        Self { kind: FetchErrorKind::TlsFailure, message: msg.into(), retryable: false }
    }

    /// Creates a cancellation error.
    #[must_use]
    pub fn cancelled() -> Self {
        Self {
            kind: FetchErrorKind::Cancelled,
            message: "request cancelled".into(),
            retryable: false,
        }
    }

    /// Creates a fatal protocol error.
    #[must_use]
    pub fn protocol(msg: impl Into<String>) -> Self {
        Self { kind: FetchErrorKind::Protocol, message: msg.into(), retryable: false }
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

/// Pluggable synchronous HTTP transport used by [`super::HttpRangeStream`].
///
/// Applications plug in their preferred HTTP client (OS-native `NSURLSession`/`WinHTTP`, `ureq`,
/// blocking `reqwest`, or an authenticated tunnel) without forcing an HTTP/TLS stack into
/// `rune-media-av`. Implementations should validate DNS-resolved IPs with [`UrlPolicy::validate_ip`],
/// enforce [`FetchRequest::max_body_bytes`] while reading response bodies, and return `3xx`
/// responses without auto-following redirects so [`super::HttpRangeStream`] enforces redirect
/// policy uniformly.
pub trait RangeFetcher: Send + Sync {
    /// Executes one HTTP `HEAD` or `GET` request.
    fn fetch(&self, request: &FetchRequest) -> Result<FetchResponse, FetchError>;
}

/// Complete configuration for [`super::HttpRangeStream`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRangeConfig {
    /// URL scheme, SSRF, and redirect guard policy.
    pub url_policy: UrlPolicy,
    /// Bounded LRU memory (+ optional disk spill) chunk cache settings.
    pub cache: ChunkCacheConfig,
    /// Exponential backoff and offline recovery policy.
    pub reconnect: ReconnectPolicy,
    /// Seek coalescing and sequential lookahead settings.
    pub prefetch: PrefetchConfig,
    /// Per-request timeout budget passed to [`RangeFetcher`].
    pub request_timeout: Duration,
    /// Hard byte ceiling for any single `206 Partial Content` range fetch.
    pub max_single_fetch_bytes: usize,
    /// Hard byte ceiling for an unrequested `200 OK` full-body fallback response.
    pub max_full_response_bytes: usize,
    /// When `true`, rejects origins that advertise `Accept-Ranges: none` or reply `200 OK`
    /// instead of `206 Partial Content`.
    pub require_range_support: bool,
    /// When `true` (default), probes the origin on [`super::HttpRangeStreamBuilder::open`] to
    /// discover length, `Content-Type`, and initial `ETag` / `Last-Modified` validators.
    pub probe_on_open: bool,
}

impl Default for HttpRangeConfig {
    fn default() -> Self {
        Self {
            url_policy: UrlPolicy::default(),
            cache: ChunkCacheConfig::default(),
            reconnect: ReconnectPolicy::default(),
            prefetch: PrefetchConfig::default(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_single_fetch_bytes: DEFAULT_MAX_SINGLE_FETCH_BYTES,
            max_full_response_bytes: DEFAULT_MAX_FULL_RESPONSE_BYTES,
            require_range_support: false,
            probe_on_open: true,
        }
    }
}

impl HttpRangeConfig {
    /// Validates all sub-configurations and payload ceilings.
    pub fn validate(&self) -> Result<(), RemoteError> {
        self.cache.validate()?;
        self.reconnect.validate()?;
        self.prefetch.validate()?;
        if self.request_timeout.is_zero() {
            return Err(RemoteError::InvalidConfig(
                "request_timeout must be non-zero".into(),
            ));
        }
        if self.max_single_fetch_bytes < self.cache.chunk_size {
            return Err(invalid_config(format_args!(
                "max_single_fetch_bytes {} must be at least chunk_size {}",
                self.max_single_fetch_bytes, self.cache.chunk_size
            )));
        }
        if self.max_full_response_bytes == 0 {
            return Err(RemoteError::InvalidConfig(
                "max_full_response_bytes must be non-zero".into(),
            ));
        }
        Ok(())
    }
}

pub(super) struct RedirectOutcome {
    pub(super) response: FetchResponse,
    pub(super) permanent_url: Option<ValidatedUrl>,
    pub(super) effective_headers: Vec<(String, String)>,
}

pub(super) enum StepError {
    Transport(Box<FetchError>),
    Fatal(Box<RemoteError>),
}

impl StepError {
    #[cold]
    #[inline(never)]
    pub(super) fn transport(err: FetchError) -> Self {
        Self::Transport(Box::new(err))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn fatal(err: RemoteError) -> Self {
        Self::Fatal(Box::new(err))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<StepError>() == 16);
    assert!(std::mem::size_of::<Result<(), StepError>>() == 16);
};

pub(super) fn fetch_following_redirects(
    fetcher: &dyn RangeFetcher,
    config: &HttpRangeConfig,
    method: FetchMethod,
    range: Option<ByteRange>,
    initial_url: ValidatedUrl,
    mut active_headers: Vec<(String, String)>,
    if_range: Option<String>,
) -> Result<RedirectOutcome, StepError> {
    let mut guard = RedirectGuard::new(initial_url);
    let mut permanent_prefix_open = true;
    let mut permanent_target: Option<(ValidatedUrl, Vec<(String, String)>)> = None;
    let max_body_bytes = match method {
        FetchMethod::Head => 0,
        FetchMethod::Get => {
            let range_cap = range.map_or(config.max_full_response_bytes, |r| {
                usize::try_from(r.len())
                    .unwrap_or(usize::MAX)
                    .min(config.max_single_fetch_bytes)
            });
            if config.require_range_support {
                range_cap
            } else {
                range_cap.max(config.max_full_response_bytes)
            }
        }
    };

    loop {
        let req = FetchRequest {
            method,
            url: guard.current().clone(),
            range,
            headers: active_headers.clone(),
            if_range: if_range.clone(),
            timeout: config.request_timeout,
            max_body_bytes,
        };
        let resp = fetcher.fetch(&req).map_err(StepError::transport)?;

        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            let location = resp.header("location").ok_or_else(|| {
                StepError::fatal(RemoteError::RedirectRejected(format!(
                    "HTTP {} redirect missing Location header",
                    resp.status
                )))
            })?;
            let step = guard
                .step(location, &config.url_policy)
                .map_err(StepError::fatal)?;
            if step.strip_credentials {
                strip_sensitive_headers(&mut active_headers);
            }
            if permanent_prefix_open && matches!(resp.status, 301 | 308) {
                permanent_target = Some((step.next_url, active_headers.clone()));
            } else {
                permanent_prefix_open = false;
            }
            continue;
        }

        let (permanent_url, effective_headers) = match permanent_target {
            Some((url, headers)) => (Some(url), headers),
            None => (None, active_headers),
        };
        return Ok(RedirectOutcome {
            response: resp,
            permanent_url,
            effective_headers,
        });
    }
}

pub(super) const fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500..=599)
}
