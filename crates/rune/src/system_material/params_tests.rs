use super::params::{
    FADE_MASK_1D_LEN, FADE_MASK_2D_LEN, MAX_MASK_CACHE_BYTES, MAX_MASK_CACHE_ENTRIES,
};
use super::{
    BoundedMaskCache, FadeMaskKey, MacVisualEffectMaterial, MaterialDraw, MaterialParams,
    MaterialSlotState, Mode, SystemMaterial, build_fade_mask_pixels, slots_match_draws,
    visual_effect_config,
};
use crate::{Cx, El, Env, Runtime, el};
use rune_motion::NodeId;

const ALL_MAC_MATERIALS: [(MacVisualEffectMaterial, isize); 14] = [
    (MacVisualEffectMaterial::Titlebar, 3),
    (MacVisualEffectMaterial::Selection, 4),
    (MacVisualEffectMaterial::Menu, 5),
    (MacVisualEffectMaterial::Popover, 6),
    (MacVisualEffectMaterial::Sidebar, 7),
    (MacVisualEffectMaterial::HeaderView, 10),
    (MacVisualEffectMaterial::Sheet, 11),
    (MacVisualEffectMaterial::WindowBackground, 12),
    (MacVisualEffectMaterial::HudWindow, 13),
    (MacVisualEffectMaterial::FullScreenUi, 15),
    (MacVisualEffectMaterial::ToolTip, 17),
    (MacVisualEffectMaterial::ContentBackground, 18),
    (MacVisualEffectMaterial::UnderWindowBackground, 21),
    (MacVisualEffectMaterial::UnderPageBackground, 22),
];

fn sample_u16_pair(bytes: &[u8], pixel_index: usize) -> (u16, u16) {
    let off = pixel_index * 4;
    let gray = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
    let alpha = u16::from_le_bytes([bytes[off + 2], bytes[off + 3]]);
    (gray, alpha)
}

#[test]
fn mac_visual_effect_material_codes_and_visual_effect_config() {
    for (variant, expected_raw) in ALL_MAC_MATERIALS {
        assert_eq!(variant.to_raw(), expected_raw);
        let params = MaterialParams::new().macos_material(variant);
        assert_eq!(params.get_macos_material(), Some(variant));
        // Blending stays BehindWindow (0); Sidebar keeps FollowsWindowActiveState (0), others Active (1).
        assert_eq!(
            visual_effect_config(SystemMaterial::Sidebar, params),
            (expected_raw, 0, 0)
        );
        assert_eq!(
            visual_effect_config(SystemMaterial::Popover, params),
            (expected_raw, 0, 1)
        );
        assert_eq!(
            visual_effect_config(SystemMaterial::Glass, params),
            (expected_raw, 0, 1)
        );
    }

    // Default params preserve existing presets untouched.
    assert_eq!(visual_effect_config(SystemMaterial::Sidebar, MaterialParams::new()), (7, 0, 0));
    assert_eq!(visual_effect_config(SystemMaterial::Popover, MaterialParams::new()), (6, 0, 1));
    assert_eq!(visual_effect_config(SystemMaterial::Glass, MaterialParams::new()), (6, 0, 1));
}

