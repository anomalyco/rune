//! The OS cursor a window host last applied.
//!
//! `Cursor::Hidden` sets a 1×1 transparent cursor image rather than `set_cursor_visible(false)`:
//! on Windows that call also confines the pointer to the centre of a focused window, and its
//! `ShowCursor` count is process-wide. A cursor image is per-window like any other shape, so the
//! OS drops it when the pointer leaves the window or the window goes away.
//!
//! `Cursor::Image` constructs `CustomCursor::from_source` directly on demand at the window's scale
//! so the image keeps its size in points with zero deferred event-loop queues. On macOS
//! `platform::macos::cursor` sets point-sized `NSCursor`s directly; while an image cursor holds
//! the pointer with cursor rects disabled, the host reasserts it every [`REASSERT`], frame or no
//! frame. On web the canvas's CSS names the PNG itself (`cursor/web.rs`).

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::time::Instant;

use winit::window::{CursorIcon, Window};

use crate::el::Cursor;

/// How often an image cursor is set again while it holds the pointer and nothing redraws.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const REASSERT: Duration = Duration::from_millis(50);

#[doc(hidden)] pub struct OsCursor {
    #[doc(hidden)] pub applied: (bool, Cursor),
    /// The scale an image cursor was last made at: a window moving to a display with another
    /// scale makes it again.
    scale: f32,
    /// Whether Rune itself called `-[NSWindow disableCursorRects]` for a `Cursor::Image`.
    #[cfg(target_os = "macos")]
    cursor_rects_disabled: bool,
}

impl OsCursor {
    #[doc(hidden)] pub fn new() -> Self {
        OsCursor {
            applied: (false, Cursor::Default),
            scale: 0.0,
            #[cfg(target_os = "macos")]
            cursor_rects_disabled: false,
        }
    }

    /// Applies `want` while the host is `active` (the pointer is over its window or its hit
    /// area), and the arrow once when it stops being active. Because Win32 applies `SetCursor`
    /// immediately, an inactive host must leave the cursor to whichever window has the pointer.
    #[doc(hidden)] pub fn apply(&mut self, window: &Arc<Window>, want: Cursor, active: bool) {
        let scale = image_scale(window);
        let rescaled =
            active && os_image(want).is_some() && std::mem::replace(&mut self.scale, scale) != scale;
        let Some(next) = next(&mut self.applied, want, active).or(rescaled.then_some(want)) else {
            self.reassert();
            return;
        };
        #[cfg(target_os = "macos")]
        let Some(next) = crate::platform::macos::cursor::window_cursor(
            window,
            next,
            &mut self.cursor_rects_disabled,
        ) else {
            return;
        };
        #[cfg(target_arch = "wasm32")]
        {
            images::forget(window);
            if matches!(next, Cursor::Hidden) {
                window.set_cursor_visible(false);
                return;
            }
            window.set_cursor_visible(true);
        }
        match next {
            #[cfg(not(target_arch = "wasm32"))]
            Cursor::Hidden => clear::set(window),
            #[cfg(target_arch = "wasm32")]
            Cursor::Hidden => unreachable!("handled above via set_cursor_visible(false)"),
            #[cfg(not(target_os = "macos"))]
            Cursor::Image(image) => images::set(window, image, scale),
            other => {
                // A shape Windows has no system cursor for draws Chromium's picture of it.
                #[cfg(windows)]
                if let Some(image) = os_image(other) {
                    images::set(window, image, scale);
                    return;
                }
                window.set_cursor(icon(other));
            }
        }
    }

    /// When to set the image cursor again: while one holds the pointer, on macOS.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn reassert_at(&self, now: Instant) -> Option<Instant> {
        (cfg!(target_os = "macos") && holds_image(self.applied)).then(|| now + REASSERT)
    }

    /// Whether a macOS image cursor currently owns the pointer.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn holds_image_cursor(&self) -> bool {
        holds_image(self.applied)
    }

    /// Sets the image cursor again, if one holds the pointer.
    #[doc(hidden)] pub fn reassert(&self) {
        #[cfg(target_os = "macos")]
        if let (true, Cursor::Image(image)) = self.applied {
            crate::platform::macos::cursor::reassert(image);
        }
    }
}

