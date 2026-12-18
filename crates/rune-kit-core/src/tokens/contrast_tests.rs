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

#[test]
fn increased_contrast_lifts_meta_role_and_leaves_other_roles_unchanged() {
    use crate::{TextRole, TextRoles};

    let hasher = RandomState::new();
    for dark in [false, true] {
        // Unset roles.meta stays None and resolves to the lifted c.text_muted.
        let base = Kit::neutral(dark);
        let base_more = base.increased_contrast();
        assert_eq!(base_more.roles.meta, None);
        assert_eq!(base_more.role_color(TextRole::Meta), base_more.c.text_muted);
        assert!(
            ratio_linear(base_more.role_color(TextRole::Meta), base.c.bg_base)
                > ratio_linear(base.role_color(TextRole::Meta), base.c.bg_base)
        );

        // Explicit roles.meta lifts halfway toward text_base (raising contrast and translucent alpha);
        // other explicit role overrides stay unchanged.
        let mut custom = Kit::neutral(dark);
        let meta = if dark { hex("#888888").unwrap().alpha(0.7) } else { hex("#777777").unwrap().alpha(0.7) };
        let link = hex("#38bdf8").unwrap();
        let code = hex("#facc15").unwrap();
        let added = hex("#22c55e").unwrap();
        let removed = hex("#f43f5e").unwrap();
        let error = hex("#ef4444").unwrap();
        custom.roles = TextRoles {
            meta: Some(meta),
            link: Some(link),
            code: Some(code),
            added: Some(added),
            removed: Some(removed),
            error: Some(error),
        };
        let custom_more = custom.increased_contrast();
        let lifted = meta.mix(custom.c.text_base, 0.5);
        assert_eq!(custom_more.roles.meta, Some(lifted));
        assert_eq!(custom_more.role_color(TextRole::Meta), lifted);
        assert!(lifted.a > meta.a && lifted.a <= 1.0);
        assert!(ratio_linear(lifted, custom.c.bg_base) > ratio_linear(meta, custom.c.bg_base));
        assert!(ratio_over(lifted, custom.c.bg_base) > ratio_over(meta, custom.c.bg_base));
        assert_ne!(hasher.hash_one(custom_more.roles), hasher.hash_one(custom.roles));

        assert_eq!(custom_more.roles.link, Some(link));
        assert_eq!(custom_more.roles.code, Some(code));
        assert_eq!(custom_more.roles.added, Some(added));
        assert_eq!(custom_more.roles.removed, Some(removed));
        assert_eq!(custom_more.roles.error, Some(error));
    }
}

#[test]
fn change_tint_stays_opaque_and_caps_increased_contrast_tints_for_seven_to_one() {
    for dark in [false, true] {
        let base = Kit::neutral(dark);
        let more = base.increased_contrast();
        let hue = base.role_color(crate::TextRole::Added);
        let bg = base.c.bg_base;

        let normal_line = base.change_tint(bg, hue, if dark { 0.13 } else { 0.1 });
        let hc_line = more.change_tint(bg, hue, if dark { 0.13 } else { 0.1 });
        let hc_word = more.change_tint(bg, hue, if dark { 0.32 } else { 0.27 });

        assert_eq!(normal_line.a, 1.0);
        assert_eq!(hc_line.a, 1.0);
        assert_eq!(hc_word.a, 1.0);

        let dist = |a: Color, b: Color| {
            let (a, b) = (a.to_oklab(), b.to_oklab());
            ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
        };
        assert!(dist(hc_line, bg) > dist(normal_line, bg), "HC line tint pulls further toward hue (dark={dark})");

        let pole = if dark { Color::WHITE } else { Color::BLACK };
        assert!(contrast_ratio(pole, hc_line) >= 7.0, "HC line tint clears 7:1 (dark={dark})");
        assert!(contrast_ratio(pole, hc_word) >= 7.0, "HC word tint clears 7:1 (dark={dark})");

        // Translucent base still produces an opaque tint.
        let translucent = bg.alpha(0.5);
        assert_eq!(base.change_tint(translucent, hue, 0.15).a, 1.0);
    }

    // Bright neon hue on dark background must cap rather than push the word tint past 7:1.
    let dark_hc = Kit::neutral(true).increased_contrast();
    let neon = hex("#25ff18").unwrap();
    let neon_word = dark_hc.change_tint(dark_hc.c.bg_base, neon, 0.32);
    assert_eq!(neon_word.a, 1.0);
    assert!(
        contrast_ratio(Color::WHITE, neon_word) >= 7.0,
        "bright neon word tint under HC must stay >= 7:1 for white text, got {}",
        contrast_ratio(Color::WHITE, neon_word),
    );
}

