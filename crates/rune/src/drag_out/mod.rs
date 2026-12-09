//! Dragging data out of a window into other apps: an OS drag source.
//!
//! An element marked [`crate::El::drag_out`] starts a system drag session once the pointer
//! travels [`DRAG_THRESHOLD`] points from the press. The session carries a [`DragItem`] (file
//! URLs, PNG data, plain text) and shows a [`DragImage`], by default a snapshot of the element
//! as the window last drew it, starting exactly over the element. [`crate::El::on_drag_start`]
//! and [`crate::El::on_drag_end`] bracket the session, so the app can style the source while
//! it's dragged; [`DragOutcome`] says how the drop ended. Rune windows take no drops from their
//! own app's drags unless [`DragItem::within_app`] says so, so a drag let go over the app ends
//! [`DragOutcome::NotAccepted`] (or [`DragOutcome::Cancelled`] where the platform does not
//! distinguish an unaccepted drop from Escape) and the image slides back.
//!
//! macOS runs the session with `NSDraggingSource`, Windows with OLE's `DoDragDrop` and the shell's
//! drag image (`windows`), Wayland with `wl_data_source` sharing `platform::wayland::drop`'s
//! per-display `wl_data_device` (`platform::wayland::drag_source`), and X11 (with the `x11`
//! feature) with XDND v5 over `x11rb` (`platform::x11::drag_source`).
//!
//! Windows start the session from the mouse-dragged event AppKit is delivering. Overlay panels
//! track the pointer by polling, so there may be no such event; the overlay then builds a
//! dragged event at the current mouse location. Both paths have GUI tests on a real desktop
//! (`tests/macos_harness/macos_drag_out.rs`, and `tests/macos_harness/macos_overlay_drag_out.rs` for a non-activating
//! overlay that takes input only on its hit regions).

use crate::color::Color;
#[cfg(not(target_arch = "wasm32"))]
use crate::color::{srgb_decode, srgb_encode};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod macos;
pub(crate) mod promise;
mod snapshot;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use windows::populate_data_object;
#[cfg(target_os = "windows")]
pub(crate) mod windows_promise;
pub use promise::PromisedFile;
#[cfg(not(target_arch = "wasm32"))]
mod start;
pub(crate) use snapshot::encode_png;
#[cfg(test)]
pub(crate) use snapshot::encode_png_stored;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use snapshot::snapshot;
#[cfg(all(test, not(target_arch = "wasm32")))]
use snapshot::{crop, to_straight_rgba};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use start::{SnapshotSource, begin_from};
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use start::capture_and_notify;

/// Whether a host window on this platform starts OS drag sessions (`wayland` selects Linux
/// Wayland `wl_data_source`; non-Wayland desktop Unix uses X11 XDND v5 when built with `x11`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn supported(wayland: bool) -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
        || (cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))
            && (wayland || cfg!(x11)))
}

/// Whether a native overlay starts OS drag sessions on this platform (macOS panels, Windows
/// overlays, Linux Wayland layer-shell surfaces, and Linux X11 overlay windows).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn supported_overlay() -> bool {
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
pub(crate) const fn supported_overlay_backing(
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
        && (wayland_layer || cfg!(x11))
}

/// Pointer travel (points, straight-line) from the press before a drag session starts.
/// AppKit views commonly use 4; GTK's default is 8; Windows' `SM_CXDRAG` is 4 pixels.
pub const DRAG_THRESHOLD: f32 = if cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))) { 8.0 } else { 4.0 };

/// Maximum total byte size across all custom MIME entries on one [`DragItem`] (32 MiB, matching
/// [`crate::clipboard::MAX_IMAGE_BYTES`]).
pub const MAX_CUSTOM_DATA_BYTES: usize = 32 * 1024 * 1024;

/// Maximum number of distinct custom MIME entries on one [`DragItem`].
pub const MAX_CUSTOM_DATA_ENTRIES: usize = 64;

/// Whether a pointer that went down at `from` and is now at `to` has travelled past
/// `threshold` points. [`crate::El::drag_threshold`] sets it per element.
pub(crate) fn past_threshold(from: (f32, f32), to: (f32, f32), threshold: f32) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    dx * dx + dy * dy > threshold * threshold
}

