//! `Tx`'s clipboard requests, carried out by the shell's clipboard worker after the handler.
use std::rc::Rc;
use crate::states::StateAccess;
use crate::Tx;

#[doc(hidden)] pub type ReadFn = Box<dyn FnOnce(crate::states::States<'_>, &crate::ClipboardContent, &mut Tx)>;
pub type PrimaryReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<String>, &mut Tx)>;
#[doc(hidden)] pub type FormatsFn = Box<dyn FnOnce(crate::states::States<'_>, Vec<String>, &mut Tx)>;
pub type FormatReadFn = Box<dyn FnOnce(crate::states::States<'_>, Result<Vec<u8>, crate::ClipboardReadError>, &mut Tx)>;
#[doc(hidden)] pub type CopyImageFn = Box<dyn FnOnce(crate::states::States<'_>, Result<(), crate::CopyImageError>, &mut Tx)>;
/// A `Tx::offer_primary_selection` text, read when something asks for the primary selection.
#[derive(Clone)]
#[doc(hidden)] pub struct PrimaryProvider(Rc<dyn Fn(crate::states::States<'_>) -> Option<String>>);
impl PrimaryProvider {
    #[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn text(&self, states: crate::states::States<'_>) -> Option<String> { (self.0)(states) }
}
impl std::fmt::Debug for PrimaryProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("PrimaryProvider") }
}
/// Pending `Tx::offer_primary_selection` or `Tx::offer_primary_selection_formats` (last wins).
#[derive(Clone, Debug)]
#[doc(hidden)] pub enum PrimaryOfferRequest { Text(PrimaryProvider), Formats(crate::ClipboardOffer) }

/// A `Tx::read_clipboard` callback. `Tx` is `Clone`; clones share it and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct ClipboardRead(Rc<std::cell::Cell<Option<ReadFn>>>);
impl ClipboardRead {
    #[doc(hidden)] pub fn take(&self) -> Option<ReadFn> { self.0.take() }
}
impl std::fmt::Debug for ClipboardRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ClipboardRead") }
}

/// A `Tx::read_primary_selection` callback. `Tx` is `Clone`; clones share it and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct PrimarySelectionRead(Rc<std::cell::Cell<Option<PrimaryReadFn>>>);
impl PrimarySelectionRead {
    #[doc(hidden)] pub fn take(&self) -> Option<PrimaryReadFn> { self.0.take() }
}
impl std::fmt::Debug for PrimarySelectionRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("PrimarySelectionRead") }
}

/// A `Tx::clipboard_formats` callback. `Tx` is `Clone`; clones share it and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct ClipboardFormatsRead(Rc<std::cell::Cell<Option<FormatsFn>>>);
impl ClipboardFormatsRead {
    #[doc(hidden)] pub fn take(&self) -> Option<FormatsFn> { self.0.take() }
}
impl std::fmt::Debug for ClipboardFormatsRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ClipboardFormatsRead") }
}

/// A `Tx::read_clipboard_format` callback. `Tx` is `Clone`; clones share it and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct ClipboardFormatRead(Rc<std::cell::Cell<Option<FormatReadFn>>>);
impl ClipboardFormatRead {
    #[doc(hidden)] pub fn take(&self) -> Option<FormatReadFn> { self.0.take() }
}
impl std::fmt::Debug for ClipboardFormatRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ClipboardFormatRead") }
}

/// One pending general clipboard or Linux primary-selection read queued on `Tx`, stored in a
/// single FIFO vector so mixed read kinds keep exact call order through latching and `Tx` merges.
#[derive(Clone, Debug)]
#[doc(hidden)] pub enum PendingClipboardRead {
    Content(ClipboardRead),
    Formats(ClipboardFormatsRead),
    Format { mime: String, options: Option<crate::ClipboardReadOptions>, cb: ClipboardFormatRead },
    PrimarySelection(PrimarySelectionRead),
    PrimarySelectionFormat { mime: String, options: Option<crate::ClipboardReadOptions>, cb: ClipboardFormatRead },
    Find(PrimarySelectionRead),
}

/// A `Tx::copy_image_then` callback. `Tx` is `Clone`; clones share it and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct CopyImageCallback(Rc<std::cell::Cell<Option<CopyImageFn>>>);
impl CopyImageCallback {
    #[doc(hidden)] pub fn take(&self) -> Option<CopyImageFn> { self.0.take() }
}
impl std::fmt::Debug for CopyImageCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("CopyImageCallback") }
}

