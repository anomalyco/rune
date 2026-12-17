//! AppKit class lookups and material view construction for [`super::Materials`].

use std::ptr;

use super::Slot;
#[cfg(feature = "macos-backdrop")]
use crate::system_material::BackdropConfig;
use crate::system_material::MaterialModeExt as _;
use crate::system_material::{MaterialParams, Mode, SystemMaterial, visual_effect_config};
use rune_objc::{AnyObject, CGPoint, CGRect, CGSize, Class, Retained, YES, lookup_class, msg_send};

#[doc(hidden)] pub fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
}

/// Cached lookup of AppKit's `NSGlassEffectView` class (present on macOS 26+).
#[doc(hidden)] pub fn glass_effect_class() -> Option<&'static Class> {
    static CLASS: std::sync::OnceLock<Option<&'static Class>> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| lookup_class(c"NSGlassEffectView"))
}

/// Returns `(base_available, tone_filters_available)` for opt-in `SystemMaterial::Backdrop`.
#[cfg(feature = "macos-backdrop")]
#[doc(hidden)] pub fn backdrop_availability_runtime() -> (bool, bool) {
    super::backdrop::availability()
}

/// Default builds omit private QuartzCore backdrop classes completely.
#[cfg(not(feature = "macos-backdrop"))]
#[doc(hidden)] pub fn backdrop_availability_runtime() -> (bool, bool) {
    (false, false)
}

/// macOS-specific resolution helpers for [`Mode`], kept as an extension trait (matching
/// `MaterialModeExt`) so this module needs no inherent `impl Mode` (`E0116`). Scoped to
/// `crate::system_material` so `macos` can re-export it under `#[cfg(test)]` for `resolve`.
#[doc(hidden)] pub trait MacosMaterialModeExt {
    /// The material actually shown for default params: `Glass` falls back to the popover effect
    /// view before macOS 26 and in legacy mode; `Backdrop` falls back to `Popover` unless
    /// `macos-backdrop` is compiled in, enabled, and available at runtime; `Popover` and
    /// `Sidebar` stay as requested.
    #[cfg(any(test, feature = "test-hooks"))]
    fn resolve(self, _material: SystemMaterial) -> SystemMaterial
    where
        Self: Sized,
    {
        unreachable!("test-only hook")
    }

    /// Resolves the native material for a specific draw `(material, params)`, taking both
    /// tone-filter availability and any runtime failure latch into account.
    fn resolve_draw(
        self,
        material: SystemMaterial,
        params: MaterialParams,
        backdrop_failed: bool,
    ) -> SystemMaterial;
}

impl MacosMaterialModeExt for Mode {
    #[cfg(any(test, feature = "test-hooks"))]
    fn resolve(self, material: SystemMaterial) -> SystemMaterial {
        self.resolve_with(
            material,
            glass_effect_class().is_some(),
            backdrop_availability_runtime().0,
        )
    }

    fn resolve_draw(
        self,
        material: SystemMaterial,
        params: MaterialParams,
        backdrop_failed: bool,
    ) -> SystemMaterial {
        let (has_backdrop, has_backdrop_tone) = if backdrop_failed {
            (false, false)
        } else {
            backdrop_availability_runtime()
        };
        self.resolve_draw_with(
            material,
            params,
            glass_effect_class().is_some(),
            has_backdrop,
            has_backdrop_tone,
        )
    }
}

/// A transparent material view in `host` with default parameters (used by tests).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn make_view(
    material: SystemMaterial,
    host: &AnyObject,
) -> Option<Slot> {
    make_view_with_params(material, MaterialParams::new(), host)
}

/// A transparent material view in `host`, validating initial `Backdrop` filters before attaching
/// the view to `host`.
#[doc(hidden)] pub fn make_view_with_params(
    material: SystemMaterial,
    params: MaterialParams,
    host: &AnyObject,
) -> Option<Slot> {
    if material == SystemMaterial::Backdrop {
        #[cfg(feature = "macos-backdrop")]
        return super::backdrop::make_view(host, BackdropConfig::from_params(params));
        #[cfg(not(feature = "macos-backdrop"))]
        {
            let _ = params;
            return None;
        }
    }
    let glass = material == SystemMaterial::Glass;
    let class = if glass { glass_effect_class() } else { lookup_class(c"NSVisualEffectView") }?;
    // SAFETY: AppKit initializers and setters on the main thread; the view is retained by its slot.
    let (view, ve_config) = unsafe {
        let alloc: *mut AnyObject = msg_send![class, alloc];
        let view: *mut AnyObject = msg_send![alloc, initWithFrame: rect(0.0, 0.0, 0.0, 0.0)];
        let view = Retained::from_retained(view)?;
        let (): () = msg_send![&*view, setWantsLayer: YES];
        let ve_config = if glass {
            // NSGlassEffectViewStyleRegular.
            let (): () = msg_send![&*view, setStyle: 0isize];
            None
        } else {
            let config = visual_effect_config(material, MaterialParams::new());
            let (ve_material, blending, state) = config;
            let (): () = msg_send![&*view, setMaterial: ve_material];
            let (): () = msg_send![&*view, setBlendingMode: blending];
            let (): () = msg_send![&*view, setState: state];
            let layer: *mut AnyObject = msg_send![&*view, layer];
            if let Some(layer) = layer.as_ref() {
                let (): () = msg_send![layer, setMasksToBounds: YES];
            }
            Some(config)
        };
        // Built visible at zero alpha: AppKit skips a hidden glass view's backdrop layers until
        // its first visible frame, which then shows unrefracted.
        let (): () = msg_send![&*view, setAlphaValue: 0.0f64];
        let (): () = msg_send![host, addSubview: view.as_ptr()];
        let (): () = msg_send![&*view, displayIfNeeded];
        (view, ve_config)
    };
    Some(Slot {
        view,
        material,
        glass,
        owner: None,
        shape: None,
        shown: None,
        ve_config,
        fade: None,
        backdrop: None,
        backdrop_cutout_digest: 0,
    })
}

/// Retains winit's content `NSView` as `AnyObject`.
#[doc(hidden)] pub fn retain_content_view(
    window: &winit::window::Window,
) -> Option<Retained<AnyObject>> {
    let view = crate::platform::macos::content_view(window)?;
    // SAFETY: `NSView` is an Objective-C object; `cast` preserves the `+1` retain count.
    Some(unsafe { view.cast::<AnyObject>() })
}

/// The surface's CAMetalLayer, when it is one on Metal.
#[doc(hidden)] pub fn metal_layer(surface: &rune_gpu::Surface<'_>) -> Option<Retained<AnyObject>> {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` borrowed for the closure duration.
        unsafe { Retained::retain_raw(ptr::from_ref(layer).cast_mut()) }
    })
    .flatten()
}