#[test]
fn material_params_const_builders_clamp_sanitize_and_canonicalize_fades() {
    const CONFIGURED: MaterialParams = MaterialParams::new()
        .macos_material(MacVisualEffectMaterial::FullScreenUi)
        .fade_x(0.25, 0.75)
        .fade_y(1.0, 0.0);
    assert_eq!(CONFIGURED.get_macos_material(), Some(MacVisualEffectMaterial::FullScreenUi));
    assert_eq!(CONFIGURED.get_fade_x(), Some((0.25, 0.75)));
    assert_eq!(CONFIGURED.get_fade_y(), Some((1.0, 0.0)));

    let empty = MaterialParams::new();
    assert_eq!(empty.get_macos_material(), None);
    assert_eq!(empty.get_fade_x(), None);
    assert_eq!(empty.get_fade_y(), None);
    assert_eq!(empty.fade_mask_key(), None);

    // Clamping and -0.0 -> +0.0 normalization.
    let clamped = MaterialParams::new().fade_x(-0.5, 1.5).fade_y(-0.0, 0.5);
    let (fx_l, fx_r) = clamped.get_fade_x().expect("clamped fade_x");
    assert_eq!((fx_l, fx_r), (0.0, 1.0));
    assert_eq!(fx_l.to_bits(), 0.0f32.to_bits());
    let (fy_t, fy_b) = clamped.get_fade_y().expect("clamped fade_y");
    assert_eq!((fy_t, fy_b), (0.0, 0.5));
    assert_eq!(fy_t.to_bits(), 0.0f32.to_bits());

    // Identity (1.0, 1.0) and clamped-to-(1.0, 1.0) canonicalize to None.
    assert_eq!(MaterialParams::new().fade_x(1.0, 1.0).get_fade_x(), None);
    assert_eq!(MaterialParams::new().fade_x(1.5, 2.0).get_fade_x(), None);
    assert_eq!(MaterialParams::new().fade_y(1.0, 1.0).get_fade_y(), None);
    assert_eq!(MaterialParams::new().fade_y(3.0, 1.0).get_fade_y(), None);
    assert_eq!(MaterialParams::new().fade_x(1.0, 1.0).fade_y(1.0, 1.0).fade_mask_key(), None);

    // Uniform < 1.0 pairs stay active as Some(...).
    let half = MaterialParams::new().fade_x(0.5, 0.5);
    assert_eq!(half.get_fade_x(), Some((0.5, 0.5)));
    assert_eq!(
        half.fade_mask_key(),
        Some(FadeMaskKey { left: 32768, right: 32768, top: 65535, bottom: 65535 })
    );
    let zero = MaterialParams::new().fade_y(0.0, 0.0);
    assert_eq!(zero.get_fade_y(), Some((0.0, 0.0)));
    assert_eq!(
        zero.fade_mask_key(),
        Some(FadeMaskKey { left: 65535, right: 65535, top: 0, bottom: 0 })
    );

    // Non-finite on either endpoint clears that axis without disturbing the other axis.
    let base = MaterialParams::new().fade_x(0.2, 0.8).fade_y(0.3, 0.7);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(base.fade_x(bad, 0.5).get_fade_x(), None);
        assert_eq!(base.fade_x(0.5, bad).get_fade_x(), None);
        assert_eq!(base.fade_x(bad, 0.5).get_fade_y(), Some((0.3, 0.7)));
        assert_eq!(base.fade_y(bad, 0.5).get_fade_y(), None);
        assert_eq!(base.fade_y(0.5, bad).get_fade_y(), None);
        assert_eq!(base.fade_y(0.5, bad).get_fade_x(), Some((0.2, 0.8)));
    }
}