impl Tx {
    #[inline(never)]
    fn set_copy(&mut self, write: crate::ClipboardWrite, cb: Option<CopyImageCallback>) {
        crate::el::used::mark_clipboard();
        let cold = self.cold_mut();
        if let Some(old_copy) = cold.copy.take() { old_copy.fire_lost(); }
        if let Some(old) = cold.copy_image_callback.take() {
            cold.superseded_copy_images.push(old);
        }
        cold.copy = Some(write);
        cold.copy_image_callback = cb;
        // Count writes queued on this Tx so hooks can detect an in-hook clipboard takeover.
        cold.copy_writes = cold.copy_writes.wrapping_add(1);
    }

    fn map_copy_result(result: Result<(), crate::CopyImageError>) -> Result<(), crate::CopyError> {
        result.map_err(|err| match err {
            crate::CopyImageError::Superseded => crate::CopyError::Superseded,
            crate::CopyImageError::Failed(msg) => crate::CopyError::Failed(msg),
            other => crate::CopyError::Failed(other.to_string()),
        })
    }

    #[inline(never)]
    fn set_primary_selection_inner(&mut self, req: PrimaryOfferRequest) {
        crate::el::used::mark_selection();
        crate::el::used::mark_clipboard();
        if let Some(PrimaryOfferRequest::Formats(prev)) = self.cold_mut().primary_selection.replace(req) {
            prev.fire_lost();
        }
    }

    #[inline(never)]
    fn set_copy_with_fn(&mut self, write: crate::ClipboardWrite, f: CopyImageFn) {
        let cb = CopyImageCallback(Rc::new(std::cell::Cell::new(Some(f))));
        self.set_copy(write, Some(cb));
    }

    #[inline(never)]
    fn copy_text_inner(&mut self, text: String) {
        self.set_copy(crate::ClipboardWrite::new(crate::ClipboardContent::new(text)), None);
    }

    #[inline(never)]
    fn copy_text_then_inner(&mut self, text: String, f: CopyImageFn) {
        self.set_copy_with_fn(crate::ClipboardWrite::new(crate::ClipboardContent::new(text)), f);
    }

    #[inline(never)]
    fn copy_image_then_inner(&mut self, image: &crate::Image, f: CopyImageFn) {
        self.set_copy_with_fn(crate::ClipboardWrite::image(image.clone()), f);
    }

    #[inline(never)]
    fn copy_secret_inner(&mut self, text: String, clear_after: std::time::Duration) -> crate::SecretCopy {
        let (write, copy) = crate::ClipboardWrite::secret(text, clear_after);
        self.set_copy(write, None);
        copy
    }

