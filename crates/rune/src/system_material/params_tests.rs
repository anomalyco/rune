use super::params::{
    FADE_MASK_1D_LEN, FADE_MASK_2D_LEN, MAX_MASK_CACHE_BYTES, MAX_MASK_CACHE_ENTRIES,
};
use super::{
    BackdropConfig, BackdropFilterSpec, BoundedMaskCache, DEFAULT_BACKDROP_BLUR, FadeMaskKey,
    MAX_MATERIAL_BLUR, MAX_MATERIAL_BRIGHTNESS, MacVisualEffectMaterial, MaterialDraw,
    MaterialParams, MaterialSlotState, Mode, SystemMaterial, backdrop_available,
    backdrop_color_matrix, backdrop_env_enabled, backdrop_filter_plan, backdrop_mask_digest,
    build_fade_mask_pixels, compute_backdrop_mask, slots_match_draws, visual_effect_config,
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
        backdrop: None,
        backdrop_cutout_digest: 0,
    };
    let resolve_synced = |m, _| Mode::Synced.resolve_with(m, true, false);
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
        backdrop: None,
        backdrop_cutout_digest: 0,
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
    let resolve_legacy = |m, _| Mode::Legacy.resolve_with(m, true, true);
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

#[test]
fn backdrop_params_clamp_sanitize_diff_and_replay_through_cache() {
    // Const construction and default unset getters.
    const TUNED: MaterialParams = MaterialParams::new()
        .blur(32.0)
        .brightness(0.85)
        .lift(0.08)
        .highlights(0.90)
        .shadows(0.12);
    assert_eq!(TUNED.get_blur(), Some(32.0));
    assert_eq!(TUNED.get_brightness(), Some(0.85));
    assert_eq!(TUNED.get_lift(), Some(0.08));
    assert_eq!(TUNED.get_highlights(), Some(0.90));
    assert_eq!(TUNED.get_shadows(), Some(0.12));

    let empty = MaterialParams::new();
    assert_eq!(empty.get_blur(), None);
    assert_eq!(empty.get_brightness(), None);
    assert_eq!(empty.get_lift(), None);
    assert_eq!(empty.get_highlights(), None);
    assert_eq!(empty.get_shadows(), None);

    // Clamping and -0.0 normalization.
    let clamped_hi = MaterialParams::new().blur(999.0).brightness(99.0).lift(3.5).highlights(2.0).shadows(2.0);
    assert_eq!(
        (clamped_hi.get_blur(), clamped_hi.get_brightness(), clamped_hi.get_lift(), clamped_hi.get_highlights(), clamped_hi.get_shadows()),
        (Some(MAX_MATERIAL_BLUR), Some(MAX_MATERIAL_BRIGHTNESS), Some(1.0), Some(1.0), Some(1.0)),
    );
    let clamped_lo = MaterialParams::new().blur(-4.0).brightness(-1.0).lift(-5.0).highlights(-0.2).shadows(-0.5);
    assert_eq!(
        (clamped_lo.get_blur(), clamped_lo.get_brightness(), clamped_lo.get_lift(), clamped_lo.get_highlights(), clamped_lo.get_shadows()),
        (Some(0.0), Some(0.0), Some(-1.0), Some(0.0), Some(0.0)),
    );
    let neg_zero = MaterialParams::new().blur(-0.0).brightness(-0.0).lift(-0.0).highlights(-0.0).shadows(-0.0);
    for v in [neg_zero.get_blur(), neg_zero.get_brightness(), neg_zero.get_lift(), neg_zero.get_highlights(), neg_zero.get_shadows()] {
        assert_eq!(v.unwrap().to_bits(), 0.0f32.to_bits());
    }
    let cleared = TUNED.blur(f32::NAN).brightness(f32::INFINITY).lift(f32::NEG_INFINITY).highlights(f32::NAN).shadows(f32::INFINITY);
    assert_eq!(cleared, MaterialParams::new());

    // Equality distinguishes every single knob.
    assert_ne!(TUNED, TUNED.blur(16.0));
    assert_ne!(TUNED, TUNED.brightness(1.0));
    assert_ne!(TUNED, TUNED.lift(-0.05));
    assert_ne!(TUNED, TUNED.highlights(0.75));
    assert_ne!(TUNED, TUNED.shadows(0.25));

    // El::cache() replays and invalidates Backdrop params immediately.
    let updated = TUNED.blur(12.0).lift(-0.10);
    fn view(params: &MaterialParams, _: &mut Cx<MaterialParams>) -> El {
        el().key("root").size(240.0, 120.0).cache().child(
            el().key("backdrop")
                .absolute(10.0, 10.0)
                .size(180.0, 60.0)
                .radius(16.0)
                .system_material_with(SystemMaterial::Backdrop, *params),
        )
    }
    let mut rt = Runtime::new(TUNED, view, (240.0, 120.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0);
    assert_eq!(rt.system_materials()[0].material, SystemMaterial::Backdrop);
    assert_eq!(rt.system_materials()[0].params(), TUNED);
    rt.frame(0.0);
    assert_eq!(rt.system_materials()[0].params(), TUNED);
    rt.update(|p, _| *p = updated);
    rt.frame(0.0);
    assert_eq!(rt.system_materials()[0].params(), updated);
}

#[test]
fn backdrop_resolution_fallback_and_env_override() {
    assert!(backdrop_env_enabled(None));
    assert!(backdrop_env_enabled(Some("")));
    assert!(backdrop_env_enabled(Some("on")));
    assert!(backdrop_env_enabled(Some("1")));
    assert!(!backdrop_env_enabled(Some("off")));
    assert!(!backdrop_env_enabled(Some(" OFF ")));
    assert!(!backdrop_env_enabled(Some("0")));
    assert!(!backdrop_env_enabled(Some("false")));

    // Availability matrix: feature off, env off, or missing runtime classes -> unavailable.
    assert!(!backdrop_available(false, None, true), "feature disabled -> off");
    assert!(!backdrop_available(true, Some("off"), true), "RUNE_MACOS_BACKDROP=off -> off");
    assert!(!backdrop_available(true, None, false), "missing runtime class -> off");
    assert!(backdrop_available(true, None, true), "feature on + env ok + classes present -> on");

    // Mode::resolve_with / resolve_draw_with map Backdrop -> Popover when unavailable, Legacy, or
    // when highlights/shadows tone filters are requested without runtime tone-filter support.
    assert_eq!(Mode::Synced.resolve_with(SystemMaterial::Backdrop, true, false), SystemMaterial::Popover);
    assert_eq!(Mode::Synced.resolve_with(SystemMaterial::Backdrop, false, false), SystemMaterial::Popover);
    assert_eq!(Mode::Legacy.resolve_with(SystemMaterial::Backdrop, true, true), SystemMaterial::Popover);
    assert_eq!(Mode::Synced.resolve_with(SystemMaterial::Backdrop, false, true), SystemMaterial::Backdrop);
    assert_eq!(Mode::Unsynced.resolve_with(SystemMaterial::Backdrop, true, true), SystemMaterial::Backdrop);
    assert_eq!(
        Mode::Synced.resolve_draw_with(SystemMaterial::Backdrop, MaterialParams::new().blur(16.0), true, true, false),
        SystemMaterial::Backdrop,
    );
    assert_eq!(
        Mode::Synced.resolve_draw_with(SystemMaterial::Backdrop, MaterialParams::new().highlights(0.5), true, true, false),
        SystemMaterial::Popover,
        "missing tone filters must fall back cleanly to Popover when highlights is set",
    );
    assert_eq!(
        Mode::Synced.resolve_draw_with(SystemMaterial::Backdrop, MaterialParams::new().shadows(0.2), true, true, false),
        SystemMaterial::Popover,
        "missing tone filters must fall back cleanly to Popover when shadows is set",
    );
    assert_eq!(
        Mode::Synced.resolve_draw_with(SystemMaterial::Backdrop, MaterialParams::new().highlights(0.5).shadows(0.2), true, true, true),
        SystemMaterial::Backdrop,
    );
    assert_eq!(visual_effect_config(SystemMaterial::Backdrop, MaterialParams::new()), (6, 0, 1));
}

#[test]
fn backdrop_rec709_color_matrix_and_selective_highlight_shadow_filters() {
    // Default config: blur defaults to DEFAULT_BACKDROP_BLUR; color matrix is identity -> None.
    let def = BackdropConfig::from_params(MaterialParams::new());
    assert_eq!(def.blur, DEFAULT_BACKDROP_BLUR);
    assert!(!def.needs_tone_filters());
    assert!(backdrop_color_matrix(def).is_none());
    assert_eq!(backdrop_filter_plan(def), vec![BackdropFilterSpec::GaussianBlur { radius: DEFAULT_BACKDROP_BLUR }]);

    // Monochrome (saturation = 0) uses exact Rec. 709 luma weights on every RGB row.
    let mono = backdrop_color_matrix(BackdropConfig::from_params(MaterialParams::new().saturation(0.0)))
        .expect("mono matrix");
    let m = mono.0;
    for row in 0..3 {
        let base = row * 5;
        assert!((m[base] - 0.2126).abs() < 1e-6);
        assert!((m[base + 1] - 0.7152).abs() < 1e-6);
        assert!((m[base + 2] - 0.0722).abs() < 1e-6);
        assert_eq!(m[base + 3], 0.0);
        assert_eq!(m[base + 4], 0.0);
    }
    assert_eq!(&m[15..20], &[0.0, 0.0, 0.0, 1.0, 0.0]);

    // Combined saturation + brightness + lift preserves neutral white gain + lift.
    let combo = backdrop_color_matrix(BackdropConfig::from_params(
        MaterialParams::new().saturation(1.6).brightness(0.8).lift(0.1),
    ))
    .expect("combo matrix");
    for row in 0..3 {
        let base = row * 5;
        let white_out = combo.0[base] + combo.0[base + 1] + combo.0[base + 2] + combo.0[base + 4];
        assert!((white_out - 0.9).abs() < 1e-5, "white row {row}: got {white_out}");
    }

    // highlights(0.5) must NOT linearly scale dark pixels via colorMatrix; it emits
    // CompressLuminance { amount: 0.5 } so dark regions remain untouched.
    let hi_cfg = BackdropConfig::from_params(MaterialParams::new().highlights(0.5));
    assert!(hi_cfg.needs_tone_filters());
    assert!(backdrop_color_matrix(hi_cfg).is_none(), "highlights must not modify Rec. 709 colorMatrix");
    assert_eq!(
        backdrop_filter_plan(hi_cfg),
        vec![
            BackdropFilterSpec::GaussianBlur { radius: DEFAULT_BACKDROP_BLUR },
            BackdropFilterSpec::CompressLuminance { amount: 0.5 },
        ],
    );

    // shadows(0.2) uses the ColorInvert -> CompressLuminance -> ColorInvert sandwich without
    // modifying colorMatrix or blowing out highlights.
    let sh_cfg = BackdropConfig::from_params(MaterialParams::new().blur(0.0).shadows(0.2));
    assert!(sh_cfg.needs_tone_filters());
    assert!(backdrop_color_matrix(sh_cfg).is_none(), "shadows must not modify Rec. 709 colorMatrix");
    assert_eq!(
        backdrop_filter_plan(sh_cfg),
        vec![
            BackdropFilterSpec::ColorInvert,
            BackdropFilterSpec::CompressLuminance { amount: 0.2 },
            BackdropFilterSpec::ColorInvert,
        ],
    );

    // Combined chain keeps exact order: blur -> Rec. 709 colorMatrix -> highlights -> shadow sandwich.
    let full_cfg = BackdropConfig::from_params(
        MaterialParams::new().blur(16.0).saturation(1.4).highlights(0.8).shadows(0.15),
    );
    let plan = backdrop_filter_plan(full_cfg);
    assert_eq!(plan.len(), 6);
    assert_eq!(plan[0], BackdropFilterSpec::GaussianBlur { radius: 16.0 });
    assert!(matches!(plan[1], BackdropFilterSpec::ColorMatrix(_)));
    assert!(matches!(plan[2], BackdropFilterSpec::CompressLuminance { amount } if (amount - 0.2).abs() < 1e-6));
    assert_eq!(plan[3], BackdropFilterSpec::ColorInvert);
    assert!(matches!(plan[4], BackdropFilterSpec::CompressLuminance { amount } if (amount - 0.15).abs() < 1e-6));
    assert_eq!(plan[5], BackdropFilterSpec::ColorInvert);
}

#[test]
fn backdrop_union_overlap_masks_and_slot_param_resync_detection() {
    use crate::native_view::cutout::MaskPlan;

    // Disjoint, edge-touching, and zero-alpha upper backdrops produce MaskPlan::None.
    let lower = [10.0, 20.0, 200.0, 100.0];
    let empty_mask = compute_backdrop_mask(lower, &[
        ([210.0, 20.0, 50.0, 50.0], 8.0, 1.0), // edge-touching right
        ([10.0, 120.0, 50.0, 50.0], 8.0, 1.0), // edge-touching bottom
        ([40.0, 40.0, 60.0, 40.0], 10.0, 0.0), // hidden zero alpha
    ]);
    assert_eq!(empty_mask.plan, MaskPlan::None);
    assert_eq!(backdrop_mask_digest(&empty_mask), 0);

    // Single overlapping upper backdrop uses EvenOddCutouts with clamped corner radii.
    let one_mask = compute_backdrop_mask(lower, &[([50.0, 45.0, 80.0, 40.0], 99.0, 1.0)]);
    assert_eq!(one_mask.plan, MaskPlan::EvenOddCutouts);
    assert_eq!(one_mask.cutouts.len(), 1);
    assert_eq!(one_mask.cutouts[0].rect, [40.0, 25.0, 80.0, 40.0]);
    assert_eq!(one_mask.cutouts[0].radii, [20.0; 4]);
    let d1 = backdrop_mask_digest(&one_mask);
    assert_ne!(d1, 0);
    let moved_mask = compute_backdrop_mask(lower, &[([52.0, 45.0, 80.0, 40.0], 99.0, 1.0)]);
    assert_ne!(backdrop_mask_digest(&moved_mask), d1);

    // Two overlapping upper backdrops decompose via union-aware DisjointVisibleRects so their
    // intersection NEVER cancels under even-odd parity and re-exposes the lower backdrop!
    let two_overlapping = compute_backdrop_mask(lower, &[
        ([30.0, 30.0, 80.0, 60.0], 12.0, 1.0), // local [20..100, 10..70]
        ([70.0, 50.0, 80.0, 60.0], 12.0, 1.0), // local [60..140, 30..90], overlaps in [60..100, 30..70]
    ]);
    assert!(
        matches!(two_overlapping.plan, MaskPlan::DisjointVisibleRects(_)),
        "overlapping upper backdrops must switch to DisjointVisibleRects (non-zero fill)"
    );
    assert!(two_overlapping.occludes_point(80.0, 50.0), "overlap intersection must stay occluded");
    assert!(two_overlapping.occludes_point(30.0, 20.0), "upper A-only region must stay occluded");
    assert!(two_overlapping.occludes_point(120.0, 80.0), "upper B-only region must stay occluded");
    assert!(!two_overlapping.occludes_point(5.0, 5.0), "uncovered lower corner must stay visible");
    assert!(!two_overlapping.occludes_point(180.0, 50.0), "uncovered lower right must stay visible");

    // Full cover produces MaskPlan::FullyOccluded.
    let full = compute_backdrop_mask(lower, &[([0.0, 0.0, 300.0, 200.0], 0.0, 1.0)]);
    assert_eq!(full.plan, MaskPlan::FullyOccluded);
    assert!(full.occludes_point(100.0, 50.0));

    // slots_match_draws detects every Backdrop param knob change AND overlap/order changes.
    let base_params = MaterialParams::new()
        .blur(20.0).saturation(1.4).brightness(0.9).lift(0.05).highlights(0.9).shadows(0.1);
    let base_draw = MaterialDraw {
        id: NodeId(30),
        material: SystemMaterial::Backdrop,
        rect: [20.0, 40.0, 400.0, 200.0],
        radius: 24.0,
        continuous: true,
        opacity: 1.0,
        params: base_params,
    };
    let slot = MaterialSlotState {
        material: SystemMaterial::Backdrop,
        owner: Some(NodeId(30)),
        shape: Some(([10.0, 20.0, 200.0, 100.0], 12.0, true)),
        shown: Some(1.0),
        ve_config: None,
        fade: None,
        backdrop: Some(BackdropConfig::from_params(base_params)),
        backdrop_cutout_digest: 0,
    };
    let resolve_on = |m, p| Mode::Synced.resolve_draw_with(m, p, true, true, true);
    assert!(slots_match_draws(&[slot], &[base_draw], 2.0, resolve_on));
    for tweaked in [
        base_params.blur(12.0), base_params.saturation(0.8), base_params.brightness(1.1),
        base_params.lift(-0.05), base_params.highlights(0.75), base_params.shadows(0.25),
    ] {
        assert!(!slots_match_draws(&[slot], &[MaterialDraw { params: tweaked, ..base_draw }], 2.0, resolve_on));
    }

    let upper_draw = MaterialDraw {
        id: NodeId(31),
        material: SystemMaterial::Backdrop,
        rect: [100.0, 90.0, 160.0, 80.0],
        radius: 16.0,
        continuous: false,
        opacity: 1.0,
        params: MaterialParams::new(),
    };
    let upper_slot = MaterialSlotState {
        material: SystemMaterial::Backdrop,
        owner: Some(NodeId(31)),
        shape: Some(([50.0, 45.0, 80.0, 40.0], 8.0, false)),
        shown: Some(1.0),
        ve_config: None,
        fade: None,
        backdrop: Some(BackdropConfig::from_params(MaterialParams::new())),
        backdrop_cutout_digest: 0,
    };
    assert!(!slots_match_draws(&[slot, upper_slot], &[base_draw, upper_draw], 2.0, resolve_on));
    let expected_digest = backdrop_mask_digest(&compute_backdrop_mask(
        [10.0, 20.0, 200.0, 100.0],
        &[([50.0, 45.0, 80.0, 40.0], 8.0, 1.0)],
    ));
    let masked_lower = MaterialSlotState { backdrop_cutout_digest: expected_digest, ..slot };
    assert!(slots_match_draws(&[masked_lower, upper_slot], &[base_draw, upper_draw], 2.0, resolve_on));
    assert!(!slots_match_draws(&[masked_lower, upper_slot], &[upper_draw, base_draw], 2.0, resolve_on));
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_live {
    use super::*;
    use crate::system_material::CONTENT_LAYER_Z_POSITION;
    use crate::system_material::macos::{MaskCache, Materials};
    use rune_objc::app_kit::{NSImageResizingMode, NSVisualEffectMaterial};
    #[cfg(feature = "macos-backdrop")]
    use rune_objc::{BOOL, from_objc_bool};
    use rune_objc::{AnyObject, CGPoint, CGRect, CGSize, NO, Retained, YES, lookup_class, msg_send};

    fn make_offwindow_view_and_layer() -> (Retained<AnyObject>, Retained<AnyObject>) {
        let ns_view = lookup_class(c"NSView").expect("AppKit NSView");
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
            let view = Retained::from_retained(raw).expect("NSView init");
            let (): () = msg_send![&view, setWantsLayer: YES];
            view
        };
        let ca_layer = lookup_class(c"CALayer").expect("QuartzCore CALayer");
        // SAFETY: creates a plain CALayer and attaches it to `view`'s backing layer.
        let cpu_layer: Retained<AnyObject> = unsafe {
            let raw: *mut AnyObject = msg_send![ca_layer, new];
            let layer = Retained::from_retained(raw).expect("CALayer new");
            let root: *mut AnyObject = msg_send![&view, layer];
            let root = root.as_ref().expect("content view layer");
            let (): () = msg_send![&layer, setOpaque: NO];
            let (): () = msg_send![&layer, setZPosition: CONTENT_LAYER_Z_POSITION];
            let (): () = msg_send![root, addSublayer: layer.as_ptr()];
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
        assert_eq!(ix1.resizing_mode(), NSImageResizingMode(0));
        assert!(ix1.cap_insets().left > 0.0 && ix1.cap_insets().top == 0.0);

        let iy = cache.get(ky).expect("y mask image");
        assert_eq!(iy.resizing_mode(), NSImageResizingMode(0));
        assert!(iy.cap_insets().top > 0.0 && iy.cap_insets().left == 0.0);

        let i2d = cache.get(k2d).expect("2d mask image");
        assert_eq!(i2d.resizing_mode(), NSImageResizingMode(0));
        assert!(i2d.cap_insets().left > 0.0);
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

    // TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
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

    // TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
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

    #[test]
    fn macos_backdrop_material_live_and_fallback() {
        crate::testing::on_main();
    }

    // TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
    fn macos_backdrop_material_live_and_fallback_body(_mtm: objc2::MainThreadMarker) {
        let (view, layer) = make_offwindow_view_and_layer();
        let mut materials = Materials::new_with_mode(Mode::Synced);
        assert!(materials.update_cpu_for_view(true, true, &view, &layer));

        #[cfg(not(feature = "macos-backdrop"))]
        {
            assert_eq!(Mode::Synced.resolve(SystemMaterial::Backdrop), SystemMaterial::Popover);
            let fallback_draw = [draw(
                SystemMaterial::Backdrop,
                MaterialParams::new().blur(24.0).brightness(0.9).lift(0.05),
            )];
            materials.present(&fallback_draw, 2.0, || ());
            assert_eq!(materials.slot_material(0), Some(SystemMaterial::Popover));
            assert!(materials.matches_for_test(&fallback_draw, 2.0));
        }

        #[cfg(feature = "macos-backdrop")]
        {
            let lower_params = MaterialParams::new()
                .blur(20.0)
                .saturation(1.5)
                .brightness(0.9)
                .lift(0.05)
                .highlights(0.85)
                .shadows(0.10);
            let lower = MaterialDraw {
                id: NodeId(70),
                material: SystemMaterial::Backdrop,
                rect: [20.0, 20.0, 200.0, 100.0],
                radius: 20.0,
                continuous: true,
                opacity: 1.0,
                params: lower_params,
            };
            let upper = MaterialDraw {
                id: NodeId(71),
                material: SystemMaterial::Backdrop,
                rect: [60.0, 40.0, 100.0, 60.0],
                radius: 16.0,
                continuous: false,
                opacity: 1.0,
                params: MaterialParams::new().blur(12.0),
            };
            materials.present(&[lower, upper], 2.0, || ());
            if materials.slot_material(0) == Some(SystemMaterial::Backdrop) {
                assert_eq!(materials.slot_material(1), Some(SystemMaterial::Backdrop));
                let v0 = materials.slot_view(0).expect("lower backdrop view");
                let v0_ptr = v0 as *const AnyObject as usize;
                let v1 = materials.slot_view(1).expect("upper backdrop view");
                // SAFETY: live main-thread layer-hosting backdrop NSViews created by Materials.
                unsafe {
                    let l0: *mut AnyObject = msg_send![v0, layer];
                    let l0 = l0.as_ref().expect("lower CABackdropLayer");
                    let l1: *mut AnyObject = msg_send![v1, layer];
                    let l1 = l1.as_ref().expect("upper CABackdropLayer");
                    let backdrop_cls = lookup_class(c"CABackdropLayer").expect("CABackdropLayer");
                    let is_backdrop: BOOL =
                        msg_send![l0, isKindOfClass: std::ptr::from_ref(backdrop_cls)];
                    assert!(from_objc_bool(is_backdrop), "Backdrop slot must host CABackdropLayer");
                    let filters: *mut AnyObject = msg_send![l0, filters];
                    let filter_count: usize =
                        msg_send![filters.as_ref().expect("CAFilter array"), count];
                    assert_eq!(filter_count, 6, "blur + colorMatrix + highlights + shadow sandwich");
                    let mask0: *mut AnyObject = msg_send![l0, mask];
                    let mask1: *mut AnyObject = msg_send![l1, mask];
                    assert!(!mask0.is_null(), "overlapping upper backdrop must punch cutout in lower");
                    assert!(mask1.is_null(), "topmost backdrop has no cutout mask");
                }

                // Param-only mutation invalidates static match and updates filters in place.
                let lower_retuned = MaterialDraw { params: lower_params.blur(8.0), ..lower };
                assert!(!materials.matches_for_test(&[lower_retuned, upper], 2.0));
                materials.present(&[lower_retuned, upper], 2.0, || ());
                assert_eq!(materials.slot_view(0).unwrap() as *const AnyObject as usize, v0_ptr);

                // Moving upper backdrop away clears the lower backdrop's cutout mask.
                let upper_disjoint = MaterialDraw { rect: [260.0, 40.0, 100.0, 60.0], ..upper };
                assert!(!materials.matches_for_test(&[lower_retuned, upper_disjoint], 2.0));
                materials.present(&[lower_retuned, upper_disjoint], 2.0, || ());
                let v0_after = materials.slot_view(0).expect("lower backdrop view");
                // SAFETY: reads mask on live main-thread CABackdropLayer.
                unsafe {
                    let l0: *mut AnyObject = msg_send![v0_after, layer];
                    let mask0: *mut AnyObject = msg_send![l0.as_ref().expect("layer"), mask];
                    assert!(mask0.is_null(), "disjoint upper backdrop must clear lower cutout mask");
                }
            }
        }
    }

    crate::testing::register_main_thread_tests! {
        macos_visual_effect_updates_material_and_mask_in_place_preserving_corners
            => macos_visual_effect_updates_material_and_mask_in_place_preserving_corners_body,
        macos_glass_slot_ignores_visual_effect_material_and_fade_safely
            => macos_glass_slot_ignores_visual_effect_material_and_fade_safely_body,
        macos_backdrop_material_live_and_fallback
            => macos_backdrop_material_live_and_fallback_body,
    }
}