/// What a drag carries to another app: any of file URLs, PNG data, plain text, and custom MIME
/// byte entries, plus the picture shown under the pointer.
///
/// ```
/// # use rune::drag_out::DragItem;
/// let item = DragItem::new().file("/Applications/Example.app");
/// assert_eq!(item.paths().len(), 1);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct DragItem {
    files: Vec<PathBuf>,
    promises: Vec<PromisedFile>,
    png: Option<Vec<u8>>,
    text: Option<String>,
    custom: Vec<(String, Arc<[u8]>)>,
    image: Option<DragImage>,
    operations: u8,
    backing: Option<Color>,
    within_app: bool,
    on_image: ImageSink,
}

impl Default for DragItem {
    fn default() -> Self {
        Self { files: Vec::new(), promises: Vec::new(), png: None, text: None, custom: Vec::new(), image: None, operations: DragOperation::Copy.bit(), backing: None, within_app: false, on_image: ImageSink::default() }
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

    /// Plain text. Without it, a file's path is offered as text.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// Attach raw bytes under a custom MIME type (for example `"text/uri-list"`,
    /// `"x-special/gnome-copied-files"`, `"application/x-kde-cutselection"`, or an app-private
    /// type). Entries keep their insertion order (offer preference); repeating a MIME type
    /// replaces its bytes in place without moving it.
    ///
    /// Invalid MIME strings (empty, over 255 bytes, non-ASCII, NUL/control characters, or
    /// leading/trailing whitespace) and entries that would exceed [`MAX_CUSTOM_DATA_ENTRIES`]
    /// or [`MAX_CUSTOM_DATA_BYTES`] are ignored.
    ///
    /// On macOS each MIME type is written to the first `NSPasteboardItem` under its UTI (or a
    /// deterministic `dyn.*` UTI for unregistered types). On Windows each MIME type is registered
    /// as a clipboard format (`RegisterClipboardFormatW`, cached process-wide up to 256 distinct
    /// custom names) and attached to the OLE `IDataObject`. On Wayland each MIME type is offered
    /// on `wl_data_source` in insertion order (overriding any colliding built-in MIME type) and
    /// streamed off the UI thread over a non-blocking pipe.
    ///
    /// ```
    /// # use rune::DragItem;
    /// let item = DragItem::new()
    ///     .data("text/uri-list", "sftp://host/file.txt\r\n")
    ///     .data("x-special/gnome-copied-files", "copy\nsftp://host/file.txt")
    ///     .data("application/x-kde-cutselection", b"0".as_slice());
    /// assert_eq!(item.data_for("application/x-kde-cutselection"), Some(b"0".as_slice()));
    /// assert_eq!(item.custom_data().len(), 3);
    /// ```
    pub fn data(mut self, mime: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        let mime = mime.into();
        if !valid_mime(&mime) { return self; }
        let bytes: Vec<u8> = bytes.into();
        let current_total: usize = self.custom.iter().map(|(_, b)| b.len()).sum();
        if let Some((_, existing)) = self.custom.iter_mut().find(|(m, _)| m == &mime) {
            let base = current_total - existing.len();
            if base.checked_add(bytes.len()).is_some_and(|total| total <= MAX_CUSTOM_DATA_BYTES) {
                *existing = Arc::from(bytes);
            }
            return self;
        }
        if self.custom.len() >= MAX_CUSTOM_DATA_ENTRIES { return self; }
        if current_total.checked_add(bytes.len()).is_some_and(|total| total <= MAX_CUSTOM_DATA_BYTES) {
            self.custom.push((mime, Arc::from(bytes)));
        }
        self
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
    /// # use rune::DragItem;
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
    pub(crate) fn image_shown(&self, snapshot: Option<&DragImage>) {
        if let (Some(f), Some(image)) = (&self.on_image.0, self.image.as_ref().or(snapshot)) {
            f(image);
        }
    }

    /// Show the drag image composited over `color`, so it's opaque even where the element or
    /// its window is transparent (an overlay panel, a translucent window material). AppKit
    /// still draws its drag window at about 90% opacity, as it does for every app's drag.
    ///
    /// ```
    /// # use rune::{Color, DragItem};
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
    /// # use rune::{DragItem, DragOperation};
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
    /// # use rune::DragItem;
    /// assert!(DragItem::new().file("/a.png").within_app().drops_within_app());
    /// assert!(!DragItem::new().drops_within_app());
    /// ```
    pub fn within_app(mut self) -> Self {
        self.within_app = true;
        self
    }

    pub fn paths(&self) -> &[PathBuf] { &self.files }
    /// Promised files attached via [`DragItem::promise`], [`DragItem::promise_bytes`], or
    /// [`DragItem::promised_file`], in insertion order.
    pub fn promises(&self) -> &[PromisedFile] { &self.promises }
    pub fn png_data(&self) -> Option<&[u8]> { self.png.as_deref() }
    pub fn plain_text(&self) -> Option<&str> { self.text.as_deref() }

    /// The custom bytes attached for `mime` via [`DragItem::data`], if any.
    ///
    /// ```
    /// # use rune::DragItem;
    /// let item = DragItem::new().data("application/x-example", b"ok".as_slice());
    /// assert_eq!(item.data_for("application/x-example"), Some(b"ok".as_slice()));
    /// assert_eq!(item.data_for("text/plain"), None);
    /// ```
    pub fn data_for(&self, mime: &str) -> Option<&[u8]> {
        self.custom.iter().find(|(m, _)| m == mime).map(|(_, b)| b.as_ref())
    }

    /// Custom `(mime, bytes)` entries attached via [`DragItem::data`], in insertion order.
    ///
    /// ```
    /// # use rune::DragItem;
    /// let item = DragItem::new()
    ///     .data("text/uri-list", "sftp://host/a\r\n")
    ///     .data("application/x-kde-cutselection", b"0".as_slice());
    /// let mimes: Vec<&str> = item.custom_data().map(|(m, _)| m).collect();
    /// assert_eq!(mimes, ["text/uri-list", "application/x-kde-cutselection"]);
    /// ```
    pub fn custom_data(&self) -> impl ExactSizeIterator<Item = (&str, &[u8])> {
        self.custom.iter().map(|(m, b)| (m.as_str(), b.as_ref()))
    }

    pub fn drag_image(&self) -> Option<&DragImage> { self.image.as_ref() }
    pub fn allows_move(&self) -> bool { self.offers(DragOperation::Move) }
    /// Whether the app's own windows take this drag's drop ([`DragItem::within_app`]).
    pub fn drops_within_app(&self) -> bool { self.within_app }
    /// Whether the drag offers `operation` to the target.
    pub fn offers(&self, operation: DragOperation) -> bool { self.operations & operation.bit() != 0 }
    /// All operations this drag offers to the target.
    pub fn operations(&self) -> DragOperations { DragOperations(self.operations) }
    /// The colour the drag image is shown over, from [`DragItem::opaque`].
    pub fn backing(&self) -> Option<Color> { self.backing }
    /// Carries nothing a target could receive.
    pub fn is_empty(&self) -> bool { self.files.is_empty() && self.promises.is_empty() && self.png.is_none() && self.text.is_none() && self.custom.is_empty() }
}

/// What a drag lets the target do with the data. A drag offers [`DragOperation::Copy`] unless
/// [`DragItem::operation`] or [`DragItem::allow`] say otherwise, and modifier keys don't change
/// the offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DragOperation {
    /// The target copies the data.
    Copy,
    /// The target moves the files.
    Move,
    /// The target makes a link or alias to the files.
    Link,
    /// Ask the user what action to take on drop (Wayland `dnd_action::ask`). The target resolves
    /// the final choice before reporting [`DragOutcome`]; ignored on macOS and Windows.
    Ask,
}

impl DragOperation {
    const fn bit(self) -> u8 {
        match self { Self::Copy => 1, Self::Move => 2, Self::Link => 4, Self::Ask => 8 }
    }
}

/// Set of [`DragOperation`]s a drag source allows (or a drop target accepts).
///
/// ```
/// # use rune::{DragOperation, DragOperations, Mods};
/// let allowed = DragOperations::COPY | DragOperations::MOVE;
/// assert!(allowed.contains(DragOperation::Move));
/// assert_eq!(allowed.resolve(Mods { shift: true, ..Mods::default() }), Some(DragOperation::Move));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DragOperations(u8);

impl DragOperations {
    pub const NONE: Self = Self(0);
    pub const COPY: Self = Self(DragOperation::Copy.bit());
    pub const MOVE: Self = Self(DragOperation::Move.bit());
    pub const LINK: Self = Self(DragOperation::Link.bit());
    pub const ASK: Self = Self(DragOperation::Ask.bit());
    pub const ALL: Self = Self(DragOperation::Copy.bit() | DragOperation::Move.bit() | DragOperation::Link.bit());

