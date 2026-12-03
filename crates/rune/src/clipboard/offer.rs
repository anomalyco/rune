//! Multi-format clipboard offers ([`ClipboardOffer`]), lazy MIME providers, ownership-loss
//! notices, and cross-platform MIME / URI-list helpers.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::{ClipboardContent, ClipboardImage, MAX_IMAGE_BYTES, html};

/// Maximum payload size accepted when reading or writing a single custom clipboard MIME format
/// (32 MiB).
pub const MAX_FORMAT_BYTES: usize = 32 * 1024 * 1024;

pub(crate) const MIME_TEXT_UTF8: &str = "text/plain;charset=utf-8";
pub(crate) const MIME_TEXT_PLAIN: &str = "text/plain";
pub(crate) const MIME_HTML: &str = "text/html";
pub(crate) const MIME_RTF: &str = "text/rtf";
pub(crate) const MIME_PNG: &str = "image/png";
pub(crate) const MIME_URI_LIST: &str = "text/uri-list";
#[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))), allow(dead_code))]
pub(crate) const MIME_PASSWORD_HINT: &str = "x-kde-passwordManagerHint";

/// Which X11 / Wayland selection a clipboard read targets.
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionKind {
    Clipboard,
    Primary,
}

/// Decodes raw primary-selection bytes as UTF-8 text (lossily if needed), returning `None` when empty.
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
pub(crate) fn decode_primary_text(bytes: Vec<u8>) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    (!text.is_empty()).then_some(text)
}

/// Returns whether `mime` is a valid, safe MIME type identifier for clipboard offers and queries.
///
/// Rejects empty strings, overly long names (>255 bytes), NUL bytes, whitespace, and ASCII
/// control characters.
pub fn is_valid_mime(mime: &str) -> bool {
    !mime.is_empty()
        && mime.len() <= 255
        && mime.bytes().all(|b| b.is_ascii_graphic())
}

/// Returns whether `mime` represents a plain UTF-8 / text clipboard format.
pub(crate) fn is_plain_text_mime(mime: &str) -> bool {
    mime.eq_ignore_ascii_case(MIME_TEXT_UTF8)
        || mime.eq_ignore_ascii_case(MIME_TEXT_PLAIN)
        || mime == "UTF8_STRING"
        || mime == "STRING"
        || mime == "TEXT"
}

/// One-shot callback invoked at most once when another application claims the clipboard, a newer
/// copy supersedes this offer, or the write fails to take ownership.
type LostCallback = Box<dyn FnOnce() + Send + 'static>;

#[derive(Clone)]
pub(crate) struct LostNotice {
    cb: Arc<Mutex<Option<LostCallback>>>,
}

impl LostNotice {
    pub(crate) fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self { cb: Arc::new(Mutex::new(Some(Box::new(f)))) }
    }

    /// Invokes the callback at most once, isolating panics so clipboard worker threads survive.
    pub(crate) fn fire(&self) {
        let cb = self.cb.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(f) = cb {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
        }
    }
}

impl std::fmt::Debug for LostNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let armed = self.cb.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        f.debug_struct("LostNotice").field("armed", &armed).finish()
    }
}

#[derive(Clone)]
enum OfferData {
    Eager(Arc<[u8]>),
    Lazy(Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>),
}

impl OfferData {
    fn resolve(&self) -> Option<Vec<u8>> {
        match self {
            Self::Eager(bytes) => Some(bytes.to_vec()),
            Self::Lazy(provider) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| provider()))
                .ok()
                .flatten()
                .filter(|b| b.len() <= MAX_FORMAT_BYTES),
        }
    }
}

#[derive(Clone)]
struct OfferEntry {
    mime: String,
    data: OfferData,
}

