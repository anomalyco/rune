//! Dragging data out of a window into other apps: an OS drag source.
//!
//! An element marked `El::drag_out` starts a system drag session once the pointer
//! travels [`DRAG_THRESHOLD`] points from the press. The session carries a [`DragItem`] (file
//! URLs, PNG data, plain text) and shows a [`DragImage`], by default a snapshot of the element
//! as the window last drew it, starting exactly over the element. `El::on_drag_start`
//! and `El::on_drag_end` bracket the session, so the app can style the source while
//! it's dragged; [`DragOutcome`] says how the drop ended. Rune windows take no drops from their
//! own app's drags unless [`DragItem::within_app`] says so, so a drag let go over the app ends
//! [`DragOutcome::NotAccepted`] (or [`DragOutcome::Cancelled`] where the platform does not
//! distinguish an unaccepted drop from Escape) and the image slides back.
//!
//! macOS runs the session with `NSDraggingSource`, iOS with `UIDragInteraction`, Windows with
//! OLE's `DoDragDrop` and the shell's drag image (`windows`), Wayland with `wl_data_source`
//! sharing `platform::wayland::drop`'s per-display `wl_data_device`
//! (`platform::wayland::drag_source`), and X11 (with the `x11` feature) with XDND v5 over
//! `x11rb` (`platform::x11::drag_source`).
//!
//! Windows start the session from the mouse-dragged event AppKit is delivering. Overlay panels
//! track the pointer by polling, so there may be no such event; the overlay then builds a
//! dragged event at the current mouse location. Both paths have GUI tests on a real desktop
//! (`tests/macos_harness/macos_drag_out.rs`, and `tests/macos_harness/macos_overlay_drag_out.rs` for a non-activating
//! overlay that takes input only on its hit regions).

use rune_core::color::Color;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod macos;
#[doc(hidden)]
pub mod promise;
#[cfg(target_os = "windows")]
mod ole_com;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod windows;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use windows::populate_data_object;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod windows_promise;
pub use promise::PromisedFile;
mod lazy;
pub use lazy::LazyDragData;
#[doc(hidden)]
pub use lazy::CustomDataRef;
use lazy::{CustomData, EagerCustomIter};
mod png_enc;
#[doc(hidden)]
pub use png_enc::{encode_png, encode_png_stored};
mod drag_image;
#[doc(hidden)]
pub use drag_image::DeferredDragImage;
pub use drag_image::{DragImage, DragImageEl};
#[cfg(test)]
use drag_image::Placement;
mod operation;
pub use operation::{DragOperation, DragOperations};

/// Whether a host window on this platform starts OS drag sessions (`wayland` selects Linux
/// Wayland `wl_data_source`; non-Wayland desktop Unix uses X11 XDND v5 when built with `x11`).
#[cfg(not(target_arch = "wasm32"))]
pub const fn supported(wayland: bool) -> bool {
    cfg!(any(target_os = "macos", target_os = "ios", target_os = "windows"))
        || (cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))
            && (wayland || cfg!(feature = "x11")))
}

/// Whether a native overlay starts OS drag sessions on this platform (macOS panels, Windows
/// overlays, Linux Wayland layer-shell surfaces, and Linux X11 overlay windows).
#[cfg(not(target_arch = "wasm32"))]
pub const fn supported_overlay() -> bool {
    cfg!(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android")),
    ))
}

/// Whether an overlay backed by a specific native surface kind starts OS drag sessions.
///
/// XWayland overlays and Wayland toplevel fallbacks keep ignoring `drag_out`; Wayland
/// layer-shell surfaces drive `wl_data_source` directly, and X11 overlay windows use XDND v5
/// when built with `x11`.
#[cfg(not(target_arch = "wasm32"))]
pub const fn supported_overlay_backing(
    wayland_layer: bool,
    xwayland: bool,
    wayland_toplevel: bool,
) -> bool {
    if xwayland || wayland_toplevel {
        return false;
    }
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        return true;
    }
    cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))
        && (wayland_layer || cfg!(feature = "x11"))
}