#[test]
fn build_fade_mask_pixels_produces_16bit_linear_1d_and_multiplicative_2d_ramps() {
    // X-only: 1024x1 (4 KiB), linear ramp 0 -> 65535, premultiplied gray == alpha.
    let key_x = MaterialParams::new().fade_x(0.0, 1.0).fade_mask_key().expect("x key");
    let (w, h, bytes) = build_fade_mask_pixels(key_x);
    assert_eq!((w, h, bytes.len()), (FADE_MASK_1D_LEN, 1, FADE_MASK_1D_LEN * 4));
    assert_eq!(sample_u16_pair(&bytes, 0), (0, 0));
    assert_eq!(sample_u16_pair(&bytes, w - 1), (65535, 65535));
    let mut prev = 0u16;
    for i in 0..w {
        let (gray, alpha) = sample_u16_pair(&bytes, i);
        assert_eq!(gray, alpha, "premultiplied DeviceGray must equal alpha at x={i}");
        assert!(alpha >= prev, "ramp must be monotonically non-decreasing at x={i}");
        prev = alpha;
    }
    let (_, mid_alpha) = sample_u16_pair(&bytes, w / 2);
    assert!((i32::from(mid_alpha) - 32768).abs() <= 64, "midpoint near 0.5: {mid_alpha}");

    // Y-only: 1x1024 (4 KiB), linear ramp top=1.0 -> bottom=0.25.
    let key_y = MaterialParams::new().fade_y(1.0, 0.25).fade_mask_key().expect("y key");
    let (w, h, bytes) = build_fade_mask_pixels(key_y);
    assert_eq!((w, h, bytes.len()), (1, FADE_MASK_1D_LEN, FADE_MASK_1D_LEN * 4));
    assert_eq!(sample_u16_pair(&bytes, 0), (65535, 65535));
    assert_eq!(sample_u16_pair(&bytes, h - 1), (16384, 16384));
    let (_, mid_y) = sample_u16_pair(&bytes, h / 2);
    let expected_mid_y = (0.625 * 65535.0) as i32;
    assert!((i32::from(mid_y) - expected_mid_y).abs() <= 64, "y midpoint: {mid_y}");

    // 2D X+Y: 128x128 (64 KiB), multiplicative alpha(u, v) = lerp(l, r, u) * lerp(t, b, v).
    let key_2d = MaterialParams::new()
        .fade_x(0.2, 1.0)
        .fade_y(1.0, 0.5)
        .fade_mask_key()
        .expect("2d key");
    let (w, h, bytes) = build_fade_mask_pixels(key_2d);
    assert_eq!((w, h, bytes.len()), (FADE_MASK_2D_LEN, FADE_MASK_2D_LEN, FADE_MASK_2D_LEN * FADE_MASK_2D_LEN * 4));
    let at = |x: usize, y: usize| sample_u16_pair(&bytes, y * w + x);
    let check_corner = |x: usize, y: usize, expected: f64| {
        let (g, a) = at(x, y);
        assert_eq!(g, a);
        let target = (expected * 65535.0 + 0.5) as i32;
        assert!((i32::from(a) - target).abs() <= 1, "corner ({x},{y}): got {a}, expected {target}");
    };
    check_corner(0, 0, 0.2 * 1.0);
    check_corner(w - 1, 0, 1.0 * 1.0);
    check_corner(0, h - 1, 0.2 * 0.5);
    check_corner(w - 1, h - 1, 1.0 * 0.5);
    let (cg, ca) = at(w / 2, h / 2);
    assert_eq!(cg, ca);
    let u = (w / 2) as f64 / (w - 1) as f64;
    let v = (h / 2) as f64 / (h - 1) as f64;
    let expected_center = ((0.2 + 0.8 * u) * (1.0 - 0.5 * v) * 65535.0 + 0.5) as i32;
    assert!((i32::from(ca) - expected_center).abs() <= 2);

    // Uniform < 1.0 produces constant 16-bit value across every pixel.
    let key_flat = MaterialParams::new().fade_x(0.5, 0.5).fade_mask_key().expect("flat key");
    let (w, h, bytes) = build_fade_mask_pixels(key_flat);
    assert_eq!((w, h), (FADE_MASK_1D_LEN, 1));
    assert!((0..w).all(|i| sample_u16_pair(&bytes, i) == (32768, 32768)));
}

