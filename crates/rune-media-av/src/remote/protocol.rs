//! HTTP `Range` / `Content-Range` / `ETag` / `Last-Modified` / `Retry-After` protocol parsing and
//! strict response validation (RFC 9110).

use super::RemoteError;
use super::url::sanitize_validator_value;
use std::fmt;
use std::time::Duration;

/// Inclusive HTTP byte range `[start, end]` (`start <= end < u64::MAX`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    /// Creates an inclusive byte range `[start, end]`, rejecting inverted or overflowing bounds.
    pub fn new(start: u64, end: u64) -> Result<Self, RemoteError> {
        if start > end {
            return Err(inverted_range_err_cold(start, end));
        }
        if end == u64::MAX {
            return Err(RemoteError::InvalidRange(
                "range end u64::MAX would overflow byte length".into(),
            ));
        }
        Ok(Self { start, end })
    }

    /// Creates an inclusive byte range starting at `offset` covering `len` bytes.
    pub fn from_offset_len(offset: u64, len: u64) -> Result<Self, RemoteError> {
        if len == 0 {
            return Err(RemoteError::InvalidRange("byte range length must be non-zero".into()));
        }
        let end = offset
            .checked_add(len - 1)
            .ok_or_else(|| RemoteError::InvalidRange("byte range offset + len overflow".into()))?;
        Self::new(offset, end)
    }

    /// Inclusive start byte offset.
    #[must_use]
    pub const fn start(self) -> u64 {
        self.start
    }

    /// Inclusive end byte offset.
    #[must_use]
    pub const fn end(self) -> u64 {
        self.end
    }

    /// Exclusive end byte offset (`end + 1`).
    #[must_use]
    pub const fn end_exclusive(self) -> u64 {
        self.end + 1
    }

    /// Exact number of bytes in this range (`end - start + 1`).
    #[must_use]
    pub const fn len(self) -> u64 {
        self.end - self.start + 1
    }

    /// Always `false` because [`ByteRange`] is guaranteed non-empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        false
    }

    /// Formats the HTTP `Range` request header value (`bytes=<start>-<end>`).
    #[must_use]
    pub fn to_header_value(self) -> String {
        format!("bytes={}-{}", self.start, self.end)
    }

    /// Parses a single `Range` header value (`bytes=<start>-<end>`).
    pub fn parse_header_value(value: &str) -> Result<Self, RemoteError> {
        let trimmed = value.trim();
        let Some((unit, spec)) = trimmed.split_once('=') else {
            return Err(header_err_cold("missing '='", "Range header", value));
        };
        if !unit.eq_ignore_ascii_case("bytes") {
            return Err(RemoteError::InvalidRange(format!(
                "unsupported range unit '{unit}' (expected bytes)"
            )));
        }
        let Some((start_s, end_s)) = spec.trim().split_once('-') else {
            return Err(header_err_cold("missing '-'", "Range header", value));
        };
        let start = parse_u64_strict(start_s, "Range start")?;
        let end = parse_u64_strict(end_s, "Range end")?;
        Self::new(start, end)
    }
}

impl fmt::Display for ByteRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bytes={}-{}", self.start, self.end)
    }
}

/// Parsed HTTP `Content-Range` response header (RFC 9110 §14.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContentRange {
    /// Satisfied byte range: `bytes <start>-<end>/<total|*>`.
    Bytes {
        /// Inclusive start offset of the returned bytes.
        start: u64,
        /// Inclusive end offset of the returned bytes.
        end: u64,
        /// Complete resource length in bytes, or `None` when `*`.
        total: Option<u64>,
    },
    /// Unsatisfied range (`416 Range Not Satisfiable`): `bytes */<total>`.
    Unsatisfied {
        /// Complete resource length in bytes.
        total: u64,
    },
}

impl ContentRange {
    /// Parses an HTTP `Content-Range` header value strictly.
    pub fn parse(value: &str) -> Result<Self, RemoteError> {
        let trimmed = value.trim();
        let mut split = trimmed.split_ascii_whitespace();
        let Some(unit) = split.next() else {
            return Err(RemoteError::InvalidRange("empty Content-Range header".into()));
        };
        if !unit.eq_ignore_ascii_case("bytes") {
            return Err(RemoteError::InvalidRange(format!(
                "unsupported Content-Range unit '{unit}'"
            )));
        }
        let Some(spec) = split.next() else {
            return Err(header_err_cold("missing range spec", "Content-Range", value));
        };
        if split.next().is_some() {
            return Err(header_err_cold("unexpected trailing tokens", "Content-Range", value));
        }

        let Some((range_part, total_part)) = spec.split_once('/') else {
            return Err(header_err_cold("missing '/'", "Content-Range", value));
        };

        if range_part == "*" {
            let total = parse_u64_strict(total_part, "Content-Range unsatisfied total")?;
            return Ok(Self::Unsatisfied { total });
        }

        let Some((start_s, end_s)) = range_part.split_once('-') else {
            return Err(header_err_cold("missing '-'", "Content-Range", value));
        };
        let start = parse_u64_strict(start_s, "Content-Range start")?;
        let end = parse_u64_strict(end_s, "Content-Range end")?;
        let range = ByteRange::new(start, end)?;

        let total = if total_part == "*" {
            None
        } else {
            let total_val = parse_u64_strict(total_part, "Content-Range total")?;
            if total_val == 0 || range.end() >= total_val {
                return Err(RemoteError::InvalidRange(format!(
                    "Content-Range {start}-{end} out of bounds for total {total_val}"
                )));
            }
            Some(total_val)
        };

        Ok(Self::Bytes { start: range.start(), end: range.end(), total })
    }

