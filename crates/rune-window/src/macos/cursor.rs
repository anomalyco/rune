//! macOS `NSCursor` mapping for all [`CursorIcon`] variants plus RGBA [`CustomCursorSource`].
//!
//! Single authoritative AppKit cursor table shared by `rune-window` and `rune` overlays, using
//! thread-local caching (zero `unsafe impl Send/Sync` wrappers, zero repeated HIServices PDF disk
//! reads).

#![allow(unsafe_code)]

use std::cell::OnceCell;
use std::ffi::c_uchar;
use std::slice;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{AnyThread, ClassType, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBitmapImageRep, NSCursor, NSCursorFrameResizeDirections,
    NSCursorFrameResizePosition, NSDeviceRGBColorSpace, NSImage,
};
use objc2_core_foundation::{CGFloat, CGPoint};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGError, CGWarpMouseCursorPosition,
};
use objc2_foundation::{
    NSData, NSDictionary, NSNumber, NSObject, NSPoint, NSSize, NSString, ns_string,
};

use super::window_delegate::RuneWindowDelegate;
use crate::cursor::{Cursor, CursorIcon, CustomCursorSource};
use crate::dpi::Position;
use crate::event_loop::{ExternalError, NotSupportedError, OsError};
use crate::window::CursorGrabMode;

pub(crate) fn default_cursor() -> Retained<NSCursor> {
    NSCursor::arrowCursor()
}

pub(crate) fn cursor_from_custom(source: &CustomCursorSource) -> Retained<NSCursor> {
    let width = source.width();
    let height = source.height();
    let rgba = source.rgba();

    // SAFETY: `NSBitmapImageRep` allocates its own backing plane when passed a null planes pointer
    // with valid positive `width`, `height`, 8-bit 4-channel RGBA layout.
    let Some(bitmap) = (unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut::<*mut c_uchar>(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            width as isize * 4,
            32,
        )
    }) else {
        return default_cursor();
    };

    // SAFETY: `bitmapData` points to `width * height * 4 == rgba.len()` writable bytes owned by
    // `bitmap`.
    let bitmap_data = unsafe { slice::from_raw_parts_mut(bitmap.bitmapData(), rgba.len()) };
    bitmap_data.copy_from_slice(rgba);

    let image =
        NSImage::initWithSize(NSImage::alloc(), NSSize::new(f64::from(width), f64::from(height)));
    image.addRepresentation(&bitmap);
    let hotspot = NSPoint::new(f64::from(source.hotspot_x()), f64::from(source.hotspot_y()));
    NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &image, hotspot)
}

pub(crate) fn invisible_cursor(_mtm: MainThreadMarker) -> Retained<NSCursor> {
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
            NSImage::initWithData(NSImage::alloc(), &data)
                .map(|image| {
                    NSCursor::initWithImage_hotSpot(
                        NSCursor::alloc(),
                        &image,
                        NSPoint::new(0.0, 0.0),
                    )
                })
                .unwrap_or_else(default_cursor)
        })
        .clone()
    })
}