#[test]
fn bounded_mask_cache_enforces_entry_and_byte_caps_with_fifo_eviction() {
    let mut cache: BoundedMaskCache<usize> = BoundedMaskCache::new();
    let mut builds = 0usize;
    let make_x_key = |i: u16| FadeMaskKey { left: i, right: u16::MAX, top: u16::MAX, bottom: u16::MAX };

    // Insert MAX_MASK_CACHE_ENTRIES + 2 1D entries (4 KiB each): oldest two are evicted.
    for i in 0..(MAX_MASK_CACHE_ENTRIES as u16 + 2) {
        let v = *cache
            .get_or_insert_with(make_x_key(i), |_| {
                builds += 1;
                Some((4096, i as usize))
            })
            .unwrap();
        assert_eq!(v, i as usize);
    }
    assert_eq!(cache.len(), MAX_MASK_CACHE_ENTRIES);
    assert_eq!(cache.total_bytes(), MAX_MASK_CACHE_ENTRIES * 4096);
    assert!(!cache.contains(make_x_key(0)));
    assert!(!cache.contains(make_x_key(1)));
    assert!(cache.contains(make_x_key(2)));

    // Cache hit does not rebuild or evict.
    let builds_before = builds;
    let hit = *cache.get_or_insert_with(make_x_key(2), |_| {
        builds += 1;
        Some((4096, 999))
    }).unwrap();
    assert_eq!(hit, 2);
    assert_eq!(builds, builds_before);

    // Insert 5 2D entries (64 KiB each): byte cap (256 KiB) keeps at most 4 entries.
    let make_2d_key = |i: u16| FadeMaskKey { left: i, right: 1000, top: 2000, bottom: 3000 };
    for i in 0..5u16 {
        let _ = cache.get_or_insert_with(make_2d_key(i), |_| Some((65536, 100 + i as usize))).unwrap();
    }
    assert_eq!(cache.len(), 4);
    assert_eq!(cache.total_bytes(), MAX_MASK_CACHE_BYTES);
    assert!(!cache.contains(make_2d_key(0)), "oldest 2D entry evicted to stay <= 256 KiB");
    for i in 1..5u16 {
        assert!(cache.contains(make_2d_key(i)));
    }
}

#[test]
fn slots_match_draws_tracks_ve_config_and_fade_and_ignores_them_on_glass() {
    let base_draw = MaterialDraw {
        id: NodeId(11),
        material: SystemMaterial::Popover,
        rect: [20.0, 40.0, 200.0, 100.0],
        radius: 24.0,
        continuous: true,
        opacity: 1.0,
        params: MaterialParams::new()
            .macos_material(MacVisualEffectMaterial::HudWindow)
            .fade_x(1.0, 0.0),
    };
    let slot = MaterialSlotState {
        material: SystemMaterial::Popover,
        owner: Some(NodeId(11)),
        shape: Some(([10.0, 20.0, 100.0, 50.0], 12.0, true)),
        shown: Some(1.0),
        ve_config: Some((13, 0, 1)),
        fade: base_draw.params.fade_mask_key(),
    };
    let resolve_synced = |m| Mode::Synced.resolve_with(m, true);
    assert!(slots_match_draws(&[slot], &[base_draw], 2.0, resolve_synced));

    // Changing macos_material invalidates static settle match.
    let diff_mat = MaterialDraw {
        params: base_draw.params.macos_material(MacVisualEffectMaterial::FullScreenUi),
        ..base_draw
    };
    assert!(!slots_match_draws(&[slot], &[diff_mat], 2.0, resolve_synced));

    // Changing or clearing fade invalidates static settle match.
    let diff_fade = MaterialDraw { params: base_draw.params.fade_x(0.5, 0.0), ..base_draw };
    assert!(!slots_match_draws(&[slot], &[diff_fade], 2.0, resolve_synced));
    let cleared_fade = MaterialDraw { params: base_draw.params.fade_x(1.0, 1.0), ..base_draw };
    assert!(!slots_match_draws(&[slot], &[cleared_fade], 2.0, resolve_synced));

    // On resolved Glass (NSGlassEffectView), macos_material and fade are ignored so slots stay matched.
    let glass_slot = MaterialSlotState {
        material: SystemMaterial::Glass,
        owner: Some(NodeId(11)),
        shape: Some(([10.0, 20.0, 100.0, 50.0], 12.0, true)),
        shown: Some(1.0),
        ve_config: None,
        fade: None,
    };
    let glass_draw = MaterialDraw {
        material: SystemMaterial::Glass,
        params: MaterialParams::new()
            .macos_material(MacVisualEffectMaterial::HudWindow)
            .fade_x(1.0, 0.0)
            .fade_y(0.5, 0.5),
        ..base_draw
    };
    assert!(slots_match_draws(&[glass_slot], &[glass_draw], 2.0, resolve_synced));

    // In Legacy mode, Glass resolves to Popover so ve_config and fade ARE tracked.
    let resolve_legacy = |m| Mode::Legacy.resolve_with(m, true);
    assert!(slots_match_draws(&[slot], &[MaterialDraw { material: SystemMaterial::Glass, ..base_draw }], 2.0, resolve_legacy));
    assert!(!slots_match_draws(&[slot], &[MaterialDraw { material: SystemMaterial::Glass, ..diff_mat }], 2.0, resolve_legacy));
}

