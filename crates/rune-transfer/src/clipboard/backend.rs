//! The OS (or in-memory) clipboard the worker drives.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use rune_core::zeroize::Zeroizing;

use super::{ClipboardContent, ClipboardOffer, ClipboardWrite};

pub(super) trait Backend {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String>;
    fn write_offer(&mut self, offer: &ClipboardOffer, _secret: bool) -> Result<(), String> {
        self.write(&ClipboardWrite::new(offer.to_content()))
    }
    fn text(&mut self) -> Option<Zeroizing<String>>;
    /// Every form a paste can use, unsanitised, and the image and files only when asked (`all`):
    /// decoding an image can take a while.
    fn content(&mut self, _all: bool) -> Option<ClipboardContent> { self.text().map(ClipboardContent::from) }
    fn available_formats(&mut self) -> Vec<String> {
        self.content(true).map(|c| ClipboardOffer::from_content(&c).format_names()).unwrap_or_default()
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.content(true).and_then(|c| ClipboardOffer::from_content(&c).resolve(mime))
    }
    fn primary_text(&mut self) -> Option<String> { None }
    fn read_format_with(&mut self, mime: &str, opts: &super::ClipboardReadOptions) -> Result<Vec<u8>, super::ClipboardReadError> {
        if opts.is_cancelled() { return Err(super::ClipboardReadError::Cancelled); }
        opts.apply_to_bytes(self.read_format(mime))
    }
    fn read_primary_format(&mut self, _mime: &str) -> Option<Vec<u8>> { None }
    fn read_primary_format_with(&mut self, mime: &str, opts: &super::ClipboardReadOptions) -> Result<Vec<u8>, super::ClipboardReadError> {
        if opts.is_cancelled() { return Err(super::ClipboardReadError::Cancelled); }
        opts.apply_to_bytes(self.read_primary_format(mime))
    }
    fn find_text(&mut self) -> Option<String> { None }
    fn write_find_text(&mut self, _text: &str) {}
    fn revision(&self) -> Option<u64>;
    fn clear(&mut self) -> Result<(), String>;
    /// Clears the clipboard only if this backend still owns a non-secret selection (used when
    /// `handles_own_lost_notice()` is true). Returns `Ok(true)` when a selection was cleared.
    fn clear_if_owned(&mut self) -> Result<bool, String> { Ok(false) }
    /// True when `revision()` alone proves whether the clipboard still holds our last write
    /// without reading its contents back (iOS 16+, where background reads trigger the paste banner).
    fn revision_only_unchanged(&self) -> bool { false }
    /// True when the backend fires `ClipboardOffer::on_lost` directly from OS ownership-loss
    /// events (Wayland `cancelled`, X11 `SelectionClear`).
    fn handles_own_lost_notice(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn holds_selection(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn set_ownership_wake(&mut self, _wake: Arc<dyn Fn() + Send + Sync>) {}
    #[cfg(not(target_arch = "wasm32"))]
    fn save_targets(&mut self, _timeout: std::time::Duration) -> super::ClipboardHandoffOutcome {
        super::ClipboardHandoffOutcome::Skipped
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn is_alive(&self) -> bool { true }
}