/// Pointer travel (points, straight-line) from the press before a drag session starts.
/// AppKit views commonly use 4; GTK's default is 8; Windows' `SM_CXDRAG` is 4 pixels.
pub const DRAG_THRESHOLD: f32 = if cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))) { 8.0 } else { 4.0 };

/// Maximum total byte size across all custom MIME entries on one [`DragItem`] (32 MiB, matching
/// [`crate::clipboard::MAX_IMAGE_BYTES`]).
pub const MAX_CUSTOM_DATA_BYTES: usize = 32 * 1024 * 1024;

/// Maximum number of distinct custom MIME entries on one [`DragItem`].
pub const MAX_CUSTOM_DATA_ENTRIES: usize = 64;

/// Why [`DragItem::try_insert_data`] rejected a custom MIME entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DragDataError {
    /// The MIME string was empty, longer than 255 bytes, contained non-ASCII, NUL, or control
    /// bytes, or had leading or trailing ASCII spaces.
    InvalidMime,
    /// Adding a new distinct MIME type would exceed [`MAX_CUSTOM_DATA_ENTRIES`].
    TooManyEntries {
        /// Maximum distinct custom MIME entries allowed on one [`DragItem`].
        limit: usize,
    },
    /// Storing the payload would push the combined custom-data size past
    /// [`MAX_CUSTOM_DATA_BYTES`].
    TooLarge {
        /// Byte length of the rejected payload.
        len: usize,
        /// Combined bytes already held by other custom entries, excluding any entry being
        /// replaced.
        used: usize,
        /// Maximum combined custom-data bytes allowed on one [`DragItem`].
        limit: usize,
    },
}

impl std::fmt::Display for DragDataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::InvalidMime => f.write_str("invalid custom drag MIME type"),
            Self::TooManyEntries { limit } => {
                write!(f, "custom drag MIME entry limit ({limit}) reached")
            }
            Self::TooLarge { len, used, limit } => write!(
                f,
                "custom drag MIME payload of {len} bytes exceeds remaining budget ({used}/{limit} bytes used)"
            ),
        }
    }
}

impl std::error::Error for DragDataError {}

/// Whether a pointer that went down at `from` and is now at `to` has travelled past
/// `threshold` points. `El::drag_threshold` sets it per element.
pub fn past_threshold(from: (f32, f32), to: (f32, f32), threshold: f32) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    dx * dx + dy * dy > threshold * threshold
}

/// What a drag carries to another app: any of file URLs, PNG data, plain text, and custom MIME
/// byte entries, plus the picture shown under the pointer.
///
/// ```
/// # use rune_transfer::drag_out::DragItem;
/// let item = DragItem::new().file("/Applications/Example.app");
/// assert_eq!(item.paths().len(), 1);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct DragItem {
    files: Vec<PathBuf>,
    promises: Vec<PromisedFile>,
    png: Option<Vec<u8>>,
    text: Option<String>,
    url: Option<String>,
    url_title: Option<String>,
    custom: Vec<(String, CustomData)>,
    image: Option<DragImage>,
    operations: u8,
    backing: Option<Color>,
    within_app: bool,
    files_only: bool,
    on_image: ImageSink,
}

impl Default for DragItem {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            promises: Vec::new(),
            png: None,
            text: None,
            url: None,
            url_title: None,
            custom: Vec::new(),
            image: None,
            operations: DragOperation::Copy.bit(),
            backing: None,
            within_app: false,
            files_only: false,
            on_image: ImageSink::default(),
        }
    }
}

/// What [`DragItem::on_image`] runs.
type ImageFn = Arc<dyn Fn(&DragImage) + Send + Sync>;

/// [`DragItem::on_image`]'s callback, if any; items holding the same one compare equal.
#[derive(Clone, Default)]
struct ImageSink(Option<ImageFn>);

impl std::fmt::Debug for ImageSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "ImageSink(Some(..))" } else { "ImageSink(None)" })
    }
}

impl PartialEq for ImageSink {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl DragItem {
    pub fn new() -> Self { Self::default() }

    /// Add a file (or folder or app bundle) by path; repeat for several. Finder copies it,
    /// and System Settings' privacy lists accept an app bundle.
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.files.push(path.into());
        self
    }