    /// Expected byte length described by a satisfied `Content-Range`, or `None` if unsatisfied.
    #[must_use]
    pub const fn range_len(self) -> Option<u64> {
        match self {
            Self::Bytes { start, end, .. } => Some(end - start + 1),
            Self::Unsatisfied { .. } => None,
        }
    }

    /// Total resource length advertised by this header, if known.
    #[must_use]
    pub const fn total_len(self) -> Option<u64> {
        match self {
            Self::Bytes { total, .. } => total,
            Self::Unsatisfied { total } => Some(total),
        }
    }
}

/// Server-provided entity validators (`ETag`, `Last-Modified`, and `Accept-Ranges`) tracked across
/// byte-range requests to detect mid-stream mutations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceValidators {
    /// Raw `ETag` value (trimmed), e.g. `"sha256-abc"` or `W/"weak"`.
    pub etag: Option<String>,
    /// Raw `Last-Modified` HTTP-date value (trimmed).
    pub last_modified: Option<String>,
    /// Parsed `Accept-Ranges` advertisement: `Some(true)` for `bytes`, `Some(false)` for `none`.
    pub accept_ranges_bytes: Option<bool>,
}

impl ResourceValidators {
    /// Extracts entity validators from response headers, ignoring values that contain forbidden
    /// ASCII control characters or exceed the validator header length cap.
    #[must_use]
    pub fn from_headers(headers: &[(String, String)]) -> Self {
        let etag = find_header(headers, "etag")
            .and_then(sanitize_validator_value)
            .map(str::to_owned);
        let last_modified = find_header(headers, "last-modified")
            .and_then(sanitize_validator_value)
            .map(str::to_owned);
        let accept_ranges_bytes = find_header(headers, "accept-ranges").and_then(|val| {
            let mut has_bytes = false;
            let mut has_none = false;
            for token in val.split(',').map(str::trim) {
                if token.eq_ignore_ascii_case("bytes") {
                    has_bytes = true;
                } else if token.eq_ignore_ascii_case("none") {
                    has_none = true;
                }
            }
            if has_bytes {
                Some(true)
            } else if has_none {
                Some(false)
            } else {
                None
            }
        });
        Self { etag, last_modified, accept_ranges_bytes }
    }

    /// Returns `true` when `etag` is a valid, strong entity-tag (RFC 9110 §8.8.3, not prefixed
    /// with `W/`).
    #[must_use]
    pub fn is_strong_etag(&self) -> bool {
        self.etag
            .as_deref()
            .and_then(sanitize_validator_value)
            .is_some_and(|tag| !tag.starts_with("W/") && !tag.starts_with("w/"))
    }

    /// Returns a safe `If-Range` header value per RFC 9110 §13.1.5 (strong `ETag` preferred,
    /// falling back to `Last-Modified`; weak ETags and values with forbidden control characters
    /// are never used for `If-Range`).
    #[must_use]
    pub fn if_range_value(&self) -> Option<&str> {
        if self.is_strong_etag() {
            return self.etag.as_deref().and_then(sanitize_validator_value);
        }
        self.last_modified.as_deref().and_then(sanitize_validator_value)
    }

    /// Validates `incoming` against pinned validators, adopting missing fields on first sight and
    /// rejecting conflicting `ETag` or `Last-Modified` values.
    pub fn verify_and_merge(&mut self, incoming: &Self) -> Result<(), RemoteError> {
        if let Some(inc_etag) = &incoming.etag {
            if let Some(pin_etag) = &self.etag {
                if pin_etag != inc_etag {
                    return Err(RemoteError::ValidatorMismatch {
                        expected: pin_etag.clone(),
                        actual: inc_etag.clone(),
                    });
                }
            } else {
                self.etag = Some(inc_etag.clone());
            }
        }

        if let Some(inc_lm) = &incoming.last_modified {
            if let Some(pin_lm) = &self.last_modified {
                // Only reject Last-Modified drift when no strong ETag matched.
                let etag_confirmed = self.etag.is_some()
                    && incoming.etag.as_deref() == self.etag.as_deref();
                if pin_lm != inc_lm && !etag_confirmed {
                    return Err(RemoteError::ValidatorMismatch {
                        expected: pin_lm.clone(),
                        actual: inc_lm.clone(),
                    });
                }
            } else {
                self.last_modified = Some(inc_lm.clone());
            }
        }

        if self.accept_ranges_bytes.is_none() {
            self.accept_ranges_bytes = incoming.accept_ranges_bytes;
        }
        Ok(())
    }
}

