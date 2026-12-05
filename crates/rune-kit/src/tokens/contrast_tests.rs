use std::hash::{BuildHasher, RandomState};

use rune::Color;
use rune::color::hex;

use crate::{Kit, PaletteSeed};

fn contrast_ratio(a: Color, b: Color) -> f32 {
    let (la, lb) = (a.luminance() + 0.05, b.luminance() + 0.05);
    la.max(lb) / la.min(lb)
}

fn ratio_linear(fg: Color, bg: Color) -> f32 {
    contrast_ratio(bg.mix(fg.alpha(1.0), fg.a), bg)
}

fn ratio_over(fg: Color, bg: Color) -> f32 {
    contrast_ratio(crate::over(fg, bg), bg)
}

#[test]
fn neutral_dark_and_light_raise_contrast_without_moving_base_backgrounds_or_accents() {
    let hasher = RandomState::new();
    for dark in [false, true] {
        let k = Kit::neutral(dark);
        let more = k.increased_contrast();
        let moved = [
            ("text_muted", k.c.text_muted, more.c.text_muted),
            ("text_faint", k.c.text_faint, more.c.text_faint),
            ("icon_muted", k.c.icon_muted, more.c.icon_muted),
            ("icon_faint", k.c.icon_faint, more.c.icon_faint),
            ("border_muted", k.c.border_muted, more.c.border_muted),
            ("border_weak", k.c.border_weak, more.c.border_weak),
            ("border_base", k.c.border_base, more.c.border_base),
            ("border_strong", k.c.border_strong, more.c.border_strong),
        ];
        for (surface_name, surface) in [("bg_base", k.c.bg_base), ("page", k.c.page)] {
            for (name, before, after) in moved {
                assert!(
                    ratio_linear(after, surface) > ratio_linear(before, surface),
                    "{name} linear contrast vs {surface_name} (dark={dark}): {} -> {}",
                    ratio_linear(before, surface),
                    ratio_linear(after, surface),
                );
                assert!(
                    ratio_over(after, surface) > ratio_over(before, surface),
                    "{name} composited contrast vs {surface_name} (dark={dark}): {} -> {}",
                    ratio_over(before, surface),
                    ratio_over(after, surface),
                );
            }
        }
        // Translucent moved tokens also become more opaque.
        for (name, before, after) in [
            ("text_faint", k.c.text_faint, more.c.text_faint),
            ("icon_faint", k.c.icon_faint, more.c.icon_faint),
            ("border_muted", k.c.border_muted, more.c.border_muted),
            ("border_weak", k.c.border_weak, more.c.border_weak),
            ("border_base", k.c.border_base, more.c.border_base),
            ("border_strong", k.c.border_strong, more.c.border_strong),
        ] {
            assert!(
                after.a > before.a && after.a <= 1.0,
                "{name} alpha (dark={dark}): {} -> {}",
                before.a,
                after.a,
            );
        }

        // Base inks, backgrounds, and accents stay unchanged.
        assert_eq!(more.c.text_base, k.c.text_base);
        assert_eq!(more.c.icon_base, k.c.icon_base);
        assert_eq!(more.c.page, k.c.page);
        assert_eq!(more.c.bg_base, k.c.bg_base);
        assert_eq!(more.c.bg_deep, k.c.bg_deep);
        assert_eq!(more.c.layer_01, k.c.layer_01);
        assert_eq!(more.c.layer_02, k.c.layer_02);
        assert_eq!(more.c.layer_03, k.c.layer_03);
        assert_eq!(more.c.layer_04, k.c.layer_04);
        assert_eq!(more.c.bg_inverse, k.c.bg_inverse);
        assert_eq!(more.c.bg_contrast, k.c.bg_contrast);
        assert_eq!(more.c.bg_button_neutral, k.c.bg_button_neutral);
        assert_eq!(more.c.bg_icon_button_contrast, k.c.bg_icon_button_contrast);
        assert_eq!(more.c.surface_base, k.c.surface_base);
        assert_eq!(more.c.surface_weak, k.c.surface_weak);
        assert_eq!(more.c.surface_hover, k.c.surface_hover);
        assert_eq!(more.c.surface_raised, k.c.surface_raised);
        assert_eq!(more.c.surface_raised_base, k.c.surface_raised_base);
        assert_eq!(more.c.surface_raised_hover, k.c.surface_raised_hover);
        assert_eq!(more.c.surface_float, k.c.surface_float);
        assert_eq!(more.c.surface_disabled, k.c.surface_disabled);
        assert_eq!(more.c.bg_accent, k.c.bg_accent);
        assert_eq!(more.c.text_accent, k.c.text_accent);
        assert_eq!(more.c.icon_accent, k.c.icon_accent);
        assert_eq!(more.c.border_focus, k.c.border_focus);

        // Derived palette hashes differently for callers keying memos on `kit.c`.
        assert_ne!(hasher.hash_one(more.c), hasher.hash_one(k.c));
    }
}

