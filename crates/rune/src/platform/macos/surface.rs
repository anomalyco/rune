//! Metal layer presentation and drawable visibility.

#![allow(unsafe_code)]

use std::mem;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_objc::app_kit::{NSColorSpace, NSWindow};
use rune_objc::core_graphics::{CGColorSpace, CGColorSpaceRef};
use rune_objc::foundation::NSDictionary;
use rune_objc::metal::{copy_all_devices, create_system_default_device};
use rune_objc::quartz_core::{
    kCAGravityBottom, kCAGravityBottomLeft, kCAGravityBottomRight, kCAGravityCenter,
    kCAGravityLeft, kCAGravityRight, kCAGravityTop, kCAGravityTopLeft, kCAGravityTopRight,
};
use rune_objc::{
    AnyObject, BOOL, CGSize, Class, Imp, NSString, Retained, Sel, YES, from_objc_bool,
    lookup_class, msg_send, objc_bool, register_once, sel,
};

/// Bridges `rune_gpu::with_layer` (`&rune_objc::AnyObject`) to `&objc2::runtime::AnyObject`
/// while `platform/macos.rs` still re-exports it.
// TODO(rune-objc): remove once `platform/macos.rs` drops its `with_objc_layer` re-export.
#[allow(dead_code)]
pub(crate) fn with_objc_layer<R>(
    surface: &rune_gpu::Surface<'_>,
    f: impl FnOnce(&objc2::runtime::AnyObject) -> R,
) -> Option<R> {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `rune_objc::AnyObject` and `objc2::runtime::AnyObject` are both align-1
        // zero-sized opaque wrappers around `struct objc_object`; the borrow stays within `f`.
        let objc = unsafe { &*ptr::from_ref(layer).cast::<objc2::runtime::AnyObject>() };
        f(objc)
    })
}

/// Presents the surface's drawables inside the current Core Animation transaction, so a
/// window frame change and the frame drawn for it reach the screen together. Costs a
/// wait for the GPU to schedule each frame, so it is on only while a frame moves.
pub(crate) fn present_with_transaction(surface: &rune_gpu::Surface, on: bool) {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: a live CAMetalLayer, on the main thread, between frames.
        unsafe { let (): () = msg_send![layer, setPresentsWithTransaction: objc_bool(on)]; }
    });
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
    if let Some(transaction) = lookup_class(c"CATransaction") {
        // SAFETY: a class method on the main thread.
        unsafe { let (): () = msg_send![transaction, flush]; }
        crate::marks::mark("frame.first.flushed");
    }
}

/// Whether AppKit is still launching the app (`applicationDidFinishLaunching:` hasn't come).
/// Until then it reports nothing of a window made in `applicationWillFinishLaunching:`: not
/// that it is on screen, and no change of that.
pub(crate) fn launching() -> bool {
    static LAUNCHED: AtomicBool = AtomicBool::new(false);
    if LAUNCHED.load(Ordering::Relaxed) { return false; }
    let Some(running) = lookup_class(c"NSRunningApplication") else { return false };
    // SAFETY: a class method and a property read.
    let launched = unsafe {
        let current: *const AnyObject = msg_send![running, currentApplication];
        if current.is_null() { return false; }
        let launched: BOOL = msg_send![current, isFinishedLaunching];
        from_objc_bool(launched)
    };
    if launched { LAUNCHED.store(true, Ordering::Relaxed); }
    !launched
}

