#![forbid(unsafe_code)]

//! Multi-format clipboard offers ([`ClipboardOffer`]), lazy MIME providers, ownership-loss
//! notices, and cross-platform MIME / URI-list helpers.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::sync::lock_unpoisoned;

use super::mime;
use super::{ClipboardContent, ClipboardImage, ReadForms, uri_list};

/// Maximum payload size accepted when reading or writing a single custom clipboard MIME format
/// (32 MiB).
pub const MAX_FORMAT_BYTES: usize = 32 * 1024 * 1024;

pub use super::mime::{MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST};
#[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))), allow(dead_code))]
pub const MIME_PASSWORD_HINT: &str = "x-kde-passwordManagerHint";

static NEXT_OFFER_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Opaque, process-unique identity returned when publishing a [`ClipboardOffer`].
///
/// Pass this token to `Tx::clear_clipboard_offer_if` or
/// `clipboard_clear_offer_if` to withdraw that exact offer only
/// while it is still the active owned clipboard offer. A stale token (after a newer in-app copy or
/// an external application's replacement) is a no-op.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClipboardOfferToken(NonZeroU64);

impl ClipboardOfferToken {
    /// Mints a fresh, non-zero, process-unique offer token.
    #[doc(hidden)]
    pub fn next() -> Self {
        loop {
            let raw = NEXT_OFFER_TOKEN.fetch_add(1, Ordering::Relaxed);
            if let Some(nz) = NonZeroU64::new(raw) {
                return Self(nz);
            }
        }
    }

    /// Raw non-zero integer representation for lock-free atomic slots.
    #[doc(hidden)]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Coalesced pending `Tx::clear_clipboard_offer` / `Tx::clear_clipboard_offer_if` requests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum ClearOfferRequest {
    #[default]
    None,
    /// Withdraw whichever non-secret offer this process last wrote.
    Any,
    /// Withdraw only if the active owned non-secret offer matches one of these tokens.
    Tokens(Vec<ClipboardOfferToken>),
}

impl ClearOfferRequest {
    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }

    pub fn push(&mut self, token: Option<ClipboardOfferToken>) {
        match (self, token) {
            (slot, None) => *slot = Self::Any,
            (Self::Any, Some(_)) => {}
            (slot @ Self::None, Some(t)) => *slot = Self::Tokens(vec![t]),
            (Self::Tokens(list), Some(t)) => {
                if !list.contains(&t) {
                    list.push(t);
                }
            }
        }
    }

    pub fn merge(&mut self, other: Self) {
        match other {
            Self::None => {}
            Self::Any => *self = Self::Any,
            Self::Tokens(tokens) => {
                for t in tokens {
                    self.push(Some(t));
                }
            }
        }
    }

    /// Returns `true` when this request would withdraw a pending non-secret offer carrying `token`.
    pub fn matches(&self, token: Option<ClipboardOfferToken>) -> bool {
        let Some(token) = token else { return false };
        match self {
            Self::None => false,
            Self::Any => true,
            Self::Tokens(list) => list.contains(&token),
        }
    }

    /// Visits each withdrawal target (`None` for unconditional owned-offer clear, `Some(t)` for a
    /// specific offer token).
    pub fn for_each(self, mut f: impl FnMut(Option<ClipboardOfferToken>)) {
        match self {
            Self::None => {}
            Self::Any => f(None),
            Self::Tokens(list) => {
                for t in list {
                    f(Some(t));
                }
            }
        }
    }
}

/// Which X11 / Wayland selection a clipboard read targets.
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    Clipboard,
    Primary,
}

/// Decodes raw primary-selection bytes as UTF-8 text (lossily if needed), returning `None` when empty.
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
pub fn decode_primary_text(bytes: Vec<u8>) -> Option<String> {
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

/// Returns whether `mime` represents a plain text clipboard format.
pub fn is_plain_text_mime(value: &str) -> bool {
    mime::is_plain_text(value)
}

/// One-shot callback invoked at most once when another application claims the clipboard, a newer
/// copy supersedes this offer, or the write fails to take ownership.
type LostCallback = Box<dyn FnOnce() + Send + 'static>;

#[derive(Clone)]
pub struct LostNotice {
    cb: Arc<Mutex<Option<LostCallback>>>,
}

impl LostNotice {
    pub fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self { cb: Arc::new(Mutex::new(Some(Box::new(f)))) }
    }

    /// Invokes the callback at most once, isolating panics so clipboard worker threads survive.
    pub fn fire(&self) {
        let cb = lock_unpoisoned(&self.cb).take();
        if let Some(f) = cb {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
        }
    }
}