    /// Promise a file named `name` whose contents are written lazily to the destination path
    /// after the user drops the drag; repeat for several files.
    ///
    /// `name` is sanitized to a safe single leaf filename (see [`PromisedFile`]). The writer runs
    /// at most once off the UI thread where supported, and is never called if the drag is
    /// cancelled. Use [`DragItem::promised_file`] to attach optional MIME/size hints or an error
    /// callback.
    pub fn promise(
        self,
        name: impl AsRef<str>,
        write: impl FnOnce(&Path) -> std::io::Result<()> + Send + 'static,
    ) -> Self {
        self.promised_file(PromisedFile::new(name, write))
    }

    /// Promise a file named `name` whose contents are produced lazily as bytes after the user
    /// drops the drag; repeat for several files.
    pub fn promise_bytes(
        self,
        name: impl AsRef<str>,
        produce: impl FnOnce() -> std::io::Result<Vec<u8>> + Send + 'static,
    ) -> Self {
        self.promised_file(PromisedFile::bytes(name, produce))
    }

    /// Attach a configured [`PromisedFile`] (for example with [`PromisedFile::mime`],
    /// [`PromisedFile::size_hint`], or [`PromisedFile::on_error`]); repeat for several files.
    pub fn promised_file(mut self, file: PromisedFile) -> Self {
        self.promises.push(file);
        self
    }

    /// PNG-encoded image data, for targets that take an image rather than a file.
    pub fn png(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.png = Some(bytes.into());
        self
    }

    /// Straight-alpha sRGB RGBA8 pixels, encoded as PNG data. Ignored if the sizes disagree.
    pub fn rgba(self, width: u32, height: u32, pixels: &[u8]) -> Self {
        match encode_png(width, height, pixels) {
            Some(png) => self.png(png),
            None => self,
        }
    }

    /// Plain text. Without it, a file's path (unless [`Self::files_only`] is set) or
    /// [`Self::url`] is offered as text.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// Attach a non-file URL (`https://...`, `mailto:...`, etc.) in the platform's native link
    /// format: `public.url` on macOS, `UniformResourceLocatorW` (and ASCII
    /// `UniformResourceLocator`) on Windows, and `text/uri-list` on Linux, with the URL string as
    /// plain-text fallback unless [`Self::text`] is also set.
    ///
    /// Invalid, local `file://`, or script URLs are ignored.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// let item = DragItem::new().url("https://example.com/docs");
    /// assert_eq!(item.url_str(), Some("https://example.com/docs"));
    /// assert!(!item.is_empty());
    /// ```
    pub fn url(mut self, url: impl AsRef<str>) -> Self {
        if let Some(clean) = crate::clipboard::uri_list::sanitize_url(url.as_ref()) {
            self.url = Some(clean.to_owned());
            self.url_title = None;
        }
        self
    }

    /// Like [`Self::url`], attaching an optional display title (`public.url-name` on macOS) used
    /// by browsers, mail/notes apps, and desktop link files.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// let item = DragItem::new().url_with_title("https://example.com", "Example");
    /// assert_eq!(item.url_str(), Some("https://example.com"));
    /// assert_eq!(item.url_title(), Some("Example"));
    /// ```
    pub fn url_with_title(mut self, url: impl AsRef<str>, title: impl AsRef<str>) -> Self {
        if let Some(clean) = crate::clipboard::uri_list::sanitize_url(url.as_ref()) {
            self.url = Some(clean.to_owned());
            self.url_title = crate::clipboard::uri_list::sanitize_url_title(title.as_ref());
        }
        self
    }