/// The gravity that keeps a layer's contents pinned to `anchor` when its bounds change. Core
/// Animation names its gravities for unflipped contents; under a flipped view (winit's is)
/// vertical top and bottom swap.
fn anchor_gravity(anchor: crate::ResizeAnchor, contents_flipped: bool) -> *const AnyObject {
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
// TODO(rune-objc): take `Option<&NSColorSpace>` once `surface_tests.rs`, `platform/macos.rs`,
// and `popup/panel.rs` drop their `objc2_app_kit` bridges.
pub(super) trait ColorSpaceTarget {
    fn set_color_space(&self, color_space: Option<&objc2_app_kit::NSColorSpace>);
}

impl ColorSpaceTarget for objc2_app_kit::NSWindow {
    fn set_color_space(&self, color_space: Option<&objc2_app_kit::NSColorSpace>) {
        // SAFETY: `objc2_app_kit::NSWindow` and `rune_objc::app_kit::NSWindow` are align-1 opaque ZSTs.
        let win = unsafe { &*ptr::from_ref(self).cast::<NSWindow>() };
        let cs = color_space.map(|c| {
            // SAFETY: `objc2_app_kit::NSColorSpace` and `rune_objc::app_kit::NSColorSpace` are align-1 opaque ZSTs.
            unsafe { &*ptr::from_ref(c).cast::<NSColorSpace>() }
        });
        win.set_color_space(cs);
    }
}

pub(super) fn apply_window_color_space_to(
    target: &impl ColorSpaceTarget,
    color_space: crate::MacColorSpace,
    wide_color: bool,
) {
    let space = if wide_color {
        Some(NSColorSpace::extended_srgb())
    } else {
        match color_space {
            crate::MacColorSpace::Srgb => Some(NSColorSpace::srgb()),
            crate::MacColorSpace::Unmanaged => None,
        }
    };
    let objc_space = space.as_deref().map(|cs| {
        // SAFETY: both `NSColorSpace` wrappers are align-1 opaque ZSTs; `space` stays alive.
        unsafe { &*ptr::from_ref(cs).cast::<objc2_app_kit::NSColorSpace>() }
    });
    target.set_color_space(objc_space);
}

/// Applies `color_space` (or `extendedSRGBColorSpace` when `wide_color` is set) to an
/// `NSWindow` or adopted `NSPanel`: `Srgb` sets `NSColorSpace.sRGBColorSpace` (which
/// colour-manages an untagged `CAMetalLayer`, covering wgpu-backed windows and overlay panels),
/// `Unmanaged` clears it to `nil`, and `wide_color` uses `NSColorSpace.extendedSRGBColorSpace`.
// TODO(rune-objc): take `&NSWindow` once `platform/macos.rs` and `popup/panel.rs` migrate.
pub(crate) fn apply_window_color_space(
    window: &objc2_app_kit::NSWindow,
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
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
        unsafe { set_wide_color_layer(layer, color_space); }
    });
}

/// # Safety
/// `layer` must be a live `CAMetalLayer` accessed on the AppKit main thread.
unsafe fn set_wide_color_layer(layer: &AnyObject, color_space: rune_gpu::SurfaceColorSpace) {
    // Compact 10-bit extended-range formats (`MTLPixelFormatBGR10_XR` = 554 and
    // `MTLPixelFormatBGR10_XR_sRGB` = 555) always store extended-sRGB gamma-encoded pixels.
    const MTL_PIXEL_FORMAT_BGR10_XR: usize = 554;
    const MTL_PIXEL_FORMAT_BGR10_XR_SRGB: usize = 555;
    // SAFETY: caller guarantees `layer` is a live `CAMetalLayer` on the main thread.
    unsafe {
        let pixel_format: usize = msg_send![layer, pixelFormat];
        let is_xr = matches!(pixel_format, MTL_PIXEL_FORMAT_BGR10_XR | MTL_PIXEL_FORMAT_BGR10_XR_SRGB);
        let ext = if is_xr || color_space == rune_gpu::SurfaceColorSpace::ExtendedSrgb {
            CGColorSpace::extended_srgb()
        } else {
            CGColorSpace::extended_linear_srgb()
        };
        let (): () = msg_send![layer, setWantsExtendedDynamicRangeContent: YES];
        if let Some(ext) = ext {
            let (): () = msg_send![layer, setColorspace: ext.as_ptr()];
        }
    }
}

/// Whether this Mac exposes at least one Metal device.
///
/// Checks `MTLCopyAllDevices()` first (matching how `rune-gpu` and `wgpu-hal` enumerate Metal
/// adapters without paying `MTLCreateSystemDefaultDevice`'s extra window-server query on Macs
/// with a GPU), then falls back to `MTLCreateSystemDefaultDevice()`.
pub(crate) fn has_metal_device() -> bool {
    !copy_all_devices().is_empty() || create_system_default_device().is_some()
}

