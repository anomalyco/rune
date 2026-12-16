//! Built-in `ureq` + OS-native TLS HTTP transport (`feature = "net"` on desktop).

#![forbid(unsafe_code)]

use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use super::tls::{NativeTlsConnector, is_tls_error};
use super::{HttpRequest, HttpResponse, Transport, TransportError};
#[cfg(debug_assertions)]
use crate::feed::is_loopback_http;
use crate::feed::{allowed_update_url, requires_https, resolve_asset_url};

const MAX_HTTPS_REDIRECTS: usize = 5;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const INPUT_BUFFER_SIZE: usize = 64 * 1024 + 1;
const OUTPUT_BUFFER_SIZE: usize = 32 * 1024;
const MAX_RESPONSE_HEADER_SIZE: usize = 64 * 1024;

fn build_https_agent() -> ureq::Agent {
    use ureq::unversioned::transport::{ConnectProxyConnector, Connector, TcpConnector};

    let config = ureq::Agent::config_builder()
        .input_buffer_size(INPUT_BUFFER_SIZE)
        .output_buffer_size(OUTPUT_BUFFER_SIZE)
        .max_response_header_size(MAX_RESPONSE_HEADER_SIZE)
        .max_idle_connections(1)
        .max_idle_connections_per_host(1)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(DEFAULT_CONNECT_TIMEOUT))
        .build();
    let chain =
        ().chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(NativeTlsConnector);
    ureq::Agent::with_parts(
        config,
        chain,
        ureq::unversioned::resolver::DefaultResolver::default(),
    )
}

#[cfg(debug_assertions)]
fn build_loopback_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .input_buffer_size(INPUT_BUFFER_SIZE)
        .output_buffer_size(OUTPUT_BUFFER_SIZE)
        .max_response_header_size(MAX_RESPONSE_HEADER_SIZE)
        .max_idle_connections(1)
        .max_idle_connections_per_host(1)
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false)
        .timeout_connect(Some(DEFAULT_CONNECT_TIMEOUT))
        .build()
        .into()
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

/// Built-in `ureq` + OS-native TLS HTTP transport (`feature = "net"`).
///
/// Uses each platform's native TLS stack and system certificate store (Schannel on Windows,
/// `Security.framework` on macOS, runtime-`dlopen` OpenSSL on Linux/BSD) with TLS 1.2+ enforced,
/// `max_idle_connections(1)`, `max_idle_connections_per_host(1)`, per-request
/// [`HttpRequest::timeout`] (separating connect/header timeouts from long streaming body reads),
/// and a dedicated debug-only loopback agent with `.max_redirects(0)` and `.proxy(None)`.
pub struct UreqTransport {
    timeout: Duration,
    https_agent: OnceLock<ureq::Agent>,
    #[cfg(debug_assertions)]
    loopback_agent: OnceLock<ureq::Agent>,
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
            https_agent: OnceLock::new(),
            #[cfg(debug_assertions)]
            loopback_agent: OnceLock::new(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn send_once(
        agent: &ureq::Agent,
        url: &str,
        headers: &[(String, String)],
        total_timeout: Duration,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let connect_timeout = total_timeout.min(DEFAULT_CONNECT_TIMEOUT);
        let header_timeout = total_timeout.min(DEFAULT_HEADER_TIMEOUT);
        let mut builder = agent
            .get(url)
            .config()
            .timeout_connect(Some(connect_timeout))
            .timeout_recv_response(Some(header_timeout))
            .timeout_global(Some(total_timeout))
            .build();
        for (k, v) in headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        builder.call()
    }

    fn execute_https(
        &self,
        url: &str,
        headers: &[(String, String)],
        total_timeout: Duration,
    ) -> Result<ureq::http::Response<ureq::Body>, TransportError> {
        let agent = self.https_agent.get_or_init(build_https_agent);
        Self::send_once(agent, url, headers, total_timeout).map_err(map_ureq_err)
    }

    fn into_http_response(resp: ureq::http::Response<ureq::Body>) -> HttpResponse {
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|val| (k.as_str().to_owned(), val.to_owned()))
            })
            .collect();
        let body: Box<dyn Read + Send> = Box::new(resp.into_body().into_reader());
        HttpResponse {
            status,
            headers,
            body,
        }
    }
}

fn map_ureq_err(err: ureq::Error) -> TransportError {
    if is_tls_error(&err) {
        TransportError::Tls(err.to_string())
    } else {
        TransportError::Network(err.to_string())
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

impl Transport for UreqTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if !allowed_update_url(&req.url) {
            return Err(TransportError::Policy(format!(
                "refusing disallowed update URL: {}",
                req.url
            )));
        }

        let total_timeout = req.timeout.unwrap_or(self.timeout);

        #[cfg(debug_assertions)]
        if is_loopback_http(&req.url) {
            let agent = self.loopback_agent.get_or_init(build_loopback_agent);
            let resp = Self::send_once(agent, &req.url, &req.headers, total_timeout)
                .map_err(map_ureq_err)?;
            let status = resp.status().as_u16();
            if is_redirect_status(status) {
                return Err(TransportError::RedirectRefused(format!(
                    "refusing redirect ({status}) on loopback transport"
                )));
            }
            return Ok(Self::into_http_response(resp));
        }

        let mut current_url = req.url.clone();
        for _ in 0..=MAX_HTTPS_REDIRECTS {
            if requires_https(&current_url) && !current_url.starts_with("https://") {
                return Err(TransportError::RedirectRefused(format!(
                    "refusing HTTPS downgrade to {current_url}"
                )));
            }
            let resp = self.execute_https(&current_url, &req.headers, total_timeout)?;
            let status = resp.status().as_u16();
            if !is_redirect_status(status) {
                return Ok(Self::into_http_response(resp));
            }
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(TransportError::RedirectRefused(format!(
                    "redirect {status} missing Location header"
                )));
            };
            current_url = resolve_https_redirect(&current_url, loc)?;
        }
        Err(TransportError::RedirectRefused(
            "too many HTTPS redirects".to_owned(),
        ))
    }
}