    /// A set containing only `operation`.
    pub const fn from_operation(operation: DragOperation) -> Self { Self(operation.bit()) }
    /// Whether no operations are allowed.
    pub const fn is_empty(self) -> bool { self.0 == 0 }
    /// Whether `operation` is allowed.
    pub const fn contains(self, operation: DragOperation) -> bool { self.0 & operation.bit() != 0 }
    /// Returns `self` with `operation` added.
    pub const fn with(self, operation: DragOperation) -> Self { Self(self.0 | operation.bit()) }
    /// Operations allowed by either `self` or `other`.
    pub const fn union(self, other: Self) -> Self { Self(self.0 | other.0) }
    /// Operations allowed by both `self` and `other`.
    pub const fn intersection(self, other: Self) -> Self { Self(self.0 & other.0) }

    /// Standard desktop modifier resolution among the operations in `self`:
    /// `Ctrl+Shift` or `Alt` prefers [`DragOperation::Link`], `Shift` prefers
    /// [`DragOperation::Move`], `Ctrl` prefers [`DragOperation::Copy`], and no modifier falls
    /// back to `Copy`, then `Move`, then `Link`. Returns `None` when `self` is empty.
    pub fn resolve(self, mods: crate::Mods) -> Option<DragOperation> {
        if self.is_empty() { return None; }
        if (mods.alt || (mods.ctrl && mods.shift)) && self.contains(DragOperation::Link) {
            return Some(DragOperation::Link);
        }
        if mods.shift && !mods.ctrl && self.contains(DragOperation::Move) {
            return Some(DragOperation::Move);
        }
        if mods.ctrl && !mods.shift && self.contains(DragOperation::Copy) {
            return Some(DragOperation::Copy);
        }
        if self.contains(DragOperation::Copy) { Some(DragOperation::Copy) }
        else if self.contains(DragOperation::Move) { Some(DragOperation::Move) }
        else if self.contains(DragOperation::Link) { Some(DragOperation::Link) }
        else if self.contains(DragOperation::Ask) { Some(DragOperation::Ask) }
        else { None }
    }
}

impl From<DragOperation> for DragOperations {
    fn from(op: DragOperation) -> Self { Self::from_operation(op) }
}

impl std::ops::BitOr for DragOperations {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self { self.union(rhs) }
}

impl std::ops::BitOrAssign for DragOperations {
    fn bitor_assign(&mut self, rhs: Self) { *self = self.union(rhs); }
}

impl std::ops::BitAnd for DragOperations {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self { self.intersection(rhs) }
}

impl std::ops::BitAndAssign for DragOperations {
    fn bitand_assign(&mut self, rhs: Self) { *self = self.intersection(rhs); }
}

/// The picture a drag shows under the pointer, as PNG data.
#[derive(Clone, Debug, PartialEq)]
pub struct DragImage {
    png: Vec<u8>,
    /// Display size in points; `None` draws one pixel per point at the window's scale.
    size: Option<(f32, f32)>,
    placement: Placement,
}

/// Whether `mime` is non-empty, <= 255 bytes, printable ASCII without leading/trailing
/// whitespace, NUL, or control characters (< 0x20 or 0x7F).
pub(super) fn valid_mime(mime: &str) -> bool {
    let bytes = mime.as_bytes();
    if bytes.is_empty() || bytes.len() > 255 { return false; }
    if bytes[0] == b' ' || bytes[bytes.len() - 1] == b' ' { return false; }
    bytes.iter().all(|&b| (0x20..=0x7E).contains(&b))
}

/// Where a drag image starts, in window points.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Placement {
    /// Centred under the press.
    Pointer,
    /// Over the element's top-left, at the element's full (unclipped) size unless sized.
    Element,
    /// Positioned so `(x, y)` in image-local points sits under the press.
    Hotspot(f32, f32),
    /// Top-left at this point, at the image's own size (the snapshot's pixel-aligned crop).
    #[cfg(not(target_arch = "wasm32"))]
    At(f32, f32),
}

