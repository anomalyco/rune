//! Debug-only loopback HTTP/1.1 helper built on `rune-http`'s parser, URL, and chunked primitives.
//!
//! Keeps a single-slot idle connection pool (matching `max_idle_connections(1)`), bypasses all
//! proxy environment variables, and refuses every HTTP redirect.

#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rune_http::{
    BodyFraming, ChunkedReader, DEFAULT_MAX_HEADERS, Error, Headers, HttpVersion, ParsedHead, Url,
    parse_response_head, read_head, validate_header_name, validate_header_value,
};

use super::ureq_net::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_HEADER_TIMEOUT, MAX_RESPONSE_HEADER_SIZE, is_redirect_status,
    map_http_err, monotonic_now,
};
use super::{HttpResponse, TransportError};

const MIN_SOCKET_TIMEOUT: Duration = Duration::from_millis(1);
const MAX_INTERIM_RESPONSES: usize = 8;
const MAX_EARLY_WOULDBLOCK: u8 = 8;

fn earlier(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[derive(Clone, PartialEq, Eq)]
struct PoolKey {
    host: String,
    port: u16,
}

struct IdleConn {
    key: PoolKey,
    stream: TcpStream,
}

pub(super) struct LoopbackPool(Arc<Mutex<Option<IdleConn>>>);

impl LoopbackPool {
    pub(super) fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    fn clone_handle(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    fn take(&self, key: &PoolKey) -> Option<TcpStream> {
        let existing = {
            let mut guard = self.0.lock().ok()?;
            guard.take()
        };
        match existing {
            Some(idle) if idle.key == *key => Some(idle.stream),
            Some(other) => {
                drop(other);
                None
            }
            None => None,
        }
    }

    fn put(&self, key: PoolKey, stream: TcpStream) {
        let entry = IdleConn { key, stream };
        let replaced = self.0.lock().ok().and_then(|mut guard| guard.replace(entry));
        drop(replaced);
    }
}

struct DeadlineTcp {
    stream: TcpStream,
    deadline: Option<Instant>,
    read_timeout: Option<Duration>,
    last_read: Option<Option<Duration>>,
    last_write: Option<Option<Duration>>,
}

impl DeadlineTcp {
    fn new(stream: TcpStream, deadline: Option<Instant>) -> Self {
        Self {
            stream,
            deadline,
            read_timeout: None,
            last_read: None,
            last_write: None,
        }
    }

    fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }

    fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        self.read_timeout = timeout;
        self.last_read = None;
    }

    fn into_inner(self) -> TcpStream {
        self.stream
    }

    fn remaining(&self) -> io::Result<Option<Duration>> {
        let Some(limit) = self.deadline else {
            return Ok(None);
        };
        match limit.checked_duration_since(monotonic_now()) {
            Some(rem) if !rem.is_zero() => Ok(Some(rem.max(MIN_SOCKET_TIMEOUT))),
            _ => Err(io::Error::new(io::ErrorKind::TimedOut, "request timeout")),
        }
    }

    fn effective_timeout(&self, is_read: bool) -> io::Result<Option<Duration>> {
        let rem = self.remaining()?;
        if is_read
            && let Some(idle) = self.read_timeout
        {
            let idle = idle.max(MIN_SOCKET_TIMEOUT);
            return Ok(Some(rem.map_or(idle, |r| r.min(idle))));
        }
        Ok(rem)
    }

    fn run_io<F>(&mut self, is_read: bool, msg: &'static str, mut op: F) -> io::Result<usize>
    where
        F: FnMut(&mut TcpStream) -> io::Result<usize>,
    {
        let mut early = 0u8;
        loop {
            let timeout = self.effective_timeout(is_read)?;
            if is_read {
                if self.last_read != Some(timeout) {
                    self.stream.set_read_timeout(timeout)?;
                    self.last_read = Some(timeout);
                }
            } else if self.last_write != Some(timeout) {
                self.stream.set_write_timeout(timeout)?;
                self.last_write = Some(timeout);
            }
            match op(&mut self.stream) {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, msg));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock && timeout.is_some() => {
                    if (is_read && self.read_timeout.is_some())
                        || self.remaining().is_err()
                        || early >= MAX_EARLY_WOULDBLOCK
                    {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, msg));
                    }
                    early += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

impl Read for DeadlineTcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            let _timeout = self.remaining()?;
            return Ok(0);
        }
        self.run_io(true, "request read timeout", |s| s.read(buf))
    }
}

