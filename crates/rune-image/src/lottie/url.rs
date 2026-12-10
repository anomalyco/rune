//! URL parsing, canonicalization, scheme validation, and SSRF/private-network guards for
//! [`LottieCache`](super::LottieCache).
//!
//! Parses every URL once into canonical components, validates scheme, host allowlists, and
//! literal/well-known private/loopback/metadata/NAT64 addresses against the parsed form, and
//! hands the serialized canonical URL to the browser fetch pipeline or caller-supplied fetcher.
//! On native targets, local paths and `file://` URLs additionally reject Windows UNC network
//! shares and device paths.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::str::FromStr;

use rune_core::LottieError;

use crate::from_url::is_unc_or_device_path;

/// Default maximum accepted Lottie URL byte length.
const DEFAULT_MAX_LOTTIE_URL_BYTES: usize = 4 * 1024;

/// Security policy controlling URL scheme admission, SSRF protection, and host allowlists for
/// [`LottieCache::url`](super::LottieCache::url) and
/// [`LottieCache::load_url_with_fetcher`](super::LottieCache::load_url_with_fetcher).
///
/// # Native Fetcher Note
///
/// `LottieUrlPolicy` validates URL syntax, schemes, host allowlists, and literal/well-known
/// private addresses before handing the canonicalized URL to the fetcher. On native targets, DNS
/// names that resolve to private or loopback addresses can only be stopped at connection time:
/// callers supplying a fetcher to [`LottieCache::load_url_with_fetcher`](super::LottieCache::load_url_with_fetcher)
/// should disable automatic HTTP redirects (or re-validate every redirect target) and reject
/// private/loopback resolved peer IP addresses before connecting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LottieUrlPolicy {
    /// Whether local file paths and `file://` URLs are permitted (default `true` on native,
    /// `false` on `wasm32`).
    pub allow_file: bool,
    /// Whether cleartext `http://` URLs are permitted alongside `https://` (default `false`).
    pub allow_http: bool,
    /// Whether loopback, RFC 1918 private, link-local, cloud metadata, CGNAT, and ULA hosts are
    /// permitted (default `false` to prevent SSRF).
    pub allow_private_hosts: bool,
    /// Whether relative paths/URLs without a scheme (such as `"assets/loader.lottie"`) are
    /// permitted (default `true`). Path traversal (`..`) is always rejected.
    pub allow_relative: bool,
    /// Maximum accepted URL length in bytes (default `4096`).
    pub max_url_bytes: usize,
    /// Optional lowercase hostname allowlist for remote `http`/`https` URLs. Empty permits any
    /// public host passing SSRF checks.
    pub allowed_hosts: Vec<String>,
}

impl Default for LottieUrlPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl LottieUrlPolicy {
    /// Default hardened policy: allows relative paths, local files on native, and `https://` to
    /// public hosts; blocks `http://`, private/loopback/metadata hosts, dangerous schemes,
    /// credentials in URLs, and path traversal.
    ///
    /// Because local files and relative paths are enabled on native targets, callers accepting
    /// untrusted remote URLs should use [`Self::https_only`] instead.
    #[must_use]
    pub fn strict() -> Self {
        Self {
            allow_file: !cfg!(all(target_arch = "wasm32", target_os = "unknown")),
            allow_http: false,
            allow_private_hosts: false,
            allow_relative: true,
            max_url_bytes: DEFAULT_MAX_LOTTIE_URL_BYTES,
            allowed_hosts: Vec::new(),
        }
    }

    /// Recommended policy for untrusted remote URLs: allows only `https://` to public hosts and
    /// rejects `file://`, relative paths, cleartext `http://`, and private/loopback/metadata hosts.
    #[must_use]
    pub fn https_only() -> Self {
        Self {
            allow_file: false,
            allow_http: false,
            allow_private_hosts: false,
            allow_relative: false,
            max_url_bytes: DEFAULT_MAX_LOTTIE_URL_BYTES,
            allowed_hosts: Vec::new(),
        }
    }

