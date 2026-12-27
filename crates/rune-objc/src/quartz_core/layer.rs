//! Objective-C wrappers for [`CALayer`].

use crate::cf::{CFArray, CFArrayRef, CFDictionary, CFDictionaryRef, CfRef, NSString};
#[cfg(feature = "core-graphics")]
use crate::core_graphics::{CGColor, CGColorRef};
use crate::macros::{opt_ns_str, opt_ptr};
use crate::msg_send;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, CGFloat, CGPoint, CGRect, from_objc_bool, objc_bool};

#[cfg(target_os = "macos")]
use super::sys::CAAutoresizingMask;
use super::sys::{CACornerMask, CALayer};

#[inline]
fn point_is_finite(p: CGPoint) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

#[inline]
fn rect_is_finite(r: CGRect) -> bool {
    point_is_finite(r.origin) && r.size.width.is_finite() && r.size.height.is_finite()
}

impl CALayer {
    /// Returns `true` if `candidate` is `self` or an ancestor of `self`.
    fn would_create_cycle(&self, candidate: &CALayer) -> bool {
        let target = candidate.as_ptr();
        if self.as_ptr() == target {
            return true;
        }
        let mut cur = self.superlayer();
        while let Some(parent) = cur {
            if parent.as_ptr() == target {
                return true;
            }
            cur = parent.superlayer();
        }
        false
    }

    /// Returns the layer's bounds rectangle.
    #[inline]
    pub fn bounds(&self) -> CGRect {
        // SAFETY: `self` is a valid `CALayer`; `bounds` returns `CGRect`.
        unsafe { msg_send![self.as_objc_ptr(), bounds] }
    }

