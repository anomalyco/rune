//! Synchronizes an opaque macOS `NSWindow`'s `backgroundColor` to the runtime's root clear color
//! so newly exposed bands during zoom or live resize match the painted surface instead of flashing
//! AppKit's default light `windowBackgroundColor`.

/// Converts a runtime clear color (`RuntimeCore::clear_color()`) into canonical sRGB `[r, g, b, 1.0]`
/// channels for `NSColor::colorWithSRGBRed_green_blue_alpha`.
///
/// - When `srgb_blend` is `true` (the default non-sRGB target), `clear_color()` is already
///   sRGB-encoded via `extended_srgb_encode`.
/// - When `srgb_blend` is `false` (linear-light `*Srgb` target), `clear_color()` is linear and is
///   encoded once into sRGB here so dark fills match the presented framebuffer instead of turning
///   near-black.
/// - Non-wide-color surfaces clamp RGB to `[0.0, 1.0]`, matching an 8-bit SDR swap chain and
///   keeping `NSColor` in `sRGBColorSpace`; wide-color surfaces preserve finite extended-sRGB
///   values outside `[0.0, 1.0]`.
/// - Non-finite channels sanitize to `0.0`, and `-0.0` normalizes to `+0.0` for stable bit
///   comparison.
pub(crate) fn clear_color_to_srgb(clear: [f32; 4], srgb_blend: bool, wide_color: bool) -> [f32; 4] {
    let channel = |raw: f32| -> f32 {
        if !raw.is_finite() {
            return 0.0;
        }
        let encoded = if srgb_blend {
            raw
        } else {
            crate::color::extended_srgb_encode(raw)
        };
        if !encoded.is_finite() {
            return 0.0;
        }
        let clamped = if wide_color { encoded } else { encoded.clamp(0.0, 1.0) };
        if clamped == 0.0 { 0.0 } else { clamped }
    };
    [channel(clear[0]), channel(clear[1]), channel(clear[2]), 1.0]
}

/// Inputs deciding whether an `NSWindow`'s `backgroundColor` should sync to `clear_color`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowBackgroundInput {
    /// Whether `WindowOptions::transparent` is enabled on the host.
    pub(crate) options_transparent: bool,
    /// Whether `RuntimeCore::transparent()` is currently active.
    pub(crate) runtime_transparent: bool,
    /// Whether the window is hosted inside an adopted `NSPanel` (overlay or launcher panel).
    pub(crate) is_panel: bool,
    /// Whether native macOS `SystemMaterial` views (`NSVisualEffectView` / `NSGlassEffectView`)
    /// are currently active on this window.
    pub(crate) has_native_materials: bool,
    /// Whether the runtime has built a root node (prevents syncing an unbuilt black fallback
    /// before the first view build runs).
    pub(crate) has_root: bool,
    /// Current `RuntimeCore::clear_color()`.
    pub(crate) clear_color: [f32; 4],
    /// Current `RuntimeCore::srgb_blend()`.
    pub(crate) srgb_blend: bool,
    /// Whether the surface is configured for wide color / extended sRGB.
    pub(crate) wide_color: bool,
}

/// Deduplicates `NSWindow::setBackgroundColor:` writes so steady-state frames with an unchanged
/// opaque clear color execute zero Objective-C calls, while transparency, panel, and native
/// material transitions reset the cache so returning to opaque always re-applies cleanly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowBackgroundSync {
    last_bg_rgba: Option<[u32; 4]>,
}

impl WindowBackgroundSync {
    /// Resets the cached color (for example after `winit::Window::set_transparent`, which
    /// overwrites `NSWindow.backgroundColor` with `clearColor` or `windowBackgroundColor`).
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.last_bg_rgba = None;
    }

    /// Evaluates `input` and returns `Some([r, g, b, 1.0])` (in sRGB) only when the window is
    /// eligible for an opaque `NSWindow.backgroundColor` update and the resolved color differs
    /// from the last applied value.
    ///
    /// Returns `None` without modifying `NSWindow` when:
    /// - The window is transparent, an `NSPanel`, or hosting native material/glass views (also
    ///   clearing `last_bg_rgba` so returning to opaque always re-applies).
    /// - The clear color is not opaque (`clear_color[3] < 1.0` or non-finite).
    /// - The root view has not built yet (`!has_root`).
    /// - The resolved sRGB color matches `last_bg_rgba` (zero steady-state ObjC churn).
    pub(crate) fn next_opaque_srgb(&mut self, input: WindowBackgroundInput) -> Option<[f32; 4]> {
        if input.options_transparent
            || input.runtime_transparent
            || input.is_panel
            || input.has_native_materials
            || !input.clear_color[3].is_finite()
            || input.clear_color[3] < 1.0
        {
            self.last_bg_rgba = None;
            return None;
        }
        if !input.has_root {
            return None;
        }
        let srgb = clear_color_to_srgb(input.clear_color, input.srgb_blend, input.wide_color);
        let bits = srgb.map(f32::to_bits);
        if self.last_bg_rgba == Some(bits) {
            return None;
        }
        self.last_bg_rgba = Some(bits);
        Some(srgb)
    }
}

#[cfg(target_os = "macos")]
mod native {
    use objc2_app_kit::{NSColor, NSWindow};
    use objc2_core_foundation::CGFloat;

    /// Small seam over `NSWindow` so macOS unit tests verify `NSWindow::setBackgroundColor:`
    /// and the `isOpaque` guard without opening a visible window.
    pub(super) trait BackgroundColorTarget {
        fn is_opaque(&self) -> bool;
        fn set_background_color(&self, color: &NSColor);
    }

    impl BackgroundColorTarget for NSWindow {
        fn is_opaque(&self) -> bool {
            self.isOpaque()
        }

        fn set_background_color(&self, color: &NSColor) {
            self.setBackgroundColor(Some(color));
        }
    }

    /// Applies an opaque sRGB `[r, g, b, a]` background color to `target` when `target` is opaque.
    /// Returns `true` if `setBackgroundColor:` was invoked, or `false` if skipped because `target`
    /// is non-opaque.
    pub(super) fn apply_opaque_srgb_to(target: &impl BackgroundColorTarget, srgb: [f32; 4]) -> bool {
        if !target.is_opaque() {
            return false;
        }
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(
            f64::from(srgb[0]) as CGFloat,
            f64::from(srgb[1]) as CGFloat,
            f64::from(srgb[2]) as CGFloat,
            f64::from(srgb[3]) as CGFloat,
        );
        target.set_background_color(&color);
        true
    }

    /// Applies an opaque sRGB `[r, g, b, a]` background color to `window`'s backing `NSWindow`.
    /// Returns `true` if `setBackgroundColor:` was invoked.
    pub(crate) fn apply_window_background_srgb(
        window: &winit::window::Window,
        srgb: [f32; 4],
    ) -> bool {
        let Some(ns) = crate::platform::macos::ns_window(window) else {
            return false;
        };
        apply_opaque_srgb_to(&*ns, srgb)
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::apply_window_background_srgb;

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