    /// Attach raw bytes under a custom MIME type (for example `"text/uri-list"`,
    /// `"x-special/gnome-copied-files"`, `"application/x-kde-cutselection"`, or an app-private
    /// type). Entries keep their insertion order (offer preference); repeating a MIME type
    /// replaces its bytes in place without moving it.
    ///
    /// Invalid MIME strings (empty, over 255 bytes, non-ASCII, NUL/control characters, or
    /// leading/trailing whitespace) and entries that would exceed [`MAX_CUSTOM_DATA_ENTRIES`]
    /// or [`MAX_CUSTOM_DATA_BYTES`] are ignored. Use [`Self::try_insert_data`] to detect and
    /// inspect rejected insertions or replacements without rebuilding the item.
    ///
    /// On macOS each MIME type is written to the first `NSPasteboardItem` under its UTI (or a
    /// deterministic `dyn.*` UTI for unregistered types). On Windows standard MIME types map to
    /// their native clipboard formats (`text/html` -> `HTML Format` with `CF_HTML` framing,
    /// `text/rtf` / `application/rtf` -> `Rich Text Format`, `text/plain` -> `CF_UNICODETEXT`,
    /// `image/png` -> `PNG`) while other MIME types are registered via `RegisterClipboardFormatW`
    /// (cached process-wide up to 256 distinct custom names) and attached to the OLE `IDataObject`.
    /// On Wayland each MIME type is offered
    /// on `wl_data_source` in insertion order (overriding any colliding built-in MIME type) and
    /// streamed off the UI thread over a non-blocking pipe.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// let item = DragItem::new()
    ///     .data("text/uri-list", "sftp://host/file.txt\r\n")
    ///     .data("x-special/gnome-copied-files", "copy\nsftp://host/file.txt")
    ///     .data("application/x-kde-cutselection", b"0".as_slice());
    /// assert_eq!(item.data_for("application/x-kde-cutselection"), Some(b"0".as_slice()));
    /// assert_eq!(item.custom_data().len(), 3);
    /// ```
    pub fn data(mut self, mime: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        self.try_insert_data(mime, bytes).ok();
        self
    }

    /// Checked alternative to [`Self::data`] that inserts or replaces a custom MIME entry in place
    /// and reports why a rejected entry was omitted.
    ///
    /// On error, `self` is left completely unchanged (including any prior payload and insertion
    /// order for `mime`), so callers can fall back to a smaller set of formats without rebuilding
    /// previously added payloads. Replacing an existing MIME type subtracts its old byte length
    /// from the [`MAX_CUSTOM_DATA_BYTES`] check and succeeds even when
    /// [`MAX_CUSTOM_DATA_ENTRIES`] is already full.
    ///
    /// ```
    /// # use rune_transfer::{DragDataError, DragItem};
    /// # use rune_transfer::drag_out::MAX_CUSTOM_DATA_BYTES;
    /// let mut item = DragItem::new();
    /// item.try_insert_data("text/uri-list", vec![0u8; MAX_CUSTOM_DATA_BYTES]).unwrap();
    /// let err = item.try_insert_data("x-special/gnome-copied-files", b"copy".as_slice()).unwrap_err();
    /// assert_eq!(
    ///     err,
    ///     DragDataError::TooLarge {
    ///         len: 4,
    ///         used: MAX_CUSTOM_DATA_BYTES,
    ///         limit: MAX_CUSTOM_DATA_BYTES,
    ///     }
    /// );
    /// assert_eq!(item.data_for("text/uri-list").map(<[u8]>::len), Some(MAX_CUSTOM_DATA_BYTES));
    /// ```
    pub fn try_insert_data(
        &mut self,
        mime: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> Result<(), DragDataError> {
        let mime = mime.into();
        if !valid_mime(&mime) {
            return Err(DragDataError::InvalidMime);
        }
        self.try_insert_data_owned(mime, bytes.into())
    }

    /// Non-generic body of [`Self::try_insert_data`] for a valid `mime`.
    fn try_insert_data_owned(&mut self, mime: String, bytes: Vec<u8>) -> Result<(), DragDataError> {
        let current_total: usize = self.custom.iter().map(|(_, d)| d.eager_len()).sum();
        let len = bytes.len();
        if let Some((_, existing)) = self.custom.iter_mut().find(|(m, _)| m == &mime) {
            let used = current_total - existing.eager_len();
            if !used.checked_add(len).is_some_and(|total| total <= MAX_CUSTOM_DATA_BYTES) {
                return Err(DragDataError::TooLarge { len, used, limit: MAX_CUSTOM_DATA_BYTES });
            }
            *existing = CustomData::Eager(Arc::from(bytes));
            return Ok(());
        }
        if self.custom.len() >= MAX_CUSTOM_DATA_ENTRIES {
            return Err(DragDataError::TooManyEntries { limit: MAX_CUSTOM_DATA_ENTRIES });
        }
        if !current_total.checked_add(len).is_some_and(|total| total <= MAX_CUSTOM_DATA_BYTES) {
            return Err(DragDataError::TooLarge {
                len,
                used: current_total,
                limit: MAX_CUSTOM_DATA_BYTES,
            });
        }
        self.custom.push((mime, CustomData::Eager(Arc::from(bytes))));
        Ok(())
    }

    /// The picture under the pointer. Defaults to a snapshot of the element.
    pub fn image(mut self, image: DragImage) -> Self {
        self.image = Some(image);
        self
    }

    /// Runs `f` once as the session starts, on the UI thread, with the picture the drag shows:
    /// the item's own [`DragItem::image`], else the element's snapshot. Not run when there is
    /// neither (no GPU to take the snapshot) or the session never starts. An app keeps the
    /// picture this way, say as the icon of the file the drag carries, written before the drop.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// let item = DragItem::new().text("row").on_image(|image| { let _png = image.png_data(); });
    /// assert!(!item.is_empty());
    /// ```
    pub fn on_image(mut self, f: impl Fn(&DragImage) + Send + Sync + 'static) -> Self {
        self.on_image = ImageSink(Some(Arc::new(f)));
        self
    }

    /// Hands [`DragItem::on_image`] the picture the session shows: the item's own, else
    /// `snapshot`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn image_shown(&self, snapshot: Option<&DragImage>) {
        let own = self.image.as_ref().filter(|img| !img.is_deferred());
        if let (Some(f), Some(image)) = (&self.on_image.0, own.or(snapshot)) {
            f(image);
        }
    }

