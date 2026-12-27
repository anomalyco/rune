//! HTTP proxy resolution (`HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`) and `CONNECT` tunnel handshake.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::error::{Error, Result};
use crate::headers::validate_header_value;
use crate::parse::read_connect_response_head;
use crate::stream::{IoStream, write_all_retry};
use crate::url::{Scheme, Url, parse_host_port};

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Controls how [`crate::Client`] routes requests through an HTTP proxy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProxyConfig {
    /// Reads `ALL_PROXY`/`all_proxy`, `HTTPS_PROXY`/`https_proxy`, `HTTP_PROXY`/`http_proxy`,
    /// and `NO_PROXY`/`no_proxy` from the process environment.
    #[default]
    FromEnv,
    /// Connects directly to every origin host, ignoring proxy environment variables.
    None,
    /// Routes requests through an explicit `http://` or `https://[user:pass@]host[:port]` proxy
    /// URL, optionally bypassing hosts matched by a comma-separated `no_proxy` list.
    Url {
        url: String,
        no_proxy: Option<String>,
    },
}

impl ProxyConfig {
    /// Configures an explicit HTTP proxy URL with no `NO_PROXY` bypass list.
    pub fn url(url: impl Into<String>) -> Self {
        Self::Url {
            url: url.into(),
            no_proxy: None,
        }
    }

