//! Blocking HTTP/1.1 client and configuration.

use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs as _};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::chunked::{DEFAULT_MAX_CHUNK_LINE_BYTES, DEFAULT_MAX_TRAILER_BYTES};
use crate::error::{Error, Result};
use crate::headers::{DEFAULT_MAX_HEADER_BYTES, DEFAULT_MAX_HEADERS};
use crate::message::{Method, Request, Response, build_request_head, validate_request_headers};
use crate::parse::{BodyFraming, read_final_response_head};
use crate::proxy::{ProxyConfig, establish_connect_tunnel, resolve_proxy};
use crate::stream::{
    BodyReader, DeadlineStream, IoStream, PrefixedStream, SharedDeadline, TlsConnector,
    monotonic_now, write_all_retry,
};
use crate::url::{Scheme, Url};

/// Default TCP/proxy/TLS connect timeout (30 seconds).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default response-header timeout (60 seconds).
pub const DEFAULT_HEADER_TIMEOUT: Duration = Duration::from_secs(60);

/// Default global request timeout covering connect, headers, and streaming body (60 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

const MIN_CONNECT_TIMEOUT: Duration = Duration::from_millis(1);

/// Configuration for [`Client`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientConfig {
    pub connect_timeout: Option<Duration>,
    pub header_timeout: Option<Duration>,
    pub timeout: Option<Duration>,
    pub max_header_bytes: usize,
    pub max_headers: usize,
    pub max_chunk_line_bytes: usize,
    pub max_trailer_bytes: usize,
    pub proxy: ProxyConfig,
    pub user_agent: Option<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Some(DEFAULT_CONNECT_TIMEOUT),
            header_timeout: Some(DEFAULT_HEADER_TIMEOUT),
            timeout: Some(DEFAULT_TIMEOUT),
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_headers: DEFAULT_MAX_HEADERS,
            max_chunk_line_bytes: DEFAULT_MAX_CHUNK_LINE_BYTES,
            max_trailer_bytes: DEFAULT_MAX_TRAILER_BYTES,
            proxy: ProxyConfig::FromEnv,
            user_agent: None,
        }
    }
}

impl ClientConfig {
    /// Creates a configuration with default timeouts, header limits, and environment proxy lookup.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn connect_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn header_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.header_timeout = timeout;
        self
    }

    pub fn timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn max_header_bytes(mut self, bytes: usize) -> Self {
        self.max_header_bytes = bytes;
        self
    }

    pub fn max_headers(mut self, count: usize) -> Self {
        self.max_headers = count;
        self
    }

    pub fn max_chunk_line_bytes(mut self, bytes: usize) -> Self {
        self.max_chunk_line_bytes = bytes;
        self
    }

    pub fn max_trailer_bytes(mut self, bytes: usize) -> Self {
        self.max_trailer_bytes = bytes;
        self
    }

    pub fn proxy(mut self, proxy: ProxyConfig) -> Self {
        self.proxy = proxy;
        self
    }

    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }
}

/// Blocking HTTP/1.1 client with zero external dependencies and no automatic redirects.
#[derive(Clone, Default)]
pub struct Client {
    config: ClientConfig,
    tls: Option<Arc<dyn TlsConnector>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("config", &self.config)
            .field("has_tls", &self.tls.is_some())
            .finish()
    }
}

impl Client {
    /// Creates a client with [`ClientConfig::default`] and no TLS connector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a client with `config` and no TLS connector.
    pub fn with_config(config: ClientConfig) -> Self {
        Self { config, tls: None }
    }

    /// Attaches a [`TlsConnector`] for `https://` requests.
    pub fn with_tls(mut self, tls: Arc<dyn TlsConnector>) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Returns the client's active configuration.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// Convenience wrapper that sends a plain `GET` request to `url`.
    pub fn get(&self, url: impl Into<String>) -> Result<Response> {
        self.send(&Request::get(url))
    }