    /// Replaces or clears the attached [`DragImage`] (used by hosts after resolving
    /// [`DragImage::el`]).
    #[doc(hidden)]
    pub fn set_image(&mut self, image: Option<DragImage>) {
        self.image = image;
    }

    /// Show the drag image composited over `color`, so it's opaque even where the element or
    /// its window is transparent (an overlay panel, a translucent window material). AppKit
    /// still draws its drag window at about 90% opacity, as it does for every app's drag.
    ///
    /// ```
    /// # use rune_core::Color;
/// # use rune_transfer::DragItem;
    /// let item = DragItem::new().text("row").opaque(Color::WHITE);
    /// assert_eq!(item.backing(), Some(Color::WHITE));
    /// ```
    pub fn opaque(mut self, color: Color) -> Self {
        self.backing = Some(color.alpha(1.0));
        self
    }

    /// Offer only `operation` to the target, instead of the default [`DragOperation::Copy`].
    ///
    /// ```
    /// # use rune_transfer::{DragItem, DragOperation};
    /// let item = DragItem::new().text("row").operation(DragOperation::Link);
    /// assert!(item.offers(DragOperation::Link) && !item.offers(DragOperation::Copy));
    /// ```
    pub fn operation(mut self, operation: DragOperation) -> Self {
        self.operations = operation.bit();
        self
    }

    /// Offer `operation` as well as those already offered; the target picks one.
    pub fn allow(mut self, operation: DragOperation) -> Self {
        self.operations |= operation.bit();
        self
    }

    /// Let the target move files instead of copying them (Finder moves within one volume).
    /// By default a drag only offers a copy, whatever modifier keys are held.
    pub fn allow_move(self) -> Self { self.allow(DragOperation::Move) }

    /// Offer the drag to this app's own windows too, so their `on_drop_files` targets receive
    /// its files as a drop from Finder would (an image dragged from a timeline into the
    /// composer). By default the app's windows take no drops from its own drags. A drag let go
    /// over a window with no target that accepts it ends [`DragOutcome::Copied`] without sliding
    /// back, as the window takes any file drag.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// assert!(DragItem::new().file("/a.png").within_app().drops_within_app());
    /// assert!(!DragItem::new().drops_within_app());
    /// ```
    pub fn within_app(mut self) -> Self {
        self.within_app = true;
        self
    }

