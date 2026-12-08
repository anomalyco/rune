//! `RuneView` Objective-C class registration, `CAMetalLayer` / `UIView` geometry & trait readers,
//! touch routing, and `dealloc` teardown hook.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use objc2::encode::{Encode, Encoding};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};

#[cfg(feature = "accessibility")]
use crate::platform::ios::accessibility;
use crate::platform::ios::edit_actions;
use crate::platform::ios::host::objc::rune_subclass;
use crate::platform::ios::insets;
use crate::platform::ios::links;
use crate::platform::ios::machine::{Event, Surface};
use crate::platform::ios::presses;
use crate::platform::ios::text::undo;
use crate::platform::ios::touch;

use super::{
    STATE_IVAR, cell_ptr, lifecycle, retain_live_view, scale, selection, set_cell_ptr, step,
    step_view_retained, tint,
};

/// ABI-compatible layout for UIKit's `UIEdgeInsets`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct UiEdgeInsets {
    top: CGFloat,
    left: CGFloat,
    bottom: CGFloat,
    right: CGFloat,
}

// SAFETY: matches UIKit's `UIEdgeInsets` struct encoding (`{UIEdgeInsets=dddd}` on 64-bit,
// `{UIEdgeInsets=ffff}` on 32-bit).
unsafe impl Encode for UiEdgeInsets {
    const ENCODING: Encoding = Encoding::Struct(
        "UIEdgeInsets",
        &[CGFloat::ENCODING, CGFloat::ENCODING, CGFloat::ENCODING, CGFloat::ENCODING],
    );
}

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
                layout_subviews as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(didMoveToWindow),
                did_move_to_window as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(safeAreaInsetsDidChange),
                safe_area_insets_did_change as extern "C" fn(*mut AnyObject, Sel),
            );
            builder.add_method(
                sel!(traitCollectionDidChange:),
                trait_collection_did_change as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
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
    AnyClass::get(c"CAMetalLayer").map_or(ptr::null(), |c| c as *const AnyClass)
}

unsafe fn read_trait_display_scale(traits: *mut AnyObject) -> Option<f32> {
    if traits.is_null() {
        return None;
    }
    // SAFETY: caller passes a non-null `UITraitCollection *` on UIKit's main thread;
    // `displayScale` is a standard `CGFloat` property on iOS 8+ (`0.0` when unspecified).
    let raw: CGFloat = unsafe { msg_send![traits, displayScale] };
    Some(raw as f32)
}

unsafe fn read_display_scale_inputs(view: &AnyObject) -> scale::DisplayScaleInputs {
    // SAFETY: `UIView.window` is a standard main-thread property returning `UIWindow *`.
    let window: *mut AnyObject = unsafe { msg_send![view, window] };
    let mut window_scene_screen = None;
    let mut window_screen = None;
    if !window.is_null() {
        // SAFETY: `window` is a non-null `UIWindow *` on the main thread; query `windowScene`
        // (iOS 13+) first so scene-based apps avoid legacy `UIScreen.mainScreen`.
        let has_scene: bool = unsafe { msg_send![window, respondsToSelector: sel!(windowScene)] };
        if has_scene {
            // SAFETY: `window` responded `YES` to `windowScene` on the main thread.
            let scene: *mut AnyObject = unsafe { msg_send![window, windowScene] };
            if !scene.is_null() {
                // SAFETY: `scene` is a non-null `UIWindowScene *` on the main thread.
                let has_screen: bool =
                    unsafe { msg_send![scene, respondsToSelector: sel!(screen)] };
                if has_screen {
                    // SAFETY: `scene` responded `YES` to `screen` on the main thread.
                    let screen: *mut AnyObject = unsafe { msg_send![scene, screen] };
                    if !screen.is_null() {
                        // SAFETY: `screen` is a non-null `UIScreen *` on the main thread.
                        let raw: CGFloat = unsafe { msg_send![screen, scale] };
                        window_scene_screen = Some(raw as f32);
                    }
                }
            }
        }
        // Only fall back to `UIWindow.screen` when `windowScene.screen.scale` is absent or invalid.
        if !window_scene_screen.is_some_and(|s| s.is_finite() && s > 0.0) {
            // SAFETY: `UIWindow.screen` is a standard main-thread property returning `UIScreen *`.
            let screen: *mut AnyObject = unsafe { msg_send![window, screen] };
            if !screen.is_null() {
                // SAFETY: `screen` is a non-null `UIScreen *` on the main thread.
                let raw: CGFloat = unsafe { msg_send![screen, scale] };
                window_screen = Some(raw as f32);
            }
        }
    }
    // SAFETY: `UIView.traitCollection` is a standard main-thread property on iOS 8+.
    let traits: *mut AnyObject = unsafe { msg_send![view, traitCollection] };
    // SAFETY: `traits` is either null or a live `UITraitCollection *` on the main thread.
    let trait_display = unsafe { read_trait_display_scale(traits) };
    // SAFETY: `UIView.contentScaleFactor` is a standard main-thread `CGFloat` property.
    let raw_content: CGFloat = unsafe { msg_send![view, contentScaleFactor] };
    scale::DisplayScaleInputs {
        window_scene_screen,
        window_screen,
        trait_display,
        current_content: Some(raw_content as f32),
    }
}

