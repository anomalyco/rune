//! URL parsing, scheme restriction (`http`/`https` only), SSRF/private-network guards, redirect
//! chain enforcement, and HTTP header sanitization.

use super::RemoteError;
use std::borrow::Cow;
use std::fmt::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// Hard upper bound on redirect hops regardless of caller configuration.
pub const MAX_REDIRECTS_CAP: usize = 16;

/// Default maximum length of a remote media URL in bytes.
pub const DEFAULT_MAX_URL_BYTES: usize = 8 * 1024;

/// Allowed URL scheme for remote HTTP range streaming.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UrlScheme {
    /// Cleartext HTTP (`http://`).
    Http,
    /// TLS-encrypted HTTPS (`https://`).
    Https,
}

impl UrlScheme {
    /// Canonical lowercase scheme name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    /// Default TCP port for this scheme.
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

impl fmt::Display for UrlScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Security policy governing URL validation, SSRF protection, and HTTP redirects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlPolicy {
    /// Whether cleartext `http://` URLs are accepted alongside `https://`.
    pub allow_http: bool,
    /// Whether loopback, RFC 1918 private, link-local, metadata, and ULA targets are allowed.
    /// Defaults to `false` to prevent SSRF against local services and cloud metadata endpoints.
    pub allow_private_hosts: bool,
    /// Whether redirects from `https://` to `http://` are allowed. Defaults to `false`.
    pub allow_https_downgrade: bool,
    /// Maximum number of redirects followed for a single request (clamped to [`MAX_REDIRECTS_CAP`]).
    pub max_redirects: usize,
    /// Maximum accepted URL length in bytes.
    pub max_url_bytes: usize,
    /// Strip sensitive headers (`Authorization`, `Cookie`, etc.) when following a cross-origin
    /// redirect. Defaults to `true`.
    pub strip_credentials_on_cross_origin: bool,
    /// Optional lowercase hostname allowlist. Empty means any host passing SSRF checks.
    pub allowed_hosts: Vec<String>,
}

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

    /// Validates a resolved IP address against this policy's SSRF rules. Custom [`super::RangeFetcher`]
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
    fn validate_host(&self, host: &str) -> Result<(), RemoteError> {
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

/// A validated, normalized `http` or `https` URL with fragment stripped and SSRF checks applied.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ValidatedUrl {
    scheme: UrlScheme,
    host: String,
    port: Option<u16>,
    path_and_query: String,
    canonical: String,
}

impl ValidatedUrl {
    /// Parses and validates `raw` against `policy`.
    pub fn parse(raw: &str, policy: &UrlPolicy) -> Result<Self, RemoteError> {
        if raw.is_empty() {
            return Err(RemoteError::InvalidUrl("URL must not be empty".into()));
        }
        if raw.len() > policy.max_url_bytes {
            return Err(RemoteError::InvalidUrl(format!(
                "URL length {} exceeds {}-byte limit",
                raw.len(),
                policy.max_url_bytes
            )));
        }
        if has_forbidden_url_bytes(raw) {
            return Err(RemoteError::InvalidUrl(
                "URL contains whitespace or ASCII control characters".into(),
            ));
        }

        let without_fragment = raw.split('#').next().unwrap_or(raw);
        let Some(scheme_sep) = without_fragment.find("://") else {
            return Err(RemoteError::InvalidUrl(
                "URL must include an explicit http:// or https:// scheme".into(),
            ));
        };

        let scheme_raw = &without_fragment[..scheme_sep];
        let scheme = if scheme_raw.eq_ignore_ascii_case("https") {
            UrlScheme::Https
        } else if scheme_raw.eq_ignore_ascii_case("http") {
            if !policy.allow_http {
                return Err(RemoteError::InvalidUrl(
                    "cleartext http:// scheme is disabled by URL policy".into(),
                ));
            }
            UrlScheme::Http
        } else {
            return Err(RemoteError::InvalidUrl(format!(
                "unsupported URL scheme '{scheme_raw}' (only http and https are allowed)"
            )));
        };

        let after_scheme = &without_fragment[scheme_sep + 3..];
        let (authority, path_and_query) = split_authority_and_path(after_scheme)?;
        let (host, port) = parse_authority(authority)?;
        policy.validate_host(&host)?;

        let canonical = format_canonical(scheme, &host, port, &path_and_query);
        Ok(Self { scheme, host, port, path_and_query, canonical })
    }

    /// URL scheme (`http` or `https`).
    #[must_use]
    pub const fn scheme(&self) -> UrlScheme {
        self.scheme
    }