#[test]
fn from_palette_raises_contrast_and_updates_ring_shadows() {
    let accent = hex("#e5484d").unwrap();
    for (bg, fg) in [("#0a0a0a", "#ededed"), ("#ffffff", "#171717")] {
        let seed = PaletteSeed { bg: hex(bg).unwrap(), fg: hex(fg).unwrap(), accent };
        let k = Kit::from_palette(seed);
        let more = k.increased_contrast();
        for (name, before, after) in [
            ("text_muted", k.c.text_muted, more.c.text_muted),
            ("text_faint", k.c.text_faint, more.c.text_faint),
            ("icon_muted", k.c.icon_muted, more.c.icon_muted),
            ("icon_faint", k.c.icon_faint, more.c.icon_faint),
            ("border_muted", k.c.border_muted, more.c.border_muted),
            ("border_weak", k.c.border_weak, more.c.border_weak),
            ("border_base", k.c.border_base, more.c.border_base),
            ("border_strong", k.c.border_strong, more.c.border_strong),
        ] {
            assert!(
                ratio_linear(after, k.c.bg_base) > ratio_linear(before, k.c.bg_base),
                "{name} on {bg}: {} -> {}",
                ratio_linear(before, k.c.bg_base),
                ratio_linear(after, k.c.bg_base),
            );
            assert!(
                ratio_over(after, k.c.bg_base) > ratio_over(before, k.c.bg_base),
                "{name} composited on {bg}: {} -> {}",
                ratio_over(before, k.c.bg_base),
                ratio_over(after, k.c.bg_base),
            );
        }
        assert_eq!(more.c.text_base, k.c.text_base);
        assert_eq!(more.c.bg_base, k.c.bg_base);
        assert_eq!(more.c.page, k.c.page);
        assert_eq!(more.c.bg_accent, k.c.bg_accent);
        assert_eq!(more.c.text_accent, k.c.text_accent);
        assert_eq!(more.c.icon_accent, k.c.icon_accent);
        assert_eq!(more.c.border_focus, k.c.border_focus);
        let ring = more
            .shadow_layers(&more.elevation.floating)
            .find(|s| s.blur == 0.0)
            .unwrap()
            .color;
        assert_eq!(ring, more.c.border_base);
    }
}

#[test]
fn icon_tokens_mix_toward_icon_base_preserving_hierarchy() {
    let mut k = Kit::neutral(true);
    k.c.text_base = Color::WHITE;
    k.c.icon_base = hex("#999999").unwrap();
    k.c.icon_muted = hex("#888888").unwrap();
    k.c.icon_faint = hex("#555555").unwrap();

    let more = k.increased_contrast();
    assert_eq!(more.c.icon_muted, k.c.icon_muted.mix(k.c.icon_base, 0.5));
    assert_eq!(more.c.icon_faint, k.c.icon_faint.mix(k.c.icon_base, 0.5));
    assert_eq!(more.c.text_muted, k.c.text_muted.mix(k.c.text_base, 0.5));
    assert_eq!(more.c.text_faint, k.c.text_faint.mix(k.c.text_base, 0.5));
    assert_eq!(more.c.border_muted, k.c.border_muted.mix(k.c.text_base, 1.0 / 3.0));
    assert_eq!(more.c.border_weak, k.c.border_weak.mix(k.c.text_base, 1.0 / 3.0));
    assert_eq!(more.c.border_base, k.c.border_base.mix(k.c.text_base, 1.0 / 3.0));
    assert_eq!(more.c.border_strong, k.c.border_strong.mix(k.c.text_base, 1.0 / 3.0));

    let bg = k.c.bg_base;
    assert!(ratio_linear(more.c.icon_faint, bg) > ratio_linear(k.c.icon_faint, bg));
    assert!(ratio_linear(more.c.icon_muted, bg) > ratio_linear(k.c.icon_muted, bg));
    assert!(ratio_linear(more.c.icon_faint, bg) < ratio_linear(more.c.icon_muted, bg));
    assert!(ratio_linear(more.c.icon_muted, bg) < ratio_linear(more.c.icon_base, bg));
}
