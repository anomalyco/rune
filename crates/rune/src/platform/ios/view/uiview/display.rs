//! UIKit display callbacks and the screen, view, and Metal layer metrics they synchronize.

use objc2::encode::{Encode, Encoding};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGFloat, CGRect, CGSize};

use crate::platform::ios::machine::{Event, Surface};
use crate::platform::ios::{insets, presses};

use super::super::{
    cell_ptr, large_content, lifecycle, read_view_system_chrome, retain_live_view, scale,
    step_view_retained, tint,
};
use super::text_responder_is_first;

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
pub(in super::super) unsafe fn read_edr_headroom(view: &AnyObject) -> crate::EdrHeadroom {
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

pub(in super::super) unsafe fn sync_metal_layer_metrics(view: &AnyObject, viewport: (f32, f32), scale: f32) {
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

pub(super) extern "C" fn layout_subviews(this: *mut AnyObject, _cmd: Sel) {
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

pub(super) extern "C" fn did_move_to_window(this: *mut AnyObject, _cmd: Sel) {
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
            let cell = cell_ptr(&*view);
            if !cell.is_null()
                && let Ok(guard) = (*cell).inner.try_borrow()
                && let Some(inner) = guard.as_ref()
            {
                inner.scroll_top.sync_window(viewport.0);
            }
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
            let chrome = read_view_system_chrome(&*view);
            crate::platform::ios::chrome::sync_view_controller_chrome(&*view, chrome);
            if !text_responder_is_first(&*view) {
                presses::ensure_first_responder(Retained::as_ptr(&view).cast_mut());
            }
        }
    }
}

pub(super) extern "C" fn safe_area_insets_did_change(this: *mut AnyObject, _cmd: Sel) {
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

pub(super) extern "C" fn trait_collection_did_change(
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
        step_view_retained(&view, Event::BoldTextChanged(lifecycle::read_bold_text()));
        step_view_retained(
            &view,
            Event::LargeContentViewerEnabledChanged(
                large_content::read_large_content_viewer_enabled(),
            ),
        );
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
