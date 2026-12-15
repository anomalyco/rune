//! AppKit class lookups and material view construction for [`super::Materials`].

use super::Slot;
use crate::system_material::{MaterialParams, Mode, SystemMaterial, visual_effect_config};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};

pub(super) fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
}

/// Cached lookup of AppKit's `NSGlassEffectView` class (present on macOS 26+).
pub(super) fn glass_effect_class() -> Option<&'static AnyClass> {
    static CLASS: std::sync::OnceLock<Option<&'static AnyClass>> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| AnyClass::get(c"NSGlassEffectView"))
}

/// Whether opt-in `SystemMaterial::Backdrop` is enabled at compile time, not opted out via
/// `RUNE_MACOS_BACKDROP=off`, and backed by runtime QuartzCore classes.
#[cfg(feature = "macos-backdrop")]
pub(super) fn backdrop_available_runtime() -> bool {
    super::backdrop::is_available()
}

/// Default builds omit private QuartzCore backdrop classes completely.
#[cfg(not(feature = "macos-backdrop"))]
pub(super) fn backdrop_available_runtime() -> bool {
    false
}

impl Mode {
    /// The material actually shown: `Glass` falls back to the popover effect view before
    /// macOS 26 and in legacy mode; `Backdrop` falls back to `Popover` unless `macos-backdrop`
    /// is compiled in, enabled, and available at runtime; `Popover` and `Sidebar` stay as
    /// requested.
    pub(in crate::system_material) fn resolve(self, material: SystemMaterial) -> SystemMaterial {
        self.resolve_with(material, glass_effect_class().is_some(), backdrop_available_runtime())
    }
}

/// A transparent material view in `host`.
pub(in crate::system_material) fn make_view(material: SystemMaterial, host: &AnyObject) -> Option<Slot> {
    if material == SystemMaterial::Backdrop {
        #[cfg(feature = "macos-backdrop")]
        return super::backdrop::make_view(host);
        #[cfg(not(feature = "macos-backdrop"))]
        return None;
    }
    let glass = material == SystemMaterial::Glass;
    let class = if glass { glass_effect_class() } else { AnyClass::get(c"NSVisualEffectView") }?;
    // SAFETY: AppKit initializers and setters on the main thread; the view is retained by its slot.
    unsafe {
        let alloc: *mut AnyObject = msg_send![class, alloc];
        let view: *mut AnyObject = msg_send![alloc, initWithFrame: rect(0.0, 0.0, 0.0, 0.0)];
        let view = Retained::from_raw(view)?;
        let _: () = msg_send![&*view, setWantsLayer: true];
        let ve_config = if glass {
            // NSGlassEffectViewStyleRegular.
            let _: () = msg_send![&*view, setStyle: 0isize];
            None
        } else {
            let config = visual_effect_config(material, MaterialParams::new());
            let (ve_material, blending, state) = config;
            let _: () = msg_send![&*view, setMaterial: ve_material];
            let _: () = msg_send![&*view, setBlendingMode: blending];
            let _: () = msg_send![&*view, setState: state];
            let layer: *mut AnyObject = msg_send![&*view, layer];
            if let Some(layer) = layer.as_ref() { let _: () = msg_send![layer, setMasksToBounds: true]; }
            Some(config)
        };
        // Built visible at zero alpha: AppKit skips a hidden glass view's backdrop layers until
        // its first visible frame, which then shows unrefracted.
        let _: () = msg_send![&*view, setAlphaValue: 0.0f64];
        let _: () = msg_send![host, addSubview: &*view];
        let _: () = msg_send![&*view, displayIfNeeded];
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
}

/// Retains winit's content `NSView` as `AnyObject`.
pub(super) fn retain_content_view(window: &winit::window::Window) -> Option<Retained<AnyObject>> {
    let view = crate::platform::macos::content_view(window)?;
    // SAFETY: winit's content view outlives this retain, which only adds a reference.
    unsafe { Retained::retain(Retained::as_ptr(&view).cast::<AnyObject>().cast_mut()) }
}

/// The surface's CAMetalLayer, when it is one on Metal.
pub(super) fn metal_layer(surface: &wgpu::Surface<'_>) -> Option<Retained<AnyObject>> {
    crate::gpu::with_layer(surface, objc2::Message::retain)
}