impl DragImage {
    pub fn png(bytes: impl Into<Vec<u8>>) -> Self { Self { png: bytes.into(), size: None, placement: Placement::Pointer } }

    /// Straight-alpha sRGB RGBA8 pixels. `None` if `pixels` isn't `width * height * 4` bytes.
    pub fn rgba(width: u32, height: u32, pixels: &[u8]) -> Option<Self> {
        encode_png(width, height, pixels).map(Self::png)
    }

    /// Draw it this many points wide and high.
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.size = Some((width, height));
        self
    }

    /// Start the drag with the image over the element, filling its bounds (scaled to fit), as
    /// the default snapshot does, instead of centred under the pointer. Use it for a picture
    /// rendered at the element's size, so the drag appears to lift the element itself. With
    /// [`DragImage::size`] it keeps that size, from the element's top-left. A row scrolled
    /// partly out of view still gets its whole size, not the visible strip.
    pub fn over_element(mut self) -> Self {
        self.placement = Placement::Element;
        self
    }

    /// Position the image so the image-local point `(x, y)` in points sits directly under the
    /// pointer instead of centring the image under the press. Non-finite values are treated as
    /// `0.0`.
    ///
    /// ```
    /// # use rune::DragImage;
    /// let img = DragImage::rgba(4, 4, &[0; 64]).unwrap().size(48.0, 48.0).hotspot(12.0, 12.0);
    /// assert_eq!(img.hotspot_point(), Some((12.0, 12.0)));
    /// ```
    pub fn hotspot(mut self, x: f32, y: f32) -> Self {
        let x = if x.is_finite() { x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        self.placement = Placement::Hotspot(x, y);
        self
    }

    /// The image-local hotspot in points set by [`DragImage::hotspot`], if any.
    pub fn hotspot_point(&self) -> Option<(f32, f32)> {
        match self.placement {
            Placement::Hotspot(x, y) => Some((x, y)),
            _ => None,
        }
    }

    pub fn png_data(&self) -> &[u8] { &self.png }
    pub fn points(&self) -> Option<(f32, f32)> { self.size }

    /// Aligns a framebuffer-cropped element snapshot (`Placement::At`) to `bounds` when an in-app
    /// drag handed off away from `rect`, preserving the original grab offset under `press`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn align_snapshot_to_bounds(&mut self, rect: [f32; 4], bounds: [f32; 4], press: (f32, f32)) {
        if !matches!(self.placement, Placement::At(..)) { return; }
        let inside_rect = press.0 >= rect[0] && press.0 <= rect[0] + rect[2]
            && press.1 >= rect[1] && press.1 <= rect[1] + rect[3];
        let bounds_moved = (bounds[0] - rect[0]).abs() > 0.5 || (bounds[1] - rect[1]).abs() > 0.5;
        if !inside_rect && bounds_moved {
            self.placement = Placement::Element;
        }
    }

    /// Where the drag image starts, x, y, w, h in window points: `bounds` is the element's
    /// unclipped rect, and `natural` the image's size in points when [`DragImage::size`]
    /// wasn't set.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn frame(&self, bounds: [f32; 4], press: (f32, f32), natural: (f32, f32)) -> [f32; 4] {
        let (w, h) = self.size.unwrap_or(natural);
        match self.placement {
            Placement::Pointer => [press.0 - w / 2.0, press.1 - h / 2.0, w, h],
            Placement::Element => {
                let (w, h) = self.size.unwrap_or((bounds[2], bounds[3]));
                [bounds[0], bounds[1], w.max(1.0), h.max(1.0)]
            }
            Placement::Hotspot(hx, hy) => [press.0 - hx, press.1 - hy, w, h],
            #[cfg(not(target_arch = "wasm32"))]
            Placement::At(x, y) => [x, y, w, h],
        }
    }

    /// The image composited over an opaque `backing`, blended in linear light as the window
    /// blends. `None` if the PNG doesn't decode.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn over(&self, backing: Color) -> Option<Self> {
        let mut rgba = crate::image::png_rgba8(&self.png).ok()?;
        let bg = [backing.r, backing.g, backing.b];
        for p in rgba.pixels_mut() {
            let a = p[3] as f32 / 255.0;
            for c in 0..3 {
                let v = srgb_decode(p[c] as f32 / 255.0) * a + bg[c] * (1.0 - a);
                p[c] = (srgb_encode(v) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            p[3] = 255;
        }
        let png = encode_png(rgba.width(), rgba.height(), rgba.as_raw())?;
        Some(Self { png, ..self.clone() })
    }
}