/// Outcome of validating a `206`, `200`, or `416` range response body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ValidatedRangeBody {
    /// Validated `206 Partial Content` payload.
    Partial {
        /// Start byte offset of `bytes`.
        start: u64,
        /// Received bytes (may be shorter than requested if server capped window or truncated).
        bytes: Vec<u8>,
        /// Total stream length if advertised by `Content-Range`.
        total_len: Option<u64>,
        /// `true` when `bytes.len()` is smaller than the `Content-Range` header promised (short
        /// read / connection cut mid-body), signaling a transient partial-read retry.
        truncated: bool,
    },
    /// Validated `200 OK` full-resource payload within configured size ceiling.
    Full {
        /// Complete response bytes.
        bytes: Vec<u8>,
    },
    /// `416 Range Not Satisfiable`.
    Unsatisfiable {
        /// Total length advertised by `Content-Range: bytes */<total>`, if present.
        total_len: Option<u64>,
    },
}

/// Parses an integer `Retry-After` header value in seconds, clamped to `max_delay`.
#[must_use]
pub fn parse_retry_after_secs(value: &str, max_delay: Duration) -> Option<Duration> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs = trimmed.parse::<u64>().ok()?;
    let delay = Duration::from_secs(secs);
    Some(delay.min(max_delay))
}

/// Parses `Content-Length` strictly as a `u64`.
pub(crate) fn parse_content_length(headers: &[(String, String)]) -> Result<Option<u64>, RemoteError> {
    let Some(raw) = find_header(headers, "content-length") else {
        return Ok(None);
    };
    parse_u64_strict(raw.trim(), "Content-Length").map(Some)
}

/// Validates a `206`, `200`, or `416` response against the requested byte range, known stream
/// length, validator state, and strict payload byte ceilings.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_range_response(
    status: u16,
    headers: &[(String, String)],
    body: Vec<u8>,
    requested: ByteRange,
    known_total_len: Option<u64>,
    max_single_fetch_bytes: usize,
    max_full_response_bytes: usize,
    require_range_support: bool,
) -> Result<(ValidatedRangeBody, ResourceValidators), RemoteError> {
    let validators = ResourceValidators::from_headers(headers);

    match status {
        206 => {
            let content_range_raw = find_header(headers, "content-range").ok_or_else(|| {
                RemoteError::InvalidRange("206 Partial Content missing Content-Range header".into())
            })?;
            let parsed = ContentRange::parse(content_range_raw)?;
            let ContentRange::Bytes { start, end, total } = parsed else {
                return Err(RemoteError::InvalidRange(
                    "206 Partial Content returned unsatisfied Content-Range".into(),
                ));
            };

            if start != requested.start() {
                return Err(RemoteError::InvalidRange(format!(
                    "206 Content-Range start {start} does not match requested start {}",
                    requested.start()
                )));
            }
            if end > requested.end() {
                return Err(RemoteError::InvalidRange(format!(
                    "206 Content-Range end {end} exceeds requested end {}",
                    requested.end()
                )));
            }

            if let (Some(expected), Some(actual)) = (known_total_len, total)
                && expected != actual
            {
                return Err(RemoteError::SizeMismatch { expected, actual });
            }

            let expected_len = end - start + 1;
            if expected_len > max_single_fetch_bytes as u64 {
                return Err(RemoteError::PayloadTooLarge {
                    actual: expected_len,
                    limit: max_single_fetch_bytes as u64,
                });
            }
            if body.len() as u64 > max_single_fetch_bytes as u64 {
                return Err(RemoteError::PayloadTooLarge {
                    actual: body.len() as u64,
                    limit: max_single_fetch_bytes as u64,
                });
            }
            if body.len() as u64 > expected_len {
                return Err(RemoteError::InvalidRange(format!(
                    "206 body length {} exceeds Content-Range length {expected_len}",
                    body.len()
                )));
            }

            let truncated = (body.len() as u64) < expected_len;
            Ok((
                ValidatedRangeBody::Partial {
                    start,
                    bytes: body,
                    total_len: total,
                    truncated,
                },
                validators,
            ))
        }
        200 => {
            if require_range_support {
                return Err(RemoteError::RangeUnsupported(
                    "server responded 200 OK instead of 206 Partial Content".into(),
                ));
            }
            if let Some(cl) = parse_content_length(headers)?
                && cl > max_full_response_bytes as u64
            {
                return Err(RemoteError::PayloadTooLarge {
                    actual: cl,
                    limit: max_full_response_bytes as u64,
                });
            }
            if body.len() > max_full_response_bytes {
                return Err(RemoteError::PayloadTooLarge {
                    actual: body.len() as u64,
                    limit: max_full_response_bytes as u64,
                });
            }
            if let Some(expected) = known_total_len
                && body.len() as u64 != expected
            {
                return Err(RemoteError::SizeMismatch {
                    expected,
                    actual: body.len() as u64,
                });
            }
            Ok((ValidatedRangeBody::Full { bytes: body }, validators))
        }
        416 => {
            let total_len = find_header(headers, "content-range")
                .and_then(|raw| ContentRange::parse(raw).ok())
                .and_then(ContentRange::total_len);
            Ok((ValidatedRangeBody::Unsatisfiable { total_len }, validators))
        }
        412 => Err(RemoteError::ValidatorMismatch {
            expected: "precondition".into(),
            actual: "412 Precondition Failed".into(),
        }),
        other => Err(RemoteError::HttpStatus { status: other }),
    }
}