/// The 1×1 transparent cursor `Cursor::Hidden` sets on native platforms, constructed lazily once
/// per thread on demand. On Web, `Cursor::Hidden` sets CSS `cursor: none` via `set_cursor_visible`.
#[cfg(not(target_arch = "wasm32"))]
mod clear {
    use std::cell::OnceCell;

    use winit::window::{CustomCursor, Window};

    thread_local! {
        static CLEAR: OnceCell<CustomCursor> = const { OnceCell::new() };
    }

    #[doc(hidden)] pub fn set(window: &Window) {
        let clear = CLEAR.with(|c| {
            c.get_or_init(|| {
                let source = CustomCursor::from_rgba(vec![0u8; 4], 1, 1, 0, 0)
                    .expect("a 1x1 cursor image is valid");
                CustomCursor::from_source(source)
            })
            .clone()
        });
        window.set_cursor(clear);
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
#[doc(hidden)] pub fn holds_image(applied: (bool, Cursor)) -> bool {
    matches!(applied, (true, Cursor::Image(_)))
}

/// AppKit cursor-rect transition for a window's [`OsCursor`].
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CursorRectsAction {
    /// Leave the window's cursor rects untouched.
    Keep,
    /// Disable cursor rects because Rune is installing a custom image cursor.
    Disable,
    /// Re-enable and invalidate cursor rects that Rune previously disabled.
    Restore,
}

/// Tracks whether Rune itself disabled a window's AppKit cursor rects for a `Cursor::Image`, so
/// leaving an image cursor or switching standard cursors never overrides an app's own
/// `-[NSWindow disableCursorRects]`.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn step_cursor_rects(
    disabled_by_rune: &mut bool,
    wants_image: bool,
    currently_enabled: bool,
) -> CursorRectsAction {
    if wants_image {
        if currently_enabled {
            *disabled_by_rune = true;
            CursorRectsAction::Disable
        } else {
            CursorRectsAction::Keep
        }
    } else if std::mem::take(disabled_by_rune) && !currently_enabled {
        CursorRectsAction::Restore
    } else {
        CursorRectsAction::Keep
    }
}

/// Pixels per point in the OS cursors made for `window`.
fn image_scale(window: &Window) -> f32 {
    if cfg!(any(target_os = "macos", target_arch = "wasm32")) {
        crate::cursor::image::SOURCE_SCALE
    } else {
        window.scale_factor() as f32
    }
}

#[cfg(target_arch = "wasm32")]
use crate::cursor::web as images;

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[doc(hidden)] pub mod images {
    use std::cell::RefCell;

    use winit::window::{CursorIcon, CustomCursor, Window};

    use crate::cursor::CursorImage;
    use crate::cursor::image::ImageCursors;

    thread_local! {
        static CURSORS: RefCell<ImageCursors<CustomCursor>> = const { RefCell::new(ImageCursors::new()) };
    }

    #[doc(hidden)] pub fn set(window: &Window, image: CursorImage, scale: f32) {
        let cursor = CURSORS.with(|c| {
            c.borrow_mut().get(image, scale, |d| {
                let side = |n: u32| u16::try_from(n).map_err(|_| format!("{n} px is too big"));
                let source = CustomCursor::from_rgba(
                    d.rgba.clone(),
                    side(d.width)?,
                    side(d.height)?,
                    d.hot[0] as u16,
                    d.hot[1] as u16,
                )
                .map_err(|e| e.to_string())?;
                Ok(CustomCursor::from_source(source))
            })
        });
        match cursor {
            Some(cursor) => window.set_cursor(cursor),
            None => window.set_cursor(CursorIcon::Default),
        }
    }
}

/// The cursor to set, if the (active, cursor) pair changed and the host owns the cursor or
/// just gave it up.
#[doc(hidden)] pub fn next(applied: &mut (bool, Cursor), want: Cursor, active: bool) -> Option<Cursor> {
    let want = if active { want } else { Cursor::Default };
    let was = std::mem::replace(applied, (active, want));
    (was != (active, want) && (active || was.0)).then_some(want)
}

/// Standard `CursorIcon` for `c`. Hidden and custom image cursors fall back to the arrow here.
#[doc(hidden)] pub fn icon(c: Cursor) -> CursorIcon {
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
        _ => CursorIcon::Default,
    }
}