#[test]
fn field_placeholder_color_preserves_authored_token_at_normal_contrast_and_lifts_under_increased_contrast() {
    let assert_clears = |label: &str, fg: Color, bg_name: &str, bg: Color, floor: f32| {
        let lin = ratio_linear(fg, bg);
        let srgb = rune::theme::with_blend(true, || ratio_over(fg, bg));
        assert!(
            lin >= floor,
            "{label} linear contrast on {bg_name} fell below {floor}:1 ({lin:.3})"
        );
        assert!(
            srgb >= floor,
            "{label} sRGB contrast on {bg_name} fell below {floor}:1 ({srgb:.3})"
        );
    };

    let base_kits = [
        ("neutral-light", Kit::neutral(false)),
        ("neutral-dark", Kit::neutral(true)),
        (
            "palette-dark",
            Kit::from_palette(PaletteSeed {
                bg: hex("#0a0a0a").unwrap(),
                fg: hex("#ededed").unwrap(),
                accent: hex("#e5484d").unwrap(),
            }),
        ),
        (
            "palette-light",
            Kit::from_palette(PaletteSeed {
                bg: hex("#ffffff").unwrap(),
                fg: hex("#171717").unwrap(),
                accent: hex("#e5484d").unwrap(),
            }),
        ),
        (
            "palette-warm-light",
            Kit::from_palette(PaletteSeed {
                bg: hex("#e8e4dc").unwrap(),
                fg: Color::BLACK,
                accent: hex("#d81414").unwrap(),
            }),
        ),
        (
            "palette-slate-dark",
            Kit::from_palette(PaletteSeed {
                bg: hex("#1a1f2c").unwrap(),
                fg: hex("#e2e8f0").unwrap(),
                accent: hex("#38bdf8").unwrap(),
            }),
        ),
    ];

    for (name, kit) in &base_kits {
        // Normal contrast must return the authored text_faint verbatim without mutation.
        assert!(!kit.is_increased_contrast());
        assert_eq!(
            kit.field_placeholder_color(),
            kit.c.text_faint,
            "{name}: normal contrast must preserve authored text_faint"
        );

        // OS Increased Contrast lifts placeholders to clear the 7.0:1 floor in both blend modes
        // while remaining distinct from text_base.
        let hc = kit.increased_contrast();
        assert!(hc.is_increased_contrast());
        let floor = hc.text_floor();
        assert_eq!(floor, 7.0);
        let placeholder = hc.field_placeholder_color();
        for (surf_name, surface) in [("bg_base", hc.c.bg_base), ("page", hc.c.page)] {
            assert_clears(&format!("{name}-hc placeholder"), placeholder, surf_name, surface, floor);
        }
        assert_ne!(placeholder, hc.c.text_base, "{name}-hc: placeholder remains distinct from typed ink");
    }

    // Authored #808080 on #ffffff (3.95:1) stays verbatim at normal contrast, and lifts to
    // opaque >= 7.0:1 under OS Increased Contrast.
    let mut authored_light = Kit::neutral(false);
    authored_light.c.bg_base = hex("#ffffff").unwrap();
    authored_light.c.page = hex("#ffffff").unwrap();
    authored_light.c.text_faint = hex("#808080").unwrap();
    assert!(!authored_light.is_increased_contrast());
    assert_eq!(authored_light.field_placeholder_color(), hex("#808080").unwrap());

    let mut hc_light = authored_light.increased_contrast();
    hc_light.c.text_faint = hex("#808080").unwrap();
    let lifted_light = hc_light.field_placeholder_color();
    assert_ne!(lifted_light, hc_light.c.text_faint);
    assert_ne!(lifted_light, hc_light.c.text_base);
    assert_eq!(lifted_light.a, 1.0);
    assert_clears("hc-authored-light", lifted_light, "bg_base", hc_light.c.bg_base, hc_light.text_floor());

    // Translucent faint tokens stay verbatim at normal contrast, and under OS Increased Contrast
    // a translucent token that passes linear 7.0:1 but fails sRGB 7.0:1 is still lifted so both
    // blend modes clear 7.0:1.
    let mut translucent = Kit::neutral(true);
    translucent.c.bg_base = hex("#1e1e1e").unwrap();
    translucent.c.page = hex("#1e1e1e").unwrap();
    translucent.c.text_faint = Color::WHITE.alpha(0.5);
    assert!(!translucent.is_increased_contrast());
    assert_eq!(translucent.field_placeholder_color(), Color::WHITE.alpha(0.5));

    let mut hc_sneaky = translucent.increased_contrast();
    hc_sneaky.c.text_faint = Color::WHITE.alpha(0.5);
    let floor = hc_sneaky.text_floor();
    assert!(ratio_linear(hc_sneaky.c.text_faint, hc_sneaky.c.bg_base) >= floor);
    assert!(rune::theme::with_blend(true, || ratio_over(hc_sneaky.c.text_faint, hc_sneaky.c.bg_base)) < floor);
    let lifted_sneaky = hc_sneaky.field_placeholder_color();
    assert_eq!(lifted_sneaky.a, 1.0);
    assert_ne!(lifted_sneaky, hc_sneaky.c.text_base);
    assert_clears("hc-sneaky-translucent", lifted_sneaky, "bg_base", hc_sneaky.c.bg_base, floor);

    // Under OS Increased Contrast, a faint token that already clears 7.0:1 in both blend modes
    // stays untouched.
    let mut hc_already = Kit::neutral(false).increased_contrast();
    hc_already.c.bg_base = hex("#ffffff").unwrap();
    hc_already.c.page = hex("#ffffff").unwrap();
    hc_already.c.text_faint = hex("#444444").unwrap();
    assert_eq!(hc_already.field_placeholder_color(), hex("#444444").unwrap());
}

