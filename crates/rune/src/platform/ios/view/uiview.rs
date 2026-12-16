//! `RuneView` Objective-C class registration, touch routing, and `dealloc` teardown.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

#[cfg(feature = "desktop-shell")]
use rune_objc::from_objc_bool;
use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, Class, Retained, Sel, lookup_class, msg_send,
    msg_send_super, objc_bool, sel,
};

#[cfg(feature = "accessibility")]
use crate::platform::ios::accessibility;
use crate::platform::ios::edit_actions;
use crate::platform::ios::host::objc::{add_class_method, add_method, responds_to, rune_subclass};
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

pub(super) fn rune_view_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneView", c"UIView", |builder| {
        // SAFETY: all ivar/method encodings and signatures match UIKit's `UIView` / `UIResponder`
        // Objective-C ABI contracts.
        unsafe {
            builder.add_ivar::<*mut c_void>(STATE_IVAR, c"^v");
            add_class_method!(builder, sel!(layerClass), c"#@:", layer_class => extern "C-unwind" fn(*const Class, Sel) -> *const Class);
            add_method!(builder, sel!(layoutSubviews), c"v@:", display::layout_subviews => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(didMoveToWindow), c"v@:", display::did_move_to_window => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(safeAreaInsetsDidChange), c"v@:", display::safe_area_insets_did_change => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(traitCollectionDidChange:), c"v@:@", display::trait_collection_did_change => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(tintColorDidChange), c"v@:", tint::tint_color_did_change => extern "C-unwind" fn(*mut AnyObject, Sel));
            add_method!(builder, sel!(touchesBegan:withEvent:), c"v@:@@", touches_began => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(builder, sel!(touchesMoved:withEvent:), c"v@:@@", touches_moved => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(builder, sel!(touchesEnded:withEvent:), c"v@:@@", touches_ended => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(builder, sel!(touchesCancelled:withEvent:), c"v@:@@", touches_cancelled => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            presses::register_methods(builder);
            edit_actions::register_methods(builder);
            #[cfg(feature = "desktop-shell")]
            {
                // TODO(rune-objc): restore `crate::native_menu::ios::register_view_methods(builder)`
                // once `native_menu::ios` migrates from `objc2::runtime::ClassBuilder` to `rune_objc::ClassBuilder`.
                add_method!(builder, sel!(validateCommand:), c"v@:@", view_validate_command => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
                add_method!(builder, sel!(runeMenuCommand:), c"v@:@", view_perform_menu_command => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            }
            undo::register_motion_methods(builder);
            #[cfg(feature = "accessibility")]
            accessibility::register_view_methods(builder);
            add_method!(builder, sel!(handleOpenURL:), c"B@:@", handle_open_url => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(dealloc), c"v@:", dealloc_view => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

#[cfg(feature = "desktop-shell")]
extern "C-unwind" fn view_validate_command(this: *mut AnyObject, _cmd: Sel, command: *mut AnyObject) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() || command.is_null() {
            return;
        }
        // SAFETY: `this` is a live `RuneView` on the main thread; check superclass support first.
        unsafe {
            if let Some(superclass) = lookup_class(c"UIView") {
                let has_super: BOOL =
                    msg_send![superclass, instancesRespondToSelector: sel!(validateCommand:)];
                if from_objc_bool(has_super) {
                    let _: () = msg_send_super![this, superclass, validateCommand: command];
                }
            }
            // TODO(rune-objc): drop `.cast()` once `native_menu::ios` migrates to `rune_objc`.
            let _handled = crate::native_menu::ios::handle_validate_command(command.cast());
        }
    }))
    .is_err()
    {
        eprintln!("rune: iOS menu validateCommand callback panicked");
    }
}

#[cfg(feature = "desktop-shell")]
extern "C-unwind" fn view_perform_menu_command(
    _this: *mut AnyObject,
    _cmd: Sel,
    sender: *mut AnyObject,
) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // TODO(rune-objc): drop `.cast()` once `native_menu::ios` migrates to `rune_objc`.
        // SAFETY: UIKit delivers `runeMenuCommand:` on the main thread with a live `UICommand *`.
        unsafe { crate::native_menu::ios::handle_perform_command(sender.cast()) };
    }))
    .is_err()
    {
        eprintln!("rune: iOS menu command callback panicked");
    }
}

extern "C-unwind" fn layer_class(_cls: *const Class, _cmd: Sel) -> *const Class {
    lookup_class(c"CAMetalLayer").map_or(ptr::null(), ptr::from_ref)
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
    // SAFETY: `NSSet.allObjects` returns an autoreleased `NSArray<UITouch *>` on the main thread.
    let all_raw: *mut AnyObject = unsafe { msg_send![touches, allObjects] };
    // SAFETY: retains the returned `NSArray` if non-null.
    let Some(all) = (unsafe { Retained::retain_raw(all_raw) }) else {
        return;
    };
    let count: usize = unsafe { msg_send![&*all, count] };
    let view_ptr = view.as_ptr();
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
            // SAFETY: `touch_obj` is a live non-null `UITouch *` on the main thread.
            let has_roll = unsafe { responds_to(touch_obj, sel!(rollAngle)) };
            let roll = has_roll.then(|| {
                // SAFETY: selector verified above on live `UITouch *`.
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

extern "C-unwind" fn touches_began(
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

extern "C-unwind" fn touches_moved(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesMoved:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C-unwind" fn touches_ended(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesEnded:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C-unwind" fn touches_cancelled(
    this: *mut AnyObject,
    _cmd: Sel,
    touches: *mut AnyObject,
    _event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `touchesCancelled:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_touches(this, touches) };
}

extern "C-unwind" fn handle_open_url(
    _this: *mut AnyObject,
    _cmd: Sel,
    url: *mut AnyObject,
) -> BOOL {
    // SAFETY: caller passes an `NSURL *` or `NSString *` on the main thread.
    objc_bool(unsafe { links::handle_nsurl_or_nsstring(url) })
}

extern "C-unwind" fn dealloc_view(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: `dealloc` runs once on the main thread before superclass teardown.
    unsafe {
        let cell = cell_ptr(&*this);
        if !cell.is_null() {
            // Mark deallocating and close the wake gate FIRST so callbacks during teardown
            // never resurrect `this` via `Retained::retain_raw` or re-enter through `WakeSlot`.
            (*cell).slot.mark_deallocating();
            step::step_view_dealloc(&*this, &*cell);
            set_cell_ptr(&*this, ptr::null_mut());
            let _ = Box::from_raw(cell);
        }
        if let Some(superclass) = lookup_class(c"UIView") {
            let _: () = msg_send_super![this, superclass, dealloc];
        }
    }
}
