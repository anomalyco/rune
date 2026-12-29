#![forbid(unsafe_code)]

//! What a copy writes and a paste reads: [`ClipboardContent`] and its [`ClipboardImage`].
use std::path::PathBuf;
use std::sync::Arc;

use rune_core::Wiped;
use rune_core::zeroize::Zeroizing;
use super::{WebFile, sanitize_html};

/// What a copy puts on the clipboard, or what a paste found there: plain text, and optionally
/// HTML, RTF, an image and files. Debug output never includes its contents.
///
/// ```
/// # use rune_transfer::clipboard::ClipboardContent;
/// let content = ClipboardContent::new("Hello world").with_html("<b>Hello</b> world");
/// assert_eq!(content.html(), Some("<b>Hello</b> world"));
/// ```
///
/// The text may be empty when another form carries the content: a copied image or file list
/// needs no text, and an empty text isn't written beside it. Plain fields and text `on_paste`
/// handlers don't receive such a paste; hooks that take every form do.
///
/// Read from the clipboard, `html` has had scripts and other active content removed
/// ([`sanitize_html`]), and on macOS holds RTF converted to HTML when the source offered only
/// RTF. It's still untrusted input from another app: parse it into your model, don't render it
/// in a web view as is. `rtf` is passed through untouched.
#[derive(Clone, Default)]
struct ClipboardExtras {
    html: Option<Wiped>,
    rtf: Option<Wiped>,
    image: Option<ClipboardImage>,
    files: Vec<PathBuf>,
    url: Option<Wiped>,
    url_title: Option<Wiped>,
    web_files: Vec<WebFile>,
    custom: Vec<(String, Arc<[u8]>)>,
    offered_types: Vec<String>,
    own_pills: bool,
    /// True when the clipboard advertised types (`offered_types`) without any decoded form
    /// (not even empty plain text). Keeps `has_plain()` false and `text_forms()` returning
    /// `None` while `is_empty()` remains true.
    offered_only: bool,
}

#[derive(Clone, Default)]
struct ExtrasSlot(Option<Box<ClipboardExtras>>);

const _: () = assert!(std::mem::size_of::<ExtrasSlot>() == std::mem::size_of::<Option<Box<ClipboardExtras>>>());

impl ExtrasSlot {
    #[inline(always)]
    fn as_deref(&self) -> Option<&ClipboardExtras> {
        self.0.as_deref()
    }

    #[inline(always)]
    fn as_deref_mut(&mut self) -> Option<&mut ClipboardExtras> {
        self.0.as_deref_mut()
    }

    #[inline(always)]
    fn get_or_insert_with(&mut self, f: impl FnOnce() -> Box<ClipboardExtras>) -> &mut Box<ClipboardExtras> {
        self.0.get_or_insert_with(f)
    }
}

#[cold]
#[inline(never)]
fn drop_extras(extras: Box<ClipboardExtras>) {
    drop(extras);
}

impl Drop for ExtrasSlot {
    #[inline]
    fn drop(&mut self) {
        if let Some(extras) = self.0.take() {
            drop_extras(extras);
        }
    }
}

#[derive(Clone, Default)]
pub struct ClipboardContent {
    // Wiped as they go, eight bytes a write: a 1.7 MB paste's text is gone in a tenth of a
    // millisecond, where `Zeroizing`'s byte at a time took most of one in the paste's frame.
    pub(super) text: Wiped,
    // Cold rich/metadata tail boxed lazily so plain-text copy/paste allocates nothing and
    // `ClipboardContent` stays 32 B inline inside `Action` / `ActionQueue`.
    // Wrapped in `ExtrasSlot` (instead of `impl Drop for ClipboardContent`) so `text` stays
    // wiped first in declaration order before `extras` drops.
    extras: ExtrasSlot,
}
impl PartialEq for ClipboardContent {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.html() == other.html()
            && self.rtf() == other.rtf()
            && self.image() == other.image()
            && self.files() == other.files()
            && self.url() == other.url()
            && self.url_title() == other.url_title()
            && self.web_files() == other.web_files()
            && self.custom_slice() == other.custom_slice()
    }
}
impl Eq for ClipboardContent {}

