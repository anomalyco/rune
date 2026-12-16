//! Metal layer presentation and drawable visibility.

#![allow(unsafe_code)]

use objc2::msg_send;
use objc2_app_kit::NSWindow;
use super::ns_window;

/// Bridges `rune_gpu::with_layer` (`&rune_objc::AnyObject`) to `&objc2::runtime::AnyObject`
/// while `crates/rune` still uses `objc2`.
pub(crate) fn with_objc_layer<R>(
    surface: &rune_gpu::Surface<'_>,
    f: impl FnOnce(&objc2::runtime::AnyObject) -> R,
) -> Option<R> {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `rune_objc::AnyObject` and `objc2::runtime::AnyObject` are both align-1
        // zero-sized opaque wrappers around `struct objc_object`; the borrow stays within `f`.
        let objc = unsafe { &*std::ptr::from_ref(layer).cast::<objc2::runtime::AnyObject>() };
        f(objc)
    })
}

/// Presents the surface's drawables inside the current Core Animation transaction, so a
/// window frame change and the frame drawn for it reach the screen together. Costs a
/// wait for the GPU to schedule each frame, so it is on only while a frame moves.
pub(crate) fn present_with_transaction(surface: &rune_gpu::Surface, on: bool) {
    use objc2::runtime::Bool;
    // SAFETY: a live CAMetalLayer, on the main thread, between frames.
    with_objc_layer(surface, |layer| unsafe { let _: () = msg_send![layer, setPresentsWithTransaction: Bool::new(on)]; });
}

/// Flushes the current Core Animation transaction immediately after a window's first frame
/// presents inside the launch transaction (`presentsWithTransaction = YES`), committing the
/// window's order-in and first Metal drawable to WindowServer before deferred startup work
/// (`sync_ime`, menu bar setup, `DisplayLink`, `a11y_adapter`, `drop::install`, and
/// `App::on_ready`).
///
/// Runs unconditionally (including under `applicationDidFinishLaunching:`, where
/// `NSRunningApplication.isFinishedLaunching` is already `true` and gating on `launching()`
/// previously skipped the flush).
pub(crate) fn flush_launch_transaction() {
    // SAFETY: a class method on the main thread.
    unsafe {
        if let Some(transaction) = objc2::runtime::AnyClass::get(c"CATransaction") {
            let _: () = msg_send![transaction, flush];
            crate::marks::mark("frame.first.flushed");
        }
    }
}

/// Whether AppKit is still launching the app (`applicationDidFinishLaunching:` hasn't come).
/// Until then it reports nothing of a window made in `applicationWillFinishLaunching:`: not
/// that it is on screen, and no change of that.
pub(crate) fn launching() -> bool {
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use std::sync::atomic::{AtomicBool, Ordering};
    static LAUNCHED: AtomicBool = AtomicBool::new(false);
    if LAUNCHED.load(Ordering::Relaxed) { return false; }
    // SAFETY: a class method and a property read.
    let launched = unsafe {
        let Some(running) = AnyClass::get(c"NSRunningApplication") else { return false };
        let current: *const AnyObject = msg_send![running, currentApplication];
        if current.is_null() { return false; }
        let launched: Bool = msg_send![current, isFinishedLaunching];
        launched.as_bool()
    };
    if launched { LAUNCHED.store(true, Ordering::Relaxed); }
    !launched
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCAGravityTopLeft: &'static objc2::runtime::AnyObject;
    static kCAGravityTop: &'static objc2::runtime::AnyObject;
    static kCAGravityTopRight: &'static objc2::runtime::AnyObject;
    static kCAGravityLeft: &'static objc2::runtime::AnyObject;
    static kCAGravityCenter: &'static objc2::runtime::AnyObject;
    static kCAGravityRight: &'static objc2::runtime::AnyObject;
    static kCAGravityBottomLeft: &'static objc2::runtime::AnyObject;
    static kCAGravityBottom: &'static objc2::runtime::AnyObject;
    static kCAGravityBottomRight: &'static objc2::runtime::AnyObject;
}

