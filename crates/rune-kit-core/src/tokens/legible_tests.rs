use rune::Color;
use rune::color::hex;

use super::*;
use crate::syntax::{Syntax, SyntaxTheme};
use crate::{Kit, PaletteSeed, TextRole, TextRoles};

fn hue_angle(c: Color) -> f32 {
    let [_, a, b, _] = c.to_oklab();
    b.atan2(a)
}

fn angle_diff(a: f32, b: f32) -> f32 {
    let mut d = (a - b).abs();
    if d > std::f32::consts::PI {
        d = std::f32::consts::TAU - d;
    }
    d
}

fn all_text_entries(k: &Kit) -> Vec<(&'static str, Color, f32)> {
    let (body, faint) = k.text_floors();
    let mut out = vec![
        ("text_strong", k.c.text_strong, body),
        ("text_base", k.c.text_base, body),
        ("text_weak", k.c.text_weak, body),
        ("text_muted", k.c.text_muted, body),
        ("text_accent", k.c.text_accent, body),
        ("text_faint", k.c.text_faint, faint),
    ];
    out.extend(TextRole::ALL.map(|role| (role.name(), k.role_color(role), body)));
    out
}

/// Every surface token on a kit that general/layer text can sit on (opaque + translucent washes).
fn every_layer_surface(k: &Kit) -> [Color; 10] {
    [
        k.c.bg_base,
        k.c.page,
        k.c.bg_deep,
        k.c.layer_01,
        k.c.layer_02,
        k.c.layer_03,
        k.c.layer_04,
        k.c.bg_button_neutral,
        k.c.surface_raised,
        k.c.surface_raised_base,
    ]
}

#[test]
fn legible_keeps_readable_color_and_moves_low_contrast_along_hue() {
    let navy = hex("#1d3a8a").unwrap();
    assert_eq!(legible(navy, Color::WHITE, 4.5), navy);

    let blue = hex("#8fb3ff").unwrap();
    let held = legible(blue, Color::WHITE, 4.5);
    assert!(contrast(held, Color::WHITE) >= 4.5);
    assert!(held.luminance() < blue.luminance());
    assert!(angle_diff(hue_angle(blue), hue_angle(held)) < 0.1, "keeps its hue");
    assert_eq!(held.a, 1.0);

    // Translucent colour that already passes comes back opaque over fill.
    let translucent_black = Color::BLACK.alpha(0.9);
    let resolved = legible(translucent_black, Color::WHITE, 4.5);
    assert_eq!(resolved.a, 1.0);
    assert!(contrast(resolved, Color::WHITE) >= 4.5);

    // Non-finite or <= 1.0 floors do not move opaque input.
    let mid = hex("#888888").unwrap();
    assert_eq!(legible(mid, mid, 1.0), mid);
    assert_eq!(legible(mid, mid, 0.0), mid);
    assert_eq!(legible(mid, mid, f32::NAN), mid);

    // Unachievable floor picks the higher-contrast pole.
    let dark_mid = hex("#303030").unwrap();
    assert_eq!(legible(dark_mid, dark_mid, 21.0), Color::WHITE);
    let light_mid = hex("#d0d0d0").unwrap();
    assert_eq!(legible(light_mid, light_mid, 21.0), Color::BLACK);
}

#[test]
fn legible_on_all_preserves_color_that_already_passes_everywhere() {
    let fills = [Color::BLACK, hex("#161616").unwrap(), hex("#242424").unwrap()];
    let opaque = Color::WHITE;
    assert_eq!(legible_on_all(opaque, &fills, 4.5), opaque);

    // Translucent ink that clears the floor on every fill is kept verbatim (alpha preserved).
    let translucent = Color::WHITE.alpha(0.85);
    assert!(fills.iter().all(|&s| ratio_over(translucent, s) >= 4.5));
    assert_eq!(legible_on_all(translucent, &fills, 4.5), translucent);

    // Empty fills and trivial / non-finite floors return input unchanged.
    let low = hex("#333333").unwrap();
    assert_eq!(legible_on_all(low, &[], 4.5), low);
    assert_eq!(legible_on_all(low, &fills, 1.0), low);
    assert_eq!(legible_on_all(low, &fills, -2.0), low);
    assert_eq!(legible_on_all(low, &fills, f32::NAN), low);
    assert_eq!(legible_on_all(low, &fills, f32::INFINITY), low);
}