/// Raw clipboard forms as a backend read them, before the size caps and image validation.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Default)]
pub struct ReadForms {
    pub text: Option<Zeroizing<String>>,
    pub html: Option<String>,
    pub rtf: Option<String>,
    /// PNG bytes as the clipboard held them, validated to [`MAX_IMAGE_BYTES`].
    pub png: Option<Vec<u8>>,
    /// An image a backend already decoded and validated, used as is (macOS keeps the
    /// [`ClipboardImage`] its pasteboard read produced instead of copying its PNG).
    pub image: Option<ClipboardImage>,
    pub files: Vec<PathBuf>,
    pub url: Option<String>,
    pub url_title: Option<String>,
    pub offered_types: Vec<String>,
}

impl ClipboardContent {
    /// Plain text, the form every app can paste. Empty when only other forms carry content.
    pub fn new(text: impl Into<String>) -> Self { Self { text: Wiped(text.into()), ..Self::default() } }
    /// Assembles clipboard content from raw forms, enforcing [`MAX_RICH_BYTES`](super::html::MAX_RICH_BYTES)
    /// for HTML and RTF and [`MAX_IMAGE_BYTES`] for a PNG image in one place.
    ///
    /// `None` when the backend read no form and received no `offered_types`; an empty text is
    /// still a form. When only `offered_types` is non-empty, returns an empty content carrying
    /// those advertised types with `has_plain() == false` and `text_forms() == None`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn from_read_forms(forms: ReadForms) -> Option<Self> {
        let ReadForms { text, html, rtf, png, image, files, url, url_title, offered_types } = forms;
        let html = html.filter(|h| !h.is_empty() && h.len() <= super::html::MAX_RICH_BYTES);
        let rtf = rtf.filter(|r| !r.is_empty() && r.len() <= super::html::MAX_RICH_BYTES);
        let image = image.or_else(|| png.and_then(ClipboardImage::from_png));
        let url = url
            .as_deref()
            .and_then(super::uri_list::sanitize_url)
            .map(str::to_owned);
        let url_title = url
            .as_ref()
            .and_then(|_| url_title.as_deref().and_then(super::uri_list::sanitize_url_title));
        if text.is_none()
            && html.is_none()
            && rtf.is_none()
            && image.is_none()
            && files.is_empty()
            && url.is_none()
        {
            return (!offered_types.is_empty())
                .then(|| Self::default().with_offered_types(offered_types).into_offered_only());
        }
        let mut content = Self::from(text.unwrap_or_default()).with_files(files);
        if let Some(html) = html { content = content.with_html(html); }
        if let Some(rtf) = rtf { content = content.with_rtf(rtf); }
        if let Some(image) = image { content = content.with_image(image); }
        if let Some(url) = url { content = content.with_url_only(url, url_title); }
        Some(content.with_offered_types(offered_types))
    }
    #[cold]
    #[inline(never)]
    fn alloc_extras() -> Box<ClipboardExtras> { Box::default() }
    #[inline]
    fn extras_mut(&mut self) -> &mut ClipboardExtras {
        self.extras.get_or_insert_with(Self::alloc_extras)
    }
    #[inline]
    fn custom_slice(&self) -> &[(String, Arc<[u8]>)] {
        self.extras.as_deref().map_or(&[], |e| e.custom.as_slice())
    }
    #[inline]
    fn offered_only(&self) -> bool {
        self.extras.as_deref().is_some_and(|e| e.offered_only)
    }
    /// Adds an HTML form (a fragment or a document), for apps that paste formatted text.
    pub fn with_html(mut self, html: impl Into<String>) -> Self { self.extras_mut().html = Some(Wiped(html.into())); self }
    /// Adds an RTF form, for apps that read RTF but not HTML.
    pub fn with_rtf(mut self, rtf: impl Into<String>) -> Self { self.extras_mut().rtf = Some(Wiped(rtf.into())); self }
    /// Adds an image. macOS writes it as PNG and TIFF beside the other forms; Windows and Linux
    /// write it alone (see `Tx::copy_rich`); the web as PNG.
    pub fn with_image(mut self, image: ClipboardImage) -> Self { self.extras_mut().image = Some(image); self }
    /// Adds files, so a paste into a file manager copies them. macOS writes one file URL item
    /// per file; Linux and Windows write them alongside any other forms; the web skips them.
    /// Paths should be absolute.
    pub fn with_files(mut self, files: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut iter = files.into_iter().peekable();
        if iter.peek().is_some() {
            self.extras_mut().files.extend(iter);
        }
        self
    }
    /// Adds a non-file URL (`https://...`, `mailto:...`, etc.), written in the OS's native URL
    /// format (`public.url` on macOS, `UniformResourceLocatorW` and `UniformResourceLocator` on
    /// Windows, `text/uri-list` on Linux).
    ///
    /// When plain text is empty, populates it with the sanitized URL so plain-text paste targets
    /// still receive the link string. Invalid, local `file://`, or script URLs are ignored.
    pub fn with_url(mut self, url: impl AsRef<str>) -> Self {
        if let Some(clean) = super::uri_list::sanitize_url(url.as_ref()) {
            let owned = clean.to_owned();
            if self.text.is_empty() {
                self.text = Wiped(owned.clone());
            }
            let extras = self.extras_mut();
            extras.url = Some(Wiped(owned));
            extras.url_title = None;
        }
        self
    }
    /// Like [`Self::with_url`], with an optional display title (`public.url-name` on macOS).
    pub fn with_url_and_title(mut self, url: impl AsRef<str>, title: impl AsRef<str>) -> Self {
        if let Some(clean) = super::uri_list::sanitize_url(url.as_ref()) {
            let owned = clean.to_owned();
            if self.text.is_empty() {
                self.text = Wiped(owned.clone());
            }
            let title = super::uri_list::sanitize_url_title(title.as_ref()).map(Wiped);
            let extras = self.extras_mut();
            extras.url = Some(Wiped(owned));
            extras.url_title = title;
        }
        self
    }
    pub(super) fn with_url_only(mut self, url: String, title: Option<String>) -> Self {
        let extras = self.extras_mut();
        extras.url = Some(Wiped(url));
        extras.url_title = title.map(Wiped);
        self
    }
    /// Adds or replaces an arbitrary MIME type (for example `x-special/gnome-copied-files` or
    /// `application/x-my-app`) written beside the other forms in one copy.
    ///
    /// Invalid MIME names (empty, >255 bytes, containing whitespace or control characters) and
    /// payloads exceeding [`MAX_FORMAT_BYTES`](super::MAX_FORMAT_BYTES) are ignored.
    #[inline]
    pub fn with_type(mut self, mime: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        self.put_custom_type(mime.into(), bytes.into());
        self
    }
    /// Non-generic body of [`Self::with_type`], so each `mime`/`bytes` type pair instantiates
    /// only the two conversions above.
    fn put_custom_type(&mut self, mime: String, bytes: Vec<u8>) {
        if super::offer::is_valid_mime(&mime) && bytes.len() <= super::offer::MAX_FORMAT_BYTES {
            let arc: Arc<[u8]> = Arc::from(bytes);
            let custom = &mut self.extras_mut().custom;
            if let Some(existing) = custom.iter_mut().find(|(m, _)| m == &mime) {
                existing.1 = arc;
            } else {
                custom.push((mime, arc));
            }
        }
    }
    /// Raw bytes for a custom MIME type stored on this clipboard content, if present.
    pub fn custom_type(&self, mime: &str) -> Option<&[u8]> {
        self.custom_slice().iter().find(|(m, _)| m == mime).map(|(_, b)| b.as_ref())
    }
    /// All custom `(mime, bytes)` pairs attached to this clipboard content, in insertion order.
    pub fn custom_types(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.custom_slice().iter().map(|(m, b)| (m.as_str(), b.as_ref()))
    }
    /// MIME types advertised by the OS clipboard when this content was read (empty when unknown).
    pub fn offered_types(&self) -> &[String] {
        self.extras.as_deref().map_or(&[], |e| e.offered_types.as_slice())
    }
    pub fn with_offered_types(mut self, types: Vec<String>) -> Self {
        if types.is_empty() {
            if let Some(extras) = self.extras.as_deref_mut() {
                extras.offered_types.clear();
            }
        } else {
            self.extras_mut().offered_types = types;
        }
        self
    }
    pub fn into_offered_only(mut self) -> Self {
        self.extras_mut().offered_only = true;
        self
    }
    pub fn text(&self) -> &str { &self.text }
    pub fn html(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.html.as_deref()).map(String::as_str)
    }
    pub fn rtf(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.rtf.as_deref()).map(String::as_str)
    }
    /// The image on the clipboard, as PNG. Only pastes to a hook carry one: a field's
    /// `on_input_paste`, a root `on_paste_content` or `Tx::read_clipboard`.
    pub fn image(&self) -> Option<&ClipboardImage> {
        self.extras.as_deref().and_then(|e| e.image.as_ref())
    }
    /// The files on the clipboard. Like the image, only pastes to a hook carry them.
    pub fn files(&self) -> &[PathBuf] {
        self.extras.as_deref().map_or(&[], |e| e.files.as_slice())
    }
    /// The non-file URL on the clipboard (`public.url` on macOS, `UniformResourceLocatorW` /
    /// `UniformResourceLocator` on Windows, non-`file://` `text/uri-list` on Linux), if any.
    /// Like images and files, only pastes to a hook or `Tx::read_clipboard` carry it.
    pub fn url(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.url.as_deref()).map(String::as_str)
    }
    /// Optional display title accompanying [`Self::url`] (`public.url-name` on macOS), if any.
    pub fn url_title(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.url_title.as_deref()).map(String::as_str)
    }
    /// The browser files a paste or drop on the web offered the focused field, at most
    /// [`MAX_WEB_FILES`](super::MAX_WEB_FILES), with no paths and no bytes read: call
    /// `WebFile::read` (wasm32) for the ones the app takes. Like the image, only hooks hear them (a
    /// field's `on_input_paste` or a root `on_paste_content`; never a password field). Some
    /// files come twice: a pasted or dropped raster image is also the [`image`](Self::image), and the
    /// contents of a dropped text file of at most 1 MiB are also the [`text`](Self::text).
    /// Always empty on native platforms.
    pub fn web_files(&self) -> &[WebFile] {
        self.extras.as_deref().map_or(&[], |e| e.web_files.as_slice())
    }
    #[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
    pub fn with_web_files(mut self, files: Vec<WebFile>) -> Self {
        if !files.is_empty() {
            self.extras_mut().web_files.extend(files);
        }
        self
    }
    /// HTML, RTF, an image, files, a URL, or custom MIME forms beside the text.
    pub fn is_rich(&self) -> bool {
        self.extras.as_deref().is_some_and(|e| {
            e.html.is_some()
                || e.rtf.is_some()
                || e.image.is_some()
                || !e.files.is_empty()
                || e.url.is_some()
                || !e.web_files.is_empty()
                || !e.custom.is_empty()
        })
    }
    /// No text and no other form.
    pub fn is_empty(&self) -> bool { self.text.is_empty() && !self.is_rich() }
    /// Content from another app: its HTML sanitised.
    pub fn untrusted(mut self) -> Self {
        if let Some(html) = self.extras.as_deref_mut().and_then(|e| e.html.as_mut()) {
            *html = Wiped(sanitize_html(html));
        }
        self
    }
    /// Whether this clipboard read carries `<span data-pill="…">` HTML that this app itself
    /// wrote on its last copy, verified against the clipboard revision and plain-text
    /// fingerprint. Returns `false` for HTML written by another application or after the
    /// clipboard has changed, so an `El::on_input_paste` hook can
    /// tell its own rich pill copy apart from external HTML.
    ///
    /// ```
    /// # use rune_transfer::clipboard::ClipboardContent;
    /// let external = ClipboardContent::new("@ada")
    ///     .with_html(r#"<span data-pill="u:1">@ada</span>"#);
    /// assert!(!external.has_own_pills());
    /// ```
    pub fn has_own_pills(&self) -> bool {
        self.extras.as_deref().is_some_and(|e| e.own_pills)
    }
    /// Marks clipboard content as carrying this app's verified pill copy (used on wasm32).
    pub fn mark_own_pills(&mut self) { self.extras_mut().own_pills = true; }
    /// Text, HTML and RTF only, for a rich text target: no image or files to decode or list.
    /// None when the image or files were all it had, so a paste of them alone changes nothing;
    /// genuinely empty text stays.
    #[doc(hidden)]
    pub fn text_forms(mut self) -> Option<Self> {
        if self.offered_only() && !self.is_rich() {
            return None;
        }
        let had = !self.is_empty();
        if let Some(extras) = self.extras.as_deref_mut() {
            extras.image = None;
            extras.files.clear();
            extras.url = None;
            extras.url_title = None;
            extras.web_files.clear();
            extras.custom.clear();
        }
        (!had || !self.is_empty()).then_some(self)
    }
    /// Plain consumers (a field without an `on_input_paste`, a text `on_paste`) take it: it
    /// has text, or nothing else (excluding offered-types-only reads that decoded no text form).
    /// Rich-only content (an HTML clipboard with no plain text) reaches only rich hooks, as before
    /// it reached no one.
    pub fn has_plain(&self) -> bool {
        !self.offered_only() && (!self.text.is_empty() || !self.is_rich())
    }
}
impl From<String> for ClipboardContent {
    fn from(text: String) -> Self { Self::new(text) }
}
impl From<&str> for ClipboardContent {
    fn from(text: &str) -> Self { Self::new(text) }
}
impl From<Zeroizing<String>> for ClipboardContent {
    fn from(mut text: Zeroizing<String>) -> Self { Self { text: Wiped(std::mem::take(&mut *text)), ..Self::default() } }
}
impl std::fmt::Debug for ClipboardContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ex = self.extras.as_deref();
        f.debug_struct("ClipboardContent")
            .field("text", &self.text.len())
            .field("html", &ex.and_then(|e| e.html.as_ref()).map(|h| h.len()))
            .field("rtf", &ex.and_then(|e| e.rtf.as_ref()).map(|r| r.len()))
            .field("image", &ex.and_then(|e| e.image.as_ref()))
            .field("files", &ex.map_or(0, |e| e.files.len()))
            .field("url", &ex.and_then(|e| e.url.as_ref()).map(|u| u.len()))
            .field("web_files", &ex.map_or(0, |e| e.web_files.len()))
            .field("custom", &ex.map_or(0, |e| e.custom.len()))
            .finish()
    }
}