/// The gravity that keeps a layer's contents pinned to `anchor` when its bounds change. Core
/// Animation names its gravities for unflipped contents; under a flipped view (winit's is)
/// vertical top and bottom swap.
fn anchor_gravity(anchor: crate::ResizeAnchor, contents_flipped: bool) -> &'static objc2::runtime::AnyObject {
    use crate::ResizeAnchor::*;
    // SAFETY: QuartzCore's constant strings.
    unsafe {
        match (anchor, contents_flipped) {
            (TopLeft, false) | (BottomLeft, true) => kCAGravityTopLeft,
            (Top, false) | (Bottom, true) => kCAGravityTop,
            (TopRight, false) | (BottomRight, true) => kCAGravityTopRight,
            (Left, _) => kCAGravityLeft,
            (Center, _) => kCAGravityCenter,
            (Right, _) => kCAGravityRight,
            (BottomLeft, false) | (TopLeft, true) => kCAGravityBottomLeft,
            (Bottom, false) | (Top, true) => kCAGravityBottom,
            (BottomRight, false) | (TopRight, true) => kCAGravityBottomRight,
        }
    }
}

/// Small seam over `NSWindow` so unit tests verify `NSWindow.colorSpace` wiring without
/// opening a native window.
pub(super) trait ColorSpaceTarget {
    fn set_color_space(&self, color_space: Option<&objc2_app_kit::NSColorSpace>);
}

impl ColorSpaceTarget for NSWindow {
    fn set_color_space(&self, color_space: Option<&objc2_app_kit::NSColorSpace>) {
        self.setColorSpace(color_space);
    }
}

pub(super) fn apply_window_color_space_to(
    target: &impl ColorSpaceTarget,
    color_space: crate::MacColorSpace,
    wide_color: bool,
) {
    if wide_color {
        target.set_color_space(Some(&objc2_app_kit::NSColorSpace::extendedSRGBColorSpace()));
        return;
    }
    match color_space {
        crate::MacColorSpace::Srgb => {
            target.set_color_space(Some(&objc2_app_kit::NSColorSpace::sRGBColorSpace()));
        }
        crate::MacColorSpace::Unmanaged => {
            target.set_color_space(None);
        }
    }
}

/// Applies `color_space` (or `extendedSRGBColorSpace` when `wide_color` is set) to an
/// `NSWindow` or adopted `NSPanel`: `Srgb` sets `NSColorSpace.sRGBColorSpace` (which
/// colour-manages an untagged `CAMetalLayer`, covering wgpu-backed windows and overlay panels),
/// `Unmanaged` clears it to `nil`, and `wide_color` uses `NSColorSpace.extendedSRGBColorSpace`.
pub(crate) fn apply_window_color_space(
    window: &NSWindow,
    color_space: crate::MacColorSpace,
    wide_color: bool,
) {
    apply_window_color_space_to(window, color_space, wide_color);
}

/// Pins the Metal layer's contents to the window's top left at their own size, disables Core
/// Animation's implicit animations on its scale and geometry, and sets `CAMetalLayer.colorspace`
/// for `color_space`.
///
/// A drawable that doesn't match the layer yet (a frame that isn't drawn in time for a resize)
/// is clipped or leaves a strip, rather than stretched to the new size and snapped back a frame
/// later. Disabling implicit actions through `actions` stops `raw-window-metal`'s KVO updates to
/// `contentsScale` and `bounds`/`position` on the sublayer from running Core Animation's 0.25 s
/// ease when a window crosses between displays of different scales, without touching `delegate`
/// (which `layer_occluded` and wgpu's occlusion check walk to find the hosting `NSView`). Tagging
/// `kCGColorSpaceSRGB` for `MacColorSpace::Srgb` matches AppKit's own drawing so wide-gamut
/// displays don't oversaturate the contents, while `MacColorSpace::Unmanaged` clears the layer tag
/// to `nil`. Rune's native Metal backend preserves the layer's colorspace across reconfigures;
/// wgpu-hal resets it to `nil`, where `NSWindow.colorSpace` (`apply_window_color_space`) keeps
/// sRGB windows managed and unmanaged windows raw.
pub(crate) fn pin_contents_top_left(
    surface: &rune_gpu::Surface,
    color_space: crate::MacColorSpace,
    wide_color_space: Option<rune_gpu::SurfaceColorSpace>,
) {
    pin_contents(surface, color_space, wide_color_space, crate::ResizeAnchor::TopLeft);
}

/// Tags `CAMetalLayer` with the wide-color CoreGraphics color space matching `color_space`
/// (`kCGColorSpaceExtendedSRGB` for `ExtendedSrgb`, `kCGColorSpaceExtendedLinearSRGB` otherwise)
/// and enables `wantsExtendedDynamicRangeContent`.
pub(crate) fn apply_wide_color_layer(
    surface: &rune_gpu::Surface,
    color_space: rune_gpu::SurfaceColorSpace,
) {
    // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
    with_objc_layer(surface, |layer| unsafe {
        set_wide_color_layer(layer, color_space);
    });
}