/// A multi-format clipboard offer carrying several MIME representations in one atomic copy, with
/// optional lazy providers and an ownership-loss notice.
///
/// Use this when one copy needs custom MIME types (such as `x-special/gnome-copied-files`,
/// `application/x-kde-cutselection`, or an app-defined `application/x-*` format) alongside plain
/// text, HTML, images, or file URIs, or when large payloads should be generated lazily on paste
/// and dropped once another application takes the clipboard.
///
/// Debug output never includes payload bytes.
///
/// ```
/// # use rune::ClipboardOffer;
/// let offer = ClipboardOffer::new()
///     .mime("text/uri-list", b"file:///tmp/a.txt\r\n".to_vec())
///     .mime("x-special/gnome-copied-files", b"cut\nfile:///tmp/a.txt".to_vec())
///     .text("/tmp/a.txt");
/// assert_eq!(offer.formats()[0], "text/uri-list");
/// assert_eq!(offer.resolve("x-special/gnome-copied-files").as_deref(), Some(&b"cut\nfile:///tmp/a.txt"[..]));
/// ```
#[derive(Clone, Default)]
pub struct ClipboardOffer {
    entries: Vec<OfferEntry>,
    on_lost: Option<LostNotice>,
}

impl ClipboardOffer {
    /// Creates an empty multi-format clipboard offer.
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&mut self, mime: String, data: OfferData) {
        if !is_valid_mime(&mime) {
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.mime == mime) {
            existing.data = data;
        } else {
            self.entries.push(OfferEntry { mime, data });
        }
    }

    /// Adds or replaces an eager MIME form in insertion order.
    ///
    /// Invalid MIME names (empty, >255 bytes, containing whitespace or control characters) are
    /// ignored.
    pub fn mime(mut self, mime: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        let bytes = bytes.into();
        if bytes.len() <= MAX_FORMAT_BYTES {
            self.insert(mime.into(), OfferData::Eager(Arc::from(bytes)));
        }
        self
    }

    /// Adds or replaces a lazy MIME form whose bytes are generated on demand when a pasting
    /// application requests `mime`.
    ///
    /// On Wayland data-control and X11, `provider` runs on the clipboard serving thread only when
    /// a consumer asks for `mime`. On platforms whose OS clipboard requires eager data at copy
    /// time (Windows, macOS, web, Android), `provider` is evaluated during the copy write.
    pub fn mime_lazy(
        mut self,
        mime: impl Into<String>,
        provider: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        self.insert(mime.into(), OfferData::Lazy(Arc::new(provider)));
        self
    }

    /// Adds plain UTF-8 text (`text/plain;charset=utf-8` and `text/plain`) sharing one buffer.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        let shared: Arc<[u8]> = Arc::from(text.into().into_bytes());
        if shared.len() <= MAX_FORMAT_BYTES {
            self.insert(MIME_TEXT_UTF8.to_owned(), OfferData::Eager(shared.clone()));
            self.insert(MIME_TEXT_PLAIN.to_owned(), OfferData::Eager(shared));
        }
        self
    }

    /// Adds an HTML form (`text/html`).
    pub fn html(self, html: impl Into<String>) -> Self {
        self.mime(MIME_HTML, html.into().into_bytes())
    }

    /// Adds an RTF form (`text/rtf`).
    pub fn rtf(self, rtf: impl Into<String>) -> Self {
        self.mime(MIME_RTF, rtf.into().into_bytes())
    }

    /// Adds a PNG image form (`image/png`).
    pub fn image(self, image: &ClipboardImage) -> Self {
        self.mime(MIME_PNG, image.png().to_vec())
    }

    /// Adds a `text/uri-list` form encoded from absolute file paths.
    pub fn files(self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let paths: Vec<PathBuf> = paths.into_iter().collect();
        let bytes = uri_list_from_paths(&paths);
        if bytes.is_empty() { self } else { self.mime(MIME_URI_LIST, bytes) }
    }

    /// Packs every form in `content` (custom MIME types, files, image, HTML, RTF, and plain text)
    /// into one multi-format offer. Explicit custom MIME types keep precedence over derived forms.
    pub fn from_content(content: &ClipboardContent) -> Self {
        let mut offer = Self::new();
        for (mime, bytes) in content.custom_types() {
            offer.insert(mime.to_owned(), OfferData::Eager(Arc::from(bytes)));
        }
        if !content.files().is_empty() && !offer.has_mime(MIME_URI_LIST) {
            let bytes = uri_list_from_paths(content.files());
            if !bytes.is_empty() {
                offer.insert(MIME_URI_LIST.to_owned(), OfferData::Eager(Arc::from(bytes)));
            }
        }
        if let Some(image) = content.image() && !offer.has_mime(MIME_PNG) {
            offer.insert(MIME_PNG.to_owned(), OfferData::Eager(Arc::from(image.png())));
        }
        if let Some(html) = content.html() && !offer.has_mime(MIME_HTML) {
            offer.insert(MIME_HTML.to_owned(), OfferData::Eager(Arc::from(html.as_bytes())));
        }
        if let Some(rtf) = content.rtf() && !offer.has_mime(MIME_RTF) {
            offer.insert(MIME_RTF.to_owned(), OfferData::Eager(Arc::from(rtf.as_bytes())));
        }
        let text = content.text();
        if !text.is_empty() || offer.is_empty() {
            let shared: Arc<[u8]> = Arc::from(text.as_bytes());
            if !offer.has_mime(MIME_TEXT_UTF8) {
                offer.insert(MIME_TEXT_UTF8.to_owned(), OfferData::Eager(shared.clone()));
            }
            if !offer.has_mime(MIME_TEXT_PLAIN) {
                offer.insert(MIME_TEXT_PLAIN.to_owned(), OfferData::Eager(shared));
            }
        }
        offer
    }

    /// Registers a one-shot callback invoked when another application claims the clipboard, when
    /// a newer copy replaces this offer, or if the clipboard write fails to take ownership.
    ///
    /// On Wayland data-control (`cancelled`) and X11 (`SelectionClear`), this runs immediately
    /// when ownership is lost so large lazy offers can be dropped cleanly. On macOS, Windows, and
    /// Android it runs when the OS clipboard change count advances or on the next copy/clear.
    pub fn on_lost(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        self.on_lost = Some(LostNotice::new(f));
        self
    }

    /// MIME types offered, in insertion order.
    pub fn formats(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.mime.as_str()).collect()
    }

    /// Owned MIME type names in insertion order.
    pub(crate) fn format_names(&self) -> Vec<String> {
        self.entries.iter().map(|e| e.mime.clone()).collect()
    }

    /// Whether no MIME formats have been added to this offer.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether this offer explicitly includes `mime`.
    pub fn has_mime(&self, mime: &str) -> bool {
        self.entries.iter().any(|e| e.mime == mime)
    }

    /// Resolves the payload bytes for `mime`, evaluating a lazy provider if needed.
    ///
    /// Falls back between `text/plain;charset=utf-8`, `text/plain`, and X11 `UTF8_STRING` /
    /// `STRING` when requesting a plain text form.
    pub fn resolve(&self, mime: &str) -> Option<Vec<u8>> {
        if let Some(entry) = self.entries.iter().find(|e| e.mime == mime) {
            return entry.data.resolve();
        }
        if is_plain_text_mime(mime) {
            for candidate in [MIME_TEXT_UTF8, MIME_TEXT_PLAIN] {
                if let Some(entry) = self.entries.iter().find(|e| e.mime.eq_ignore_ascii_case(candidate)) {
                    return entry.data.resolve();
                }
            }
        }
        None
    }

    /// Resolves plain UTF-8 text if any plain text form is present.
    pub(crate) fn resolve_text(&self) -> Option<String> {
        self.resolve(MIME_TEXT_UTF8).and_then(|b| String::from_utf8(b).ok())
    }

    /// Takes the ownership-loss callback out of this offer.
    pub(crate) fn take_lost_notice(&mut self) -> Option<LostNotice> {
        self.on_lost.take()
    }

    /// Fires the ownership-loss callback if armed.
    pub(crate) fn fire_lost(&self) {
        if let Some(notice) = &self.on_lost {
            notice.fire();
        }
    }

    /// Materializes a [`ClipboardContent`] projection of this offer for platforms and memory
    /// clipboards that inspect standard forms alongside custom MIME types.
    pub(crate) fn to_content(&self) -> ClipboardContent {
        let mut content = ClipboardContent::new(self.resolve_text().unwrap_or_default());
        if let Some(html) = self.resolve(MIME_HTML).and_then(|b| String::from_utf8(b).ok()) {
            content = content.with_html(html);
        }
        if let Some(rtf) = self.resolve(MIME_RTF).and_then(|b| String::from_utf8(b).ok()) {
            content = content.with_rtf(rtf);
        }
        if let Some(png) = self.resolve(MIME_PNG).and_then(ClipboardImage::from_png) {
            content = content.with_image(png);
        }
        if let Some(uris) = self.resolve(MIME_URI_LIST) {
            let paths = parse_uri_list_paths(&uris);
            if !paths.is_empty() {
                content = content.with_files(paths);
            }
        }
        for entry in &self.entries {
            let standard = is_plain_text_mime(&entry.mime)
                || entry.mime == MIME_HTML
                || entry.mime == MIME_RTF
                || entry.mime == MIME_PNG
                || entry.mime == MIME_URI_LIST;
            if !standard && let Some(bytes) = entry.data.resolve() {
                content = content.with_type(entry.mime.clone(), bytes);
            }
        }
        content.with_offered_types(self.format_names())
    }
}