/// How a drag out of the window ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DragOutcome {
    /// The target copied the data.
    Copied,
    /// The target moved the files (only offered after [`DragItem::allow_move`] or
    /// [`DragOperation::Move`]), or the drop
    /// asked the source to delete them (the Trash).
    Moved,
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
pub(crate) struct DragOutStart {
    pub path: String,
    // Read by desktop drag_out::begin on macOS/Windows; constructed by shared runtime pointer handling.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub item: DragItem,
    /// The element's visible drawn rect in window points: x, y, w, h.
    pub rect: [f32; 4],
    /// The element's whole drawn rect, before scroll clipping.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub bounds: [f32; 4],
    /// Where the pointer went down, in window points.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub press: (f32, f32),
}

pub(crate) type DragEnds = std::rc::Rc<std::cell::RefCell<Vec<(String, DragOutcome)>>>;

/// Starts the OS drag session for `start` from inside the pointer event that crossed the
/// threshold. `done` runs once with how it ended (also when it couldn't start: `Cancelled`).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(unused_variables))]
pub(crate) fn begin(
    window: &winit::window::Window,
    start: DragOutStart,
    snapshot: Option<DragImage>,
    wake: Arc<dyn Fn() + Send + Sync>,
    done: Box<dyn FnOnce(DragOutcome)>,
) {
    #[cfg(not(x11))]
    let _ = &wake;
    #[cfg(target_os = "macos")]
    { let picture = picture(&start.item, snapshot); macos::begin(window, start, picture, done); }
    #[cfg(target_os = "windows")]
    { let picture = picture(&start.item, snapshot); windows::begin(window, start, picture, done); }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        let picture = picture(&start.item, snapshot);
        #[cfg(x11)]
        if crate::platform::x11::window_ids(window).is_some() {
            crate::platform::x11::drag_source::begin_drag(window, start, picture, wake, done);
            return;
        }
        let scale = window.scale_factor() as f32;
        let offers = crate::platform::wayland::drag_source::mime::offers_from_item(&start.item);
        let actions_mask = crate::platform::wayland::drag_source::mime::dnd_action_mask(
            start.item.operations(),
        );
        let icon = picture.as_ref().and_then(|img| {
            crate::platform::wayland::drag_source::icon::prepare_icon(img, start.bounds, start.press, scale)
        });
        crate::platform::wayland::drop::begin_drag(
            window,
            start.item.drops_within_app(),
            offers,
            actions_mask,
            icon,
            done,
        );
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
    done(DragOutcome::Cancelled);
}

/// The item's own image, else the snapshot, over the item's backing colour if it has one.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub(crate) fn picture(item: &DragItem, snapshot: Option<DragImage>) -> Option<DragImage> {
    let picture = item.drag_image().cloned().or(snapshot)?;
    match item.backing() {
        Some(backing) => picture.over(backing).or(Some(picture)),
        None => Some(picture),
    }
}

/// The path offered as text when a file drag has no text of its own.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn path_text(path: &Path) -> String { path.to_string_lossy().into_owned() }

#[cfg(all(test, not(target_arch = "wasm32")))]
mod promise_tests;
#[cfg(test)]
mod tests;
