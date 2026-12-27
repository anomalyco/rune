//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` implementation of the
//! WHATWG URL Standard, percent-encoding, and `application/x-www-form-urlencoded`.
//!
//! # Capabilities
//!
//! - **URL parsing & resolution ([`Url`]):** Explicit WHATWG state-machine parser covering
//!   special (`http`, `https`, `ws`, `wss`, `ftp`, `file`) and non-special schemes, authority
//!   credentials (`username` / `password`), port parsing with default-port stripping, hierarchical
//!   dot-segment normalization (`.`, `..`, and percent-encoded variants), opaque paths, query and
//!   fragment encoding, and relative [`Url::join`] resolution.
//! - **Host parsing ([`Host`]):** WHATWG / UTS #46 internationalized domain name processing
//!   (under the default `idna` feature, reusing `rune-unicode` with embedded Unicode 18.0.0
//!   `Unicode-3.0` tables; disable via `default-features = false` for an ASCII-only build) and
//!   ASCII domain lowercasing with forbidden host/domain code-point
//!   checks, WHATWG IPv4 parsing (1–4 decimal, octal, or hexadecimal parts with optional trailing
//!   dot), IPv6 `[...]` parsing with zero-run compression and embedded IPv4 tails (serialized per
//!   WHATWG in lowercase hex), and opaque hosts for non-special schemes.
//! - **Percent-encoding ([`percent`]):** `const` [`AsciiSet`] bitmasks (`CONTROLS`, `FRAGMENT`,
//!   `QUERY`, `SPECIAL_QUERY`, `PATH`, `PATH_SEGMENT`, `USERINFO`, `COMPONENT`,
//!   `APPLICATION_WWW_FORM_URLENCODED`, `NON_ALPHANUMERIC`, `UNRESERVED`), [`percent_encode`],
//!   [`utf8_percent_encode`], [`percent_encode_byte`], [`percent_decode`], and
//!   [`percent_decode_str`].
//! - **Form encoding ([`form`]):** `application/x-www-form-urlencoded` [`form::parse`],
//!   [`form::byte_serialize`], and [`form::Serializer`], plus [`Url::query_pairs`] and
//!   [`Url::query_pairs_mut`].
//! - **File paths (`std` feature):** [`Url::from_file_path`], [`Url::from_directory_path`], and
//!   [`Url::to_file_path`] plus explicit Unix and Windows (drive-letter and UNC) conversion
//!   helpers.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod error;
#[cfg(feature = "std")]
mod file_path;
pub mod form;
mod host;
#[cfg(feature = "idna")]
mod idna;
mod mutate;
mod parser;
pub mod percent;

pub use error::ParseError;
pub use host::Host;
pub use mutate::PathSegmentsMut;
pub use mutate::UrlQuery;
pub use percent::AsciiSet;
pub use percent::percent_decode;
pub use percent::percent_decode_str;
pub use percent::percent_encode;
pub use percent::percent_encode_byte;
pub use percent::utf8_percent_encode;

use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use core::borrow::Borrow;
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::str::{self, FromStr};
#[cfg(target_has_atomic = "ptr")]
use core::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
#[cfg(all(not(target_has_atomic = "ptr"), target_has_atomic = "32"))]
use core::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
#[cfg(feature = "std")]
use std::path::{Path, PathBuf};

use host::HostInternal;
use parser::builder::{ParsedPath, default_port, path_from_url};
use parser::parse_url;

/// An opaque origin returned for URLs without a tuple origin (such as `file:` or `data:`).
///
/// On targets with pointer-sized or 32-bit atomics, each newly created opaque origin receives a
/// distinct non-zero identifier. On targets lacking both pointer-sized and 32-bit atomics,
/// uniqueness cannot be generated without synchronization, so all opaque origins compare equal
/// (sentinel `0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpaqueOrigin(u64);

impl OpaqueOrigin {
    #[cfg(target_has_atomic = "ptr")]
    fn next() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(1);
        Self(COUNTER.fetch_add(1, AtomicOrdering::Relaxed) as u64)
    }

    #[cfg(all(not(target_has_atomic = "ptr"), target_has_atomic = "32"))]
    fn next() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(1);
        Self(u64::from(COUNTER.fetch_add(1, AtomicOrdering::Relaxed)))
    }

    #[cfg(not(any(target_has_atomic = "ptr", target_has_atomic = "32")))]
    fn next() -> Self {
        Self(0)
    }
}