#[test]
fn black_base_under_light_layer_holds_faint_text_on_both() {
    let mut k = Kit::neutral(true);
    k.c.bg_base = Color::BLACK;
    k.c.bg_deep = Color::BLACK;
    k.c.layer_01 = hex("#5a5a5a").unwrap();
    k.c.text_faint = hex("#1e1e1e").unwrap();

    let held = k.legible_text();
    for fill in held.text_surfaces() {
        let r = ratio_over(held.c.text_faint, fill);
        assert!(r >= 3.0, "text_faint {:?} on {:?}: {r}", held.c.text_faint, fill);
    }
    assert!(held.text_short_of_floor().is_empty());
}

#[test]
fn legible_on_all_finds_interior_window_between_black_and_white_preserving_hue() {
    let red = hex("#e53935").unwrap();
    let held = legible_on_all(red, &[Color::BLACK, Color::WHITE], 4.5);
    assert!(contrast(held, Color::BLACK) >= 4.5, "vs black: {}", contrast(held, Color::BLACK));
    assert!(contrast(held, Color::WHITE) >= 4.5, "vs white: {}", contrast(held, Color::WHITE));
    assert!(angle_diff(hue_angle(red), hue_angle(held)) < 0.1, "hue drifted");
}

#[test]
fn impossible_floor_maximises_worst_case_contrast_and_reports_shortfalls() {
    let mut k = Kit::neutral(true);
    k.c.bg_base = hex("#1e1e1e").unwrap();
    k.c.bg_deep = hex("#f0f0f0").unwrap();
    k.c.layer_01 = hex("#f0f0f0").unwrap();

    let held = k.legible_text();
    let short = held.text_short_of_floor();
    let names: Vec<_> = short.iter().map(|s| s.name).collect();
    assert!(names.contains(&"text_base"), "expected text_base in {names:?}");
    assert!(names.contains(&"link"), "expected link in {names:?}");
    assert!(names.contains(&"added"), "expected added in {names:?}");
    assert!(names.contains(&"error"), "expected error in {names:?}");

    let surfaces = held.text_surfaces();
    let best_grey = (0..=255u8)
        .map(|v| hex(&format!("#{v:02x}{v:02x}{v:02x}")).unwrap())
        .map(|g| worst_contrast(g, &surfaces))
        .fold(0.0_f32, f32::max);

    for s in &short {
        assert!(s.lowest < s.floor, "{} should be below floor {}", s.name, s.floor);
        let measured = worst_contrast(s.color, &surfaces);
        assert!((s.lowest - measured).abs() < 1e-4, "{}: {} vs {measured}", s.name, s.lowest);
        assert!(
            s.lowest >= best_grey - 0.05,
            "{}: {} where grey reaches {best_grey}",
            s.name,
            s.lowest
        );
    }

    // Calling legible_text a second time is idempotent even with unachievable floors.
    let again = held.legible_text();
    assert_eq!(again.c.text_base, held.c.text_base);
    assert_eq!(again.c.text_faint, held.c.text_faint);
    assert_eq!(again.roles, held.roles);
}