    /// Executes `request` and returns the parsed response headers with a streaming body.
    ///
    /// Never follows HTTP redirects automatically and does not treat non-2xx statuses as errors.
    pub fn send(&self, request: &Request) -> Result<Response> {
        let url = Url::parse(&request.url)?;
        let flags = validate_request_headers(
            &request.headers,
            self.config.user_agent.as_deref(),
            self.config.max_headers,
        )?;
        if url.scheme() == Scheme::Https && self.tls.is_none() {
            return Err(Error::Tls(
                "HTTPS request requires a configured TlsConnector".to_owned(),
            ));
        }

        let proxy = resolve_proxy(&self.config.proxy, &url)?;
        if let Some(ep) = &proxy
            && ep.scheme == Scheme::Https
            && self.tls.is_none()
        {
            return Err(Error::Tls(
                "HTTPS proxy requires a configured TlsConnector".to_owned(),
            ));
        }
        let http_proxy = if url.scheme() == Scheme::Http {
            proxy.as_ref()
        } else {
            None
        };
        let head_bytes = build_request_head(
            request,
            &url,
            flags,
            self.config.user_agent.as_deref(),
            http_proxy,
            self.config.max_header_bytes,
            self.config.max_headers,
        )?;

        let started = monotonic_now();
        let global_deadline = request
            .timeout
            .or(self.config.timeout)
            .and_then(|d| started.checked_add(d));
        let connect_deadline = earlier(
            global_deadline,
            request
                .connect_timeout
                .or(self.config.connect_timeout)
                .and_then(|d| started.checked_add(d)),
        );

        let tcp = match &proxy {
            Some(ep) => dial_tcp(&ep.host, ep.port, connect_deadline, true)?,
            None => dial_tcp(url.host(), url.port(), connect_deadline, false)?,
        };
        check_deadline(connect_deadline, "connect timeout")?;
        check_deadline(global_deadline, "request timeout")?;

        let shared = SharedDeadline::new(connect_deadline);
        let mut stream: Box<dyn IoStream> = Box::new(DeadlineStream::new(tcp, shared.clone()));
        let mut seed = Vec::new();

        if let Some(ep) = &proxy
            && ep.scheme == Scheme::Https
        {
            let Some(tls) = &self.tls else {
                return Err(Error::Tls(
                    "HTTPS proxy requires a configured TlsConnector".to_owned(),
                ));
            };
            stream = match tls.connect(&ep.host, stream) {
                Ok(upgraded) => upgraded,
                Err(Error::Io(err)) => return Err(Error::from(err)),
                Err(err) => return Err(err),
            };
            check_deadline(connect_deadline, "connect timeout")?;
            check_deadline(global_deadline, "request timeout")?;
        }

        if let Some(ep) = &proxy
            && url.scheme() == Scheme::Https
        {
            seed = establish_connect_tunnel(
                stream.as_mut(),
                &url,
                flags.proxy_auth.or(ep.auth_header.as_deref()),
                self.config.max_header_bytes,
                self.config.max_headers,
            )?;
            check_deadline(connect_deadline, "connect timeout")?;
            check_deadline(global_deadline, "request timeout")?;
        }

        if url.scheme() == Scheme::Https {
            let Some(tls) = &self.tls else {
                return Err(Error::Tls(
                    "HTTPS request requires a configured TlsConnector".to_owned(),
                ));
            };
            if !seed.is_empty() {
                stream = Box::new(PrefixedStream::new(std::mem::take(&mut seed), stream));
            }
            stream = match tls.connect(url.host(), stream) {
                Ok(upgraded) => upgraded,
                Err(Error::Io(err)) => return Err(Error::from(err)),
                Err(err) => return Err(err),
            };
        }

        check_deadline(connect_deadline, "connect timeout")?;
        check_deadline(global_deadline, "request timeout")?;
        let after_connect = monotonic_now();
        let header_deadline = earlier(
            global_deadline,
            request
                .header_timeout
                .or(self.config.header_timeout)
                .and_then(|d| after_connect.checked_add(d)),
        );
        shared.set(header_deadline);

        write_all_retry(stream.as_mut(), &head_bytes)?;
        if let Some(body) = &request.body
            && !body.is_empty()
        {
            write_all_retry(stream.as_mut(), body)?;
        }

        let parsed = read_final_response_head(
            stream.as_mut(),
            &mut seed,
            self.config.max_header_bytes,
            self.config.max_headers,
        )?;

        shared.set(global_deadline);

        let body = if request.method == Method::Head {
            BodyReader::empty()
        } else {
            let prefixed = PrefixedStream::new(seed, stream);
            match parsed.framing {
                BodyFraming::None | BodyFraming::ContentLength(0) => BodyReader::empty(),
                BodyFraming::ContentLength(len) => BodyReader::fixed(prefixed, len),
                BodyFraming::Chunked => BodyReader::chunked(
                    prefixed,
                    self.config.max_chunk_line_bytes,
                    self.config.max_trailer_bytes,
                ),
                BodyFraming::UntilEof => BodyReader::until_eof(prefixed),
            }
        };

        Ok(Response::new(
            parsed.status,
            parsed.reason,
            parsed.headers,
            parsed.content_length,
            body,
        ))
    }
}

