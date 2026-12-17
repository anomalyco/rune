//! URL parsing, canonicalization, scheme validation, and SSRF/private-network guards for
//! [`LottieCache`](super::LottieCache).
//!
//! Parses every URL once into canonical components, validates scheme, host allowlists, and
//! literal/well-known private/loopback/metadata/NAT64 addresses against the parsed form, and
//! hands the serialized canonical URL to the browser fetch pipeline or caller-supplied fetcher.
//! On native targets, local paths and `file://` URLs additionally reject Windows UNC network
//! shares and device paths.

mod remote;

use std::path::PathBuf;

use rune_vector::LottieError;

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
            .filter_map(|h| remote::normalize_allowed_host(h.as_ref()))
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
}

/// Validated target returned by [`LottieUrlPolicy::validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LottieUrlTarget {
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    LocalFile(PathBuf),
    RemoteUrl(String),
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
