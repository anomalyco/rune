//! Synchronizes an opaque macOS `NSWindow`'s `backgroundColor` to the runtime's root clear color
//! so newly exposed bands during zoom or live resize match the painted surface instead of flashing
//! AppKit's default light `windowBackgroundColor`.

/// Sanitizes a single color channel, optionally sRGB-encoding linear-light input and clamping to
/// SDR `[0.0, 1.0]`. Non-finite channels sanitize to `0.0`, and `-0.0` normalizes to `+0.0` for
/// stable equality and bit comparison.
#[inline]
fn sanitize_channel(raw: f32, encode: bool, clamp_sdr: bool) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    let encoded = if encode {
        crate::color::extended_srgb_encode(raw)
    } else {
        raw
    };
    if !encoded.is_finite() {
        return 0.0;
    }
    let clamped = if clamp_sdr { encoded.clamp(0.0, 1.0) } else { encoded };
    if clamped == 0.0 { 0.0 } else { clamped }
}

/// Converts a runtime clear color (`RuntimeCore::clear_color()`) into encoded `[r, g, b, 1.0]`
/// channels for `NSWindow::setBackgroundColor:` (`NSColor::colorWithSRGBRed_green_blue_alpha` for
/// managed sRGB / extended sRGB, or `NSColor::colorWithDeviceRed_green_blue_alpha` for unmanaged
/// SDR).
///
/// - When `srgb_blend` is `true` (the default non-sRGB target), `clear_color()` is already
///   sRGB-encoded via `extended_srgb_encode`.
/// - When `srgb_blend` is `false` (linear-light `*Srgb` target), `clear_color()` is linear and is
///   encoded once into sRGB here so dark fills match the presented framebuffer instead of turning
///   near-black.
/// - Non-wide-color surfaces clamp RGB to `[0.0, 1.0]`, matching an 8-bit SDR swap chain and
///   keeping managed `NSColor` in `sRGBColorSpace`; wide-color surfaces preserve finite
///   extended-sRGB values outside `[0.0, 1.0]`.
/// - Non-finite channels sanitize to `0.0`, and `-0.0` normalizes to `+0.0` for stable bit
///   comparison.
pub(crate) fn clear_color_to_srgb(clear: [f32; 4], srgb_blend: bool, wide_color: bool) -> [f32; 4] {
    let encode = !srgb_blend;
    let clamp_sdr = !wide_color;
    [
        sanitize_channel(clear[0], encode, clamp_sdr),
        sanitize_channel(clear[1], encode, clamp_sdr),
        sanitize_channel(clear[2], encode, clamp_sdr),
        1.0,
    ]
}

/// Converts a linear-light [`crate::Color`] into encoded straight-alpha `[r, g, b, a]` channels
/// for AppKit / Core Animation (`NSColor::colorWithSRGBRed_green_blue_alpha` for managed sRGB /
/// extended sRGB, or `NSColor::colorWithDeviceRed_green_blue_alpha` for unmanaged SDR).
///
/// - Encodes RGB channels with [`crate::color::extended_srgb_encode`], matching GPU fallback
///   [`crate::Color::premul_srgb`].
/// - Non-wide-color surfaces clamp RGB to `[0.0, 1.0]`, matching an 8-bit SDR swap chain;
///   wide-color surfaces preserve finite extended-sRGB values outside `[0.0, 1.0]` (such as
///   Display P3).
/// - Straight alpha stays unencoded and clamped to `[0.0, 1.0]`.
/// - Non-finite (`NaN` / `±INFINITY`) channels sanitize to `0.0`, and `-0.0` normalizes to
///   `+0.0` so resolved values compare cleanly without `NaN != NaN` churn.
pub(crate) fn linear_color_to_srgb(color: crate::Color, wide_color: bool) -> [f32; 4] {
    let clamp_sdr = !wide_color;
    [
        sanitize_channel(color.r, true, clamp_sdr),
        sanitize_channel(color.g, true, clamp_sdr),
        sanitize_channel(color.b, true, clamp_sdr),
        sanitize_channel(color.a, false, true),
    ]
}