impl std::fmt::Debug for ClipboardOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardOffer")
            .field("formats", &self.formats())
            .field("has_on_lost", &self.on_lost.is_some())
            .finish()
    }
}

/// Encodes absolute file paths as an RFC 2483 `text/uri-list` (`file://...\r\n`).
pub(crate) fn uri_list_from_paths(paths: &[PathBuf]) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::new();
    for path in paths {
        #[cfg(unix)]
        let raw: Vec<u8> = {
            use std::os::unix::ffi::OsStrExt as _;
            let Ok(abs) = std::path::absolute(path) else { continue };
            abs.as_os_str().as_bytes().to_vec()
        };
        #[cfg(not(unix))]
        let raw: Vec<u8> = {
            let Ok(abs) = std::path::absolute(path) else { continue };
            let Some(s) = abs.to_str() else { continue };
            let normalized = s.replace('\\', "/");
            if normalized.starts_with('/') {
                normalized.into_bytes()
            } else {
                format!("/{normalized}").into_bytes()
            }
        };
        if raw.is_empty() || raw.contains(&0) {
            continue;
        }
        out.extend_from_slice(b"file://");
        for &b in &raw {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~' | b':') {
                out.push(b);
            } else {
                out.push(b'%');
                out.push(HEX[(b >> 4) as usize]);
                out.push(HEX[(b & 0x0f) as usize]);
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Parses an RFC 2483 `text/uri-list` into local [`PathBuf`]s.
pub(crate) fn parse_uri_list_paths(bytes: &[u8]) -> Vec<PathBuf> {
    let Ok(text) = std::str::from_utf8(bytes) else { return Vec::new() };
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("file://") else { continue };
        let path_part = if rest.starts_with("localhost/") {
            &rest["localhost".len()..]
        } else if rest.starts_with('/') {
            rest
        } else {
            continue;
        };
        let decoded = percent_decode(path_part);
        if decoded.contains(&0) {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            out.push(PathBuf::from(std::ffi::OsString::from_vec(decoded)));
        }
        #[cfg(not(unix))]
        {
            if let Ok(mut s) = String::from_utf8(decoded) {
                if s.as_bytes().get(2) == Some(&b':') && s.starts_with('/') {
                    s.remove(0);
                }
                out.push(PathBuf::from(s));
            }
        }
    }
    out
}

fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Chooses the best advertised MIME type from `offered` for `requested`.
///
/// Exact match wins first. When requesting a plain text MIME (`text/plain;charset=utf-8` or
/// `text/plain`), falls back in order through UTF-8 text MIME aliases (`text/plain;charset=utf-8`,
/// `UTF8_STRING`, `text/plain`, `STRING`, `TEXT`).
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
fn is_utf8_text_mime(mime: &str) -> bool {
    let mut parts = mime.split(';');
    let Some(base) = parts.next() else { return false };
    if !base.trim().eq_ignore_ascii_case(MIME_TEXT_PLAIN) {
        return false;
    }
    parts.any(|p| {
        p.split_once('=').is_some_and(|(k, v)| {
            let v = v.trim();
            let v = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(v);
            k.trim().eq_ignore_ascii_case("charset") && v.eq_ignore_ascii_case("utf-8")
        })
    })
}

#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
pub(crate) fn match_mime<'a>(offered: &'a [String], requested: &str) -> Option<&'a str> {
    if let Some(exact) = offered.iter().find(|m| m.as_str() == requested) {
        return Some(exact.as_str());
    }
    if is_plain_text_mime(requested) {
        if let Some(found) = offered
            .iter()
            .find(|m| m.eq_ignore_ascii_case(MIME_TEXT_UTF8) || is_utf8_text_mime(m))
        {
            return Some(found.as_str());
        }
        for pref in ["UTF8_STRING", MIME_TEXT_PLAIN, "STRING", "TEXT"] {
            if let Some(found) = offered.iter().find(|m| m.eq_ignore_ascii_case(pref)) {
                return Some(found.as_str());
            }
        }
    }
    None
}