/// Reads the hosting `UIScreen`'s Extended Dynamic Range headroom (`currentEDRHeadroom` and
/// `potentialEDRHeadroom`, available on iOS 16+), returning [`crate::EdrHeadroom::SDR`] when
/// the view has no screen yet or runs on an older OS without those selectors.
pub(super) unsafe fn read_edr_headroom(view: &AnyObject) -> crate::EdrHeadroom {
    // SAFETY: `UIView.window` is a standard main-thread property returning `UIWindow *`.
    let window: *mut AnyObject = unsafe { msg_send![view, window] };
    if window.is_null() {
        return crate::EdrHeadroom::SDR;
    }
    let mut screen: *mut AnyObject = std::ptr::null_mut();
    // SAFETY: `window` is a live `UIWindow *` on the main thread; prefer `windowScene.screen`
    // (iOS 13+) over deprecated `UIScreen.mainScreen`.
    let has_scene: bool = unsafe { msg_send![window, respondsToSelector: sel!(windowScene)] };
    if has_scene {
        // SAFETY: `window` responded `YES` to `windowScene` on the main thread.
        let scene: *mut AnyObject = unsafe { msg_send![window, windowScene] };
        if !scene.is_null() {
            // SAFETY: `scene` is a live `UIWindowScene *` on the main thread.
            let has_screen: bool = unsafe { msg_send![scene, respondsToSelector: sel!(screen)] };
            if has_screen {
                // SAFETY: `scene` responded `YES` to `screen` on the main thread.
                screen = unsafe { msg_send![scene, screen] };
            }
        }
    }
    if screen.is_null() {
        // SAFETY: `UIWindow.screen` is a standard main-thread property returning `UIScreen *`.
        screen = unsafe { msg_send![window, screen] };
    }
    if screen.is_null() {
        return crate::EdrHeadroom::SDR;
    }
    // SAFETY: `screen` is a live `UIScreen *` on the main thread; `currentEDRHeadroom` is iOS 16+.
    let has_current: bool = unsafe { msg_send![screen, respondsToSelector: sel!(currentEDRHeadroom)] };
    if !has_current {
        return crate::EdrHeadroom::SDR;
    }
    // SAFETY: `screen` responded `YES` to `currentEDRHeadroom` on the main thread.
    let current: CGFloat = unsafe { msg_send![screen, currentEDRHeadroom] };
    // SAFETY: `screen` is a live `UIScreen *` on the main thread; `potentialEDRHeadroom` is iOS 16+.
    let has_potential: bool = unsafe { msg_send![screen, respondsToSelector: sel!(potentialEDRHeadroom)] };
    let potential = has_potential.then(|| {
        // SAFETY: `screen` responded `YES` to `potentialEDRHeadroom` on the main thread.
        let v: CGFloat = unsafe { msg_send![screen, potentialEDRHeadroom] };
        v
    });
    crate::EdrHeadroom::from_raw_apple(current, potential, None)
}