impl Write for DeadlineTcp {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            let _timeout = self.remaining()?;
            return Ok(0);
        }
        self.run_io(false, "request write timeout", |s| s.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

struct PrefixedTcp {
    prefix: Vec<u8>,
    pos: usize,
    stream: DeadlineTcp,
}

impl PrefixedTcp {
    fn new(prefix: Vec<u8>, stream: DeadlineTcp) -> Self {
        Self {
            prefix,
            pos: 0,
            stream,
        }
    }

    fn has_buffered(&self) -> bool {
        self.pos < self.prefix.len()
    }

    fn into_tcp(self) -> TcpStream {
        self.stream.into_inner()
    }
}

impl Read for PrefixedTcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.prefix.len() {
            let take = buf.len().min(self.prefix.len() - self.pos);
            buf[..take].copy_from_slice(&self.prefix[self.pos..self.pos + take]);
            self.pos += take;
            if self.pos == self.prefix.len() {
                self.prefix = Vec::new();
                self.pos = 0;
            }
            return Ok(take);
        }
        self.stream.read(buf)
    }
}

enum FixedBodyState {
    Reading {
        reader: PrefixedTcp,
        remaining: u64,
        recycle: Option<(LoopbackPool, PoolKey)>,
    },
    Done,
    Failed,
}

struct PooledFixedBody(FixedBodyState);

impl PooledFixedBody {
    fn new(
        reader: PrefixedTcp,
        remaining: u64,
        recycle: Option<(LoopbackPool, PoolKey)>,
    ) -> Self {
        if remaining == 0 {
            if !reader.has_buffered()
                && let Some((pool, key)) = recycle
            {
                pool.put(key, reader.into_tcp());
            }
            return Self(FixedBodyState::Done);
        }
        Self(FixedBodyState::Reading {
            reader,
            remaining,
            recycle,
        })
    }

    fn finish_and_recycle(&mut self) {
        let prev = std::mem::replace(&mut self.0, FixedBodyState::Done);
        if let FixedBodyState::Reading {
            reader,
            remaining: 0,
            recycle: Some((pool, key)),
        } = prev
            && !reader.has_buffered()
        {
            pool.put(key, reader.into_tcp());
        }
    }
}

impl Drop for PooledFixedBody {
    fn drop(&mut self) {
        self.finish_and_recycle();
    }
}

impl Read for PooledFixedBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.0 {
            FixedBodyState::Done => Ok(0),
            FixedBodyState::Failed => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "fixed-length response body already ended prematurely",
            )),
            FixedBodyState::Reading {
                reader, remaining, ..
            } => {
                if buf.is_empty() {
                    return Ok(0);
                }
                let want = (*remaining).min(buf.len() as u64) as usize;
                match reader.read(&mut buf[..want]) {
                    Ok(0) => {
                        let rem = *remaining;
                        self.0 = FixedBodyState::Failed;
                        Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!("unexpected EOF with {rem} bytes remaining in response body"),
                        ))
                    }
                    Ok(n) => {
                        *remaining -= n as u64;
                        if *remaining == 0 {
                            self.finish_and_recycle();
                        }
                        Ok(n)
                    }
                    Err(err) => Err(err),
                }
            }
        }
    }
}

fn build_head(url: &Url, headers: &[(String, String)]) -> rune_http::Result<(Vec<u8>, bool)> {
    if headers.len() > DEFAULT_MAX_HEADERS {
        return Err(Error::TooManyHeaders {
            count: headers.len(),
            max: DEFAULT_MAX_HEADERS,
        });
    }
    let mut has_host = false;
    let mut has_connection = false;
    let mut client_wants_close = false;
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
            has_host = true;
        } else if name.eq_ignore_ascii_case("connection") {
            has_connection = true;
            if value
                .split(',')
                .any(|part| part.trim_ascii().eq_ignore_ascii_case("close"))
            {
                client_wants_close = true;
            }
        }
    }

    let mut wire = String::with_capacity(256);
    wire.push_str("GET ");
    wire.push_str(url.path_and_query());
    wire.push_str(" HTTP/1.1\r\n");

    let mut total_headers = headers.len();
    if !has_host {
        total_headers += 1;
        wire.push_str("Host: ");
        wire.push_str(&url.host_header());
        wire.push_str("\r\n");
    }
    if !has_connection {
        total_headers += 1;
        wire.push_str("Connection: keep-alive\r\n");
    }
    for (name, value) in headers {
        wire.push_str(name);
        wire.push_str(": ");
        wire.push_str(value);
        wire.push_str("\r\n");
    }
    if total_headers > DEFAULT_MAX_HEADERS {
        return Err(Error::TooManyHeaders {
            count: total_headers,
            max: DEFAULT_MAX_HEADERS,
        });
    }
    wire.push_str("\r\n");
    if wire.len() > MAX_RESPONSE_HEADER_SIZE {
        return Err(Error::HeaderTooLarge {
            size: wire.len(),
            max: MAX_RESPONSE_HEADER_SIZE,
        });
    }
    Ok((wire.into_bytes(), client_wants_close))
}

