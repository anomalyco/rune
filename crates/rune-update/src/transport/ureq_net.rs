//! Built-in `ureq` + `rustls` HTTP transport (`feature = "net"` on desktop).

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ureq::unversioned::transport::Buffers as _;

use super::{HttpRequest, HttpResponse, Transport, TransportError};
use crate::feed::{allowed_update_url, is_loopback_http, requires_https, resolve_asset_url};

const MAX_HTTPS_REDIRECTS: usize = 5;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const INPUT_BUFFER_SIZE: usize = 64 * 1024 + 1;
const OUTPUT_BUFFER_SIZE: usize = 32 * 1024;
const MAX_RESPONSE_HEADER_SIZE: usize = 64 * 1024;

static SHARED_RUSTLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
static FALLBACK_WEBPKI_RUSTLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

fn finish_client_config(store: rustls::RootCertStore) -> Arc<rustls::ClientConfig> {
    #[allow(deprecated)]
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("default TLS protocol versions")
            .with_root_certificates(store)
            .with_no_client_auth(),
    )
}

fn shared_rustls_config() -> Arc<rustls::ClientConfig> {
    SHARED_RUSTLS
        .get_or_init(|| {
            let mut store = rustls::RootCertStore::empty();
            let system = rustls_native_certs::load_native_certs().certs;
            let cap = webpki_root_certs::TLS_SERVER_ROOT_CERTS.len() + system.len();
            let mut seen: HashSet<&[u8]> = HashSet::with_capacity(cap);
            let mut unique: Vec<rustls::pki_types::CertificateDer<'_>> = Vec::with_capacity(cap);
            for cert in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
                let der: &[u8] = cert.as_ref();
                if seen.insert(der) {
                    unique.push(rustls::pki_types::CertificateDer::from(der));
                }
            }
            for cert in &system {
                let der: &[u8] = cert.as_ref();
                if seen.insert(der) {
                    unique.push(rustls::pki_types::CertificateDer::from(der));
                }
            }
            store.add_parsable_certificates(unique);
            store.roots.shrink_to_fit();
            finish_client_config(store)
        })
        .clone()
}

fn fallback_webpki_rustls_config() -> Arc<rustls::ClientConfig> {
    FALLBACK_WEBPKI_RUSTLS
        .get_or_init(|| {
            let mut store = rustls::RootCertStore::empty();
            store.add_parsable_certificates(
                webpki_root_certs::TLS_SERVER_ROOT_CERTS
                    .iter()
                    .map(|c| rustls::pki_types::CertificateDer::from(c.as_ref())),
            );
            store.roots.shrink_to_fit();
            finish_client_config(store)
        })
        .clone()
}

fn is_certificate_refusal(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::Rustls(_) => true,
        ureq::Error::Io(io) => io.get_ref().is_some_and(|e| e.is::<rustls::Error>()),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug)]
enum TlsKind {
    SystemAndWebPki,
    WebPkiOnly,
}

#[derive(Debug)]
struct SharedRustlsConnector(TlsKind);

impl<In: ureq::unversioned::transport::Transport> ureq::unversioned::transport::Connector<In>
    for SharedRustlsConnector
{
    type Out = ureq::unversioned::transport::Either<In, SharedRustlsTransport>;

    fn connect(
        &self,
        details: &ureq::unversioned::transport::ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        use ureq::unversioned::transport::{Either, LazyBuffers, TransportAdapter};

        let Some(transport) = chained else {
            return Err(ureq::Error::Tls(
                "SharedRustlsConnector requires a chained transport",
            ));
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let authority = details
            .uri
            .authority()
            .ok_or(ureq::Error::Tls("Missing URI authority for TLS"))?;
        let host = authority.host();
        let bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        let name = rustls::pki_types::ServerName::try_from(bare)
            .map_err(|_| ureq::Error::Tls("invalid DNS name for TLS"))?
            .to_owned();
        let config = match self.0 {
            TlsKind::SystemAndWebPki => shared_rustls_config(),
            TlsKind::WebPkiOnly => fallback_webpki_rustls_config(),
        };
        let mut conn = rustls::ClientConnection::new(config, name)?;
        let mut sock = TransportAdapter::new(
            Box::new(transport) as Box<dyn ureq::unversioned::transport::Transport>,
            details.current_time.clone(),
        );
        sock.set_timeout(details.timeout);
        conn.complete_io(&mut sock)?;
        let stream = rustls::StreamOwned { conn, sock };
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(SharedRustlsTransport { buffers, stream })))
    }
}

struct SharedRustlsTransport {
    buffers: ureq::unversioned::transport::LazyBuffers,
    stream: rustls::StreamOwned<
        rustls::ClientConnection,
        ureq::unversioned::transport::TransportAdapter,
    >,
}

impl std::fmt::Debug for SharedRustlsTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedRustlsTransport").finish()
    }
}

impl ureq::unversioned::transport::Transport for SharedRustlsTransport {
    fn buffers(&mut self) -> &mut dyn ureq::unversioned::transport::Buffers {
        &mut self.buffers
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        self.stream.write_all(&self.buffers.output()[..amount])?;
        Ok(())
    }

    fn await_input(
        &mut self,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

fn build_https_agent(kind: TlsKind) -> ureq::Agent {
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
            .chain(SharedRustlsConnector(kind));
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

/// Built-in `ureq` + `rustls` HTTP transport (`feature = "net"`).
///
/// Lazily shares one process-wide `Arc<rustls::ClientConfig>` uniting `rustls-native-certs`
/// and `webpki-root-certs` (`max_idle_connections(1)`, `max_idle_connections_per_host(1)`),
/// falls back lazily to WebPKI-only roots on certificate refusal, honors per-request
/// [`HttpRequest::timeout`] (separating connect/header timeouts from long streaming body reads),
/// and uses a dedicated debug-only loopback agent with `.max_redirects(0)` and `.proxy(None)`.
pub struct UreqTransport {
    timeout: Duration,
    https_agent: OnceLock<ureq::Agent>,
    fallback_agent: OnceLock<ureq::Agent>,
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
            fallback_agent: OnceLock::new(),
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
        let primary = self
            .https_agent
            .get_or_init(|| build_https_agent(TlsKind::SystemAndWebPki));
        match Self::send_once(primary, url, headers, total_timeout) {
            Ok(resp) => Ok(resp),
            Err(err) if is_certificate_refusal(&err) => {
                let fallback = self
                    .fallback_agent
                    .get_or_init(|| build_https_agent(TlsKind::WebPkiOnly));
                Self::send_once(fallback, url, headers, total_timeout).map_err(map_ureq_err)
            }
            Err(err) => Err(map_ureq_err(err)),
        }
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
    if is_certificate_refusal(&err) {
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