/// The largest image a paste carries, as PNG. A bigger one is left out, and the paste
/// carries the clipboard's other forms.
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// The most pixels a pasted image may have (64 MP, e.g. an 8K screenshot: 256 MiB of RGBA).
const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;

pub fn valid_image_size(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

/// Classification of a candidate PNG buffer's header without allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PngHeader {
    /// Valid PNG signature + `IHDR` within [`MAX_IMAGE_BYTES`] and [`valid_image_size`].
    Valid((u32, u32)),
    /// PNG signature + `IHDR` present, but byte length or pixel dimensions exceed limits.
    Oversized,
    /// Missing PNG signature / `IHDR` (for example JPEG bytes placed under `public.png`).
    NotPng,
}

/// Inspects `png` for a PNG signature + `IHDR` chunk and validates [`MAX_IMAGE_BYTES`] and
/// [`valid_image_size`] without allocating.
pub(crate) fn inspect_png_header(png: &[u8]) -> PngHeader {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return PngHeader::NotPng;
    }
    if png.len() > MAX_IMAGE_BYTES {
        return PngHeader::Oversized;
    }
    let be = |at: usize| u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]);
    let size = (be(16), be(20));
    if valid_image_size(size.0, size.1) {
        PngHeader::Valid(size)
    } else {
        PngHeader::Oversized
    }
}

