//! Pure-Rust web history URL origin matching and relative-URL resolution.
//!
//! Kept under `platform/web_math` so origin checks, relative-reference resolution, and
//! headless `Runtime` history updates compile and run in native tests off `wasm32`.

use std::fmt;

/// Why a programmatic history URL update (`Tx::push_url` / `Tx::replace_url`) was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HistoryError {
    /// Target URL has a different scheme, host, or port than the current page URL.
    CrossOrigin,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CrossOrigin => f.write_str("history URL must match the page origin"),
        }
    }
}

/// Split an `http://` or `https://` URL into `(scheme, authority, path_query_frag)`.
fn split_http_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let canon = if scheme.eq_ignore_ascii_case("http") {
        "http"
    } else if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else {
        return None;
    };
    let tail_start = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(tail_start);
    if authority.is_empty() {
        return None;
    }
    Some((canon, authority, tail))
}

/// Normalized `(scheme, host_lower, port_if_non_default)` for an `http:` or `https:` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    scheme: &'static str,
    host: String,
    port: Option<u16>,
}

/// Extracts the normalized origin of an `http:` or `https:` URL.
pub(crate) fn parse_origin(url: &str) -> Option<Origin> {
    let (scheme, authority, _) = split_http_url(url)?;
    let canon_scheme = if scheme == "http" { "http" } else { "https" };
    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };
    let (host, port_str) = if let Some(rest) = host_port.strip_prefix('[') {
        let (ipv6, after) = rest.split_once(']')?;
        let port = after.strip_prefix(':');
        (format!("[{}]", ipv6.to_ascii_lowercase()), port)
    } else if let Some((h, p)) = host_port.split_once(':') {
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (host_port.to_ascii_lowercase(), None)
    };
    if host.is_empty() {
        return None;
    }
    let default_port = if canon_scheme == "http" { 80 } else { 443 };
    let port = match port_str {
        Some(p) if !p.is_empty() => {
            let parsed = p.parse::<u16>().ok()?;
            (parsed != default_port).then_some(parsed)
        }
        _ => None,
    };
    Some(Origin { scheme: canon_scheme, host, port })
}

/// Returns whether two `http:`/`https:` URLs share the same origin (case-insensitive scheme and
/// host, with default ports `80`/`443` normalized).
pub(crate) fn origins_match(a: &str, b: &str) -> bool {
    match (parse_origin(a), parse_origin(b)) {
        (Some(oa), Some(ob)) => oa == ob,
        _ => false,
    }
}

/// Resolves dot segments (`.` and `..`) in an absolute path starting with `/`.
fn normalize_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = String::from("/");
    for (idx, seg) in segments.iter().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(seg);
    }
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// Resolves a validated history target (relative path/query/fragment or `http(s)://` URL) against
/// the current page URL `base`, refusing cross-origin transitions cleanly with
/// [`HistoryError::CrossOrigin`].
pub(crate) fn resolve_same_origin(base: Option<&str>, target: &str) -> Result<String, HistoryError> {
    if split_http_url(target).is_some() {
        if let Some(base_url) = base
            && parse_origin(base_url).is_some()
            && !origins_match(base_url, target)
        {
            return Err(HistoryError::CrossOrigin);
        }
        return Ok(target.to_owned());
    }

    let Some(base_url) = base else {
        return Ok(target.to_owned());
    };
    let Some((scheme, authority, base_tail)) = split_http_url(base_url) else {
        return Ok(target.to_owned());
    };

    let (base_before_hash, _) = match base_tail.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (base_tail, None),
    };
    let (base_path, _) = match base_before_hash.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (base_before_hash, None),
    };
    let norm_base_path = if base_path.is_empty() { "/" } else { base_path };

    if target.starts_with('#') {
        let mut out = format!("{scheme}://{authority}{norm_base_path}");
        if let Some((_, query)) = base_before_hash.split_once('?') {
            out.push('?');
            out.push_str(query);
        }
        out.push_str(target);
        return Ok(out);
    }
    if target.starts_with('?') {
        return Ok(format!("{scheme}://{authority}{norm_base_path}{target}"));
    }

    let (target_path, target_suffix) = match target.find(['?', '#']) {
        Some(idx) => target.split_at(idx),
        None => (target, ""),
    };
    let combined = if target_path.starts_with('/') {
        normalize_path(target_path)
    } else {
        let dir = match norm_base_path.rfind('/') {
            Some(idx) => &norm_base_path[..=idx],
            None => "/",
        };
        normalize_path(&format!("{dir}{target_path}"))
    };
    Ok(format!("{scheme}://{authority}{combined}{target_suffix}"))
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
