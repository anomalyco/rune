#![forbid(unsafe_code)]

//! Pending clipboard write payload (`ClipboardWrite`) and async write-staleness stamp.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::content::{ClipboardContent, ClipboardImage, CopyImageError, MAX_IMAGE_BYTES, valid_image_size};
use super::offer::{ClipboardOffer, ClipboardOfferToken};
use super::secret::{SecretCopy, Slot, Unwritten};
use super::{CopyReply, Route};

/// Monotonic generation and OS clipboard revision captured when a write was queued, so a slow
/// background encode never overwrites a newer in-app or external-app clipboard write.
#[derive(Clone)]
pub(super) struct WriteStamp {
    generation: u64,
    latest: Arc<AtomicU64>,
    revision_before: Option<u64>,
}

impl WriteStamp {
    fn superseded_in_app(&self) -> bool {
        self.latest.load(Ordering::Acquire) != self.generation
    }

    pub(super) fn superseded(&self, current_rev: Option<u64>, last_own_rev: Option<u64>) -> bool {
        if self.superseded_in_app() {
            return true;
        }
        let (Some(before), Some(now)) = (self.revision_before, current_rev) else {
            return false;
        };
        now != before && last_own_rev != Some(now)
    }
}

/// An image or pixel handle waiting to be encoded as PNG off the event thread.
#[derive(Clone)]
pub(super) enum PendingImage {
    Image(rune_image::Image),
    Pixels(rune_image::Pixels),
}

/// A pending clipboard write. Debug output never includes its contents.
#[derive(Clone)]
pub struct ClipboardWrite {
    pub(super) content: ClipboardContent,
    pub(super) offer: Option<ClipboardOffer>,
    pub(super) offer_token: Option<ClipboardOfferToken>,
    pub(super) clear_after: Option<Duration>,
    secret: Option<Arc<Unwritten>>,
    /// A decoded image or `Pixels` handle to copy, encoded as PNG where the write is carried out.
    pub(super) image: Option<PendingImage>,
    /// Straight-alpha sRGB RGBA8 retained beside the encoded PNG so Windows (`CF_DIBV5`)
    /// writes without decoding the PNG back to pixels.
    #[cfg(target_os = "windows")]
    pub(super) encoded_rgba: Option<(u32, u32, Arc<[u8]>)>,
    pub(super) stamp: Option<WriteStamp>,
    copy_image_id: Option<u64>,
    pub(super) copy_reply: Option<CopyReply>,
}

impl ClipboardWrite {
    pub fn new(content: ClipboardContent) -> Self {
        Self {
            content,
            offer: None,
            offer_token: None,
            clear_after: None,
            secret: None,
            image: None,
            #[cfg(target_os = "windows")]
            encoded_rgba: None,
            stamp: None,
            copy_image_id: None,
            copy_reply: None,
        }
    }

    /// Multi-MIME clipboard write carrying every format and optional `on_lost` callback.
    pub fn offer(offer: ClipboardOffer) -> Self {
        Self::offer_with_token(offer).0
    }

    /// Like [`Self::offer`], also returning the freshly minted [`ClipboardOfferToken`].
    pub fn offer_with_token(offer: ClipboardOffer) -> (Self, ClipboardOfferToken) {
        let content = offer.to_content();
        let token = ClipboardOfferToken::next();
        (Self { offer: Some(offer), offer_token: Some(token), ..Self::new(content) }, token)
    }

    pub fn clipboard_offer(&self) -> Option<&ClipboardOffer> {
        self.offer.as_ref()
    }

    /// Opaque identity of a [`ClipboardOffer`] write, if this write carries one.
    #[inline]
    pub fn offer_token(&self) -> Option<ClipboardOfferToken> {
        self.offer_token
    }

    pub fn fire_lost(&self) {
        if let Some(offer) = &self.offer {
            offer.fire_lost();
        }
    }

    /// `Tx::copy_image`: the image alone, encoded off the event thread on native platforms.
    pub fn image(image: rune_image::Image) -> Self {
        Self { image: Some(PendingImage::Image(image)), ..Self::new(ClipboardContent::default()) }
    }

    /// Internal `Pixels` copy path (for default image context menus): copies any `El::pixels`
    /// or `El::pixels_fit` element off the event thread without storing an `Image` handle.
    #[allow(dead_code)]
    pub fn pixels(pixels: rune_image::Pixels) -> Self {
        Self { image: Some(PendingImage::Pixels(pixels)), ..Self::new(ClipboardContent::default()) }
    }

