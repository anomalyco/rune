use super::{DEFAULT_MAX_URL_BYTES, MAX_REDIRECTS_CAP, RemoteError, UrlPolicy};
use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

impl Default for UrlPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl UrlPolicy {
    /// Default hardened policy: allows `http`/`https`, blocks private/loopback/metadata hosts,
    /// blocks `https -> http` downgrades, caps redirects at 5, and strips credentials on
    /// cross-origin redirects.
    #[must_use]
    pub fn strict() -> Self {
        Self {
            allow_http: true,
            allow_private_hosts: false,
            allow_https_downgrade: false,
            max_redirects: 5,
            max_url_bytes: DEFAULT_MAX_URL_BYTES,
            strip_credentials_on_cross_origin: true,
            allowed_hosts: Vec::new(),
        }
    }

    /// Strict HTTPS-only policy: same SSRF and redirect protections as [`Self::strict`], plus
    /// rejects cleartext `http://` URLs.
    #[must_use]
    pub fn https_only() -> Self {
        let mut policy = Self::strict();
        policy.allow_http = false;
        policy
    }

    /// Policy for trusted local/LAN project servers: permits loopback and private-network hosts
    /// while still enforcing `http`/`https` schemes, redirect limits, and header sanitization.
    #[must_use]
    pub fn allow_local_dev() -> Self {
        let mut policy = Self::strict();
        policy.allow_private_hosts = true;
        policy
    }

    /// Restricts requests to an explicit list of hostnames (normalized to lowercase ASCII).
    #[must_use]
    pub fn with_allowed_hosts<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_hosts = hosts
            .into_iter()
            .map(|h| fold_allowed_host(h.into()))
            .filter(|h| !h.is_empty())
            .collect();
        self
    }

    /// Returns the effective redirect cap, clamped to [`MAX_REDIRECTS_CAP`].
    #[must_use]
    pub fn effective_max_redirects(&self) -> usize {
        self.max_redirects.min(MAX_REDIRECTS_CAP)
    }

    /// Validates a resolved IP address against this policy's SSRF rules. Custom [`crate::remote::RangeFetcher`]
    /// implementations should call this after DNS resolution before opening a socket to prevent
    /// DNS-rebinding SSRF attacks.
    pub fn validate_ip(&self, ip: IpAddr) -> Result<(), RemoteError> {
        if self.allow_private_hosts {
            return Ok(());
        }
        if is_blocked_ip(ip) {
            return Err(RemoteError::BlockedHost(format!(
                "IP address {ip} is in a private, loopback, link-local, or reserved range"
            )));
        }
        Ok(())
    }

    /// Validates a parsed hostname against allowlist and SSRF rules.
    pub(super) fn validate_host(&self, host: &str) -> Result<(), RemoteError> {
        let normalized = normalize_host_for_match(host);
        if normalized.is_empty() {
            return Err(RemoteError::InvalidUrl("empty host".into()));
        }

        if !self.allowed_hosts.is_empty()
            && !self.allowed_hosts.iter().any(|allowed| *allowed == *normalized)
        {
            return Err(RemoteError::BlockedHost(format!(
                "host '{normalized}' is not in the configured allowlist"
            )));
        }

        if let Some(ip) = parse_literal_ip(&normalized)? {
            return self.validate_ip(ip);
        }

        if !self.allow_private_hosts && is_blocked_hostname(&normalized) {
            return Err(RemoteError::BlockedHost(format!(
                "host '{normalized}' targets a loopback, local, or metadata domain"
            )));
        }

        Ok(())
    }
}

pub(super) fn parse_authority(authority: &str) -> Result<(String, Option<u16>), RemoteError> {
    if authority.is_empty() {
        return Err(RemoteError::InvalidUrl("empty authority".into()));
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(close) = rest.find(']') else {
            return Err(RemoteError::InvalidUrl("unterminated IPv6 host literal".into()));
        };
        let ip_str = &rest[..close];
        let ip = Ipv6Addr::from_str(ip_str)
            .map_err(|_| RemoteError::InvalidUrl(format!("invalid IPv6 host literal '{ip_str}'")))?;
        let after_bracket = &rest[close + 1..];
        let port = parse_optional_port(after_bracket)?;
        return Ok((ip.to_string(), port));
    }

    let (raw_host, port_part) = match authority.find(':') {
        Some(idx) => {
            if authority[idx + 1..].contains(':') {
                return Err(RemoteError::InvalidUrl(
                    "unbracketed IPv6 literal or duplicate port separator".into(),
                ));
            }
            (&authority[..idx], &authority[idx..])
        }
        None => (authority, ""),
    };
    if raw_host.is_empty() {
        return Err(RemoteError::InvalidUrl("missing host".into()));
    }
    if !raw_host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    {
        return Err(RemoteError::InvalidUrl(format!("host '{raw_host}' contains invalid characters")));
    }

    let port = parse_optional_port(port_part)?;
    Ok((raw_host.to_ascii_lowercase(), port))
}

fn parse_optional_port(suffix: &str) -> Result<Option<u16>, RemoteError> {
    if suffix.is_empty() {
        return Ok(None);
    }
    let Some(digits) = suffix.strip_prefix(':') else {
        return Err(RemoteError::InvalidUrl(format!("unexpected authority suffix '{suffix}'")));
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(RemoteError::InvalidUrl(format!("invalid port '{digits}'")));
    }
    let port = digits
        .parse::<u16>()
        .map_err(|_| RemoteError::InvalidUrl(format!("port '{digits}' out of range")))?;
    if port == 0 {
        return Err(RemoteError::InvalidUrl("port 0 is not allowed".into()));
    }
    Ok(Some(port))
}