/// An image as PNG bytes: one to copy, or one a paste found in whatever form the clipboard held
/// it (TIFF on macOS, a DIB on Windows). Cheap to clone. Debug output shows only its size.
///
/// ```
/// # use rune_transfer::clipboard::{ClipboardContent, ClipboardImage};
/// # let png = [&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], &[0, 0, 0, 2, 0, 0, 0, 3]].concat();
/// let image = ClipboardImage::from_png(png).unwrap();
/// assert_eq!(image.size(), (2, 3));
/// let content = ClipboardContent::new("").with_image(image);
/// assert!(content.image().is_some_and(|i| i.png().starts_with(b"\x89PNG")));
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct ClipboardImage { png: Arc<[u8]>, size: (u32, u32) }
impl ClipboardImage {
    /// PNG bytes, or `None` when they don't start with a PNG header or pass
    /// [`MAX_IMAGE_BYTES`].
    pub fn from_png(png: impl Into<Arc<[u8]>>) -> Option<Self> {
        let png = png.into();
        match inspect_png_header(&png) {
            PngHeader::Valid(size) => Some(Self { png, size }),
            PngHeader::Oversized | PngHeader::NotPng => None,
        }
    }
    /// Like [`Self::from_png`], checking the PNG header before allocating an `Arc<[u8]>` copy.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn from_png_slice(bytes: &[u8]) -> Option<Self> {
        match inspect_png_header(bytes) {
            PngHeader::Valid(size) => Some(Self { png: Arc::from(bytes), size }),
            PngHeader::Oversized | PngHeader::NotPng => None,
        }
    }
    /// Straight-alpha sRGB RGBA8 pixels (`width * height * 4` bytes, rows top first), encoded
    /// synchronously as PNG on the calling thread (required because [`Self::png`] is
    /// synchronous; large images can take seconds—e.g. ~3.3 s for a 4000×3000 photo). Returns
    /// `None` when the length doesn't match, a side is zero, the image passes 64 megapixels, or
    /// its PNG passes [`MAX_IMAGE_BYTES`]. To copy an image an `ImageCache`
    /// decoded without blocking the event thread, use `Tx::copy_image`
    /// or `Tx::copy_image_then` instead.
    ///
    /// ```
    /// # use rune_transfer::clipboard::ClipboardImage;
    /// let image = ClipboardImage::from_rgba(2, 1, &[255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
    /// assert_eq!(image.size(), (2, 1));
    /// assert!(ClipboardImage::from_rgba(2, 2, &[0; 4]).is_none());
    /// ```
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        if !valid_image_size(width, height) { return None; }
        Self::from_png(crate::drag_out::encode_png(width, height, rgba)?)
    }
    /// Decodes the PNG to 8-bit RGBA, for clipboards that take pixels.
    #[cfg(all(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), feature = "png"))]
    pub fn to_rgba(&self) -> Option<rune_image::RgbaImage> {
        rune_image::png_rgba8(&self.png).ok()
    }
    /// The PNG file's bytes, ready to save, upload or decode.
    pub fn png(&self) -> &[u8] { &self.png }
    /// Width and height in pixels, from the PNG header.
    pub fn size(&self) -> (u32, u32) { self.size }
}
impl std::fmt::Debug for ClipboardImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardImage").field("size", &self.size).field("bytes", &self.png.len()).finish()
    }
}