    /// Local development policy: permits `http://` and loopback/private hosts while still
    /// rejecting dangerous schemes, credentials in URLs, and path traversal.
    #[must_use]
    pub fn allow_local_dev() -> Self {
        Self {
            allow_http: true,
            allow_private_hosts: true,
            ..Self::strict()
        }
    }

    /// Configures whether cleartext `http://` URLs are allowed.
    #[must_use]
    pub const fn with_allow_http(mut self, allow: bool) -> Self {
        self.allow_http = allow;
        self
    }

    /// Configures whether local files and `file://` URLs are allowed.
    #[must_use]
    pub const fn with_allow_file(mut self, allow: bool) -> Self {
        self.allow_file = allow;
        self
    }

    /// Configures whether loopback, private, and link-local hosts are allowed.
    #[must_use]
    pub const fn with_allow_private_hosts(mut self, allow: bool) -> Self {
        self.allow_private_hosts = allow;
        self
    }

    /// Configures whether scheme-less relative URLs/paths are allowed.
    #[must_use]
    pub const fn with_allow_relative(mut self, allow: bool) -> Self {
        self.allow_relative = allow;
        self
    }

    /// Sets the maximum accepted URL length in bytes.
    #[must_use]
    pub const fn with_max_url_bytes(mut self, max_bytes: usize) -> Self {
        self.max_url_bytes = max_bytes;
        self
    }

