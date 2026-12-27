//! macOS `NSCursor` mapping for all [`CursorIcon`] variants plus RGBA [`CustomCursorSource`].
//!
//! Single authoritative AppKit cursor table shared by `rune-window` and `rune` overlays, using
//! thread-local caching (zero `unsafe impl Send/Sync` wrappers, and zero repeated HIServices PDF
//! disk reads when the opt-in `apple-private-apis` feature is enabled).

#![allow(unsafe_code)]

use std::cell::{OnceCell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_uchar;
use std::ptr;
use std::slice;

use rune_objc::app_kit::{
    NSBitmapImageRep, NSCursor, NSCursorFrameResizeDirections, NSCursorFrameResizePosition,
    NSDeviceRGBColorSpace, NSImage, NSView, NSWindow,
};
use rune_objc::core_graphics::{
    CGError, CGWarpMouseCursorPosition, associate_mouse_and_cursor,
};
#[cfg(feature = "apple-private-apis")]
use rune_objc::foundation::{NSDictionary, NSNumber};
use rune_objc::foundation::{NSData, NSThread};
#[cfg(feature = "apple-private-apis")]
use rune_objc::{NSString, Sel};
use rune_objc::{
    BOOL, CGFloat, CGPoint, NSInteger, NSPoint, NSRect, NSSize, Retained, class, from_objc_bool,
    msg_send, sel,
};

use super::gestures::{CursorRectKind, cursor_rect_action, cursor_rect_inset_flags};
#[cfg(feature = "apple-private-apis")]
use super::objc::down_ref;
use super::objc::{class_responds_to, retain_static_str};
use super::view::RuneView;
use super::window_delegate::RuneWindowDelegate;
use crate::cursor::{Cursor, CursorIcon, CustomCursorSource};
use crate::dpi::Position;
use crate::event_loop::{ExternalError, NotSupportedError, OsError};
use crate::window::CursorGrabMode;

pub(crate) fn default_cursor() -> Retained<NSCursor> {
    NSCursor::arrow_cursor()
}

pub(crate) fn cursor_from_custom(source: &CustomCursorSource) -> Retained<NSCursor> {
    let width = source.width();
    let height = source.height();
    let rgba = source.rgba();
    // SAFETY: `NSDeviceRGBColorSpace` is an immutable AppKit `NSString *` constant.
    let color_space = unsafe { retain_static_str(NSDeviceRGBColorSpace) };

    // SAFETY: `NSBitmapImageRep` allocates its own backing plane when passed a null planes pointer
    // with valid positive `width`, `height`, 8-bit 4-channel RGBA layout.
    let bitmap = unsafe {
        NSBitmapImageRep::with_bitmap_data_planes(
            ptr::null_mut::<*mut c_uchar>(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            &color_space,
            width as isize * 4,
            32,
        )
    };
    let Some(bitmap) = bitmap else {
        return default_cursor();
    };

    let data_ptr = bitmap.bitmap_data();
    if data_ptr.is_null() {
        return default_cursor();
    }
    // SAFETY: `bitmap_data` points to `width * height * 4 == rgba.len()` writable bytes owned by
    // `bitmap`.
    let bitmap_data = unsafe { slice::from_raw_parts_mut(data_ptr, rgba.len()) };
    bitmap_data.copy_from_slice(rgba);

    let image = NSImage::with_size(NSSize::new(f64::from(width), f64::from(height)));
    image.add_representation(&bitmap);
    let hotspot = NSPoint::new(f64::from(source.hotspot_x()), f64::from(source.hotspot_y()));
    NSCursor::with_image_hot_spot(&image, hotspot)
}

pub(crate) fn invisible_cursor() -> Retained<NSCursor> {
    assert!(NSThread::is_main_thread(), "invisible_cursor must be called on the main thread");
    // Minimal 16x16 transparent GIF used when hiding the cursor inside a cursor rect.
    const CURSOR_BYTES: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x10, 0x00, 0x10, 0x00, 0xf0, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00,
        0x00, 0x00, 0x10, 0x00, 0x10, 0x00, 0x00, 0x02, 0x0e, 0x84, 0x8f, 0xa9, 0xcb, 0xed, 0x0f,
        0xa3, 0x9c, 0xb4, 0xda, 0x8b, 0xb3, 0x3e, 0x05, 0x00, 0x3b,
    ];

    thread_local! {
        static CURSOR: OnceCell<Retained<NSCursor>> = const { OnceCell::new() };
    }
    CURSOR.with(|cell| {
        cell.get_or_init(|| {
            let data = NSData::with_bytes(CURSOR_BYTES);
            NSImage::with_data(&data)
                .map(|image| NSCursor::with_image_hot_spot(&image, NSPoint::new(0.0, 0.0)))
                .unwrap_or_else(default_cursor)
        })
        .clone()
    })
}

/// macOS 15's public `+[NSCursor frameResizeCursorFromPosition:inDirections:]`, or `None` on
/// older macOS releases lacking that selector (checked via `respondsToSelector:` in `rune-objc`).
fn frame_resize_cursor(
    position: NSCursorFrameResizePosition,
    directions: NSCursorFrameResizeDirections,
) -> Option<Retained<NSCursor>> {
    NSCursor::frame_resize_cursor(position, directions)
}

#[cfg(feature = "apple-private-apis")]
fn try_cursor_from_selector(selector: Sel) -> Retained<NSCursor> {
    let cls = class!(NSCursor);
    if class_responds_to(cls, selector) {
        // SAFETY: `class_responds_to` verified the zero-argument class selector exists and returns
        // an autoreleased `NSCursor *` (or null).
        let raw: *mut NSCursor = unsafe { msg_send![cls, performSelector: selector] };
        // SAFETY: Retains the `+0` cursor pointer if non-null.
        let cursor = unsafe { Retained::retain_raw(raw) };
        if let Some(cursor) = cursor {
            return cursor;
        }
    }
    default_cursor()
}

#[cfg(feature = "apple-private-apis")]
fn load_hiservices_cursor(name: &str) -> Retained<NSCursor> {
    const ROOT: &str = "/System/Library/Frameworks/ApplicationServices.framework/Versions/A/\
                        Frameworks/HIServices.framework/Versions/A/Resources/cursors";
    let pdf_path = NSString::from_str(&format!("{ROOT}/{name}/cursor.pdf"));
    let Some(image) = NSImage::by_referencing_file(&pdf_path) else {
        return default_cursor();
    };

    let info_path = NSString::from_str(&format!("{ROOT}/{name}/info.plist"));
    // SAFETY: `+[NSDictionary dictionaryWithContentsOfFile:]` returns null if the file is absent
    // or unreadable, or a `+0` autoreleased `NSDictionary *`.
    let raw_info: *mut NSDictionary = unsafe {
        msg_send![class!(NSDictionary), dictionaryWithContentsOfFile: info_path.as_objc_ptr()]
    };
    // SAFETY: Retains the `+0` dictionary pointer if non-null.
    let info = unsafe { Retained::retain_raw(raw_info) };
    let size = image.size();
    let (mut x, mut y) = (size.width / 2.0, size.height / 2.0);
    if let Some(info) = info {
        let number_cls = class!(NSNumber);
        if let Some(v) = info.object_for_str_key(&NSString::from_str("hotx"))
            && let Some(n) = down_ref::<NSNumber>(&v, number_cls)
        {
            x = n.cgfloat_value();
        }
        if let Some(v) = info.object_for_str_key(&NSString::from_str("hoty"))
            && let Some(n) = down_ref::<NSNumber>(&v, number_cls)
        {
            y = n.cgfloat_value();
        }
    }
    NSCursor::with_image_hot_spot(&image, NSPoint::new(x, y))
}

#[cfg(feature = "apple-private-apis")]
fn cached_hiservices_move() -> Retained<NSCursor> {
    thread_local! {
        static MOVE: OnceCell<Retained<NSCursor>> = const { OnceCell::new() };
    }
    MOVE.with(|cell| cell.get_or_init(|| load_hiservices_cursor("move")).clone())
}

#[cfg(feature = "apple-private-apis")]
fn cached_hiservices_cell() -> Retained<NSCursor> {
    thread_local! {
        static CELL: OnceCell<Retained<NSCursor>> = const { OnceCell::new() };
    }
    CELL.with(|cell| cell.get_or_init(|| load_hiservices_cursor("cell")).clone())
}

pub(crate) fn cursor_from_icon(icon: CursorIcon) -> Retained<NSCursor> {
    use NSCursorFrameResizeDirections as Dir;
    use NSCursorFrameResizePosition as Pos;
    assert!(NSThread::is_main_thread(), "cursor_from_icon must be called on the main thread");
    let cls = class!(NSCursor);
    match icon {
        CursorIcon::Default => default_cursor(),
        CursorIcon::Pointer => NSCursor::pointing_hand_cursor(),
        CursorIcon::Grab => NSCursor::open_hand_cursor(),
        CursorIcon::Grabbing => NSCursor::closed_hand_cursor(),
        CursorIcon::Text => NSCursor::i_beam_cursor(),
        CursorIcon::VerticalText => NSCursor::i_beam_cursor_for_vertical_layout(),
        CursorIcon::Copy => NSCursor::drag_copy_cursor(),
        CursorIcon::Alias => NSCursor::drag_link_cursor(),
        CursorIcon::NotAllowed | CursorIcon::NoDrop => NSCursor::operation_not_allowed_cursor(),
        CursorIcon::ContextMenu => NSCursor::contextual_menu_cursor(),
        CursorIcon::Crosshair => NSCursor::crosshair_cursor(),
        CursorIcon::EResize => NSCursor::resize_right_cursor(),
        CursorIcon::NResize => NSCursor::resize_up_cursor(),
        CursorIcon::WResize => NSCursor::resize_left_cursor(),
        CursorIcon::SResize => NSCursor::resize_down_cursor(),
        CursorIcon::ColResize if class_responds_to(cls, sel!(columnResizeCursor)) => {
            NSCursor::column_resize_cursor().unwrap_or_else(NSCursor::resize_left_right_cursor)
        }
        CursorIcon::ColResize => NSCursor::resize_left_right_cursor(),
        CursorIcon::RowResize if class_responds_to(cls, sel!(rowResizeCursor)) => {
            NSCursor::row_resize_cursor().unwrap_or_else(NSCursor::resize_up_down_cursor)
        }
        CursorIcon::RowResize => NSCursor::resize_up_down_cursor(),
        CursorIcon::EwResize => frame_resize_cursor(Pos::Left, Dir::All)
            .unwrap_or_else(NSCursor::resize_left_right_cursor),
        CursorIcon::NsResize => {
            frame_resize_cursor(Pos::Top, Dir::All).unwrap_or_else(NSCursor::resize_up_down_cursor)
        }
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::NwseResize => frame_resize_cursor(Pos::TopLeft, Dir::All).unwrap_or_else(|| {
            try_cursor_from_selector(sel!(_windowResizeNorthWestSouthEastCursor))
        }),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::NwseResize => {
            frame_resize_cursor(Pos::TopLeft, Dir::All).unwrap_or_else(NSCursor::crosshair_cursor)
        }
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::NeswResize => frame_resize_cursor(Pos::TopRight, Dir::All).unwrap_or_else(|| {
            try_cursor_from_selector(sel!(_windowResizeNorthEastSouthWestCursor))
        }),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::NeswResize => {
            frame_resize_cursor(Pos::TopRight, Dir::All).unwrap_or_else(NSCursor::crosshair_cursor)
        }
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::NeResize => try_cursor_from_selector(sel!(_windowResizeNorthEastCursor)),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::NeResize => frame_resize_cursor(Pos::TopRight, Dir::Outward)
            .unwrap_or_else(NSCursor::crosshair_cursor),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::NwResize => try_cursor_from_selector(sel!(_windowResizeNorthWestCursor)),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::NwResize => frame_resize_cursor(Pos::TopLeft, Dir::Outward)
            .unwrap_or_else(NSCursor::crosshair_cursor),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::SeResize => try_cursor_from_selector(sel!(_windowResizeSouthEastCursor)),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::SeResize => frame_resize_cursor(Pos::BottomRight, Dir::Outward)
            .unwrap_or_else(NSCursor::crosshair_cursor),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::SwResize => try_cursor_from_selector(sel!(_windowResizeSouthWestCursor)),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::SwResize => frame_resize_cursor(Pos::BottomLeft, Dir::Outward)
            .unwrap_or_else(NSCursor::crosshair_cursor),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::Help => try_cursor_from_selector(sel!(_helpCursor)),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::Help => default_cursor(),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::ZoomIn => NSCursor::zoom_in_cursor()
            .unwrap_or_else(|| try_cursor_from_selector(sel!(_zoomInCursor))),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::ZoomIn => NSCursor::zoom_in_cursor().unwrap_or_else(default_cursor),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::ZoomOut => NSCursor::zoom_out_cursor()
            .unwrap_or_else(|| try_cursor_from_selector(sel!(_zoomOutCursor))),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::ZoomOut => NSCursor::zoom_out_cursor().unwrap_or_else(default_cursor),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::Wait | CursorIcon::Progress => {
            try_cursor_from_selector(sel!(busyButClickableCursor))
        }
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::Wait | CursorIcon::Progress => default_cursor(),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::Move | CursorIcon::AllScroll => cached_hiservices_move(),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::Move | CursorIcon::AllScroll => NSCursor::open_hand_cursor(),
        #[cfg(feature = "apple-private-apis")]
        CursorIcon::Cell => cached_hiservices_cell(),
        #[cfg(not(feature = "apple-private-apis"))]
        CursorIcon::Cell => NSCursor::crosshair_cursor(),
    }
}

/// Returns whether `-[NSCursor set]` may be invoked immediately after invalidating `RuneView`'s
/// cursor rects.
///
/// Requires a visible, non-miniaturized key window outside live resize with cursor rects enabled
/// (preserving `disableCursorRects` custom image cursors), a finite, non-empty active cursor rect
/// containing `view_pt` over `[rx, rx + rw) × [ry, ry + rh)` (so the 4 pt outer resize-edge inset
/// stays excluded), the window being the frontmost window at the pointer (so overlapping non-key
/// floating panels or always-on-top windows keep their cursor), and a root-view hit test resolving
/// directly to `RuneView` (leaving native child subviews, titlebar buttons, and filtered-out
/// overlay regions untouched).
pub(crate) fn should_set_cursor_immediately(
    is_key_window: bool,
    in_live_resize: bool,
    cursor_rects_enabled: bool,
    view_pt: (f64, f64),
    active_rect: Option<(f64, f64, f64, f64)>,
    is_topmost_window: bool,
    hit_is_self: bool,
) -> bool {
    if !is_key_window
        || in_live_resize
        || !cursor_rects_enabled
        || !is_topmost_window
        || !hit_is_self
    {
        return false;
    }
    let Some((rx, ry, rw, rh)) = active_rect else {
        return false;
    };
    let (x, y) = view_pt;
    if !(x.is_finite()
        && y.is_finite()
        && rx.is_finite()
        && ry.is_finite()
        && rw.is_finite()
        && rh.is_finite())
        || rw <= 0.0
        || rh <= 0.0
    {
        return false;
    }
    x >= rx && x < rx + rw && y >= ry && y < ry + rh
}

fn view_cursor_rect_action(
    view: &RuneView,
    window: Option<&NSWindow>,
    visible: bool,
) -> Option<(CursorRectKind, NSRect)> {
    let (inset_edges, inset_top) = if visible {
        window.map_or((false, false), |w| cursor_rect_inset_flags(w.style_mask()))
    } else {
        (false, false)
    };
    cursor_rect_action(visible, view.bounds(), inset_edges, inset_top)
}

fn is_topmost_window_at_point(win: &NSWindow, win_pt: NSPoint) -> bool {
    let win_num = win.window_number();
    if win_num <= 0 {
        return false;
    }
    let screen_pt = win.convert_point_to_screen(win_pt);
    if !screen_pt.x.is_finite() || !screen_pt.y.is_finite() {
        return false;
    }
    // SAFETY: Main-thread AppKit call; `windowNumberAtPoint:belowWindowWithWindowNumber:` returns
    // `NSInteger` (matching `NSWindow.windowNumber`, or `<= 0` when no window covers `screen_pt`).
    let top: NSInteger = unsafe {
        msg_send![
            class!(NSWindow),
            windowNumberAtPoint: screen_pt,
            belowWindowWithWindowNumber: 0isize
        ]
    };
    top == win_num
}

fn root_hit_test_is_view(view: &RuneView, win_pt: NSPoint) -> bool {
    let Some(mut root) = view.superview() else {
        return false;
    };
    while let Some(parent) = root.superview() {
        root = parent;
    }
    // SAFETY: `root` is the live root frame `NSView` (`superview == nil`) on the main thread, so
    // `hitTest:` expects window coordinates (`win_pt`) and returns a nullable `+0` `NSView *`.
    let hit: *mut NSView = unsafe { msg_send![&*root, hitTest: win_pt] };
    ptr::eq(hit, view.as_ptr().cast::<NSView>())
}

const MAX_PENDING_CURSOR_VIEWS: usize = 64;

thread_local! {
    /// Main-thread `RuneView` addresses whose last `apply_cursor_immediately` call was skipped by
    /// a transient guard (non-key window, live resize, disabled cursor rects, z-order, or hit-test).
    /// Keyed by raw address with no retained pointer; an address-reuse collision only triggers one
    /// harmless guarded retry.
    static PENDING_CURSOR_APPLY: RefCell<VecDeque<usize>> =
        const { RefCell::new(VecDeque::new()) };
}

pub(crate) fn set_pending_view_in(list: &mut VecDeque<usize>, key: usize, pending: bool) {
    if pending {
        if !list.contains(&key) {
            if list.len() >= MAX_PENDING_CURSOR_VIEWS {
                list.pop_front();
            }
            list.push_back(key);
        }
    } else {
        list.retain(|&entry| entry != key);
    }
}

fn is_cursor_apply_pending(view: &RuneView) -> bool {
    let key = view.as_ptr().addr();
    PENDING_CURSOR_APPLY.with(|cell| cell.borrow().contains(&key))
}

fn set_cursor_apply_pending(view: &RuneView, pending: bool) {
    let key = view.as_ptr().addr();
    PENDING_CURSOR_APPLY.with(|cell| set_pending_view_in(&mut cell.borrow_mut(), key, pending));
}

/// Retries a previously skipped `apply_cursor_immediately` call on `view` (no-op in the steady
/// state when no cursor update is pending).
pub(crate) fn retry_pending_cursor(view: &RuneView) {
    if !is_cursor_apply_pending(view) {
        return;
    }
    let Some(win) = NSView::window(view) else {
        return;
    };
    if apply_cursor_immediately(&win, view) {
        set_cursor_apply_pending(view, false);
    }
}

fn apply_cursor_immediately(win: &NSWindow, view: &RuneView) -> bool {
    let is_key_window = win.is_key_window() && win.is_visible() && !win.is_miniaturized();
    if !is_key_window {
        return false;
    }
    let in_live_resize = win.in_live_resize();
    if in_live_resize {
        return false;
    }
    // SAFETY: `win` is a live main-thread `NSWindow`; `areCursorRectsEnabled` returns `BOOL`.
    let enabled: BOOL = unsafe { msg_send![win, areCursorRectsEnabled] };
    let cursor_rects_enabled = from_objc_bool(enabled);
    if !cursor_rects_enabled {
        return false;
    }
    let Some(host_win) = NSView::window(view) else {
        return false;
    };
    if !ptr::eq(host_win.as_objc_ptr(), win.as_objc_ptr()) {
        return false;
    }
    // Release the `cursor_state` borrow before querying AppKit or invoking `hitTest:` / `set`.
    let (visible, cursor) = {
        let state = view.ivars().cursor_state.borrow();
        (state.visible, state.cursor.clone())
    };
    let active_rect = view_cursor_rect_action(view, Some(win), visible)
        .map(|(_, r)| (r.origin.x, r.origin.y, r.size.width, r.size.height));
    // SAFETY: `win` is a live `NSWindow` on the main thread responding to
    // `mouseLocationOutsideOfEventStream`.
    let win_pt: NSPoint = unsafe { msg_send![win, mouseLocationOutsideOfEventStream] };
    let view_pt = view.convert_point_from_view(win_pt, None);
    let pt = (view_pt.x, view_pt.y);
    // Short-circuit before z-order query (`windowNumberAtPoint:`) and `hitTest:` (which can invoke
    // `RuneView`'s hit-test filter).
    if !should_set_cursor_immediately(
        is_key_window,
        in_live_resize,
        cursor_rects_enabled,
        pt,
        active_rect,
        true,
        true,
    ) {
        return false;
    }
    let is_topmost_window = is_topmost_window_at_point(win, win_pt);
    if !is_topmost_window {
        return false;
    }
    let hit_is_self = root_hit_test_is_view(view, win_pt);
    if !should_set_cursor_immediately(
        is_key_window,
        in_live_resize,
        cursor_rects_enabled,
        pt,
        active_rect,
        is_topmost_window,
        hit_is_self,
    ) {
        return false;
    }
    if visible {
        cursor.set();
    } else {
        invisible_cursor().set();
    }
    true
}

fn refresh_cursor(win: &NSWindow, view: &RuneView) {
    // SAFETY: Both `win` and `view` are live AppKit objects on the main thread.
    unsafe {
        let (): () = msg_send![win, invalidateCursorRectsForView: view.as_ptr()];
    }
    let applied = apply_cursor_immediately(win, view);
    set_cursor_apply_pending(view, !applied);
}

impl RuneView {
    pub(crate) fn handle_reset_cursor_rects(&self) {
        // Release the `cursor_state` borrow before invoking AppKit (`window` / `addCursorRect:`).
        let (visible, cursor) = {
            let state = self.ivars().cursor_state.borrow();
            (state.visible, state.cursor.clone())
        };
        let window = NSView::window(self);
        match view_cursor_rect_action(self, window.as_deref(), visible) {
            None => {}
            Some((CursorRectKind::Invisible, rect)) => {
                let cursor = invisible_cursor();
                // SAFETY: `self` and `cursor` are live main-thread AppKit objects.
                unsafe {
                    let (): () = msg_send![self, addCursorRect: rect, cursor: cursor.as_ptr()];
                }
            }
            Some((CursorRectKind::Custom, rect)) => {
                // SAFETY: `self` and `cursor` are live main-thread AppKit objects.
                unsafe {
                    let (): () = msg_send![self, addCursorRect: rect, cursor: cursor.as_ptr()];
                }
            }
        }
        if let Some(win) = window.as_deref()
            && is_cursor_apply_pending(self)
            && apply_cursor_immediately(win, self)
        {
            set_cursor_apply_pending(self, false);
        }
    }
}

impl RuneWindowDelegate {
    pub(crate) fn set_cursor(&self, cursor: Cursor) {
        let view = self.view();
        let ns_cursor = match cursor {
            Cursor::Icon(icon) => cursor_from_icon(icon),
            Cursor::Custom(custom) => cursor_from_custom(custom.source()),
        };
        if view.cursor_icon().is_equal(Some(ns_cursor.as_any_object())) {
            if is_cursor_apply_pending(&view) {
                let win = self.effective_window();
                let applied = apply_cursor_immediately(&win, &view);
                set_cursor_apply_pending(&view, !applied);
            }
            return;
        }
        view.set_cursor_icon(ns_cursor);
        let win = self.effective_window();
        refresh_cursor(&win, &view);
    }

    pub(crate) fn set_cursor_visible(&self, visible: bool) {
        let view = self.view();
        if view.set_cursor_visible(visible) {
            let win = self.effective_window();
            refresh_cursor(&win, &view);
        } else if is_cursor_apply_pending(&view) {
            let win = self.effective_window();
            let applied = apply_cursor_immediately(&win, &view);
            set_cursor_apply_pending(&view, !applied);
        }
    }

    pub(crate) fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> {
        let associate = match mode {
            CursorGrabMode::Locked => false,
            CursorGrabMode::None => true,
            CursorGrabMode::Confined => {
                return Err(ExternalError::NotSupported(NotSupportedError::new()));
            }
        };
        let status = associate_mouse_and_cursor(associate);
        if status == CGError::Success {
            Ok(())
        } else {
            Err(ExternalError::Os(OsError::new(format!("CGError({status:?})"))))
        }
    }

    pub(crate) fn set_cursor_position(&self, position: Position) -> Result<(), ExternalError> {
        let win_pos = self.inner_position()?.to_logical::<CGFloat>(self.scale_factor());
        let cursor_pos = position.to_logical::<CGFloat>(self.scale_factor());
        let pt = CGPoint { x: cursor_pos.x + win_pos.x, y: cursor_pos.y + win_pos.y };
        // SAFETY: `CGWarpMouseCursorPosition` takes a scalar `CGPoint` on macOS.
        let s1 = unsafe { CGWarpMouseCursorPosition(pt) };
        if s1 != CGError::Success {
            return Err(ExternalError::Os(OsError::new(format!("CGError({s1:?})"))));
        }
        let s2 = associate_mouse_and_cursor(true);
        if s2 != CGError::Success {
            return Err(ExternalError::Os(OsError::new(format!("CGError({s2:?})"))));
        }
        Ok(())
    }

    pub(crate) fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> {
        self.geometry_window().set_ignores_mouse_events(!hittest);
        Ok(())
    }
}