#[test]
fn macos_material_and_fade_params_replay_and_invalidate_through_el_cache() {
    let initial = MaterialParams::new()
        .macos_material(MacVisualEffectMaterial::FullScreenUi)
        .fade_x(1.0, 0.0);
    let updated = MaterialParams::new()
        .macos_material(MacVisualEffectMaterial::UnderWindowBackground)
        .fade_y(0.0, 1.0);

    fn view(params: &MaterialParams, _: &mut Cx<MaterialParams>) -> El {
        el().key("root").size(240.0, 120.0).cache().child(
            el().key("panel")
                .absolute(10.0, 10.0)
                .size(180.0, 60.0)
                .radius(16.0)
                .system_material_with(SystemMaterial::Popover, *params),
        )
    }

    let mut rt = Runtime::new(initial, view, (240.0, 120.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0);
    assert_eq!(rt.system_materials().len(), 1);
    assert_eq!(rt.system_materials()[0].params(), initial);

    // Second frame hits El::cache() and replays the exact macos_material and fade_x.
    rt.frame(0.0);
    assert_eq!(rt.system_materials()[0].params(), initial);

    // Mutating macos_material / fade invalidates cache immediately.
    rt.update(|p, _| *p = updated);
    rt.frame(0.0);
    assert_eq!(rt.system_materials()[0].params(), updated);
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_live {
    use super::*;
    use crate::system_material::CONTENT_LAYER_Z_POSITION;
    use crate::system_material::macos::{MaskCache, Materials};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_app_kit::{NSImageResizingMode, NSVisualEffectMaterial};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    fn make_offwindow_view_and_layer() -> (Retained<AnyObject>, Retained<AnyObject>) {
        let ns_view = AnyClass::get(c"NSView").expect("AppKit NSView");
        // SAFETY: creates an off-window NSView in memory without creating an NSWindow.
        let view: Retained<AnyObject> = unsafe {
            let alloc: *mut AnyObject = msg_send![ns_view, alloc];
            let raw: *mut AnyObject = msg_send![
                alloc,
                initWithFrame: CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize { width: 240.0, height: 140.0 },
                }
            ];
            let view = Retained::from_raw(raw).expect("NSView init");
            let _: () = msg_send![&*view, setWantsLayer: true];
            view
        };
        let ca_layer = AnyClass::get(c"CALayer").expect("QuartzCore CALayer");
        // SAFETY: creates a plain CALayer and attaches it to `view`'s backing layer.
        let cpu_layer: Retained<AnyObject> = unsafe {
            let layer: Retained<AnyObject> = msg_send![ca_layer, new];
            let root: *mut AnyObject = msg_send![&*view, layer];
            let root = root.as_ref().expect("content view layer");
            let _: () = msg_send![&*layer, setOpaque: Bool::NO];
            let _: () = msg_send![&*layer, setZPosition: CONTENT_LAYER_Z_POSITION];
            let _: () = msg_send![root, addSublayer: &*layer];
            layer
        };
        (view, cpu_layer)
    }

    fn draw(material: SystemMaterial, params: MaterialParams) -> MaterialDraw {
        MaterialDraw {
            id: NodeId(42),
            material,
            rect: [20.0, 20.0, 200.0, 100.0],
            radius: 24.0,
            continuous: true,
            opacity: 1.0,
            params,
        }
    }

    #[test]
    fn macos_enum_raw_values_match_appkit_constants() {
        assert_eq!(MacVisualEffectMaterial::Titlebar.to_raw(), NSVisualEffectMaterial::Titlebar.0);
        assert_eq!(MacVisualEffectMaterial::Selection.to_raw(), NSVisualEffectMaterial::Selection.0);
        assert_eq!(MacVisualEffectMaterial::Menu.to_raw(), NSVisualEffectMaterial::Menu.0);
        assert_eq!(MacVisualEffectMaterial::Popover.to_raw(), NSVisualEffectMaterial::Popover.0);
        assert_eq!(MacVisualEffectMaterial::Sidebar.to_raw(), NSVisualEffectMaterial::Sidebar.0);
        assert_eq!(MacVisualEffectMaterial::HeaderView.to_raw(), NSVisualEffectMaterial::HeaderView.0);
        assert_eq!(MacVisualEffectMaterial::Sheet.to_raw(), NSVisualEffectMaterial::Sheet.0);
        assert_eq!(MacVisualEffectMaterial::WindowBackground.to_raw(), NSVisualEffectMaterial::WindowBackground.0);
        assert_eq!(MacVisualEffectMaterial::HudWindow.to_raw(), NSVisualEffectMaterial::HUDWindow.0);
        assert_eq!(MacVisualEffectMaterial::FullScreenUi.to_raw(), NSVisualEffectMaterial::FullScreenUI.0);
        assert_eq!(MacVisualEffectMaterial::ToolTip.to_raw(), NSVisualEffectMaterial::ToolTip.0);
        assert_eq!(MacVisualEffectMaterial::ContentBackground.to_raw(), NSVisualEffectMaterial::ContentBackground.0);
        assert_eq!(MacVisualEffectMaterial::UnderWindowBackground.to_raw(), NSVisualEffectMaterial::UnderWindowBackground.0);
        assert_eq!(MacVisualEffectMaterial::UnderPageBackground.to_raw(), NSVisualEffectMaterial::UnderPageBackground.0);
    }

    #[test]
    fn macos_mask_cache_builds_stretchable_16bit_images_and_respects_bounds() {
        let mut cache = MaskCache::new();
        let kx = MaterialParams::new().fade_x(1.0, 0.0).fade_mask_key().unwrap();
        let ky = MaterialParams::new().fade_y(0.0, 1.0).fade_mask_key().unwrap();
        let k2d = MaterialParams::new().fade_x(0.2, 0.8).fade_y(1.0, 0.0).fade_mask_key().unwrap();

        let ix1 = cache.get(kx).expect("x mask image");
        let ix2 = cache.get(kx).expect("cached x mask image");
        assert!(cache.has_color_space());
        assert!(std::ptr::eq(&*ix1, &*ix2), "repeat key returns cached NSImage");
        assert_eq!(ix1.resizingMode(), NSImageResizingMode(0));
        assert!(ix1.capInsets().left > 0.0 && ix1.capInsets().top == 0.0);

        let iy = cache.get(ky).expect("y mask image");
        assert_eq!(iy.resizingMode(), NSImageResizingMode(0));
        assert!(iy.capInsets().top > 0.0 && iy.capInsets().left == 0.0);

        let i2d = cache.get(k2d).expect("2d mask image");
        assert_eq!(i2d.resizingMode(), NSImageResizingMode(0));
        assert!(i2d.capInsets().left > 0.0);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.total_bytes(), 4096 + 4096 + 65536);

        // Exceeding 256 KiB byte cap evicts older masks cleanly.
        for step in 1..=5u16 {
            let k = FadeMaskKey { left: step * 1000, right: 60000, top: 50000, bottom: 10000 };
            assert!(cache.get(k).is_some());
        }
        assert!(cache.len() <= MAX_MASK_CACHE_ENTRIES);
        assert!(cache.total_bytes() <= MAX_MASK_CACHE_BYTES);
    }

    #[test]
    fn macos_visual_effect_updates_material_and_mask_in_place_preserving_corners() {
        crate::testing::on_main();
    }

    fn macos_visual_effect_updates_material_and_mask_in_place_preserving_corners_body(
        _mtm: objc2::MainThreadMarker,
    ) {
        let (view, layer) = make_offwindow_view_and_layer();
        let mut materials = Materials::new_with_mode(Mode::Legacy);
        assert!(materials.update_cpu_for_view(true, true, &view, &layer));

        // 1. Initial FullScreenUi without fade.
        let d0 = [draw(
            SystemMaterial::Popover,
            MaterialParams::new().macos_material(MacVisualEffectMaterial::FullScreenUi),
        )];
        materials.present(&d0, 2.0, || ());
        assert!(materials.matches_for_test(&d0, 2.0));
        let initial_ptr = materials.slot_view(0).expect("slot 0") as *const AnyObject as usize;
        let live0 = materials.slot_view(0).expect("slot 0");
        // SAFETY: reads AppKit NSVisualEffectView and CALayer getters on live slot 0 on the main thread.
        unsafe {
            let mat: isize = msg_send![live0, material];
            let mask: *mut AnyObject = msg_send![live0, maskImage];
            let l: *mut AnyObject = msg_send![live0, layer];
            let radius: f64 = msg_send![l.as_ref().unwrap(), cornerRadius];
            assert_eq!(mat, MacVisualEffectMaterial::FullScreenUi.to_raw());
            assert!(mask.is_null(), "unmasked view starts with nil maskImage");
            assert!((radius - 12.0).abs() < 1e-6);
        }

        // 2. Switch material to HudWindow + apply fade_x in place (same view pointer!).
        let d1 = [draw(
            SystemMaterial::Popover,
            MaterialParams::new()
                .macos_material(MacVisualEffectMaterial::HudWindow)
                .fade_x(1.0, 0.0),
        )];
        assert!(!materials.matches_for_test(&d1, 2.0), "material/fade change must invalidate static match");
        materials.present(&d1, 2.0, || ());
        assert!(materials.matches_for_test(&d1, 2.0));
        let live1 = materials.slot_view(0).expect("slot 0");
        assert_eq!(live1 as *const AnyObject as usize, initial_ptr, "in-place pointer stability");
        // SAFETY: reads AppKit NSVisualEffectView and CALayer getters on live slot 0 on the main thread.
        let mask1 = unsafe {
            let mat: isize = msg_send![live1, material];
            let mask: *mut AnyObject = msg_send![live1, maskImage];
            let l: *mut AnyObject = msg_send![live1, layer];
            let radius: f64 = msg_send![l.as_ref().unwrap(), cornerRadius];
            assert_eq!(mat, MacVisualEffectMaterial::HudWindow.to_raw());
            assert!(!mask.is_null(), "fade_x must set non-nil maskImage");
            assert!((radius - 12.0).abs() < 1e-6, "cornerRadius must stay intact under maskImage");
            mask as usize
        };

        // 3. Swap to fade_y in place.
        let d2 = [draw(
            SystemMaterial::Popover,
            MaterialParams::new()
                .macos_material(MacVisualEffectMaterial::HudWindow)
                .fade_y(0.0, 1.0),
        )];
        materials.present(&d2, 2.0, || ());
        let live2 = materials.slot_view(0).expect("slot 0");
        assert_eq!(live2 as *const AnyObject as usize, initial_ptr);
        // SAFETY: reads `maskImage` on live slot 0 on the main thread.
        let mask2 = unsafe {
            let mask: *mut AnyObject = msg_send![live2, maskImage];
            mask as usize
        };
        assert!(mask2 != 0 && mask2 != mask1, "changing fade updates maskImage in place");

        // 4. Clearing back to (1.0, 1.0) restores maskImage = nil.
        let d3 = [draw(
            SystemMaterial::Popover,
            MaterialParams::new()
                .macos_material(MacVisualEffectMaterial::HudWindow)
                .fade_x(1.0, 1.0),
        )];
        materials.present(&d3, 2.0, || ());
        let live3 = materials.slot_view(0).expect("slot 0");
        assert_eq!(live3 as *const AnyObject as usize, initial_ptr);
        // SAFETY: reads `maskImage` on live slot 0 on the main thread.
        unsafe {
            let mask: *mut AnyObject = msg_send![live3, maskImage];
            assert!(mask.is_null(), "fade_x(1.0, 1.0) must restore maskImage = nil");
        }

        // 5. Re-apply fade then unmount: hidden slot clears maskImage to nil.
        materials.present(&d1, 2.0, || ());
        materials.present(&[], 2.0, || ());
        let spare = materials.slot_view(0).expect("spare slot 0");
        assert_eq!(spare as *const AnyObject as usize, initial_ptr);
        // SAFETY: reads `alphaValue` and `maskImage` on the live hidden spare slot on the main thread.
        unsafe {
            let alpha: f64 = msg_send![spare, alphaValue];
            let mask: *mut AnyObject = msg_send![spare, maskImage];
            assert_eq!(alpha, 0.0);
            assert!(mask.is_null(), "hiding an unused slot must clear maskImage");
        }
    }

    #[test]
    fn macos_glass_slot_ignores_visual_effect_material_and_fade_safely() {
        crate::testing::on_main();
    }

    fn macos_glass_slot_ignores_visual_effect_material_and_fade_safely_body(
        _mtm: objc2::MainThreadMarker,
    ) {
        let (view, layer) = make_offwindow_view_and_layer();
        let mut materials = Materials::new_with_mode(Mode::Synced);
        assert!(materials.update_cpu_for_view(true, true, &view, &layer));

        let plain = [draw(SystemMaterial::Glass, MaterialParams::new())];
        materials.present(&plain, 2.0, || ());
        let initial_ptr = materials.slot_view(0).expect("glass slot") as *const AnyObject as usize;
        let is_glass = materials.slot_is_glass(0).expect("slot glass flag");

        let customized = [draw(
            SystemMaterial::Glass,
            MaterialParams::new()
                .macos_material(MacVisualEffectMaterial::HudWindow)
                .fade_x(1.0, 0.0),
        )];
        if is_glass {
            // macOS 26+ NSGlassEffectView: macos_material and fade are safe no-ops and do not
            // break static matching or send NSVisualEffectView selectors to NSGlassEffectView.
            assert!(materials.matches_for_test(&customized, 2.0));
            materials.present(&customized, 2.0, || ());
            assert_eq!(materials.slot_view(0).unwrap() as *const AnyObject as usize, initial_ptr);
        } else {
            // Pre-macOS 26 fallback uses NSVisualEffectView so both overrides apply in place.
            assert!(!materials.matches_for_test(&customized, 2.0));
            materials.present(&customized, 2.0, || ());
            let live = materials.slot_view(0).expect("fallback slot");
            assert_eq!(live as *const AnyObject as usize, initial_ptr);
            // SAFETY: live fallback slot is an NSVisualEffectView on the main thread.
            unsafe {
                let mat: isize = msg_send![live, material];
                let mask: *mut AnyObject = msg_send![live, maskImage];
                assert_eq!(mat, MacVisualEffectMaterial::HudWindow.to_raw());
                assert!(!mask.is_null());
            }
        }
    }

    crate::testing::register_main_thread_tests! {
        macos_visual_effect_updates_material_and_mask_in_place_preserving_corners
            => macos_visual_effect_updates_material_and_mask_in_place_preserving_corners_body,
        macos_glass_slot_ignores_visual_effect_material_and_fade_safely
            => macos_glass_slot_ignores_visual_effect_material_and_fade_safely_body,
    }
}