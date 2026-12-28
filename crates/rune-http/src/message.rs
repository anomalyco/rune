//! HTTP/1.1 request, response, method, and wire-head serialization.

use std::fmt::{self, Write as _};
use std::io::{self, Read as _};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::headers::{Headers, validate_header_name, validate_header_value};
use crate::proxy::ProxyEndpoint;
use crate::stream::BodyReader;
use crate::url::Url;

/// HTTP request method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Delete,
}

impl Method {
    /// Returns the uppercase ASCII HTTP method token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Outgoing HTTP/1.1 request passed to [`crate::Client::send`].
///
/// Header names and values are validated strictly before any socket is opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub connect_timeout: Option<Duration>,
    pub header_timeout: Option<Duration>,
    pub timeout: Option<Duration>,
    pub read_timeout: Option<Duration>,
}

impl Request {
    /// Creates a request with `method` and `url`.
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            connect_timeout: None,
            header_timeout: None,
            timeout: None,
            read_timeout: None,
        }
    }

    /// Creates a `GET` request.
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::Get, url)
    }

    /// Creates a `HEAD` request.
    pub fn head(url: impl Into<String>) -> Self {
        Self::new(Method::Head, url)
    }

    /// Creates a `POST` request.
    pub fn post(url: impl Into<String>) -> Self {
        Self::new(Method::Post, url)
    }

    /// Appends a request header (validated when sent).
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Appends multiple request headers (validated when sent).
    pub fn headers<I, K, V>(mut self, iter: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (k, v) in iter {
            self.headers.push((k.into(), v.into()));
        }
        self
    }

    /// Appends a closed byte-range header (`Range: bytes=<start>-<end_inclusive>`).
    pub fn range(self, start: u64, end_inclusive: u64) -> Self {
        self.header("Range", format!("bytes={start}-{end_inclusive}"))
    }

    /// Appends an open-ended byte-range header (`Range: bytes=<start>-`).
    pub fn range_from(self, start: u64) -> Self {
        self.header("Range", format!("bytes={start}-"))
    }

    /// Attaches a fixed-length request body.
    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = Some(body);
        self
    }

    /// Overrides the global request timeout (connect + headers + streaming body).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Overrides the connect/proxy/TLS timeout for this request.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// Overrides the response-header timeout for this request.
    pub fn header_timeout(mut self, timeout: Duration) -> Self {
        self.header_timeout = Some(timeout);
        self
    }

    /// Overrides the per-read body idle timeout for this request.
    ///
    /// Any bytes received reset the timer. Applies to response body reads after headers arrive.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = Some(timeout);
        self
    }
}

/// Incoming HTTP/1.1 response with a streaming body.
///
/// Non-2xx status codes (such as `206`, `302`, `304`, `404`, or `500`) are returned as `Ok`.
/// Redirects are never followed automatically.
pub struct Response {
    status: u16,
    reason: String,
    headers: Headers,
    content_length: Option<u64>,
    body: BodyReader,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("reason", &self.reason)
            .field("headers", &self.headers)
            .field("content_length", &self.content_length)
            .field("body", &self.body)
            .finish()
    }
}

impl Response {
    pub(crate) fn new(
        status: u16,
        reason: String,
        headers: Headers,
        content_length: Option<u64>,
        body: BodyReader,
    ) -> Self {
        Self {
            status,
            reason,
            headers,
            content_length,
            body,
        }
    }

    /// Returns the 3-digit HTTP status code.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Returns the status-line reason phrase (empty when omitted by the peer).
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Returns all parsed response headers.
    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    /// Returns the first response header matching `name` (ASCII case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    /// Returns the validated `Content-Length` header value, if present.
    pub fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    /// Returns a mutable reference to the streaming body reader.
    pub fn body(&mut self) -> &mut BodyReader {
        &mut self.body
    }

    /// Consumes the response and returns its streaming body reader.
    pub fn into_body(self) -> BodyReader {
        self.body
    }

    /// Consumes the response into `(status, headers, body)`.
    pub fn into_parts(self) -> (u16, Headers, BodyReader) {
        (self.status, self.headers, self.body)
    }

