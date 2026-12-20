use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::android::{android_accent_from_argb, color_from_argb};
use super::linux::{PortalAccent, parse_xdg_accent_rgb};
use super::macos::{
    LazyAccentCache, RESOLVED_BOTH, RESOLVED_DARK, RESOLVED_LIGHT, refresh_mask, scheme_bit,
    scheme_polarity_mask,
};
use super::windows::{
    AccentCache, color_from_colorref, is_immersive_color_set_area, try_windows_accent_from_rgba8,
    try_windows_accent_from_rgba8_with_selection, windows_accent_from_rgba8,
};
use super::{SystemAccent, color_from_srgb_rgba8};
use crate::{Color, Cx, El, Env, Runtime, el, memo};

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[test]
fn the_default_is_macos_blue_with_rings_at_half() {
    let a = SystemAccent::DEFAULT;
    assert_eq!(
        (a.accent(false).hex(), a.accent(true).hex()),
        ("#007affff".into(), "#0a84ffff".into())
    );
    assert_eq!(
        (a.focus(false).hex(), a.focus(true).hex()),
        ("#007aff80".into(), "#0a84ff80".into())
    );
    assert_eq!(
        (a.selection(false).hex(), a.selection(true).hex()),
        ("#007aff4d".into(), "#0a84ff4d".into())
    );
}

#[test]
fn srgb_rgba8_decodes_once_without_double_gamma_and_keeps_linear_alpha() {
    // Every 8-bit sRGB value round-trips through `srgb_decode` -> `srgb_encode`.
    for v in 0u8..=255 {
        let c = color_from_srgb_rgba8(v, v, v, v);
        let want_rgb = crate::color::srgb_decode(f32::from(v) / 255.0);
        let want_a = f32::from(v) / 255.0;
        assert!((c.r - want_rgb).abs() < 1e-6);
        assert!((c.g - want_rgb).abs() < 1e-6);
        assert!((c.b - want_rgb).abs() < 1e-6);
        assert!((c.a - want_a).abs() < 1e-6);
        let enc = (crate::color::srgb_encode(c.r) * 255.0).round() as u8;
        assert_eq!(enc, v);
    }

    // WinUI default light AccentDark1 (#005FB8): decoded once, neither raw sRGB nor double-decoded.
    let win_light = color_from_srgb_rgba8(0x00, 0x5f, 0xb8, 0xff);
    let raw_g = f32::from(0x5fu8) / 255.0;
    let double_g = crate::color::srgb_decode(crate::color::srgb_decode(raw_g));
    assert_eq!(win_light.hex(), "#005fb8ff");
    assert!(win_light.g < raw_g && win_light.g > double_g);

    // Straight alpha stays linear rather than passing through `srgb_decode`.
    let half_alpha = color_from_srgb_rgba8(0x80, 0x80, 0x80, 0x80);
    assert!((half_alpha.a - 128.0 / 255.0).abs() < 1e-6);
    assert!(half_alpha.a > half_alpha.r * 2.0);

    // Endpoints and macOS default parity.
    assert_eq!(color_from_srgb_rgba8(0, 0, 0, 0), Color::TRANSPARENT);
    assert_eq!(color_from_srgb_rgba8(255, 255, 255, 255), Color::WHITE);
    assert_eq!(
        color_from_srgb_rgba8(0x00, 0x7a, 0xff, 0xff).hex(),
        SystemAccent::DEFAULT.accent(false).hex()
    );
    assert_eq!(
        color_from_srgb_rgba8(0x0a, 0x84, 0xff, 0xff).hex(),
        SystemAccent::DEFAULT.accent(true).hex()
    );
}

