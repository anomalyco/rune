//! WHATWG host parsing and serialization (domains, IPv4, IPv6, and opaque hosts).

use alloc::borrow::ToOwned;
use alloc::string::String;
use core::fmt;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::str;

use crate::error::ParseError;
use crate::percent::{CONTROLS, append_percent_encoded, from_hex_digit, percent_decode_str};

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Parsed URL host component.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host<S = String> {
    /// A DNS domain (lowercased ASCII) or opaque host (percent-encoded for non-special schemes).
    Domain(S),
    /// An IPv4 address host.
    Ipv4(Ipv4Addr),
    /// An IPv6 address host.
    Ipv6(Ipv6Addr),
}

impl<S: AsRef<str>> Host<S> {
    /// Converts a borrowed `Host<&str>` into an owned `Host<String>`.
    #[must_use]
    pub fn to_owned(&self) -> Host<String> {
        match self {
            Self::Domain(s) => Host::Domain(s.as_ref().to_owned()),
            Self::Ipv4(addr) => Host::Ipv4(*addr),
            Self::Ipv6(addr) => Host::Ipv6(*addr),
        }
    }
}

impl Host<String> {
    /// Parses a host using WHATWG domain/IPv4/IPv6 rules (as for special schemes).
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        parse_host(input, false)
    }

    /// Parses an opaque host (as for non-special schemes; bracketed literals still parse as IPv6).
    pub fn parse_opaque(input: &str) -> Result<Self, ParseError> {
        parse_host(input, true)
    }
}

impl<S: AsRef<str>> fmt::Display for Host<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Domain(s) => f.write_str(s.as_ref()),
            Self::Ipv4(addr) => fmt::Display::fmt(addr, f),
            Self::Ipv6(addr) => {
                f.write_str("[")?;
                write_ipv6(*addr, f)?;
                f.write_str("]")
            }
        }
    }
}

/// Compact internal host representation stored inside [`crate::Url`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostInternal {
    None,
    Domain,
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
}

/// Returns `true` if `byte` is a WHATWG forbidden host code point.
#[inline]
pub(crate) const fn is_forbidden_host_byte(byte: u8) -> bool {
    matches!(
        byte,
        0x00 | b'\t'
            | b'\n'
            | b'\r'
            | b' '
            | b'#'
            | b'/'
            | b':'
            | b'<'
            | b'>'
            | b'?'
            | b'@'
            | b'['
            | b'\\'
            | b']'
            | b'^'
            | b'|'
    )
}

/// Returns `true` if `byte` is a WHATWG forbidden domain code point.
#[inline]
pub(crate) const fn is_forbidden_domain_byte(byte: u8) -> bool {
    byte <= 0x1F || byte == b'%' || byte == 0x7F || is_forbidden_host_byte(byte)
}

/// Parses a WHATWG host string; when `is_opaque` is `true`, non-bracketed hosts are parsed as
/// opaque hosts (non-special schemes).
pub(crate) fn parse_host(input: &str, is_opaque: bool) -> Result<Host<String>, ParseError> {
    if let Some(rest) = input.strip_prefix('[') {
        let Some(inner) = rest.strip_suffix(']') else {
            return Err(ParseError::InvalidIpv6Address);
        };
        return parse_ipv6(inner).map(Host::Ipv6);
    }
    if is_opaque {
        return parse_opaque_host(input).map(Host::Domain);
    }
    let mut host_str = String::new();
    match parse_special_host_into(input, &mut host_str)? {
        HostInternal::None | HostInternal::Domain => Ok(Host::Domain(host_str)),
        HostInternal::Ipv4(addr) => Ok(Host::Ipv4(addr)),
        HostInternal::Ipv6(addr) => Ok(Host::Ipv6(addr)),
    }
}

/// Parses a WHATWG host directly into `host_str`, replacing its contents, and returns the matching
/// [`HostInternal`]. When `is_opaque` is `true`, non-bracketed hosts are parsed as opaque hosts
/// (non-special schemes). Leaves `host_str` unchanged on error.
pub(crate) fn parse_host_into(
    input: &str,
    is_opaque: bool,
    host_str: &mut String,
) -> Result<HostInternal, ParseError> {
    if let Some(rest) = input.strip_prefix('[') {
        let inner = rest
            .strip_suffix(']')
            .ok_or(ParseError::InvalidIpv6Address)?;
        let addr = parse_ipv6(inner)?;
        host_str.clear();
        write_ipv6_into(addr, host_str);
        return Ok(HostInternal::Ipv6(addr));
    }
    if is_opaque {
        if input.bytes().any(is_forbidden_host_byte) {
            return Err(ParseError::InvalidDomainCharacter);
        }
        host_str.clear();
        if input.is_empty() {
            return Ok(HostInternal::None);
        }
        append_percent_encoded(host_str, input.as_bytes(), CONTROLS);
        return Ok(HostInternal::Domain);
    }
    parse_special_host_into(input, host_str)
}