fn has_connection_token(headers: &Headers, token: &str) -> bool {
    headers.get_all("connection").any(|val| {
        val.split(',')
            .any(|part| part.trim_ascii().eq_ignore_ascii_case(token))
    })
}

fn server_keeps_alive(version: HttpVersion, headers: &Headers) -> bool {
    if has_connection_token(headers, "close") {
        return false;
    }
    match version {
        HttpVersion::Http11 => true,
        HttpVersion::Http10 => has_connection_token(headers, "keep-alive"),
    }
}

fn write_all_retry(stream: &mut DeadlineTcp, mut buf: &[u8]) -> rune_http::Result<()> {
    while !buf.is_empty() {
        match stream.write(buf) {
            Ok(0) => {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write request bytes to stream",
                )));
            }
            Ok(n) => buf = &buf[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Error::from(err)),
        }
    }
    loop {
        match stream.flush() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Error::from(err)),
        }
    }
}

fn read_final_head(stream: &mut DeadlineTcp, seed: &mut Vec<u8>) -> rune_http::Result<ParsedHead> {
    let mut interim = 0usize;
    loop {
        let raw = read_head(stream, seed, MAX_RESPONSE_HEADER_SIZE)?;
        let parsed = parse_response_head(&raw, DEFAULT_MAX_HEADERS)?;
        if (100..=199).contains(&parsed.status) && parsed.status != 101 {
            interim += 1;
            if interim > MAX_INTERIM_RESPONSES {
                return Err(Error::InvalidResponse(
                    "too many 1xx interim responses".to_owned(),
                ));
            }
            continue;
        }
        return Ok(parsed);
    }
}

fn send_on_stream(
    stream: &mut DeadlineTcp,
    head_bytes: &[u8],
    header_deadline: Option<Instant>,
) -> rune_http::Result<(ParsedHead, Vec<u8>)> {
    stream.set_deadline(header_deadline);
    write_all_retry(stream, head_bytes)?;
    let mut seed = Vec::new();
    let parsed = read_final_head(stream, &mut seed)?;
    Ok((parsed, seed))
}

fn parse_loopback_addr(host: &str, port: u16) -> rune_http::Result<SocketAddr> {
    let ip = host.parse::<IpAddr>().map_err(|_| {
        Error::InvalidUrl(format!(
            "loopback transport requires a literal loopback IP address, got '{host}'"
        ))
    })?;
    if !ip.is_loopback() {
        return Err(Error::InvalidUrl(format!(
            "loopback transport refuses non-loopback address '{ip}'"
        )));
    }
    Ok(SocketAddr::new(ip, port))
}

fn dial_loopback(addr: SocketAddr, deadline: Option<Instant>) -> rune_http::Result<TcpStream> {
    let attempt = match deadline {
        Some(limit) => {
            let Some(rem) = limit.checked_duration_since(monotonic_now()) else {
                return Err(Error::Timeout(format!("connect timeout for {addr}")));
            };
            if rem.is_zero() {
                return Err(Error::Timeout(format!("connect timeout for {addr}")));
            }
            TcpStream::connect_timeout(&addr, rem.max(MIN_SOCKET_TIMEOUT))
        }
        None => TcpStream::connect(addr),
    };
    match attempt {
        Ok(stream) => {
            stream.set_nodelay(true).ok();
            Ok(stream)
        }
        Err(err) if err.kind() == io::ErrorKind::TimedOut => {
            Err(Error::Timeout(format!("connect timeout for {addr}")))
        }
        Err(err) => Err(Error::Connect(format!("{addr}: {err}"))),
    }
}