/// Assembles a [`ClipboardContent`] from `offered` MIME types (`available_formats()`) by reading
/// only advertised forms (or probing UTF-8/plain text directly when `offered` is empty, e.g. a
/// legacy X11 client that rejects `TARGETS`).
///
/// `read_matched` receives `(requested_mime, matched_target)` so backends like X11 can convert the
/// already-matched target atom directly without repeating `TARGETS` round-trips.
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
pub(super) fn assemble_offered_content(
    offered: Vec<String>,
    all: bool,
    mut read_matched: impl FnMut(&str, &str) -> Option<Vec<u8>>,
) -> Option<ClipboardContent> {
    let text = if offered.is_empty() {
        ["UTF8_STRING", MIME_TEXT_UTF8, MIME_TEXT_PLAIN]
            .into_iter()
            .find_map(|probe| read_matched(probe, probe).and_then(|b| String::from_utf8(b).ok()))
            .map(zeroize::Zeroizing::new)
    } else {
        match_mime(&offered, MIME_TEXT_UTF8)
            .and_then(|matched| read_matched(MIME_TEXT_UTF8, matched))
            .and_then(|b| String::from_utf8(b).ok())
            .map(zeroize::Zeroizing::new)
    };
    let html = (!offered.is_empty())
        .then(|| match_mime(&offered, MIME_HTML))
        .flatten()
        .and_then(|matched| read_matched(MIME_HTML, matched))
        .filter(|b| !b.is_empty() && b.len() <= html::MAX_RICH_BYTES)
        .and_then(|b| String::from_utf8(b).ok());
    let image = (all && !offered.is_empty())
        .then(|| match_mime(&offered, MIME_PNG))
        .flatten()
        .and_then(|matched| read_matched(MIME_PNG, matched))
        .filter(|b| b.len() <= MAX_IMAGE_BYTES)
        .and_then(ClipboardImage::from_png);
    let files = (all && !offered.is_empty())
        .then(|| match_mime(&offered, MIME_URI_LIST))
        .flatten()
        .and_then(|matched| read_matched(MIME_URI_LIST, matched))
        .map(|b| parse_uri_list_paths(&b))
        .unwrap_or_default();
    if text.is_none() && html.is_none() && image.is_none() && files.is_empty() {
        return None;
    }
    let mut content = ClipboardContent::from(text.unwrap_or_default()).with_files(files);
    if let Some(html) = html {
        content = content.with_html(html);
    }
    if let Some(image) = image {
        content = content.with_image(image);
    }
    if all {
        content = content.with_offered_types(offered);
    }
    Some(content)
}

/// Deduplicates and filters a list of advertised MIME type names while preserving first-seen order.
#[cfg_attr(any(target_arch = "wasm32", target_os = "android"), allow(dead_code))]
pub(crate) fn normalize_offered_types(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for mime in raw {
        if !mime.is_empty() && !out.contains(&mime) {
            out.push(mime);
        }
    }
    out
}