    /// Normalized lowercase host (without brackets for IPv6 literals).
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Explicit port if present in the URL.
    #[must_use]
    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    /// Effective TCP port (explicit port, or 80/443 for the scheme).
    #[must_use]
    pub const fn effective_port(&self) -> u16 {
        match self.port {
            Some(p) => p,
            None => self.scheme.default_port(),
        }
    }

    /// Path and optional query string, always starting with `/`.
    #[must_use]
    pub fn path_and_query(&self) -> &str {
        &self.path_and_query
    }

    /// Path component without query string.
    #[must_use]
    pub fn path(&self) -> &str {
        self.path_and_query.split('?').next().unwrap_or(&self.path_and_query)
    }

    /// Canonical string representation of the validated URL.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Returns `true` when `self` and `other` share identical scheme, host, and effective port.
    #[must_use]
    pub fn is_same_origin(&self, other: &Self) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.effective_port() == other.effective_port()
    }

    /// Resolves an HTTP `Location` redirect target relative to `self` and validates it against
    /// `policy`.
    pub fn resolve_redirect(&self, location: &str, policy: &UrlPolicy) -> Result<Self, RemoteError> {
        let loc = location.trim();
        if loc.is_empty() {
            return Err(RemoteError::RedirectRejected("empty Location header".into()));
        }
        if has_forbidden_url_bytes(loc) {
            return Err(RemoteError::RedirectRejected(
                "Location header contains whitespace or control characters".into(),
            ));
        }

        let resolved = if loc.contains("://") {
            loc.to_owned()
        } else if let Some(rest) = loc.strip_prefix("//") {
            format!("{}://{rest}", self.scheme.as_str())
        } else {
            let origin = format_origin(self.scheme, &self.host, self.port);
            if loc.starts_with('/') {
                format!("{origin}{loc}")
            } else if loc.starts_with('?') {
                format!("{origin}{}{loc}", self.path())
            } else {
                let base_dir = match self.path().rfind('/') {
                    Some(idx) => &self.path()[..=idx],
                    None => "/",
                };
                format!("{origin}{base_dir}{loc}")
            }
        };

        Self::parse(&resolved, policy).map_err(|err| match err {
            RemoteError::BlockedHost(msg) => RemoteError::BlockedHost(msg),
            other => RemoteError::RedirectRejected(other.to_string()),
        })
    }
}

impl fmt::Display for ValidatedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

/// Outcome of validating a single HTTP redirect hop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedirectStep {
    /// Validated next URL to request.
    pub next_url: ValidatedUrl,
    /// `true` if the redirect crosses scheme, host, or port boundaries.
    pub cross_origin: bool,
    /// `true` if sensitive authentication headers must be stripped before following.
    pub strip_credentials: bool,
    /// 1-based redirect hop count after this step.
    pub hop: usize,
}

/// Stateful redirect chain enforcer that caps hop counts, prevents loops, forbids `https -> http`
/// downgrade, re-runs SSRF validation, and flags cross-origin credential stripping.
#[derive(Clone, Debug)]
pub struct RedirectGuard {
    current: ValidatedUrl,
    visited: Vec<String>,
    hops: usize,
}

impl RedirectGuard {
    /// Starts a redirect chain at `initial`.
    #[must_use]
    pub fn new(initial: ValidatedUrl) -> Self {
        let visited = vec![initial.as_str().to_owned()];
        Self { current: initial, visited, hops: 0 }
    }

    /// Current URL at the tip of the chain.
    #[must_use]
    pub fn current(&self) -> &ValidatedUrl {
        &self.current
    }

    /// Number of redirects followed so far.
    #[must_use]
    pub const fn hops(&self) -> usize {
        self.hops
    }

    /// Validates and records a redirect to `location` under `policy`.
    pub fn step(&mut self, location: &str, policy: &UrlPolicy) -> Result<RedirectStep, RemoteError> {
        let max_hops = policy.effective_max_redirects();
        if self.hops >= max_hops {
            return Err(RemoteError::RedirectRejected(format!(
                "redirect count exceeded limit of {max_hops}"
            )));
        }

        let next_url = self.current.resolve_redirect(location, policy)?;

        if !policy.allow_https_downgrade
            && self.current.scheme() == UrlScheme::Https
            && next_url.scheme() == UrlScheme::Http
        {
            return Err(RemoteError::RedirectRejected(
                "https-to-http redirect downgrade is forbidden".into(),
            ));
        }

        if self.visited.iter().any(|seen| seen == next_url.as_str()) {
            return Err(RemoteError::RedirectRejected(format!(
                "redirect loop detected targeting {}",
                next_url.as_str()
            )));
        }

        let cross_origin = !self.current.is_same_origin(&next_url);
        let strip_credentials = cross_origin && policy.strip_credentials_on_cross_origin;
        self.hops += 1;
        self.visited.push(next_url.as_str().to_owned());
        self.current = next_url.clone();

        Ok(RedirectStep { next_url, cross_origin, strip_credentials, hop: self.hops })
    }
}