/// # Safety
/// `layer` must be a live `CALayer` accessed on the AppKit main thread.
unsafe fn set_layer_contents_gravity_rune(layer: &AnyObject, anchor: crate::ResizeAnchor) {
    // SAFETY: caller guarantees `layer` is a live `CALayer` on the main thread.
    unsafe {
        let flipped: BOOL = msg_send![layer, contentsAreFlipped];
        let gravity = anchor_gravity(anchor, from_objc_bool(flipped));
        if !gravity.is_null() {
            let (): () = msg_send![layer, setContentsGravity: gravity];
        }
    }
}

/// Updates `CALayer.contentsGravity` on `layer` to match `anchor`, accounting for flipped
/// ancestor geometry (such as winit's `isFlipped` content view).
///
/// # Safety
/// `layer` must be a live `CALayer` accessed on the AppKit main thread.
// TODO(rune-objc): take `&AnyObject` directly once `platform/cpu_frames/macos.rs` drops `as_objc2_object`.
pub(crate) unsafe fn set_layer_contents_gravity(
    layer: &objc2::runtime::AnyObject,
    anchor: crate::ResizeAnchor,
) {
    // SAFETY: both `AnyObject` types are align-1 opaque wrappers around `struct objc_object`.
    let layer = unsafe { &*ptr::from_ref(layer).cast::<AnyObject>() };
    // SAFETY: forwarded from caller.
    unsafe { set_layer_contents_gravity_rune(layer, anchor) };
}

/// # Safety
/// `layer` must be a live `CALayer` accessed on the AppKit main thread.
unsafe fn disable_layer_actions_rune(layer: &AnyObject) {
    let Some(null_cls) = lookup_class(c"NSNull") else { return };
    // SAFETY: caller guarantees `layer` is a live `CALayer` on the main thread; `+[NSNull null]`
    // returns the process-lifetime `NSNull` singleton.
    unsafe {
        let null: *const AnyObject = msg_send![null_cls, null];
        if !null.is_null() {
            let key_strs = [
                "contentsScale", "bounds", "position", "contents", "contentsGravity",
            ]
            .map(NSString::from_str);
            let keys = key_strs.each_ref().map(NSString::as_objc_ptr);
            let actions = NSDictionary::from_pairs(&keys, &[null; 5]);
            let (): () = msg_send![layer, setActions: actions.as_ptr()];
        }
    }
}

/// Disables Core Animation's implicit 0.25 s animations for scale, geometry, gravity, and
/// `contents` swaps on `layer`.
///
/// # Safety
/// `layer` must be a live `CALayer` accessed on the AppKit main thread.
// TODO(rune-objc): take `&AnyObject` directly once `platform/cpu_frames/macos.rs` drops `as_objc2_object`.
pub(crate) unsafe fn disable_layer_actions(layer: &objc2::runtime::AnyObject) {
    // SAFETY: both `AnyObject` types are align-1 opaque wrappers around `struct objc_object`.
    let layer = unsafe { &*ptr::from_ref(layer).cast::<AnyObject>() };
    // SAFETY: forwarded from caller.
    unsafe { disable_layer_actions_rune(layer) };
}

/// Updates `CAMetalLayer.contentsGravity` on a live surface to match `anchor`.
pub(crate) fn set_contents_gravity(surface: &rune_gpu::Surface, anchor: crate::ResizeAnchor) {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
        unsafe { set_layer_contents_gravity_rune(layer, anchor); }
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
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
        unsafe {
            set_layer_contents_gravity_rune(layer, anchor);
            disable_layer_actions_rune(layer);
            let (): () = msg_send![layer, setZPosition: crate::system_material::CONTENT_LAYER_Z_POSITION];
            if let Some(space) = wide_color_space {
                set_wide_color_layer(layer, space);
                return;
            }
            match color_space {
                crate::MacColorSpace::Srgb => {
                    if let Some(srgb) = CGColorSpace::srgb() {
                        let (): () = msg_send![layer, setColorspace: srgb.as_ptr()];
                    }
                }
                crate::MacColorSpace::Unmanaged => {
                    let nil: CGColorSpaceRef = ptr::null();
                    let (): () = msg_send![layer, setColorspace: nil];
                }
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
    let size = CGSize::new(f64::from(width.max(1)), f64::from(height.max(1)));
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
        unsafe { let (): () = msg_send![layer, setDrawableSize: size]; }
    });
}