/// Resolves the authoritative backing scale factor for `view` and updates both
/// `UIView.contentScaleFactor` and `CAMetalLayer.contentsScale` when they differ.
///
/// UIKit leaves `contentScaleFactor` at `1.0` for `CAMetalLayer`-backed views that do not override
/// `-drawRect:`; syncing before reading geometry ensures `WindowAttached` and `LayoutChanged`
/// report native Retina scale (`@2x`/`@3x`) and track cross-display window moves.
///
/// Returns `(resolved_scale, changed)` where `changed` is `true` if either `contentScaleFactor`
/// or `layer.contentsScale` was written.
unsafe fn sync_view_display_scale(view: &AnyObject) -> (f32, bool) {
    // SAFETY: caller passes a live `RuneView` on UIKit's main thread.
    let inputs = unsafe { read_display_scale_inputs(view) };
    let resolved = scale::resolve_display_scale(inputs);
    let mut changed = false;
    let current_content = inputs.current_content.unwrap_or(0.0);
    if scale::scale_differs(current_content, resolved) {
        // SAFETY: `setContentScaleFactor:` is a standard main-thread `UIView` setter.
        unsafe {
            let _: () = msg_send![view, setContentScaleFactor: resolved as CGFloat];
        }
        changed = true;
    }
    // SAFETY: `RuneView.layer` is guaranteed to be a `CAMetalLayer` via `+layerClass`.
    let layer: *mut AnyObject = unsafe { msg_send![view, layer] };
    if !layer.is_null() {
        // SAFETY: `contentsScale` is a standard main-thread `CALayer` `CGFloat` property.
        let current_layer: CGFloat = unsafe { msg_send![layer, contentsScale] };
        if scale::scale_differs(current_layer as f32, resolved) {
            // SAFETY: `setContentsScale:` is a standard main-thread `CALayer` `CGFloat` setter.
            unsafe {
                let _: () = msg_send![layer, setContentsScale: resolved as CGFloat];
            }
            changed = true;
        }
    }
    (resolved, changed)
}

unsafe fn read_view_bounds(view: &AnyObject) -> (f32, f32) {
    // SAFETY: `bounds` is a standard main-thread `UIView` property.
    let bounds: CGRect = unsafe { msg_send![view, bounds] };
    (bounds.size.width as f32, bounds.size.height as f32)
}

unsafe fn read_view_geometry(view: &AnyObject) -> ((f32, f32), f32) {
    // SAFETY: caller passes a live `RuneView` on UIKit's main thread.
    let (resolved, _) = unsafe { sync_view_display_scale(view) };
    // SAFETY: caller passes a live `RuneView` on UIKit's main thread.
    let viewport = unsafe { read_view_bounds(view) };
    (viewport, resolved)
}

unsafe fn attached_surface_scale(view: &AnyObject) -> Option<f32> {
    // SAFETY: caller passes a live `RuneView` on UIKit's main thread.
    let cell = unsafe { cell_ptr(view) };
    if cell.is_null() {
        return None;
    }
    // SAFETY: `cell` stays alive while `view` is strongly retained on the main thread.
    let guard = unsafe { (*cell).inner.try_borrow().ok()? };
    match guard.as_ref()?.state.surface {
        Surface::Attached { scale, .. } => Some(scale),
        Surface::Detached => None,
    }
}

unsafe fn read_view_safe_area(view: &AnyObject) -> [f32; 4] {
    // SAFETY: `safeAreaInsets` is a standard `UIView` property on iOS 11+.
    let raw: UiEdgeInsets = unsafe { msg_send![view, safeAreaInsets] };
    insets::ui_edge_insets_to_safe_area(
        raw.top as f32,
        raw.left as f32,
        raw.bottom as f32,
        raw.right as f32,
    )
}

unsafe fn read_view_dark(view: &AnyObject) -> Option<bool> {
    // SAFETY: `traitCollection.userInterfaceStyle` is standard on iOS 13+.
    let traits: *mut AnyObject = unsafe { msg_send![view, traitCollection] };
    if traits.is_null() {
        return None;
    }
    let style: isize = unsafe { msg_send![traits, userInterfaceStyle] };
    insets::user_interface_style_to_dark(style)
}