#[test]
fn windows_accent_maps_light_dark1_and_dark_light2_with_contrast_and_fallback() {
    // Windows 11 default blue: AccentDark1 (#005FB8) for light, AccentLight2 (#60CDFF) for dark.
    let win_blue = windows_accent_from_rgba8(
        Some([0x00, 0x5f, 0xb8, 0xff]),
        Some([0x60, 0xcd, 0xff, 0xff]),
    );
    assert_eq!(win_blue.accent(false).hex(), "#005fb8ff");
    assert_eq!(win_blue.accent(true).hex(), "#60cdffff");
    assert_eq!(win_blue.focus(false).hex(), "#005fb880");
    assert_eq!(win_blue.focus(true).hex(), "#60cdff80");
    assert!((win_blue.focus(false).a - 0.5).abs() < 1e-6);
    assert!((win_blue.focus(true).a - 0.5).abs() < 1e-6);
    assert!(
        win_blue.accent(true).luminance() > win_blue.accent(false).luminance(),
        "dark-mode AccentLight2 must be brighter than light-mode AccentDark1",
    );

    // Any missing WinRT reading falls back cleanly to SystemAccent::DEFAULT.
    assert_eq!(
        windows_accent_from_rgba8(None, Some([0x60, 0xcd, 0xff, 0xff])),
        SystemAccent::DEFAULT
    );
    assert_eq!(
        windows_accent_from_rgba8(Some([0x00, 0x5f, 0xb8, 0xff]), None),
        SystemAccent::DEFAULT
    );
    assert_eq!(windows_accent_from_rgba8(None, None), SystemAccent::DEFAULT);
    assert_eq!(
        try_windows_accent_from_rgba8(None, Some([0x60, 0xcd, 0xff, 0xff])),
        None
    );
    assert_eq!(
        try_windows_accent_from_rgba8(Some([0x00, 0x5f, 0xb8, 0xff]), None),
        None
    );
}

#[test]
fn accent_cache_refreshes_on_immersive_color_set_and_preserves_on_error() {
    let blue = windows_accent_from_rgba8(
        Some([0x00, 0x5f, 0xb8, 0xff]),
        Some([0x60, 0xcd, 0xff, 0xff]),
    );
    let purple = windows_accent_from_rgba8(
        Some([0x6b, 0x2f, 0xa0, 0xff]),
        Some([0xc9, 0x9b, 0xff, 0xff]),
    );
    let teal = windows_accent_from_rgba8(
        Some([0x00, 0x6b, 0x6b, 0xff]),
        Some([0x5e, 0xe8, 0xe8, 0xff]),
    );

    let cache = AccentCache::new();
    let reads = AtomicUsize::new(0);
    let first = cache.get_or_init(|| {
        reads.fetch_add(1, Ordering::Relaxed);
        Some(blue)
    });
    assert_eq!(first, blue);
    // Cached fast path does not call the reader again.
    let second = cache.get_or_init(|| {
        reads.fetch_add(1, Ordering::Relaxed);
        Some(purple)
    });
    assert_eq!(second, blue);
    assert_eq!(reads.load(Ordering::Relaxed), 1);

    // Unrelated WM_SETTINGCHANGE areas are ignored without touching UISettings.
    for other in [
        "",
        "Environment",
        "Intl",
        "Policy",
        "ImmersiveColor",
        "ImmersiveColorSet2",
    ] {
        let area = utf16(other);
        let changed = cache.refresh_if(is_immersive_color_set_area(Some(&area)), || {
            reads.fetch_add(1, Ordering::Relaxed);
            Some(purple)
        });
        assert!(
            !changed,
            "unrelated area {other:?} must not trigger refresh"
        );
    }
    assert_eq!(reads.load(Ordering::Relaxed), 1);

    // Case-insensitive "ImmersiveColorSet" updates the cache and signals redraw once.
    let area = utf16("immersivecolorset");
    assert!(cache.refresh_if(is_immersive_color_set_area(Some(&area)), || Some(purple)));
    assert_eq!(cache.get_or_init(|| None), purple);

    // Duplicate broadcast (e.g. sibling window or trailing ColorValuesChanged) is a no-op.
    let exact = utf16("ImmersiveColorSet");
    assert!(!cache.refresh_if(is_immersive_color_set_area(Some(&exact)), || Some(purple)));

    // Transient WinRT failure keeps the last valid accent instead of resetting to macOS blue.
    assert!(!cache.refresh_if(is_immersive_color_set_area(Some(&exact)), || None));
    assert_eq!(cache.get_or_init(|| None), purple);

    // Generic WM_SETTINGCHANGE (lParam == 0 -> None) also triggers refresh.
    assert!(cache.refresh_if(is_immersive_color_set_area(None), || Some(teal)));
    assert_eq!(cache.get_or_init(|| None), teal);

    // `reread` updates on success and preserves the cached accent on failure.
    assert_eq!(cache.reread(|| None), teal);
    assert_eq!(cache.reread(|| Some(blue)), blue);

    // An uninitialized cache falls back to SystemAccent::DEFAULT when the OS reader fails.
    let empty = AccentCache::new();
    assert_eq!(empty.get_or_init(|| None), SystemAccent::DEFAULT);
    assert!(empty.store(purple));
    assert_eq!(empty.get_or_init(|| None), purple);
}

