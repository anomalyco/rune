//! URL scheme validation and SSRF/private-network guards for [`LottieCache`](super::LottieCache).
//!
//! Reuses [`crate::from_url::file_path`] for local paths and `file://` URLs on native targets,
//! and enforces strict scheme and private/loopback/metadata IP blocking before any browser fetch
//! or caller-supplied fetcher executes.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::str::FromStr;

use rune_core::LottieError;

/// Default maximum accepted Lottie URL byte length.
const DEFAULT_MAX_LOTTIE_URL_BYTES: usize = 4 * 1024;

/// Security policy controlling URL scheme admission, SSRF protection, and host allowlists for
/// [`LottieCache::url`](super::LottieCache::url) and
/// [`LottieCache::load_url_with_fetcher`](super::LottieCache::load_url_with_fetcher).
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
            .map(|h| h.as_ref().trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        self
    }

    /// Validates `url` against this policy and classifies it as either a local file path or a
    /// validated remote/relative URL.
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
            return self.validate_remote_url(url, scheme);
        }
        if scheme.eq_ignore_ascii_case("http") {
            if !self.allow_http {
                return Err(LottieError::UrlRejected(
                    "cleartext http:// URLs are disallowed by LottieUrlPolicy".into(),
                ));
            }
            return self.validate_remote_url(url, scheme);
        }

        Err(LottieError::UrlRejected(format!(
            "disallowed URL scheme `{scheme}`"
        )))
    }

    fn validate_schemeless(&self, url: &str) -> Result<LottieUrlTarget, LottieError> {
        if url.starts_with("//") {
            return Err(LottieError::UrlRejected(
                "protocol-relative URLs (`//host/...`) are disallowed".into(),
            ));
        }
        if has_parent_traversal(url) {
            return Err(LottieError::UrlRejected(format!(
                "path traversal (`..`) is disallowed in URL: {url}"
            )));
        }

        let is_abs_local = is_absolute_local_path(url);
        if !is_abs_local && !self.allow_relative {
            return Err(LottieError::UrlRejected(
                "relative URLs are disallowed by LottieUrlPolicy".into(),
            ));
        }

        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            if is_abs_local {
                return Err(LottieError::UrlRejected(
                    "local filesystem paths are unsupported on web".into(),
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
            if path_str.bytes().any(|b| b == 0) || has_parent_traversal(&path_str) {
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
        scheme: &str,
    ) -> Result<LottieUrlTarget, LottieError> {
        let rest = &url[scheme.len() + 1..];
        let Some(after_slashes) = rest.strip_prefix("//") else {
            return Err(LottieError::UrlRejected(format!(
                "remote URL missing `//` authority prefix: {url}"
            )));
        };
        let authority_end = after_slashes
            .find(['/', '?', '#'])
            .unwrap_or(after_slashes.len());
        let authority = &after_slashes[..authority_end];
        if authority.is_empty() {
            return Err(LottieError::UrlRejected("remote URL missing host".into()));
        }
        if authority.contains('@') {
            return Err(LottieError::UrlRejected(
                "embedded userinfo (`user:pass@`) is disallowed in URLs".into(),
            ));
        }
        if authority.contains('\\') || authority.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(LottieError::UrlRejected(
                "malformed characters in URL authority".into(),
            ));
        }

        let host_raw = parse_authority_host(authority)?;
        let host = host_raw.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return Err(LottieError::UrlRejected("remote URL host is empty".into()));
        }

        if !self.allowed_hosts.is_empty() && !self.allowed_hosts.iter().any(|h| h == &host) {
            return Err(LottieError::UrlRejected(format!(
                "host `{host}` is not in LottieUrlPolicy::allowed_hosts"
            )));
        }

        if !self.allow_private_hosts && is_private_or_ssrf_host(&host) {
            return Err(LottieError::UrlRejected(format!(
                "private, loopback, or metadata host `{host}` is blocked by SSRF policy"
            )));
        }

        Ok(LottieUrlTarget::RemoteUrl(url.to_owned()))
    }
}

/// Validated target returned by [`LottieUrlPolicy::validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LottieUrlTarget {
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    LocalFile(PathBuf),
    RemoteUrl(String),
}

fn has_parent_traversal(path: &str) -> bool {
    let base = path.split(['?', '#']).next().unwrap_or(path);
    base.split(['/', '\\']).any(|seg| seg == "..")
}

fn is_absolute_local_path(url: &str) -> bool {
    if url.starts_with('/') || url.starts_with('\\') {
        return true;
    }
    let bytes = url.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parse_authority_host(authority: &str) -> Result<&str, LottieError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(LottieError::UrlRejected(
                "unterminated IPv6 host literal".into(),
            ));
        };
        let ip_str = &rest[..end];
        let after = &rest[end + 1..];
        if let Some(port_str) = after.strip_prefix(':') {
            validate_port(port_str)?;
        } else if !after.is_empty() {
            return Err(LottieError::UrlRejected(
                "unexpected characters after IPv6 host literal".into(),
            ));
        }
        if Ipv6Addr::from_str(ip_str).is_err() {
            return Err(LottieError::UrlRejected(format!(
                "invalid IPv6 literal `{ip_str}`"
            )));
        }
        return Ok(ip_str);
    }

    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port {
        validate_port(p)?;
    }
    if host.is_empty() || host.contains(':') || host.contains('[') || host.contains(']') {
        return Err(LottieError::UrlRejected(format!(
            "invalid host `{host}`"
        )));
    }
    Ok(host)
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

fn is_private_or_ssrf_host(host: &str) -> bool {
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host == "metadata.google.internal"
    {
        return true;
    }
    // Reject non-standard integer / hex / octal single-label IPv4 bypasses (e.g. `2130706433`, `0x7f000001`).
    if looks_like_numeric_ipv4_shorthand(host) {
        return true;
    }
    if let Ok(ip) = IpAddr::from_str(host) {
        return is_private_ip(ip);
    }
    false
}

fn looks_like_numeric_ipv4_shorthand(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = host.strip_prefix("0x")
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
                    || p.strip_prefix("0x")
                        .is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit())))
        })
        && (parts.len() < 4
            || parts
                .iter()
                .any(|p| p.starts_with("0x") || (p.len() > 1 && p.starts_with('0'))))
    {
        return true;
    }
    false
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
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
    // NAT64 well-known prefix (`64:ff9b::/96`).
    if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        return is_private_v4(ipv4_from_u16_pair(segs[6], segs[7]));
    }
    // 6to4 prefix (`2002::/16`).
    if segs[0] == 0x2002 {
        return is_private_v4(ipv4_from_u16_pair(segs[1], segs[2]));
    }
    let s0 = segs[0];
    // Unique Local Addresses (fc00::/7), link-local (fe80::/10), site-local (fec0::/10),
    // Teredo tunneling (2001::/32), and documentation (2001:db8::/32).
    (s0 & 0xfe00) == 0xfc00
        || (s0 & 0xffc0) == 0xfe80
        || (s0 & 0xffc0) == 0xfec0
        || (s0 == 0x2001 && segs[1] == 0x0000)
        || (s0 == 0x2001 && segs[1] == 0x0db8)
}