/// Target `NSColor` color space for `NSWindow::setBackgroundColor:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackgroundColorSpace {
    /// Managed sRGB / extended sRGB (`NSColor::colorWithSRGBRed_green_blue_alpha`).
    Srgb,
    /// Unmanaged SDR device RGB (`NSColor::colorWithDeviceRed_green_blue_alpha`), matching
    /// `MacColorSpace::Unmanaged` (`CGColorSpace::new_device_rgb` on `CpuFirst` and an untagged
    /// `CAMetalLayer` on Display P3 monitors).
    DeviceRgb,
}

impl BackgroundColorSpace {
    /// Resolves the `NSColor` color space matching the window's `MacColorSpace` and wide-color
    /// surface configuration (mirroring `surface::apply_window_color_space_to`).
    #[inline]
    pub(crate) const fn resolve(color_space: crate::MacColorSpace, wide_color: bool) -> Self {
        if wide_color {
            return Self::Srgb;
        }
        match color_space {
            crate::MacColorSpace::Srgb => Self::Srgb,
            crate::MacColorSpace::Unmanaged => Self::DeviceRgb,
        }
    }
}

/// Resolved opaque `NSWindow.backgroundColor` payload ready for AppKit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowBackground {
    pub(crate) rgba: [f32; 4],
    pub(crate) space: BackgroundColorSpace,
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
    /// Configured macOS window presentation color space (`MacWindowOptions::color_space`).
    pub(crate) color_space: crate::MacColorSpace,
    /// Whether the surface is configured for wide color / extended sRGB.
    pub(crate) wide_color: bool,
}

/// Deduplicates `NSWindow::setBackgroundColor:` writes so steady-state frames with an unchanged
/// opaque clear color and color space execute zero Objective-C calls, while transparency, panel,
/// native material, and color-space transitions reset or invalidate the cache so returning to
/// opaque or switching managed ↔ unmanaged always re-applies cleanly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowBackgroundSync {
    last_bg: Option<([u32; 4], BackgroundColorSpace)>,
}

