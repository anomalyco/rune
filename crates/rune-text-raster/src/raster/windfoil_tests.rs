use super::*;
use crate::atlas::place::SUBPIXEL_BGR_KEY;

const EMPTY_SFNT: [u8; 12] = [0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];

fn empty_font() -> FontRef<'static> {
    FontRef::from_data(&EMPTY_SFNT).expect("valid empty SFNT header")
}

#[test]
fn cjk_grayscale_uses_mono_up_to_cap_and_truetype_above() {
    assert_eq!(CJK_MONO_HINT_MAX, 16.0);
    let font = empty_font();
    for smoothing in [
        FontSmoothing::WindfoilChromium,
        FontSmoothing::Windfoil,
        FontSmoothing::Slug,
    ] {
        for ppem in [12.0, 13.0, 16.0] {
            let hint = outline_hinting(smoothing, FaceKind::Cjk, &font, ppem);
            assert_eq!(hint, outline::Hinting::Mono(ppem));
            assert!(is_tt_hinted(hint));
        }
        for ppem in [16.5, 18.0, 19.5, 20.0, CJK_HINT_MAX] {
            let hint = outline_hinting(smoothing, FaceKind::Cjk, &font, ppem);
            assert_eq!(hint, outline::Hinting::TrueType(ppem));
            assert!(is_tt_hinted(hint));
        }
        for ppem in [24.5, 25.0, 32.0, f32::NAN] {
            let hint = outline_hinting(smoothing, FaceKind::Cjk, &font, ppem);
            assert_eq!(hint, outline::Hinting::None);
            assert!(!is_tt_hinted(hint));
        }
    }
}

#[test]
fn cjk_lcd_and_auto_hinting_stay_unchanged() {
    let font = empty_font();
    for ppem in [12.0, 13.0, CJK_MONO_HINT_MAX, 16.5, 19.5, CJK_HINT_MAX] {
        let hint = outline_hinting(FontSmoothing::WindfoilRgb, FaceKind::Cjk, &font, ppem);
        assert_eq!(hint, outline::Hinting::TrueType(ppem));
        assert!(is_tt_hinted(hint));
    }
    assert_eq!(
        outline_hinting(FontSmoothing::WindfoilRgb, FaceKind::Cjk, &font, 24.5),
        outline::Hinting::None,
    );
    for smoothing in [FontSmoothing::HintedGpu, FontSmoothing::Hinted] {
        let hint = outline_hinting(smoothing, FaceKind::Cjk, &font, 13.0);
        assert_eq!(hint, outline::Hinting::Auto(13.0));
        assert!(!is_tt_hinted(hint));
    }
}

#[test]
fn non_cjk_grayscale_hinting_stays_unchanged() {
    let font = empty_font();
    for smoothing in [
        FontSmoothing::WindfoilChromium,
        FontSmoothing::Windfoil,
        FontSmoothing::Slug,
        FontSmoothing::WindfoilRgb,
    ] {
        for ppem in [13.0, CJK_HINT_MAX] {
            assert_eq!(
                outline_hinting(smoothing, FaceKind::Plain, &font, ppem),
                outline::Hinting::None,
            );
        }
    }
    let expected_dw = if cfg!(target_os = "macos") {
        outline::Hinting::None
    } else {
        outline::Hinting::Vertical(13.0)
    };
    assert_eq!(
        outline_hinting(
            FontSmoothing::WindfoilChromium,
            FaceKind::Hinted,
            &font,
            13.0
        ),
        expected_dw,
    );
    assert_eq!(
        outline_hinting(FontSmoothing::WindfoilRgb, FaceKind::Hinted, &font, 13.0),
        expected_dw,
    );
    assert!(!is_tt_hinted(expected_dw));
    assert_eq!(
        outline_hinting(FontSmoothing::Windfoil, FaceKind::Hinted, &font, 13.0),
        outline::Hinting::None,
    );
    assert_eq!(
        outline_hinting(FontSmoothing::Slug, FaceKind::Hinted, &font, 13.0),
        outline::Hinting::None,
    );
}

#[test]
fn cjk_grayscale_and_lcd_cache_keys_do_not_collide() {
    let mono_key = outline::Hinting::Mono(13.0).key();
    let lcd_key = outline::Hinting::TrueType(13.0).key();
    assert_ne!(mono_key, lcd_key);

    let rgb_tag = FontSmoothing::WindfoilRgb
        .outline_key()
        .expect("WindfoilRgb tag");
    assert_eq!(
        smoothing_from_key_tag(rgb_tag),
        Some(FontSmoothing::WindfoilRgb)
    );
    assert_eq!(
        smoothing_from_key_tag(rgb_tag | SUBPIXEL_BGR_KEY),
        Some(FontSmoothing::WindfoilRgb)
    );

    for smoothing in [
        FontSmoothing::Windfoil,
        FontSmoothing::WindfoilChromium,
        FontSmoothing::Slug,
    ] {
        let tag = smoothing.outline_key().expect("grayscale outline tag");
        assert_ne!(tag, rgb_tag);
        assert_ne!(tag, rgb_tag | SUBPIXEL_BGR_KEY);
        assert_eq!(smoothing_from_key_tag(tag), Some(smoothing));
    }
}