#[test]
fn headless_runtime_defaults_to_macos_blue_and_reruns_on_windows_accent() {
    struct Probe {
        accent: Rc<Cell<Color>>,
        focus: Rc<Cell<Color>>,
        memo_runs: Rc<Cell<u32>>,
    }

    let seen_accent = Rc::new(Cell::new(Color::TRANSPARENT));
    let seen_focus = Rc::new(Cell::new(Color::TRANSPARENT));
    let memo_runs = Rc::new(Cell::new(0u32));

    let mut rt = Runtime::new(
        Probe {
            accent: seen_accent.clone(),
            focus: seen_focus.clone(),
            memo_runs: memo_runs.clone(),
        },
        |s: &Probe, cx: &mut Cx<Probe>| -> El {
            s.accent.set(cx.accent());
            s.focus.set(cx.focus_color());
            let mc = s.memo_runs.clone();
            el().child(memo("win-accent", 0u8, move || {
                mc.set(mc.get() + 1);
                el().size(10.0, 10.0)
            }))
        },
        (100.0, 40.0),
        Env::new(false, 1.0),
    );

    // Headless runs report SystemAccent::DEFAULT regardless of the host OS accent.
    rt.frame(0.0);
    assert_eq!(seen_accent.get(), SystemAccent::DEFAULT.accent(false));
    assert_eq!(seen_focus.get(), SystemAccent::DEFAULT.focus(false));
    assert_eq!(memo_runs.get(), 1);

    // Applying a Windows WinUI accent pair updates light (AccentDark1) and invalidates memos.
    let win_accent = windows_accent_from_rgba8(
        Some([0x00, 0x5f, 0xb8, 0xff]),
        Some([0x60, 0xcd, 0xff, 0xff]),
    );
    rt.set_system_accent(win_accent);
    rt.frame(0.1);
    assert_eq!(seen_accent.get().hex(), "#005fb8ff");
    assert_eq!(seen_focus.get().hex(), "#005fb880");
    assert_eq!(memo_runs.get(), 2);

    // Switching to dark picks AccentLight2 and invalidates memos again.
    rt.set_system_dark(true);
    rt.frame(0.2);
    assert_eq!(seen_accent.get().hex(), "#60cdffff");
    assert_eq!(seen_focus.get().hex(), "#60cdff80");
    assert_eq!(memo_runs.get(), 3);
}

#[test]
fn xdg_accent_rgb_validates_bounds_rejects_nan_and_decodes_once() {
    // Endpoints and -0.0 normalization.
    assert_eq!(
        parse_xdg_accent_rgb(0.0, 0.0, 0.0),
        Some(Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0
        })
    );
    let neg_zero = parse_xdg_accent_rgb(-0.0, 0.0, 1.0).expect("-0.0 is within 0..=1");
    assert!(!neg_zero.r.is_sign_negative() && neg_zero.r == 0.0);
    assert_eq!(neg_zero.b, 1.0);
    assert_eq!(parse_xdg_accent_rgb(1.0, 1.0, 1.0), Some(Color::WHITE));

    // Single sRGB decode (GNOME default blue #3584e4).
    let r = f64::from(0x35u8) / 255.0;
    let g = f64::from(0x84u8) / 255.0;
    let b = f64::from(0xe4u8) / 255.0;
    let gnome_blue = parse_xdg_accent_rgb(r, g, b).expect("valid sRGB triple");
    assert_eq!(gnome_blue.hex(), "#3584e4ff");
    assert!(gnome_blue.g < g as f32);

    // Out-of-range, NaN, and infinity rejected in every channel slot.
    for bad in [
        -1.0,
        -0.0001,
        1.0001,
        2.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(
            parse_xdg_accent_rgb(bad, 0.5, 0.5),
            None,
            "r={bad:?} must be rejected"
        );
        assert_eq!(
            parse_xdg_accent_rgb(0.5, bad, 0.5),
            None,
            "g={bad:?} must be rejected"
        );
        assert_eq!(
            parse_xdg_accent_rgb(0.5, 0.5, bad),
            None,
            "b={bad:?} must be rejected"
        );
    }
}

