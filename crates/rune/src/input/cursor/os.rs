//! The OS cursor a winit host last applied.
//!
//! `Cursor::Hidden` sets a transparent cursor image rather than winit's
//! `set_cursor_visible(false)`: on Windows that call also confines the pointer to the centre of
//! a focused window, and its `ShowCursor` count is process-wide. A cursor image is per-window
//! like any other shape, so the OS drops it when the pointer leaves the window or the window
//! goes away.
//!
//! `Cursor::Image` goes through winit's custom cursors, made at the window's scale so the
//! image keeps its size in points. winit makes those only with the event loop at hand, so a
//! window's first use of an image waits for [`make_pending`] before the loop sleeps. On macOS
//! winit would size the image in pixels, twice too big on Retina, so `macos_cursor` sets it.
//! With the window's cursor rects off, nothing in AppKit puts the image back once the system
//! shows another cursor (a window coming or going over the pointer, another app's click-through
//! overlay), so while it holds the pointer the host sets it again every [`REASSERT`], frame or
//! no frame. On web the canvas's CSS names the PNG itself (`cursor/web.rs`).

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::time::Instant;

use winit::event_loop::ActiveEventLoop;
use winit::window::{CursorIcon, Window};

use crate::el::Cursor;

/// How often an image cursor is set again while it holds the pointer and nothing redraws.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const REASSERT: Duration = Duration::from_millis(50);

pub(crate) struct OsCursor {
    applied: (bool, Cursor),
    /// The scale an image cursor was last made at: a window moving to a display with another
    /// scale makes it again.
    scale: f32,
}

impl OsCursor {
    pub(crate) fn new() -> Self {
        OsCursor { applied: (false, Cursor::Default), scale: 0.0 }
    }

    /// Applies `want` while the host is `active` (the pointer is over its window or its hit
    /// area), and the arrow once when it stops being active. winit sets some cursors at once
    /// (Win32 `SetCursor`), so an inactive host must leave the cursor to whichever window has
    /// the pointer.
    pub(crate) fn apply(&mut self, window: &Arc<Window>, want: Cursor, active: bool) {
        let scale = image_scale(window);
        let rescaled = active && os_image(want).is_some() && std::mem::replace(&mut self.scale, scale) != scale;
        let Some(next) = next(&mut self.applied, want, active).or(rescaled.then_some(want)) else {
            self.reassert();
            return;
        };
        #[cfg(target_os = "macos")]
        let Some(next) = crate::platform::macos::cursor::window_cursor(window, next) else { return };
        #[cfg(not(target_os = "macos"))]
        images::forget(window);
        clear::forget(window);
        match next {
            Cursor::Hidden => clear::set(window),
            #[cfg(not(target_os = "macos"))]
            Cursor::Image(image) => images::set(window, image, scale),
            other => {
                // A shape Windows has no system cursor for draws Chromium's picture of it.
                #[cfg(windows)]
                if let Some(image) = os_image(other) {
                    images::set(window, image, scale);
                    return;
                }
                window.set_cursor(icon(other))
            }
        }
    }

    /// When to set the image cursor again: while one holds the pointer, on macOS.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn reassert_at(&self, now: Instant) -> Option<Instant> {
        (cfg!(target_os = "macos") && holds_image(self.applied)).then(|| now + REASSERT)
    }

    /// Whether a macOS image cursor currently owns the pointer.
    #[cfg(target_os = "macos")]
    pub(crate) fn holds_image_cursor(&self) -> bool {
        holds_image(self.applied)
    }

    /// Sets the image cursor again, if one holds the pointer.
    pub(crate) fn reassert(&self) {
        #[cfg(target_os = "macos")]
        if let (true, Cursor::Image(image)) = self.applied { crate::platform::macos::cursor::reassert(image); }
    }
}

/// The 1×1 clear cursor `Cursor::Hidden` sets, one per thread, made the first time a window
/// hides the cursor, before the loop sleeps (`make_pending`): making it takes ~1,000 µs, too
/// long for every window's creation. On web it is kept for the page's life: winit makes a custom
/// cursor asynchronously, and dropping one before it's ready leaves the browser calling a freed
/// closure, as a web app unmounted just after it mounts would.
mod clear {
    use std::cell::{OnceCell, RefCell};
    use std::sync::{Arc, Weak};

    use winit::event_loop::ActiveEventLoop;
    use winit::window::{CustomCursor, Window};