/// `host` trimmed, without trailing dots, and lowercase ASCII; borrowed unless it has an ASCII
/// uppercase letter to fold (non-ASCII bytes stay as they are, like `to_ascii_lowercase`).
fn normalize_host_for_match(host: &str) -> Cow<'_, str> {
    let host = host.trim().trim_end_matches('.');
    if host.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(host.to_ascii_lowercase())
    } else {
        Cow::Borrowed(host)
    }
}

/// `host` normalized for matching (`normalize_host_for_match`), reusing its buffer when
/// nothing was trimmed or folded.
fn fold_allowed_host(host: String) -> String {
    // Borrowed at full length means nothing was trimmed or folded: keep `host` as is.
    let folded = match normalize_host_for_match(&host) {
        Cow::Borrowed(n) if n.len() == host.len() => None,
        n => Some(n.into_owned()),
    };
    folded.unwrap_or(host)
}

fn parse_literal_ip(host: &str) -> Result<Option<IpAddr>, RemoteError> {
    if let Ok(v4) = Ipv4Addr::from_str(host) {
        return Ok(Some(IpAddr::V4(v4)));
    }
    if let Ok(v6) = Ipv6Addr::from_str(host) {
        return Ok(Some(IpAddr::V6(v6)));
    }
    // Reject obfuscated numeric IPv4 literals (single decimal integer, hex `0x...`, or octal
    // labels like `0177.0.0.1`) that some OS resolvers interpret as loopback/private IPs.
    if looks_like_obfuscated_ipv4(host) {
        return Err(RemoteError::BlockedHost(format!(
            "host '{host}' uses an ambiguous numeric IP encoding"
        )));
    }
    Ok(None)
}

fn looks_like_obfuscated_ipv4(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    let mut count = 0usize;
    for part in host.split('.') {
        count += 1;
        if count > 4 || part.is_empty() {
            return false;
        }
        let numeric_like =
            if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
                !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
            } else {
                part.bytes().all(|b| b.is_ascii_digit())
            };
        if !numeric_like {
            return false;
        }
    }
    // Standard 4-part decimal without leading zeros would already have parsed via Ipv4Addr::from_str.
    true
}

fn is_blocked_hostname(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host == "home.arpa"
        || host.ends_with(".home.arpa")
        || host == "metadata.google.internal"
        || host == "metadata.goog"
        || host == "instance-data"
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || o[0] == 0 // 0.0.0.0/8 "this network"
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // 100.64.0.0/10 CGNAT
        || (o[0] == 198 && (o[1] & 0b1111_1110) == 18) // 198.18.0.0/15 benchmarking
        || o[0] >= 240 // 240.0.0.0/4 reserved
}

#[inline]
fn ipv4_from_u16_pair(hi: u16, lo: u16) -> Ipv4Addr {
    Ipv4Addr::new((hi >> 8) as u8, (hi & 0xff) as u8, (lo >> 8) as u8, (lo & 0xff) as u8)
}

fn is_blocked_ipv6(v6: Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return true;
    }
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    let s = v6.segments();
    // Deprecated IPv4-compatible IPv6 (`::a.b.c.d`).
    if s[..6] == [0; 6] {
        return is_blocked_ipv4(ipv4_from_u16_pair(s[6], s[7]));
    }
    // IPv4-translated prefix (`::ffff:0:0:0/96`, RFC 2765).
    if s[..6] == [0, 0, 0, 0, 0xffff, 0] {
        return is_blocked_ipv4(ipv4_from_u16_pair(s[6], s[7]));
    }
    // NAT64 well-known prefix (`64:ff9b::/96`, RFC 6052).
    if s[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        return is_blocked_ipv4(ipv4_from_u16_pair(s[6], s[7]));
    }
    // NAT64 local-use prefix (`64:ff9b:1::/48`, RFC 8215 — private translation block).
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001 {
        return true;
    }
    // 6to4 prefix (`2002::/16`).
    if s[0] == 0x2002 {
        return is_blocked_ipv4(ipv4_from_u16_pair(s[1], s[2]));
    }
    // Discard-only prefix (`100::/64`, RFC 6666).
    if s[..4] == [0x0100, 0, 0, 0] {
        return true;
    }
    let s0 = s[0];
    // Unique Local Addresses (fc00::/7), link-local (fe80::/10), site-local (fec0::/10),
    // Teredo (2001::/32), benchmarking (2001:2::/48, RFC 5180), ORCHID/ORCHIDv2
    // (2001:10::/28, 2001:20::/28), and documentation (2001:db8::/32).
    (s0 & 0xfe00) == 0xfc00
        || (s0 & 0xffc0) == 0xfe80
        || (s0 & 0xffc0) == 0xfec0
        || (s0 == 0x2001 && s[1] == 0x0000)
        || (s0 == 0x2001 && s[1] == 0x0002 && s[2] == 0x0000)
        || (s0 == 0x2001 && matches!(s[1] & 0xfff0, 0x0010 | 0x0020))
        || (s0 == 0x2001 && s[1] == 0x0db8)
}
