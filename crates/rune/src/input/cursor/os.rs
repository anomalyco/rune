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
        for window in waiting.iter().filter_map(Weak::upgrade) { window.set_cursor(clear.clone()); }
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
#[path = "web.rs"]
mod images;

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
mod tests {
    use super::*;

    #[test]
    fn a_host_sets_its_cursor_while_active_and_the_arrow_once_when_it_stops() {
        let mut applied = (false, Cursor::Default);
        assert_eq!(next(&mut applied, Cursor::Crosshair, false), None, "never while inactive");
        assert_eq!(next(&mut applied, Cursor::Crosshair, true), Some(Cursor::Crosshair));
        assert_eq!(next(&mut applied, Cursor::Hidden, true), Some(Cursor::Hidden));
        assert_eq!(next(&mut applied, Cursor::Hidden, true), None);
        assert_eq!(next(&mut applied, Cursor::Hidden, false), Some(Cursor::Default), "the arrow once on leaving");
        assert_eq!(next(&mut applied, Cursor::Hidden, false), None, "then another window's cursor stays");
        assert_eq!(next(&mut applied, Cursor::Pointer, false), None);
        assert_eq!(next(&mut applied, Cursor::Default, true), Some(Cursor::Default), "entering claims the cursor");
        assert_eq!(next(&mut applied, Cursor::Default, true), None);
    }

    #[test]
    fn only_an_image_holding_the_pointer_is_set_again() {
        static PNG: [u8; 4] = [1, 2, 3, 4];
        let image = Cursor::Image(crate::cursor::CursorImage::png(&PNG, [0.0, 0.0]));
        let mut applied = (false, Cursor::Default);
        next(&mut applied, image, true);
        assert!(holds_image(applied));
        next(&mut applied, image, false);
        assert!(!holds_image(applied), "not once the pointer leaves");
        next(&mut applied, Cursor::Crosshair, true);
        assert!(!holds_image(applied), "nor for a system shape, which the window's cursor rects keep");
    }

    #[test]
    fn every_cursor_variant_maps_explicitly_for_macos() {
        use crate::cursor::{MacCursor, mac_cursor};
        static PNG: [u8; 4] = [1, 2, 3, 4];
        let image = crate::cursor::CursorImage::png(&PNG, [0.0, 0.0]);
        let pairs = [
            (Cursor::Default, MacCursor::Arrow),
            (Cursor::Pointer, MacCursor::PointingHand),
            (Cursor::Text, MacCursor::IBeam),
            (Cursor::Grab, MacCursor::OpenHand),
            (Cursor::Grabbing, MacCursor::ClosedHand),
            (Cursor::NotAllowed, MacCursor::NotAllowed),
            (Cursor::ResizeColumn, MacCursor::ResizeLeftRight),
            (Cursor::ResizeRow, MacCursor::ResizeUpDown),
            (Cursor::ResizeEw, MacCursor::ResizeEw),
            (Cursor::ResizeNs, MacCursor::ResizeNs),
            (Cursor::ResizeNwse, MacCursor::ResizeNwse),
            (Cursor::ResizeNesw, MacCursor::ResizeNesw),
            (Cursor::ResizeN, MacCursor::ResizeN),
            (Cursor::ResizeE, MacCursor::ResizeE),
            (Cursor::ResizeS, MacCursor::ResizeS),
            (Cursor::ResizeW, MacCursor::ResizeW),
            (Cursor::Alias, MacCursor::Alias),
            (Cursor::Copy, MacCursor::Copy),
            (Cursor::Crosshair, MacCursor::Crosshair),
            (Cursor::ZoomIn, MacCursor::ZoomIn),
            (Cursor::ZoomOut, MacCursor::ZoomOut),
            (Cursor::Help, MacCursor::Help),
            (Cursor::Progress, MacCursor::Progress),
            (Cursor::Wait, MacCursor::Wait),
            (Cursor::Hidden, MacCursor::Transparent),
            (Cursor::Move, MacCursor::MoveImage),
            (Cursor::AllScroll, MacCursor::MoveImage),
            (Cursor::Cell, MacCursor::CellImage),
            (Cursor::Image(image), MacCursor::Custom(image)),
        ];
        for (cursor, expected) in pairs {
            assert_eq!(mac_cursor(cursor), expected);
        }
    }