/// Validates a caller-supplied HTTP request header name and value against CRLF injection and
/// reserved framing/range headers.
pub(crate) fn validate_custom_header(name: &str, value: &str) -> Result<(), RemoteError> {
    if name.is_empty() || !name.bytes().all(is_http_token_byte) {
        return Err(RemoteError::InvalidHeader(format!("invalid header name '{name}'")));
    }
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(RemoteError::InvalidHeader(format!(
            "header '{name}' value contains CR, LF, or NUL"
        )));
    }
    if is_reserved_transport_header(name) {
        return Err(RemoteError::InvalidHeader(format!(
            "header '{name}' is managed by the range transport and cannot be overridden"
        )));
    }
    Ok(())
}

/// Returns `true` for headers whose values must be stripped on cross-origin redirects and redacted
/// from logs.
#[must_use]
pub(crate) fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("set-cookie")
        || name.eq_ignore_ascii_case("x-api-key")
        || name.eq_ignore_ascii_case("x-auth-token")
}

/// Removes sensitive credentials from a header list (used when crossing origins on redirect).
pub(crate) fn strip_sensitive_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| !is_sensitive_header(name));
}

fn is_reserved_transport_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("range")
        || name.eq_ignore_ascii_case("if-range")
        || name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("keep-alive")
        || name.eq_ignore_ascii_case("upgrade")
        || name.eq_ignore_ascii_case("te")
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn has_forbidden_url_bytes(s: &str) -> bool {
    s.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

fn split_authority_and_path(after_scheme: &str) -> Result<(&str, String), RemoteError> {
    if after_scheme.is_empty() {
        return Err(RemoteError::InvalidUrl("missing host".into()));
    }
    let split_idx = after_scheme.find(['/', '?']);
    let (authority, rest) = match split_idx {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    if authority.contains('\\') {
        return Err(RemoteError::InvalidUrl("authority must not contain backslashes".into()));
    }
    if authority.contains('@') {
        return Err(RemoteError::InvalidUrl(
            "embedded userinfo credentials (user@host) are forbidden".into(),
        ));
    }
    let path_and_query = if rest.is_empty() {
        "/".to_owned()
    } else if rest.starts_with('?') {
        format!("/{rest}")
    } else {
        rest.to_owned()
    };
    Ok((authority, path_and_query))
}

fn parse_authority(authority: &str) -> Result<(String, Option<u16>), RemoteError> {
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

fn write_origin(out: &mut String, scheme: UrlScheme, host: &str, port: Option<u16>) {
    out.push_str(scheme.as_str());
    out.push_str("://");
    if host.contains(':') {
        out.push('[');
        out.push_str(host);
        out.push(']');
    } else {
        out.push_str(host);
    }
    if let Some(p) = port
        && p != scheme.default_port()
    {
        write!(out, ":{p}").ok();
    }
}

fn format_origin(scheme: UrlScheme, host: &str, port: Option<u16>) -> String {
    let mut out = String::with_capacity(scheme.as_str().len() + 3 + host.len() + 8);
    write_origin(&mut out, scheme, host, port);
    out
}

fn format_canonical(scheme: UrlScheme, host: &str, port: Option<u16>, path_and_query: &str) -> String {
    let mut out =
        String::with_capacity(scheme.as_str().len() + 3 + host.len() + 8 + path_and_query.len());
    write_origin(&mut out, scheme, host, port);
    out.push_str(path_and_query);
    out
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

fn is_blocked_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    let s = v6.segments();
    // IPv4-compatible deprecated ::a.b.c.d
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        if v6.is_unspecified() || v6.is_loopback() {
            return true;
        }
        let embedded = Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        return is_blocked_ipv4(embedded);
    }
    // NAT64 well-known prefix 64:ff9b::/96
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        let embedded = Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        return is_blocked_ipv4(embedded);
    }
    // 6to4 prefix 2002::/16
    if s[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (s[1] >> 8) as u8,
            (s[1] & 0xff) as u8,
            (s[2] >> 8) as u8,
            (s[2] & 0xff) as u8,
        );
        return is_blocked_ipv4(embedded);
    }

    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
        || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 deprecated site-local
        || (s[0] == 0x2001 && s[1] == 0x0000) // 2001::/32 Teredo tunneling (RFC 4380)
        || (s[0] == 0x2001 && s[1] == 0x0db8) // 2001:db8::/32 documentation
}
