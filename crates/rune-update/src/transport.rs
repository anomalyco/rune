//! HTTP transport abstraction, exact-size streaming [`VerifiedBodyReader`], and optional
//! `ureq`/`rustls` backend (`feature = "net"` on desktop).

#![forbid(unsafe_code)]

use std::fmt;
use std::io::{self, Read, Write};
use std::time::Duration;

use crate::model::{Checksum, UpdateError};

/// Outgoing HTTP GET request passed to [`Transport::get`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub timeout: Option<Duration>,
}

/// Incoming HTTP response returned by [`Transport::get`].
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

impl HttpResponse {
    /// Looks up the first response header matching `name` (ASCII case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Failure from executing an HTTP request via [`Transport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    Policy(String),
    RedirectRefused(String),
    Tls(String),
    Network(String),
    Io(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Policy(m)
            | Self::RedirectRefused(m)
            | Self::Tls(m)
            | Self::Network(m)
            | Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<TransportError> for UpdateError {
    fn from(err: TransportError) -> Self {
        match err {
            TransportError::Policy(m) | TransportError::RedirectRefused(m) => {
                UpdateError::verification(m)
            }
            TransportError::Tls(m) | TransportError::Network(m) | TransportError::Io(m) => {
                UpdateError::io(m)
            }
        }
    }
}

/// Pluggable HTTP GET transport. Apps with an existing TLS stack (such as `net-trust`) disable
/// `feature = "net"` and inject their own [`Transport`] with zero duplicate `rustls` roots.
pub trait Transport: Send + Sync {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
enum StreamingHasher {
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
impl StreamingHasher {
    fn for_checksum(expected: &Checksum) -> Self {
        use sha2::Digest as _;
        match expected {
            Checksum::Sha256(_) => Self::Sha256(sha2::Sha256::new()),
            Checksum::Sha512(_) => Self::Sha512(sha2::Sha512::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        use sha2::Digest as _;
        match self {
            Self::Sha256(h) => h.update(data),
            Self::Sha512(h) => h.update(data),
        }
    }

    fn matches(self, expected: &Checksum) -> bool {
        use sha2::Digest as _;
        match (self, expected) {
            (Self::Sha256(h), Checksum::Sha256(exp)) => ct_eq(&h.finalize(), exp),
            (Self::Sha512(h), Checksum::Sha512(exp)) => ct_eq(&h.finalize(), exp),
            _ => false,
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Streaming reader wrapper that enforces exact byte length (`size`) and cryptographic checksum
/// (`SHA-256` or `SHA-512`) inline before EOF succeeds:
/// - Fails with `UnexpectedEof` if the stream ends at `size - 1` (or any byte count `< size`).
/// - Fails immediately with `InvalidData` on byte `size + 1` (trailing bytes past declared size).
/// - Verifies the streaming digest once exact `size` bytes and clean EOF are observed, failing
///   with `InvalidData` on any bitflip before the caller can mark a file executable or promote it.
pub struct VerifiedBodyReader<R> {
    inner: R,
    expected_size: u64,
    expected_checksum: Checksum,
    bytes_read: u64,
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    hasher: Option<StreamingHasher>,
    verified: bool,
    failed: bool,
}

impl<R: Read> VerifiedBodyReader<R> {
    pub fn new(inner: R, expected_size: u64, expected_checksum: Checksum) -> Self {
        Self {
            inner,
            expected_size,
            expected_checksum,
            bytes_read: 0,
            #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
            hasher: Some(StreamingHasher::for_checksum(&expected_checksum)),
            verified: false,
            failed: false,
        }
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    pub fn expected_checksum(&self) -> Checksum {
        self.expected_checksum
    }

    pub fn is_verified(&self) -> bool {
        self.verified
    }

    fn verify_trailing_and_digest(&mut self) -> io::Result<()> {
        if self.verified {
            return Ok(());
        }
        // Probe for byte `size + 1`: any trailing byte is an immediate integrity violation.
        let mut probe = [0u8; 1];
        loop {
            match self.inner.read(&mut probe) {
                Ok(0) => break,
                Ok(_) => {
                    self.failed = true;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "response body exceeded declared size ({} bytes)",
                            self.expected_size
                        ),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.failed = true;
                    return Err(e);
                }
            }
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        {
            let matched = self
                .hasher
                .take()
                .is_some_and(|h| h.matches(&self.expected_checksum));
            if !matched {
                self.failed = true;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "checksum mismatch (expected {})",
                        self.expected_checksum.to_tagged_string()
                    ),
                ));
            }
            self.verified = true;
            Ok(())
        }
        #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
        {
            self.failed = true;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "streaming digest verification is unavailable on this target",
            ))
        }
    }
}

impl<R: Read> Read for VerifiedBodyReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "verified body reader already failed",
            ));
        }
        if self.verified {
            return Ok(0);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let remaining = self.expected_size.saturating_sub(self.bytes_read);
        if remaining == 0 {
            self.verify_trailing_and_digest()?;
            return Ok(0);
        }
        // Read up to `remaining + 1` bytes when `buf` is large enough so an over-length payload
        // fails immediately on byte `size + 1` without waiting for another read call.
        let want = (remaining.saturating_add(1)).min(buf.len() as u64) as usize;
        let n = match self.inner.read(&mut buf[..want]) {
            Ok(n) => n,
            Err(e) => {
                self.failed = true;
                return Err(e);
            }
        };
        if n == 0 {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "unexpected EOF after {} of {} declared bytes",
                    self.bytes_read, self.expected_size
                ),
            ));
        }
        if (n as u64) > remaining {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "response body exceeded declared size ({} bytes)",
                    self.expected_size
                ),
            ));
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        if let Some(ref mut hasher) = self.hasher {
            hasher.update(&buf[..n]);
        }
        self.bytes_read += n as u64;
        Ok(n)
    }
}