#[test]
fn neutral_light_dark_and_increased_contrast_clear_floors_after_legible_text() {
    for dark in [false, true] {
        for more in [false, true] {
            let mut k = Kit::neutral(dark);
            if more {
                k = k.increased_contrast();
            }
            let (body, faint) = k.text_floors();
            assert_eq!((body, faint), if more { (7.0, 4.5) } else { (4.5, 3.0) });

            let held = k.legible_text();
            assert_eq!(held.text_short_of_floor(), vec![], "dark={dark} more={more}");
            for (name, color, floor) in all_text_entries(&held) {
                let r = worst_contrast(color, &held.text_surfaces());
                assert!(r >= floor, "{name} (dark={dark}, more={more}): {r} < {floor}");
            }

            // Neutral light flags its sub-floor defaults (text_accent / text_faint) before holding.
            if !dark && !more {
                let before: Vec<_> = k.text_short_of_floor().into_iter().map(|s| s.name).collect();
                assert!(before.contains(&"text_accent") && before.contains(&"text_faint"), "{before:?}");
            }

            // Neutral dark default text tokens already pass 4.5/3.0 everywhere and stay untouched.
            if dark && !more {
                assert_eq!(held.c.text_strong, k.c.text_strong);
                assert_eq!(held.c.text_base, k.c.text_base);
                assert_eq!(held.c.text_weak, k.c.text_weak);
                assert_eq!(held.c.text_muted, k.c.text_muted);
                assert_eq!(held.c.text_faint, k.c.text_faint);
                assert_eq!(held.c.text_accent, k.c.text_accent);
                assert_eq!(held.roles, TextRoles::default());
            }

            // Non-text tokens (icons, borders, fills, inverse/contrast ink) stay untouched.
            assert_eq!(held.c.icon_base, k.c.icon_base);
            assert_eq!(held.c.icon_muted, k.c.icon_muted);
            assert_eq!(held.c.border_base, k.c.border_base);
            assert_eq!(held.c.bg_base, k.c.bg_base);
            assert_eq!(held.c.bg_accent, k.c.bg_accent);
            assert_eq!(held.c.text_inverse, k.c.text_inverse);
            assert_eq!(held.c.text_contrast, k.c.text_contrast);

            // Idempotent.
            let again = held.legible_text();
            assert_eq!(again.roles, held.roles);
            assert_eq!(again.c.text_base, held.c.text_base);
            assert_eq!(again.c.text_muted, held.c.text_muted);
            assert_eq!(again.c.text_faint, held.c.text_faint);
            assert_eq!(again.c.text_accent, held.c.text_accent);
        }
    }
}

#[test]
fn increased_contrast_flag_survives_with_text_scale_in_either_order() {
    let a = Kit::neutral(true).increased_contrast().with_text_scale(1.5);
    let b = Kit::neutral(true).with_text_scale(1.5).increased_contrast();
    assert_eq!(a.text_floors(), (7.0, 4.5));
    assert_eq!(b.text_floors(), (7.0, 4.5));
    assert_eq!(Kit::neutral(true).with_text_scale(1.5).text_floors(), (4.5, 3.0));
}

#[test]
fn custom_role_overrides_and_unset_inheritance_behave_cleanly() {
    for dark in [false, true] {
        for more in [false, true] {
            let mut k = Kit::neutral(dark);
            if more {
                k = k.increased_contrast();
            }
            let dim = if dark { hex("#4c4c55").unwrap() } else { hex("#b2b2ba").unwrap() };
            k.c.text_base = dim;
            k.c.text_weak = dim;
            k.c.text_muted = dim;
            k.c.text_faint = dim.alpha(0.6);
            k.c.text_accent = dim;
            k.roles.link = Some(dim);
            k.roles.added = Some(dim);
            k.roles.removed = Some(dim);
            k.roles.error = Some(dim);

            assert!(!k.text_short_of_floor().is_empty());

            let held = k.legible_text();
            assert_eq!(held.text_short_of_floor(), vec![], "dark={dark} more={more}");
            // Unset meta/code remain None so inline code keeps surrounding text inheritance.
            assert_eq!(held.roles.meta, None);
            assert_eq!(held.roles.code, None);
            // Explicit overrides remain Some and pass the floor.
            for role in [TextRole::Link, TextRole::Added, TextRole::Removed, TextRole::Error] {
                let c = held.roles.get(role).expect("override kept");
                assert!(worst_contrast(c, &held.text_surfaces()) >= held.text_floor());
            }
            // Tokens that already passed stay untouched.
            assert_eq!(held.c.text_strong, k.c.text_strong);
        }
    }
}