pub(super) unsafe fn sync_metal_layer_metrics(view: &AnyObject, viewport: (f32, f32), scale: f32) {
    // SAFETY: `RuneView.layer` is guaranteed to be a `CAMetalLayer` via `+layerClass`.
    let layer: *mut AnyObject = unsafe { msg_send![view, layer] };
    if layer.is_null() {
        return;
    }
    let scale = insets::sanitize_scale(scale);
    let (px_w, px_h) = insets::drawable_size_px(viewport, scale);
    let drawable_size = CGSize {
        width: CGFloat::from(px_w),
        height: CGFloat::from(px_h),
    };
    // SAFETY: `contentsScale` and `drawableSize` are standard `CAMetalLayer` properties.
    unsafe {
        let _: () = msg_send![layer, setContentsScale: scale as CGFloat];
        let _: () = msg_send![layer, setDrawableSize: drawable_size];
    }
}

extern "C" fn layout_subviews(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // Retain `this` across `super`, geometry/safe-area reads, and both dispatches so dropping
    // the last external owner during `LayoutChanged` cannot free `this` before `SafeAreaChanged`.
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), layoutSubviews];
        }
        let Some(view) = keep_alive else {
            return;
        };
        let (viewport, scale) = read_view_geometry(&*view);
        let cell = cell_ptr(&*view);
        if !cell.is_null()
            && let Ok(guard) = (*cell).inner.try_borrow()
            && let Some(inner) = guard.as_ref()
        {
            inner.scroll_top.sync_width(viewport.0);
        }
        step_view_retained(&view, Event::LayoutChanged { viewport, scale });
        let safe_area = read_view_safe_area(&*view);
        step_view_retained(&view, Event::SafeAreaChanged(safe_area));
    }
}

extern "C" fn did_move_to_window(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), didMoveToWindow];
        }
        let Some(view) = keep_alive else {
            return;
        };
        let window: *mut AnyObject = msg_send![&*view, window];
        if window.is_null() {
            step_view_retained(&view, Event::WindowDetached);
        } else {
            lifecycle::sync_system_preferences(&view);
            // Sync `contentScaleFactor` and `CAMetalLayer.contentsScale` from the window/screen
            // scale before reading bounds so `WindowAttached` reports true Retina scale.
            let (viewport, scale) = read_view_geometry(&*view);
            let safe_area = read_view_safe_area(&*view);
            let dark = read_view_dark(&*view).unwrap_or(true);
            step_view_retained(
                &view,
                Event::WindowAttached {
                    viewport,
                    scale,
                    dark,
                    safe_area,
                },
            );
            if !text_responder_is_first(&*view) {
                presses::ensure_first_responder(Retained::as_ptr(&view) as *mut AnyObject);
            }
        }
    }
}

extern "C" fn safe_area_insets_did_change(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), safeAreaInsetsDidChange];
        }
        let Some(view) = keep_alive else {
            return;
        };
        let safe_area = read_view_safe_area(&*view);
        step_view_retained(&view, Event::SafeAreaChanged(safe_area));
    }
}

extern "C" fn trait_collection_did_change(
    this: *mut AnyObject,
    _cmd: Sel,
    previous: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit passes a live `RuneView *` on the main thread.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), traitCollectionDidChange: previous];
        }
        let Some(view) = keep_alive else {
            return;
        };
        if let Some(dark) = read_view_dark(&*view) {
            step_view_retained(&view, Event::TraitDarkChanged(dark));
        }
        let text_scale = lifecycle::read_view_text_scale(&*view);
        step_view_retained(&view, Event::TextScaleChanged(text_scale));
        let accent = tint::read_view_accent(&*view);
        step_view_retained(&view, Event::TintChanged(accent));
        let (resolved_scale, view_or_layer_updated) = sync_view_display_scale(&*view);
        let previous_scale = read_trait_display_scale(previous);
        let window: *mut AnyObject = msg_send![&*view, window];
        if !window.is_null()
            && scale::should_notify_scale_change(
                view_or_layer_updated,
                previous_scale,
                attached_surface_scale(&*view),
                resolved_scale,
            )
        {
            let viewport = read_view_bounds(&*view);
            if insets::sanitize_viewport(viewport.0, viewport.1).is_some() {
                step_view_retained(
                    &view,
                    Event::LayoutChanged {
                        viewport,
                        scale: resolved_scale,
                    },
                );
            }
        }
    }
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
    let view_ptr = Retained::as_ptr(&view) as *mut AnyObject;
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
        let id = touch::touch_id_from_ptr(touch_obj as usize);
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
            set_cell_ptr(&mut *this, ptr::null_mut());
            let _ = Box::from_raw(cell);
        }
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), dealloc];
        }
    }
}