/// macOS 15's public `+[NSCursor frameResizeCursorFromPosition:inDirections:]`, or `None` on
/// older macOS releases lacking that selector.
fn frame_resize_cursor(position: NSCursorFrameResizePosition) -> Option<Retained<NSCursor>> {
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

fn try_cursor_from_selector(sel: Sel) -> Retained<NSCursor> {
    let cls = NSCursor::class();
    if cls.metaclass().responds_to(sel) {
        // SAFETY: `metaclass().responds_to(sel)` verified the zero-argument class selector exists
        // and returns an `NSCursor` (or `nil`, handled via `Option`).
        let cursor: Option<Retained<NSCursor>> = unsafe { msg_send![cls, performSelector: sel] };
        if let Some(cursor) = cursor {
            return cursor;
        }
    }
    default_cursor()
}

fn load_hiservices_cursor(name: &NSString) -> Retained<NSCursor> {
    let root = ns_string!(
        "/System/Library/Frameworks/ApplicationServices.framework/Versions/A/Frameworks/\
         HIServices.framework/Versions/A/Resources/cursors"
    );
    let cursor_path = root.stringByAppendingPathComponent(name);
    let pdf_path = cursor_path.stringByAppendingPathComponent(ns_string!("cursor.pdf"));
    let Some(image) = NSImage::initByReferencingFile(NSImage::alloc(), &pdf_path) else {
        return default_cursor();
    };

    let info_path = cursor_path.stringByAppendingPathComponent(ns_string!("info.plist"));
    // SAFETY: `+[NSDictionary dictionaryWithContentsOfFile:]` returns nil if the file is absent
    // or unreadable; keys are looked up and downcast safely via `NSNumber`.
    let info: Option<Retained<NSDictionary<NSString, NSObject>>> = unsafe {
        msg_send![
            <NSDictionary<NSString, NSObject>>::class(),
            dictionaryWithContentsOfFile: &*info_path,
        ]
    };
    let size = image.size();
    let (mut x, mut y) = (size.width / 2.0, size.height / 2.0);
    if let Some(info) = info {
        if let Some(n) =
            info.objectForKey(ns_string!("hotx")).and_then(|v| v.downcast::<NSNumber>().ok())
        {
            x = n.as_cgfloat();
        }
        if let Some(n) =
            info.objectForKey(ns_string!("hoty")).and_then(|v| v.downcast::<NSNumber>().ok())
        {
            y = n.as_cgfloat();
        }
    }
    NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &image, NSPoint::new(x, y))
}

fn cached_hiservices_move() -> Retained<NSCursor> {
    thread_local! {
        static MOVE: OnceCell<Retained<NSCursor>> = const { OnceCell::new() };
    }
    MOVE.with(|cell| cell.get_or_init(|| load_hiservices_cursor(ns_string!("move"))).clone())
}

fn cached_hiservices_cell() -> Retained<NSCursor> {
    thread_local! {
        static CELL: OnceCell<Retained<NSCursor>> = const { OnceCell::new() };
    }
    CELL.with(|cell| cell.get_or_init(|| load_hiservices_cursor(ns_string!("cell"))).clone())
}

