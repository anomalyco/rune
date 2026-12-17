//! Remote URL validation, host allowlisting, and canonicalization.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use rune_vector::LottieError;

use super::{LottieUrlPolicy, LottieUrlTarget, has_parent_traversal};

impl LottieUrlPolicy {
    pub(super) fn validate_remote_url(
        &self,
        url: &str,
        raw_scheme: &str,
        canonical_scheme: &'static str,
    ) -> Result<LottieUrlTarget, LottieError> {
        let rest = &url[raw_scheme.len() + 1..];
        let Some(after_slashes) = rest.strip_prefix("//") else {
            return Err(LottieError::UrlRejected(format!(
                "remote URL missing `//` authority prefix: {url}"
            )));
        };
        if after_slashes.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(LottieError::UrlRejected(
                "whitespace is disallowed in remote URLs".into(),
            ));
        }
        let authority_end = after_slashes
            .find(['/', '?', '#', '\\'])
            .unwrap_or(after_slashes.len());
        let authority = &after_slashes[..authority_end];
        let tail = &after_slashes[authority_end..];
        if authority.is_empty() {
            return Err(LottieError::UrlRejected("remote URL missing host".into()));
        }
        if authority.contains('@') {
            return Err(LottieError::UrlRejected(
                "embedded userinfo (`user:pass@`) is disallowed in URLs".into(),
            ));
        }
        if authority.contains('%') {
            return Err(LottieError::UrlRejected(
                "percent-encoding is disallowed in URL hosts".into(),
            ));
        }
        if !authority.is_ascii() {
            return Err(LottieError::UrlRejected(
                "non-ASCII characters are disallowed in URL hosts".into(),
            ));
        }
        let (path_raw, suffix) = match tail.find(['?', '#']) {
            Some(i) => (&tail[..i], &tail[i..]),
            None => (tail, ""),
        };
        if path_raw.contains('\\') {
            return Err(LottieError::UrlRejected(
                "backslashes are disallowed in remote URLs".into(),
            ));
        }
        if has_parent_traversal(path_raw) {
            return Err(LottieError::UrlRejected(format!(
                "path traversal (`..`) is disallowed in URL: {url}"
            )));
        }

        let (host, port) = parse_authority(authority)?;

        if !self.allowed_hosts.is_empty() && !host.matches_allowed(&self.allowed_hosts) {
            let policy_host = host.policy_name();
            return Err(LottieError::UrlRejected(format!(
                "host `{policy_host}` is not in LottieUrlPolicy::allowed_hosts"
            )));
        }

        if !self.allow_private_hosts && host.is_private_or_ssrf() {
            let policy_host = host.policy_name();
            return Err(LottieError::UrlRejected(format!(
                "private, loopback, or metadata host `{policy_host}` is blocked by SSRF policy"
            )));
        }

        let default_port = if canonical_scheme == "https" { 443 } else { 80 };
        let mut canonical = String::with_capacity(url.len() + 1);
        canonical.push_str(canonical_scheme);
        canonical.push_str("://");
        host.write_authority(&mut canonical);
        if let Some(p) = port
            && p != default_port
        {
            write!(canonical, ":{p}").ok();
        }
        if path_raw.is_empty() {
            canonical.push('/');
        } else {
            canonical.push_str(path_raw);
        }
        canonical.push_str(suffix);

        Ok(LottieUrlTarget::RemoteUrl(canonical))
    }
}

/// Runs `f` with the ASCII-lowercased hostname, using a 253-byte stack buffer (RFC 1035 max
/// hostname length) to avoid heap allocation on uppercase ASCII hostnames.
fn with_ascii_lower_host<R>(host: &str, f: impl FnOnce(&str) -> R) -> R {
    if !host.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(host);
    }
    if host.is_ascii() && host.len() <= 253 {
        let mut buf = [0u8; 253];
        for (dst, &src) in buf.iter_mut().zip(host.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..host.len()]) {
            return f(lower);
        }
    }
    f(&host.to_ascii_lowercase())
}

enum ParsedHost<'a> {
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
    Domain(&'a str),
}