/// Why `Tx::copy_then` or
/// `Tx::copy_rich_then` did not put its content on the clipboard.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyError {
    /// A newer clipboard write (from this app or another) superseded this copy before it
    /// wrote to the clipboard.
    Superseded,
    /// The OS or browser clipboard rejected or could not perform the write.
    Failed(String),
}

impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Superseded => f.write_str("copy superseded by a newer clipboard write"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for CopyError {}

impl From<CopyError> for CopyImageError {
    fn from(err: CopyError) -> Self {
        match err {
            CopyError::Superseded => Self::Superseded,
            CopyError::Failed(msg) => Self::Failed(msg),
        }
    }
}

/// Why `Tx::copy_image` or
/// `Tx::copy_image_then` did not put the image on the clipboard.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyImageError {
    /// The image has not finished decoding yet.
    NotReady,
    /// Decoding the image failed.
    DecodeFailed(rune_image::ImageError),
    /// The image exceeded 64 megapixels or its encoded PNG exceeded [`MAX_IMAGE_BYTES`].
    TooLarge,
    /// A newer clipboard write (from this app or another) superseded this copy before it
    /// wrote to the clipboard.
    Superseded,
    /// The OS or browser clipboard rejected or could not perform the write.
    Failed(String),
}

impl std::fmt::Display for CopyImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotReady => f.write_str("image is still decoding"),
            Self::DecodeFailed(err) => write!(f, "image failed to decode: {err}"),
            Self::TooLarge => f.write_str("image exceeds clipboard size limits"),
            Self::Superseded => f.write_str("copy superseded by a newer clipboard write"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for CopyImageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::DecodeFailed(err) => Some(err),
            _ => None,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<ClipboardContent>() == 32);
    assert!(std::mem::size_of::<CopyError>() <= 32);
    assert!(std::mem::size_of::<CopyImageError>() == 32);
};