    /// Sets the layer's bounds rectangle (no-op if any component is non-finite).
    #[inline]
    pub fn set_bounds(&self, bounds: CGRect) {
        if !rect_is_finite(bounds) {
            return;
        }
        // SAFETY: `self` is a valid `CALayer`; `bounds` is finite so `setBounds:` will not throw.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBounds: bounds];
        }
    }

    /// Returns the layer's frame rectangle in its superlayer's coordinate space.
    #[inline]
    pub fn frame(&self) -> CGRect {
        // SAFETY: `self` is a valid `CALayer`; `frame` returns `CGRect`.
        unsafe { msg_send![self.as_objc_ptr(), frame] }
    }

    /// Sets the layer's frame rectangle (no-op if any component is non-finite).
    #[inline]
    pub fn set_frame(&self, frame: CGRect) {
        if !rect_is_finite(frame) {
            return;
        }
        // SAFETY: `self` is a valid `CALayer`; `frame` is finite so `setFrame:` will not throw.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFrame: frame];
        }
    }

    /// Returns the layer's position in its superlayer.
    #[inline]
    pub fn position(&self) -> CGPoint {
        // SAFETY: `self` is a valid `CALayer`; `position` returns `CGPoint`.
        unsafe { msg_send![self.as_objc_ptr(), position] }
    }

    /// Sets the layer's position (no-op if either coordinate is non-finite).
    #[inline]
    pub fn set_position(&self, position: CGPoint) {
        if !point_is_finite(position) {
            return;
        }
        // SAFETY: `self` is a valid `CALayer`; `position` is finite so `setPosition:` will not throw.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPosition: position];
        }
    }

    /// Returns the layer's z-position.
    #[inline]
    pub fn z_position(&self) -> CGFloat {
        // SAFETY: `self` is a valid `CALayer`; `zPosition` returns `CGFloat`.
        unsafe { msg_send![self.as_objc_ptr(), zPosition] }
    }

    /// Sets the layer's z-position.
    #[inline]
    pub fn set_z_position(&self, z_position: CGFloat) {
        // SAFETY: `self` is a valid `CALayer`; `setZPosition:` takes `CGFloat`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setZPosition: z_position];
        }
    }

    /// Returns whether the layer is hidden (`isHidden`).
    #[inline]
    pub fn is_hidden(&self) -> bool {
        // SAFETY: `self` is a valid `CALayer`; `isHidden` returns `BOOL`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), isHidden] };
        from_objc_bool(v)
    }

    /// Sets whether the layer is hidden.
    #[inline]
    pub fn set_hidden(&self, hidden: bool) {
        // SAFETY: `self` is a valid `CALayer`; `setHidden:` takes `BOOL`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHidden: objc_bool(hidden)];
        }
    }

    /// Returns whether the layer's geometry is vertically flipped (`isGeometryFlipped`).
    #[inline]
    pub fn is_geometry_flipped(&self) -> bool {
        // SAFETY: `self` is a valid `CALayer`; `isGeometryFlipped` returns `BOOL`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), isGeometryFlipped] };
        from_objc_bool(v)
    }

    /// Sets whether the layer's geometry is vertically flipped.
    #[inline]
    pub fn set_geometry_flipped(&self, flipped: bool) {
        // SAFETY: `self` is a valid `CALayer`; `setGeometryFlipped:` takes `BOOL`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setGeometryFlipped: objc_bool(flipped)];
        }
    }

    /// Returns whether the layer is opaque (`isOpaque`).
    #[inline]
    pub fn is_opaque(&self) -> bool {
        // SAFETY: `self` is a valid `CALayer`; `isOpaque` returns `BOOL`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), isOpaque] };
        from_objc_bool(v)
    }

    /// Sets whether the layer is opaque.
    #[inline]
    pub fn set_opaque(&self, opaque: bool) {
        // SAFETY: `self` is a valid `CALayer`; `setOpaque:` takes `BOOL`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setOpaque: objc_bool(opaque)];
        }
    }

    /// Returns the layer's contents scale factor.
    #[inline]
    pub fn contents_scale(&self) -> CGFloat {
        // SAFETY: `self` is a valid `CALayer`; `contentsScale` returns `CGFloat`.
        unsafe { msg_send![self.as_objc_ptr(), contentsScale] }
    }

    /// Sets the layer's contents scale factor.
    #[inline]
    pub fn set_contents_scale(&self, scale: CGFloat) {
        // SAFETY: `self` is a valid `CALayer`; `setContentsScale:` takes `CGFloat`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentsScale: scale];
        }
    }

    /// Returns the retained `contentsGravity` string.
    #[inline]
    pub fn contents_gravity(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `CALayer`; `contentsGravity` returns a borrowed `NSString *`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), contentsGravity] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Sets `contentsGravity` (e.g. `kCAGravityTopLeft`).
    ///
    /// # Safety
    ///
    /// `gravity` must be a valid non-null `NSString *` gravity constant.
    #[inline]
    pub unsafe fn set_contents_gravity(&self, gravity: *const AnyObject) {
        // SAFETY: `self` is valid; caller guarantees `gravity` is a valid `NSString *`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentsGravity: gravity];
        }
    }

    /// Returns the retained `contents` object (e.g. a `CGImage`), if set.
    #[inline]
    pub fn contents(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `CALayer`; `contents` returns a borrowed `id`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), contents] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets `contents` (such as a `CGImageRef` cast to `*const AnyObject`, or null).
    ///
    /// # Safety
    ///
    /// `contents` must be null or a valid Objective-C/CF object accepted by `CALayer`.
    #[inline]
    pub unsafe fn set_contents(&self, contents: *const AnyObject) {
        // SAFETY: `self` is valid; caller guarantees `contents` validity.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContents: contents];
        }
    }

    /// Sets whether the layer redraws automatically on bounds changes.
    #[inline]
    pub fn set_needs_display_on_bounds_change(&self, flag: bool) {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setNeedsDisplayOnBoundsChange: objc_bool(flag)];
        }
    }

    /// Returns whether sublayers are clipped to bounds.
    #[inline]
    pub fn masks_to_bounds(&self) -> bool {
        // SAFETY: `self` is a valid `CALayer`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), masksToBounds] };
        from_objc_bool(v)
    }

    /// Sets whether sublayers are clipped to bounds.
    #[inline]
    pub fn set_masks_to_bounds(&self, flag: bool) {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMasksToBounds: objc_bool(flag)];
        }
    }

    /// Returns the corner radius.
    #[inline]
    pub fn corner_radius(&self) -> CGFloat {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe { msg_send![self.as_objc_ptr(), cornerRadius] }
    }

    /// Sets the corner radius.
    #[inline]
    pub fn set_corner_radius(&self, radius: CGFloat) {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCornerRadius: radius];
        }
    }

    /// Sets the masked corners.
    #[inline]
    pub fn set_masked_corners(&self, mask: CACornerMask) {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMaskedCorners: mask];
        }
    }

    /// Sets `cornerCurve` (e.g. `kCACornerCurveContinuous` or `kCACornerCurveCircular`).
    ///
    /// # Safety
    ///
    /// `curve` must be a valid non-null `NSString *` corner-curve constant.
    #[inline]
    pub unsafe fn set_corner_curve(&self, curve: *const AnyObject) {
        // SAFETY: `self` is valid; caller guarantees `curve` is a valid `NSString *`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCornerCurve: curve];
        }
    }

    /// Returns the layer opacity (`0.0..=1.0`).
    #[inline]
    pub fn opacity(&self) -> f32 {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe { msg_send![self.as_objc_ptr(), opacity] }
    }

    /// Sets the layer opacity (`0.0..=1.0`).
    #[inline]
    pub fn set_opacity(&self, opacity: f32) {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setOpacity: opacity];
        }
    }

    /// Sets the macOS autoresizing mask (`CAAutoresizingMask`).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn set_autoresizing_mask(&self, mask: CAAutoresizingMask) {
        // SAFETY: `self` is a valid `CALayer` on macOS.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAutoresizingMask: mask];
        }
    }

    /// Returns the retained `backgroundColor`, if set.
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn background_color(&self) -> Option<CfRef<CGColor>> {
        // SAFETY: `self` is a valid `CALayer`; `backgroundColor` returns a borrowed `CGColorRef`.
        let raw: CGColorRef = unsafe { msg_send![self.as_objc_ptr(), backgroundColor] };
        // SAFETY: Retains `raw` under the Get Rule if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Sets `backgroundColor` (or clears it when `None`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn set_background_color(&self, color: Option<&CGColor>) {
        // SAFETY: `self` is valid; `color` is null or a valid `CGColorRef`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBackgroundColor: opt_ptr(color)];
        }
    }

    /// Returns the retained superlayer, if attached.
    #[inline]
    pub fn superlayer(&self) -> Option<Retained<CALayer>> {
        // SAFETY: `self` is a valid `CALayer`; `superlayer` returns a borrowed `CALayer *`.
        let raw: *mut CALayer = unsafe { msg_send![self.as_objc_ptr(), superlayer] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the retained sublayers array (toll-free bridged `NSArray<CALayer *>`), if any.
    #[inline]
    pub fn sublayers(&self) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is a valid `CALayer`; `sublayers` returns a borrowed `NSArray *`.
        let raw: CFArrayRef = unsafe { msg_send![self.as_objc_ptr(), sublayers] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Appends `layer` as a sublayer of `self` (no-op if doing so would create a cycle).
    #[inline]
    pub fn add_sublayer(&self, layer: &CALayer) {
        if self.would_create_cycle(layer) {
            return;
        }
        // SAFETY: Both `self` and `layer` are valid `CALayer` instances and form no cycle.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addSublayer: layer.as_ptr()];
        }
    }

    /// Inserts `layer` at `index` in the sublayers list (no-op if doing so would create a cycle).
    #[inline]
    pub fn insert_sublayer_at_index(&self, layer: &CALayer, index: u32) {
        if self.would_create_cycle(layer) {
            return;
        }
        // SAFETY: Both `self` and `layer` are valid `CALayer` instances and form no cycle.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), insertSublayer: layer.as_ptr(), atIndex: index];
        }
    }

    /// Inserts `layer` immediately below `sibling` (no-op if doing so would create a cycle).
    #[inline]
    pub fn insert_sublayer_below(&self, layer: &CALayer, sibling: Option<&CALayer>) {
        if self.would_create_cycle(layer) {
            return;
        }
        // SAFETY: `self`, `layer`, and optional `sibling` are valid `CALayer`s and form no cycle.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), insertSublayer: layer.as_ptr(), below: opt_ptr(sibling)];
        }
    }

    /// Inserts `layer` immediately above `sibling` (no-op if doing so would create a cycle).
    #[inline]
    pub fn insert_sublayer_above(&self, layer: &CALayer, sibling: Option<&CALayer>) {
        if self.would_create_cycle(layer) {
            return;
        }
        // SAFETY: `self`, `layer`, and optional `sibling` are valid `CALayer`s and form no cycle.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), insertSublayer: layer.as_ptr(), above: opt_ptr(sibling)];
        }
    }

    /// Detaches `self` from its superlayer.
    #[inline]
    pub fn remove_from_superlayer(&self) {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeFromSuperlayer];
        }
    }

    /// Returns the retained mask layer, if any.
    #[inline]
    pub fn mask(&self) -> Option<Retained<CALayer>> {
        // SAFETY: `self` is a valid `CALayer`.
        let raw: *mut CALayer = unsafe { msg_send![self.as_objc_ptr(), mask] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the mask layer.
    #[inline]
    pub fn set_mask(&self, mask: Option<&CALayer>) {
        // SAFETY: `self` is valid; `mask` is null or a valid `CALayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMask: opt_ptr(mask)];
        }
    }

    /// Returns the retained delegate, if set.
    #[inline]
    pub fn delegate(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `CALayer`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), delegate] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the layer delegate.
    ///
    /// # Safety
    ///
    /// `delegate` must be null or a valid Objective-C object compatible with `CALayerDelegate`.
    #[inline]
    pub unsafe fn set_delegate(&self, delegate: *const AnyObject) {
        // SAFETY: `self` is valid; caller guarantees `delegate` validity.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDelegate: delegate];
        }
    }

    /// Returns the retained `actions` dictionary, if set.
    #[inline]
    pub fn actions(&self) -> Option<CfRef<CFDictionary>> {
        // SAFETY: `self` is a valid `CALayer`; `actions` returns a borrowed `NSDictionary *`.
        let raw: CFDictionaryRef = unsafe { msg_send![self.as_objc_ptr(), actions] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Sets the `actions` dictionary (mapping property keys to `CAAction` / `NSNull`).
    ///
    /// # Safety
    ///
    /// If provided, `actions` must map `NSString`/`CFString` keys to `CAAction` objects.
    #[inline]
    pub unsafe fn set_actions(&self, actions: Option<&CFDictionary>) {
        // SAFETY: `self` is valid; caller guarantees `actions` contents.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setActions: opt_ptr(actions)];
        }
    }

    /// Adds an animation object under `key`.
    ///
    /// # Safety
    ///
    /// `animation` must be a valid non-null `CAAnimation *`.
    #[inline]
    pub unsafe fn add_animation(&self, animation: *const AnyObject, key: Option<&NSString>) {
        // SAFETY: `self` is valid; caller guarantees `animation` is a `CAAnimation *`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), addAnimation: animation, forKey: opt_ns_str(key)];
        }
    }

    /// Removes the animation registered under `key`.
    #[inline]
    pub fn remove_animation_for_key(&self, key: &NSString) {
        // SAFETY: `self` and `key` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeAnimationForKey: key.as_objc_ptr()];
        }
    }

    /// Removes all animations attached to `self`.
    #[inline]
    pub fn remove_all_animations(&self) {
        // SAFETY: `self` is a valid `CALayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeAllAnimations];
        }
    }

    /// Returns the retained animation for `key`, if present.
    #[inline]
    pub fn animation_for_key(&self, key: &NSString) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` and `key` are valid.
        let raw: *mut AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), animationForKey: key.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Converts `rect` from `self`'s coordinate space into `layer`'s coordinate space.
    #[inline]
    pub fn convert_rect_to_layer(&self, rect: CGRect, layer: Option<&CALayer>) -> CGRect {
        // SAFETY: `self` and optional `layer` are valid `CALayer` instances.
        unsafe { msg_send![self.as_objc_ptr(), convertRect: rect, toLayer: opt_ptr(layer)] }
    }
}