/// The origin of a [`Url`] per the WHATWG URL Standard.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    /// An opaque origin, serialized as `"null"` (distinct per call on targets with pointer-sized
    /// or 32-bit atomics; see [`OpaqueOrigin`]).
    Opaque(OpaqueOrigin),
    /// A `(scheme, host, port)` tuple origin for `http`, `https`, `ws`, `wss`, and `ftp` URLs.
    Tuple(String, Host<String>, u16),
}

impl Origin {
    /// Creates a new unique opaque origin.
    #[must_use]
    pub fn new_opaque() -> Self {
        Self::Opaque(OpaqueOrigin::next())
    }

    /// Returns `true` if `self` is [`Origin::Tuple`].
    #[inline]
    #[must_use]
    pub const fn is_tuple(&self) -> bool {
        matches!(self, Self::Tuple(..))
    }

    /// Returns the ASCII serialization of this origin (`"null"` for opaque origins).
    #[must_use]
    pub fn ascii_serialization(&self) -> String {
        match self {
            Self::Opaque(_) => String::from("null"),
            Self::Tuple(scheme, host, port) => {
                let mut out = String::with_capacity(scheme.len() + 3 + 32);
                out.push_str(scheme);
                out.push_str("://");
                out.push_str(&host.to_string());
                if default_port(scheme) != Some(*port) {
                    out.push(':');
                    out.push_str(&port.to_string());
                }
                out
            }
        }
    }
}

/// Configurable URL parser options returned by [`Url::options`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ParseOptions<'a> {
    base_url: Option<&'a Url>,
}

impl<'a> ParseOptions<'a> {
    /// Sets the base URL used to resolve relative URLs.
    #[inline]
    #[must_use]
    pub const fn base_url(mut self, base_url: Option<&'a Url>) -> Self {
        self.base_url = base_url;
        self
    }

    /// Parses `input` using these options.
    pub fn parse(self, input: &str) -> Result<Url, ParseError> {
        parse_url(input, self.base_url)
    }
}

/// A parsed, normalized WHATWG URL backed by a single flat UTF-8 `String`.
#[derive(Clone)]
pub struct Url {
    pub(crate) serialization: String,
    pub(crate) scheme_end: u32,
    pub(crate) username_end: u32,
    pub(crate) host_start: u32,
    pub(crate) host_end: u32,
    pub(crate) host: HostInternal,
    pub(crate) port: Option<u16>,
    pub(crate) path_start: u32,
    pub(crate) query_start: Option<u32>,
    pub(crate) fragment_start: Option<u32>,
    pub(crate) has_opaque_path: bool,
}

