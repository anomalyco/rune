//! AppKit cursors set directly: for overlays, which are rarely the key window, and for image
//! cursors, which winit would size in pixels (twice too big on Retina).

#![allow(unsafe_code)]

use std::cell::RefCell;
#[cfg(feature = "macos-background-cursor")]
use std::cell::Cell;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::Sel;
use objc2::{AnyThread, ClassType, msg_send, sel};
use objc2_app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSColorSpace, NSCursor, NSCursorFrameResizeDirections,
    NSCursorFrameResizePosition, NSDeviceRGBColorSpace, NSImage,
};
use objc2_foundation::{NSData, NSPoint, NSSize, NSString};

use crate::cursor::CursorImage;
use crate::cursor::image::{Decoded, ImageCursors, SOURCE_SCALE};
use crate::el::Cursor;

thread_local! {
    static IMAGES: RefCell<ImageCursors<Retained<NSCursor>>> = const { RefCell::new(ImageCursors::new()) };
}

/// The NSCursor for `image`, made once. `None` if it didn't decode.
fn native(image: CursorImage) -> Option<Retained<NSCursor>> {
    IMAGES.with(|c| c.borrow_mut().get(image, SOURCE_SCALE, ns_cursor))
}

/// Sets an image cursor on `window` itself, with the window's cursor rects (winit's cursor)
/// off so AppKit doesn't put winit's back on entering, focus or a rect rebuild. Gives
/// winit's cursor back, turning the rects on, for any other cursor. `None` when the image is
/// set; otherwise the cursor for winit, the arrow for an image that didn't decode.
pub(crate) fn window_cursor(window: &winit::window::Window, next: Cursor) -> Option<Cursor> {
    let Some(ns_window) = crate::platform::macos::ns_window(window) else { return Some(next) };
    if let Cursor::Image(image) = next && let Some(cursor) = native(image) {
        ns_window.disableCursorRects();
        cursor.set();
        return None;
    }
    let next = if matches!(next, Cursor::Image(_)) { Cursor::Default } else { next };
    if !ns_window.areCursorRectsEnabled() {
        ns_window.enableCursorRects();
        if let Some(view) = crate::platform::macos::content_view(window) {
            ns_window.invalidateCursorRectsForView(&view);
        }
        // The rects come back on AppKit's next pass, and not at all once the pointer has
        // left: the image mustn't stay until then.
        set_ns_cursor(next);
    }
    Some(next)
}

/// Sets an image cursor again while it holds the pointer: the system may have shown another
/// on the way (a window edge's resize arrows), and the window's rects are off.
pub(crate) fn reassert(image: CursorImage) {
    let Some(Some(cursor)) = IMAGES.with(|c| c.borrow_mut().cached(image, SOURCE_SCALE)) else { return };
    cursor.set();
}

/// An NSCursor whose image is sized in points with `d`'s pixels as its bitmap, so a 2x PNG is
/// sharp on Retina and its size in points everywhere. winit sizes the image in pixels.
pub(crate) fn ns_cursor(d: &Decoded) -> Result<Retained<NSCursor>, String> {
    let (w, h) = (d.width as isize, d.height as isize);
    autoreleasepool(|_| {
        // Default bitmapFormat: premultiplied alpha-last RGBA.
        // SAFETY: null planes asks `NSBitmapImageRep` to allocate its own width × height × 4
        // buffer; `NSDeviceRGBColorSpace` is an immutable AppKit constant.
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                w,
                h,
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                NSBitmapFormat::empty(),
                w * 4,
                32,
            )
        }
        .ok_or("could not allocate a cursor bitmap")?;
        let data = rep.bitmapData();
        let stride = rep.bytesPerRow();
        if data.is_null() || stride < w * 4 { return Err("the cursor bitmap has no pixels".into()); }
        let row_bytes = w as usize * 4;
        for (y, row) in d.rgba.chunks_exact(row_bytes).enumerate() {
            // SAFETY: `rep` owns `h` rows of `stride >= row_bytes` bytes starting at `data`.
            let out = unsafe { std::slice::from_raw_parts_mut(data.offset(y as isize * stride), row_bytes) };
            for (o, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0.iter()) {
                for i in 0..3 { o[i] = ((p[i] as u32 * p[3] as u32 + 127) / 255) as u8; }
                o[3] = p[3];
            }
        }
        let rep = rep
            .bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())
            .unwrap_or(rep);
        let size = NSSize::new(d.width as f64 / d.scale as f64, d.height as f64 / d.scale as f64);
        let ns_image = NSImage::initWithSize(NSImage::alloc(), size);
        ns_image.addRepresentation(&rep);
        let [x, y] = d.hot.map(|h| h as f64 / d.scale as f64);
        Ok(NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &ns_image, NSPoint::new(x, y)))
    })
}