impl std::fmt::Debug for LostNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let armed = lock_unpoisoned(&self.cb).is_some();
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
/// On macOS, standard MIME types map to native AppKit pasteboard UTIs, custom RFC 6838 MIME types
/// (`type/subtype`, with optional `;param` attributes stripped) map to registered or deterministic
/// dynamic (`dyn.*`) UTIs and map back to lowercase MIME names on read, and reverse-DNS Apple UTIs
/// without `/` (such as `com.example.my-app` or `org.nspasteboard.*`) pass through verbatim.
/// Unmappable or AppKit-refused custom formats are skipped so the remaining formats still copy;
/// writing fails only when no format in the offer can be written.
///
/// Debug output never includes payload bytes.
///
/// ```
/// # use rune_transfer::ClipboardOffer;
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
    url_title: Option<String>,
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
    /// ignored. On macOS, pass either an RFC 6838 `type/subtype` MIME name (mapped to a registered
    /// or `dyn.*` Apple UTI) or a reverse-DNS Apple UTI without `/` (passed through verbatim);
    /// unmappable or refused custom formats are skipped while other formats in the offer still
    /// copy, and the write errors only if zero formats succeed.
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
        let text: String = text.into();
        // Check the cap before copying the bytes into the shared `Arc<[u8]>`.
        if text.len() <= MAX_FORMAT_BYTES {
            let shared: Arc<[u8]> = Arc::from(text.into_bytes());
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

    /// Adds a non-file URL (`https://...`, `mailto:...`, etc.) as `text/uri-list`, mapped to
    /// native URL formats on macOS (`public.url`), Windows (`UniformResourceLocatorW` and
    /// `UniformResourceLocator`), and Linux (`text/uri-list`).
    ///
    /// Adds the sanitized URL as plain UTF-8 text when no plain-text format is already in the
    /// offer. Invalid, local `file://`, or script URLs are ignored.
    pub fn url(self, url: impl AsRef<str>) -> Self {
        self.put_url(url.as_ref(), None)
    }

    /// Like [`Self::url`], attaching an optional display title (`public.url-name` on macOS).
    pub fn url_with_title(self, url: impl AsRef<str>, title: impl AsRef<str>) -> Self {
        self.put_url(url.as_ref(), uri_list::sanitize_url_title(title.as_ref()))
    }

    fn put_url(mut self, url: &str, title: Option<String>) -> Self {
        let Some(clean) = uri_list::sanitize_url(url) else {
            return self;
        };
        let Some(uri_bytes) = uri_list::encode_url(clean) else {
            return self;
        };
        self.insert(MIME_URI_LIST.to_owned(), OfferData::Eager(Arc::from(uri_bytes)));
        self.url_title = title;
        if !self.entries.iter().any(|e| is_plain_text_mime(&e.mime)) {
            let shared: Arc<[u8]> = Arc::from(clean.as_bytes());
            self.insert(MIME_TEXT_UTF8.to_owned(), OfferData::Eager(shared.clone()));
            self.insert(MIME_TEXT_PLAIN.to_owned(), OfferData::Eager(shared));
        }
        self
    }

    /// Optional URL display title attached via [`Self::url_with_title`] or
    /// [`ClipboardContent::with_url_and_title`].
    pub fn url_title(&self) -> Option<&str> {
        self.url_title.as_deref()
    }

    /// Packs every form in `content` (custom MIME types, files, URL, image, HTML, RTF, and plain
    /// text) into one multi-format offer. Explicit custom MIME types keep precedence over derived
    /// forms.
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
        if content.files().is_empty()
            && let Some(url) = content.url()
        {
            if !offer.has_mime(MIME_URI_LIST)
                && let Some(bytes) = uri_list::encode_url(url)
            {
                offer.insert(MIME_URI_LIST.to_owned(), OfferData::Eager(Arc::from(bytes)));
            }
            offer.url_title = content.url_title().map(str::to_owned);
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
        let text = if !content.text().is_empty() {
            Some(content.text())
        } else {
            content.url()
        };
        if let Some(text) = text {
            let shared: Arc<[u8]> = Arc::from(text.as_bytes());
            if !offer.has_mime(MIME_TEXT_UTF8) {
                offer.insert(MIME_TEXT_UTF8.to_owned(), OfferData::Eager(shared.clone()));
            }
            if !offer.has_mime(MIME_TEXT_PLAIN) {
                offer.insert(MIME_TEXT_PLAIN.to_owned(), OfferData::Eager(shared));
            }
        } else if offer.is_empty() {
            let shared: Arc<[u8]> = Arc::from(&[][..]);
            offer.insert(MIME_TEXT_UTF8.to_owned(), OfferData::Eager(shared.clone()));
            offer.insert(MIME_TEXT_PLAIN.to_owned(), OfferData::Eager(shared));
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
    pub fn format_names(&self) -> Vec<String> {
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
        let matched = self::mime::match_offered(self.entries.iter().map(|e| e.mime.as_str()), mime)?;
        self.entries.iter().find(|e| e.mime == matched)?.data.resolve()
    }

    /// Resolves plain UTF-8 text if any plain text form is present.
    pub fn resolve_text(&self) -> Option<String> {
        self.resolve(MIME_TEXT_UTF8).and_then(|b| String::from_utf8(b).ok())
    }

    /// Takes the ownership-loss callback out of this offer.
    pub fn take_lost_notice(&mut self) -> Option<LostNotice> {
        self.on_lost.take()
    }

    /// Fires the ownership-loss callback if armed.
    pub fn fire_lost(&self) {
        if let Some(notice) = &self.on_lost {
            notice.fire();
        }
    }

    /// Materializes a [`ClipboardContent`] projection of this offer for platforms and memory
    /// clipboards that inspect standard forms alongside custom MIME types.
    pub fn to_content(&self) -> ClipboardContent {
        let resolved_text = self.resolve_text();
        let mut content = ClipboardContent::new(resolved_text.as_deref().unwrap_or_default());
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
            } else if let Some(url) = uri_list::parse_first_url(&uris) {
                content = content.with_url_only(url, self.url_title.clone());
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
        let content = content.with_offered_types(self.format_names());
        if resolved_text.is_none() && !content.is_rich() && !content.offered_types().is_empty() {
            content.into_offered_only()
        } else {
            content
        }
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
///
/// Relative paths are made absolute first; `uri_list::encode` is the shared codec every clipboard,
/// drag and drop, and X11 drag source writes through.
pub fn uri_list_from_paths(paths: &[PathBuf]) -> Vec<u8> {
    let absolute: Vec<PathBuf> = paths.iter().filter_map(|path| std::path::absolute(path).ok()).collect();
    uri_list::encode(&absolute)
}

/// Parses an RFC 2483 `text/uri-list` into local [`PathBuf`]s.
pub fn parse_uri_list_paths(bytes: &[u8]) -> Vec<PathBuf> {
    uri_list::parse(bytes)
}

/// Chooses the best advertised MIME type from `offered` for `requested`.
///
/// Exact match wins first. When requesting a plain text MIME, falls back through the shared
/// UTF-8 text aliases and then the remaining X11 text targets (`clipboard::mime`).
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
pub fn match_mime<'a>(offered: &'a [String], requested: &str) -> Option<&'a str> {
    mime::match_offered(offered.iter().map(String::as_str), requested)
}

/// Reads the first advertised MIME matching `requested` in [`match_mime`] preference order that
/// returns `Some(bytes)`, preserving exact offered target casing (X11 atoms are case-sensitive)
/// and deduplicating exact strings so each offered target is queried at most once.
///
/// Only canonical plain-text requests (`text/plain` or `text/plain;charset=utf-8`) fall back
/// across multiple advertised aliases; explicit targets such as `STRING`, `TEXT`, or
/// `UTF8_STRING` query only the exact requested target so callers never receive differently
/// encoded raw bytes on refusal.
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
pub(super) fn read_matching_mime(
    offered: &[String],
    requested: &str,
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let canonical_plain = requested.eq_ignore_ascii_case(MIME_TEXT_UTF8)
        || requested.eq_ignore_ascii_case(MIME_TEXT_PLAIN);
    if !canonical_plain {
        return offered.iter().any(|m| m == requested).then(|| read(requested)).flatten();
    }
    let mut tried: Vec<&str> = Vec::new();
    while let Some(matched) = mime::match_offered(
        offered.iter().map(String::as_str).filter(|m| !tried.contains(m)),
        requested,
    ) {
        if let Some(bytes) = read(matched) {
            return Some(bytes);
        }
        tried.push(matched);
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
        ["UTF8_STRING", MIME_TEXT_UTF8, MIME_TEXT_PLAIN, "STRING", "TEXT"]
            .into_iter()
            .find_map(|probe| {
                read_matched(MIME_TEXT_UTF8, probe).and_then(|b| String::from_utf8(b).ok())
            })
            .map(rune_core::zeroize::Zeroizing::new)
    } else {
        read_matching_mime(&offered, MIME_TEXT_UTF8, |matched| {
            read_matched(MIME_TEXT_UTF8, matched)
        })
        .and_then(|b| String::from_utf8(b).ok())
        .map(rune_core::zeroize::Zeroizing::new)
    };
    let html = (!offered.is_empty())
        .then(|| match_mime(&offered, MIME_HTML))
        .flatten()
        .and_then(|matched| read_matched(MIME_HTML, matched))
        .and_then(|b| String::from_utf8(b).ok());
    let image = if all && !offered.is_empty() {
        const MIME_BMP: &str = "image/bmp";
        match_mime(&offered, MIME_PNG)
            .and_then(|matched| read_matched(MIME_PNG, matched))
            .and_then(decode_offered_image)
            .or_else(|| {
                match_mime(&offered, MIME_BMP)
                    .and_then(|matched| read_matched(MIME_BMP, matched))
                    .and_then(decode_offered_image)
            })
    } else {
        None
    };
    let (files, url) = (all && !offered.is_empty())
        .then(|| match_mime(&offered, MIME_URI_LIST))
        .flatten()
        .and_then(|matched| read_matched(MIME_URI_LIST, matched))
        .map(|b| {
            let paths = uri_list::parse(&b);
            let url = paths.is_empty().then(|| uri_list::parse_first_url(&b)).flatten();
            (paths, url)
        })
        .unwrap_or_default();
    let offered_types = if all { offered } else { Vec::new() };
    ClipboardContent::from_read_forms(ReadForms {
        text,
        html,
        image,
        files,
        url,
        offered_types,
        ..ReadForms::default()
    })
}

/// Decodes bytes advertised under `image/png` (or a fallback `image/bmp` target): keeps valid PNG
/// bytes untouched, and converts non-PNG raster bytes (such as BMP served under `image/png` by
/// Linux apps like WeChat) to upright straight-alpha sRGB PNG through `rune-image` using its
/// enabled codecs and default [`rune_image::ImageLimits`] (8192 px/side, 64 MP, 256 MiB).
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
pub(super) fn decode_offered_image(bytes: Vec<u8>) -> Option<ClipboardImage> {
    if bytes.is_empty() || bytes.len() > super::MAX_IMAGE_BYTES {
        return None;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ClipboardImage::from_png(bytes);
    }
    #[cfg(any(
        all(test, not(target_arch = "wasm32")),
        all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
    ))]
    {
        let (w, h, rgba) = rune_image::raster_rgba_contain(
            &bytes,
            u32::MAX,
            u32::MAX,
            rune_image::ImageLimits::new(),
        )
        .ok()?;
        drop(bytes);
        ClipboardImage::from_rgba(w, h, &rgba)
    }
    #[cfg(not(any(
        all(test, not(target_arch = "wasm32")),
        all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
    )))]
    {
        None
    }
}

/// Deduplicates and filters a list of advertised MIME type names while preserving first-seen order.
#[cfg_attr(any(target_arch = "wasm32", target_os = "android"), allow(dead_code))]
pub fn normalize_offered_types(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let iter = raw.into_iter();
    let mut out = Vec::with_capacity(iter.size_hint().0);
    for mime in iter {
        if !mime.is_empty() && !out.contains(&mime) {
            out.push(mime);
        }
    }
    out
}