    /// Omit Rune's synthesized plain-text path and generic URL fallbacks for files added via
    /// [`Self::file`], so targets such as text fields do not paste a file's path on drop.
    ///
    /// On macOS each file is offered as `public.file-url` without `public.url` or
    /// `public.utf8-plain-text`; on Windows as `CF_HDROP` without `CF_UNICODETEXT`; and on
    /// Wayland and X11 as `text/uri-list` without `text/plain` or `UTF8_STRING`. Representations
    /// added explicitly via [`Self::text`], [`Self::png`], or [`Self::data`] are still offered.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// assert!(!DragItem::new().file("/a.pdf").is_files_only());
    /// assert!(DragItem::new().file("/a.pdf").files_only().is_files_only());
    /// ```
    pub fn files_only(mut self) -> Self {
        self.files_only = true;
        self
    }

    pub fn paths(&self) -> &[PathBuf] { &self.files }
    /// Promised files attached via [`DragItem::promise`], [`DragItem::promise_bytes`], or
    /// [`DragItem::promised_file`], in insertion order.
    pub fn promises(&self) -> &[PromisedFile] { &self.promises }
    pub fn png_data(&self) -> Option<&[u8]> { self.png.as_deref() }
    pub fn plain_text(&self) -> Option<&str> { self.text.as_deref() }
    /// The non-file URL attached via [`DragItem::url`] or [`DragItem::url_with_title`], if any.
    pub fn url_str(&self) -> Option<&str> { self.url.as_deref() }
    /// The optional display title attached via [`DragItem::url_with_title`], if any.
    pub fn url_title(&self) -> Option<&str> { self.url_title.as_deref() }

    /// The eager custom bytes attached for `mime` via [`DragItem::data`], if any. Returns `None`
    /// for lazy entries (see [`DragItem::lazy_data_for`] and [`DragItem::has_custom_mime`]) without
    /// invoking their producer.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// let item = DragItem::new().data("application/x-example", b"ok".as_slice());
    /// assert_eq!(item.data_for("application/x-example"), Some(b"ok".as_slice()));
    /// assert_eq!(item.data_for("text/plain"), None);
    /// ```
    pub fn data_for(&self, mime: &str) -> Option<&[u8]> {
        self.custom.iter().find_map(|(m, d)| match d {
            CustomData::Eager(b) if m == mime => Some(b.as_ref()),
            _ => None,
        })
    }

    /// Eager custom `(mime, bytes)` entries attached via [`DragItem::data`], in insertion order.
    /// Lazy entries are omitted without invoking their producers; use [`DragItem::custom_mimes`]
    /// to inspect all advertised custom MIME names.
    ///
    /// ```
    /// # use rune_transfer::DragItem;
    /// let item = DragItem::new()
    ///     .data("text/uri-list", "sftp://host/a\r\n")
    ///     .data("application/x-kde-cutselection", b"0".as_slice());
    /// let mimes: Vec<&str> = item.custom_data().map(|(m, _)| m).collect();
    /// assert_eq!(mimes, ["text/uri-list", "application/x-kde-cutselection"]);
    /// ```
    pub fn custom_data(&self) -> impl ExactSizeIterator<Item = (&str, &[u8])> {
        EagerCustomIter::new(&self.custom)
    }

    pub fn drag_image(&self) -> Option<&DragImage> { self.image.as_ref() }
    pub fn allows_move(&self) -> bool { self.offers(DragOperation::Move) }
    /// Whether the app's own windows take this drag's drop ([`DragItem::within_app`]).
    pub fn drops_within_app(&self) -> bool { self.within_app }
    /// Whether synthesized plain-text path and generic URL fallbacks are omitted for files
    /// ([`DragItem::files_only`]).
    pub fn is_files_only(&self) -> bool { self.files_only }
    /// Whether the drag offers `operation` to the target.
    pub fn offers(&self, operation: DragOperation) -> bool { self.operations & operation.bit() != 0 }
    /// All operations this drag offers to the target.
    pub fn operations(&self) -> DragOperations { DragOperations(self.operations) }
    /// The colour the drag image is shown over, from [`DragItem::opaque`].
    pub fn backing(&self) -> Option<Color> { self.backing }
    /// Carries nothing a target could receive.
    pub fn is_empty(&self) -> bool { self.files.is_empty() && self.promises.is_empty() && self.png.is_none() && self.text.is_none() && self.url.is_none() && self.custom.is_empty() }
}

