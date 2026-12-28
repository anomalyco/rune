//! Built-in `rune-http` + OS-native TLS HTTP transport (`feature = "net"` on desktop).

#![forbid(unsafe_code)]

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rune_http::{Client, ClientConfig, ProxyConfig, Request, Response, Url};

#[cfg(debug_assertions)]
use super::loopback;
use super::tls::{NativeTlsConnector, is_tls_error};
use super::{HttpRequest, HttpResponse, Transport, TransportError};
#[cfg(debug_assertions)]
use crate::feed::is_loopback_http;
use crate::feed::{allowed_update_url, requires_https, resolve_asset_url};

const MAX_HTTPS_REDIRECTS: usize = 5;
pub(super) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const DEFAULT_HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const MAX_RESPONSE_HEADER_SIZE: usize = 64 * 1024;

#[allow(clippy::disallowed_methods)] // `net` does not depend on `rune-core`
pub(super) fn monotonic_now() -> Instant {
    Instant::now()
}

fn build_https_client() -> Client {
    let config = ClientConfig::new()
        .max_header_bytes(MAX_RESPONSE_HEADER_SIZE)
        .connect_timeout(Some(DEFAULT_CONNECT_TIMEOUT))
        .header_timeout(Some(DEFAULT_HEADER_TIMEOUT))
        .timeout(None)
        .proxy(ProxyConfig::FromEnv);
    Client::with_config(config).with_tls(Arc::new(NativeTlsConnector))
}

/// Resolves an HTTPS redirect `Location` (full `https://`, origin-relative `/...`, or
/// path-relative) against `current_url`, strictly enforcing `https://` and rejecting downgrades,
/// protocol-relative URLs, control bytes, and `..` traversal.
pub(crate) fn resolve_https_redirect(
    current_url: &str,
    location: &str,
) -> Result<String, TransportError> {
    let trimmed = location.trim();
    if trimmed.is_empty() {
        return Err(TransportError::RedirectRefused(
            "redirect has empty Location header".to_owned(),
        ));
    }
    let before_qf = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    if before_qf.contains("://") && !trimmed.starts_with("https://") {
        return Err(TransportError::RedirectRefused(format!(
            "refusing redirect from HTTPS to non-HTTPS target: {trimmed}"
        )));
    }
    let resolved = resolve_asset_url(current_url, trimmed, true)
        .map_err(|e| TransportError::RedirectRefused(e.to_string()))?;
    if !resolved.starts_with("https://") || !allowed_update_url(&resolved) {
        return Err(TransportError::RedirectRefused(format!(
            "refusing redirect from HTTPS to non-HTTPS target: {resolved}"
        )));
    }
    Ok(resolved)
}

/// Built-in `rune-http` + OS-native TLS HTTP transport (`feature = "net"`).
///
/// Uses each platform's native TLS stack and system certificate store (Schannel on Windows,
/// `Security.framework` on macOS, runtime-`dlopen` OpenSSL on Linux/BSD) with TLS 1.2+ enforced,
/// environment HTTP/HTTPS proxy and `CONNECT` tunneling, `Range` / `206` support, per-request
/// [`HttpRequest::timeout`] (separating connect/header timeouts from long streaming body reads),
/// manual HTTPS-only redirect validation (up to 5 hops), and a dedicated debug-only loopback
/// transport with single-connection HTTP/1.1 keep-alive reuse, zero redirects, and no proxy.
pub struct UreqTransport {
    timeout: Duration,
    https_client: OnceLock<Client>,
    #[cfg(debug_assertions)]
    loopback_pool: OnceLock<loopback::LoopbackPool>,
}