fn dial_and_send(
    addr: SocketAddr,
    head_bytes: &[u8],
    connect_deadline: Option<Instant>,
    global_deadline: Option<Instant>,
    header_cap: Duration,
) -> rune_http::Result<(ParsedHead, Vec<u8>, DeadlineTcp)> {
    let tcp = dial_loopback(addr, connect_deadline)?;
    if let Some(limit) = connect_deadline
        && monotonic_now() >= limit
    {
        return Err(Error::Timeout("connect timeout".to_owned()));
    }
    if let Some(limit) = global_deadline
        && monotonic_now() >= limit
    {
        return Err(Error::Timeout("request timeout".to_owned()));
    }
    let header_deadline = earlier(
        global_deadline,
        monotonic_now().checked_add(header_cap),
    );
    let mut conn = DeadlineTcp::new(tcp, header_deadline);
    let (parsed, seed) = send_on_stream(&mut conn, head_bytes, header_deadline)?;
    Ok((parsed, seed, conn))
}

fn is_retryable_stale_err(err: &Error) -> bool {
    match err {
        Error::InvalidResponse(msg) => msg == "unexpected EOF while reading response headers",
        Error::Io(io_err) => matches!(
            io_err.kind(),
            io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::WriteZero
        ),
        _ => false,
    }
}

pub(super) fn send(
    pool: &LoopbackPool,
    raw_url: &str,
    headers: &[(String, String)],
    total_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
) -> Result<HttpResponse, TransportError> {
    if idle_timeout == Some(Duration::ZERO) {
        return Err(TransportError::Network(
            "HTTP timeout: read timeout".to_owned(),
        ));
    }
    let url = Url::parse(raw_url).map_err(map_http_err)?;
    let addr = parse_loopback_addr(url.host(), url.port()).map_err(map_http_err)?;
    let (head_bytes, client_wants_close) = build_head(&url, headers).map_err(map_http_err)?;
    let started = monotonic_now();
    let global_deadline = total_timeout.and_then(|d| started.checked_add(d));
    let connect_cap =
        total_timeout.map_or(DEFAULT_CONNECT_TIMEOUT, |d| d.min(DEFAULT_CONNECT_TIMEOUT));
    let header_cap =
        total_timeout.map_or(DEFAULT_HEADER_TIMEOUT, |d| d.min(DEFAULT_HEADER_TIMEOUT));
    let connect_deadline = started.checked_add(connect_cap);
    let key = PoolKey {
        host: url.host().to_owned(),
        port: url.port(),
    };

    let (parsed, seed, mut stream) = if let Some(reused) = pool.take(&key) {
        let header_deadline = earlier(
            global_deadline,
            monotonic_now().checked_add(header_cap),
        );
        let mut conn = DeadlineTcp::new(reused, header_deadline);
        match send_on_stream(&mut conn, &head_bytes, header_deadline) {
            Ok((parsed, seed)) => (parsed, seed, conn),
            Err(err) if is_retryable_stale_err(&err) => {
                drop(conn);
                dial_and_send(
                    addr,
                    &head_bytes,
                    connect_deadline,
                    global_deadline,
                    header_cap,
                )
                .map_err(map_http_err)?
            }
            Err(err) => return Err(map_http_err(err)),
        }
    } else {
        dial_and_send(
            addr,
            &head_bytes,
            connect_deadline,
            global_deadline,
            header_cap,
        )
        .map_err(map_http_err)?
    };

    if is_redirect_status(parsed.status) {
        return Err(TransportError::RedirectRefused(format!(
            "refusing redirect ({}) on loopback transport",
            parsed.status
        )));
    }

    let keep_alive = !client_wants_close && server_keeps_alive(parsed.version, &parsed.headers);
    let recycle = keep_alive.then(|| (pool.clone_handle(), key));
    stream.set_deadline(global_deadline);
    stream.set_read_timeout(idle_timeout);

    let body: Box<dyn Read + Send> = match parsed.framing {
        BodyFraming::None | BodyFraming::ContentLength(0) => {
            if seed.is_empty()
                && let Some((p, k)) = recycle
            {
                p.put(k, stream.into_inner());
            }
            Box::new(io::empty())
        }
        BodyFraming::ContentLength(len) => Box::new(PooledFixedBody::new(
            PrefixedTcp::new(seed, stream),
            len,
            recycle,
        )),
        BodyFraming::Chunked => Box::new(ChunkedReader::new(PrefixedTcp::new(seed, stream))),
        BodyFraming::UntilEof => Box::new(PrefixedTcp::new(seed, stream)),
    };

    let mut resp_headers = parsed.headers.into_vec();
    for (k, _) in &mut resp_headers {
        k.make_ascii_lowercase();
    }
    Ok(HttpResponse {
        status: parsed.status,
        headers: resp_headers,
        body,
    })
}
