//! Native path and `file:` URL validation for [`super`], rejecting Windows UNC shares and
//! Win32/NT/DOS device paths.

use crate::ImageError;

/// Returns `true` for Windows UNC network paths (`\\host\share`, `//host/share`, mixed
/// `/\`, `\/`), Win32/NT device paths (`\\.\...`, `\\?\...`, `\??\...`), or reserved DOS
/// device segments (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`).
pub(crate) fn is_unc_or_device_path(path: &str) -> bool {
    let b = path.as_bytes();
    if b.len() >= 2 && matches!(b[0], b'/' | b'\\') && matches!(b[1], b'/' | b'\\') {
        return true;
    }
    if b.len() >= 4
        && matches!(b[0], b'/' | b'\\')
        && b[1] == b'?'
        && b[2] == b'?'
        && matches!(b[3], b'/' | b'\\')
    {
        return true;
    }
    for seg in path.split(['/', '\\']) {
        let stem = seg.split('.').next().unwrap_or(seg);
        if stem.eq_ignore_ascii_case("con")
            || stem.eq_ignore_ascii_case("prn")
            || stem.eq_ignore_ascii_case("aux")
            || stem.eq_ignore_ascii_case("nul")
            || is_dos_port_device(stem)
        {
            return true;
        }
    }
    false
}

#[inline]
fn is_dos_port_device(stem: &str) -> bool {
    let b = stem.as_bytes();
    b.len() == 4
        && matches!(b[3], b'1'..=b'9')
        && (b[..3].eq_ignore_ascii_case(b"com") || b[..3].eq_ignore_ascii_case(b"lpt"))
}

/// The file a native `url` names: a path with no scheme, or a `file:` URL.
///
/// Rejects Windows UNC network shares and device paths both bare and in `file:` URLs.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub(crate) fn file_path(url: &str) -> Result<std::path::PathBuf, ImageError> {
    let scheme = url.split_once(':').map(|(s, _)| s)
        // A one-letter "scheme" is a Windows drive.
        .filter(|s| s.len() > 1 && s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')));
    let Some(scheme) = scheme else {
        if is_unc_or_device_path(url) {
            return Err(ImageError(format!("{url}: UNC and device paths are disallowed")));
        }
        return Ok(url.into());
    };
    let unsupported = || ImageError(format!("{url}: only web fetches URLs; on native fetch the bytes and call ImageCache::load"));
    if !scheme.eq_ignore_ascii_case("file") { return Err(unsupported()); }
    let rest = &url[scheme.len() + 1..];
    let path = match rest.strip_prefix("//") {
        Some(rest) if rest.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("localhost"))
            && rest.as_bytes().get(9) == Some(&b'/') => &rest[9..],
        Some(rest) => rest,
        None => rest,
    };
    if !path.starts_with('/') { return Err(unsupported()); }
    let path = percent_decode(path).ok_or_else(|| ImageError(format!("{url}: not a valid file URL")))?;
    if is_unc_or_device_path(&path) {
        return Err(ImageError(format!("{url}: UNC and device paths are disallowed")));
    }
    // `file:///C:/x` names `C:/x` on Windows.
    #[cfg(windows)]
    let path = match path.as_bytes() { [b'/', d, b':', ..] if d.is_ascii_alphabetic() => path[1..].to_owned(), _ => path };
    #[cfg(windows)]
    if is_unc_or_device_path(&path) {
        return Err(ImageError(format!("{url}: UNC and device paths are disallowed")));
    }
    Ok(path.into())
}

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' { out.push(b); continue; }
        let digit = |b: Option<u8>| (b? as char).to_digit(16);
        out.push((digit(bytes.next())? * 16 + digit(bytes.next())?) as u8);
    }
    String::from_utf8(out).ok()
}
