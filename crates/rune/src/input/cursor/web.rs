//! `Cursor::Image` on web: the canvas's CSS cursor names the PNG itself at 2x, so the browser
//! decodes it and draws it at its size in points, and the wasm build carries no PNG decoder for
//! cursors. winit's custom cursors would need the pixels and draw them in CSS pixels, twice too
//! big on a 2x display.
//!
//! winit holds the arrow while Rune's CSS shows, so it has no cursor of its own to put back over
//! it, and [`forget`] clears the CSS before winit sets the next shape.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

use winit::event_loop::ActiveEventLoop;
use winit::platform::web::WindowExtWebSys;
use winit::window::{CursorIcon, Window};

use crate::cursor::CursorImage;
use crate::cursor::image::{MAX_ENTRIES, css};
use crate::platform::web::platform::{object_url, revoke_url, set_cursor};

thread_local! {
    /// The CSS for each image set so far, oldest first, with the object URL it holds; `None` for
    /// an image that isn't a PNG Rune takes, logged once.
    static MADE: RefCell<VecDeque<(CursorImage, Option<(String, String)>)>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) fn set(window: &Arc<Window>, image: CursorImage, _scale: f32) {
    window.set_cursor(CursorIcon::Default);
    let Some(canvas) = window.canvas() else { return };
    if let Some(css) = made(image) { set_cursor(&canvas, &css); }
}

pub(super) fn forget(window: &Arc<Window>) {
    if let Some(canvas) = window.canvas() { set_cursor(&canvas, ""); }
}

pub(super) fn make_pending(_: &ActiveEventLoop) {}

fn made(image: CursorImage) -> Option<String> {
    let mut rejected = None;
    let css = MADE.with(|made| {
        let mut made = made.borrow_mut();
        match made.iter().position(|(key, _)| *key == image) {
            Some(i) => {
                if i + 1 < made.len()
                    && let Some(entry) = made.remove(i)
                {
                    made.push_back(entry);
                }
                made.back().and_then(|(_, entry)| entry.as_ref().map(|(css, _)| css.clone()))
            }
            None => {
                let url = object_url(image.bytes(), "image/png");
                let entry = match css(image, &url) {
                    Ok(css) => Some((css, url)),
                    Err(problem) => {
                        revoke_url(&url);
                        let msg = format!("cursor image ({} bytes) shows the arrow instead: {problem}", image.bytes().len());
                        eprintln!("rune: {msg}");
                        rejected = Some(msg);
                        None
                    }
                };
                let css = entry.as_ref().map(|(css, _)| css.clone());
                made.push_back((image, entry));
                if made.len() > MAX_ENTRIES && let Some((_, Some((_, url)))) = made.pop_front() { revoke_url(&url); }
                css
            }
        }
    });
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