fn check_deadline(deadline: Option<Instant>, context: &str) -> Result<()> {
    if let Some(limit) = deadline
        && monotonic_now() >= limit
    {
        return Err(Error::Timeout(context.to_owned()));
    }
    Ok(())
}

fn resolve_addrs(host: &str, port: u16, deadline: Option<Instant>) -> Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addrs = match deadline {
        Some(limit) => {
            let Some(remaining) = limit.checked_duration_since(monotonic_now()) else {
                return Err(Error::Timeout(format!("DNS timeout for {host}:{port}")));
            };
            if remaining.is_zero() {
                return Err(Error::Timeout(format!("DNS timeout for {host}:{port}")));
            }
            let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<SocketAddr>>>(1);
            let host_owned = host.to_owned();
            thread::Builder::new()
                .name("rune-http-dns".to_owned())
                .spawn(move || {
                    let res: io::Result<Vec<SocketAddr>> = (host_owned.as_str(), port)
                        .to_socket_addrs()
                        .map(Iterator::collect);
                    tx.send(res).ok();
                })
                .map_err(|err| {
                    Error::Dns(format!("{host}:{port}: spawn resolver thread: {err}"))
                })?;
            match rx.recv_timeout(remaining) {
                Ok(res) => res.map_err(|err| Error::Dns(format!("{host}:{port}: {err}")))?,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(Error::Timeout(format!("DNS timeout for {host}:{port}")));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Dns(format!("{host}:{port}: resolver thread exited")));
                }
            }
        }
        None => (host, port)
            .to_socket_addrs()
            .map_err(|err| Error::Dns(format!("{host}:{port}: {err}")))?
            .collect(),
    };
    if addrs.is_empty() {
        return Err(Error::Dns(format!("{host}:{port}: no addresses resolved")));
    }
    Ok(addrs)
}

fn dial_tcp(
    host: &str,
    port: u16,
    deadline: Option<Instant>,
    is_proxy: bool,
) -> Result<TcpStream> {
    if let Some(limit) = deadline
        && limit <= monotonic_now()
    {
        return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
    }

    let addrs = resolve_addrs(host, port, deadline)?;
    let mut last_err: Option<io::Error> = None;

    for addr in addrs {
        let attempt = match deadline {
            Some(limit) => {
                let Some(rem) = limit.checked_duration_since(monotonic_now()) else {
                    return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
                };
                if rem.is_zero() {
                    return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
                }
                TcpStream::connect_timeout(&addr, rem.max(MIN_CONNECT_TIMEOUT))
            }
            None => TcpStream::connect(addr),
        };
        match attempt {
            Ok(stream) => {
                stream.set_nodelay(true).ok();
                return Ok(stream);
            }
            Err(err) => {
                if err.kind() == io::ErrorKind::TimedOut
                    && deadline.is_some_and(|limit| limit <= monotonic_now())
                {
                    return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
                }
                last_err = Some(err);
            }
        }
    }

    match last_err {
        Some(err) if err.kind() == io::ErrorKind::TimedOut => {
            Err(Error::Timeout(format!("connect timeout for {host}:{port}")))
        }
        Some(err) if is_proxy => Err(Error::ProxyFailed(format!(
            "connect to proxy {host}:{port}: {err}"
        ))),
        Some(err) => Err(Error::Connect(format!("{host}:{port}: {err}"))),
        None => Err(Error::Connect(format!("{host}:{port}: no addresses tried"))),
    }
}

fn earlier(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}