    /// Reads the entire response body into a `Vec<u8>`, failing if it exceeds `max_bytes`.
    pub fn read_to_end_limited(mut self, max_bytes: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut scratch = [0u8; 8 * 1024];
        loop {
            let remaining = max_bytes.saturating_sub(out.len());
            let probe = remaining.saturating_add(1).min(scratch.len());
            match self.body.read(&mut scratch[..probe]) {
                Ok(0) => return Ok(out),
                Ok(n) => {
                    if n > probe {
                        return Err(Error::Io(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("reader reported {n} bytes for a {probe}-byte body buffer"),
                        )));
                    }
                    if n > remaining {
                        return Err(Error::InvalidResponse(format!(
                            "response body exceeds limit of {max_bytes} bytes"
                        )));
                    }
                    if out.try_reserve(n).is_err() {
                        return Err(Error::Io(io::Error::new(
                            io::ErrorKind::OutOfMemory,
                            "failed to reserve response body buffer",
                        )));
                    }
                    out.extend_from_slice(&scratch[..n]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(Error::from(err)),
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct HeaderFlags<'a> {
    has_host: bool,
    has_connection: bool,
    has_user_agent: bool,
    pub(crate) proxy_auth: Option<&'a str>,
}

pub(crate) fn validate_request_headers<'a>(
    headers: &'a [(String, String)],
    user_agent: Option<&str>,
    max_headers: usize,
) -> Result<HeaderFlags<'a>> {
    // Allow one extra input header for a single `Proxy-Authorization` stripped when no
    // plain-HTTP proxy is used; exact limits are enforced below and in `build_request_head`.
    if headers.len() > max_headers.saturating_add(1) {
        return Err(Error::TooManyHeaders {
            count: headers.len(),
            max: max_headers,
        });
    }
    let mut flags = HeaderFlags::default();
    for (name, value) in headers {
        validate_header_name(name)?;
        validate_header_value(value)?;
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(Error::InvalidHeader(
                "Transfer-Encoding is managed by rune-http".to_owned(),
            ));
        }
        if name.eq_ignore_ascii_case("content-length") {
            return Err(Error::InvalidHeader(
                "Content-Length is managed by rune-http".to_owned(),
            ));
        }
        if name.eq_ignore_ascii_case("host") {
            if flags.has_host {
                return Err(Error::InvalidHeader(
                    "duplicate Host header in request".to_owned(),
                ));
            }
            flags.has_host = true;
        } else if name.eq_ignore_ascii_case("connection") {
            flags.has_connection = true;
        } else if name.eq_ignore_ascii_case("user-agent") {
            flags.has_user_agent = true;
        } else if name.eq_ignore_ascii_case("proxy-authorization") {
            if flags.proxy_auth.is_some() {
                return Err(Error::InvalidHeader(
                    "duplicate Proxy-Authorization header in request".to_owned(),
                ));
            }
            flags.proxy_auth = Some(value.as_str());
        }
    }
    if flags.proxy_auth.is_none() && headers.len() > max_headers {
        return Err(Error::TooManyHeaders {
            count: headers.len(),
            max: max_headers,
        });
    }
    if !flags.has_user_agent
        && let Some(ua) = user_agent
    {
        validate_header_value(ua)?;
    }
    Ok(flags)
}

pub(crate) fn build_request_head(
    request: &Request,
    url: &Url,
    flags: HeaderFlags<'_>,
    user_agent: Option<&str>,
    http_proxy: Option<&ProxyEndpoint>,
    max_header_bytes: usize,
    max_headers: usize,
) -> Result<Vec<u8>> {
    let mut wire = String::with_capacity(256);
    wire.push_str(request.method.as_str());
    wire.push(' ');
    if http_proxy.is_some() {
        wire.push_str(&url.absolute_form());
    } else {
        wire.push_str(url.path_and_query());
    }
    wire.push_str(" HTTP/1.1\r\n");

    let mut total_headers = request.headers.len();
    if !flags.has_host {
        total_headers += 1;
        wire.push_str("Host: ");
        wire.push_str(&url.host_header());
        wire.push_str("\r\n");
    }
    if !flags.has_connection {
        total_headers += 1;
        wire.push_str("Connection: close\r\n");
    }
    if !flags.has_user_agent
        && let Some(ua) = user_agent
    {
        total_headers += 1;
        wire.push_str("User-Agent: ");
        wire.push_str(ua);
        wire.push_str("\r\n");
    }
    if flags.proxy_auth.is_none()
        && let Some(proxy) = http_proxy
        && let Some(auth) = &proxy.auth_header
    {
        total_headers += 1;
        wire.push_str("Proxy-Authorization: ");
        wire.push_str(auth);
        wire.push_str("\r\n");
    }
    for (name, value) in &request.headers {
        if http_proxy.is_none() && name.eq_ignore_ascii_case("proxy-authorization") {
            total_headers -= 1;
            continue;
        }
        wire.push_str(name);
        wire.push_str(": ");
        wire.push_str(value);
        wire.push_str("\r\n");
    }
    if let Some(body) = &request.body {
        total_headers += 1;
        write!(wire, "Content-Length: {}\r\n", body.len()).ok();
    } else if matches!(request.method, Method::Post | Method::Put) {
        total_headers += 1;
        wire.push_str("Content-Length: 0\r\n");
    }
    if total_headers > max_headers {
        return Err(Error::TooManyHeaders {
            count: total_headers,
            max: max_headers,
        });
    }
    wire.push_str("\r\n");

    if wire.len() > max_header_bytes {
        return Err(Error::HeaderTooLarge {
            size: wire.len(),
            max: max_header_bytes,
        });
    }
    Ok(wire.into_bytes())
}
