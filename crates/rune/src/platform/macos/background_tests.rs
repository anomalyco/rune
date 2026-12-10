use super::*;
use crate::{Color, Env, Runtime, el};

fn assert_srgb_close(actual: [f32; 4], expected: [f32; 4]) {
    for i in 0..4 {
        assert!(
            (actual[i] - expected[i]).abs() < 1e-5,
            "channel {i}: actual={} expected={} (full actual={actual:?} expected={expected:?})",
            actual[i],
            expected[i],
        );
    }
}

fn opaque_input(clear_color: [f32; 4], srgb_blend: bool) -> WindowBackgroundInput {
    WindowBackgroundInput {
        options_transparent: false,
        runtime_transparent: false,
        is_panel: false,
        has_native_materials: false,
        has_root: true,
        clear_color,
        srgb_blend,
        wide_color: false,
    }
}

#[test]
fn clear_color_to_srgb_matches_runtime_clear_color_in_both_blend_modes() {
    let dark = crate::color::hex("#121212").unwrap();
    let slate = crate::color::hex("#1a2332").unwrap();
    let mid = crate::color::hex("#808080").unwrap();

    for (fill, expected) in [
        (dark, [18.0 / 255.0, 18.0 / 255.0, 18.0 / 255.0, 1.0]),
        (slate, [0x1a as f32 / 255.0, 0x23 as f32 / 255.0, 0x32 as f32 / 255.0, 1.0]),
        (mid, [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 1.0]),
        (Color::BLACK, [0.0, 0.0, 0.0, 1.0]),
        (Color::WHITE, [1.0, 1.0, 1.0, 1.0]),
    ] {
        let mut rt = Runtime::new(
            fill,
            |c: &Color, _| el().w_full().h_full().fill(*c),
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        // Default `srgb_blend == true`: `clear_color()` is already sRGB-encoded (must not double-encode).
        assert!(rt.srgb_blend());
        let from_srgb = clear_color_to_srgb(rt.clear_color(), rt.srgb_blend(), false);
        assert_srgb_close(from_srgb, expected);

        // Linear-light `srgb_blend == false`: `clear_color()` is linear and must encode once into sRGB.
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        assert!(!rt.srgb_blend());
        let from_linear = clear_color_to_srgb(rt.clear_color(), rt.srgb_blend(), false);
        assert_srgb_close(from_linear, expected);
        assert_srgb_close(from_srgb, from_linear);
    }
}

#[test]
fn clear_color_to_srgb_sanitizes_non_finite_negative_zero_and_clamps_sdr_only() {
    let sanitized = clear_color_to_srgb([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0], true, false);
    assert_eq!(sanitized, [0.0, 0.0, 0.0, 1.0]);

    let neg_zero = clear_color_to_srgb([-0.0, -0.0, -0.0, 1.0], false, false);
    assert_eq!(neg_zero.map(f32::to_bits), [0.0f32, 0.0, 0.0, 1.0].map(f32::to_bits));

    // Out-of-gamut P3 linear channels clamp on SDR targets and preserve extended sRGB on wide-color targets.
    let sdr = clear_color_to_srgb([1.25, -0.1, 0.5, 1.0], false, false);
    assert_eq!(sdr[0], 1.0);
    assert_eq!(sdr[1], 0.0);
    assert_eq!(sdr[3], 1.0);

    let wide = clear_color_to_srgb([1.25, -0.1, 0.5, 1.0], false, true);
    assert!(wide[0] > 1.0, "wide color preserves >1.0 channel: {wide:?}");
    assert!(wide[1] < 0.0, "wide color preserves <0.0 channel: {wide:?}");
    assert_eq!(wide[3], 1.0);
}

#[test]
fn sync_deduplicates_steady_state_frames_and_tracks_theme_switches() {
    let mut sync = WindowBackgroundSync::default();
    let dark = crate::color::hex("#121212").unwrap();
    let dark_linear = [dark.r, dark.g, dark.b, 1.0];
    let dark_srgb = [
        crate::color::extended_srgb_encode(dark.r),
        crate::color::extended_srgb_encode(dark.g),
        crate::color::extended_srgb_encode(dark.b),
        1.0,
    ];
    let light_srgb = [1.0, 1.0, 1.0, 1.0];

    // Before first tree build: emit nothing and do not poison cache.
    let mut unbuilt = opaque_input([0.0, 0.0, 0.0, 1.0], true);
    unbuilt.has_root = false;
    assert_eq!(sync.next_opaque_srgb(unbuilt), None);

    // First built dark frame writes once.
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark_srgb, true)), Some(dark_srgb));

    // Steady-state unchanged frames produce zero writes.
    for _ in 0..100 {
        assert_eq!(sync.next_opaque_srgb(opaque_input(dark_srgb, true)), None);
    }

    // Switching srgb_blend with the same logical color resolves bit-identically -> zero writes.
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark_linear, false)), None);

    // Dark -> Light theme switch writes once, then settles.
    assert_eq!(sync.next_opaque_srgb(opaque_input(light_srgb, true)), Some(light_srgb));
    assert_eq!(sync.next_opaque_srgb(opaque_input(light_srgb, true)), None);

    // Light -> Dark switch writes once, then settles.
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark_srgb, true)), Some(dark_srgb));
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark_srgb, true)), None);
}

