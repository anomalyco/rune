//! Blocking HTTP/1.1 client and configuration.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs as _};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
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

const DNS_MAX_WORKERS: usize = 2;
const DNS_MAX_QUEUE: usize = 16;
const DNS_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const DNS_CACHE_TTL: Duration = Duration::from_secs(5);
const DNS_MAX_CACHE_ENTRIES: usize = 32;
// RFC 1035 max domain name length; prevents oversized untrusted hostnames from bloating cache.
const DNS_MAX_HOST_LEN: usize = 253;

type DnsResolverFn = fn(&str, u16) -> io::Result<Vec<SocketAddr>>;

static DNS_POOL: OnceLock<Arc<DnsPool>> = OnceLock::new();

fn resolve_system(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    (host, port).to_socket_addrs().map(Iterator::collect)
}

fn global_dns_pool() -> &'static Arc<DnsPool> {
    DNS_POOL.get_or_init(|| {
        Arc::new(DnsPool::new(DNS_MAX_WORKERS, DNS_MAX_QUEUE, DNS_IDLE_TIMEOUT, resolve_system))
    })
}

fn remaining_after(deadline: Instant, now: Instant) -> Option<Duration> {
    deadline.checked_duration_since(now).filter(|d| !d.is_zero())
}

fn finish_resolve(
    host: &str,
    port: u16,
    res: io::Result<Arc<[SocketAddr]>>,
) -> Result<ResolvedAddrs> {
    let addrs = res.map_err(|err| Error::Dns(format!("{host}:{port}: {err}")))?;
    if addrs.is_empty() {
        return Err(Error::Dns(format!("{host}:{port}: no addresses resolved")));
    }
    Ok(ResolvedAddrs::Fresh(addrs))
}

#[derive(Debug)]
enum ResolvedAddrs {
    Literal(SocketAddr),
    Cached(Arc<[SocketAddr]>),
    Fresh(Arc<[SocketAddr]>),
}

impl ResolvedAddrs {
    fn as_slice(&self) -> &[SocketAddr] {
        match self {
            Self::Literal(addr) => std::slice::from_ref(addr),
            Self::Cached(addrs) | Self::Fresh(addrs) => addrs,
        }
    }
}

/// Bounded short-TTL DNS cache keyed by `(host, port)` using `std`'s default SipHash
/// `RandomState` to resist hash-flooding on untrusted hostnames.
#[derive(Default)]
struct DnsCache {
    entries: HashMap<(String, u16), (Instant, Arc<[SocketAddr]>)>,
}

impl DnsCache {
    fn is_fresh(inserted_at: Instant, now: Instant) -> bool {
        now.saturating_duration_since(inserted_at) < DNS_CACHE_TTL
    }

    fn get(&mut self, host: &str, port: u16, now: Instant) -> Option<Arc<[SocketAddr]>> {
        if host.len() > DNS_MAX_HOST_LEN || self.entries.is_empty() {
            return None;
        }
        let key = (host.to_owned(), port);
        match self.entries.get(&key) {
            Some((ts, addrs)) if Self::is_fresh(*ts, now) => Some(Arc::clone(addrs)),
            Some(_) => {
                self.entries.remove(&key);
                None
            }
            None => None,
        }
    }

    fn insert(&mut self, host: &str, port: u16, addrs: Arc<[SocketAddr]>, now: Instant) {
        if host.len() > DNS_MAX_HOST_LEN || addrs.is_empty() {
            return;
        }
        let key = (host.to_owned(), port);
        if self.entries.len() >= DNS_MAX_CACHE_ENTRIES && !self.entries.contains_key(&key) {
            self.entries.retain(|_, (ts, _)| Self::is_fresh(*ts, now));
            if self.entries.len() >= DNS_MAX_CACHE_ENTRIES {
                let oldest = self
                    .entries
                    .iter()
                    .min_by(|(ka, (ta, _)), (kb, (tb, _))| ta.cmp(tb).then_with(|| ka.cmp(kb)))
                    .map(|(k, _)| k.clone());
                if let Some(oldest) = oldest {
                    self.entries.remove(&oldest);
                }
            }
        }
        self.entries.insert(key, (now, addrs));
    }