fn parse_special_host_into(
    input: &str,
    host_str: &mut String,
) -> Result<HostInternal, ParseError> {
    if input.is_empty() {
        return Err(ParseError::EmptyHost);
    }
    let mut has_upper = false;
    let mut has_forbidden = false;
    let mut has_hyphen = false;
    let mut needs_decode = false;
    for &b in input.as_bytes() {
        if b == b'%' || !b.is_ascii() {
            needs_decode = true;
            break;
        }
        has_upper |= b.is_ascii_uppercase();
        has_forbidden |= is_forbidden_domain_byte(b);
        has_hyphen |= b == b'-';
    }
    if !needs_decode {
        if has_forbidden {
            return Err(ParseError::InvalidDomainCharacter);
        }
        #[cfg(feature = "idna")]
        if has_hyphen && crate::idna::has_ace_prefix(input.as_bytes()) {
            let ascii = crate::idna::domain_to_ascii(input, false)?;
            return finish_ascii_host_into(&ascii, false, host_str);
        }
        let _ = has_hyphen;
        return finish_ascii_host_into(input, has_upper, host_str);
    }
    let decoded = percent_decode_str(input)
        .decode_utf8()
        .map_err(|_| ParseError::InvalidDomainCharacter)?;
    if decoded.is_ascii() {
        if decoded.bytes().any(is_forbidden_domain_byte) {
            return Err(ParseError::InvalidDomainCharacter);
        }
        #[cfg(feature = "idna")]
        if crate::idna::has_ace_prefix(decoded.as_bytes()) {
            let ascii = crate::idna::domain_to_ascii(&decoded, false)?;
            return finish_ascii_host_into(&ascii, false, host_str);
        }
        return finish_ascii_host_into(&decoded, true, host_str);
    }
    #[cfg(feature = "idna")]
    {
        let ascii = crate::idna::domain_to_ascii(&decoded, false)?;
        finish_ascii_host_into(&ascii, false, host_str)
    }
    #[cfg(not(feature = "idna"))]
    {
        Err(ParseError::IdnaError)
    }
}

fn finish_ascii_host_into(
    ascii: &str,
    may_have_upper: bool,
    host_str: &mut String,
) -> Result<HostInternal, ParseError> {
    if ends_in_a_number(ascii) {
        let addr = parse_ipv4(ascii)?;
        host_str.clear();
        write_ipv4_into(addr, host_str);
        return Ok(HostInternal::Ipv4(addr));
    }
    host_str.clear();
    if may_have_upper {
        host_str.reserve(ascii.len());
        for b in ascii.bytes() {
            host_str.push(b.to_ascii_lowercase() as char);
        }
    } else {
        host_str.push_str(ascii);
    }
    Ok(HostInternal::Domain)
}

/// Parses a WHATWG opaque host, rejecting forbidden host bytes and percent-encoding C0/non-ASCII.
pub(crate) fn parse_opaque_host(input: &str) -> Result<String, ParseError> {
    if input.bytes().any(is_forbidden_host_byte) {
        return Err(ParseError::InvalidDomainCharacter);
    }
    let mut out = String::with_capacity(input.len());
    append_percent_encoded(&mut out, input.as_bytes(), CONTROLS);
    Ok(out)
}

/// Parses a single WHATWG IPv4 number (decimal, `0x`/`0X` hex, or leading-`0` octal).
///
/// Saturates above `u32::MAX` to `u64::MAX` so [`ends_in_a_number`] still classifies oversized
/// hex/octal suffixes as numeric while [`parse_ipv4`] rejects them.
fn parse_ipv4_number(input: &str) -> Result<u64, ()> {
    if input.is_empty() {
        return Err(());
    }
    let (radix, digits) = if let Some(rest) = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
    {
        (16u64, rest)
    } else if let Some(rest) = input.strip_prefix('0') {
        if rest.is_empty() {
            return Ok(0);
        }
        (8u64, rest)
    } else {
        (10u64, input)
    };
    if digits.is_empty() {
        return Ok(0);
    }
    let mut value = 0u64;
    let mut overflow = false;
    for byte in digits.bytes() {
        let Some(digit) = from_hex_digit(byte) else {
            return Err(());
        };
        if u64::from(digit) >= radix {
            return Err(());
        }
        if !overflow {
            value = value * radix + u64::from(digit);
            if value > u64::from(u32::MAX) {
                overflow = true;
            }
        }
    }
    Ok(if overflow { u64::MAX } else { value })
}