impl Default for UreqTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl UreqTransport {
    pub fn new() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            https_client: OnceLock::new(),
            #[cfg(debug_assertions)]
            loopback_pool: OnceLock::new(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn execute_https(
        &self,
        url: &str,
        headers: &[(String, String)],
        total_timeout: Option<Duration>,
        idle_timeout: Option<Duration>,
    ) -> Result<Response, TransportError> {
        let client = self.https_client.get_or_init(build_https_client);
        let connect_timeout =
            total_timeout.map_or(DEFAULT_CONNECT_TIMEOUT, |t| t.min(DEFAULT_CONNECT_TIMEOUT));
        let header_timeout =
            total_timeout.map_or(DEFAULT_HEADER_TIMEOUT, |t| t.min(DEFAULT_HEADER_TIMEOUT));
        let mut request = Request::get(url)
            .connect_timeout(connect_timeout)
            .header_timeout(header_timeout);
        if let Some(total) = total_timeout {
            request = request.timeout(total);
        }
        if let Some(idle) = idle_timeout {
            request = request.read_timeout(idle);
        }
        request.headers = headers.to_vec();
        client.send(&request).map_err(map_http_err)
    }

    fn send_request(
        &self,
        req: &HttpRequest,
        idle_timeout: Option<Duration>,
    ) -> Result<HttpResponse, TransportError> {
        if !allowed_update_url(&req.url) {
            return Err(TransportError::Policy(format!(
                "refusing disallowed update URL: {}",
                req.url
            )));
        }
        if idle_timeout == Some(Duration::ZERO) {
            return Err(TransportError::Network(
                "HTTP timeout: read timeout".to_owned(),
            ));
        }

        let total_timeout = match idle_timeout {
            Some(_) => req.timeout,
            None => Some(req.timeout.unwrap_or(self.timeout)),
        };

        #[cfg(debug_assertions)]
        if is_loopback_http(&req.url) {
            let pool = self.loopback_pool.get_or_init(loopback::LoopbackPool::new);
            return loopback::send(pool, &req.url, &req.headers, total_timeout, idle_timeout);
        }

        let deadline = total_timeout.and_then(|d| monotonic_now().checked_add(d));
        let mut current_url = req.url.clone();
        let mut active_headers = req.headers.clone();
        let mut crossed_origin = false;
        for _ in 0..=MAX_HTTPS_REDIRECTS {
            if requires_https(&current_url) && !current_url.starts_with("https://") {
                return Err(TransportError::RedirectRefused(format!(
                    "refusing HTTPS downgrade to {current_url}"
                )));
            }
            let remaining = match (total_timeout, deadline) {
                (Some(_), Some(limit)) => {
                    let rem = limit.saturating_duration_since(monotonic_now());
                    if rem.is_zero() {
                        return Err(TransportError::Network(
                            "HTTP timeout: request timeout".to_owned(),
                        ));
                    }
                    Some(rem)
                }
                (Some(total), None) => Some(total),
                (None, _) => None,
            };
            let resp = self.execute_https(&current_url, &active_headers, remaining, idle_timeout)?;
            let status = resp.status();
            if !is_redirect_status(status) {
                return Ok(Self::into_http_response(resp));
            }
            let Some(loc) = resp.header("location") else {
                return Err(TransportError::RedirectRefused(format!(
                    "redirect {status} missing Location header"
                )));
            };
            let next_url = resolve_https_redirect(&current_url, loc)?;
            advance_redirect_headers(
                &current_url,
                &next_url,
                &mut crossed_origin,
                &mut active_headers,
            );
            current_url = next_url;
        }
        Err(TransportError::RedirectRefused(
            "too many HTTPS redirects".to_owned(),
        ))
    }

    fn into_http_response(resp: Response) -> HttpResponse {
        let (status, headers, body) = resp.into_parts();
        let mut headers = headers.into_vec();
        for (k, _) in &mut headers {
            k.make_ascii_lowercase();
        }
        HttpResponse {
            status,
            headers,
            body: Box::new(body),
        }
    }
}

pub(super) fn map_http_err(err: rune_http::Error) -> TransportError {
    if is_tls_error(&err) {
        TransportError::Tls(err.to_string())
    } else {
        TransportError::Network(err.to_string())
    }
}

pub(super) fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Returns `true` when `a` and `b` parse as `http://` or `https://` URLs with matching
/// ASCII-lowercased scheme, ASCII-lowercased host (including bracketed IPv6 literals, without
/// collapsing trailing dots), and effective TCP port (`80` for `http`, `443` for `https`).
///
/// Fails closed (`false`) on unparseable URLs, unsupported schemes, or embedded userinfo.
pub(crate) fn same_url_origin(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    a.scheme() == b.scheme()
        && a.is_ipv6() == b.is_ipv6()
        && a.host() == b.host()
        && a.port() == b.port()
}

/// Removes `authorization`, `proxy-authorization`, and `cookie` request headers (ASCII
/// case-insensitively).
pub(crate) fn strip_sensitive_redirect_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("authorization")
            && !name.eq_ignore_ascii_case("proxy-authorization")
            && !name.eq_ignore_ascii_case("cookie")
    });
}

fn advance_redirect_headers(
    current_url: &str,
    next_url: &str,
    crossed_origin: &mut bool,
    headers: &mut Vec<(String, String)>,
) {
    if !*crossed_origin && !same_url_origin(current_url, next_url) {
        *crossed_origin = true;
        strip_sensitive_redirect_headers(headers);
    }
}

#[cfg(all(
    test,
    feature = "ed25519-sign",
    feature = "electron-yaml",
    feature = "in-app"
))]
impl UreqTransport {
    pub(crate) fn same_url_origin_for_test(a: &str, b: &str) -> bool {
        same_url_origin(a, b)
    }

    pub(crate) fn strip_sensitive_redirect_headers_for_test(headers: &mut Vec<(String, String)>) {
        strip_sensitive_redirect_headers(headers);
    }

    pub(crate) fn advance_redirect_headers_for_test(
        current_url: &str,
        next_url: &str,
        crossed_origin: &mut bool,
        headers: &mut Vec<(String, String)>,
    ) {
        advance_redirect_headers(current_url, next_url, crossed_origin, headers);
    }
}

impl Transport for UreqTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.send_request(req, None)
    }

    fn get_with_idle_timeout(
        &self,
        req: &HttpRequest,
        idle_timeout: Option<Duration>,
    ) -> Result<HttpResponse, TransportError> {
        self.send_request(req, idle_timeout)
    }
}
