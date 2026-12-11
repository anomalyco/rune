//! Pure Android `InputConnection.commitContent` validation and delivery.
//!
//! Compiles on every host target so MIME filtering, bounded payload size caps, container header
//! checks, secure-field rejection, link-URI sanitization, and synchronous rich-paste delivery
//! through `Runtime` are verified off-device.

use crate::clipboard::{ClipboardContent, ClipboardImage};
use crate::runtime::{AppDriver, RuntimeCore};

/// Canonical image MIME types advertised via `EditorInfo.contentMimeTypes` and accepted by
/// `InputConnection.commitContent`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const SUPPORTED_MIME_TYPES: [&str; 4] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
];

/// Hard upper bound on a single keyboard-committed image or GIF payload (25 MiB) so a hostile or
/// corrupt content-provider URI cannot exhaust memory.
pub(crate) const MAX_CONTENT_BYTES: usize = 25 * 1024 * 1024;

/// Normalizes an Android `ClipDescription` or `ContentResolver` MIME string (stripping optional
/// `;param=...` suffixes and matching ASCII case-insensitively) to one of
/// [`SUPPORTED_MIME_TYPES`], or `None` when unsupported.
pub(crate) fn canonical_mime(raw: &str) -> Option<&'static str> {
    let base = raw.split(';').next().unwrap_or("").trim();
    if base.eq_ignore_ascii_case("image/png") {
        Some("image/png")
    } else if base.eq_ignore_ascii_case("image/jpeg") || base.eq_ignore_ascii_case("image/jpg") {
        Some("image/jpeg")
    } else if base.eq_ignore_ascii_case("image/gif") {
        Some("image/gif")
    } else if base.eq_ignore_ascii_case("image/webp") {
        Some("image/webp")
    } else {
        None
    }
}

fn matches_container_magic(canonical: &str, bytes: &[u8]) -> bool {
    match canonical {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// Validates `(mime, bytes, link_uri)` from Android `InputConnection.commitContent` and assembles
/// a [`ClipboardContent`] for Rune's rich paste path.
///
/// - Enforces [`canonical_mime`], non-empty payload, and [`MAX_CONTENT_BYTES`] (25 MiB).
/// - Validates container magic bytes and raster header dimensions without decoding pixels on the
///   UI thread (`ClipboardImage::from_png` for PNG; `rune_image::probe_raster` for JPEG/GIF/WebP).
/// - Preserves exact raw bytes under `content.custom_type(canonical)` (keeping animated GIF/WebP
///   frames intact) and advertises `canonical` in `content.offered_types()`.
/// - Attaches `content.image()` (`ClipboardImage`) for PNG payloads.
/// - Attaches sanitized `link_uri` to `content.url()` without populating `content.text()`, so a
///   declining paste hook never falls back to pasting a raw URL string.
pub(crate) fn build_clipboard_content(
    mime: &str,
    bytes: Vec<u8>,
    link_uri: Option<&str>,
) -> Option<ClipboardContent> {
    let canonical = canonical_mime(mime)?;
    if bytes.is_empty() || bytes.len() > MAX_CONTENT_BYTES {
        return None;
    }
    if !matches_container_magic(canonical, &bytes) {
        return None;
    }
    let image = if canonical == "image/png" {
        Some(ClipboardImage::from_png(bytes.clone())?)
    } else {
        rune_image::probe_raster(&bytes, rune_image::ImageLimits::new()).ok()?;
        None
    };
    let content = ClipboardContent::from_read_forms(rune_transfer::clipboard::ReadForms {
        image,
        url: link_uri.map(str::to_owned),
        offered_types: vec![canonical.to_owned()],
        ..rune_transfer::clipboard::ReadForms::default()
    })?;
    Some(content.with_type(canonical, bytes))
}

/// Validates and delivers one Android `InputConnection.commitContent` payload into `rt` on a
/// synchronous zero-dt frame, returning `true` only when the originating non-secure focused text
/// field's `on_input_paste` hook (or an active `El::ime_cursor`'s root `on_paste_content`
/// handler) still owns focus at delivery time and accepted the payload.
pub(crate) fn dispatch_commit_content_core(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mime: &str,
    bytes: Vec<u8>,
    link_uri: Option<&str>,
) -> bool {
    if rt.has_secure_focus() || !rt.accepts_commit_content() {
        return false;
    }
    let target = rt.paste_target();
    let Some(content) = build_clipboard_content(mime, bytes, link_uri) else {
        return false;
    };
    rt.clear_paste_accepted();
    rt.commit_content_paste(target, content);
    rt.frame(app, 0.0);
    rt.take_paste_accepted()
}

#[cfg(test)]
pub(crate) fn dispatch_commit_content<S: 'static>(
    rt: &mut crate::Runtime<S>,
    mime: &str,
    bytes: Vec<u8>,
    link_uri: Option<&str>,
) -> bool {
    let (core, mut app) = rt.split_mut();
    dispatch_commit_content_core(core, &mut app, mime, bytes, link_uri)
}