    /// Restricts remote `http`/`https` requests to an explicit list of lowercase hostnames.
    #[must_use]
    pub fn with_allowed_hosts<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.allowed_hosts = hosts
            .into_iter()
            .filter_map(|h| normalize_allowed_host(h.as_ref()))
            .collect();
        self
    }

    /// Validates `url` against this policy, parsing it once and returning either a validated
    /// local file path or a canonicalized remote/relative URL string.
    pub(crate) fn validate(&self, url: &str) -> Result<LottieUrlTarget, LottieError> {
        if url.is_empty() {
            return Err(LottieError::UrlRejected("URL is empty".into()));
        }
        if url.len() > self.max_url_bytes {
            return Err(LottieError::UrlRejected(format!(
                "URL length ({} bytes) exceeds limit ({})",
                url.len(),
                self.max_url_bytes
            )));
        }
        if url != url.trim() {
            return Err(LottieError::UrlRejected(
                "leading or trailing whitespace is disallowed in URLs".into(),
            ));
        }
        if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(LottieError::UrlRejected(
                "URL contains forbidden control characters".into(),
            ));
        }

        let scheme = url
            .split_once(':')
            .map(|(s, _)| s)
            // Single-letter prefix is a Windows drive letter (e.g. `C:\art\a.lottie`), not a scheme.
            .filter(|s| {
                s.len() > 1
                    && s.starts_with(|c: char| c.is_ascii_alphabetic())
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            });

        let Some(scheme) = scheme else {
            return self.validate_schemeless(url);
        };

        if scheme.eq_ignore_ascii_case("file") {
            return self.validate_file_url(url);
        }
        if scheme.eq_ignore_ascii_case("https") {
            return self.validate_remote_url(url, scheme, "https");
        }
        if scheme.eq_ignore_ascii_case("http") {
            if !self.allow_http {
                return Err(LottieError::UrlRejected(
                    "cleartext http:// URLs are disallowed by LottieUrlPolicy".into(),
                ));
            }
            return self.validate_remote_url(url, scheme, "http");
        }

        Err(LottieError::UrlRejected(format!(
            "disallowed URL scheme `{scheme}`"
        )))
    }

    fn validate_schemeless(&self, url: &str) -> Result<LottieUrlTarget, LottieError> {
        if is_unc_or_device_path(url) {
            return Err(LottieError::UrlRejected(
                "protocol-relative, UNC network, and device paths are disallowed".into(),
            ));
        }
        if has_parent_traversal(url) {
            return Err(LottieError::UrlRejected(format!(
                "path traversal (`..`) is disallowed in URL: {url}"
            )));
        }

        let is_abs_local = is_absolute_local_path(url);
        if !is_abs_local {
            if !self.allow_relative {
                return Err(LottieError::UrlRejected(
                    "relative URLs are disallowed by LottieUrlPolicy".into(),
                ));
            }
            let first_seg = url.split(['/', '\\', '?', '#']).next().unwrap_or(url);
            if first_seg.contains(':') {
                return Err(LottieError::UrlRejected(
                    "ambiguous scheme-like prefix in relative URL".into(),
                ));
            }
        }

        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            if is_abs_local {
                return Err(LottieError::UrlRejected(
                    "local filesystem paths are unsupported on web".into(),
                ));
            }
            if url.contains('\\') || url.bytes().any(|b| b.is_ascii_whitespace()) {
                return Err(LottieError::UrlRejected(
                    "backslashes and whitespace are disallowed in relative URLs".into(),
                ));
            }
            Ok(LottieUrlTarget::RemoteUrl(url.to_owned()))
        }

        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if !self.allow_file {
                return Err(LottieError::UrlRejected(
                    "local file paths are disallowed by LottieUrlPolicy".into(),
                ));
            }
            let path = crate::from_url::file_path(url)
                .map_err(|e| LottieError::UrlRejected(e.0))?;
            let path_str = path.to_string_lossy();
            if is_unc_or_device_path(&path_str) {
                return Err(LottieError::UrlRejected(
                    "UNC network and device paths are disallowed".into(),
                ));
            }
            Ok(LottieUrlTarget::LocalFile(path))
        }
    }

    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
    fn validate_file_url(&self, url: &str) -> Result<LottieUrlTarget, LottieError> {
        if !self.allow_file {
            return Err(LottieError::UrlRejected(
                "file:// URLs are disallowed by LottieUrlPolicy".into(),
            ));
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Err(LottieError::UrlRejected(
                "file:// URLs are unsupported on web".into(),
            ))
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let path = crate::from_url::file_path(url)
                .map_err(|e| LottieError::UrlRejected(e.0))?;
            let path_str = path.to_string_lossy();
            if path_str.bytes().any(|b| b == 0)
                || has_parent_traversal(&path_str)
                || is_unc_or_device_path(&path_str)
            {
                return Err(LottieError::UrlRejected(format!(
                    "unsafe path in file:// URL: {url}"
                )));
            }
            Ok(LottieUrlTarget::LocalFile(path))
        }
    }

    fn validate_remote_url(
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
            canonical.push(':');
            canonical.push_str(&p.to_string());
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

/// Validated target returned by [`LottieUrlPolicy::validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LottieUrlTarget {
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    LocalFile(PathBuf),
    RemoteUrl(String),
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
            Self::Ipv4(v4) => out.push_str(&v4.to_string()),
            Self::Ipv6(v6) => {
                out.push('[');
                out.push_str(&v6.to_string());
                out.push(']');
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

fn normalize_allowed_host(raw: &str) -> Option<String> {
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

fn percent_decode_bytes(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hi = (bytes.next()? as char).to_digit(16)?;
        let lo = (bytes.next()? as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn has_parent_traversal(path: &str) -> bool {
    let base = path.split(['?', '#']).next().unwrap_or(path);
    if base.split(['/', '\\']).any(|seg| seg == "..") {
        return true;
    }
    if base.contains('%') {
        let Some(decoded) = percent_decode_bytes(base) else {
            return true;
        };
        if decoded.contains(&0) {
            return true;
        }
        if decoded.split(|&b| b == b'/' || b == b'\\').any(|seg| seg == b"..") {
            return true;
        }
    }
    false
}

fn is_absolute_local_path(url: &str) -> bool {
    if url.starts_with('/') || url.starts_with('\\') {
        return true;
    }
    let bytes = url.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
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