    /// Offers the app's own selection as Linux's primary selection (Wayland's
    /// `zwp_primary_selection_v1`, or X11's `PRIMARY`), for a middle click in another app to
    /// paste. Rune already offers what the pointer or keyboard selects in its own fields and
    /// selectable text; call this when a selection the app keeps itself (text drawn on a
    /// canvas, a document page) ends, as the pointer comes up. `text` runs only when something
    /// asks for the selection, on the UI thread with the app's state as it is then, so a large
    /// selection costs nothing until it's pasted; empty text gives nothing. On X11, whose
    /// fallback takes the text up front, it runs once when the selection is taken. The
    /// clipboard is left alone, and macOS, Windows and the web, which have no primary
    /// selection, ignore it.
    ///
    /// ```
    /// # use rune::Tx;
    /// # struct Doc { picked: Vec<String> }
    /// # fn _selected(tx: &mut Tx) {
    /// tx.offer_primary_selection(|doc: &Doc| doc.picked.join(" "));
    /// # }
    /// ```
    pub fn offer_primary_selection<S: 'static>(&mut self, text: impl Fn(&S) -> String + 'static) {
        self.set_primary_selection_inner(PrimaryOfferRequest::Text(PrimaryProvider(Rc::new(move |states| {
            states.cast::<S>().map(|s| text(s))
        }))));
    }

    /// Publishes a multi-MIME [`ClipboardOffer`](crate::ClipboardOffer) on Linux's primary selection
    /// (Wayland `zwp_primary_selection_v1` / data-control, or X11 `PRIMARY`) without changing
    /// `CLIPBOARD`. Empty offers and non-Linux platforms fire `on_lost` and do nothing.
    pub fn offer_primary_selection_formats(&mut self, offer: crate::ClipboardOffer) {
        self.set_primary_selection_inner(PrimaryOfferRequest::Formats(offer));
    }

    /// Request a clipboard write from the shell after this handler finishes.
    pub fn copy(&mut self, text: impl Into<String>) {
        self.copy_text_inner(text.into());
    }

    /// Like [`Tx::copy`], and calls `on_result` on a later frame with `Ok(())` once the OS or
    /// browser clipboard accepts the write, or `Err(CopyError)` when superseded by a newer
    /// clipboard write or rejected by the OS/browser clipboard.
    ///
    /// On Linux (X11/Wayland), `Ok(())` confirms the clipboard backend accepted the payload; it
    /// does not guarantee durable selection ownership if another application claims it later.
    ///
    /// ```
    /// # use rune::Tx;
    /// # struct App { copied: bool }
    /// # fn _copy(tx: &mut Tx) {
    /// tx.copy_then("Ship it", |s: &mut App, res, _| s.copied = res.is_ok());
    /// # }
    /// ```
    pub fn copy_then<S: 'static>(
        &mut self,
        text: impl Into<String>,
        on_result: impl FnOnce(&mut S, Result<(), crate::CopyError>, &mut Tx) + 'static,
    ) {
        self.copy_text_then_inner(text.into(), Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_result(s, Self::map_copy_result(result), tx); }
        }));
    }

    /// [`Self::copy_then`] delivering the active state via [`StateAccess`] so non-generic handlers
    /// can observe clipboard write outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_result` to skip cleanly if a playground stage was
    /// dropped.
    pub fn copy_then_erased(
        &mut self,
        text: impl Into<String>,
        on_result: impl FnOnce(StateAccess<'_>, Result<(), crate::CopyError>, &mut Tx) + 'static,
    ) {
        self.copy_text_then_inner(text.into(), Box::new(move |s, result, tx| {
            on_result(StateAccess::new(s), Self::map_copy_result(result), tx);
        }));
    }

    /// Copy several forms at once: plain text for every app, HTML and RTF for apps that paste
    /// formatting (Mail, Notes, Pages, Google Docs), an image, and files for a file manager.
    /// macOS writes every form. Windows and Linux write one: the files if there are any, else
    /// the image, else the HTML beside the text, else the text. The web writes text, HTML and
    /// the image. Forms a platform can't hold are skipped silently.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::{ClipboardContent, ClipboardImage, Tx};
    /// # fn _copy(tx: &mut Tx, image: ClipboardImage, path: PathBuf) {
    /// tx.copy_rich(ClipboardContent::new("Ship it").with_html("<b>Ship</b> it"));
    /// tx.copy_rich(ClipboardContent::default().with_image(image));
    /// tx.copy_rich(ClipboardContent::default().with_files([path]));
    /// # }
    /// ```
    pub fn copy_rich(&mut self, content: crate::ClipboardContent) {
        self.set_copy(crate::ClipboardWrite::new(content), None);
    }

    /// Copies `text`, with `html` as its formatting when there is any, as a browser does
    /// ([`Tx::copy_rich`]), else as plain text ([`Tx::copy`]).
    #[doc(hidden)] pub fn copy_text_or_html(&mut self, text: String, html: Option<String>) {
        match html {
            Some(html) => self.copy_rich(crate::ClipboardContent::new(text).with_html(html)),
            None => self.copy(text),
        }
    }

    /// Like [`Tx::copy_rich`], and calls `on_result` on a later frame with `Ok(())` once the OS
    /// or browser clipboard accepts the write, or `Err(CopyError)` when superseded by a newer
    /// clipboard write or rejected by the OS/browser clipboard.
    ///
    /// On Linux (X11/Wayland), `Ok(())` confirms the clipboard backend accepted the payload; it
    /// does not guarantee durable selection ownership if another application claims it later.
    ///
    /// ```
    /// # use rune::{ClipboardContent, Tx};
    /// # struct App { copy_error: Option<String> }
    /// # fn _copy(tx: &mut Tx) {
    /// let content = ClipboardContent::new("Ship it").with_html("<b>Ship</b> it");
    /// tx.copy_rich_then(content, |s: &mut App, res, _| {
    ///     s.copy_error = res.err().map(|e| e.to_string());
    /// });
    /// # }
    /// ```
    pub fn copy_rich_then<S: 'static>(
        &mut self,
        content: crate::ClipboardContent,
        on_result: impl FnOnce(&mut S, Result<(), crate::CopyError>, &mut Tx) + 'static,
    ) {
        self.set_copy_with_fn(crate::ClipboardWrite::new(content), Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_result(s, Self::map_copy_result(result), tx); }
        }));
    }

    /// [`Self::copy_rich_then`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe rich clipboard write outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_result` to skip cleanly if a playground stage was
    /// dropped.
    pub fn copy_rich_then_erased(
        &mut self,
        content: crate::ClipboardContent,
        on_result: impl FnOnce(StateAccess<'_>, Result<(), crate::CopyError>, &mut Tx) + 'static,
    ) {
        self.set_copy_with_fn(crate::ClipboardWrite::new(content), Box::new(move |s, result, tx| {
            on_result(StateAccess::new(s), Self::map_copy_result(result), tx);
        }));
    }

    /// Copy an image an [`ImageCache`](crate::ImageCache) decoded as PNG, encoded off the event
    /// thread on the clipboard worker (on the web, encoded off the main thread in a Web Worker
    /// over `CompressionStream("deflate")` inside a `ClipboardItem` `Promise<Blob>` created
    /// during the user gesture—Chrome 80+, Firefox 113+, Safari 16.4+; time-sliced async
    /// `CompressionStream` if CSP blocks `blob:` workers; synchronous Rust fallback on older
    /// browsers without `CompressionStream`), with no second decode.
    ///
    /// Copies every format the cache draws: PNG, JPEG (EXIF-oriented, ICC converted to sRGB),
    /// WebP and GIF (animated images copy frame 0, not the currently displayed frame), AVIF
    /// stills natively (first frame on web), and SVG loaded via `ImageCache::load` at its
    /// rounded intrinsic size up to 4096 px/side (`ImageCache::svg` rasterized smaller copies
    /// at its rasterized size). Opaque 8-bit sRGB pixels round-trip bit-exactly; translucent
    /// pixels round-trip through premultiplied 8-bit sRGB mip 0 (see
    /// [`Image::to_rgba`](crate::Image::to_rgba)) and `alpha == 0` zeroes RGB. An image still
    /// decoding, failed, over 64 megapixels / [`MAX_IMAGE_BYTES`](crate::clipboard::MAX_IMAGE_BYTES),
    /// or superseded by a newer clipboard write leaves the clipboard untouched. Use
    /// [`Tx::copy_image_then`] to hear the outcome.
    ///
    /// ```
    /// # use rune::{Image, Tx};
    /// # fn _copy(tx: &mut Tx, image: &Image) {
    /// tx.copy_image(image);
    /// # }
    /// ```
    pub fn copy_image(&mut self, image: &crate::Image) {
        self.set_copy(crate::ClipboardWrite::image(image.clone()), None);
    }

    /// Like [`Tx::copy_image`], and calls `on_result` on a later frame with `Ok(())` once the
    /// image is on the clipboard or `Err(CopyImageError)` when it could not be copied (still
    /// decoding, decode failed, over 64 megapixels or
    /// [`MAX_IMAGE_BYTES`](crate::clipboard::MAX_IMAGE_BYTES), superseded by a newer clipboard
    /// write, or rejected by the OS/browser clipboard).
    ///
    /// ```
    /// # use rune::{Image, Tx};
    /// # struct App { copy_error: Option<String> }
    /// # fn _copy(tx: &mut Tx, image: &Image) {
    /// tx.copy_image_then(image, |s: &mut App, res, _| {
    ///     s.copy_error = res.err().map(|e| e.to_string());
    /// });
    /// # }
    /// ```
    pub fn copy_image_then<S: 'static>(
        &mut self,
        image: &crate::Image,
        on_result: impl FnOnce(&mut S, Result<(), crate::CopyImageError>, &mut Tx) + 'static,
    ) {
        self.copy_image_then_inner(image, Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_result(s, result, tx); }
        }));
    }

    /// [`Self::copy_image_then`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe image clipboard write outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_result` to skip cleanly if a playground stage was
    /// dropped.
    pub fn copy_image_then_erased(
        &mut self,
        image: &crate::Image,
        on_result: impl FnOnce(StateAccess<'_>, Result<(), crate::CopyImageError>, &mut Tx) + 'static,
    ) {
        self.copy_image_then_inner(image, Box::new(move |s, result, tx| {
            on_result(StateAccess::new(s), result, tx);
        }));
    }

    /// State-independent `copy_image_then`, for Rune's built-in image context menu.
    #[doc(hidden)] pub fn copy_image_any(
        &mut self,
        image: &crate::Image,
        on_result: impl FnOnce(Result<(), crate::CopyImageError>, &mut Tx) + 'static,
    ) {
        self.copy_image_then_inner(image, Box::new(move |_, result, tx| on_result(result, tx)));
    }

    /// Exclude this text from clipboard histories and clear it after `clear_after` if unchanged.
    /// The handle reports whether the copy still holds the clipboard, and can clear it early.
    pub fn copy_secret(&mut self, text: impl Into<String>, clear_after: std::time::Duration) -> crate::SecretCopy {
        self.copy_secret_inner(text.into(), clear_after)
    }

    /// Clear the secret Rune copied last, from any window, if the clipboard still holds it
    /// (on lock, say). A secret copy asked for earlier in this handler is dropped.
    pub fn clear_secret_clipboard(&mut self) {
        crate::el::used::mark_clipboard();
        let cold = self.cold_mut();
        if cold.copy.as_ref().is_some_and(crate::ClipboardWrite::is_secret) { cold.copy = None; }
        cold.clear_secret = true;
    }

    /// Withdraw the last non-secret [`ClipboardOffer`](crate::ClipboardOffer) this process wrote
    /// (for example after finishing a cut-and-paste move), leaving the clipboard empty only while
    /// that offer is still owned.
    ///
    /// A newer selection taken by another application, a plain/image copy, and secret copies are
    /// left untouched. A non-secret offer queued earlier in the same handler is dropped and its
    /// `on_lost` notice fires. No-op on web.
    pub fn clear_clipboard_offer(&mut self) { self.clear_clipboard_offer_inner(None); }

    /// Withdraw the non-secret [`ClipboardOffer`](crate::ClipboardOffer) identified by `token` only
    /// while it is still the active owned offer. A stale token (after a newer in-app copy or an
    /// external replacement) does nothing. No-op on web.
    pub fn clear_clipboard_offer_if(&mut self, token: crate::ClipboardOfferToken) {
        self.clear_clipboard_offer_inner(Some(token));
    }

    #[inline(never)]
    fn clear_clipboard_offer_inner(&mut self, token: Option<crate::ClipboardOfferToken>) {
        crate::el::used::mark_clipboard();
        let cold = self.cold_mut();
        let pending_matches = cold.copy.as_ref().is_some_and(|c| {
            !c.is_secret() && c.offer_token().is_some_and(|t| token.is_none_or(|want| want == t))
        });
        if pending_matches {
            if let Some(old) = cold.copy.take() { old.fire_lost(); }
            if let Some(cb) = cold.copy_image_callback.take() { cold.superseded_copy_images.push(cb); }
        }
        cold.clear_offer.push(token);
    }

    /// Read the OS clipboard asynchronously and paste into the focused field or root `on_paste`.
    pub fn request_paste(&mut self) {
        crate::el::used::mark_clipboard();
        let paste = &mut self.cold_mut().paste;
        *paste = paste.saturating_add(1);
    }

    /// Copy a multi-MIME [`ClipboardOffer`](crate::ClipboardOffer) in one atomic clipboard write
    /// (custom MIME types, lazy providers, and optional `on_lost` ownership notice).
    ///
    /// ```
    /// # use rune::{ClipboardOffer, Tx};
    /// # fn _copy(tx: &mut Tx) {
    /// tx.copy_formats(
    ///     ClipboardOffer::new()
    ///         .mime("application/x-my-app", b"payload".to_vec())
    ///         .text("fallback"),
    /// );
    /// # }
    /// ```
    pub fn copy_formats(&mut self, offer: crate::ClipboardOffer) {
        self.set_copy(crate::ClipboardWrite::offer(offer), None);
    }

    /// Like [`Tx::copy_formats`], returning an opaque [`ClipboardOfferToken`](crate::ClipboardOfferToken)
    /// for conditional withdrawal via [`Tx::clear_clipboard_offer_if`].
    pub fn copy_formats_with_token(&mut self, offer: crate::ClipboardOffer) -> crate::ClipboardOfferToken {
        let (write, token) = crate::ClipboardWrite::offer_with_token(offer);
        self.set_copy(write, None);
        token
    }

    /// Like [`Tx::copy_formats_then`], also returning the offer's [`ClipboardOfferToken`](crate::ClipboardOfferToken).
    pub fn copy_formats_then_with_token<S: 'static>(
        &mut self,
        offer: crate::ClipboardOffer,
        on_result: impl FnOnce(&mut S, Result<(), crate::CopyError>, &mut Tx) + 'static,
    ) -> crate::ClipboardOfferToken {
        let (write, token) = crate::ClipboardWrite::offer_with_token(offer);
        self.set_copy_with_fn(write, Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_result(s, Self::map_copy_result(result), tx); }
        }));
        token
    }

    /// Like [`Tx::copy_formats`], and calls `on_result` on a later frame with `Ok(())` once the
    /// clipboard backend accepts the write or `Err(CopyError)` if superseded or rejected.
    pub fn copy_formats_then<S: 'static>(
        &mut self,
        offer: crate::ClipboardOffer,
        on_result: impl FnOnce(&mut S, Result<(), crate::CopyError>, &mut Tx) + 'static,
    ) {
        self.set_copy_with_fn(crate::ClipboardWrite::offer(offer), Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() { on_result(s, Self::map_copy_result(result), tx); }
        }));
    }

    /// [`Self::copy_formats_then`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe multi-MIME clipboard write outcomes without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_result` to skip cleanly if a playground stage was
    /// dropped.
    pub fn copy_formats_then_erased(
        &mut self,
        offer: crate::ClipboardOffer,
        on_result: impl FnOnce(StateAccess<'_>, Result<(), crate::CopyError>, &mut Tx) + 'static,
    ) {
        self.set_copy_with_fn(crate::ClipboardWrite::offer(offer), Box::new(move |s, result, tx| {
            on_result(StateAccess::new(s), Self::map_copy_result(result), tx);
        }));
    }

    #[inline(never)]
    fn push_clipboard_read(&mut self, read: PendingClipboardRead) {
        crate::el::used::mark_clipboard();
        self.cold_mut().clipboard_reads.push(read);
    }

    #[inline(never)]
    fn push_read_content(&mut self, f: ReadFn) {
        self.push_clipboard_read(PendingClipboardRead::Content(
            ClipboardRead(Rc::new(std::cell::Cell::new(Some(f)))),
        ));
    }

    #[inline(never)]
    fn push_read_formats(&mut self, f: FormatsFn) {
        self.push_clipboard_read(PendingClipboardRead::Formats(
            ClipboardFormatsRead(Rc::new(std::cell::Cell::new(Some(f)))),
        ));
    }

    #[inline(never)]
    fn push_read_format(&mut self, mime: String, options: Option<crate::ClipboardReadOptions>, f: FormatReadFn) {
        self.push_clipboard_read(PendingClipboardRead::Format {
            mime,
            options,
            cb: ClipboardFormatRead(Rc::new(std::cell::Cell::new(Some(f)))),
        });
    }

    #[inline(never)]
    fn push_read_primary(&mut self, f: PrimaryReadFn) {
        self.push_clipboard_read(PendingClipboardRead::PrimarySelection(
            PrimarySelectionRead(Rc::new(std::cell::Cell::new(Some(f)))),
        ));
    }

    #[inline(never)]
    fn push_read_primary_format(&mut self, mime: String, options: Option<crate::ClipboardReadOptions>, f: FormatReadFn) {
        self.push_clipboard_read(PendingClipboardRead::PrimarySelectionFormat {
            mime,
            options,
            cb: ClipboardFormatRead(Rc::new(std::cell::Cell::new(Some(f)))),
        });
    }

    #[inline(never)]
    fn push_read_find(&mut self, f: PrimaryReadFn) {
        self.push_clipboard_read(PendingClipboardRead::Find(
            PrimarySelectionRead(Rc::new(std::cell::Cell::new(Some(f)))),
        ));
    }

    #[inline(never)]
    fn copy_find_inner(&mut self, text: String) {
        crate::el::used::mark_clipboard();
        self.cold_mut().find_copy = Some(text);
    }

    /// Read the clipboard off the event thread and hand what it holds to `f`, as an update,
    /// once it arrives: an empty [`ClipboardContent`](crate::ClipboardContent) when it holds
    /// nothing readable. HTML is sanitised, and on macOS made from RTF when that's all there
    /// is. Nothing is pasted anywhere. The web asks the browser, which may prompt or refuse.
    ///
    /// ```
    /// # use rune::Tx;
    /// # struct Composer { preview: Option<String> }
    /// # fn _read(tx: &mut Tx) {
    /// tx.read_clipboard(|s: &mut Composer, content, _| s.preview = content.html().map(Into::into));
    /// # }
    /// ```
    pub fn read_clipboard<S: 'static>(&mut self, f: impl FnOnce(&mut S, &crate::ClipboardContent, &mut Tx) + 'static) {
        self.push_read_content(Box::new(move |s, content, tx| {
            if let Some(s) = s.cast::<S>() { f(s, content, tx); }
        }));
    }

    /// [`Self::read_clipboard`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can read clipboard contents without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_clipboard_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, &crate::ClipboardContent, &mut Tx) + 'static,
    ) {
        self.push_read_content(Box::new(move |s, content, tx| f(StateAccess::new(s), content, tx)));
    }

    /// Inspects the MIME types currently offered by the OS clipboard off the event thread and
    /// delivers them to `f` on a later frame.
    pub fn clipboard_formats<S: 'static>(&mut self, f: impl FnOnce(&mut S, Vec<String>, &mut Tx) + 'static) {
        self.push_read_formats(Box::new(move |s, formats, tx| {
            if let Some(s) = s.cast::<S>() { f(s, formats, tx); }
        }));
    }

    /// [`Self::clipboard_formats`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect offered clipboard MIME types without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn clipboard_formats_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, Vec<String>, &mut Tx) + 'static,
    ) {
        self.push_read_formats(Box::new(move |s, formats, tx| f(StateAccess::new(s), formats, tx)));
    }

    /// Reads raw bytes for a specific `mime` type from the OS clipboard off the event thread and
    /// delivers `Some(bytes)` (or `None` if unavailable) to `f` on a later frame.
    pub fn read_clipboard_format<S: 'static>(
        &mut self,
        mime: impl Into<String>,
        f: impl FnOnce(&mut S, Option<Vec<u8>>, &mut Tx) + 'static,
    ) {
        self.push_read_format(mime.into(), None, Box::new(move |s, res, tx| {
            if let Some(s) = s.cast::<S>() { f(s, res.ok(), tx); }
        }));
    }

    /// [`Self::read_clipboard_format`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can read raw clipboard MIME bytes without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_clipboard_format_erased(
        &mut self,
        mime: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<Vec<u8>>, &mut Tx) + 'static,
    ) {
        self.push_read_format(mime.into(), None, Box::new(move |s, res, tx| f(StateAccess::new(s), res.ok(), tx)));
    }

    /// Reads raw bytes for a specific `mime` type from the OS clipboard off the event thread with
    /// caller-selected byte limits, idle timeout, and optional cancellation
    /// ([`ClipboardReadOptions`](crate::ClipboardReadOptions)), delivering a typed
    /// `Result<Vec<u8>, ClipboardReadError>` to `f` on a later frame.
    pub fn read_clipboard_format_with<S: 'static>(
        &mut self,
        mime: impl Into<String>,
        options: crate::ClipboardReadOptions,
        f: impl FnOnce(&mut S, Result<Vec<u8>, crate::ClipboardReadError>, &mut Tx) + 'static,
    ) {
        self.push_read_format(mime.into(), Some(options), Box::new(move |s, res, tx| {
            if let Some(s) = s.cast::<S>() { f(s, res, tx); }
        }));
    }

    /// [`Self::read_clipboard_format_with`] delivering the active state via [`StateAccess`].
    pub fn read_clipboard_format_with_erased(
        &mut self,
        mime: impl Into<String>,
        options: crate::ClipboardReadOptions,
        f: impl FnOnce(StateAccess<'_>, Result<Vec<u8>, crate::ClipboardReadError>, &mut Tx) + 'static,
    ) {
        self.push_read_format(mime.into(), Some(options), Box::new(move |s, res, tx| f(StateAccess::new(s), res, tx)));
    }

    /// Reads the Linux primary selection (Wayland's `PRIMARY` / X11's `PRIMARY`) off the event
    /// thread and delivers its plain text to `f` on a later frame: `Some(text)` when non-empty
    /// text is available, or `None` when empty, unavailable, or on platforms without a primary
    /// selection (Windows, macOS, web, Android, iOS). Nothing is pasted anywhere.
    ///
    /// Use this in custom views (such as a terminal grid or canvas) that handle middle-click
    /// paste themselves alongside [`Tx::offer_primary_selection`].
    ///
    /// ```
    /// # use rune::Tx;
    /// # struct Term { pasted: Option<String> }
    /// # fn _middle_click(tx: &mut Tx) {
    /// tx.read_primary_selection(|s: &mut Term, text, _| s.pasted = text);
    /// # }
    /// ```
    pub fn read_primary_selection<S: 'static>(
        &mut self,
        f: impl FnOnce(&mut S, Option<String>, &mut Tx) + 'static,
    ) {
        self.push_read_primary(Box::new(move |s, text, tx| {
            if let Some(s) = s.cast::<S>() { f(s, text, tx); }
        }));
    }

    /// [`Self::read_primary_selection`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can read Linux primary-selection text without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_primary_selection_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, Option<String>, &mut Tx) + 'static,
    ) {
        self.push_read_primary(Box::new(move |s, text, tx| f(StateAccess::new(s), text, tx)));
    }

    /// Reads raw bytes for a specific `mime` type from the Linux primary selection off the event
    /// thread and delivers `Some(bytes)` (or `None` if unavailable or on platforms without a
    /// primary selection) to `f` on a later frame.
    ///
    /// ```
    /// # use rune::Tx;
    /// # struct Term { raw: Option<Vec<u8>> }
    /// # fn _middle_click(tx: &mut Tx) {
    /// tx.read_primary_selection_format("text/plain;charset=utf-8", |s: &mut Term, data, _| {
    ///     s.raw = data;
    /// });
    /// # }
    /// ```
    pub fn read_primary_selection_format<S: 'static>(
        &mut self,
        mime: impl Into<String>,
        f: impl FnOnce(&mut S, Option<Vec<u8>>, &mut Tx) + 'static,
    ) {
        self.push_read_primary_format(mime.into(), None, Box::new(move |s, res, tx| {
            if let Some(s) = s.cast::<S>() { f(s, res.ok(), tx); }
        }));
    }

    /// [`Self::read_primary_selection_format`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can read raw Linux primary-selection MIME bytes without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_primary_selection_format_erased(
        &mut self,
        mime: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<Vec<u8>>, &mut Tx) + 'static,
    ) {
        self.push_read_primary_format(mime.into(), None, Box::new(move |s, res, tx| f(StateAccess::new(s), res.ok(), tx)));
    }

    /// Reads raw bytes for a specific `mime` type from the Linux primary selection off the event
    /// thread with caller-selected byte limits, idle timeout, and optional cancellation
    /// ([`ClipboardReadOptions`](crate::ClipboardReadOptions)), delivering a typed
    /// `Result<Vec<u8>, ClipboardReadError>` to `f` on a later frame.
    pub fn read_primary_selection_format_with<S: 'static>(
        &mut self,
        mime: impl Into<String>,
        options: crate::ClipboardReadOptions,
        f: impl FnOnce(&mut S, Result<Vec<u8>, crate::ClipboardReadError>, &mut Tx) + 'static,
    ) {
        self.push_read_primary_format(mime.into(), Some(options), Box::new(move |s, res, tx| {
            if let Some(s) = s.cast::<S>() { f(s, res, tx); }
        }));
    }

    /// [`Self::read_primary_selection_format_with`] delivering the active state via
    /// [`StateAccess`].
    pub fn read_primary_selection_format_with_erased(
        &mut self,
        mime: impl Into<String>,
        options: crate::ClipboardReadOptions,
        f: impl FnOnce(StateAccess<'_>, Result<Vec<u8>, crate::ClipboardReadError>, &mut Tx) + 'static,
    ) {
        self.push_read_primary_format(mime.into(), Some(options), Box::new(move |s, res, tx| f(StateAccess::new(s), res, tx)));
    }

    /// Writes plain UTF-8 text to the macOS shared Find pasteboard (`NSPasteboardNameFind`, used
    /// by `Cmd+E` "Use Selection for Find" and `Cmd+G` across native macOS apps) off the event
    /// thread. Does not touch the standard clipboard.
    ///
    /// Clean no-op on platforms without a dedicated Find pasteboard (Windows, Linux, web, iOS,
    /// Android).
    pub fn copy_find(&mut self, text: impl Into<String>) {
        self.copy_find_inner(text.into());
    }

    /// Reads plain UTF-8 text from the macOS shared Find pasteboard (`NSPasteboardNameFind`) off
    /// the event thread and delivers `Some(text)` (or `None` when empty or on non-macOS platforms)
    /// to `f` on a later frame. Never falls back to the standard clipboard.
    pub fn read_find<S: 'static>(
        &mut self,
        f: impl FnOnce(&mut S, Option<String>, &mut Tx) + 'static,
    ) {
        self.push_read_find(Box::new(move |s, text, tx| {
            if let Some(s) = s.cast::<S>() { f(s, text, tx); }
        }));
    }

    /// [`Self::read_find`] delivering the active state via [`StateAccess`] so non-generic handlers
    /// can read the macOS Find pasteboard without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_find_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, Option<String>, &mut Tx) + 'static,
    ) {
        self.push_read_find(Box::new(move |s, text, tx| f(StateAccess::new(s), text, tx)));
    }

    /// Queues a plain-text clipboard write only when `CLIPBOARD_HOOK` is already registered,
    /// avoiding statically rooting `rune-transfer` from built-in fallback UI (such as panic recovery).
    #[doc(hidden)] pub fn copy_if_registered(&mut self, text: impl Into<String>) {
        if crate::hooks::clipboard_hook_registered() {
            self.copy_if_registered_inner(text.into());
        }
    }

    #[inline(never)]
    fn copy_if_registered_inner(&mut self, text: String) {
        let cold = self.cold_mut();
        if let Some(old_copy) = cold.copy.take() {
            old_copy.fire_lost();
        }
        if let Some(old) = cold.copy_image_callback.take() {
            cold.superseded_copy_images.push(old);
        }
        cold.copy = Some(crate::ClipboardWrite::new(crate::ClipboardContent::new(text)));
        cold.copy_image_callback = None;
    }

    #[doc(hidden)] pub fn copy_write_count(&self) -> u32 {
        self.cold().map_or(0, |c| c.copy_writes)
    }

    #[doc(hidden)] pub fn has_pending_copy(&self) -> bool {
        self.cold().is_some_and(|c| c.copy.as_ref().is_some_and(|w| !w.is_cancelled()))
    }
}