#[test]
fn portal_accent_slot_tracks_changes_and_ignores_invalid_updates() {
    let slot = PortalAccent::new();
    assert_eq!(slot.get(), None);

    // Invalid initial values leave the slot unanswered (caller falls back to DEFAULT).
    assert!(!slot.record_rgb(-1.0, -1.0, -1.0));
    assert!(!slot.record_rgb(f64::NAN, 0.5, 0.5));
    assert!(!slot.record_rgb(0.5, 1.5, 0.5));
    assert_eq!(slot.get(), None);

    // First valid value populates slot and signals redraw; duplicate is a no-op.
    assert!(slot.record_rgb(0.0, 0.5, 1.0));
    let stored = slot.get().expect("valid accent stored");
    assert_eq!(stored.accent(false), stored.accent(true));
    assert!((stored.focus(false).a - 0.5).abs() < 1e-6);
    assert!((stored.selection(false).a - 0.3).abs() < 1e-6);
    assert!(!slot.record_rgb(0.0, 0.5, 1.0));

    // Subsequent invalid/NaN readings do not clobber the cached valid accent.
    assert!(!slot.record_rgb(f64::NAN, 0.0, 0.0));
    assert!(!slot.record_rgb(1.2, 0.0, 0.0));
    assert_eq!(slot.get(), Some(stored));

    // A new valid colour updates and signals redraw.
    assert!(slot.record_rgb(1.0, 0.25, 0.0));
    assert_ne!(slot.get(), Some(stored));
}

#[test]
fn android_argb_conversion_and_selection_override() {
    // Signed Kotlin Int (`0xFF1A73E8.toInt()`) cast to `u32` preserves alpha & RGB.
    let kotlin_blue: i32 = 0xff1a_73e8_u32 as i32;
    assert_eq!(kotlin_blue as u32, 0xff1a_73e8);
    assert_eq!(color_from_argb(kotlin_blue as u32).hex(), "#1a73e8ff");
    assert_eq!(color_from_argb(0x0000_0000), Color::TRANSPARENT);
    assert_eq!(color_from_argb(0xffff_ffff), Color::WHITE);

    // Translucent selection highlight keeps straight linear alpha.
    let sel = color_from_argb(0x661a_73e8);
    assert_eq!(sel.hex(), "#1a73e866");
    assert!((sel.a - f32::from(0x66u8) / 255.0).abs() < 1e-6);

    // Missing accent and selection fall back to SystemAccent::DEFAULT.
    assert_eq!(android_accent_from_argb(None, None), SystemAccent::DEFAULT);

    // Accent alone derives 50% focus and 30% selection tint.
    let accent_only = android_accent_from_argb(Some(0xff1a_73e8), None);
    assert_eq!(accent_only.accent(false).hex(), "#1a73e8ff");
    assert_eq!(accent_only.accent(true).hex(), "#1a73e8ff");
    assert!((accent_only.focus(false).a - 0.5).abs() < 1e-6);
    assert!((accent_only.selection(false).a - 0.3).abs() < 1e-6);

    // Explicit `textColorHighlight` overrides selection without changing accent or focus.
    let with_sel = android_accent_from_argb(Some(0xff1a_73e8), Some(0x66ff_5500));
    assert_eq!(with_sel.accent(false).hex(), "#1a73e8ff");
    assert_eq!(with_sel.selection(false).hex(), "#ff550066");
    assert_eq!(with_sel.selection(true).hex(), "#ff550066");

    // Selection alone keeps DEFAULT accent while overriding selection.
    let sel_only = android_accent_from_argb(None, Some(0x8022_aa44));
    assert_eq!(sel_only.accent(false), SystemAccent::DEFAULT.accent(false));
    assert_eq!(sel_only.selection(true).hex(), "#22aa4480");
}