impl ParsedHost<'_> {
    fn policy_name(&self) -> String {
        match self {
            Self::Ipv4(v4) => v4.to_string(),
            Self::Ipv6(v6) => v6.to_string(),
            Self::Domain(d) => d.to_ascii_lowercase(),
        }
    }

    fn matches_allowed(&self, allowed_hosts: &[String]) -> bool {
        match self {
            Self::Domain(d) => with_ascii_lower_host(d, |lower| {
                allowed_hosts.iter().any(|h| h.as_str() == lower)
            }),
            Self::Ipv4(v4) => {
                let s = v4.to_string();
                allowed_hosts.iter().any(|h| h == &s)
            }
            Self::Ipv6(v6) => {
                let s = v6.to_string();
                allowed_hosts.iter().any(|h| h == &s)
            }
        }
    }

    fn write_authority(&self, out: &mut String) {
        match self {
            Self::Ipv4(v4) => {
                write!(out, "{v4}").ok();
            }
            Self::Ipv6(v6) => {
                write!(out, "[{v6}]").ok();
            }
            Self::Domain(d) => {
                if !d.bytes().any(|b| b.is_ascii_uppercase()) {
                    out.push_str(d);
                } else {
                    for b in d.bytes() {
                        out.push(b.to_ascii_lowercase() as char);
                    }
                }
            }
        }
    }

    fn is_private_or_ssrf(&self) -> bool {
        match self {
            Self::Ipv4(v4) => is_private_v4(*v4),
            Self::Ipv6(v6) => is_private_v6(*v6),
            Self::Domain(d) => is_private_domain(d),
        }
    }
}

pub(super) fn normalize_allowed_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return Ipv6Addr::from_str(inner).ok().map(|ip| ip.to_string());
    }
    if let Ok(ip) = Ipv6Addr::from_str(trimmed) {
        return Some(ip.to_string());
    }
    let host = trimmed.trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn parse_authority(authority: &str) -> Result<(ParsedHost<'_>, Option<u16>), LottieError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(LottieError::UrlRejected(
                "unterminated IPv6 host literal".into(),
            ));
        };
        let ip_str = &rest[..end];
        let after = &rest[end + 1..];
        let port = if let Some(port_str) = after.strip_prefix(':') {
            Some(validate_port(port_str)?)
        } else if !after.is_empty() {
            return Err(LottieError::UrlRejected(
                "unexpected characters after IPv6 host literal".into(),
            ));
        } else {
            None
        };
        let ip = Ipv6Addr::from_str(ip_str).map_err(|_| {
            LottieError::UrlRejected(format!("invalid IPv6 literal `{ip_str}`"))
        })?;
        return Ok((ParsedHost::Ipv6(ip), port));
    }

    let (host_raw, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(validate_port(p)?)),
        None => (authority, None),
    };
    if host_raw.is_empty()
        || !host_raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err(LottieError::UrlRejected(format!(
            "invalid host `{host_raw}`"
        )));
    }
    if host_raw.starts_with('.') || host_raw.contains("..") {
        return Err(LottieError::UrlRejected(format!(
            "invalid empty label in host `{host_raw}`"
        )));
    }
    let host = host_raw.strip_suffix('.').unwrap_or(host_raw);
    if host.is_empty() {
        return Err(LottieError::UrlRejected("remote URL host is empty".into()));
    }
    if looks_like_numeric_ipv4_shorthand(host) {
        let lower = host.to_ascii_lowercase();
        return Err(LottieError::UrlRejected(format!(
            "ambiguous numeric IPv4 host `{lower}` is disallowed"
        )));
    }
    if let Ok(v4) = Ipv4Addr::from_str(host) {
        return Ok((ParsedHost::Ipv4(v4), port));
    }
    if host
        .split('.')
        .all(|label| !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(LottieError::UrlRejected(format!(
            "invalid IPv4 literal `{host}`"
        )));
    }
    Ok((ParsedHost::Domain(host), port))
}