    #[test]
    fn every_cursor_variant_maps_to_winit_and_css_names() {
        static PNG: [u8; 4] = [1, 2, 3, 4];
        let image = crate::cursor::CursorImage::png(&PNG, [0.0, 0.0]);
        let all = [
            Cursor::Default, Cursor::Pointer, Cursor::Text, Cursor::Grab, Cursor::Grabbing,
            Cursor::NotAllowed, Cursor::Move, Cursor::AllScroll, Cursor::ResizeColumn, Cursor::ResizeRow,
            Cursor::ResizeEw, Cursor::ResizeNs, Cursor::ResizeNwse, Cursor::ResizeNesw,
            Cursor::ResizeN, Cursor::ResizeE, Cursor::ResizeS, Cursor::ResizeW,
            Cursor::Alias, Cursor::Copy, Cursor::Crosshair, Cursor::Cell,
            Cursor::ZoomIn, Cursor::ZoomOut, Cursor::Help, Cursor::Progress, Cursor::Wait,
            Cursor::Hidden, Cursor::Image(image),
        ];
        // Exhaustive match so adding a Cursor variant fails to compile until tested here.
        let expected = |c: Cursor| -> (CursorIcon, &'static str) {
            match c {
                Cursor::Default => (CursorIcon::Default, "default"),
                Cursor::Pointer => (CursorIcon::Pointer, "pointer"),
                Cursor::Text => (CursorIcon::Text, "text"),
                Cursor::Grab => (CursorIcon::Grab, "grab"),
                Cursor::Grabbing => (CursorIcon::Grabbing, "grabbing"),
                Cursor::NotAllowed => (CursorIcon::NotAllowed, "not-allowed"),
                Cursor::Move => (CursorIcon::Move, "move"),
                Cursor::AllScroll => (CursorIcon::AllScroll, "all-scroll"),
                Cursor::ResizeColumn => (CursorIcon::ColResize, "col-resize"),
                Cursor::ResizeRow => (CursorIcon::RowResize, "row-resize"),
                Cursor::ResizeEw => (CursorIcon::EwResize, "ew-resize"),
                Cursor::ResizeNs => (CursorIcon::NsResize, "ns-resize"),
                Cursor::ResizeNwse => (CursorIcon::NwseResize, "nwse-resize"),
                Cursor::ResizeNesw => (CursorIcon::NeswResize, "nesw-resize"),
                Cursor::ResizeN => (CursorIcon::NResize, "n-resize"),
                Cursor::ResizeE => (CursorIcon::EResize, "e-resize"),
                Cursor::ResizeS => (CursorIcon::SResize, "s-resize"),
                Cursor::ResizeW => (CursorIcon::WResize, "w-resize"),
                Cursor::Alias => (CursorIcon::Alias, "alias"),
                Cursor::Copy => (CursorIcon::Copy, "copy"),
                Cursor::Crosshair => (CursorIcon::Crosshair, "crosshair"),
                Cursor::Cell => (CursorIcon::Cell, "cell"),
                Cursor::ZoomIn => (CursorIcon::ZoomIn, "zoom-in"),
                Cursor::ZoomOut => (CursorIcon::ZoomOut, "zoom-out"),
                Cursor::Help => (CursorIcon::Help, "help"),
                Cursor::Progress => (CursorIcon::Progress, "progress"),
                Cursor::Wait => (CursorIcon::Wait, "wait"),
                Cursor::Hidden => (CursorIcon::Default, "none"),
                Cursor::Image(_) => (CursorIcon::Default, "image"),
            }
        };
        for cursor in all {
            let (expected_icon, expected_css) = expected(cursor);
            let mapped = icon(cursor);
            assert_eq!(mapped, expected_icon, "{cursor:?}");
            assert_eq!(cursor.css_name(), expected_css, "{cursor:?}");
            if !matches!(cursor, Cursor::Hidden | Cursor::Image(_)) {
                assert_eq!(mapped.name(), expected_css, "{cursor:?}");
            }
        }
    }