    thread_local! {
        static CLEAR: OnceCell<CustomCursor> = const { OnceCell::new() };
        static PENDING: RefCell<Vec<Weak<Window>>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn set(window: &Arc<Window>) {
        match CLEAR.with(|c| c.get().cloned()) {
            Some(clear) => window.set_cursor(clear),
            None => PENDING.with(|p| p.borrow_mut().push(Arc::downgrade(window))),
        }
    }

    /// Drops a hide `window` asked for and no longer wants.
    pub(super) fn forget(window: &Arc<Window>) {
        PENDING.with(|p| p.borrow_mut().retain(|w| !std::ptr::eq(w.as_ptr(), Arc::as_ptr(window))));
    }

    pub(super) fn make_pending(event_loop: &ActiveEventLoop) {
        let waiting = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
        if waiting.is_empty() { return; }
        let clear = CLEAR.with(|c| c.get_or_init(|| {
            let source = CustomCursor::from_rgba(vec![0u8; 4], 1, 1, 0, 0).expect("a 1x1 cursor image is valid");
            event_loop.create_custom_cursor(source)
        }).clone());
        for window in waiting.iter().filter_map(Weak::upgrade) {
            #[cfg(target_os = "macos")]
            if crate::platform::macos::in_live_resize(&window) {
                PENDING.with(|p| p.borrow_mut().push(Arc::downgrade(&window)));
                continue;
            }
            window.set_cursor(clear.clone());
        }
    }
}

/// The image the OS cursor for `c` is made from, if it's one: an app's, or one the OS lacks.
fn os_image(c: Cursor) -> Option<crate::cursor::CursorImage> {
    match c {
        Cursor::Image(image) => Some(image),
        #[cfg(windows)]
        other => crate::cursor::windows_image(other),
        #[cfg(not(windows))]
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn holds_image(applied: (bool, Cursor)) -> bool {
    matches!(applied, (true, Cursor::Image(_)))
}

/// Pixels per point in the OS cursors made for `window`.
fn image_scale(window: &Window) -> f32 {
    if cfg!(any(target_os = "macos", target_arch = "wasm32")) { crate::cursor::image::SOURCE_SCALE } else { window.scale_factor() as f32 }
}

/// Makes the image cursors windows asked for since the loop last slept, and sets them.
pub(crate) fn make_pending(event_loop: &ActiveEventLoop) {
    #[cfg(not(target_os = "macos"))]
    images::make_pending(event_loop);
    clear::make_pending(event_loop);
}

#[cfg(target_arch = "wasm32")]
use crate::cursor::web as images;

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
mod images {
    use std::cell::RefCell;
    use std::sync::{Arc, Weak};

    use winit::event_loop::ActiveEventLoop;
    use winit::window::{CursorIcon, CustomCursor, Window};

    use crate::cursor::CursorImage;
    use crate::cursor::image::ImageCursors;

    thread_local! {
        static CURSORS: RefCell<ImageCursors<CustomCursor>> = const { RefCell::new(ImageCursors::new()) };
        static PENDING: RefCell<Vec<(Weak<Window>, CursorImage, f32)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn set(window: &Arc<Window>, image: CursorImage, scale: f32) {
        match CURSORS.with(|c| c.borrow_mut().cached(image, scale)) {
            Some(Some(cursor)) => window.set_cursor(cursor),
            Some(None) => window.set_cursor(CursorIcon::Default),
            None => PENDING.with(|p| p.borrow_mut().push((Arc::downgrade(window), image, scale))),
        }
    }

    /// Drops a cursor `window` asked for and no longer wants.
    pub(super) fn forget(window: &Arc<Window>) {
        PENDING.with(|p| p.borrow_mut().retain(|(w, ..)| !std::ptr::eq(w.as_ptr(), Arc::as_ptr(window))));
    }

    pub(super) fn make_pending(event_loop: &ActiveEventLoop) {
        for (window, image, scale) in PENDING.with(|p| std::mem::take(&mut *p.borrow_mut())) {
            let Some(window) = window.upgrade() else { continue };
            let cursor = CURSORS.with(|c| c.borrow_mut().get(image, scale, |d| {
                let side = |n: u32| u16::try_from(n).map_err(|_| format!("{n} px is too big"));
                let source = CustomCursor::from_rgba(d.rgba.clone(), side(d.width)?, side(d.height)?, d.hot[0] as u16, d.hot[1] as u16)
                    .map_err(|e| e.to_string())?;
                Ok(event_loop.create_custom_cursor(source))
            }));
            match cursor {
                Some(cursor) => window.set_cursor(cursor),
                None => window.set_cursor(CursorIcon::Default),
            }
        }
    }
}

/// The cursor to set, if the (active, cursor) pair changed and the host owns the cursor or
/// just gave it up.
fn next(applied: &mut (bool, Cursor), want: Cursor, active: bool) -> Option<Cursor> {
    let want = if active { want } else { Cursor::Default };
    let was = std::mem::replace(applied, (active, want));
    (was != (active, want) && (active || was.0)).then_some(want)
}

/// winit's shape for `c`. An image that never became an OS cursor is the arrow.
fn icon(c: Cursor) -> CursorIcon {
    match c {
        Cursor::Default | Cursor::Hidden | Cursor::Image(_) => CursorIcon::Default,
        Cursor::Pointer => CursorIcon::Pointer,
        Cursor::Text => CursorIcon::Text,
        Cursor::Grab => CursorIcon::Grab,
        Cursor::Grabbing => CursorIcon::Grabbing,
        Cursor::NotAllowed => CursorIcon::NotAllowed,
        Cursor::Move => CursorIcon::Move,
        Cursor::AllScroll => CursorIcon::AllScroll,
        Cursor::ResizeColumn => CursorIcon::ColResize,
        Cursor::ResizeRow => CursorIcon::RowResize,
        Cursor::ResizeEw => CursorIcon::EwResize,
        Cursor::ResizeNs => CursorIcon::NsResize,
        Cursor::ResizeNwse => CursorIcon::NwseResize,
        Cursor::ResizeNesw => CursorIcon::NeswResize,
        Cursor::ResizeN => CursorIcon::NResize,
        Cursor::ResizeE => CursorIcon::EResize,
        Cursor::ResizeS => CursorIcon::SResize,
        Cursor::ResizeW => CursorIcon::WResize,
        Cursor::Alias => CursorIcon::Alias,
        Cursor::Copy => CursorIcon::Copy,
        Cursor::Crosshair => CursorIcon::Crosshair,
        Cursor::Cell => CursorIcon::Cell,
        Cursor::ZoomIn => CursorIcon::ZoomIn,
        Cursor::ZoomOut => CursorIcon::ZoomOut,
        Cursor::Help => CursorIcon::Help,
        Cursor::Progress => CursorIcon::Progress,
        Cursor::Wait => CursorIcon::Wait,
    }
}

#[cfg(test)]
#[path = "os_tests.rs"]
mod tests;