/// Returns `true` if `input` ends in a number per the WHATWG URL Standard.
fn ends_in_a_number(input: &str) -> bool {
    let mut trimmed = input;
    if let Some(before_dot) = input.strip_suffix('.') {
        if before_dot.is_empty() {
            return false;
        }
        trimmed = before_dot;
    }
    let last = match trimmed.rsplit_once('.') {
        Some((_, tail)) => tail,
        None => trimmed,
    };
    if last.is_empty() {
        return false;
    }
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    parse_ipv4_number(last).is_ok()
}

/// Parses a WHATWG IPv4 address (1–4 dot-separated decimal/octal/hex parts, optional trailing `.`).
pub(crate) fn parse_ipv4(input: &str) -> Result<Ipv4Addr, ParseError> {
    let trimmed = if let Some(before_dot) = input.strip_suffix('.') {
        if before_dot.is_empty() {
            return Err(ParseError::InvalidIpv4Address);
        }
        before_dot
    } else {
        input
    };
    let mut numbers = [0u64; 4];
    let mut count = 0usize;
    for part in trimmed.split('.') {
        if count == 4 {
            return Err(ParseError::InvalidIpv4Address);
        }
        numbers[count] = parse_ipv4_number(part).map_err(|()| ParseError::InvalidIpv4Address)?;
        count += 1;
    }
    if count == 0 {
        return Err(ParseError::InvalidIpv4Address);
    }
    for &n in &numbers[..count - 1] {
        if n > 255 {
            return Err(ParseError::InvalidIpv4Address);
        }
    }
    let last = numbers[count - 1];
    let limit = 1u64 << (8 * (5 - count));
    if last >= limit {
        return Err(ParseError::InvalidIpv4Address);
    }
    let mut ipv4 = last;
    for (i, &n) in numbers[..count - 1].iter().enumerate() {
        ipv4 += n << (8 * (3 - i));
    }
    Ok(Ipv4Addr::from(ipv4 as u32))
}

/// Parses a WHATWG IPv6 address (without surrounding `[` and `]`).
pub(crate) fn parse_ipv6(input: &str) -> Result<Ipv6Addr, ParseError> {
    let mut address = [0u16; 8];
    let mut piece_index = 0usize;
    let mut compress: Option<usize> = None;
    let bytes = input.as_bytes();
    let mut pointer = 0usize;

    if bytes.first() == Some(&b':') {
        if bytes.get(1) != Some(&b':') {
            return Err(ParseError::InvalidIpv6Address);
        }
        pointer = 2;
        piece_index = 1;
        compress = Some(1);
    }

    while pointer < bytes.len() {
        if piece_index == 8 {
            return Err(ParseError::InvalidIpv6Address);
        }
        if bytes[pointer] == b':' {
            if compress.is_some() {
                return Err(ParseError::InvalidIpv6Address);
            }
            pointer += 1;
            piece_index += 1;
            compress = Some(piece_index);
            continue;
        }
        let mut value = 0u16;
        let mut length = 0usize;
        while length < 4 && pointer < bytes.len() {
            let Some(digit) = from_hex_digit(bytes[pointer]) else {
                break;
            };
            value = value * 16 + u16::from(digit);
            pointer += 1;
            length += 1;
        }
        if bytes.get(pointer) == Some(&b'.') {
            if length == 0 || piece_index > 6 {
                return Err(ParseError::InvalidIpv6Address);
            }
            pointer -= length;
            parse_ipv6_embedded_ipv4(bytes, pointer, &mut address, &mut piece_index)?;
            break;
        } else if bytes.get(pointer) == Some(&b':') {
            pointer += 1;
            if pointer == bytes.len() {
                return Err(ParseError::InvalidIpv6Address);
            }
        } else if pointer < bytes.len() {
            return Err(ParseError::InvalidIpv6Address);
        }
        address[piece_index] = value;
        piece_index += 1;
    }

    if let Some(compress_idx) = compress {
        let mut swaps = piece_index - compress_idx;
        let mut dst = 7usize;
        while dst != 0 && swaps > 0 {
            address.swap(dst, compress_idx + swaps - 1);
            dst -= 1;
            swaps -= 1;
        }
    } else if piece_index != 8 {
        return Err(ParseError::InvalidIpv6Address);
    }

    Ok(Ipv6Addr::from(address))
}

