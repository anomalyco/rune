#![forbid(unsafe_code)]

//! Shared clipboard and drag MIME names, plain-text aliases and RFC 2045 charset parsing.
//!
//! Every backend reads the same table, so `UTF8_STRING`, `text/plain;charset=utf-8` and
//! `text/plain` keep one preference order and one idea of what counts as plain text.

#![cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]

pub const MIME_TEXT_UTF8: &str = "text/plain;charset=utf-8";
pub const MIME_TEXT_PLAIN: &str = "text/plain";
pub const MIME_HTML: &str = "text/html";
pub const MIME_RTF: &str = "text/rtf";
pub const MIME_PNG: &str = "image/png";
pub const MIME_URI_LIST: &str = "text/uri-list";
/// macOS / iOS Uniform Type Identifier for a web or generic URL (`NSPasteboardTypeURL`).
pub const UTI_URL: &str = "public.url";
/// macOS / iOS pasteboard type carrying an optional display title alongside `public.url`.
pub const UTI_URL_NAME: &str = "public.url-name";

/// Maps an Apple pasteboard UTI (`public.utf8-plain-text`, `public.html`, `public.rtf`, raster
/// image UTIs, `public.file-url`, `public.url`) to its canonical Rune MIME type, passing custom
/// or unrecognized type identifiers through unchanged.
pub fn apple_uti_to_mime(uti: &str) -> String {
    match uti {
        "public.utf8-plain-text" | "public.plain-text" | "public.text" => MIME_TEXT_UTF8.to_owned(),
        "public.html" => MIME_HTML.to_owned(),
        "public.rtf" => MIME_RTF.to_owned(),
        "public.png" | "public.jpeg" | "public.heic" | "com.compuserve.gif" | "public.tiff" => {
            MIME_PNG.to_owned()
        }
        "public.file-url" | UTI_URL => MIME_URI_LIST.to_owned(),
        _ => uti.to_owned(),
    }
}

/// Plain-text MIME aliases in preference order: the UTF-8 form first, then the X11 text targets.
pub const TEXT_ALIASES: [&str; 5] =
    [MIME_TEXT_UTF8, "UTF8_STRING", MIME_TEXT_PLAIN, "STRING", "TEXT"];

/// The media type of `mime` before its `;` parameters, trimmed.
pub fn media_type(mime: &str) -> &str {
    mime.split(';').next().unwrap_or_default().trim_ascii()
}

/// Splits RFC 2045 `;`-delimited parameters while respecting quoted parameter values (`"..."`),
/// including `\` escapes inside quotes, so semicolons inside quotes are not treated as separators.
fn split_params(mut rest: &str) -> impl Iterator<Item = &str> {
    #[derive(Clone, Copy)]
    enum State {
        Key,
        ValueStart,
        Quoted { escaped: bool },
        Unquoted,
    }

    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut state = State::Key;
        for (i, b) in rest.bytes().enumerate() {
            match state {
                State::Quoted { escaped: true } => state = State::Quoted { escaped: false },
                State::Quoted { escaped: false } => match b {
                    b'\\' => state = State::Quoted { escaped: true },
                    b'"' => state = State::Unquoted,
                    _ => {}
                },
                State::Key | State::ValueStart | State::Unquoted if b == b';' => {
                    let part = &rest[..i];
                    rest = &rest[i + 1..];
                    return Some(part);
                }
                State::Key if b == b'=' => state = State::ValueStart,
                State::ValueStart if b == b'"' => state = State::Quoted { escaped: false },
                State::ValueStart if !b.is_ascii_whitespace() => state = State::Unquoted,
                _ => {}
            }
        }
        let part = rest;
        rest = "";
        Some(part)
    })
}

/// The `charset` parameter of `mime` (RFC 2045), unquoted and trimmed.
pub fn charset(mime: &str) -> Option<&str> {
    let (_, params) = mime.split_once(';')?;
    for param in split_params(params) {
        let Some((key, value)) = param.split_once('=') else { continue };
        if !key.trim_ascii().eq_ignore_ascii_case("charset") {
            continue;
        }
        let value = value.trim_ascii();
        return Some(value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(value));
    }
    None
}

/// Whether `mime` is any plain text form: `text/plain` without a charset (or with UTF-8), or the
/// X11 `UTF8_STRING`, `STRING` and `TEXT` targets. A `text/plain` advertising another charset
/// (`utf-16`, `iso-8859-1`, …) is not interchangeable with UTF-8 text and is not matched as plain.
pub fn is_plain_text(mime: &str) -> bool {
    let mime = mime.trim_ascii();
    mime.eq_ignore_ascii_case("UTF8_STRING")
        || mime.eq_ignore_ascii_case("STRING")
        || mime.eq_ignore_ascii_case("TEXT")
        || is_utf8_text_alias(mime)
        || (media_type(mime).eq_ignore_ascii_case(MIME_TEXT_PLAIN) && charset(mime).is_none())
}

/// Whether `mime` advertises UTF-8 text: `text/plain;charset=utf-8` in any spelling (spaces or a
/// quoted charset allowed), or the canonical UTF-8 MIME itself.
pub fn is_utf8_text_alias(mime: &str) -> bool {
    let mime = mime.trim_ascii();
    mime.eq_ignore_ascii_case(MIME_TEXT_UTF8)
        || (media_type(mime).eq_ignore_ascii_case(MIME_TEXT_PLAIN)
            && charset(mime).is_some_and(|charset| charset.eq_ignore_ascii_case("utf-8")))
}

/// The offered MIME to convert for `requested`: an exact match first, then, when `requested` is
/// plain text, the best UTF-8 text alias, then the remaining aliases in [`TEXT_ALIASES`] order.
pub fn match_offered<'a>(
    offered: impl IntoIterator<Item = &'a str>,
    requested: &str,
) -> Option<&'a str> {
    let plain = is_plain_text(requested);
    let mut best: Option<(u8, &'a str)> = None;
    for mime in offered {
        if mime == requested {
            return Some(mime);
        }
        if !plain {
            continue;
        }
        let rank = if is_utf8_text_alias(mime) {
            Some(0u8)
        } else if let Some(idx) = TEXT_ALIASES[1..].iter().position(|alias| mime.eq_ignore_ascii_case(alias)) {
            Some(1 + idx as u8)
        } else if media_type(mime).eq_ignore_ascii_case(MIME_TEXT_PLAIN) && charset(mime).is_none() {
            // Any other charset-less `text/plain` spelling (`text/plain; format=flowed`) is plain
            // text too, so `is_plain_text` and `match_offered` agree on what they accept.
            Some(TEXT_ALIASES.len() as u8)
        } else {
            None
        };
        if let Some(rank) = rank
            && best.is_none_or(|(best_rank, _)| rank < best_rank)
        {
            best = Some((rank, mime));
        }
    }
    best.map(|(_, mime)| mime)
}

#[cfg(test)]
#[path = "mime_tests.rs"]
mod tests;