#[test]
fn sync_suppresses_and_resets_for_transparent_panel_and_native_materials_then_reapplies_on_opaque() {
    let mut sync = WindowBackgroundSync::default();
    let dark = [18.0 / 255.0, 18.0 / 255.0, 18.0 / 255.0, 1.0];

    // Start opaque dark.
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), Some(dark));
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), None);

    // Transition to transparent (options_transparent): must suppress and reset cache.
    let mut transp = opaque_input([0.0, 0.0, 0.0, 0.0], true);
    transp.options_transparent = true;
    transp.runtime_transparent = true;
    assert_eq!(sync.next_opaque_srgb(transp), None);

    // Even if clear_color has alpha 1.0 while options_transparent is true (e.g. fallback),
    // transparent NSWindow must never be overwritten.
    let mut transp_fallback = opaque_input(dark, true);
    transp_fallback.options_transparent = true;
    assert_eq!(sync.next_opaque_srgb(transp_fallback), None);

    // Returning to opaque with the exact same dark color MUST re-apply (overwriting winit's
    // `NSColor.windowBackgroundColor`).
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), Some(dark));
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), None);

    // Native SystemMaterial / glass / vibrancy active: suppresses and resets cache.
    let mut glass = opaque_input(dark, true);
    glass.has_native_materials = true;
    assert_eq!(sync.next_opaque_srgb(glass), None);
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), Some(dark));

    // Adopted NSPanel (overlay / launcher panel): suppresses and resets cache.
    let mut panel = opaque_input(dark, true);
    panel.is_panel = true;
    assert_eq!(sync.next_opaque_srgb(panel), None);
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), Some(dark));

    // Non-opaque clear_color alpha (< 1.0 or NaN): suppresses and resets cache.
    assert_eq!(sync.next_opaque_srgb(opaque_input([0.0, 0.0, 0.0, 0.0], true)), None);
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), Some(dark));
    assert_eq!(sync.next_opaque_srgb(opaque_input([0.0, 0.0, 0.0, f32::NAN], true)), None);
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), Some(dark));

    // Explicit reset (e.g. failed transparency reconfigure rollback) forces re-apply.
    sync.reset();
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), Some(dark));
    assert_eq!(sync.next_opaque_srgb(opaque_input(dark, true)), None);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_target_seam_sets_srgb_nscolor_only_when_window_is_opaque() {
    use std::cell::{Cell, RefCell};
    use objc2::rc::Retained;
    use objc2_app_kit::{NSColor, NSColorSpace};

    struct FakeWindow {
        opaque: Cell<bool>,
        color: RefCell<Option<Retained<NSColor>>>,
        calls: Cell<usize>,
    }

    impl native::BackgroundColorTarget for FakeWindow {
        fn is_opaque(&self) -> bool {
            self.opaque.get()
        }

        fn set_background_color(&self, color: &NSColor) {
            self.calls.set(self.calls.get() + 1);
            *self.color.borrow_mut() = Some(objc2::Message::retain(color));
        }
    }

    let win = FakeWindow {
        opaque: Cell::new(true),
        color: RefCell::new(None),
        calls: Cell::new(0),
    };

    // Opaque window receives exact sRGB dark color in an sRGB color space
    // (AppKit uses extendedSRGBColorSpace on modern macOS SDKs).
    let dark = [18.0 / 255.0, 18.0 / 255.0, 18.0 / 255.0, 1.0];
    assert!(native::apply_opaque_srgb_to(&win, dark));
    assert_eq!(win.calls.get(), 1);
    {
        let applied = win.color.borrow();
        let applied = applied.as_deref().expect("opaque window must receive NSColor");
        let space = applied.colorSpace();
        assert!(
            space == NSColorSpace::sRGBColorSpace()
                || space == NSColorSpace::extendedSRGBColorSpace(),
            "expected sRGB or extended sRGB color space",
        );
        assert!((applied.redComponent() - f64::from(dark[0])).abs() < 1e-6);
        assert!((applied.greenComponent() - f64::from(dark[1])).abs() < 1e-6);
        assert!((applied.blueComponent() - f64::from(dark[2])).abs() < 1e-6);
        assert!((applied.alphaComponent() - 1.0).abs() < 1e-6);
    }

    // Extended sRGB (wide color) preserves extendedSRGBColorSpace.
    let wide = [1.2, -0.05, 0.25, 1.0];
    assert!(native::apply_opaque_srgb_to(&win, wide));
    assert_eq!(win.calls.get(), 2);
    {
        let applied = win.color.borrow();
        let applied = applied.as_deref().expect("wide-color opaque window must receive NSColor");
        assert_eq!(applied.colorSpace(), NSColorSpace::extendedSRGBColorSpace());
        assert!((applied.redComponent() - f64::from(wide[0])).abs() < 1e-6);
        assert!((applied.greenComponent() - f64::from(wide[1])).abs() < 1e-6);
        assert!((applied.blueComponent() - f64::from(wide[2])).abs() < 1e-6);
    }

    // Non-opaque window skips `setBackgroundColor:` completely, preserving `clearColor()`.
    win.opaque.set(false);
    assert!(!native::apply_opaque_srgb_to(&win, [1.0, 1.0, 1.0, 1.0]));
    assert_eq!(win.calls.get(), 2);
}