/// Matches the Metal layer's `contentsScale` to `scale` right away, closing the gap between a
/// display-crossing `Moved`/`ScaleFactorChanged` surface resize and AppKit updating the backing
/// view's root layer.
pub(crate) fn sync_contents_scale(surface: &rune_gpu::Surface, scale: f32) {
    let scale = f64::from(scale);
    if !(scale.is_finite() && scale > 0.0) { return; }
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` on the main thread under wgpu's lock.
        unsafe {
            let current: f64 = msg_send![layer, contentsScale];
            if (current - scale).abs() > f64::EPSILON {
                let (): () = msg_send![layer, setContentsScale: scale];
            }
        }
    });
}

/// Whether none of `window` is on screen: covered, or its displays asleep. AppKit keeps the
/// state from the window server's notifications, so reading it costs one message send. wgpu
/// declines a drawable on the same check.
pub(crate) fn window_occluded(window: &winit::window::Window) -> bool {
    super::geometry::rune_ns_window(window).is_some_and(|window| occlusion_hidden_rune(&window))
}

/// Whether wgpu will decline this surface a drawable as occluded. It reads the window hosting
/// the layer: the first delegate up the layer tree is the backing view, and its window's
/// occlusion state is checked before `nextDrawable`. Asking wgpu anyway costs a texture id that
/// wgpu-core 30.0.1 never frees, so `acquire` asks this first.
pub(crate) fn surface_occluded(surface: &rune_gpu::Surface<'_>) -> bool {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: only reads the layer wgpu presents into, a CALayer, under wgpu's own lock.
        unsafe { layer_occluded_rune(layer) }
    })
    .unwrap_or(false)
}

/// # Safety
/// `layer` is a CALayer.
unsafe fn layer_occluded_rune(layer: &AnyObject) -> bool {
    let mut current: *const AnyObject = ptr::from_ref(layer);
    // SAFETY: CALayer and NSView property reads, each sent only to an object that responds to it;
    // each pointer is live while its layer is.
    unsafe {
        while let Some(layer) = current.as_ref() {
            let delegate: *const AnyObject = msg_send![layer, delegate];
            if let Some(delegate) = delegate.as_ref() && responds(delegate, sel!(window)) {
                let window: *const AnyObject = msg_send![delegate, window];
                let Some(window) = window.as_ref() else { return false };
                if !responds(window, sel!(occlusionState)) { return false }
                let state: usize = msg_send![window, occlusionState];
                return state & OCCLUSION_VISIBLE == 0;
            }
            current = msg_send![layer, superlayer];
        }
    }
    false
}

/// `surface_occluded` for a layer: the same walk as wgpu-hal's `hosting_window`, except that a
/// delegate without a `window` (not a view) is passed over rather than sent one, and a window
/// without an `occlusionState` reads as on screen.
///
/// # Safety
/// `layer` is a CALayer.
// TODO(rune-objc): take `&AnyObject` directly once `surface_tests.rs` and `occluded_surface_tests.rs` drop casts.
#[cfg(test)]
pub(crate) unsafe fn layer_occluded(layer: &objc2::runtime::AnyObject) -> bool {
    // SAFETY: both `AnyObject` types are align-1 opaque wrappers around `struct objc_object`.
    let layer = unsafe { &*ptr::from_ref(layer).cast::<AnyObject>() };
    // SAFETY: forwarded from caller.
    unsafe { layer_occluded_rune(layer) }
}

/// Whether `object` answers `selector`, so sending it can't raise an unrecognized-selector
/// exception.
fn responds(object: &AnyObject, selector: Sel) -> bool {
    // SAFETY: every object a layer tree hands out is an NSObject, which answers `respondsToSelector:`.
    let ok: BOOL = unsafe { msg_send![object, respondsToSelector: selector] };
    from_objc_bool(ok)
}

const OCCLUSION_VISIBLE: usize = 1 << 1;

/// The window `PresumeShown` puts in front of a layer: always on screen.
fn shown_window_class() -> Option<&'static Class> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let ns_object = lookup_class(c"NSObject")?;
    unsafe extern "C-unwind" fn window(this: *mut AnyObject, _: Sel) -> *mut AnyObject { this }
    unsafe extern "C-unwind" fn occlusion_state(_: *mut AnyObject, _: Sel) -> usize {
        OCCLUSION_VISIBLE
    }
    unsafe extern "C-unwind" fn action_for_layer(
        _: *mut AnyObject,
        _: Sel,
        _: *const AnyObject,
        _: *const AnyObject,
    ) -> *const AnyObject {
        let Some(null) = lookup_class(c"NSNull") else { return ptr::null() };
        // SAFETY: `NSNull` is a Foundation class whose `+null` returns the process-lifetime singleton pointer.
        unsafe { msg_send![null, null] }
    }
    Some(register_once(&CLASS, ns_object, c"RuneShownWindow", |builder| {
        // SAFETY: method signatures match `NSView.window` (`@@:`), `NSWindow.occlusionState`
        // (`Q@:`), and `CALayerDelegate.actionForLayer:forKey:` (`@@:@@`).
        unsafe {
            let win_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
                Imp,
            >(window);
            let occ_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> usize,
                Imp,
            >(occlusion_state);
            let act_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *const AnyObject,
                    *const AnyObject,
                ) -> *const AnyObject,
                Imp,
            >(action_for_layer);
            let _ = builder.add_method(sel!(window), win_imp, c"@@:");
            let _ = builder.add_method(sel!(occlusionState), occ_imp, c"Q@:");
            let _ = builder.add_method(sel!(actionForLayer:forKey:), act_imp, c"@@:@@");
        }
    }))
}

/// While alive, a surface's window reads as on screen to wgpu's occlusion check and
/// `surface_occluded`: the layer's delegate, the first up the tree, is a stand-in that is its own
/// visible window. For a window's first frame, drawn while AppKit orders the window in and before
/// the window server reports it visible. A new layer's drawables are all free, so `nextDrawable`
/// can't stall the way it does for a covered window with frames still queued.
pub(crate) struct PresumeShown {
    layer: Retained<AnyObject>,
    previous: Option<Retained<AnyObject>>,
    _stand_in: Retained<AnyObject>,
}

impl PresumeShown {
    /// `None` off Metal.
    pub(crate) fn new(surface: &rune_gpu::Surface<'_>) -> Option<PresumeShown> {
        // The layer is retained here and the lock released, so wgpu can take it to acquire. Only
        // messages every CALayer answers are sent to it.
        let layer = crate::gpu::with_layer(surface, |layer| {
            // SAFETY: `layer` is a live `CAMetalLayer` borrowed for the closure duration.
            unsafe { Retained::retain_raw(ptr::from_ref(layer).cast_mut()) }
        })
        .flatten()?;
        let cls = shown_window_class()?;
        // SAFETY: CALayer delegate reads and writes on the main thread (window creation);
        // `delegate` returns `+0` and `+[RuneShownWindow new]` returns `+1`.
        unsafe {
            let prev_raw: *mut AnyObject = msg_send![&*layer, delegate];
            let previous = Retained::retain_raw(prev_raw);
            let stand_in_raw: *mut AnyObject = msg_send![cls, new];
            let stand_in = Retained::from_retained(stand_in_raw)?;
            let (): () = msg_send![&*layer, setDelegate: stand_in.as_ptr()];
            Some(PresumeShown { layer, previous, _stand_in: stand_in })
        }
    }
}

impl Drop for PresumeShown {
    fn drop(&mut self) {
        let prev = self.previous.as_deref().map_or(ptr::null(), ptr::from_ref);
        // SAFETY: as in `new`; restores the delegate the layer had (or `nil`).
        unsafe { let (): () = msg_send![&*self.layer, setDelegate: prev]; }
    }
}

fn occlusion_hidden_rune(window: &NSWindow) -> bool {
    // SAFETY: a property read on the main thread.
    let state: usize = unsafe { msg_send![window, occlusionState] };
    state & OCCLUSION_VISIBLE == 0
}

// TODO(rune-objc): take `&NSWindow` directly once `platform/macos.rs` migrates.
pub(super) fn occlusion_hidden(window: &objc2_app_kit::NSWindow) -> bool {
    // SAFETY: both `NSWindow` wrappers are align-1 opaque ZSTs.
    let window = unsafe { &*ptr::from_ref(window).cast::<NSWindow>() };
    occlusion_hidden_rune(window)
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;