/// Streams `reader` into `writer` through [`VerifiedBodyReader`], invoking `on_progress(read, total)`
/// as chunks arrive and verifying exact byte count + digest before returning `Ok(total)`.
pub fn copy_verified<R: Read, W: Write>(
    reader: R,
    writer: &mut W,
    expected_size: u64,
    expected_checksum: Checksum,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<u64, UpdateError> {
    let mut verified = VerifiedBodyReader::new(reader, expected_size, expected_checksum);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = verified.read(&mut buf).map_err(|e| {
            if e.kind() == io::ErrorKind::InvalidData {
                UpdateError::verification(e.to_string())
            } else {
                UpdateError::io(e.to_string())
            }
        })?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| UpdateError::io(format!("writing verified payload: {e}")))?;
        on_progress(verified.bytes_read(), expected_size);
    }
    if !verified.is_verified() {
        return Err(UpdateError::verification("payload verification incomplete"));
    }
    Ok(verified.bytes_read())
}

#[cfg(all(
    feature = "net",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
mod net_ureq {
    use std::collections::HashSet;
    use std::io::{Read, Write};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use ureq::unversioned::transport::Buffers as _;

    use super::{HttpRequest, HttpResponse, Transport, TransportError};
    use crate::feed::{allowed_update_url, is_loopback_http, requires_https};

    const MAX_HTTPS_REDIRECTS: usize = 5;
    const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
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
                let mut unique: Vec<rustls::pki_types::CertificateDer<'_>> =
                    Vec::with_capacity(cap);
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

    fn build_https_agent(kind: TlsKind, timeout: Duration) -> ureq::Agent {
        use ureq::unversioned::transport::{ConnectProxyConnector, Connector, TcpConnector};

        let config = ureq::Agent::config_builder()
            .input_buffer_size(INPUT_BUFFER_SIZE)
            .output_buffer_size(OUTPUT_BUFFER_SIZE)
            .max_response_header_size(MAX_RESPONSE_HEADER_SIZE)
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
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
    fn build_loopback_agent(timeout: Duration) -> ureq::Agent {
        ureq::Agent::config_builder()
            .input_buffer_size(INPUT_BUFFER_SIZE)
            .output_buffer_size(OUTPUT_BUFFER_SIZE)
            .max_response_header_size(MAX_RESPONSE_HEADER_SIZE)
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .max_redirects(0)
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .build()
            .into()
    }

    /// Built-in `ureq` + `rustls` HTTP transport (`feature = "net"`).
    ///
    /// Lazily shares one process-wide `Arc<rustls::ClientConfig>` uniting `rustls-native-certs`
    /// and `webpki-root-certs` (`max_idle_connections(1)`, `max_idle_connections_per_host(1)`),
    /// falls back lazily to WebPKI-only roots on certificate refusal, and uses a dedicated
    /// debug-only loopback agent with `.max_redirects(0)` and `.proxy(None)`.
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
        ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
            let mut builder = agent.get(url);
            for (k, v) in headers {
                builder = builder.header(k.as_str(), v.as_str());
            }
            builder.call()
        }

        fn execute_https(
            &self,
            url: &str,
            headers: &[(String, String)],
        ) -> Result<ureq::http::Response<ureq::Body>, TransportError> {
            let primary = self
                .https_agent
                .get_or_init(|| build_https_agent(TlsKind::SystemAndWebPki, self.timeout));
            match Self::send_once(primary, url, headers) {
                Ok(resp) => Ok(resp),
                Err(err) if is_certificate_refusal(&err) => {
                    let fallback = self
                        .fallback_agent
                        .get_or_init(|| build_https_agent(TlsKind::WebPkiOnly, self.timeout));
                    Self::send_once(fallback, url, headers).map_err(map_ureq_err)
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

            #[cfg(debug_assertions)]
            if is_loopback_http(&req.url) {
                let agent = self
                    .loopback_agent
                    .get_or_init(|| build_loopback_agent(req.timeout.unwrap_or(self.timeout)));
                let resp = Self::send_once(agent, &req.url, &req.headers).map_err(map_ureq_err)?;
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
                let resp = self.execute_https(&current_url, &req.headers)?;
                let status = resp.status().as_u16();
                if !is_redirect_status(status) {
                    return Ok(Self::into_http_response(resp));
                }
                let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                    return Err(TransportError::RedirectRefused(format!(
                        "redirect {status} missing Location header"
                    )));
                };
                if !loc.starts_with("https://") || !allowed_update_url(loc) {
                    return Err(TransportError::RedirectRefused(format!(
                        "refusing redirect from HTTPS to non-HTTPS target: {loc}"
                    )));
                }
                current_url = loc.to_owned();
            }
            Err(TransportError::RedirectRefused(
                "too many HTTPS redirects".to_owned(),
            ))
        }
    }
}

#[cfg(all(
    feature = "net",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub use net_ureq::UreqTransport;