    #[test]
    fn one_way_resize_alias_and_copy_cursors_resolve_inherit_and_hold() {
        use crate::{Cx, El, Env, Runtime, col, el};

        let cases = [
            ("n", Cursor::ResizeN),
            ("e", Cursor::ResizeE),
            ("s", Cursor::ResizeS),
            ("w", Cursor::ResizeW),
            ("alias", Cursor::Alias),
            ("copy", Cursor::Copy),
        ];
        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(200.0, 260.0)
                .child(el().key("n").size(200.0, 30.0).hit().cursor(Cursor::ResizeN)
                    .child(el().key("n-child").size(100.0, 30.0)))
                .child(el().key("e").size(200.0, 30.0).hit().cursor(Cursor::ResizeE))
                .child(el().key("s").size(200.0, 30.0).hit().cursor(Cursor::ResizeS))
                .child(el().key("w").size(200.0, 30.0).cursor(Cursor::ResizeW).on_press(|_: &mut ()| {}))
                .child(el().key("alias").size(200.0, 30.0).hit().cursor(Cursor::Alias))
                .child(el().key("copy").size(200.0, 30.0).hit().cursor(Cursor::Copy))
                .child(el().key("inert-copy").size(200.0, 30.0).hit().inert().cursor(Cursor::Copy))
                .child(el().key("plain").size(200.0, 50.0))
        }
        let mut rt = Runtime::new((), view, (200.0, 260.0), Env::new(false, 1.0));
        rt.frame(0.0);
        for (i, (key, expected)) in cases.iter().enumerate() {
            let y = i as f32 * 30.0 + 15.0;
            rt.pointer_move(50.0, y);
            assert_eq!(rt.cursor(), *expected, "{key}");
        }
        // Child inherits ResizeN.
        rt.pointer_move(20.0, 15.0);
        assert_eq!(rt.cursor(), Cursor::ResizeN);
        // Inert element does not claim Copy.
        rt.pointer_move(100.0, 195.0);
        assert_eq!(rt.cursor(), Cursor::Default);
        // Held press on ResizeW keeps it outside its bounds.
        rt.pointer_move(100.0, 105.0);
        assert_eq!(rt.cursor(), Cursor::ResizeW);
        rt.pointer_down(100.0, 105.0);
        rt.pointer_move(100.0, 235.0);
        assert_eq!(rt.cursor(), Cursor::ResizeW);
        rt.pointer_up(100.0, 235.0);
        assert_eq!(rt.cursor(), Cursor::Default);
    }

    #[test]
    fn wait_and_all_scroll_cursors_resolve_inherit_and_hold() {
        use crate::{Cx, El, Env, Runtime, col, el};

        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(200.0, 160.0)
                .child(el().key("wait").size(200.0, 40.0).hit().cursor(Cursor::Wait)
                    .child(el().key("wait-child").size(100.0, 40.0)))
                .child(el().key("all-scroll").size(200.0, 40.0).cursor(Cursor::AllScroll).on_press(|_: &mut ()| {}))
                .child(el().key("inert-wait").size(200.0, 40.0).hit().inert().cursor(Cursor::Wait))
                .child(el().key("plain").size(200.0, 40.0))
        }

        let mut rt = Runtime::new((), view, (200.0, 160.0), Env::new(false, 1.0));
        rt.frame(0.0);

        // Wait resolves on self and is inherited by child.
        rt.pointer_move(150.0, 20.0);
        assert_eq!(rt.cursor(), Cursor::Wait);
        rt.pointer_move(50.0, 20.0);
        assert_eq!(rt.cursor(), Cursor::Wait);

        // AllScroll resolves and holds during an active press outside its bounds.
        rt.pointer_move(100.0, 60.0);
        assert_eq!(rt.cursor(), Cursor::AllScroll);
        rt.pointer_down(100.0, 60.0);
        rt.pointer_move(100.0, 140.0);
        assert_eq!(rt.cursor(), Cursor::AllScroll);
        rt.pointer_up(100.0, 140.0);
        assert_eq!(rt.cursor(), Cursor::Default);

        // Inert wait overlay does not claim Wait.
        rt.pointer_move(100.0, 100.0);
        assert_eq!(rt.cursor(), Cursor::Default);

        // Leaving viewport resets to Default.
        rt.pointer_move(100.0, 20.0);
        assert_eq!(rt.cursor(), Cursor::Wait);
        rt.pointer_leave();
        assert_eq!(rt.cursor(), Cursor::Default);
    }

    #[test]
    fn resize_cursors_resolve_inherit_hold_during_drag_and_respect_inert() {
        use crate::{Cx, El, Env, Runtime, col, el};

        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(200.0, 200.0)
                .child(el().key("ew").size(200.0, 30.0).hit().cursor(Cursor::ResizeEw)
                    .child(el().key("ew-child").size(100.0, 30.0)))
                .child(el().key("ns").size(200.0, 30.0).hit().cursor(Cursor::ResizeNs))
                .child(el().key("nwse").size(200.0, 30.0).cursor(Cursor::ResizeNwse)
                    .on_press(|_: &mut ()| {}))
                .child(el().key("nesw").size(200.0, 30.0).hit().cursor(Cursor::ResizeNesw))
                .child(el().key("inert-handle").size(200.0, 30.0).hit().inert().cursor(Cursor::ResizeNwse))
                .child(el().key("plain").size(200.0, 50.0))
        }

        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(false, 1.0));
        rt.frame(0.0);

        // Inherited by child inside a resize handle.
        rt.pointer_move(50.0, 15.0);
        assert_eq!(rt.cursor(), Cursor::ResizeEw, "child inherits parent ResizeEw");
        rt.pointer_move(150.0, 15.0);
        assert_eq!(rt.cursor(), Cursor::ResizeEw);

        // Vertical and diagonal handles.
        rt.pointer_move(100.0, 45.0);
        assert_eq!(rt.cursor(), Cursor::ResizeNs);
        rt.pointer_move(100.0, 75.0);
        assert_eq!(rt.cursor(), Cursor::ResizeNwse);
        rt.pointer_move(100.0, 105.0);
        assert_eq!(rt.cursor(), Cursor::ResizeNesw);

        // Inert handle does not claim a cursor.
        rt.pointer_move(100.0, 135.0);
        assert_eq!(rt.cursor(), Cursor::Default, "inert resize handle must not set cursor");

        // Plain element without a cursor stays Default.
        rt.pointer_move(100.0, 175.0);
        assert_eq!(rt.cursor(), Cursor::Default);

        // Held press/drag keeps the handle's resize cursor even outside its bounds.
        rt.pointer_move(100.0, 75.0);
        assert_eq!(rt.cursor(), Cursor::ResizeNwse);
        rt.pointer_down(100.0, 75.0);
        rt.pointer_move(100.0, 175.0);
        assert_eq!(rt.cursor(), Cursor::ResizeNwse, "held press keeps ResizeNwse");
        rt.pointer_up(100.0, 175.0);
        assert_eq!(rt.cursor(), Cursor::Default, "release over plain area returns Default");

        // Leaving the viewport clears back to Default.
        rt.pointer_move(100.0, 105.0);
        assert_eq!(rt.cursor(), Cursor::ResizeNesw);
        rt.pointer_leave();
        assert_eq!(rt.cursor(), Cursor::Default);
    }
}
