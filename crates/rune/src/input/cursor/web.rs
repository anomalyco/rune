//! `Cursor::Image` on web: the canvas's CSS cursor names a PNG `Blob` URL at its declared scale
//! (`image-set(url("blob:...") {scale}x) {hot_pt_x} {hot_pt_y}, auto`), so the browser decodes
//! it and draws it at its size in points on any display. Static PNG cursors pass their bytes
//! through unchanged; runtime RGBA cursors are PNG-encoded once and cached inside the 32-entry
//! web LRU cache, revoking evicted `Blob` URLs cleanly.
//!
//! winit holds the arrow while Rune's CSS shows, so it has no cursor of its own to put back over
//! it, and [`forget`] clears the CSS before winit sets the next shape.

use std::collections::VecDeque;

#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::sync::Arc;

#[cfg(target_arch = "wasm32")]
use rune_window::event_loop::ActiveEventLoop;
#[cfg(target_arch = "wasm32")]
use rune_window::platform::web::WindowExtWebSys;
#[cfg(target_arch = "wasm32")]
use rune_window::window::{CursorIcon, Window};

use crate::cursor::CursorImage;
use crate::cursor::image::{MAX_ENTRIES, format_css, web_prepare};
#[cfg(target_arch = "wasm32")]
use crate::platform::web::platform::{object_url, revoke_url, set_cursor};

/// Bounded 32-entry LRU cache of CSS `cursor` strings and their backing PNG `Blob` URLs.
/// `None` remembers a rejected or evicted image so it is logged once.
pub(crate) struct WebCursorCache {
    entries: VecDeque<(CursorImage, Option<(String, String)>)>,
}

impl WebCursorCache {
    pub(crate) const fn new() -> Self {
        Self { entries: VecDeque::new() }
    }

    /// Returns `(css, rejected_message)` for `image`, creating a PNG `Blob` URL via `make_url` on
    /// miss and revoking evicted `Blob` URLs via `revoke` once the cache exceeds [`MAX_ENTRIES`].
    pub(crate) fn get(
        &mut self,
        image: CursorImage,
        make_url: impl FnOnce(&[u8], &str) -> String,
        mut revoke: impl FnMut(&str),
    ) -> (Option<String>, Option<String>) {
        if let Some(i) = self.entries.iter().position(|(key, _)| *key == image) {
            if i + 1 < self.entries.len()
                && let Some(entry) = self.entries.remove(i)
            {
                self.entries.push_back(entry);
            }
            let css = self.entries.back().and_then(|(_, entry)| entry.as_ref().map(|(css, _)| css.clone()));
            return (css, None);
        }

        let mut rejected = None;
        let entry = match web_prepare(image) {
            Ok((png, size, hot_pt, scale)) => {
                let url = make_url(&png, "image/png");
                let css = format_css(size, hot_pt, scale, &url);
                Some((css, url))
            }
            Err((len, problem)) => {
                let msg = format!("cursor image ({len} bytes) shows the arrow instead: {problem}");
                eprintln!("rune: {msg}");
                rejected = Some(msg);
                None
            }
        };
        let css = entry.as_ref().map(|(css, _)| css.clone());
        self.entries.push_back((image, entry));
        if self.entries.len() > MAX_ENTRIES
            && let Some((_, Some((_, url)))) = self.entries.pop_front()
        {
            revoke(&url);
        }
        (css, rejected)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static MADE: RefCell<WebCursorCache> = const { RefCell::new(WebCursorCache::new()) };
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn set(window: &Arc<Window>, image: CursorImage, _scale: f32) {
    window.set_cursor(CursorIcon::Default);
    let Some(canvas) = window.html_canvas() else { return };
    if let Some(css) = made(image) {
        set_cursor(&canvas, &css);
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn forget(window: &Arc<Window>) {
    if let Some(canvas) = window.html_canvas() {
        set_cursor(&canvas, "");
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn make_pending(_: &ActiveEventLoop) {}

#[cfg(target_arch = "wasm32")]
fn made(image: CursorImage) -> Option<String> {
    let (css, rejected) = MADE.with(|made| made.borrow_mut().get(image, object_url, revoke_url));
    if let Some(msg) = rejected {
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Image,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ImageCursorRejected,
            None,
            &msg,
        );
    }
    css
}