#[test]
fn rendered_placeholders_preserve_authored_text_faint_normally_and_lift_under_increased_contrast() {
    use rune::render::KIND_GLYPH;
    use rune::{Cx, El, Env, Runtime, TextEdit, col};

    use crate::{Field, Select, TextInput, root};
    #[cfg(feature = "extra-widgets")]
    use crate::{ShortcutRecorder, ShortcutRecorderState};

    struct Form {
        kit: Kit,
        edit: TextEdit,
        #[cfg(feature = "extra-widgets")]
        recorder: ShortcutRecorderState,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let k = &s.kit;
        let mut layer = Vec::new();
        let sel = Select::new("pick", &["Alpha", "Beta"])
            .placeholder("Choose option")
            .build(k, &mut layer);
        #[cfg(feature = "extra-widgets")]
        let rec = ShortcutRecorder::new("rec", &s.recorder, |s: &mut Form| &mut s.recorder)
            .build(k);
        let field = Field::new()
            .label("Host")
            .prefix("Server hostname or IP")
            .control(
                TextInput::new(&s.edit)
                    .label("Host")
                    .placeholder("api.example.com")
                    .width(None)
                    .build(k)
                    .key("host"),
            )
            .suffix("Used for API requests")
            .build(k);
        let content = col().w(360.0).gap(8.0).child(field).child(sel);
        #[cfg(feature = "extra-widgets")]
        let content = content.child(rec);
        root(content, layer)
    }

    let mut authored_light = Kit::neutral(false);
    authored_light.c.bg_base = hex("#ffffff").unwrap();
    authored_light.c.page = hex("#ffffff").unwrap();
    authored_light.c.text_faint = hex("#808080").unwrap();

    for (case, k, dark) in [
        ("neutral-light", Kit::neutral(false), false),
        ("neutral-dark", Kit::neutral(true), true),
        ("authored-light-808080", authored_light, false),
        ("neutral-light-hc", Kit::neutral(false).increased_contrast(), false),
        ("neutral-dark-hc", Kit::neutral(true).increased_contrast(), true),
    ] {
        let mut rt = Runtime::new(
            Form {
                kit: k.clone(),
                edit: TextEdit::default(),
                #[cfg(feature = "extra-widgets")]
                recorder: ShortcutRecorderState::default(),
            },
            view,
            (400.0, 320.0),
            Env::new(dark, 1.0),
        );
        rt.frame(0.0);
        let els = rt.elements();

        let expected = if k.is_increased_contrast() { k.field_placeholder_color() } else { k.c.text_faint };

        #[cfg_attr(not(feature = "extra-widgets"), allow(clippy::single_element_loop))]
        for (label, needle) in [
            ("select placeholder", "Choose option"),
            #[cfg(feature = "extra-widgets")]
            ("shortcut placeholder", crate::headless::shortcut::DEFAULT_PLACEHOLDER),
        ] {
            let color = els
                .iter()
                .find(|e| e.text.as_deref() == Some(needle))
                .and_then(|e| e.text_color)
                .unwrap_or_else(|| panic!("missing rendered text element {needle:?} ({case})"));
            assert_eq!(color, expected, "{case} {label} must match expected placeholder color");
            if k.is_increased_contrast() {
                let floor = k.text_floor();
                for (surf_name, surface) in [("bg_base", k.c.bg_base), ("page", k.c.page)] {
                    let lin = ratio_linear(color, surface);
                    let srgb = rune::theme::with_blend(true, || ratio_over(color, surface));
                    assert!(
                        lin >= floor && srgb >= floor,
                        "{case} {label} on {surf_name}: linear={lin:.3}, srgb={srgb:.3}, floor={floor}"
                    );
                }
            }
        }

        // TextInput renders its placeholder as glyph instances inside host/value/input.
        let input_rect = els
            .iter()
            .find(|e| e.path.ends_with("host/value/input"))
            .unwrap_or_else(|| panic!("missing TextInput element ({case})"))
            .rect;
        let glyph = rt
            .instances()
            .iter()
            .find(|i| {
                i.params[1] == KIND_GLYPH && {
                    let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
                    cx >= input_rect[0]
                        && cx < input_rect[0] + input_rect[2]
                        && cy >= input_rect[1]
                        && cy < input_rect[1] + input_rect[3]
                }
            })
            .unwrap_or_else(|| panic!("missing TextInput placeholder glyph ({case})"));
        let want = if rt.srgb_blend() { expected.premul_srgb(1.0) } else { expected.premul(1.0) };
        assert!(
            (0..4).all(|c| (glyph.fill[c] - want[c]).abs() <= 1e-5),
            "{case} TextInput placeholder glyph fill {:?} != expected {:?}",
            glyph.fill,
            want
        );
    }
}
