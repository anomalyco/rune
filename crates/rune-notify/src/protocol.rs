//! Pure parser for Windows toast protocol-activation links
//! (`<scheme>://notification/<id>?<info>`) and percent-encoded toast launch/action arguments.
//!
//! Compiled on all targets with no platform dependencies so [`crate::click_from_url_with_scheme`]
//! stays deterministic everywhere and [`crate::click_from_url`] plus COM activation share one
//! validated implementation.

use crate::Click;

/// The host of a protocol-activated notification link.
pub(crate) const LINK_HOST: &str = "notification";

/// Standard web, script, file, and messaging schemes that are never accepted as Windows toast
/// protocol-activation schemes, even if supplied as `expected_scheme`.
const DISALLOWED_ACTIVATION_SCHEMES: &[&str] = &[
    "about",
    "blob",
    "data",
    "file",
    "ftp",
    "http",
    "https",
    "javascript",
    "mailto",
    "vbscript",
    "ws",
    "wss",
];

/// Returns whether `scheme` is a valid RFC 3986 URL scheme of at least two characters.
fn is_valid_scheme(scheme: &str) -> bool {
    scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn is_disallowed_activation_scheme(scheme: &str) -> bool {
    DISALLOWED_ACTIVATION_SCHEMES
        .iter()
        .any(|blocked| scheme.eq_ignore_ascii_case(blocked))
}

/// Returns whether `scheme` is a valid custom URL scheme allowed for toast protocol activation.
pub(crate) fn is_valid_activation_scheme(scheme: &str) -> bool {
    is_valid_scheme(scheme) && !is_disallowed_activation_scheme(scheme)
}

/// Validates and lowercases a Windows toast protocol-activation scheme.
///
/// Rejects malformed URL schemes and standard web, script, file, and messaging schemes in
/// [`DISALLOWED_ACTIVATION_SCHEMES`] so registration and adoption never hijack system URL
/// handlers or store a scheme that [`parse_protocol_click`] will later refuse.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn valid_activation_scheme(scheme: &str) -> Result<String, String> {
    if !is_valid_scheme(scheme) {
        return Err(format!("not a URL scheme: {scheme:?}"));
    }
    if is_disallowed_activation_scheme(scheme) {
        return Err(format!("disallowed activation URL scheme: {scheme:?}"));
    }
    Ok(scheme.to_ascii_lowercase())
}

/// Decodes percent-encoded `key=value&key=value` toast launch/action arguments, sorted by pair.
pub(crate) fn decode_args(args: &str) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = args
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unpercent(k), unpercent(v))
        })
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut pairs, |a, b| a < b);
    pairs
}

fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| {
                std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses a protocol-activated notification link (`<scheme>://notification/<id>?<info>`).
///
/// Requires `expected_scheme` to be a valid custom activation scheme (never empty, containing
/// whitespace, malformed, or a standard web, script, file, or messaging scheme) and matches the
/// URL's scheme ASCII case-insensitively. The `notification` host is matched ASCII
/// case-insensitively to tolerate shell normalization. Allows at most one trailing `/` after the
/// ID, and rejects empty notification IDs, extra path segments, raw or percent-encoded path
/// separators (`/` and `\`), fragment markers (`#`), `.` / `..` traversal components, and control
/// characters (including NUL / `%00`).
pub(crate) fn parse_protocol_click(url: &str, expected_scheme: &str) -> Option<Click> {
    if !is_valid_activation_scheme(expected_scheme) {
        return None;
    }
    let (head, rest) = url.trim().split_once("://")?;
    if !head.eq_ignore_ascii_case(expected_scheme) {
        return None;
    }
    let rest = rest
        .get(..LINK_HOST.len())
        .filter(|h| h.eq_ignore_ascii_case(LINK_HOST))
        .and_then(|_| rest[LINK_HOST.len()..].strip_prefix('/'))?;
    if rest.contains('#') {
        return None;
    }
    let (raw_path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let raw_id = raw_path.strip_suffix('/').unwrap_or(raw_path);
    if raw_id.is_empty() || raw_id.contains(['/', '\\']) {
        return None;
    }
    let id = unpercent(raw_id);
    if id.is_empty()
        || matches!(id.as_str(), "." | "..")
        || id.contains(['/', '\\'])
        || id.chars().any(char::is_control)
    {
        return None;
    }
    Some(Click {
        id,
        info: decode_args(query),
    })
}
