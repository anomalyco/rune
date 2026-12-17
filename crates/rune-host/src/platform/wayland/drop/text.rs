//! Plain-text MIME selection and bounded decoding for Wayland drag-and-drop offers.
//!
//! Shares RFC 2045 charset parsing and plain-text alias rules with `clipboard::mime`:
//! `text/plain;charset=utf-8` (0) > `UTF8_STRING` (1) > `text/plain` (2) > `TEXT` (3) > `STRING` (4).

use rune_transfer::clipboard::mime;

/// Hard upper bound on a single plain-text drop transfer (4 MiB, matching `MAX_PRIMARY_BYTES`).
#[doc(hidden)] pub const MAX_TEXT_DROP_BYTES: usize = 4 * 1024 * 1024;

/// Hard cap on the byte length of an advertised MIME string retained on a pending offer.
const MAX_MIME_LEN: usize = 256;

/// Character encoding used to decode bytes read from a plain-text `wl_data_offer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TextEncoding {
    Utf8,
    Latin1,
}

/// Best plain-text MIME announced by a `wl_data_offer`, preserving the exact advertised spelling
/// so `wl_data_offer.accept` and `wl_data_offer.receive` match sources doing literal string checks.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TextMime {
    #[doc(hidden)] pub mime: String,
    #[doc(hidden)] pub priority: u8,
    #[doc(hidden)] pub encoding: TextEncoding,
}

/// Returns `Some((priority, encoding))` for a recognized plain-text drag MIME type.
#[doc(hidden)] pub fn text_mime_priority(value: &str) -> Option<(u8, TextEncoding)> {
    if value.len() > MAX_MIME_LEN {
        return None;
    }
    let trimmed = value.trim_ascii();
    if trimmed.eq_ignore_ascii_case("UTF8_STRING") {
        return Some((1, TextEncoding::Utf8));
    }
    if trimmed.eq_ignore_ascii_case("TEXT") {
        return Some((3, TextEncoding::Utf8));
    }
    if trimmed.eq_ignore_ascii_case("STRING") {
        return Some((4, TextEncoding::Latin1));
    }
    if !mime::is_plain_text(trimmed) {
        return None;
    }
    if mime::is_utf8_text_alias(trimmed) {
        return Some((0, TextEncoding::Utf8));
    }
    Some((2, TextEncoding::Utf8))
}

/// Updates `slot` with `mime` when `mime` is a higher-priority plain-text type than what is
/// already stored.
#[doc(hidden)] pub fn record_text_mime(slot: &mut Option<TextMime>, mime: &str) {
    let Some((priority, encoding)) = text_mime_priority(mime) else {
        return;
    };
    if slot.as_ref().is_none_or(|cur| priority < cur.priority) {
        *slot = Some(TextMime { mime: mime.to_owned(), priority, encoding });
    }
}

/// Decodes raw bytes read from a plain-text drop pipe according to `encoding`, stripping trailing
/// NUL bytes emitted by some XWayland/legacy sources and returning `None` when empty.
#[doc(hidden)] pub fn decode_drop_text(mut bytes: Vec<u8>, encoding: TextEncoding) -> Option<String> {
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.is_empty() {
        return None;
    }
    let text = match encoding {
        TextEncoding::Utf8 => String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        TextEncoding::Latin1 => {
            if bytes.is_ascii() {
                String::from_utf8(bytes).unwrap_or_default()
            } else {
                let mut out = String::with_capacity(bytes.len());
                for b in bytes {
                    out.push(char::from(b));
                }
                out
            }
        }
    };
    (!text.is_empty()).then_some(text)
}