    fn evict_if_same(&mut self, host: &str, port: u16, stale: &Arc<[SocketAddr]>) {
        if host.len() > DNS_MAX_HOST_LEN || self.entries.is_empty() {
            return;
        }
        let key = (host.to_owned(), port);
        if self.entries.get(&key).is_some_and(|(_, cached)| Arc::ptr_eq(cached, stale)) {
            self.entries.remove(&key);
        }
    }
}

struct DnsRequest {
    id: u64,
    host: String,
    port: u16,
    deadline: Instant,
    tx: mpsc::SyncSender<io::Result<Arc<[SocketAddr]>>>,
}

#[derive(Default)]
struct DnsPoolState {
    queue: VecDeque<DnsRequest>,
    workers: usize,
    busy_workers: usize,
    next_id: u64,
    cache: DnsCache,
}

impl DnsPoolState {
    fn pop_fresh_request(&mut self, now: Instant) -> Option<DnsRequest> {
        while let Some(req) = self.queue.pop_front() {
            if req.deadline > now {
                return Some(req);
            }
        }
        None
    }
}

enum EnqueueOutcome {
    Cached(Arc<[SocketAddr]>),
    Expired,
    QueueFull,
    Queued(u64, bool, mpsc::Receiver<io::Result<Arc<[SocketAddr]>>>),
}

struct DnsPool {
    state: Mutex<DnsPoolState>,
    cv: Condvar,
    max_workers: usize,
    max_queue: usize,
    idle_timeout: Duration,
    resolver: DnsResolverFn,
}

impl DnsPool {
    fn new(
        max_workers: usize,
        max_queue: usize,
        idle_timeout: Duration,
        resolver: DnsResolverFn,
    ) -> Self {
        Self {
            state: Mutex::new(DnsPoolState::default()),
            cv: Condvar::new(),
            max_workers,
            max_queue,
            idle_timeout,
            resolver,
        }
    }

    fn lock(&self) -> MutexGuard<'_, DnsPoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn remove_request(&self, id: u64) -> Option<DnsRequest> {
        let mut state = self.lock();
        let pos = state.queue.iter().position(|req| req.id == id)?;
        state.queue.remove(pos)
    }

    fn release_worker(&self, was_busy: bool) -> bool {
        let (alive, notify, drained) = {
            let mut state = self.lock();
            if was_busy {
                state.busy_workers = state.busy_workers.saturating_sub(1);
            }
            state.workers = state.workers.saturating_sub(1);
            let drained = if state.workers == 0 && !state.queue.is_empty() {
                Some(std::mem::take(&mut state.queue))
            } else {
                None
            };
            let alive = state.workers > 0;
            (alive, alive && !state.queue.is_empty(), drained)
        };
        drop(drained);
        if notify {
            self.cv.notify_one();
        }
        alive
    }

    fn enqueue(&self, host: &str, port: u16, deadline: Instant, use_cache: bool) -> EnqueueOutcome {
        let mut state = self.lock();
        let now = monotonic_now();
        if deadline <= now {
            return EnqueueOutcome::Expired;
        }
        if use_cache && let Some(addrs) = state.cache.get(host, port, now) {
            return EnqueueOutcome::Cached(addrs);
        }
        if state.queue.len() >= self.max_queue {
            state.queue.retain(|req| req.deadline > now);
            if state.queue.len() >= self.max_queue {
                return EnqueueOutcome::QueueFull;
            }
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.queue.push_back(DnsRequest { id, host: host.to_owned(), port, deadline, tx });
        let spawn = state.workers < self.max_workers
            && state.busy_workers.saturating_add(state.queue.len()) > state.workers;
        if spawn {
            state.workers += 1;
        }
        EnqueueOutcome::Queued(id, spawn, rx)
    }

    fn resolve_host(
        self: &Arc<Self>,
        host: &str,
        port: u16,
        deadline: Option<Instant>,
        use_cache: bool,
    ) -> Result<ResolvedAddrs> {
        if let Some(limit) = deadline {
            return self.resolve_with_deadline(host, port, limit, use_cache);
        }
        if use_cache && host.len() <= DNS_MAX_HOST_LEN {
            let mut state = self.lock();
            let now = monotonic_now();
            if let Some(addrs) = state.cache.get(host, port, now) {
                return Ok(ResolvedAddrs::Cached(addrs));
            }
        }
        let res = (self.resolver)(host, port).map(Arc::<[SocketAddr]>::from);
        let fresh = finish_resolve(host, port, res)?;
        if host.len() <= DNS_MAX_HOST_LEN && let ResolvedAddrs::Fresh(addrs) = &fresh {
            let mut state = self.lock();
            let now = monotonic_now();
            state.cache.insert(host, port, Arc::clone(addrs), now);
        }
        Ok(fresh)
    }

    fn resolve_with_deadline(
        self: &Arc<Self>,
        host: &str,
        port: u16,
        limit: Instant,
        use_cache: bool,
    ) -> Result<ResolvedAddrs> {
        if limit <= monotonic_now() {
            return Err(Error::Timeout(format!("DNS timeout for {host}:{port}")));
        }
        let (id, spawn, rx) = match self.enqueue(host, port, limit, use_cache) {
            EnqueueOutcome::Cached(addrs) => return Ok(ResolvedAddrs::Cached(addrs)),
            EnqueueOutcome::Expired => {
                return Err(Error::Timeout(format!("DNS timeout for {host}:{port}")));
            }
            EnqueueOutcome::QueueFull => {
                return Err(Error::Dns(format!("{host}:{port}: resolver queue full")));
            }
            EnqueueOutcome::Queued(id, spawn, rx) => (id, spawn, rx),
        };
        if spawn {
            let worker_pool = Arc::clone(self);
            let spawned = thread::Builder::new()
                .name("rune-http-dns".to_owned())
                .spawn(move || worker_loop(worker_pool));
            if let Err(err) = spawned && !self.release_worker(false) {
                return Err(Error::Dns(format!("{host}:{port}: spawn resolver thread: {err}")));
            }
        } else {
            self.cv.notify_one();
        }
        let Some(remaining) = remaining_after(limit, monotonic_now()) else {
            drop(self.remove_request(id));
            return Err(Error::Timeout(format!("DNS timeout for {host}:{port}")));
        };
        match rx.recv_timeout(remaining) {
            Ok(res) => finish_resolve(host, port, res),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                drop(self.remove_request(id));
                Err(Error::Timeout(format!("DNS timeout for {host}:{port}")))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(disconnected_dns_error(host, port, limit, monotonic_now()))
            }
        }
    }
}