fn parse_ipv6_embedded_ipv4(
    bytes: &[u8],
    mut pointer: usize,
    address: &mut [u16; 8],
    piece_index: &mut usize,
) -> Result<(), ParseError> {
    let mut numbers_seen = 0usize;
    while pointer < bytes.len() {
        let mut ipv4_piece: Option<u32> = None;
        if numbers_seen > 0 {
            if bytes[pointer] == b'.' && numbers_seen < 4 {
                pointer += 1;
            } else {
                return Err(ParseError::InvalidIpv6Address);
            }
        }
        if pointer >= bytes.len() || !bytes[pointer].is_ascii_digit() {
            return Err(ParseError::InvalidIpv6Address);
        }
        while pointer < bytes.len() && bytes[pointer].is_ascii_digit() {
            let number = u32::from(bytes[pointer] - b'0');
            ipv4_piece = match ipv4_piece {
                None => Some(number),
                Some(0) => return Err(ParseError::InvalidIpv6Address),
                Some(prev) => Some(prev * 10 + number),
            };
            if ipv4_piece.unwrap_or(0) > 255 {
                return Err(ParseError::InvalidIpv6Address);
            }
            pointer += 1;
        }
        address[*piece_index] = address[*piece_index] * 256 + ipv4_piece.unwrap_or(0) as u16;
        numbers_seen += 1;
        if numbers_seen == 2 || numbers_seen == 4 {
            *piece_index += 1;
        }
    }
    if numbers_seen != 4 {
        return Err(ParseError::InvalidIpv6Address);
    }
    Ok(())
}

fn format_ipv4_bytes(addr: Ipv4Addr, buf: &mut [u8; 15]) -> usize {
    let mut pos = 0usize;
    for (i, octet) in addr.octets().into_iter().enumerate() {
        if i != 0 {
            buf[pos] = b'.';
            pos += 1;
        }
        if octet >= 100 {
            buf[pos] = b'0' + octet / 100;
            buf[pos + 1] = b'0' + (octet / 10) % 10;
            buf[pos + 2] = b'0' + octet % 10;
            pos += 3;
        } else if octet >= 10 {
            buf[pos] = b'0' + octet / 10;
            buf[pos + 1] = b'0' + octet % 10;
            pos += 2;
        } else {
            buf[pos] = b'0' + octet;
            pos += 1;
        }
    }
    pos
}

fn format_ipv6_bytes(addr: Ipv6Addr, buf: &mut [u8; 39]) -> usize {
    let segs = addr.segments();
    let mut best_start = 0usize;
    let mut best_len = 0usize;
    let mut cur_start = 0usize;
    let mut cur_len = 0usize;
    for (i, seg) in segs.into_iter().enumerate() {
        if seg == 0 {
            if cur_len == 0 {
                cur_start = i;
            }
            cur_len += 1;
            if cur_len > best_len {
                best_start = cur_start;
                best_len = cur_len;
            }
        } else {
            cur_len = 0;
        }
    }
    let compress = (best_len > 1).then_some(best_start);
    let mut ignore_zero = false;
    let mut pos = 0usize;
    for (i, seg) in segs.into_iter().enumerate() {
        if ignore_zero && seg == 0 {
            continue;
        }
        ignore_zero = false;
        if compress == Some(i) {
            buf[pos] = b':';
            pos += 1;
            if i == 0 {
                buf[pos] = b':';
                pos += 1;
            }
            ignore_zero = true;
            continue;
        }
        let nibbles = [
            HEX_LOWER[((seg >> 12) & 0xf) as usize],
            HEX_LOWER[((seg >> 8) & 0xf) as usize],
            HEX_LOWER[((seg >> 4) & 0xf) as usize],
            HEX_LOWER[(seg & 0xf) as usize],
        ];
        let start = if seg >= 0x1000 {
            0
        } else if seg >= 0x100 {
            1
        } else if seg >= 0x10 {
            2
        } else {
            3
        };
        let count = 4 - start;
        buf[pos..pos + count].copy_from_slice(&nibbles[start..]);
        pos += count;
        if i != 7 {
            buf[pos] = b':';
            pos += 1;
        }
    }
    pos
}

/// Appends a decimal IPv4 address directly into `out` via a stack buffer.
pub(crate) fn write_ipv4_into(addr: Ipv4Addr, out: &mut String) {
    let mut buf = [0u8; 15];
    let len = format_ipv4_bytes(addr, &mut buf);
    if let Ok(text) = str::from_utf8(&buf[..len]) {
        out.push_str(text);
    }
}

/// Appends a bracketed WHATWG-formatted IPv6 host (`[...]`) directly into `out` via a stack buffer.
pub(crate) fn write_ipv6_into(addr: Ipv6Addr, out: &mut String) {
    let mut buf = [0u8; 39];
    let len = format_ipv6_bytes(addr, &mut buf);
    out.reserve(len + 2);
    out.push('[');
    if let Ok(text) = str::from_utf8(&buf[..len]) {
        out.push_str(text);
    }
    out.push(']');
}

/// Formats an IPv6 address per the WHATWG URL serializer (lowercase hex, leftmost longest zero
/// run of length `>= 2` compressed to `::`, never dotted IPv4 tail).
pub(crate) fn write_ipv6(addr: Ipv6Addr, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let mut buf = [0u8; 39];
    let len = format_ipv6_bytes(addr, &mut buf);
    let text = str::from_utf8(&buf[..len]).map_err(|_| fmt::Error)?;
    f.write_str(text)
}