#[test]
fn windows_colorref_decodes_bgr_and_sets_selection() {
    // COLORREF is 0x00BBGGRR: #0078D7 -> 0x00_D7_78_00. High byte is ignored.
    assert_eq!(color_from_colorref(0x00d7_7800).hex(), "#0078d7ff");
    assert_eq!(color_from_colorref(0xffd7_7800).hex(), "#0078d7ff");
    assert_eq!(color_from_colorref(0x00ff_ffff), Color::WHITE);
    assert_eq!(
        color_from_colorref(0x0000_0000),
        Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0
        }
    );

    let a = try_windows_accent_from_rgba8_with_selection(
        Some([0x00, 0x5f, 0xb8, 0xff]),
        Some([0x60, 0xcd, 0xff, 0xff]),
        Some(0x00d7_7800),
    )
    .expect("complete Windows accent + highlight");
    assert_eq!(a.accent(false).hex(), "#005fb8ff");
    assert_eq!(a.accent(true).hex(), "#60cdffff");
    assert_eq!(a.selection(false).hex(), "#0078d7ff");
    assert_eq!(a.selection(true).hex(), "#0078d7ff");
}

#[test]
fn env_defaults_selection_color_memo_invalidation_and_core_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);

    let default_env = Env::default();
    assert!(default_env.system_dark);
    assert_eq!(default_env.scale, 1.0);

    let seen_sel = Rc::new(Cell::new(Color::TRANSPARENT));
    let seen_rt = Rc::new(Cell::new(true));
    let memo_runs = Rc::new(Cell::new(0u32));
    type SelProbe = (Rc<Cell<Color>>, Rc<Cell<bool>>, Rc<Cell<u32>>);
    let mut rt = Runtime::new(
        (seen_sel.clone(), seen_rt.clone(), memo_runs.clone()),
        |s: &SelProbe, cx: &mut Cx<SelProbe>| -> El {
            s.0.set(cx.selection_color());
            s.1.set(cx.system_reduced_transparency());
            let mc = s.2.clone();
            el().child(memo("sel-color", 0u8, move || {
                mc.set(mc.get() + 1);
                el().size(10.0, 10.0)
            }))
        },
        (100.0, 40.0),
        default_env,
    );
    rt.frame(0.0);
    assert_eq!(seen_sel.get(), SystemAccent::DEFAULT.selection(true));
    assert!(!seen_rt.get());
    assert_eq!(memo_runs.get(), 1);

    // Changing ONLY `selection` rebuilds the view and invalidates memos.
    let light_sel = color_from_srgb_rgba8(0xb3, 0xd7, 0xff, 0xff);
    let dark_sel = color_from_srgb_rgba8(0x3f, 0x63, 0x8b, 0xff);
    rt.set_system_accent(SystemAccent::DEFAULT.with_selection(light_sel, dark_sel));
    rt.frame(0.1);
    assert_eq!(seen_sel.get().hex(), "#3f638bff");
    assert_eq!(memo_runs.get(), 2);

    rt.set_system_dark(false);
    rt.frame(0.2);
    assert_eq!(seen_sel.get().hex(), "#b3d7ffff");
    assert_eq!(memo_runs.get(), 3);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_ui_settings_reads_valid_accent_on_calling_and_worker_thread() {
    let check = |a: SystemAccent| {
        for dark in [false, true] {
            let c = a.accent(dark);
            for ch in [c.r, c.g, c.b, c.a] {
                assert!(
                    ch.is_finite() && (0.0..=1.0).contains(&ch),
                    "invalid channel {ch} in {c:?}"
                );
            }
            let f = a.focus(dark);
            assert!((f.a - c.a * 0.5).abs() < 1e-6);
            let s = a.selection(dark);
            for ch in [s.r, s.g, s.b, s.a] {
                assert!(
                    ch.is_finite() && (0.0..=1.0).contains(&ch),
                    "invalid selection channel {ch} in {s:?}"
                );
            }
        }
    };
    let direct = super::windows::read();
    if let Some(a) = direct {
        check(a);
    }
    let worker = std::thread::spawn(super::windows::read)
        .join()
        .expect("worker thread panicked");
    if let Some(a) = worker {
        check(a);
    }
    assert_eq!(direct, worker);
}

