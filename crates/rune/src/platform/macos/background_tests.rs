use super::*;
use crate::{Color, Env, MacColorSpace, Runtime, el};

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
        color_space: MacColorSpace::Srgb,
        wide_color: false,
    }
}

fn srgb_bg(rgba: [f32; 4]) -> WindowBackground {
    WindowBackground { rgba, space: BackgroundColorSpace::Srgb }
}

fn device_bg(rgba: [f32; 4]) -> WindowBackground {
    WindowBackground { rgba, space: BackgroundColorSpace::DeviceRgb }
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
fn linear_color_to_srgb_encodes_rgb_preserves_straight_alpha_wide_gamut_and_sanitizes() {
    // Mid-grey `#808080` is ~0.21586 in linear light and must encode back to ~128/255 (~0.502),
    // while straight alpha stays unencoded.
    let mid = Color::srgb(0x808080).alpha(0.64);
    assert!((mid.r - 0.21586).abs() < 1e-4, "Color::srgb stores linear RGB: {mid:?}");
    let expected_mid = [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 0.64];
    assert_srgb_close(linear_color_to_srgb(mid, false), expected_mid);
    assert_srgb_close(linear_color_to_srgb(mid, true), expected_mid);

    // Alpha clamps to [0, 1] without sRGB transfer encoding.
    assert_srgb_close(
        linear_color_to_srgb(Color::srgb(0x808080).alpha(1.5), false),
        [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 1.0],
    );
    assert_srgb_close(
        linear_color_to_srgb(Color::srgb(0x808080).alpha(-0.25), false),
        [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 0.0],
    );

    // Display P3 red has out-of-sRGB-gamut linear channels (r > 1, g < 0, b < 0): SDR clamps to
    // [0, 1], while wide color preserves extended-sRGB values matching `Color::premul_srgb`.
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    assert!(p3_red.r > 1.0 && p3_red.g < 0.0 && p3_red.b < 0.0);
    assert_eq!(linear_color_to_srgb(p3_red, false), [1.0, 0.0, 0.0, 1.0]);
    let p3_wide = linear_color_to_srgb(p3_red, true);
    assert!(p3_wide[0] > 1.0, "wide color preserves >1.0 red: {p3_wide:?}");
    assert!(p3_wide[1] < 0.0, "wide color preserves <0.0 green: {p3_wide:?}");
    assert!(p3_wide[2] < 0.0, "wide color preserves <0.0 blue: {p3_wide:?}");
    assert_srgb_close(p3_wide, p3_red.premul_srgb(1.0));

    // Non-finite channels sanitize to 0.0 and -0.0 normalizes to +0.0.
    let non_finite = Color {
        r: f32::NAN,
        g: f32::INFINITY,
        b: f32::NEG_INFINITY,
        a: f32::NAN,
    };
    assert_eq!(linear_color_to_srgb(non_finite, false), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(linear_color_to_srgb(non_finite, true), [0.0, 0.0, 0.0, 0.0]);

    let neg_zero = Color { r: -0.0, g: -0.0, b: -0.0, a: -0.0 };
    assert_eq!(
        linear_color_to_srgb(neg_zero, true).map(f32::to_bits),
        [0.0f32, 0.0, 0.0, 0.0].map(f32::to_bits),
    );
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
    assert_eq!(sync.next_opaque(unbuilt), None);

    // First built dark frame writes once.
    assert_eq!(sync.next_opaque(opaque_input(dark_srgb, true)), Some(srgb_bg(dark_srgb)));

    // Steady-state unchanged frames produce zero writes.
    for _ in 0..100 {
        assert_eq!(sync.next_opaque(opaque_input(dark_srgb, true)), None);
    }

    // Switching srgb_blend with the same logical color resolves bit-identically -> zero writes.
    assert_eq!(sync.next_opaque(opaque_input(dark_linear, false)), None);

    // Dark -> Light theme switch writes once, then settles.
    assert_eq!(sync.next_opaque(opaque_input(light_srgb, true)), Some(srgb_bg(light_srgb)));
    assert_eq!(sync.next_opaque(opaque_input(light_srgb, true)), None);

    // Light -> Dark switch writes once, then settles.
    assert_eq!(sync.next_opaque(opaque_input(dark_srgb, true)), Some(srgb_bg(dark_srgb)));
    assert_eq!(sync.next_opaque(opaque_input(dark_srgb, true)), None);
}

#[test]
fn sync_selects_device_rgb_for_unmanaged_sdr_and_invalidates_dedup_on_color_space_toggle() {
    assert_eq!(BackgroundColorSpace::resolve(MacColorSpace::Srgb, false), BackgroundColorSpace::Srgb);
    assert_eq!(
        BackgroundColorSpace::resolve(MacColorSpace::Unmanaged, false),
        BackgroundColorSpace::DeviceRgb,
    );
    assert_eq!(BackgroundColorSpace::resolve(MacColorSpace::Srgb, true), BackgroundColorSpace::Srgb);
    assert_eq!(
        BackgroundColorSpace::resolve(MacColorSpace::Unmanaged, true),
        BackgroundColorSpace::Srgb,
    );

    let mut sync = WindowBackgroundSync::default();
    let dark = [18.0 / 255.0, 18.0 / 255.0, 18.0 / 255.0, 1.0];

    let srgb_in = opaque_input(dark, true);
    let mut unmanaged_in = opaque_input(dark, true);
    unmanaged_in.color_space = MacColorSpace::Unmanaged;

    // Managed SDR selects `BackgroundColorSpace::Srgb` and deduplicates steady state.
    let first = sync.next_opaque(srgb_in).expect("initial managed sRGB frame must apply");
    assert_eq!(first.rgba, dark);
    assert_eq!(first.space, BackgroundColorSpace::Srgb);
    assert_eq!(sync.next_opaque(srgb_in), None);

    // Switching managed -> unmanaged with the exact same RGBA invalidates `last_bg` and emits `DeviceRgb`.
    assert_eq!(sync.next_opaque(unmanaged_in), Some(device_bg(dark)));
    assert_eq!(sync.next_opaque(unmanaged_in), None);

    // Switching unmanaged -> managed with the exact same RGBA invalidates `last_bg` and emits `Srgb`.
    assert_eq!(sync.next_opaque(srgb_in), Some(srgb_bg(dark)));
    assert_eq!(sync.next_opaque(srgb_in), None);

    // Switching unmanaged SDR -> wide-color extended sRGB invalidates `last_bg` and emits `Srgb`.
    assert_eq!(sync.next_opaque(unmanaged_in), Some(device_bg(dark)));
    let mut wide_unmanaged = unmanaged_in;
    wide_unmanaged.wide_color = true;
    assert_eq!(sync.next_opaque(wide_unmanaged), Some(srgb_bg(dark)));
    assert_eq!(sync.next_opaque(wide_unmanaged), None);
}

#[test]
fn sync_suppresses_and_resets_for_transparent_panel_and_native_materials_then_reapplies_on_opaque() {
    let mut sync = WindowBackgroundSync::default();
    let dark = [18.0 / 255.0, 18.0 / 255.0, 18.0 / 255.0, 1.0];

    // Start opaque dark.
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), Some(srgb_bg(dark)));
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), None);

    // Transition to transparent (options_transparent): must suppress and reset cache.
    let mut transp = opaque_input([0.0, 0.0, 0.0, 0.0], true);
    transp.options_transparent = true;
    transp.runtime_transparent = true;
    assert_eq!(sync.next_opaque(transp), None);

    // Even if clear_color has alpha 1.0 while options_transparent is true (e.g. fallback),
    // transparent NSWindow must never be overwritten.
    let mut transp_fallback = opaque_input(dark, true);
    transp_fallback.options_transparent = true;
    assert_eq!(sync.next_opaque(transp_fallback), None);

    // Returning to opaque with the exact same dark color MUST re-apply (overwriting winit's
    // `NSColor.windowBackgroundColor`).
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), Some(srgb_bg(dark)));
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), None);

    // Native SystemMaterial / glass / vibrancy active: suppresses and resets cache.
    let mut glass = opaque_input(dark, true);
    glass.has_native_materials = true;
    assert_eq!(sync.next_opaque(glass), None);
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), Some(srgb_bg(dark)));

    // Adopted NSPanel (overlay / launcher panel): suppresses and resets cache.
    let mut panel = opaque_input(dark, true);
    panel.is_panel = true;
    assert_eq!(sync.next_opaque(panel), None);
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), Some(srgb_bg(dark)));

    // Non-opaque clear_color alpha (< 1.0 or NaN): suppresses and resets cache.
    assert_eq!(sync.next_opaque(opaque_input([0.0, 0.0, 0.0, 0.0], true)), None);
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), Some(srgb_bg(dark)));
    assert_eq!(sync.next_opaque(opaque_input([0.0, 0.0, 0.0, f32::NAN], true)), None);
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), Some(srgb_bg(dark)));

    // Explicit reset (e.g. failed transparency reconfigure rollback) forces re-apply.
    sync.reset();
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), Some(srgb_bg(dark)));
    assert_eq!(sync.next_opaque(opaque_input(dark, true)), None);
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[test]
fn macos_target_seam_sets_srgb_and_device_rgb_nscolor_only_when_window_is_opaque() {
    use std::cell::{Cell, RefCell};
    use rune_objc::app_kit::{NSColor, NSColorSpace};
    use rune_objc::{Retained, msg_send};

    let rgba_of = |c: &NSColor| -> [f64; 4] {
        // SAFETY: `c` is a live RGB-model `NSColor` returning `CGFloat` components.
        unsafe {
            [
                msg_send![c, redComponent],
                msg_send![c, greenComponent],
                msg_send![c, blueComponent],
                msg_send![c, alphaComponent],
            ]
        }
    };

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
            // SAFETY: `color` is a live borrowed `NSColor`; `retain_raw` adds a `+1` count.
            *self.color.borrow_mut() = unsafe { Retained::retain_raw(color.as_ptr()) };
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
    assert!(native::apply_opaque_to(&win, srgb_bg(dark)));
    assert_eq!(win.calls.get(), 1);
    {
        let applied = win.color.borrow();
        let applied = applied.as_deref().expect("opaque window must receive NSColor");
        let space = applied.color_space().expect("sRGB NSColor must have a color space");
        assert!(
            space.is_equal(Some(NSColorSpace::srgb().as_any_object()))
                || space.is_equal(Some(NSColorSpace::extended_srgb().as_any_object())),
            "expected sRGB or extended sRGB color space",
        );
        let [r, g, b, a] = rgba_of(applied);
        assert!((r - f64::from(dark[0])).abs() < 1e-6);
        assert!((g - f64::from(dark[1])).abs() < 1e-6);
        assert!((b - f64::from(dark[2])).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);
    }

    // Unmanaged SDR (`BackgroundColorSpace::DeviceRgb`) uses `deviceRGBColorSpace`.
    assert!(native::apply_opaque_to(&win, device_bg(dark)));
    assert_eq!(win.calls.get(), 2);
    {
        let applied = win.color.borrow();
        let applied = applied.as_deref().expect("unmanaged opaque window must receive NSColor");
        let space = applied.color_space().expect("device RGB NSColor must have a color space");
        assert!(space.is_equal(Some(NSColorSpace::device_rgb().as_any_object())));
        let [r, g, b, a] = rgba_of(applied);
        assert!((r - f64::from(dark[0])).abs() < 1e-6);
        assert!((g - f64::from(dark[1])).abs() < 1e-6);
        assert!((b - f64::from(dark[2])).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);
    }

    // Extended sRGB (wide color) preserves extendedSRGBColorSpace.
    let wide = [1.2, -0.05, 0.25, 1.0];
    assert!(native::apply_opaque_to(&win, srgb_bg(wide)));
    assert_eq!(win.calls.get(), 3);
    {
        let applied = win.color.borrow();
        let applied = applied.as_deref().expect("wide-color opaque window must receive NSColor");
        let space = applied.color_space().expect("extended sRGB NSColor must have a color space");
        assert!(space.is_equal(Some(NSColorSpace::extended_srgb().as_any_object())));
        let [r, g, b, _] = rgba_of(applied);
        assert!((r - f64::from(wide[0])).abs() < 1e-6);
        assert!((g - f64::from(wide[1])).abs() < 1e-6);
        assert!((b - f64::from(wide[2])).abs() < 1e-6);
    }

    // Non-opaque window skips `setBackgroundColor:` completely, preserving `clearColor()`.
    win.opaque.set(false);
    assert!(!native::apply_opaque_to(&win, srgb_bg([1.0, 1.0, 1.0, 1.0])));
    assert!(!native::apply_opaque_to(&win, device_bg([1.0, 1.0, 1.0, 1.0])));
    assert_eq!(win.calls.get(), 3);
}