/// Resolves AppKit's `NSCursor` for `cursor` without calling `-[NSCursor set]`. Main thread.
#[allow(deprecated)] // Legacy resize*Cursor methods remain the pre-macOS 15 AppKit fallback.
pub(crate) fn resolve_ns_cursor(cursor: Cursor) -> Option<Retained<NSCursor>> {
    use crate::cursor::{MacCursor as M, mac_cursor};
    use NSCursorFrameResizePosition as Pos;
    thread_local! {
        static TRANSPARENT: Option<Retained<NSCursor>> = image_cursor(None);
        static MOVE: Option<Retained<NSCursor>> = image_cursor(Some("move"));
        static CELL: Option<Retained<NSCursor>> = image_cursor(Some("cell"));
    }
    let meta = NSCursor::class().metaclass();
    let resolved = match mac_cursor(cursor) {
        M::Arrow => NSCursor::arrowCursor(),
        M::PointingHand => NSCursor::pointingHandCursor(),
        M::IBeam => NSCursor::IBeamCursor(),
        M::OpenHand => NSCursor::openHandCursor(),
        M::ClosedHand => NSCursor::closedHandCursor(),
        M::NotAllowed => NSCursor::operationNotAllowedCursor(),
        // Public from macOS 15; before that fall back to the legacy selectors winit uses.
        M::ResizeLeftRight if meta.responds_to(sel!(columnResizeCursor)) => NSCursor::columnResizeCursor(),
        M::ResizeLeftRight => NSCursor::resizeLeftRightCursor(),
        M::ResizeUpDown if meta.responds_to(sel!(rowResizeCursor)) => NSCursor::rowResizeCursor(),
        M::ResizeUpDown => NSCursor::resizeUpDownCursor(),
        // Public from macOS 15; before that fall back to the legacy/private selectors winit uses.
        M::ResizeEw => frame_resize(Pos::Left).unwrap_or_else(NSCursor::resizeLeftRightCursor),
        M::ResizeNs => frame_resize(Pos::Top).unwrap_or_else(NSCursor::resizeUpDownCursor),
        M::ResizeNwse => frame_resize(Pos::TopLeft).unwrap_or_else(|| {
            // SAFETY: private `NSCursor` class method returning an `NSCursor` on older macOS.
            unsafe { named(sel!(_windowResizeNorthWestSouthEastCursor)) }
        }),
        M::ResizeNesw => frame_resize(Pos::TopRight).unwrap_or_else(|| {
            // SAFETY: private `NSCursor` class method returning an `NSCursor` on older macOS.
            unsafe { named(sel!(_windowResizeNorthEastSouthWestCursor)) }
        }),
        M::ResizeN => NSCursor::resizeUpCursor(),
        M::ResizeE => NSCursor::resizeRightCursor(),
        M::ResizeS => NSCursor::resizeDownCursor(),
        M::ResizeW => NSCursor::resizeLeftCursor(),
        M::Alias => NSCursor::dragLinkCursor(),
        M::Copy => NSCursor::dragCopyCursor(),
        M::Crosshair => NSCursor::crosshairCursor(),
        // Public from macOS 15; before that only as the private selectors winit uses.
        M::ZoomIn if meta.responds_to(sel!(zoomInCursor)) => NSCursor::zoomInCursor(),
        // SAFETY: private `NSCursor` class method returning an `NSCursor` on older macOS.
        M::ZoomIn => unsafe { named(sel!(_zoomInCursor)) },
        M::ZoomOut if meta.responds_to(sel!(zoomOutCursor)) => NSCursor::zoomOutCursor(),
        // SAFETY: private `NSCursor` class method returning an `NSCursor` on older macOS.
        M::ZoomOut => unsafe { named(sel!(_zoomOutCursor)) },
        // AppKit has none of these in public: the private selectors winit, Chrome, and Safari
        // use, else the arrow.
        // SAFETY: private `NSCursor` class method returning an `NSCursor`.
        M::Help => unsafe { named(sel!(_helpCursor)) },
        // SAFETY: private `NSCursor` class method returning an `NSCursor`.
        M::Progress | M::Wait => unsafe { named(sel!(busyButClickableCursor)) },
        // No built-in NSCursor class method: loaded from the system/app image, falling back to
        // the arrow if unavailable. MoveImage backs both Move and AllScroll (matching winit,
        // Chrome, and Safari).
        M::Transparent => TRANSPARENT.with(Clone::clone).unwrap_or_else(NSCursor::arrowCursor),
        M::MoveImage => MOVE.with(Clone::clone).unwrap_or_else(NSCursor::arrowCursor),
        M::CellImage => CELL.with(Clone::clone).unwrap_or_else(NSCursor::arrowCursor),
        M::Custom(image) => native(image).unwrap_or_else(NSCursor::arrowCursor),
    };
    Some(resolved)
}