/// # Safety
/// `layer` must be a live `CAMetalLayer` accessed on the AppKit main thread.
unsafe fn set_wide_color_layer(
    layer: &objc2::runtime::AnyObject,
    color_space: rune_gpu::SurfaceColorSpace,
) {
    use objc2::runtime::Bool;
    use objc2_core_graphics::{
        CGColorSpace, kCGColorSpaceExtendedLinearSRGB, kCGColorSpaceExtendedSRGB,
    };
    // SAFETY: caller guarantees `layer` is a live `CAMetalLayer` on the main thread, and the
    // CoreGraphics color-space symbols are immutable static constants.
    unsafe {
        // Compact 10-bit extended-range formats (`MTLPixelFormatBGR10_XR` = 554 and
        // `MTLPixelFormatBGR10_XR_sRGB` = 555) always store extended-sRGB gamma-encoded pixels.
        const MTL_PIXEL_FORMAT_BGR10_XR: usize = 554;
        const MTL_PIXEL_FORMAT_BGR10_XR_SRGB: usize = 555;
        let pixel_format: usize = msg_send![layer, pixelFormat];
        let is_xr = matches!(pixel_format, MTL_PIXEL_FORMAT_BGR10_XR | MTL_PIXEL_FORMAT_BGR10_XR_SRGB);
        let name = if is_xr || color_space == rune_gpu::SurfaceColorSpace::ExtendedSrgb {
            kCGColorSpaceExtendedSRGB
        } else {
            kCGColorSpaceExtendedLinearSRGB
        };
        let _: () = msg_send![layer, setWantsExtendedDynamicRangeContent: Bool::new(true)];
        if let Some(ext) = CGColorSpace::with_name(Some(name)) {
            let _: () = msg_send![layer, setColorspace: &*ext];
        }
    }
}

/// Whether this Mac exposes at least one Metal device.
///
/// Checks `MTLCopyAllDevices()` first (matching how `rune-gpu` and `wgpu-hal` enumerate Metal
/// adapters without paying `MTLCreateSystemDefaultDevice`'s extra window-server query on Macs
/// with a GPU), then falls back to `MTLCreateSystemDefaultDevice()`.
pub(crate) fn has_metal_device() -> bool {
    !objc2_metal::MTLCopyAllDevices().is_empty()
        || objc2_metal::MTLCreateSystemDefaultDevice().is_some()
}

/// Updates `CALayer.contentsGravity` on `layer` to match `anchor`, accounting for flipped
/// ancestor geometry (such as winit's `isFlipped` content view).
///
/// # Safety
/// `layer` must be a live `CALayer` accessed on the AppKit main thread.
pub(crate) unsafe fn set_layer_contents_gravity(
    layer: &objc2::runtime::AnyObject,
    anchor: crate::ResizeAnchor,
) {
    use objc2::runtime::Bool;
    // SAFETY: caller guarantees `layer` is a live `CALayer` on the main thread.
    unsafe {
        let flipped: Bool = msg_send![layer, contentsAreFlipped];
        let _: () = msg_send![layer, setContentsGravity: anchor_gravity(anchor, flipped.as_bool())];
    }
}

/// Disables Core Animation's implicit 0.25 s animations for scale, geometry, gravity, and
/// `contents` swaps on `layer`.
///
/// # Safety
/// `layer` must be a live `CALayer` accessed on the AppKit main thread.
pub(crate) unsafe fn disable_layer_actions(layer: &objc2::runtime::AnyObject) {
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSDictionary, NSString, ns_string};
    // SAFETY: caller guarantees `layer` is a live `CALayer` on the main thread; `+[NSNull null]`
    // returns the process-lifetime `NSNull` singleton.
    unsafe {
        if let Some(null_cls) = AnyClass::get(c"NSNull") {
            let null: *const AnyObject = msg_send![null_cls, null];
            if let Some(null) = null.as_ref() {
                let keys: [&NSString; 5] = [
                    ns_string!("contentsScale"),
                    ns_string!("bounds"),
                    ns_string!("position"),
                    ns_string!("contents"),
                    ns_string!("contentsGravity"),
                ];
                let actions = NSDictionary::from_slices(&keys, &[null; 5]);
                let _: () = msg_send![layer, setActions: &*actions];
            }
        }
    }
}