impl WindowBackgroundSync {
    /// Resets the cached color (for example after `winit::Window::set_transparent`, which
    /// overwrites `NSWindow.backgroundColor` with `clearColor` or `windowBackgroundColor`).
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.last_bg = None;
    }

    /// Evaluates `input` and returns `Some(WindowBackground)` only when the window is eligible
    /// for an opaque `NSWindow.backgroundColor` update and the resolved `(rgba, space)` differs
    /// from the last applied value.
    ///
    /// Returns `None` without modifying `NSWindow` when:
    /// - The window is transparent, an `NSPanel`, or hosting native material/glass views (also
    ///   clearing `last_bg` so returning to opaque always re-applies).
    /// - The clear color is not opaque (`clear_color[3] < 1.0` or non-finite).
    /// - The root view has not built yet (`!has_root`).
    /// - The resolved color and color space match `last_bg` (zero steady-state ObjC churn).
    pub(crate) fn next_opaque(&mut self, input: WindowBackgroundInput) -> Option<WindowBackground> {
        if input.options_transparent
            || input.runtime_transparent
            || input.is_panel
            || input.has_native_materials
            || !input.clear_color[3].is_finite()
            || input.clear_color[3] < 1.0
        {
            self.last_bg = None;
            return None;
        }
        if !input.has_root {
            return None;
        }
        let rgba = clear_color_to_srgb(input.clear_color, input.srgb_blend, input.wide_color);
        let space = BackgroundColorSpace::resolve(input.color_space, input.wide_color);
        let key = (rgba.map(f32::to_bits), space);
        if self.last_bg == Some(key) {
            return None;
        }
        self.last_bg = Some(key);
        Some(WindowBackground { rgba, space })
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod native {
    use std::ptr::NonNull;

    use objc2::rc::Retained;
    use objc2_app_kit::{NSColor, NSColorSpace, NSWindow};
    use objc2_core_foundation::{CFRetained, CGFloat};
    use objc2_core_graphics::{
        CGColor, CGColorSpace, kCGColorSpaceExtendedSRGB, kCGColorSpaceSRGB,
    };

    use super::{BackgroundColorSpace, WindowBackground};

    #[inline]
    fn has_extended_rgb(rgba: [f32; 4]) -> bool {
        rgba[..3].iter().any(|&c| !(0.0..=1.0).contains(&c))
    }

    /// Constructs an AppKit `NSColor` from encoded straight-alpha `[r, g, b, a]` channels in
    /// `space`:
    /// - `BackgroundColorSpace::Srgb` with out-of-`[0, 1]` RGB explicitly uses
    ///   `NSColorSpace::extendedSRGBColorSpace()` so Display P3 / wide-color channels stay
    ///   unclamped across macOS SDKs (including macOS 27, where
    ///   `colorWithSRGBRed:green:blue:alpha:` returns `sRGBColorSpace` and clamps on `.CGColor`).
    /// - `BackgroundColorSpace::Srgb` within `[0, 1]` uses `colorWithSRGBRed:green:blue:alpha:`.
    /// - `BackgroundColorSpace::DeviceRgb` uses `colorWithDeviceRed:green:blue:alpha:`.
    pub(super) fn ns_color(rgba: [f32; 4], space: BackgroundColorSpace) -> Retained<NSColor> {
        let comps: [CGFloat; 4] = rgba.map(|c| f64::from(c) as CGFloat);
        match space {
            BackgroundColorSpace::Srgb if has_extended_rgb(rgba) => {
                let cs = NSColorSpace::extendedSRGBColorSpace();
                // SAFETY: `comps` is a live 4-element `CGFloat` array matching
                // `extendedSRGBColorSpace` (3 color components + alpha = 4).
                unsafe {
                    NSColor::colorWithColorSpace_components_count(
                        &cs,
                        NonNull::from(&comps).cast::<CGFloat>(),
                        4,
                    )
                }
            }
            BackgroundColorSpace::Srgb => {
                NSColor::colorWithSRGBRed_green_blue_alpha(comps[0], comps[1], comps[2], comps[3])
            }
            BackgroundColorSpace::DeviceRgb => {
                NSColor::colorWithDeviceRed_green_blue_alpha(comps[0], comps[1], comps[2], comps[3])
            }
        }
    }

    /// Constructs a CoreGraphics `CGColor` directly from encoded straight-alpha `[r, g, b, a]`
    /// channels in `space`, bypassing `-[NSColor CGColor]` so `DeviceRgb` stays
    /// `kCGColorSpaceDeviceRGB` and extended-sRGB Display P3 channels stay unclamped in
    /// `kCGColorSpaceExtendedSRGB` across macOS SDKs.
    pub(crate) fn cg_color(
        rgba: [f32; 4],
        space: BackgroundColorSpace,
    ) -> Option<CFRetained<CGColor>> {
        let cs = match space {
            BackgroundColorSpace::DeviceRgb => CGColorSpace::new_device_rgb(),
            BackgroundColorSpace::Srgb if has_extended_rgb(rgba) => {
                // SAFETY: `kCGColorSpaceExtendedSRGB` is an immutable CoreGraphics static constant.
                CGColorSpace::with_name(Some(unsafe { kCGColorSpaceExtendedSRGB }))
            }
            BackgroundColorSpace::Srgb => {
                // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics static constant.
                CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
            }
        }?;
        let comps: [CGFloat; 4] = rgba.map(|c| f64::from(c) as CGFloat);
        // SAFETY: `comps` is a live 4-element `CGFloat` array matching the 3-channel RGB + alpha
        // layout of `cs`; `CGColorCreate` copies the components synchronously.
        unsafe { CGColor::new(Some(&cs), comps.as_ptr()) }
    }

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

    /// Applies an opaque `WindowBackground` to `target` when `target` is opaque.
    /// Returns `true` if `setBackgroundColor:` was invoked, or `false` if skipped because `target`
    /// is non-opaque.
    pub(super) fn apply_opaque_to(
        target: &impl BackgroundColorTarget,
        bg: WindowBackground,
    ) -> bool {
        if !target.is_opaque() {
            return false;
        }
        let color = ns_color(bg.rgba, bg.space);
        target.set_background_color(&color);
        true
    }

    /// Applies an opaque `WindowBackground` to `window`'s backing `NSWindow`.
    /// Returns `true` if `setBackgroundColor:` was invoked.
    pub(crate) fn apply_window_background(
        window: &winit::window::Window,
        bg: WindowBackground,
    ) -> bool {
        let Some(ns) = crate::platform::macos::ns_window(window) else {
            return false;
        };
        apply_opaque_to(&*ns, bg)
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::{apply_window_background, cg_color};

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