    #[cfg(any(
        target_arch = "wasm32",
        all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))
    ))]
    #[doc(hidden)]
    pub fn has_pending_image(&self) -> bool {
        self.image.is_some()
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    #[doc(hidden)]
    pub fn has_own_pills(&self) -> bool {
        self.content.html().is_some_and(|h| h.contains("<span data-pill="))
    }

    /// Copies mip-0 or straight RGBA bytes directly into a `Uint8Array` for off-main-thread
    /// un-premultiplication and PNG encoding in a Web Worker, avoiding per-pixel work on the UI thread.
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub fn extract_web_pixels(&mut self) -> Result<(u32, u32, js_sys::Uint8Array, bool), CopyImageError> {
        let Some(pending) = self.image.take() else {
            return Err(CopyImageError::NotReady);
        };
        let pack = |cp: rune_image::CopyPixels<'_>| -> Result<(u32, u32, js_sys::Uint8Array, bool), CopyImageError> {
            let (w, h, slice, premul) = match &cp {
                rune_image::CopyPixels::Straight { width, height, bytes } => (*width, *height, bytes.as_ref(), false),
                rune_image::CopyPixels::PremulMip0 { width, height, bytes } => (*width, *height, *bytes, true),
            };
            if !valid_image_size(w, h) {
                return Err(CopyImageError::TooLarge);
            }
            Ok((w, h, js_sys::Uint8Array::from(slice), premul))
        };
        match pending {
            PendingImage::Image(image) => {
                if let Some(err) = image.error() {
                    return Err(CopyImageError::DecodeFailed(err.clone()));
                }
                if !image.is_ready() {
                    return Err(CopyImageError::NotReady);
                }
                image.with_copy_pixels(pack).unwrap_or(Err(CopyImageError::NotReady))
            }
            PendingImage::Pixels(pixels) => {
                pixels.with_copy_pixels(pack).unwrap_or(Err(CopyImageError::NotReady))
            }
        }
    }

    pub fn set_copy_image_id(&mut self, id: u64) {
        self.copy_image_id = Some(id);
    }

    pub fn take_copy_image_id(&mut self) -> Option<u64> {
        self.copy_image_id.take()
    }

    #[doc(hidden)]
    pub fn copy_image_id(&self) -> Option<u64> {
        self.copy_image_id
    }

    /// Monotonic completion identifier for clipboard writes that registered a result callback
    /// (`Tx::copy_then`, `Tx::copy_rich_then`, `Tx::copy_formats_then`, `Tx::copy_image_then`,
    /// and their `*_erased` variants), passed back to `Runtime::complete_copy` once the host
    /// finishes or rejects the write.
    ///
    /// Returns `None` for fire-and-forget writes (`Tx::copy`, `Tx::copy_rich`, `Tx::copy_image`,
    /// `Tx::copy_formats`, `Tx::copy_secret`, or built-in field copy) that registered no
    /// completion callback.
    #[inline]
    pub fn id(&self) -> Option<u64> {
        self.copy_image_id
    }

    #[doc(hidden)]
    pub fn attach_copy_reply(&mut self, reply: CopyReply) {
        self.copy_reply = Some(reply);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn take_copy_reply(&mut self) -> Option<CopyReply> {
        self.copy_reply.take()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn stamp(&mut self, generation: u64, latest: Arc<AtomicU64>, revision_before: Option<u64>) {
        self.stamp = Some(WriteStamp { generation, latest, revision_before });
    }

    /// Encodes the decoded image this write copies as PNG, into its content. Returns an error
    /// when the image is still decoding, failed to decode, or exceeds clipboard size limits;
    /// the write then leaves the clipboard as it was.
    #[doc(hidden)]
    pub fn encode_image(&mut self) -> Result<(), CopyImageError> {
        let Some(pending) = self.image.take() else {
            return Ok(());
        };
        let (w, h, rgba) = match pending {
            PendingImage::Image(image) => {
                if let Some(err) = image.error() {
                    return Err(CopyImageError::DecodeFailed(err.clone()));
                }
                if !image.is_ready() {
                    return Err(CopyImageError::NotReady);
                }
                let Some(px) = image.to_rgba() else {
                    return Err(CopyImageError::NotReady);
                };
                px
            }
            PendingImage::Pixels(pixels) => {
                let Some(px) = pixels.to_rgba() else {
                    return Err(CopyImageError::NotReady);
                };
                px
            }
        };
        if !valid_image_size(w, h) {
            return Err(CopyImageError::TooLarge);
        }
        let png_bytes = crate::drag_out::encode_png(w, h, &rgba)
            .ok_or_else(|| CopyImageError::Failed("failed to encode PNG".into()))?;
        if png_bytes.len() > MAX_IMAGE_BYTES {
            return Err(CopyImageError::TooLarge);
        }
        let png = ClipboardImage::from_png(png_bytes).ok_or(CopyImageError::TooLarge)?;
        #[cfg(target_os = "windows")]
        {
            self.encoded_rgba = Some((w, h, Arc::from(rgba)));
        }
        self.content = std::mem::take(&mut self.content).with_image(png);
        Ok(())
    }

    /// Secrets are plain text only: no HTML or RTF copy of a password lingers.
    pub fn secret(text: String, clear_after: Duration) -> (Self, SecretCopy) {
        let slot = Arc::new(Slot::default());
        let write = Self {
            content: ClipboardContent::new(text),
            offer: None,
            offer_token: None,
            clear_after: Some(clear_after),
            secret: Some(Arc::new(Unwritten(slot.clone()))),
            image: None,
            #[cfg(target_os = "windows")]
            encoded_rgba: None,
            stamp: None,
            copy_image_id: None,
            copy_reply: None,
        };
        (write, SecretCopy(slot))
    }

    /// Everything this write puts on the clipboard. A `Tx::copy_image` write has no image here
    /// until it is carried out, when its PNG is encoded.
    pub fn content(&self) -> &ClipboardContent {
        &self.content
    }

    pub fn is_secret(&self) -> bool {
        self.clear_after.is_some()
    }

    /// Whether this queued secret write has been cancelled (for example via
    /// [`SecretCopy::clear_now`]) before reaching the clipboard backend.
    pub fn is_cancelled(&self) -> bool {
        self.slot().is_some_and(|s| s.cancelled())
    }

    #[doc(hidden)]
    pub fn slot(&self) -> Option<&Arc<Slot>> {
        self.secret.as_ref().map(|u| &u.0)
    }

    #[doc(hidden)]
    pub fn bind(&self, route: Route) {
        if let Some(slot) = self.slot() {
            slot.route.set(route).ok();
        }
    }
}


impl std::ops::Deref for ClipboardWrite {
    type Target = str;
    fn deref(&self) -> &str {
        self.content.text()
    }
}

impl std::fmt::Debug for ClipboardWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardWrite")
            .field("clear_after", &self.clear_after)
            .finish_non_exhaustive()
    }
}