/// Updates `CAMetalLayer.contentsGravity` on a live surface to match `anchor`.
pub(crate) fn set_contents_gravity(surface: &rune_gpu::Surface, anchor: crate::ResizeAnchor) {
    // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
    with_objc_layer(surface, |layer| unsafe {
        set_layer_contents_gravity(layer, anchor);
    });
}

/// Like [`pin_contents_top_left`], pinning the layer's contents to `anchor` so an unresized
/// drawable stays anchored to the fixed edge while the opposite edge moves.
pub(crate) fn pin_contents(
    surface: &rune_gpu::Surface,
    color_space: crate::MacColorSpace,
    wide_color_space: Option<rune_gpu::SurfaceColorSpace>,
    anchor: crate::ResizeAnchor,
) {
    use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
    // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
    with_objc_layer(surface, |layer| unsafe {
        set_layer_contents_gravity(layer, anchor);
        disable_layer_actions(layer);
        let _: () = msg_send![layer, setZPosition: crate::system_material::CONTENT_LAYER_Z_POSITION];
        if let Some(space) = wide_color_space {
            set_wide_color_layer(layer, space);
            return;
        }
        match color_space {
            crate::MacColorSpace::Srgb => {
                if let Some(srgb) = CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) {
                    let _: () = msg_send![layer, setColorspace: &*srgb];
                }
            }
            crate::MacColorSpace::Unmanaged => {
                let nil: *const CGColorSpace = std::ptr::null();
                let _: () = msg_send![layer, setColorspace: nil];
            }
        }
    });
}

/// Sets `CAMetalLayer.drawableSize` to `(width, height)` (clamped to at least 1×1) on either
/// Rune's native Metal backend or wgpu's Metal backend.
///
/// Shrinking to `1×1` while a window or overlay is hidden lets Core Animation release unused
/// full-size drawables from the layer's pool while keeping any currently displayed surface intact;
/// restoring `(config.width, config.height)` before the next show or draw keeps acquired
/// drawables aligned with the surface configuration.
pub(crate) fn set_drawable_size(surface: &rune_gpu::Surface<'_>, width: u32, height: u32) {
    use objc2_core_foundation::CGSize;
    let size = CGSize::new(f64::from(width.max(1)), f64::from(height.max(1)));
    // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
    with_objc_layer(surface, |layer| unsafe {
        let _: () = msg_send![layer, setDrawableSize: size];
    });
}

/// Matches the Metal layer's `contentsScale` to `scale` right away, closing the gap between a
/// display-crossing `Moved`/`ScaleFactorChanged` surface resize and AppKit updating the backing
/// view's root layer.
pub(crate) fn sync_contents_scale(surface: &rune_gpu::Surface, scale: f32) {
    let scale = f64::from(scale);
    if !(scale.is_finite() && scale > 0.0) { return; }
    // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
    with_objc_layer(surface, |layer| unsafe {
        let current: f64 = msg_send![layer, contentsScale];
        if (current - scale).abs() > f64::EPSILON {
            let _: () = msg_send![layer, setContentsScale: scale];
        }
    });
}

/// Whether none of `window` is on screen: covered, or its displays asleep. AppKit keeps the
/// state from the window server's notifications, so reading it costs one message send. wgpu
/// declines a drawable on the same check.
pub(crate) fn window_occluded(window: &winit::window::Window) -> bool {
    ns_window(window).is_some_and(|window| occlusion_hidden(&window))
}

/// Whether wgpu will decline this surface a drawable as occluded. It reads the window hosting
/// the layer: the first delegate up the layer tree is the backing view, and its window's
/// occlusion state is checked before `nextDrawable`. Asking wgpu anyway costs a texture id that
/// wgpu-core 30.0.1 never frees, so `acquire` asks this first.
pub(crate) fn surface_occluded(surface: &rune_gpu::Surface<'_>) -> bool {
    // SAFETY: only reads the layer wgpu presents into, a CALayer, under wgpu's own lock.
    with_objc_layer(surface, |layer| unsafe { layer_occluded(layer) }).unwrap_or(false)
}

