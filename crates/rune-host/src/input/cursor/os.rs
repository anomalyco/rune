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
    #[cfg(target_os = "macos")]
    macos_rects: MacosCursorRects,
}

impl OsCursor {
    #[doc(hidden)] pub fn new() -> Self {
        OsCursor {
            applied: (false, Cursor::Default),
            scale: 0.0,
            #[cfg(target_os = "macos")]
            macos_rects: MacosCursorRects::Idle,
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
            self.reassert(window);
            return;
        };
        #[cfg(target_os = "macos")]
        let Some(next) = crate::platform::macos::cursor::window_cursor(window, &mut self.macos_rects, next) else { return };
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
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    #[doc(hidden)] pub fn reassert(&mut self, window: &Window) {
        #[cfg(target_os = "macos")]
        if let (true, Cursor::Image(image)) = self.applied {
            crate::platform::macos::cursor::reassert(window, &mut self.macos_rects, image);
        }
    }
}

/// Per-window ownership of AppKit's `NSWindow` cursor-rect toggle (`disableCursorRects` /
/// `enableCursorRects`) for custom `Cursor::Image` cursors on macOS.
///
/// AppKit tracks cursor-rect enablement as a single boolean flag on `NSWindow` with no nesting
/// counter. An embedding app may disable cursor rects itself (for example while a native sibling
/// window sits over Rune's window and owns the pointer). Rune therefore records the `NSWindow`
/// address only when Rune itself disabled cursor rects for a `Cursor::Image`, and only re-enables
/// them (or resets `NSCursor` directly) when leaving that state on the same `NSWindow`.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum MacosCursorRects {
    /// Rune has not disabled cursor rects on the current window.
    #[default]
    Idle,
    /// Rune disabled cursor rects on the `NSWindow` at this raw pointer address for an active
    /// `Cursor::Image`.
    DisabledByRune(usize),
}

/// AppKit action returned by [`MacosCursorRects::step_window_cursor`].
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MacosCursorAction {
    /// Disable cursor rects (when `disable_rects` is true) and call `-[NSCursor set]` with the
    /// decoded image cursor; `OsCursor::apply` returns without calling `window.set_cursor`.
    SetImage { disable_rects: bool },
    /// The host app already disabled cursor rects itself; leave cursor rects and `NSCursor`
    /// untouched and skip `window.set_cursor`.
    SkipImage,
    /// Rune had disabled cursor rects on this window: re-enable them (when `enable_rects` is
    /// true), invalidate the content view's cursor rects, call `set_ns_cursor(cursor)` so the
    /// image cursor does not linger, and then apply `cursor` via `window.set_cursor`.
    RestoreAndApply { enable_rects: bool, cursor: Cursor },
    /// Leave cursor-rect enablement and `NSCursor` untouched and apply `cursor` via
    /// `window.set_cursor` (where `rune-window` respects `areCursorRectsEnabled`).
    ApplyStandard(Cursor),
}

/// AppKit action returned by [`MacosCursorRects::step_reassert`].
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MacosImageReassert {
    /// Disable cursor rects (when `disable_rects` is true) and call `-[NSCursor set]`.
    Set { disable_rects: bool },
    /// The host app owns disabled cursor rects; leave cursor rects and `NSCursor` untouched.
    Skip,
}

#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
impl MacosCursorRects {
    /// Evaluates a macOS cursor transition for `window_id` and returns the AppKit action to run.
    ///
    /// `rects_enabled` queries `-[NSWindow areCursorRectsEnabled]` lazily so steady-state standard
    /// cursor transitions while `Idle` perform no AppKit query.
    #[doc(hidden)]
    pub fn step_window_cursor(
        &mut self,
        window_id: usize,
        next: Cursor,
        image_decoded: bool,
        rects_enabled: impl FnOnce() -> bool,
    ) -> MacosCursorAction {
        if matches!(next, Cursor::Image(_)) && image_decoded {
            let owned_here = *self == Self::DisabledByRune(window_id);
            let enabled = rects_enabled();
            if owned_here {
                return MacosCursorAction::SetImage { disable_rects: enabled };
            }
            if enabled {
                *self = Self::DisabledByRune(window_id);
                return MacosCursorAction::SetImage { disable_rects: true };
            }
            *self = Self::Idle;
            return MacosCursorAction::SkipImage;
        }

        let fallback = if matches!(next, Cursor::Image(_)) { Cursor::Default } else { next };
        let owned_here = *self == Self::DisabledByRune(window_id);
        *self = Self::Idle;
        if owned_here {
            let enabled = rects_enabled();
            MacosCursorAction::RestoreAndApply { enable_rects: !enabled, cursor: fallback }
        } else {
            MacosCursorAction::ApplyStandard(fallback)
        }
    }

    /// Evaluates a periodic `Cursor::Image` reassert for `window_id`.
    #[doc(hidden)]
    pub fn step_reassert(
        &mut self,
        window_id: usize,
        rects_enabled: impl FnOnce() -> bool,
    ) -> MacosImageReassert {
        let owned_here = *self == Self::DisabledByRune(window_id);
        let enabled = rects_enabled();
        if owned_here {
            MacosImageReassert::Set { disable_rects: enabled }
        } else if enabled {
            *self = Self::DisabledByRune(window_id);
            MacosImageReassert::Set { disable_rects: true }
        } else {
            *self = Self::Idle;
            MacosImageReassert::Skip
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