#[test]
fn macos_lazy_accent_resolves_one_polarity_and_merges_without_clobbering() {
    let cache = LazyAccentCache::new();
    assert_eq!(cache.state(), 0);
    assert_eq!(cache.resolved_mask(), 0);
    assert_eq!(cache.snapshot().1, SystemAccent::DEFAULT);

    let dark_a = Color { r: 0.6, g: 0.2, b: 0.9, a: 1.0 };
    let dark_f = Color { r: 0.6, g: 0.2, b: 0.9, a: 0.75 };
    let dark_s = Color { r: 0.4, g: 0.1, b: 0.7, a: 0.4 };
    let (s1, a1) = cache.merge_resolved(None, Some([Some(dark_a), Some(dark_f), Some(dark_s)]));
    assert_ne!(s1, 0);
    assert_eq!(cache.resolved_mask(), RESOLVED_DARK);
    assert_eq!(a1.accent(true), dark_a);
    assert_eq!(a1.focus(true), dark_f);
    assert_eq!(a1.selection(true), dark_s);
    assert_eq!(a1.accent(false), SystemAccent::DEFAULT.accent(false));
    assert_eq!(a1.focus(false), SystemAccent::DEFAULT.focus(false));
    assert_eq!(a1.selection(false), SystemAccent::DEFAULT.selection(false));

    // Re-merging an already-resolved polarity leaves the stored colour and stamp unchanged.
    let other = Color { r: 0.9, g: 0.1, b: 0.1, a: 1.0 };
    let (s1_dup, a1_dup) = cache.merge_resolved(None, Some([Some(other), None, None]));
    assert_eq!((s1_dup, a1_dup), (s1, a1));

    // Resolving light merges only the light slot (using default alpha fallbacks for None focus/selection).
    let light_a = Color { r: 0.5, g: 0.1, b: 0.8, a: 1.0 };
    let (s2, a2) = cache.merge_resolved(Some([Some(light_a), None, None]), None);
    assert_ne!(s2, s1);
    assert_eq!(cache.resolved_mask(), RESOLVED_BOTH);
    let expected_light = SystemAccent::new(light_a, dark_a);
    assert_eq!(a2.accent(false), light_a);
    assert_eq!(a2.focus(false), expected_light.focus(false));
    assert_eq!(a2.selection(false), expected_light.selection(false));
    assert_eq!((a2.accent(true), a2.focus(true), a2.selection(true)), (dark_a, dark_f, dark_s));
}

#[test]
fn macos_lazy_accent_missing_accent_marks_resolved_with_default() {
    let cache = LazyAccentCache::new();
    let unused = Color { r: 0.2, g: 0.8, b: 0.3, a: 1.0 };
    let (stamp, accent) = cache.merge_resolved(Some([None, Some(unused), Some(unused)]), None);
    assert_ne!(stamp, 0);
    assert_eq!(cache.resolved_mask(), RESOLVED_LIGHT);
    assert_eq!(accent, SystemAccent::DEFAULT);
}