impl Url {
    /// Parses an absolute URL string.
    #[inline]
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        parse_url(input, None)
    }

    /// Parses an absolute URL and appends `application/x-www-form-urlencoded` query parameters.
    pub fn parse_with_params<I, K, V>(input: &str, iter: I) -> Result<Self, ParseError>
    where
        I: IntoIterator,
        I::Item: Borrow<(K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let mut url = Self::parse(input)?;
        let mut pairs = iter.into_iter().peekable();
        if pairs.peek().is_some() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
        Ok(url)
    }

    /// Returns default [`ParseOptions`] for configuring parsing with an optional base URL.
    #[inline]
    #[must_use]
    pub const fn options<'a>() -> ParseOptions<'a> {
        ParseOptions { base_url: None }
    }

    /// Parses `input` using `self` as the base URL.
    #[inline]
    pub fn join(&self, input: &str) -> Result<Self, ParseError> {
        parse_url(input, Some(self))
    }

    /// Returns the default port for a known special scheme, or `None`.
    #[inline]
    #[must_use]
    pub fn default_port_for_scheme(scheme: &str) -> Option<u16> {
        default_port(scheme)
    }

    /// Converts an absolute platform-native filesystem path into a `file://` URL.
    #[cfg(feature = "std")]
    pub fn from_file_path<P: AsRef<Path>>(path: P) -> Result<Self, ()> {
        file_path::from_file_path(path.as_ref())
    }

    /// Converts an absolute platform-native directory path into a `file://` URL ending with `/`.
    #[cfg(feature = "std")]
    pub fn from_directory_path<P: AsRef<Path>>(path: P) -> Result<Self, ()> {
        file_path::from_directory_path(path.as_ref())
    }

    /// Converts this `file://` URL into a platform-native filesystem path.
    #[cfg(feature = "std")]
    pub fn to_file_path(&self) -> Result<PathBuf, ()> {
        file_path::to_file_path(self)
    }

    /// Converts an absolute Unix path (`/...`) into a `file:///` URL on any platform.
    #[cfg(feature = "std")]
    pub fn from_unix_file_path(path: &str) -> Result<Self, ()> {
        file_path::from_unix_bytes(path.as_bytes())
    }

    /// Converts a local `file://` URL into a UTF-8 Unix path (`/...`) on any platform.
    #[cfg(feature = "std")]
    pub fn to_unix_file_path(&self) -> Result<String, ()> {
        file_path::to_unix_string(self)
    }

    /// Converts an absolute Windows path (drive letter or UNC) into a `file://` URL on any platform.
    #[cfg(feature = "std")]
    pub fn from_windows_file_path(path: &str) -> Result<Self, ()> {
        file_path::from_windows_str(path)
    }

    /// Converts a `file://` URL into a Windows drive-letter or UNC path on any platform.
    #[cfg(feature = "std")]
    pub fn to_windows_file_path(&self) -> Result<String, ()> {
        file_path::to_windows_string(self)
    }

    /// Returns the full serialized URL string.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.serialization
    }

    /// Returns the full serialized URL as UTF-8 bytes.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.serialization.as_bytes()
    }

    /// Consumes `self` and returns the underlying serialized `String`.
    #[inline]
    #[must_use]
    pub fn into_string(self) -> String {
        self.serialization
    }

    /// Returns the lowercase URL scheme (without the trailing `:`).
    #[inline]
    #[must_use]
    pub fn scheme(&self) -> &str {
        &self.serialization[..self.scheme_end as usize]
    }

    /// Returns `true` if this URL has an opaque path and cannot serve as a base for relative URLs.
    #[inline]
    #[must_use]
    pub const fn cannot_be_a_base(&self) -> bool {
        self.has_opaque_path
    }

    /// Returns `true` if this URL includes an authority (`//...`).
    #[inline]
    #[must_use]
    pub const fn has_authority(&self) -> bool {
        self.host_start > self.scheme_end + 1
    }

    /// Returns `true` if this URL has a non-empty host.
    #[inline]
    #[must_use]
    pub const fn has_host(&self) -> bool {
        !matches!(self.host, HostInternal::None)
    }

    /// Returns the percent-encoded username, or `""` if none is set.
    #[inline]
    #[must_use]
    pub fn username(&self) -> &str {
        if self.has_authority() && self.username_end > self.scheme_end + 3 {
            &self.serialization[self.scheme_end as usize + 3..self.username_end as usize]
        } else {
            ""
        }
    }

    /// Returns the percent-encoded password, or `None` if absent or empty.
    #[inline]
    #[must_use]
    pub fn password(&self) -> Option<&str> {
        if self.has_authority() && self.host_start > self.username_end + 1 {
            Some(&self.serialization[self.username_end as usize + 1..self.host_start as usize - 1])
        } else {
            None
        }
    }

    /// Returns the authority slice (`[userinfo@]host[:port]`), or `""` if none is present.
    #[inline]
    #[must_use]
    pub fn authority(&self) -> &str {
        if self.has_authority() {
            &self.serialization[self.scheme_end as usize + 3..self.path_start as usize]
        } else {
            ""
        }
    }

    /// Returns the serialized host string (including `[...]` for IPv6), or `None` if absent.
    #[inline]
    #[must_use]
    pub fn host_str(&self) -> Option<&str> {
        if self.has_host() {
            Some(&self.serialization[self.host_start as usize..self.host_end as usize])
        } else {
            None
        }
    }

    /// Returns the parsed host, or `None` if absent.
    #[inline]
    #[must_use]
    pub fn host(&self) -> Option<Host<&str>> {
        match self.host {
            HostInternal::None => None,
            HostInternal::Domain => Some(Host::Domain(
                &self.serialization[self.host_start as usize..self.host_end as usize],
            )),
            HostInternal::Ipv4(addr) => Some(Host::Ipv4(addr)),
            HostInternal::Ipv6(addr) => Some(Host::Ipv6(addr)),
        }
    }

    /// Returns the domain string if the host is a domain or opaque host (not an IP literal).
    #[inline]
    #[must_use]
    pub fn domain(&self) -> Option<&str> {
        match self.host {
            HostInternal::Domain => {
                Some(&self.serialization[self.host_start as usize..self.host_end as usize])
            }
            _ => None,
        }
    }

    /// Returns the explicitly serialized port, or `None` when omitted or equal to the default port.
    #[inline]
    #[must_use]
    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    /// Returns the explicit port, or the scheme's known default port if available.
    #[inline]
    #[must_use]
    pub fn port_or_known_default(&self) -> Option<u16> {
        self.port.or_else(|| default_port(self.scheme()))
    }

    /// Returns the path component (without query or fragment).
    #[inline]
    #[must_use]
    pub fn path(&self) -> &str {
        let end = self
            .query_start
            .or(self.fragment_start)
            .map_or(self.serialization.len(), |i| i as usize);
        &self.serialization[self.path_start as usize..end]
    }

    /// Returns the first slash-delimited path segment if this URL has a hierarchical path.
    pub(crate) fn first_path_segment(&self) -> Option<&str> {
        if self.has_opaque_path {
            return None;
        }
        let path = self.path().strip_prefix('/')?;
        Some(path.split('/').next().unwrap_or(""))
    }

    /// Returns an iterator over `/`-delimited path segments, or `None` for cannot-be-a-base URLs
    /// and empty paths.
    #[inline]
    #[must_use]
    pub fn path_segments(&self) -> Option<str::Split<'_, char>> {
        if self.has_opaque_path {
            return None;
        }
        self.path().strip_prefix('/').map(|p| p.split('/'))
    }

    /// Returns a mutable handle for editing path segments, or `Err(())` for cannot-be-a-base URLs.
    pub fn path_segments_mut(&mut self) -> Result<PathSegmentsMut<'_>, ()> {
        if self.has_opaque_path {
            return Err(());
        }
        let had_leading_slash = self.path().starts_with('/');
        let mut segments = match path_from_url(self) {
            ParsedPath::List(list) => list,
            ParsedPath::Opaque(_) => return Err(()),
        };
        if segments.len() == 1 && segments[0].is_empty() {
            segments.clear();
        }
        Ok(PathSegmentsMut {
            url: self,
            segments,
            had_leading_slash,
            dirty: false,
        })
    }

    /// Returns the query string (without the leading `?`), or `None` if absent.
    #[inline]
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        let start = self.query_start? as usize + 1;
        let end = self
            .fragment_start
            .map_or(self.serialization.len(), |i| i as usize);
        Some(&self.serialization[start..end])
    }

    /// Parses the query string as `application/x-www-form-urlencoded` `(name, value)` pairs.
    #[inline]
    #[must_use]
    pub fn query_pairs(&self) -> form::Parse<'_> {
        form::parse(self.query().unwrap_or("").as_bytes())
    }

    /// Returns a [`form::Serializer`] that mutates this URL's query string in place.
    #[must_use]
    pub fn query_pairs_mut(&mut self) -> form::Serializer<UrlQuery<'_>> {
        let buffer = self.query().unwrap_or("").to_owned();
        form::Serializer::new(UrlQuery {
            url: Some(self),
            buffer,
        })
    }

    /// Returns the fragment identifier (without the leading `#`), or `None` if absent.
    #[inline]
    #[must_use]
    pub fn fragment(&self) -> Option<&str> {
        let start = self.fragment_start? as usize + 1;
        Some(&self.serialization[start..])
    }

    /// Computes this URL's WHATWG [`Origin`].
    #[must_use]
    pub fn origin(&self) -> Origin {
        let scheme = self.scheme();
        if matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp")
            && let (Some(host), Some(port)) = (self.host(), self.port_or_known_default())
        {
            return Origin::Tuple(scheme.to_owned(), host.to_owned(), port);
        }
        Origin::new_opaque()
    }
}

impl fmt::Display for Url {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialization)
    }
}

impl fmt::Debug for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Url")
            .field("scheme", &self.scheme())
            .field("cannot_be_a_base", &self.has_opaque_path)
            .field("username", &self.username())
            .field("password", &self.password())
            .field("host", &self.host())
            .field("port", &self.port)
            .field("path", &self.path())
            .field("query", &self.query())
            .field("fragment", &self.fragment())
            .finish()
    }
}

impl PartialEq for Url {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.serialization == other.serialization
    }
}

impl Eq for Url {}

impl PartialOrd for Url {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Url {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.serialization.cmp(&other.serialization)
    }
}

impl Hash for Url {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.serialization.hash(state);
    }
}

impl AsRef<str> for Url {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.serialization
    }
}

impl FromStr for Url {
    type Err = ParseError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, ParseError> {
        Self::parse(s)
    }
}

impl TryFrom<&str> for Url {
    type Error = ParseError;

    #[inline]
    fn try_from(value: &str) -> Result<Self, ParseError> {
        Self::parse(value)
    }
}

impl From<Url> for String {
    #[inline]
    fn from(url: Url) -> Self {
        url.serialization
    }
}
