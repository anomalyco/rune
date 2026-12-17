//! Strict HTTP/HTTPS URL parser and authority formatter.

use std::fmt;
use std::net::Ipv6Addr;

use crate::error::{Error, Result};

/// Supported URL scheme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    /// Returns the default TCP port for this scheme (`80` or `443`).
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    /// Returns the lowercase ASCII scheme name (`"http"` or `"https"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// Parsed HTTP or HTTPS request URL (with `#fragment` stripped).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    scheme: Scheme,
    host: String,
    port: u16,
    is_ipv6: bool,
    path_and_query: String,
}

impl Url {
    /// Parses an absolute `http://` or `https://` URL.
    ///
    /// Rejects control characters, whitespace, non-ASCII bytes, backslashes in the authority,
    /// embedded `userinfo@` credentials (per RFC 9110 section 4.2.4), unbracketed IPv6 literals,
    /// and port `0`.
    pub fn parse(raw: &str) -> Result<Self> {
        if raw.is_empty() {
            return Err(Error::InvalidUrl("URL must not be empty".to_owned()));
        }
        if raw.bytes().any(|b| b <= 0x20 || b >= 0x7F) {
            return Err(Error::InvalidUrl(
                "URL contains disallowed whitespace, control, or non-ASCII byte".to_owned(),
            ));
        }

        let (scheme_raw, rest) = raw.split_once("://").ok_or_else(|| {
            Error::InvalidUrl("URL must include http:// or https:// scheme".to_owned())
        })?;
        let scheme = if scheme_raw.eq_ignore_ascii_case("http") {
            Scheme::Http
        } else if scheme_raw.eq_ignore_ascii_case("https") {
            Scheme::Https
        } else {
            return Err(Error::InvalidUrl(format!(
                "unsupported URL scheme: {scheme_raw}"
            )));
        };

        let without_frag = rest.split_once('#').map_or(rest, |(before, _)| before);
        let (authority, path_and_query) = match without_frag.find(['/', '?']) {
            Some(idx) if without_frag.as_bytes()[idx] == b'/' => {
                (&without_frag[..idx], without_frag[idx..].to_owned())
            }
            Some(idx) => (&without_frag[..idx], format!("/{}", &without_frag[idx..])),
            None => (without_frag, "/".to_owned()),
        };

        if authority.contains('\\') {
            return Err(Error::InvalidUrl(
                "URL authority must not contain backslash".to_owned(),
            ));
        }
        if authority.contains('@') {
            return Err(Error::InvalidUrl(
                "userinfo in request URL is not supported".to_owned(),
            ));
        }

        let (host, port, is_ipv6) = parse_host_port(authority, scheme.default_port())?;
        Ok(Self {
            scheme,
            host,
            port,
            is_ipv6,
            path_and_query,
        })
    }

    /// Returns the URL scheme.
    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// Returns the lowercase bare host without IPv6 brackets (for example `example.com` or `::1`).
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the effective TCP port (explicit or scheme default).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns `true` when the host is an IPv6 address literal.
    pub fn is_ipv6(&self) -> bool {
        self.is_ipv6
    }

    /// Returns the origin-form request target (always starting with `/`, including `?query`).
    pub fn path_and_query(&self) -> &str {
        &self.path_and_query
    }

    /// Formats the RFC 9110 `Host` header value, bracketing IPv6 literals and omitting default
    /// ports (`80` for HTTP, `443` for HTTPS).
    pub fn host_header(&self) -> String {
        let include_port = self.port != self.scheme.default_port();
        match (self.is_ipv6, include_port) {
            (true, true) => format!("[{}]:{}", self.host, self.port),
            (true, false) => format!("[{}]", self.host),
            (false, true) => format!("{}:{}", self.host, self.port),
            (false, false) => self.host.clone(),
        }
    }

    /// Formats the RFC 9110 authority-form `host:port` target for HTTP `CONNECT`.
    pub fn authority_with_port(&self) -> String {
        if self.is_ipv6 {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Formats the absolute-form request target (`scheme://host[:port]/path?query`) used when
    /// forwarding plain HTTP requests through an HTTP proxy.
    pub fn absolute_form(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.path_and_query
        )
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.path_and_query
        )
    }
}

/// Parses `host[:port]` (or `[ipv6][:port]`) into `(lowercase_bare_host, port, is_ipv6)`.
pub(crate) fn parse_host_port(hostport: &str, default_port: u16) -> Result<(String, u16, bool)> {
    if hostport.is_empty() {
        return Err(Error::InvalidUrl("URL host must not be empty".to_owned()));
    }

    if let Some(after_open) = hostport.strip_prefix('[') {
        let (addr_str, rest) = after_open
            .split_once(']')
            .ok_or_else(|| Error::InvalidUrl("unclosed IPv6 literal in URL".to_owned()))?;
        if addr_str.parse::<Ipv6Addr>().is_err() {
            return Err(Error::InvalidUrl(format!(
                "invalid IPv6 literal: [{addr_str}]"
            )));
        }
        let port = if rest.is_empty() {
            default_port
        } else if let Some(port_str) = rest.strip_prefix(':') {
            parse_port(port_str, default_port)?
        } else {
            return Err(Error::InvalidUrl(
                "unexpected characters after IPv6 literal in URL".to_owned(),
            ));
        };
        return Ok((addr_str.to_ascii_lowercase(), port, true));
    }

    let (host_str, port) = if let Some((h, p)) = hostport.rsplit_once(':') {
        if h.contains(':') {
            return Err(Error::InvalidUrl(
                "IPv6 literal in URL must be enclosed in brackets".to_owned(),
            ));
        }
        (h, parse_port(p, default_port)?)
    } else {
        (hostport, default_port)
    };

    if host_str.is_empty() {
        return Err(Error::InvalidUrl("URL host must not be empty".to_owned()));
    }
    if !host_str
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    {
        return Err(Error::InvalidUrl(format!(
            "URL host contains disallowed character: {host_str}"
        )));
    }
    Ok((host_str.to_ascii_lowercase(), port, false))
}

fn parse_port(port_str: &str, default_port: u16) -> Result<u16> {
    if port_str.is_empty() {
        return Ok(default_port);
    }
    if !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::InvalidUrl(format!("invalid port: {port_str}")));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| Error::InvalidUrl(format!("port out of range: {port_str}")))?;
    if port == 0 {
        return Err(Error::InvalidUrl("port 0 is not valid".to_owned()));
    }
    Ok(port)
}
