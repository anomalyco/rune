//! AppKit cursors set directly: for overlays, which are rarely the key window, and for point-sized
//! custom image cursors. Standard system cursor resolution delegates to `rune-window`'s single
//! authoritative AppKit table (`winit::platform::macos::{ns_cursor_for_icon, invisible_ns_cursor}`).

#![allow(unsafe_code)]

#[cfg(feature = "macos-background-cursor")]
use std::cell::Cell;
use std::cell::RefCell;

use rune_objc::app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSColorSpace, NSCursor, NSDeviceRGBColorSpace, NSImage,
    NSWindow,
};
use rune_objc::foundation::NSThread;
use rune_objc::{
    BOOL, NSInteger, NSPoint, NSSize, NSString, Retained, autoreleasepool, from_objc_bool,
    msg_send,
};

use crate::cursor::CursorImage;
use crate::cursor::image::{Decoded, ImageCursors, SOURCE_SCALE};
use crate::cursor::os::{MacosCursorAction, MacosCursorRects, MacosImageReassert};
use crate::el::Cursor;

thread_local! {
    static IMAGES: RefCell<ImageCursors<Retained<NSCursor>>> = const { RefCell::new(ImageCursors::new()) };
}

/// The NSCursor for `image`, made once. `None` if it didn't decode.
fn native(image: CursorImage) -> Option<Retained<NSCursor>> {
    IMAGES.with(|c| c.borrow_mut().get(image, SOURCE_SCALE, build_ns_cursor))
}

fn are_cursor_rects_enabled(ns_window: &NSWindow) -> bool {
    // SAFETY: `ns_window` is a live `NSWindow` on the main thread; returns `BOOL`.
    let enabled: BOOL = unsafe { msg_send![ns_window, areCursorRectsEnabled] };
    from_objc_bool(enabled)
}

/// Sets an image cursor on `window` itself, turning the window's cursor rects off so AppKit
/// doesn't put the window cursor back on entering, focus or a rect rebuild. Turns cursor rects
/// back on only when Rune itself disabled them (recorded in `rects`), leaving app-managed
/// `disableCursorRects` state untouched. Returns `None` when the image path handled the cursor;
/// otherwise the cursor to apply (falling back to the arrow if an image didn't decode).
#[doc(hidden)]
pub fn window_cursor(
    window: &winit::window::Window,
    rects: &mut MacosCursorRects,
    next: Cursor,
) -> Option<Cursor> {
    let Some(ns_window) = super::geometry::rune_ns_window(window) else { return Some(next) };
    let window_id = ns_window.as_ptr().addr();
    let image_cursor = match next {
        Cursor::Image(image) => native(image),
        _ => None,
    };
    match rects.step_window_cursor(window_id, next, image_cursor.is_some(), || {
        are_cursor_rects_enabled(&ns_window)
    }) {
        MacosCursorAction::SetImage { disable_rects } => {
            if disable_rects {
                // SAFETY: `ns_window` is a live `NSWindow` on the main thread.
                unsafe {
                    let _: () = msg_send![&*ns_window, disableCursorRects];
                }
            }
            if let Some(cursor) = image_cursor {
                cursor.set();
            }
            None
        }
        MacosCursorAction::SkipImage => None,
        MacosCursorAction::RestoreAndApply { enable_rects, cursor } => {
            if enable_rects {
                // SAFETY: `ns_window` is a live `NSWindow` on the main thread.
                unsafe {
                    let _: () = msg_send![&*ns_window, enableCursorRects];
                }
            }
            if let Some(view) = super::geometry::rune_content_view(window) {
                // SAFETY: `ns_window` and `view` are live AppKit objects on the main thread.
                unsafe {
                    let _: () =
                        msg_send![&*ns_window, invalidateCursorRectsForView: view.as_ptr()];
                }
            }
            // The rects come back on AppKit's next pass, and not at all once the pointer has
            // left: the image mustn't stay until then.
            set_ns_cursor(cursor);
            Some(cursor)
        }
        MacosCursorAction::ApplyStandard(cursor) => Some(cursor),
    }
}

/// Sets an image cursor again while it holds the pointer: the system may have shown another
/// on the way (a window edge's resize arrows), and the window's rects are off. Leaves the cursor
/// alone when the host app disabled cursor rects itself.
#[doc(hidden)]
pub fn reassert(
    window: &winit::window::Window,
    rects: &mut MacosCursorRects,
    image: CursorImage,
) {
    let Some(Some(cursor)) = IMAGES.with(|c| c.borrow_mut().cached(image, SOURCE_SCALE)) else {
        return;
    };
    let Some(ns_window) = super::geometry::rune_ns_window(window) else { return };
    let window_id = ns_window.as_ptr().addr();
    match rects.step_reassert(window_id, || are_cursor_rects_enabled(&ns_window)) {
        MacosImageReassert::Set { disable_rects } => {
            if disable_rects {
                // SAFETY: `ns_window` is a live `NSWindow` on the main thread.
                unsafe {
                    let _: () = msg_send![&*ns_window, disableCursorRects];
                }
            }
            cursor.set();
        }
        MacosImageReassert::Skip => {}
    }
}