/// `[NSCursor set]` with winit's shape for each cursor. Main thread.
pub(crate) fn set_ns_cursor(cursor: Cursor) {
    #[cfg(feature = "macos-background-cursor")]
    sets_cursor_in_background();
    if let Some(ns) = resolve_ns_cursor(cursor) {
        ns.set();
    }
}

/// macOS 15's public `+[NSCursor frameResizeCursorFromPosition:inDirections:]`, or `None` on
/// older macOS that lack the selector.
fn frame_resize(position: NSCursorFrameResizePosition) -> Option<Retained<NSCursor>> {
    NSCursor::class()
        .metaclass()
        .responds_to(sel!(frameResizeCursorFromPosition:inDirections:))
        .then(|| {
            NSCursor::frameResizeCursorFromPosition_inDirections(
                position,
                NSCursorFrameResizeDirections::All,
            )
        })
}

/// Calls a private `NSCursor` class-method selector if present, else returns the arrow cursor.
///
/// # Safety
/// `selector` must be a zero-argument `NSCursor` class method returning an `NSCursor` (or `nil`).
unsafe fn named(selector: Sel) -> Retained<NSCursor> {
    let class = NSCursor::class();
    if class.metaclass().responds_to(selector) {
        // SAFETY: caller guarantees `selector` is a zero-argument `NSCursor` class method;
        // `metaclass().responds_to(selector)` verified it exists.
        let cursor: Option<Retained<NSCursor>> = unsafe { msg_send![class, performSelector: selector] };
        if let Some(cursor) = cursor {
            return cursor;
        }
    }
    NSCursor::arrowCursor()
}

/// The window server ignores `[NSCursor set]` from an app that isn't active, which an overlay's
/// app usually isn't. WindowServer's per-connection `SetsCursorInBackground` property lifts
/// that; it's private, so it's opt-in (`macos-background-cursor`), looked up at run time and
/// skipped if it's gone. Without the feature none of its names are in the binary.
#[cfg(feature = "macos-background-cursor")]
fn sets_cursor_in_background() {
    use std::ffi::{c_char, c_void};
    thread_local! { static DONE: Cell<bool> = const { Cell::new(false) }; }
    if DONE.with(|done| done.replace(true)) { return; }
    unsafe extern "C" { fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void; }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" { static kCFBooleanTrue: *const c_void; }
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    // SAFETY: both symbols have these C signatures; the key and value outlive the call.
    unsafe {
        let (main, set) = (dlsym(RTLD_DEFAULT, c"_CGSDefaultConnection".as_ptr()), dlsym(RTLD_DEFAULT, c"CGSSetConnectionProperty".as_ptr()));
        if main.is_null() || set.is_null() { return; }
        let main: extern "C" fn() -> i32 = std::mem::transmute(main);
        let set: extern "C" fn(i32, i32, *const c_void, *const c_void) -> i32 = std::mem::transmute(set);
        let key = objc2_foundation::NSString::from_str("SetsCursorInBackground");
        let connection = main();
        set(connection, connection, (&*key as *const objc2_foundation::NSString).cast(), kCFBooleanTrue);
    }
}

/// A transparent cursor (`None`), or one of the system's WebKit cursors as winit loads them.
fn image_cursor(name: Option<&str>) -> Option<Retained<NSCursor>> {
    // A 16x16 transparent GIF.
    const TRANSPARENT: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x10, 0x00, 0x10, 0x00, 0xf0, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00,
        0x00, 0x00, 0x10, 0x00, 0x10, 0x00, 0x00, 0x02, 0x0e, 0x84, 0x8f, 0xa9, 0xcb, 0xed, 0x0f,
        0xa3, 0x9c, 0xb4, 0xda, 0x8b, 0xb3, 0x3e, 0x05, 0x00, 0x3b,
    ];
    let image = match name {
        None => NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(TRANSPARENT)),
        Some(name) => {
            let path = NSString::from_str(&format!("/System/Library/Frameworks/ApplicationServices.framework/Versions/A/Frameworks/HIServices.framework/Versions/A/Resources/cursors/{name}/cursor.pdf"));
            NSImage::initByReferencingFile(NSImage::alloc(), &path)
        }
    }?;
    let size = image.size();
    let hot = if name.is_some() { NSPoint::new(size.width / 2.0, size.height / 2.0) } else { NSPoint::new(0.0, 0.0) };
    Some(NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &image, hot))
}