    /// Configures an explicit HTTP proxy URL along with a comma-separated `NO_PROXY` list.
    pub fn url_with_no_proxy(url: impl Into<String>, no_proxy: impl Into<String>) -> Self {
        Self::Url {
            url: url.into(),
            no_proxy: Some(no_proxy.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProxyEndpoint {
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
    pub auth_header: Option<String>,
}

/// Returns `true` when `(host, port)` matches a comma-separated `NO_PROXY` rule list.
///
/// Supports `*`, exact hostnames, domain suffixes (`example.com` and `.example.com` both match
/// `example.com` and `sub.example.com`, never `notexample.com`), exact IPv4/IPv6 literals, CIDR
/// prefixes (for example `10.0.0.0/8`, `192.168.0.0/16`, `fc00::/7`, `fe80::/10`, `::1/128`), and
/// optional `:port` qualifiers (including bracketed `[::1]:8080`). Exact IP matches canonicalize
/// IPv4-mapped IPv6 literals via [`IpAddr::to_canonical`]; mixed IPv4/IPv6 CIDR comparisons map
/// the IPv4 side into `::ffff:0:0/96` (adding 96 to an IPv4 prefix) and compare as IPv6, matching
/// Chromium's `net::IPAddressMatchesPrefix`.
pub fn matches_no_proxy(no_proxy: &str, host: &str, port: u16) -> bool {
    let bare_host = if host.contains(['[', ']']) {
        let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            return false;
        };
        if inner.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        inner
    } else {
        host
    };
    let host_lc = bare_host.to_ascii_lowercase();
    let host_domain = host_lc.strip_suffix('.').unwrap_or(&host_lc);
    let host_ip = bare_host.parse::<IpAddr>().ok();

    for raw_entry in no_proxy.split(',') {
        let entry = raw_entry.trim_ascii();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let Some((rule_host, rule_port)) = parse_no_proxy_entry(entry) else {
            continue;
        };
        if let Some(rp) = rule_port
            && rp != port
        {
            continue;
        }
        if let Some(ip) = host_ip {
            if rule_host
                .parse::<IpAddr>()
                .is_ok_and(|rule_ip| rule_ip.to_canonical() == ip.to_canonical())
                || matches_cidr(ip, rule_host)
            {
                return true;
            }
            continue;
        }
        let suffix = rule_host.strip_prefix('.').unwrap_or(rule_host);
        if rule_host.contains('/')
            || rule_host.parse::<IpAddr>().is_ok()
            || suffix.parse::<IpAddr>().is_ok()
        {
            continue;
        }
        let suffix_lc = suffix.to_ascii_lowercase();
        let suffix_domain = suffix_lc.strip_suffix('.').unwrap_or(&suffix_lc);
        if host_domain.is_empty() || suffix_domain.is_empty() {
            continue;
        }
        if host_domain == suffix_domain
            || host_domain
                .strip_suffix(suffix_domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
        {
            return true;
        }
    }
    false
}

fn matches_cidr(ip: IpAddr, rule: &str) -> bool {
    let Some((addr_str, prefix_str)) = rule.split_once('/') else {
        return false;
    };
    if prefix_str.is_empty() || !prefix_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(prefix) = prefix_str.parse::<u8>() else {
        return false;
    };
    let bare_addr = addr_str
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(addr_str);
    let Ok(net) = bare_addr.parse::<IpAddr>() else {
        return false;
    };
    if addr_str.starts_with('[') && !net.is_ipv6() {
        return false;
    }
    match (ip, net) {
        (IpAddr::V4(host_v4), IpAddr::V4(net_v4)) => matches_v4_cidr(host_v4, net_v4, prefix),
        (IpAddr::V6(host_v6), IpAddr::V6(net_v6)) => matches_v6_cidr(host_v6, net_v6, prefix),
        (IpAddr::V6(host_v6), IpAddr::V4(net_v4)) => {
            if prefix > 32 {
                return false;
            }
            matches_v6_cidr(host_v6, net_v4.to_ipv6_mapped(), prefix + 96)
        }
        (IpAddr::V4(host_v4), IpAddr::V6(net_v6)) => {
            matches_v6_cidr(host_v4.to_ipv6_mapped(), net_v6, prefix)
        }
    }
}

fn matches_v4_cidr(host: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    if prefix > 32 {
        return false;
    }
    if prefix == 0 {
        return true;
    }
    let mask = u32::MAX << (32 - prefix);
    (u32::from(host) & mask) == (u32::from(net) & mask)
}

fn matches_v6_cidr(host: Ipv6Addr, net: Ipv6Addr, prefix: u8) -> bool {
    if prefix > 128 {
        return false;
    }
    if prefix == 0 {
        return true;
    }
    let mask = u128::MAX << (128 - prefix);
    (u128::from(host) & mask) == (u128::from(net) & mask)
}

fn parse_no_proxy_entry(entry: &str) -> Option<(&str, Option<u16>)> {
    if let Some(after_open) = entry.strip_prefix('[') {
        let (addr, rest) = after_open.split_once(']')?;
        if addr.parse::<Ipv6Addr>().is_err() {
            return None;
        }
        if rest.is_empty() {
            return Some((addr, None));
        }
        if rest.starts_with('/') {
            return Some((entry, None));
        }
        let port = rest.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((addr, Some(port)));
    }
    if let Some((host, port_str)) = entry.rsplit_once(':') {
        if host.contains(':') {
            return Some((entry, None));
        }
        if port_str.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    Some((entry, None))
}

pub(crate) fn resolve_proxy(config: &ProxyConfig, target: &Url) -> Result<Option<ProxyEndpoint>> {
    resolve_proxy_with(config, target, read_env_var)
}

pub(crate) fn resolve_proxy_with(
    config: &ProxyConfig,
    target: &Url,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<ProxyEndpoint>> {
    // Matches `ureq` 3.6.0 (`Proxy::try_from_env` / `NoProxy::try_from_env`) precedence:
    // `ALL_PROXY` -> `all_proxy` -> `HTTPS_PROXY` -> `https_proxy` -> `HTTP_PROXY` ->
    // `http_proxy`, with `NO_PROXY` -> `no_proxy` bypass (plain HTTP omits `HTTPS_PROXY`).
    const NO_PROXY_ENV: &[&str] = &["NO_PROXY", "no_proxy"];
    const HTTPS_PROXY_ENV: &[&str] = &[
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ];
    const HTTP_PROXY_ENV: &[&str] = &["ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"];

    let (raw_url, no_proxy) = match config {
        ProxyConfig::None => return Ok(None),
        ProxyConfig::Url { url, no_proxy } => (Some(url.clone()), no_proxy.clone()),
        ProxyConfig::FromEnv => {
            let no_proxy = first_non_empty_env(NO_PROXY_ENV, &lookup);
            let vars = match target.scheme() {
                Scheme::Http => HTTP_PROXY_ENV,
                Scheme::Https => HTTPS_PROXY_ENV,
            };
            (first_non_empty_env(vars, &lookup), no_proxy)
        }
    };

    if let Some(rules) = &no_proxy
        && matches_no_proxy(rules, target.host(), target.port())
    {
        return Ok(None);
    }
    let Some(raw) = raw_url else {
        return Ok(None);
    };
    parse_proxy_url(&raw).map(Some)
}

pub(crate) fn parse_proxy_url(raw: &str) -> Result<ProxyEndpoint> {
    let trimmed = raw.trim_ascii();
    if trimmed.is_empty() {
        return Err(Error::ProxyFailed("proxy URL must not be empty".to_owned()));
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b >= 0x7F) {
        return Err(Error::ProxyFailed(
            "proxy URL contains disallowed whitespace, control, or non-ASCII byte".to_owned(),
        ));
    }
    let (scheme_raw, rest) = trimmed.split_once("://").ok_or_else(|| {
        Error::ProxyFailed("proxy URL must start with http:// or https://".to_owned())
    })?;
    let scheme = if scheme_raw.eq_ignore_ascii_case("http") {
        Scheme::Http
    } else if scheme_raw.eq_ignore_ascii_case("https") {
        Scheme::Https
    } else {
        return Err(Error::ProxyFailed(format!(
            "unsupported proxy scheme '{scheme_raw}' (only http:// and https:// are supported)"
        )));
    };
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.contains(['/', '?', '#', '\\']) {
        return Err(Error::ProxyFailed(
            "proxy URL must not include a path, query, fragment, or backslash".to_owned(),
        ));
    }

    let (auth_header, hostport) = if let Some((userinfo, hp)) = authority.rsplit_once('@') {
        if userinfo.is_empty() {
            return Err(Error::ProxyFailed(
                "proxy URL has empty userinfo".to_owned(),
            ));
        }
        let (raw_user, raw_pass) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        let user = decode_proxy_userinfo(raw_user)?;
        if user.contains(&b':') {
            return Err(Error::ProxyFailed(
                "proxy URL username must not contain ':'".to_owned(),
            ));
        }
        let pass = decode_proxy_userinfo(raw_pass)?;
        // RFC 7617 section 2: Basic credentials are always `user-id ":" password`.
        let mut creds = Vec::with_capacity(user.len() + 1 + pass.len());
        creds.extend_from_slice(&user);
        creds.push(b':');
        creds.extend_from_slice(&pass);
        let header = format!("Basic {}", encode_base64(&creds));
        validate_header_value(&header).map_err(|e| Error::ProxyFailed(e.to_string()))?;
        (Some(header), hp)
    } else {
        (None, authority)
    };

    let (host, port, _) = parse_host_port(hostport, scheme.default_port())
        .map_err(|e| Error::ProxyFailed(e.to_string()))?;
    Ok(ProxyEndpoint {
        scheme,
        host,
        port,
        auth_header,
    })
}

/// Performs an HTTP/1.1 `CONNECT host:port` tunnel handshake over an already-connected proxy
/// stream, returning any leftover bytes read past the proxy response's `\r\n\r\n`.
pub(crate) fn establish_connect_tunnel(
    stream: &mut dyn IoStream,
    target: &Url,
    proxy_auth: Option<&str>,
    max_header_bytes: usize,
    max_headers: usize,
) -> Result<Vec<u8>> {
    let authority = target.authority_with_port();
    let mut connect_header_count = 1usize;
    let mut wire = String::with_capacity(authority.len() * 2 + 64);
    wire.push_str("CONNECT ");
    wire.push_str(&authority);
    wire.push_str(" HTTP/1.1\r\nHost: ");
    wire.push_str(&authority);
    wire.push_str("\r\n");
    if let Some(auth) = proxy_auth {
        connect_header_count += 1;
        wire.push_str("Proxy-Authorization: ");
        wire.push_str(auth);
        wire.push_str("\r\n");
    }
    wire.push_str("\r\n");
    if connect_header_count > max_headers {
        return Err(Error::TooManyHeaders {
            count: connect_header_count,
            max: max_headers,
        });
    }
    if wire.len() > max_header_bytes {
        return Err(Error::HeaderTooLarge {
            size: wire.len(),
            max: max_header_bytes,
        });
    }

    write_all_retry(stream, wire.as_bytes()).map_err(|err| match err {
        Error::Timeout(_) => err,
        other => Error::ProxyFailed(format!("writing CONNECT request: {other}")),
    })?;

    let mut seed = Vec::new();
    let parsed = read_connect_response_head(stream, &mut seed, max_header_bytes, max_headers)
        .map_err(|err| match err {
            Error::InvalidResponse(msg) => {
                Error::ProxyFailed(format!("invalid CONNECT response: {msg}"))
            }
            other => other,
        })?;

    if !(200..=299).contains(&parsed.status) {
        let detail = if parsed.reason.is_empty() {
            format!("CONNECT {authority} rejected with HTTP {}", parsed.status)
        } else {
            format!(
                "CONNECT {authority} rejected with HTTP {} {}",
                parsed.status, parsed.reason
            )
        };
        return Err(Error::ProxyFailed(detail));
    }
    Ok(seed)
}

fn first_non_empty_env(keys: &[&str], lookup: &impl Fn(&str) -> Option<String>) -> Option<String> {
    for key in keys {
        if let Some(val) = lookup(key)
            && !val.trim_ascii().is_empty()
        {
            return Some(val);
        }
    }
    None
}

#[allow(clippy::disallowed_methods)] // zero-dependency leaf crate with no rune-core dependency
fn read_env_var(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

fn decode_proxy_userinfo(raw: &str) -> Result<Vec<u8>> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(Error::ProxyFailed(
                    "proxy URL userinfo contains incomplete percent-encoding".to_owned(),
                ));
            }
            let hi = decode_hex_digit(bytes[i + 1])?;
            let lo = decode_hex_digit(bytes[i + 2])?;
            i += 3;
            (hi << 4) | lo
        } else {
            let b = bytes[i];
            i += 1;
            b
        };
        if b < 0x20 || b == 0x7F {
            return Err(Error::ProxyFailed(
                "proxy URL userinfo contains disallowed control byte".to_owned(),
            ));
        }
        out.push(b);
    }
    Ok(out)
}

fn decode_hex_digit(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(Error::ProxyFailed(
            "proxy URL userinfo contains invalid percent-encoding".to_owned(),
        )),
    }
}

fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in chunks.by_ref() {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_TABLE[(n & 0x3F) as usize] as char);
    }
    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}