#[test]
fn from_palette_seeds_hold_muted_and_faint_across_base_deep_and_layer_01() {
    let seeds = [
        ("#000000", "#ffffff", "#ff2a2a"),
        ("#0a0a0a", "#ededed", "#e5484d"),
        ("#101010", "#ffffff", "#3b82f6"),
        ("#ffffff", "#000000", "#d81414"),
        ("#ffffff", "#171717", "#e5484d"),
        ("#e8e4dc", "#000000", "#d81414"),
        ("#000000", "#f3e7cf", "#ffffff"),
        ("#767676", "#000000", "#000000"),
        ("#767676", "#ffffff", "#ffffff"),
        ("#1a1f2c", "#e2e8f0", "#38bdf8"),
        ("#f4efe6", "#2b2620", "#b45309"),
        ("#222222", "#555555", "#666666"),
    ];
    for (bg, fg, accent) in seeds {
        let seed = PaletteSeed {
            bg: hex(bg).unwrap(),
            fg: hex(fg).unwrap(),
            accent: hex(accent).unwrap(),
        };
        let k = Kit::from_palette(seed);
        let surfaces = k.text_surfaces();
        let muted = worst_contrast(k.c.text_muted, &surfaces);
        let faint = worst_contrast(k.c.text_faint, &surfaces);
        assert!(muted >= 4.5, "seed {bg}/{fg}: text_muted worst contrast {muted} < 4.5");
        assert!(faint >= 3.0, "seed {bg}/{fg}: text_faint worst contrast {faint} < 3.0");

        // Holding all text tokens + roles on every layer surface (including elevated layers
        // 01..04, page, button_neutral, surface_raised) succeeds cleanly when achievable.
        let all_surfaces = every_layer_surface(&k);
        let held = k.legible_text_on(&all_surfaces);
        for (name, color, floor) in all_text_entries(&held) {
            let r = worst_contrast(color, &all_surfaces);
            if windows(&all_surfaces.map(clamped_luminance), f64::from(floor)).is_empty() {
                assert!(
                    held.text_short_of_floor_on(&all_surfaces).iter().any(|s| s.name == name),
                    "seed {bg}/{fg}: expected shortfall for {name}"
                );
            } else {
                assert!(r >= floor, "seed {bg}/{fg}: {name} on all surfaces {r} < {floor}");
            }
        }
    }
}

#[test]
fn every_surface_token_including_translucent_layers_and_accent_fills_hold_contrast() {
    for dark in [false, true] {
        let base = Kit::neutral(dark);
        let hc = base.increased_contrast();
        for (label, k) in [("default", &base), ("increased", &hc)] {
            // Layer surfaces include neutral's translucent layer_02 / layer_03 washes,
            // composited over bg_base so overlay alpha evaluates accurately.
            let layers = every_layer_surface(k);
            let held = k.legible_text_on(&layers);
            assert_eq!(
                held.text_short_of_floor_on(&layers),
                vec![],
                "neutral dark={dark} {label} layer surfaces"
            );

            // Inverse, contrast, and accent button/badge surfaces can hold their own inks via
            // legible_on_all.
            let floor = k.text_floor();
            for (surf_name, ink, fill) in [
                ("bg_inverse", k.c.text_inverse, k.c.bg_inverse),
                ("bg_contrast", k.c.text_contrast, k.c.bg_contrast),
                ("bg_accent", k.c.submit_fg, k.c.bg_accent),
                ("surface_float", k.c.text_inverse, k.c.surface_float),
            ] {
                let safe = legible_on_all(ink, &[fill], floor);
                let best_pole = contrast(Color::BLACK, fill).max(contrast(Color::WHITE, fill));
                let target = floor.min(best_pole);
                assert!(
                    contrast(safe, fill) >= target - 1e-3,
                    "dark={dark} {label} {surf_name}: {} < {target} (floor={floor}, best_pole={best_pole})",
                    contrast(safe, fill)
                );
            }
        }
    }
}

#[test]
fn syntax_theme_from_kit_holds_every_token_across_surfaces_and_contrast_modes() {
    let kits = [
        ("neutral-light", Kit::neutral(false)),
        ("neutral-dark", Kit::neutral(true)),
        ("neutral-light-hc", Kit::neutral(false).increased_contrast()),
        ("neutral-dark-hc", Kit::neutral(true).increased_contrast()),
        (
            "seed-dark",
            Kit::from_palette(PaletteSeed {
                bg: hex("#0a0a0a").unwrap(),
                fg: hex("#ededed").unwrap(),
                accent: hex("#e5484d").unwrap(),
            }),
        ),
        (
            "seed-light",
            Kit::from_palette(PaletteSeed {
                bg: hex("#ffffff").unwrap(),
                fg: hex("#171717").unwrap(),
                accent: hex("#e5484d").unwrap(),
            }),
        ),
        (
            "mixed-dark-pane",
            {
                let mut k = Kit::neutral(true);
                k.c.bg_base = Color::BLACK;
                k.c.bg_deep = hex("#0a0a0a").unwrap();
                k.c.layer_01 = hex("#4a4a4a").unwrap();
                k
            },
        ),
        (
            "light-darker-sidebar",
            {
                let mut k = Kit::neutral(false);
                k.c.bg_base = Color::WHITE;
                k.c.bg_deep = hex("#c8c8cc").unwrap();
                k.c.layer_01 = hex("#e4e4e8").unwrap();
                k
            },
        ),
    ];
    let all_kinds = [
        Syntax::Keyword,
        Syntax::String,
        Syntax::Number,
        Syntax::Comment,
        Syntax::Type,
        Syntax::Function,
        Syntax::Property,
        Syntax::Punctuation,
        Syntax::Inserted,
        Syntax::Deleted,
        Syntax::Parameter,
        Syntax::Heading,
        Syntax::Link,
        Syntax::Operator,
        Syntax::Regex,
        Syntax::Attribute,
        Syntax::Variable,
    ];
    for (label, k) in &kits {
        let theme = SyntaxTheme::from_kit(k);
        let surfaces = k.text_surfaces();
        let floor = k.text_floor();
        for kind in all_kinds {
            let color = theme.color(kind);
            assert_eq!(color.a, 1.0, "{label} {kind:?} should be opaque");
            let r = worst_contrast(color, &surfaces);
            assert!(r >= floor, "{label} {kind:?}: worst contrast {r} < {floor}");
        }
    }
}