fn disconnected_dns_error(host: &str, port: u16, limit: Instant, now: Instant) -> Error {
    if now >= limit {
        Error::Timeout(format!("DNS timeout for {host}:{port}"))
    } else {
        Error::Dns(format!("{host}:{port}: resolver thread exited"))
    }
}

struct WorkerGuard {
    pool: Arc<DnsPool>,
    armed: bool,
    busy: bool,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if self.armed {
            self.pool.release_worker(self.busy);
        }
    }
}

fn worker_loop(pool: Arc<DnsPool>) {
    let mut guard = WorkerGuard { pool: Arc::clone(&pool), armed: true, busy: false };
    let mut idle_deadline: Option<Instant> = None;

    loop {
        let req = {
            let mut state = pool.lock();
            loop {
                let now = monotonic_now();
                if let Some(req) = state.pop_fresh_request(now) {
                    state.busy_workers += 1;
                    guard.busy = true;
                    idle_deadline = None;
                    break req;
                }
                let deadline = *idle_deadline
                    .get_or_insert_with(|| now.checked_add(pool.idle_timeout).unwrap_or(now));
                let Some(wait_dur) = remaining_after(deadline, now) else {
                    state.workers = state.workers.saturating_sub(1);
                    guard.armed = false;
                    return;
                };
                state = match pool.cv.wait_timeout(state, wait_dur) {
                    Ok((state, _)) => state,
                    Err(err) => err.into_inner().0,
                };
            }
        };

        let res = (pool.resolver)(&req.host, req.port).map(Arc::<[SocketAddr]>::from);
        {
            let mut state = pool.lock();
            state.busy_workers = state.busy_workers.saturating_sub(1);
            guard.busy = false;
            if let Ok(addrs) = &res && !addrs.is_empty() {
                state.cache.insert(&req.host, req.port, Arc::clone(addrs), monotonic_now());
            }
        }
        req.tx.send(res).ok();
    }
}

