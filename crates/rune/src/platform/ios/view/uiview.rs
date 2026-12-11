//! `RuneView` Objective-C class registration, touch routing, and `dealloc` teardown.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint};

#[cfg(feature = "accessibility")]
use crate::platform::ios::accessibility;
use crate::platform::ios::edit_actions;
use crate::platform::ios::host::objc::rune_subclass;
use crate::platform::ios::links;
use crate::platform::ios::machine::Event;
use crate::platform::ios::presses;
use crate::platform::ios::text::undo;
use crate::platform::ios::touch;

use super::{
    STATE_IVAR, cell_ptr, retain_live_view, selection, set_cell_ptr, step, step_view_retained, tint,
};

mod display;
pub(super) use display::{read_edr_headroom, sync_metal_layer_metrics};

pub(super) fn rune_view_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneView", c"UIView", |builder| {
        builder.add_ivar::<*mut c_void>(STATE_IVAR);
        // SAFETY: all method encodings and signatures match UIKit's `UIView` / `UIResponder`
        // Objective-C ABI contracts.
        unsafe {
            builder.add_class_method(
                sel!(layerClass),
                layer_class as extern "C" fn(*const AnyClass, Sel) -> *const AnyClass,
            );
            builder.add_method(
                sel!(layoutSubviews),
                display::layout_subviews as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(didMoveToWindow),
                display::did_move_to_window as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(safeAreaInsetsDidChange),
                display::safe_area_insets_did_change as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(traitCollectionDidChange:),
                display::trait_collection_did_change as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method(
                sel!(tintColorDidChange),
                tint::tint_color_did_change as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(touchesBegan:withEvent:),
                touches_began as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(touchesMoved:withEvent:),
                touches_moved as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(touchesEnded:withEvent:),
                touches_ended as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(touchesCancelled:withEvent:),
                touches_cancelled
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            presses::register_methods(builder);
            edit_actions::register_methods(builder);
            crate::native_menu::ios::register_view_methods(builder);
            undo::register_motion_methods(builder);
            #[cfg(feature = "accessibility")]
            accessibility::register_view_methods(builder);
            builder.add_method(
                sel!(handleOpenURL:),
                handle_open_url as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool,
            );
            builder.add_method(sel!(dealloc), dealloc_view as extern "C" fn(*mut AnyObject, Sel));
        }
    })
}

extern "C" fn layer_class(_cls: *const AnyClass, _cmd: Sel) -> *const AnyClass {
    AnyClass::get(c"CAMetalLayer").map_or(ptr::null(), ptr::from_ref)
}

unsafe fn forward_touches(this: *mut AnyObject, touches: *mut AnyObject) {
    if this.is_null() || touches.is_null() {
        return;
    }
    // Retain `this` across the entire multi-touch batch so a handler on touch 0 dropping the last
    // external owner cannot free `this` before touch 1 queries `locationInView:`.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return;
    };
    // SAFETY: `NSSet.allObjects` returns an `NSArray<UITouch *>` on the main thread.
    let all: Option<Retained<AnyObject>> = unsafe { msg_send![touches, allObjects] };
    let Some(all) = all else {
        return;
    };
    let count: usize = unsafe { msg_send![&*all, count] };
    let view_ptr = Retained::as_ptr(&view).cast_mut();
    for idx in 0..count {
        let touch_obj: *mut AnyObject = unsafe { msg_send![&*all, objectAtIndex: idx] };
        if touch_obj.is_null() {
            continue;
        }
        let point: CGPoint = unsafe { msg_send![touch_obj, locationInView: view_ptr] };
        let raw_phase: isize = unsafe { msg_send![touch_obj, phase] };
        let timestamp: f64 = unsafe { msg_send![touch_obj, timestamp] };
        let raw_type: isize = unsafe { msg_send![touch_obj, type] };
        let force: CGFloat = unsafe { msg_send![touch_obj, force] };
        let max_force: CGFloat = unsafe { msg_send![touch_obj, maximumPossibleForce] };
        let major_radius: CGFloat = unsafe { msg_send![touch_obj, majorRadius] };
        let (altitude_rad, azimuth_rad, roll_rad) = if raw_type == touch::UI_TOUCH_TYPE_PENCIL {
            let alt: CGFloat = unsafe { msg_send![touch_obj, altitudeAngle] };
            let az: CGFloat = unsafe { msg_send![touch_obj, azimuthAngleInView: view_ptr] };
            let has_roll: bool = unsafe { msg_send![touch_obj, respondsToSelector: sel!(rollAngle)] };
            let roll = has_roll.then(|| {
                let r: CGFloat = unsafe { msg_send![touch_obj, rollAngle] };
                r
            });
            (Some(alt), Some(az), roll)
        } else {
            (None, None, None)
        };
        let telemetry = touch::RawUiTouchTelemetry {
            raw_type,
            force,
            max_force,
            altitude_rad,
            azimuth_rad,
            roll_rad,
            major_radius,
        };
        let id = touch::touch_id_from_ptr(touch_obj.addr());
        let x = point.x as f32;
        let y = point.y as f32;
        let consumed = unsafe { selection::route_touch(&view, id, raw_phase, x, y, timestamp) };
        if !consumed {
            unsafe {
                step_view_retained(
                    &view,
                    Event::Touch {
                        id,
                        raw_phase,
                        x,
                        y,
                        time_secs: timestamp,
                        telemetry,
                    },
                );
            }
        }
    }
}

unsafe fn text_responder_is_first(view: &AnyObject) -> bool {
    let cell = unsafe { cell_ptr(view) };
    if cell.is_null() {
        return false;
    }
    unsafe { (*cell).text_host.try_borrow().is_ok_and(|h| h.is_first_responder()) }
}

extern "C" fn touches_began(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesBegan:withEvent:` on the main thread with a live `NSSet`.
    unsafe {
        if !this.is_null() && !text_responder_is_first(&*this) {
            presses::ensure_first_responder(this);
        }
        forward_touches(this, touches);
    }
}

extern "C" fn touches_moved(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesMoved:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C" fn touches_ended(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesEnded:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C" fn touches_cancelled(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesCancelled:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C" fn handle_open_url(_this: *mut AnyObject, _cmd: Sel, url: *mut AnyObject) -> Bool {
    // SAFETY: caller passes an `NSURL *` or `NSString *` on the main thread.
    Bool::new(unsafe { links::handle_nsurl_or_nsstring(url) })
}

extern "C" fn dealloc_view(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: `dealloc` runs once on the main thread before superclass teardown.
    unsafe {
        let cell = cell_ptr(&*this);
        if !cell.is_null() {
            // Mark deallocating and close the wake gate FIRST so callbacks during teardown
            // never resurrect `this` via `Retained::retain` or re-enter through `WakeSlot`.
            (*cell).slot.mark_deallocating();
            step::step_view_dealloc(&*this, &*cell);
            set_cell_ptr(&*this, ptr::null_mut());
            let _ = Box::from_raw(cell);
        }
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), dealloc];
        }
    }
}
