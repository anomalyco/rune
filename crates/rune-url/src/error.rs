//! Error types returned when parsing or mutating a URL.

use core::fmt;

/// Errors that can occur during URL parsing or mutation.
///
/// Matches the standard WHATWG / `url` error taxonomy so callers can migrate
/// directly to `rune-url`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ParseError {
    /// A URL that requires a host (such as `http://`) had an empty host.
    EmptyHost,
    /// A domain failed IDNA / UTS #46 processing, or contained non-ASCII without the `idna` feature.
    IdnaError,
    /// A port number was empty-with-garbage, non-numeric, or exceeded `65535`.
    InvalidPort,
    /// An IPv4 address host was malformed or had an out-of-range component.
    InvalidIpv4Address,
    /// An IPv6 address literal (`[...]`) was malformed or missing its closing bracket.
    InvalidIpv6Address,
    /// A domain or opaque host contained a forbidden host or domain code point.
    InvalidDomainCharacter,
    /// A relative URL was parsed without a base URL.
    RelativeUrlWithoutBase,
    /// A relative URL was resolved against a cannot-be-a-base URL (such as `mailto:`).
    RelativeUrlWithCannotBeABaseBase,
    /// Attempted to set a host on a cannot-be-a-base URL.
    SetHostOnCannotBeABaseUrl,
    /// The URL length exceeded the maximum representable byte offset (`u32::MAX`).
    Overflow,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EmptyHost => "empty host",
            Self::IdnaError => "invalid international domain name",
            Self::InvalidPort => "invalid port number",
            Self::InvalidIpv4Address => "invalid IPv4 address",
            Self::InvalidIpv6Address => "invalid IPv6 address",
            Self::InvalidDomainCharacter => "invalid domain character",
            Self::RelativeUrlWithoutBase => "relative URL without a base",
            Self::RelativeUrlWithCannotBeABaseBase => "relative URL with a cannot-be-a-base base",
            Self::SetHostOnCannotBeABaseUrl => "a cannot-be-a-base URL doesn't have a host to set",
            Self::Overflow => "URL cannot overflow u32::MAX",
        })
    }
}

impl core::error::Error for ParseError {}