fn build_ns_cursor(d: &Decoded) -> Result<Retained<NSCursor>, String> {
    let (w, h) = (d.width as isize, d.height as isize);
    autoreleasepool(|| {
        // SAFETY: `NSDeviceRGBColorSpace` is an immutable AppKit `NSString *` constant.
        let color_space = unsafe { NSString::retain_ptr(NSDeviceRGBColorSpace) }
            .ok_or("missing NSDeviceRGBColorSpace")?;
        // Default bitmapFormat: premultiplied alpha-last RGBA.
        // SAFETY: null planes asks `NSBitmapImageRep` to allocate its own width × height × 4 buffer.
        let rep = unsafe {
            NSBitmapImageRep::with_bitmap_data_planes_format(
                std::ptr::null_mut(),
                w,
                h,
                8,
                4,
                true,
                false,
                &color_space,
                NSBitmapFormat::empty(),
                w * 4,
                32,
            )
        }
        .ok_or("could not allocate a cursor bitmap")?;
        let data = rep.bitmap_data();
        // SAFETY: `rep` is a live `NSBitmapImageRep`; `bytesPerRow` returns `NSInteger`.
        let stride: NSInteger = unsafe { msg_send![&*rep, bytesPerRow] };
        if data.is_null() || stride < w * 4 {
            return Err("the cursor bitmap has no pixels".into());
        }
        let row_bytes = w as usize * 4;
        for (y, row) in d.rgba.chunks_exact(row_bytes).enumerate() {
            // SAFETY: `rep` owns `h` rows of `stride >= row_bytes` bytes starting at `data`.
            let out = unsafe {
                std::slice::from_raw_parts_mut(data.offset(y as isize * stride), row_bytes)
            };
            for (o, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0.iter()) {
                for i in 0..3 {
                    o[i] = ((p[i] as u32 * p[3] as u32 + 127) / 255) as u8;
                }
                o[3] = p[3];
            }
        }
        let rep = rep.by_retagging_with_color_space(&NSColorSpace::srgb()).unwrap_or(rep);
        let size = NSSize::new(d.width as f64 / d.scale as f64, d.height as f64 / d.scale as f64);
        let ns_image = NSImage::with_size(size);
        ns_image.add_representation(&rep);
        let [x, y] = d.hot.map(|h| h as f64 / d.scale as f64);
        Ok(NSCursor::with_image_hot_spot(&ns_image, NSPoint::new(x, y)))
    })
}

/// An NSCursor whose image is sized in points with `d`'s pixels as its bitmap, so a 2x PNG is
/// sharp on Retina and its size in points everywhere.
#[cfg(all(any(test, feature = "test-hooks"), feature = "png"))]
#[doc(hidden)] pub fn ns_cursor(d: &Decoded) -> Result<Retained<NSCursor>, String> {
    build_ns_cursor(d)
}

/// Resolves AppKit's `NSCursor` for `cursor` without calling `-[NSCursor set]`. Main thread.
#[doc(hidden)] pub fn resolve_ns_cursor(cursor: Cursor) -> Option<Retained<NSCursor>> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let resolved = match cursor {
        Cursor::Hidden => winit::platform::macos::invisible_ns_cursor(),
        Cursor::Image(image) => native(image).unwrap_or_else(NSCursor::arrow_cursor),
        other => winit::platform::macos::ns_cursor_for_icon(crate::cursor::os::icon(other)),
    };
    Some(resolved)
}

/// `[NSCursor set]` for `cursor`. Main thread.
#[doc(hidden)] pub fn set_ns_cursor(cursor: Cursor) {
    #[cfg(feature = "macos-background-cursor")]
    sets_cursor_in_background();
    if let Some(ns) = resolve_ns_cursor(cursor) {
        ns.set();
    }
}

/// The window server ignores `[NSCursor set]` from an app that isn't active, which an overlay's
/// app usually isn't. WindowServer's per-connection `SetsCursorInBackground` property lifts
/// that; it's private, so it's opt-in (`macos-background-cursor`), looked up at run time and
/// skipped if it's gone. Without the feature none of its names are in the binary.
#[cfg(feature = "macos-background-cursor")]
fn sets_cursor_in_background() {
    use std::ffi::{c_char, c_void};
    thread_local! { static DONE: Cell<bool> = const { Cell::new(false) }; }
    if DONE.with(|done| done.replace(true)) {
        return;
    }
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: *const c_void;
    }
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    // SAFETY: both symbols have these C signatures; the key and value outlive the call.
    unsafe {
        let (main, set) = (
            dlsym(RTLD_DEFAULT, c"_CGSDefaultConnection".as_ptr()),
            dlsym(RTLD_DEFAULT, c"CGSSetConnectionProperty".as_ptr()),
        );
        if main.is_null() || set.is_null() {
            return;
        }
        let main: extern "C" fn() -> i32 = std::mem::transmute(main);
        let set: extern "C" fn(i32, i32, *const c_void, *const c_void) -> i32 =
            std::mem::transmute(set);
        let key = NSString::from_str("SetsCursorInBackground");
        let connection = main();
        set(connection, connection, key.as_ptr().cast(), kCFBooleanTrue);
    }
}