fn resolve_addrs(
    host: &str,
    port: u16,
    deadline: Option<Instant>,
    use_cache: bool,
) -> Result<ResolvedAddrs> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ResolvedAddrs::Literal(SocketAddr::new(ip, port)));
    }
    global_dns_pool().resolve_host(host, port, deadline, use_cache)
}

fn connect_addrs(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    deadline: Option<Instant>,
    is_proxy: bool,
) -> Result<TcpStream> {
    let mut last_err: Option<io::Error> = None;
    for addr in addrs {
        let attempt = match deadline {
            Some(limit) => {
                let Some(rem) = remaining_after(limit, monotonic_now()) else {
                    return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
                };
                TcpStream::connect_timeout(addr, rem.max(MIN_CONNECT_TIMEOUT))
            }
            None => TcpStream::connect(*addr),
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
        Some(err) if is_proxy => {
            Err(Error::ProxyFailed(format!("connect to proxy {host}:{port}: {err}")))
        }
        Some(err) => Err(Error::Connect(format!("{host}:{port}: {err}"))),
        None => Err(Error::Connect(format!("{host}:{port}: no addresses tried"))),
    }
}

fn dial_tcp(host: &str, port: u16, deadline: Option<Instant>, is_proxy: bool) -> Result<TcpStream> {
    if let Some(limit) = deadline && limit <= monotonic_now() {
        return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
    }
    let resolved = resolve_addrs(host, port, deadline, true)?;
    let first_err = match connect_addrs(host, port, resolved.as_slice(), deadline, is_proxy) {
        Ok(stream) => return Ok(stream),
        Err(err) => err,
    };
    if let ResolvedAddrs::Cached(stale) = &resolved {
        global_dns_pool().lock().cache.evict_if_same(host, port, stale);
        if !deadline.is_some_and(|limit| limit <= monotonic_now()) {
            let fresh = resolve_addrs(host, port, deadline, false)?;
            if fresh.as_slice() != stale.as_ref() {
                return connect_addrs(host, port, fresh.as_slice(), deadline, is_proxy);
            }
        }
    }
    Err(first_err)
}

fn earlier(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    static STUB_RESOLVE_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn stub_resolve(_host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        STUB_RESOLVE_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
    }

    fn sample_addrs(last_octet: u8, port: u16) -> Arc<[SocketAddr]> {
        Arc::from([SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, last_octet)),
            port,
        )])
    }

    #[test]
    fn ip_literal_fast_path_skips_pool_and_cache() {
        let past = monotonic_now().checked_sub(Duration::from_secs(1));
        let v4 = resolve_addrs("127.0.0.1", 8080, past, true).expect("ipv4 literal");
        assert!(matches!(v4, ResolvedAddrs::Literal(_)));
        assert_eq!(v4.as_slice(), &[SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080)]);

        let v6 = resolve_addrs("::1", 443, Some(monotonic_now() + Duration::from_secs(5)), true)
            .expect("ipv6 literal");
        assert!(matches!(v6, ResolvedAddrs::Literal(_)));
        assert_eq!(v6.as_slice(), &[SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443)]);

        // `Url::parse` strips IPv6 brackets before passing the bare host to `dial_tcp`.
        let url = Url::parse("http://[::1]:8443/").expect("ipv6 url");
        assert_eq!(url.host(), "::1");
        assert!("[::1]".parse::<IpAddr>().is_err());
        let parsed_v6 = resolve_addrs(url.host(), url.port(), None, true).expect("parsed ipv6");
        assert!(matches!(parsed_v6, ResolvedAddrs::Literal(_)));
        assert_eq!(parsed_v6.as_slice(), &[SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8443)]);

        assert!(DNS_POOL.get().is_none(), "IP literals must not initialize the global DNS pool");
    }

    #[test]
    fn dns_cache_hit_ttl_expiry_and_evict_if_same() {
        let mut cache = DnsCache::default();
        let t0 = monotonic_now();
        let a80 = sample_addrs(1, 80);
        let a443 = sample_addrs(1, 443);

        cache.insert("example.test", 80, Arc::clone(&a80), t0);
        cache.insert("example.test", 443, Arc::clone(&a443), t0);

        let hit = cache
            .get("example.test", 80, t0 + DNS_CACHE_TTL - Duration::from_millis(1))
            .expect("fresh entry");
        assert!(Arc::ptr_eq(&hit, &a80));
        let hit_443 = cache.get("example.test", 443, t0).expect("distinct port entry");
        assert!(Arc::ptr_eq(&hit_443, &a443));

        assert!(cache.get("example.test", 80, t0 + DNS_CACHE_TTL).is_none());
        assert_eq!(cache.entries.len(), 1);

        let refreshed = sample_addrs(2, 443);
        let t1 = t0 + Duration::from_secs(1);
        cache.insert("example.test", 443, Arc::clone(&refreshed), t1);
        cache.evict_if_same("example.test", 443, &hit_443);
        assert!(cache.get("example.test", 443, t1).is_some());
        cache.evict_if_same("example.test", 443, &refreshed);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn dns_cache_eviction_and_oversized_hostname_bypass() {
        let mut cache = DnsCache::default();
        let t0 = monotonic_now();
        let addrs = sample_addrs(10, 80);

        let max_host = "a".repeat(DNS_MAX_HOST_LEN);
        let oversized = "a".repeat(DNS_MAX_HOST_LEN + 1);
        cache.insert(&max_host, 80, Arc::clone(&addrs), t0);
        cache.insert(&oversized, 80, Arc::clone(&addrs), t0);
        cache.insert("empty.test", 80, Arc::<[SocketAddr]>::from([]), t0);
        assert!(cache.get(&max_host, 80, t0).is_some());
        assert!(cache.get(&oversized, 80, t0).is_none());
        assert_eq!(cache.entries.len(), 1);

        // Evict expired entries first when inserting past capacity.
        cache.entries.clear();
        for i in 0..DNS_MAX_CACHE_ENTRIES {
            let ts = if i < 16 { t0 } else { t0 + Duration::from_secs(4) };
            cache.insert(&format!("h{i:02}.test"), 80, Arc::clone(&addrs), ts);
        }
        let t1 = t0 + Duration::from_secs(6);
        cache.insert("fresh.test", 80, Arc::clone(&addrs), t1);
        assert_eq!(cache.entries.len(), 17);
        assert!(cache.get("h00.test", 80, t1).is_none());
        assert!(cache.get("h16.test", 80, t1).is_some());
        assert!(cache.get("fresh.test", 80, t1).is_some());

        // When all 32 entries are fresh, update in place and evict the oldest on new insert.
        cache.entries.clear();
        for i in 0..DNS_MAX_CACHE_ENTRIES {
            let ts = t0 + Duration::from_millis(i as u64);
            cache.insert(&format!("f{i:02}.test"), 443, Arc::clone(&addrs), ts);
        }
        let t2 = t0 + Duration::from_millis(50);
        cache.insert("f05.test", 443, Arc::clone(&addrs), t2);
        assert_eq!(cache.entries.len(), DNS_MAX_CACHE_ENTRIES);
        assert!(cache.get("f00.test", 443, t2).is_some());

        let t3 = t0 + Duration::from_millis(100);
        cache.insert("f32.test", 443, Arc::clone(&addrs), t3);
        assert_eq!(cache.entries.len(), DNS_MAX_CACHE_ENTRIES);
        assert!(cache.get("f00.test", 443, t3).is_none());
        assert!(cache.get("f01.test", 443, t3).is_some());
        assert!(cache.get("f32.test", 443, t3).is_some());
    }

    #[test]
    fn dns_pool_skips_stale_requests_bounds_queue_and_retires_idle_worker() {
        let now = monotonic_now() + Duration::from_secs(10);
        let pool_q = Arc::new(DnsPool::new(1, 1, Duration::from_secs(1), stub_resolve));
        let (tx1, rx1) = mpsc::sync_channel(1);
        let (tx2, rx2) = mpsc::sync_channel(1);
        let (tx3, _rx3) = mpsc::sync_channel(1);
        let (tx4, _rx4) = mpsc::sync_channel(1);
        {
            let mut state = pool_q.lock();
            for (id, host, deadline, tx) in [
                (1, "stale-past.test", now - Duration::from_secs(1), tx1),
                (2, "stale-now.test", now, tx2),
                (3, "live-1.test", now + Duration::from_secs(5), tx3),
                (4, "live-2.test", now + Duration::from_secs(5), tx4),
            ] {
                state.queue.push_back(DnsRequest {
                    id,
                    host: host.to_owned(),
                    port: 80,
                    deadline,
                    tx,
                });
            }
            let live = state.pop_fresh_request(now).expect("live request");
            assert_eq!(live.host, "live-1.test");
        }
        assert!(matches!(rx1.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        assert!(matches!(rx2.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        assert!(pool_q.remove_request(4).is_some());
        assert!(pool_q.lock().queue.is_empty());

        // Queue rejects expired deadlines and prunes expired items before rejecting overflow.
        let expired_at = monotonic_now();
        let soon = expired_at + Duration::from_secs(10);
        let exp = pool_q.enqueue("exp.test", 80, expired_at, true);
        assert!(matches!(exp, EnqueueOutcome::Expired));
        let (tx_old, _rx_old) = mpsc::sync_channel(1);
        pool_q.lock().queue.push_back(DnsRequest {
            id: 99,
            host: "old.test".to_owned(),
            port: 80,
            deadline: expired_at,
            tx: tx_old,
        });
        assert!(matches!(pool_q.enqueue("a.test", 80, soon, true), EnqueueOutcome::Queued(..)));
        assert!(matches!(pool_q.enqueue("b.test", 80, soon, true), EnqueueOutcome::QueueFull));

        // Expired deadline does not spawn a worker; live lookup caches and retires idle worker.
        let pool = Arc::new(DnsPool::new(2, 4, Duration::from_millis(20), stub_resolve));
        let before = STUB_RESOLVE_CALLS.load(Ordering::SeqCst);
        let expired = pool
            .resolve_host("expired.test", 80, Some(monotonic_now()), true)
            .expect_err("expired deadline");
        assert!(matches!(expired, Error::Timeout(_)));
        assert_eq!(STUB_RESOLVE_CALLS.load(Ordering::SeqCst), before);
        assert_eq!(pool.lock().workers, 0);

        let deadline = Some(monotonic_now() + Duration::from_secs(5));
        let first = pool.resolve_host("cached.test", 8080, deadline, true).expect("fresh");
        assert!(matches!(first, ResolvedAddrs::Fresh(_)));
        assert_eq!(STUB_RESOLVE_CALLS.load(Ordering::SeqCst), before + 1);

        let second = pool.resolve_host("cached.test", 8080, deadline, true).expect("cached");
        assert!(matches!(second, ResolvedAddrs::Cached(_)));
        assert_eq!(STUB_RESOLVE_CALLS.load(Ordering::SeqCst), before + 1);

        let wait_until = monotonic_now() + Duration::from_secs(2);
        while monotonic_now() < wait_until {
            let workers = pool.lock().workers;
            if workers == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(pool.lock().workers, 0, "idle worker must retire to 0 threads");
    }

    #[test]
    fn pruned_expired_request_disconnect_maps_to_timeout() {
        let limit = monotonic_now();
        let mut state = DnsPoolState::default();
        let (tx, rx) = mpsc::sync_channel(1);
        state.queue.push_back(DnsRequest {
            id: 1,
            host: "pruned.test".to_owned(),
            port: 443,
            deadline: limit,
            tx,
        });
        assert!(state.pop_fresh_request(limit).is_none());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        let err = disconnected_dns_error("pruned.test", 443, limit, limit);
        assert!(matches!(err, Error::Timeout(_)));
        assert!(err.is_timeout());

        let future_limit = limit + Duration::from_secs(5);
        let early = disconnected_dns_error("exited.test", 443, future_limit, limit);
        assert!(matches!(early, Error::Dns(_)));
        assert!(!early.is_timeout());
    }

    #[test]
    fn dns_cache_future_inserted_timestamp_is_fresh() {
        let mut cache = DnsCache::default();
        let now = monotonic_now();
        let ahead = now + Duration::from_millis(50);
        let addrs = sample_addrs(42, 443);
        cache.insert("ahead.test", 443, Arc::clone(&addrs), ahead);
        let hit = cache.get("ahead.test", 443, now).expect("ahead entry must stay fresh");
        assert!(Arc::ptr_eq(&hit, &addrs));
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.get("ahead.test", 443, ahead + DNS_CACHE_TTL).is_none());
        assert!(cache.entries.is_empty());
    }
}