#[allow(deprecated)] // Legacy resize*Cursor methods remain the pre-macOS 15 AppKit fallback.
pub(crate) fn cursor_from_icon(icon: CursorIcon, _mtm: MainThreadMarker) -> Retained<NSCursor> {
    use NSCursorFrameResizePosition as Pos;
    let meta = NSCursor::class().metaclass();
    match icon {
        CursorIcon::Default => default_cursor(),
        CursorIcon::Pointer => NSCursor::pointingHandCursor(),
        CursorIcon::Grab => NSCursor::openHandCursor(),
        CursorIcon::Grabbing => NSCursor::closedHandCursor(),
        CursorIcon::Text => NSCursor::IBeamCursor(),
        CursorIcon::VerticalText => NSCursor::IBeamCursorForVerticalLayout(),
        CursorIcon::Copy => NSCursor::dragCopyCursor(),
        CursorIcon::Alias => NSCursor::dragLinkCursor(),
        CursorIcon::NotAllowed | CursorIcon::NoDrop => NSCursor::operationNotAllowedCursor(),
        CursorIcon::ContextMenu => NSCursor::contextualMenuCursor(),
        CursorIcon::Crosshair => NSCursor::crosshairCursor(),
        CursorIcon::EResize => NSCursor::resizeRightCursor(),
        CursorIcon::NResize => NSCursor::resizeUpCursor(),
        CursorIcon::WResize => NSCursor::resizeLeftCursor(),
        CursorIcon::SResize => NSCursor::resizeDownCursor(),
        CursorIcon::ColResize if meta.responds_to(sel!(columnResizeCursor)) => {
            NSCursor::columnResizeCursor()
        }
        CursorIcon::ColResize => NSCursor::resizeLeftRightCursor(),
        CursorIcon::RowResize if meta.responds_to(sel!(rowResizeCursor)) => {
            NSCursor::rowResizeCursor()
        }
        CursorIcon::RowResize => NSCursor::resizeUpDownCursor(),
        CursorIcon::EwResize => {
            frame_resize_cursor(Pos::Left).unwrap_or_else(NSCursor::resizeLeftRightCursor)
        }
        CursorIcon::NsResize => {
            frame_resize_cursor(Pos::Top).unwrap_or_else(NSCursor::resizeUpDownCursor)
        }
        CursorIcon::NwseResize => frame_resize_cursor(Pos::TopLeft)
            .unwrap_or_else(|| try_cursor_from_selector(sel!(_windowResizeNorthWestSouthEastCursor))),
        CursorIcon::NeswResize => frame_resize_cursor(Pos::TopRight)
            .unwrap_or_else(|| try_cursor_from_selector(sel!(_windowResizeNorthEastSouthWestCursor))),
        CursorIcon::NeResize => try_cursor_from_selector(sel!(_windowResizeNorthEastCursor)),
        CursorIcon::NwResize => try_cursor_from_selector(sel!(_windowResizeNorthWestCursor)),
        CursorIcon::SeResize => try_cursor_from_selector(sel!(_windowResizeSouthEastCursor)),
        CursorIcon::SwResize => try_cursor_from_selector(sel!(_windowResizeSouthWestCursor)),
        CursorIcon::Help => try_cursor_from_selector(sel!(_helpCursor)),
        CursorIcon::ZoomIn if meta.responds_to(sel!(zoomInCursor)) => NSCursor::zoomInCursor(),
        CursorIcon::ZoomIn => try_cursor_from_selector(sel!(_zoomInCursor)),
        CursorIcon::ZoomOut if meta.responds_to(sel!(zoomOutCursor)) => NSCursor::zoomOutCursor(),
        CursorIcon::ZoomOut => try_cursor_from_selector(sel!(_zoomOutCursor)),
        CursorIcon::Wait | CursorIcon::Progress => {
            try_cursor_from_selector(sel!(busyButClickableCursor))
        }
        CursorIcon::Move | CursorIcon::AllScroll => cached_hiservices_move(),
        CursorIcon::Cell => cached_hiservices_cell(),
    }
}

impl RuneWindowDelegate {
    pub(crate) fn set_cursor(&self, cursor: Cursor) {
        let mtm = MainThreadMarker::from(self);
        let view = self.view();
        let ns_cursor = match cursor {
            Cursor::Icon(icon) => cursor_from_icon(icon, mtm),
            Cursor::Custom(custom) => cursor_from_custom(custom.source()),
        };
        if view.cursor_icon() == ns_cursor {
            return;
        }
        view.set_cursor_icon(ns_cursor);
        self.effective_window().invalidateCursorRectsForView(&view);
    }

    pub(crate) fn set_cursor_visible(&self, visible: bool) {
        let view = self.view();
        if view.set_cursor_visible(visible) {
            self.effective_window().invalidateCursorRectsForView(&view);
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
        let status = CGAssociateMouseAndMouseCursorPosition(associate);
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
        let s1 = CGWarpMouseCursorPosition(pt);
        if s1 != CGError::Success {
            return Err(ExternalError::Os(OsError::new(format!("CGError({s1:?})"))));
        }
        let s2 = CGAssociateMouseAndMouseCursorPosition(true);
        if s2 != CGError::Success {
            return Err(ExternalError::Os(OsError::new(format!("CGError({s2:?})"))));
        }
        Ok(())
    }

    pub(crate) fn drag_window(&self) -> Result<(), ExternalError> {
        let mtm = MainThreadMarker::from(self);
        let event =
            NSApplication::sharedApplication(mtm).currentEvent().ok_or(ExternalError::Ignored)?;
        self.geometry_window().performWindowDragWithEvent(&event);
        Ok(())
    }

    pub(crate) fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> {
        self.geometry_window().setIgnoresMouseEvents(!hittest);
        Ok(())
    }
}