/// Whether `mime` is non-empty, <= 255 bytes, printable ASCII without leading/trailing
/// whitespace, NUL, or control characters (< 0x20 or 0x7F).
pub(super) fn valid_mime(mime: &str) -> bool {
    let bytes = mime.as_bytes();
    if bytes.is_empty() || bytes.len() > 255 { return false; }
    if bytes[0] == b' ' || bytes[bytes.len() - 1] == b' ' { return false; }
    bytes.iter().all(|&b| (0x20..=0x7E).contains(&b))
}

/// How a drag out of the window ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DragOutcome {
    /// The target copied the data.
    Copied,
    /// The target explicitly confirmed a move (only offered after [`DragItem::allow_move`] or
    /// [`DragOperation::Move`]), or the drop asked the source to delete them (the Trash). Under
    /// XDND v3–v4, where `XdndFinished` carries no action, the last accepted `XdndStatus` action
    /// counts as confirmed.
    Moved,
    /// The drop completed and Rune inferred a move without an explicit final move confirmation
    /// from the target (for example, Wayland `dnd_finished` with no selected action on a
    /// move-only offer, XDND v5 `XdndFinished` omitting the final action and falling back to an
    /// earlier `XdndStatus` or move-only offer, or macOS `NSDragOperation::Generic`).
    ///
    /// Callers must not delete source originals based on this outcome alone.
    MovedInferred,
    /// The target made a link or alias to the files.
    Linked,
    /// The user released the drag where no target accepted it.
    NotAccepted,
    /// The user cancelled the drag with Escape.
    Escaped,
    /// Ended without a drop when the platform does not distinguish Escape from
    /// an unaccepted drop (macOS, or Wayland before a drop is performed), or
    /// aborted (timeout, lost display/selection, window closed, never started).
    Cancelled,
}

/// A drag the runtime asked the host to start, inside the pointer event that crossed the
/// threshold.
pub struct DragOutStart {
    pub path: String,
    // Read by desktop drag_out::begin on macOS/Windows; constructed by shared runtime pointer handling.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub item: DragItem,
    /// The element's visible drawn rect in window points: x, y, w, h.
    pub rect: [f32; 4],
    /// The element's whole drawn rect, before scroll clipping.
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub bounds: [f32; 4],
    /// Where the pointer went down, in window points.
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub press: (f32, f32),
}

pub type DragEnds = std::rc::Rc<std::cell::RefCell<Vec<(String, DragOutcome)>>>;
pub type DragActions = std::rc::Rc<std::cell::RefCell<Vec<(String, Option<DragOperation>)>>>;
#[doc(hidden)]
pub type OnDragAction = Box<dyn Fn(Option<DragOperation>)>;

/// Invokes a drag-action callback, catching any panic so an unwinding callback cannot cross an
/// OS/FFI boundary or corrupt a platform drag loop.
#[doc(hidden)]
pub fn report_action(cb: &dyn Fn(Option<DragOperation>), action: Option<DragOperation>) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(action))).is_err() {
        eprintln!("rune: drag action callback panicked");
    }
}

/// The item's own image, else the snapshot, over the item's backing colour if it has one.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn picture(item: &DragItem, snapshot: Option<DragImage>) -> Option<DragImage> {
    let picture = item.drag_image().filter(|img| !img.is_deferred()).cloned().or(snapshot)?;
    match item.backing() {
        Some(backing) => picture.over(backing).or(Some(picture)),
        None => Some(picture),
    }
}

/// Returns the current process's effective Unix user ID for private staging-root checks.
#[cfg(unix)]
#[allow(unsafe_code)]
fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and always succeeds.
    unsafe { libc::geteuid() }
}

/// The path offered as text when a file drag has no text of its own.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn path_text(path: &Path) -> String { path.to_string_lossy().into_owned() }

#[cfg(all(test, not(target_arch = "wasm32")))]
mod promise_tests;
#[cfg(test)]
mod tests;
