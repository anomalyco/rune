//! `RuneView` Objective-C class registration, touch routing, and `dealloc` teardown.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, CGRect, Class, Retained, Sel, from_objc_bool, lookup_class,
    msg_send, msg_send_super, objc_bool, sel,
};

#[cfg(feature = "accessibility")]
use crate::platform::ios::accessibility;
use crate::platform::ios::edit_actions;
use crate::platform::ios::host::objc::{add_class_method, add_method, responds_to, rune_subclass};
use crate::platform::ios::keyboard;
use crate::platform::ios::links;
use crate::platform::ios::machine::Event;
use crate::platform::ios::presses;
use crate::platform::ios::text::undo;
use crate::platform::ios::touch;

use super::{
    STATE_IVAR, ViewCell, cell_ptr, retain_live_view, selection, set_cell_ptr, step,
    step_view_retained, tint,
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
            add_method!(builder, sel!(inputView), c"@@:", input_view => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
            presses::register_methods(builder);
            edit_actions::register_methods(builder);
            #[cfg(feature = "desktop-shell")]
            crate::native_menu::ios::register_view_methods(builder);
            undo::register_motion_methods(builder);
            #[cfg(feature = "accessibility")]
            accessibility::register_view_methods(builder);
            add_method!(builder, sel!(handleOpenURL:), c"B@:@", handle_open_url => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(dealloc), c"v@:", dealloc_view => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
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
        let allow_caret_tap = raw_type != touch::UI_TOUCH_TYPE_INDIRECT_POINTER;
        let consumed = unsafe {
            selection::route_touch(&view, id, raw_phase, x, y, timestamp, allow_caret_tap)
        };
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

/// Releases the cached zero-sized empty `UIView` returned from `-inputView` during teardown.
pub(super) fn clear_empty_input_view(cell: &ViewCell) {
    let stale = cell
        .empty_input_view
        .try_borrow_mut()
        .ok()
        .and_then(|mut slot| slot.take());
    drop(stale);
}

unsafe fn super_input_view(this: *mut AnyObject) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneView` subclassing `UIView` on UIKit's main thread.
    unsafe {
        if let Some(superclass) = lookup_class(c"UIView") {
            msg_send_super![this, superclass, inputView]
        } else {
            ptr::null_mut()
        }
    }
}

unsafe fn alloc_empty_input_view() -> Option<Retained<AnyObject>> {
    let cls = lookup_class(c"UIView")?;
    let frame = CGRect::default();
    // SAFETY: `UIView.alloc.initWithFrame:` runs on UIKit's main thread and returns a +1 owned
    // zero-sized `UIView *` (or nil).
    unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let raw: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
        Retained::from_retained(raw)
    }
}

extern "C-unwind" fn input_view(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `isFirstResponder` is a standard read-only main-thread `UIResponder` query on a
        // live `RuneView`.
        let is_first_raw: BOOL = unsafe { msg_send![this, isFirstResponder] };
        let is_first = from_objc_bool(is_first_raw);
        // SAFETY: `this` is a non-null `RuneView` on UIKit's main thread.
        let cell = unsafe { cell_ptr(&*this) };
        let is_alive = !cell.is_null() && {
            // SAFETY: `cell` is non-null and stays live while `this` is alive on the main thread.
            unsafe { (*cell).slot.is_alive() }
        };
        if !keyboard::should_use_empty_input_view(is_first, is_alive) {
            // SAFETY: `this` is a live `RuneView` subclassing `UIView` on UIKit's main thread.
            return unsafe { super_input_view(this) };
        }
        // SAFETY: `cell` is non-null and stays live while `this` is alive on the main thread.
        if let Ok(guard) = unsafe { (*cell).empty_input_view.try_borrow() }
            && let Some(cached) = guard.as_ref()
        {
            return Retained::autorelease(Retained::clone(cached));
        }
        // Allocate outside any `RefCell` borrow so reentrant UIKit calls cannot double-borrow.
        // SAFETY: main-thread `UIView` allocation with no `RefCell` borrows held.
        let Some(fresh) = (unsafe { alloc_empty_input_view() }) else {
            // SAFETY: `this` is a live `RuneView` subclassing `UIView` on UIKit's main thread.
            return unsafe { super_input_view(this) };
        };
        // SAFETY: `cell` stays live while `this` is alive on the main thread.
        if let Ok(mut guard) = unsafe { (*cell).empty_input_view.try_borrow_mut() } {
            let stored = guard.get_or_insert_with(|| Retained::clone(&fresh));
            return Retained::autorelease(Retained::clone(stored));
        }
        Retained::autorelease(fresh)
    }))
    .unwrap_or(ptr::null_mut())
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