#[test]
fn macos_lazy_accent_replace_clears_opposite_polarity_and_refresh_mask_stays_minimal() {
    let cache = LazyAccentCache::new();
    let old_l = Color { r: 0.1, g: 0.5, b: 0.2, a: 1.0 };
    let old_d = Color { r: 0.2, g: 0.7, b: 0.3, a: 1.0 };
    let (s1, _) = cache.merge_resolved(Some([Some(old_l), None, None]), Some([Some(old_d), None, None]));
    assert_eq!(cache.resolved_mask(), RESOLVED_BOTH);

    let new_d = Color { r: 0.9, g: 0.4, b: 0.1, a: 1.0 };
    let new_df = Color { r: 0.9, g: 0.4, b: 0.1, a: 0.6 };
    let new_ds = Color { r: 0.9, g: 0.4, b: 0.1, a: 0.35 };
    let (s2, a2) = cache.replace(None, Some([Some(new_d), Some(new_df), Some(new_ds)]));
    assert_ne!(s2, s1);
    assert_eq!(cache.resolved_mask(), RESOLVED_DARK);
    assert_eq!((a2.accent(true), a2.focus(true), a2.selection(true)), (new_d, new_df, new_ds));
    assert_eq!(a2.accent(false), SystemAccent::DEFAULT.accent(false));
    assert_eq!(a2.focus(false), SystemAccent::DEFAULT.focus(false));
    assert_eq!(a2.selection(false), SystemAccent::DEFAULT.selection(false));

    assert_eq!(refresh_mask(0, 0, || true), RESOLVED_DARK);
    assert_eq!(refresh_mask(0, 0, || false), RESOLVED_LIGHT);
    assert_eq!(refresh_mask(RESOLVED_LIGHT, 0, || panic!("single polarity must not query OS")), RESOLVED_LIGHT);
    assert_eq!(refresh_mask(RESOLVED_DARK, 0, || panic!("single polarity must not query OS")), RESOLVED_DARK);
    assert_eq!(refresh_mask(RESOLVED_BOTH, 0, || true), RESOLVED_DARK);
    assert_eq!(refresh_mask(RESOLVED_BOTH, 0, || false), RESOLVED_LIGHT);
    // Explicit app/window ColorScheme overrides stay included across notification refreshes.
    assert_eq!(refresh_mask(RESOLVED_BOTH, RESOLVED_LIGHT, || true), RESOLVED_BOTH);
    assert_eq!(refresh_mask(RESOLVED_BOTH, RESOLVED_DARK, || false), RESOLVED_BOTH);
    assert_eq!(refresh_mask(RESOLVED_DARK, RESOLVED_DARK, || panic!("single polarity must not query OS")), RESOLVED_DARK);
    assert_eq!(refresh_mask(RESOLVED_DARK, RESOLVED_LIGHT, || panic!("single polarity must not query OS")), RESOLVED_BOTH);
    assert_eq!(refresh_mask(0, RESOLVED_BOTH, || panic!("both forced must not query OS")), RESOLVED_BOTH);
}

#[test]
fn macos_lazy_accent_scheme_polarity_mask_includes_forced_overrides_only_when_explicit() {
    use crate::ColorScheme;
    assert_eq!(scheme_bit(ColorScheme::System), 0);
    assert_eq!(scheme_bit(ColorScheme::Light), RESOLVED_LIGHT);
    assert_eq!(scheme_bit(ColorScheme::Dark), RESOLVED_DARK);
    assert_eq!(scheme_polarity_mask(ColorScheme::System, ColorScheme::System, true), RESOLVED_DARK);
    assert_eq!(scheme_polarity_mask(ColorScheme::System, ColorScheme::System, false), RESOLVED_LIGHT);
    assert_eq!(scheme_polarity_mask(ColorScheme::Dark, ColorScheme::System, true), RESOLVED_DARK);
    assert_eq!(scheme_polarity_mask(ColorScheme::Light, ColorScheme::System, false), RESOLVED_LIGHT);
    assert_eq!(scheme_polarity_mask(ColorScheme::Light, ColorScheme::System, true), RESOLVED_BOTH);
    assert_eq!(scheme_polarity_mask(ColorScheme::Dark, ColorScheme::System, false), RESOLVED_BOTH);
    assert_eq!(scheme_polarity_mask(ColorScheme::System, ColorScheme::Light, true), RESOLVED_BOTH);
    assert_eq!(scheme_polarity_mask(ColorScheme::Dark, ColorScheme::Light, true), RESOLVED_DARK);
}