/// `surface_occluded` for a layer: the same walk as wgpu-hal's `hosting_window`, except that a
/// delegate without a `window` (not a view) is passed over rather than sent one, and a window
/// without an `occlusionState` reads as on screen.
///
/// # Safety
/// `layer` is a CALayer.
pub(crate) unsafe fn layer_occluded(layer: &objc2::runtime::AnyObject) -> bool {
    use objc2::runtime::AnyObject;
    let mut current: *const AnyObject = layer;
    // SAFETY: CALayer and NSView property reads, each sent only to an object that responds to it;
    // each pointer is live while its layer is.
    unsafe {
        while let Some(layer) = current.as_ref() {
            let delegate: *const AnyObject = msg_send![layer, delegate];
            if let Some(delegate) = delegate.as_ref() && responds(delegate, objc2::sel!(window)) {
                let window: *const AnyObject = msg_send![delegate, window];
                let Some(window) = window.as_ref() else { return false };
                if !responds(window, objc2::sel!(occlusionState)) { return false }
                let state: usize = msg_send![window, occlusionState];
                return state & OCCLUSION_VISIBLE == 0;
            }
            current = msg_send![layer, superlayer];
        }
    }
    false
}

/// Whether `object` answers `selector`, so sending it can't raise an unrecognized-selector
/// exception.
fn responds(object: &objc2::runtime::AnyObject, selector: objc2::runtime::Sel) -> bool {
    // SAFETY: every object a layer tree hands out is an NSObject, which answers `respondsToSelector:`.
    unsafe { msg_send![object, respondsToSelector: selector] }
}

const OCCLUSION_VISIBLE: usize = 1 << 1;

objc2::define_class!(
    /// The window `PresumeShown` puts in front of a layer: always on screen.
    #[unsafe(super(objc2::runtime::NSObject))]
    #[name = "RuneShownWindow"]
    struct ShownWindow;

    impl ShownWindow {
        #[unsafe(method(window))]
        fn window(&self) -> *const Self { self }

        #[unsafe(method(occlusionState))]
        fn occlusion_state(&self) -> usize { OCCLUSION_VISIBLE }

        #[unsafe(method(actionForLayer:forKey:))]
        fn action_for_layer(
            &self,
            _: *const objc2::runtime::AnyObject,
            _: *const objc2::runtime::AnyObject,
        ) -> *const objc2::runtime::AnyObject {
            let Some(null) = objc2::runtime::AnyClass::get(c"NSNull") else { return std::ptr::null() };
            // SAFETY: `NSNull` is a Foundation class whose `+null` returns the process-lifetime singleton pointer.
            unsafe { msg_send![null, null] }
        }
    }
);

/// While alive, a surface's window reads as on screen to wgpu's occlusion check and
/// `surface_occluded`: the layer's delegate, the first up the tree, is a stand-in that is its own
/// visible window. For a window's first frame, drawn while AppKit orders the window in and before
/// the window server reports it visible. A new layer's drawables are all free, so `nextDrawable`
/// can't stall the way it does for a covered window with frames still queued.
pub(crate) struct PresumeShown {
    layer: objc2::rc::Retained<objc2::runtime::AnyObject>,
    previous: Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,
    _stand_in: objc2::rc::Retained<ShownWindow>,
}

impl PresumeShown {
    /// `None` off Metal.
    pub(crate) fn new(surface: &rune_gpu::Surface<'_>) -> Option<PresumeShown> {
        use objc2::{ClassType, Message, rc::Retained, runtime::AnyObject};
        // The layer is retained here and the lock released, so wgpu can take it to acquire. Only
        // messages every CALayer answers are sent to it.
        let layer: Retained<AnyObject> = with_objc_layer(surface, |layer| layer.retain())?;
        // SAFETY: CALayer delegate reads and writes on the main thread (window creation).
        unsafe {
            let previous: Option<Retained<AnyObject>> = msg_send![&*layer, delegate];
            let stand_in: Retained<ShownWindow> = msg_send![ShownWindow::class(), new];
            let _: () = msg_send![&*layer, setDelegate: &*stand_in];
            Some(PresumeShown { layer, previous, _stand_in: stand_in })
        }
    }
}

impl Drop for PresumeShown {
    fn drop(&mut self) {
        // SAFETY: as in `new`; restores the delegate the layer had.
        unsafe { let _: () = msg_send![&*self.layer, setDelegate: self.previous.as_deref()]; }
    }
}

pub(super) fn occlusion_hidden(window: &NSWindow) -> bool {
    // SAFETY: a property read on the main thread.
    let state: usize = unsafe { msg_send![window, occlusionState] };
    state & OCCLUSION_VISIBLE == 0
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;
