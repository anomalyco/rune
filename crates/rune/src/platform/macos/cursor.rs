//! AppKit cursors set directly: for overlays, which are rarely the key window, and for point-sized
//! custom image cursors. Standard system cursor resolution delegates to `rune-window`'s single
//! authoritative AppKit table (`winit::platform::macos::{ns_cursor_for_icon, invisible_ns_cursor}`).

#![allow(unsafe_code)]

#[cfg(feature = "macos-background-cursor")]
use std::cell::Cell;
use std::cell::RefCell;

use rune_objc::app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSColorSpace, NSCursor, NSDeviceRGBColorSpace, NSImage,
};
use rune_objc::foundation::NSThread;
use rune_objc::{
    BOOL, NSInteger, NSPoint, NSSize, NSString, Retained, autoreleasepool, from_objc_bool,
    msg_send,
};

use crate::cursor::CursorImage;
use crate::cursor::image::{Decoded, ImageCursors, SOURCE_SCALE};
use crate::el::Cursor;

thread_local! {
    static IMAGES: RefCell<ImageCursors<Retained<NSCursor>>> = const { RefCell::new(ImageCursors::new()) };
}

/// The NSCursor for `image`, made once. `None` if it didn't decode.
fn native(image: CursorImage) -> Option<Retained<NSCursor>> {
    IMAGES.with(|c| c.borrow_mut().get(image, SOURCE_SCALE, build_ns_cursor))
}

/// Sets an image cursor on `window` itself, with the window's cursor rects off so AppKit doesn't
/// put the window cursor back on entering, focus or a rect rebuild. Turns cursor rects back on
/// for any other cursor. Returns `None` when the image is set; otherwise the cursor to apply
/// (falling back to the arrow if an image didn't decode).
pub(crate) fn window_cursor(window: &winit::window::Window, next: Cursor) -> Option<Cursor> {
    let Some(ns_window) = super::geometry::rune_ns_window(window) else { return Some(next) };
    if let Cursor::Image(image) = next
        && let Some(cursor) = native(image)
    {
        // SAFETY: `ns_window` is a live `NSWindow` on the main thread.
        unsafe {
            let _: () = msg_send![&*ns_window, disableCursorRects];
        }
        cursor.set();
        return None;
    }
    let next = if matches!(next, Cursor::Image(_)) { Cursor::Default } else { next };
    // SAFETY: `ns_window` is a live `NSWindow` on the main thread; returns `BOOL`.
    let enabled: BOOL = unsafe { msg_send![&*ns_window, areCursorRectsEnabled] };
    if !from_objc_bool(enabled) {
        // SAFETY: `ns_window` is a live `NSWindow` on the main thread.
        unsafe {
            let _: () = msg_send![&*ns_window, enableCursorRects];
        }
        if let Some(view) = super::geometry::rune_content_view(window) {
            // SAFETY: `ns_window` and `view` are live AppKit objects on the main thread.
            unsafe {
                let _: () = msg_send![&*ns_window, invalidateCursorRectsForView: view.as_ptr()];
            }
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

// TODO(rune-objc): Return `rune_objc::Retained<NSCursor>` once `input/cursor/image_tests.rs` migrates.
fn to_objc2_cursor(cursor: Retained<NSCursor>) -> objc2::rc::Retained<objc2_app_kit::NSCursor> {
    let raw = cursor.into_raw().cast::<objc2_app_kit::NSCursor>();
    // SAFETY: Transfers the `+1` retain count from `rune_objc::Retained` to `objc2::rc::Retained`.
    unsafe { objc2::rc::Retained::from_raw(raw) }.expect("live NSCursor pointer was null")
}

/// An NSCursor whose image is sized in points with `d`'s pixels as its bitmap, so a 2x PNG is
/// sharp on Retina and its size in points everywhere.
// TODO(rune-objc): Return `rune_objc::Retained<NSCursor>` once `input/cursor/image_tests.rs` migrates.
#[cfg(all(test, feature = "png"))]
pub(crate) fn ns_cursor(
    d: &Decoded,
) -> Result<objc2::rc::Retained<objc2_app_kit::NSCursor>, String> {
    build_ns_cursor(d).map(to_objc2_cursor)
}

fn resolve_rune_cursor(cursor: Cursor) -> Option<Retained<NSCursor>> {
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

/// Resolves AppKit's `NSCursor` for `cursor` without calling `-[NSCursor set]`. Main thread.
// TODO(rune-objc): Return `rune_objc::Retained<NSCursor>` once `image_tests.rs` migrates.
pub(crate) fn resolve_ns_cursor(
    cursor: Cursor,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSCursor>> {
    resolve_rune_cursor(cursor).map(to_objc2_cursor)
}

/// `[NSCursor set]` for `cursor`. Main thread.
pub(crate) fn set_ns_cursor(cursor: Cursor) {
    #[cfg(feature = "macos-background-cursor")]
    sets_cursor_in_background();
    if let Some(ns) = resolve_rune_cursor(cursor) {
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