#[test]
fn translucent_surface_after_first_is_composited_over_base_fill() {
    let base = Color::BLACK;
    let subtle_wash = Color::WHITE.alpha(0.05);
    // Unblended subtle_wash has luminance 1.0 (white), which would falsely block white text;
    // composited over black its luminance is 0.05, where white easily exceeds 7:1.
    let held = legible_on_all(Color::WHITE, &[base, subtle_wash], 7.0);
    assert_eq!(held, Color::WHITE);
}

#[test]
fn legible_text_on_empty_slice_is_noop() {
    let mut k = Kit::neutral(true);
    k.c.text_base = k.c.bg_base;
    let held = k.legible_text_on(&[]);
    assert_eq!(held.c.text_base, k.c.text_base);
    assert!(k.text_short_of_floor_on(&[]).is_empty());
}

#[test]
fn legible_preserves_oklab_hue_when_lifting_saturated_colours_near_white() {
    // Saturated blue lifted to 7.0:1 over a tinted dark surface exits the sRGB cube along a
    // straight OKLab path to white; constant-hue chroma reduction keeps OKLab hue aligned.
    let blue = rune::oklch(0.822, 0.1, 255.0);
    let surface = hex("#564557").unwrap();
    for held in [legible(blue, surface, 7.0), legible_on_all(blue, &[surface], 7.0)] {
        assert!(contrast(held, surface) >= 7.0, "contrast {} < 7.0", contrast(held, surface));
        let [_, a, b, _] = held.to_oklab();
        assert!(a.hypot(b) >= 0.01, "expected chromatic lifted blue");
        let drift_deg = angle_diff(hue_angle(blue), hue_angle(held)).to_degrees();
        assert!(drift_deg < 0.1, "hue drifted by {drift_deg:.3} deg");
    }
}

#[test]
fn legible_on_all_is_idempotent_on_unachievable_multi_surface_floors() {
    let surface_sets = [
        [hex("#1e1e1e").unwrap(), hex("#f0f0f0").unwrap(), hex("#f0f0f0").unwrap()],
        [hex("#1e1e1e").unwrap(), hex("#767676").unwrap(), hex("#f0f0f0").unwrap()],
        [hex("#1e1e1e").unwrap(), hex("#f0f0f0").unwrap(), Color::WHITE.alpha(0.12)],
    ];
    let seeds = [
        Color::WHITE,
        Color::BLACK,
        hex("#e5e5ea").unwrap(),
        hex("#1d3a8a").unwrap(),
        hex("#e53935").unwrap(),
        hex("#8fb3ff").unwrap().alpha(0.7),
        rune::oklch(0.822, 0.1, 255.0),
        Color { r: 0.18917692, g: 0.19101174, b: 0.19480135, a: 1.0 },
    ];
    for surfaces in &surface_sets {
        for fg in seeds {
            for floor in [4.5, 7.0, 12.0] {
                let once = legible_on_all(fg, surfaces, floor);
                let twice = legible_on_all(once, surfaces, floor);
                assert_eq!(twice, once, "fg={fg:?} floor={floor} was not a fixed point");
            }
        }
    }
}