fn validate_port(port_str: &str) -> Result<u16, LottieError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(LottieError::UrlRejected(format!(
            "invalid URL port `{port_str}`"
        )));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| LottieError::UrlRejected(format!("URL port out of range `{port_str}`")))?;
    if port == 0 {
        return Err(LottieError::UrlRejected("URL port 0 is disallowed".into()));
    }
    Ok(port)
}

fn ends_with_ascii_ci(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

fn strip_hex_prefix(s: &str) -> Option<&str> {
    s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
}

fn is_private_domain(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || ends_with_ascii_ci(host, ".localhost")
        || ends_with_ascii_ci(host, ".local")
        || ends_with_ascii_ci(host, ".internal")
        || ends_with_ascii_ci(host, ".home.arpa")
        || host.eq_ignore_ascii_case("metadata.google.internal")
}

fn looks_like_numeric_ipv4_shorthand(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = strip_hex_prefix(host)
        && !hex.is_empty()
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return true;
    }
    // Dotted shorthand with octal/hex labels (e.g. `0177.0.0.1` or `127.1`).
    let parts: Vec<&str> = host.split('.').collect();
    if (2..=4).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty()
                && (p.bytes().all(|b| b.is_ascii_digit())
                    || strip_hex_prefix(p)
                        .is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit())))
        })
        && (parts.len() < 4
            || parts
                .iter()
                .any(|p| strip_hex_prefix(p).is_some() || (p.len() > 1 && p.starts_with('0'))))
    {
        return true;
    }
    false
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        // "This network" (0.0.0.0/8)
        || o[0] == 0
        // Shared Address Space / CGNAT (100.64.0.0/10)
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // Benchmarking (198.18.0.0/15)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        // Reserved / future use (240.0.0.0/4)
        || o[0] >= 240
}

#[inline]
fn ipv4_from_u16_pair(hi: u16, lo: u16) -> Ipv4Addr {
    Ipv4Addr::new((hi >> 8) as u8, (hi & 0xff) as u8, (lo >> 8) as u8, (lo & 0xff) as u8)
}

fn is_private_v6(v6: Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return true;
    }
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_private_v4(mapped);
    }
    let segs = v6.segments();
    // Deprecated IPv4-compatible IPv6 (`::a.b.c.d`).
    if segs[..6] == [0; 6] {
        return is_private_v4(ipv4_from_u16_pair(segs[6], segs[7]));
    }
    // IPv4-translated prefix (`::ffff:0:0:0/96`, RFC 2765).
    if segs[..6] == [0, 0, 0, 0, 0xffff, 0] {
        return is_private_v4(ipv4_from_u16_pair(segs[6], segs[7]));
    }
    // NAT64 well-known prefix (`64:ff9b::/96`, RFC 6052).
    if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        return is_private_v4(ipv4_from_u16_pair(segs[6], segs[7]));
    }
    // NAT64 local-use prefix (`64:ff9b:1::/48`, RFC 8215 — private translation block).
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return true;
    }
    // 6to4 prefix (`2002::/16`).
    if segs[0] == 0x2002 {
        return is_private_v4(ipv4_from_u16_pair(segs[1], segs[2]));
    }
    // Discard-only prefix (`100::/64`, RFC 6666).
    if segs[..4] == [0x0100, 0, 0, 0] {
        return true;
    }
    let s0 = segs[0];
    // Unique Local Addresses (fc00::/7), link-local (fe80::/10), site-local (fec0::/10),
    // Teredo (2001::/32), benchmarking (2001:2::/48), ORCHID/ORCHIDv2 (2001:10::/28,
    // 2001:20::/28), and documentation (2001:db8::/32).
    (s0 & 0xfe00) == 0xfc00
        || (s0 & 0xffc0) == 0xfe80
        || (s0 & 0xffc0) == 0xfec0
        || (s0 == 0x2001 && segs[1] == 0x0000)
        || (s0 == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000)
        || (s0 == 0x2001 && matches!(segs[1] & 0xfff0, 0x0010 | 0x0020))
        || (s0 == 0x2001 && segs[1] == 0x0db8)
}