/// Case-insensitive lookup for the first matching HTTP header value.
#[must_use]
pub(crate) fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Infers a clean `(mime, ext)` pair from explicit overrides, HTTP `Content-Type`, and URL path.
#[must_use]
pub(crate) fn infer_mime_and_ext(
    explicit_mime: Option<&str>,
    explicit_ext: Option<&str>,
    content_type_header: Option<&str>,
    url_path: &str,
) -> (String, String) {
    let header_mime = content_type_header
        .and_then(|ct| ct.split(';').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let ext = explicit_ext
        .map(|e| e.trim().trim_start_matches('.'))
        .filter(|e| !e.is_empty())
        .map(str::to_ascii_lowercase)
        .or_else(|| header_mime.and_then(ext_from_mime).map(str::to_owned))
        .or_else(|| {
            url_path
                .rsplit('/')
                .next()
                .and_then(|seg| seg.rsplit_once('.'))
                .map(|(_, ext)| ext.trim())
                .filter(|e| {
                    !e.is_empty() && e.len() <= 12 && e.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .map(str::to_ascii_lowercase)
        })
        .unwrap_or_else(|| "mp4".to_owned());

    let mime = explicit_mime
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| header_mime.map(|m| m.to_ascii_lowercase()))
        .unwrap_or_else(|| mime_from_ext(&ext).to_owned());

    (mime, ext)
}

fn ext_from_mime(mime: &str) -> Option<&'static str> {
    let bytes = mime.as_bytes();
    let mut lower = [0u8; 24];
    if bytes.len() > lower.len() {
        return None;
    }
    let dst = &mut lower[..bytes.len()];
    dst.copy_from_slice(bytes);
    dst.make_ascii_lowercase();
    match &*dst {
        b"video/mp4" | b"application/mp4" => Some("mp4"),
        b"video/quicktime" => Some("mov"),
        b"video/webm" | b"audio/webm" => Some("webm"),
        b"video/x-matroska" | b"audio/x-matroska" => Some("mkv"),
        b"audio/mp4" | b"audio/x-m4a" => Some("m4a"),
        b"audio/mpeg" => Some("mp3"),
        b"audio/ogg" | b"application/ogg" => Some("ogg"),
        b"audio/wav" | b"audio/x-wav" | b"audio/wave" => Some("wav"),
        b"audio/flac" => Some("flac"),
        _ => None,
    }
}

fn mime_from_ext(ext: &str) -> &'static str {
    match ext {
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        _ => "video/mp4",
    }
}

fn parse_u64_strict(raw: &str, label: &str) -> Result<u64, RemoteError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(u64_err_cold("invalid ", label, raw, "'"));
    }
    raw.parse::<u64>().map_err(|_| u64_err_cold("", label, raw, "' overflows u64"))
}

#[cold]
#[inline(never)]
fn inverted_range_err_cold(start: u64, end: u64) -> RemoteError {
    RemoteError::InvalidRange(format!("range start {start} exceeds end {end}"))
}

/// `{what} in {header} '{value}'` for malformed `Range`/`Content-Range` headers.
#[cold]
#[inline(never)]
fn header_err_cold(what: &str, header: &str, value: &str) -> RemoteError {
    RemoteError::InvalidRange([what, " in ", header, " '", value, "'"].concat())
}

/// `{prefix}{label} '{raw}{suffix}` for rejected integer header fields, one exact-size buffer.
#[cold]
#[inline(never)]
fn u64_err_cold(prefix: &str, label: &str, raw: &str, suffix: &str) -> RemoteError {
    RemoteError::InvalidRange([prefix, label, " '", raw, suffix].concat())
}
