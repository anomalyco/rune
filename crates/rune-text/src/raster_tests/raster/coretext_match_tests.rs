use crate::ApplePipeline;
use crate::raster::coretext_match::*;
use crate::{GlyphQuad, TextSystem};
use rune_core::tok::TextStyle;

#[test]
fn the_default_is_on_on_macos_and_windfoil_with_chromiums_weight_elsewhere() {
    let want = if cfg!(target_os = "macos") { FontSmoothing::On } else { FontSmoothing::WindfoilChromium };
    assert_eq!(FontSmoothing::default(), want);
    assert_eq!(TextSystem::default().smoothing, want);
    assert_eq!(TextSystem::default().apple_pipeline(), want.pipeline());
}

#[test]
fn a_browser_on_a_mac_smooths_and_an_ipad_or_anything_else_does_not() {
    assert_eq!(browser_default("macOS", 0), FontSmoothing::On, "userAgentData");
    assert_eq!(browser_default("MacIntel", 0), FontSmoothing::On, "navigator.platform");
    assert_eq!(browser_default("MacIntel", 5), FontSmoothing::Off, "an iPad says it's a Mac");
    assert_eq!(browser_default("iPhone", 5), FontSmoothing::Off);
    assert_eq!(browser_default("Windows", 0), FontSmoothing::Off);
    assert_eq!(browser_default("Linux x86_64", 0), FontSmoothing::Off);
    assert_eq!(browser_default("", 0), FontSmoothing::Off);
}

/// A pen that summed advances in a different order lands within f32 noise of the same 1/256 px
/// and so on the same step.
#[test]
fn summation_noise_does_not_move_a_pen_across_a_step() {
    assert_eq!(glyph_x(935.99945, 26.0), glyph_x(936.0, 26.0));
    assert_eq!(glyph_x(1013.9993, 26.0), glyph_x(1014.0, 26.0));
    assert_eq!(glyph_x(353.0 - 1.0 / 256.0, 40.0), (352.0, 0));
}

#[test]
fn pens_floor_to_coregraphics_steps() {
    // 13 pt at 2× (26 ppem): halves.
    assert_eq!(glyph_x(10.49, 26.0), (10.0, 0));
    assert_eq!(glyph_x(10.5, 26.0), (10.0, 30));
    assert_eq!(glyph_x(10.99, 26.0), (10.0, 30));
    // 13 pt at 1×: thirds.
    assert_eq!(glyph_x(10.74, 13.0), (10.0, 40));
    assert_eq!(glyph_x(-0.1, 13.0), (-1.0, 40));
    assert_eq!(glyph_x(10.74, 9.0), (10.0, 30), "quarters at 9 ppem");
    assert_eq!(glyph_x(10.5, 6.0), (10.0, 24), "fifths at 6 ppem");
    assert_eq!(glyph_x(10.99, 40.0), (10.0, 0), "whole pixels at 40 ppem");
}

#[test]
fn quantisation_steps_follow_coregraphics_boundaries() {
    for (ppem, steps) in [(6.0, 5.0), (8.25, 5.0), (8.5, 4.0), (11.0, 4.0), (11.25, 3.0), (16.5, 3.0), (16.75, 2.0), (33.25, 2.0), (33.5, 1.0), (80.0, 1.0)] {
        assert_eq!(quantisation_steps(ppem), steps, "{ppem} ppem");
    }
}

fn quads(text: &mut TextSystem, x: f32) -> Vec<GlyphQuad> {
    let mut out = Vec::new();
    text.glyphs("Hamburgefonstiv", TextStyle::new(13.0, 400.0), 2.0, [x, 0.0], &mut out);
    out
}

/// Each mode rasterises its own atlas entries: switching draws new coverage rather than
/// reusing another mode's glyphs, and switching back reuses the first mode's.
#[test]
fn each_mode_keys_its_own_glyphs_and_changes_the_pixels() {
    let mut text = TextSystem::default();
    let coverage = |text: &mut TextSystem, mode| {
        text.set_font_smoothing(mode);
        let before = text.atlas.rasterized();
        let q = quads(text, 10.3);
        let sum: u64 = q.iter().map(|q| {
            let (uv, page) = (q.atlas_uv(), text.atlas.page_data(q.atlas_page()).unwrap());
            let mut s = 0u64;
            for y in 0..q.rect[3] as u32 {
                for x in 0..q.rect[2] as u32 {
                    s += page[((uv[1] as u32 + y) * crate::ATLAS_SIZE + uv[0] as u32 + x) as usize] as u64;
                }
            }
            s
        }).sum();
        (text.atlas.rasterized() - before, sum, q.iter().map(|q| q.rect[0]).collect::<Vec<_>>())
    };
    let (new_on, ink_on, x_on) = coverage(&mut text, FontSmoothing::On);
    let (new_off, ink_off, x_off) = coverage(&mut text, FontSmoothing::Off);
    let (again, _, _) = coverage(&mut text, FontSmoothing::On);
    assert!(new_on > 0 && new_off > 0, "every mode rasterises its own glyphs: {new_on} {new_off}");
    assert_eq!(again, 0, "switching back reuses the mode's glyphs");
    assert!(ink_off < ink_on, "Off has no dilation: {ink_off} < {ink_on}");
    // Same CoreGraphics pen steps; On's dilation can widen a glyph's box by a pixel to the left.
    assert!(x_on.iter().zip(&x_off).all(|(a, b)| (a - b).abs() <= 1.0), "both modes floor pens to the same CoreGraphics steps: {x_on:?} {x_off:?}");
}

/// On macOS and iOS every mode draws coverage as is, as CoreText with smoothing off and
/// browsers with `-webkit-font-smoothing: antialiased` do; elsewhere `Off` takes a browser's
/// text gamma, heavier for light ink and a little lighter for dark.
#[test]
fn off_draws_coverage_as_is_on_apple_platforms() {
    let inks = [[0.0, 0.0, 0.0, 1.0], [0.11, 0.12, 0.13, 1.0], [0.9, 0.9, 0.9, 1.0], [1.0, 1.0, 1.0, 1.0], [0.4, 0.4, 0.4, 0.5]];
    for mode in [FontSmoothing::On, FontSmoothing::Off, FontSmoothing::DirectWrite, FontSmoothing::Windfoil] {
        for fill in inks {
            assert_eq!(coverage_exponent(mode, fill, true, false), 1.0, "{mode:?} {fill:?} on macOS");
        }
    }
    let off = |fill| coverage_exponent(FontSmoothing::Off, fill, false, false);
    assert!(off([0.0, 0.0, 0.0, 1.0]) > 1.0 && off([1.0, 1.0, 1.0, 1.0]) < 1.0, "Off elsewhere takes the gamma");
    assert_eq!(coverage_exponent(FontSmoothing::On, [1.0; 4], false, false), 1.0);
    assert_eq!(coverage_exponent(FontSmoothing::DirectWrite, [1.0; 4], false, true), 1.0, "DirectWrite masks carry their own gamma");
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        let mut text = TextSystem::default();
        text.set_font_smoothing(FontSmoothing::Off);
        assert_eq!(text.coverage_exponent([0.9, 0.9, 0.9, 1.0]), 1.0, "a window on this Mac draws Off as is");
    }
}

#[test]
fn pipeline_with_user_smoothing_controls_on_without_changing_other_modes() {
    assert_eq!(FontSmoothing::On.pipeline_with_user_smoothing(true), ApplePipeline::SMOOTHED);
    assert_eq!(FontSmoothing::On.pipeline_with_user_smoothing(false), ApplePipeline::UNSMOOTHED);
    assert_eq!(FontSmoothing::Off.pipeline_with_user_smoothing(true), ApplePipeline::UNSMOOTHED);
    assert_eq!(FontSmoothing::Off.pipeline_with_user_smoothing(false), ApplePipeline::UNSMOOTHED);
    assert_eq!(FontSmoothing::Windfoil.pipeline_with_user_smoothing(true), ApplePipeline::SMOOTHED);
    assert_eq!(FontSmoothing::Windfoil.pipeline_with_user_smoothing(false), ApplePipeline::SMOOTHED);
}

#[test]
fn ignoring_user_font_smoothing_keeps_on_smoothed_and_off_unsmoothed() {
    let mut text = TextSystem::default();
    assert!(text.respect_user_font_smoothing());
    text.set_font_smoothing(FontSmoothing::On);
    // Simulate a host whose AppleFontSmoothing = 0 downgraded On's pipeline to UNSMOOTHED.
    text.set_apple_pipeline(ApplePipeline::UNSMOOTHED);
    assert!(text.set_respect_user_font_smoothing(false), "disabling user preference restores SMOOTHED immediately");
    assert!(!text.respect_user_font_smoothing());
    assert_eq!(text.apple_pipeline(), ApplePipeline::SMOOTHED);
    assert!(!text.set_respect_user_font_smoothing(false), "setting the same flag is a no-op");

    text.set_font_smoothing(FontSmoothing::Off);
    assert_eq!(text.apple_pipeline(), ApplePipeline::UNSMOOTHED);
    text.set_font_smoothing(FontSmoothing::On);
    assert_eq!(text.apple_pipeline(), ApplePipeline::SMOOTHED);
}

#[test]
fn on_pipeline_defers_user_preference_until_first_raster_and_never_defers_when_disabled() {
    let mut text = TextSystem::empty();
    assert_eq!(text.apple_pipeline_deferred(), cfg!(target_os = "macos"));

    // Selecting On while respecting user smoothing stays deferred rather than querying eagerly.
    text.set_font_smoothing(FontSmoothing::On);
    assert!(text.apple_pipeline_deferred(), "On with respect_user_smoothing=true must stay deferred");

    // Non-On modes resolve immediately without needing the host preference.
    for mode in [FontSmoothing::Off, FontSmoothing::Windfoil, FontSmoothing::WindfoilChromium] {
        text.set_font_smoothing(mode);
        assert!(!text.apple_pipeline_deferred(), "{mode:?} must not defer on AppleFontSmoothing");
    }

    // Disabling user smoothing resolves On immediately to SMOOTHED without deferring.
    text.set_font_smoothing(FontSmoothing::On);
    assert!(text.apple_pipeline_deferred());
    text.set_respect_user_font_smoothing(false);
    assert!(!text.apple_pipeline_deferred(), "disabling user preference resolves On immediately");
    assert_eq!(text.apple_pipeline(), ApplePipeline::SMOOTHED);

    // Re-enabling user smoothing on On returns to deferred until glyph rasterization resolves it once.
    let mut live = TextSystem::default();
    live.set_font_smoothing(FontSmoothing::On);
    assert!(live.apple_pipeline_deferred());
    let _ = quads(&mut live, 0.0);
    assert!(!live.apple_pipeline_deferred(), "first glyph rasterization resolves and caches pipeline");
}

#[test]
fn linux_grayscale_and_outline_modes_take_linux_gamma_while_windows_and_apple_keep_theirs() {
    let black = [0.0, 0.0, 0.0, 1.0];
    let mid_grey = [92.0 / 255.0, 92.0 / 255.0, 92.0 / 255.0, 1.0];
    let white = [1.0, 1.0, 1.0, 1.0];
    let transparent = [1.0, 1.0, 1.0, 0.0];
    let chromium_outline = [
        FontSmoothing::WindfoilChromium,
        FontSmoothing::Slug,
        FontSmoothing::HintedGpu,
        FontSmoothing::Hinted,
        FontSmoothing::WindfoilRgb,
    ];

    // Linux (neither apple nor windows): Off and every Chromium-weight outline mode take LINUX_GAMMA.
    for mode in [FontSmoothing::Off, FontSmoothing::DirectWrite, FontSmoothing::ClearType]
        .into_iter()
        .chain(chromium_outline)
    {
        assert!((coverage_exponent(mode, black, false, false) - LINUX_GAMMA[0]).abs() < 1e-6, "Linux black {mode:?}");
        assert!((coverage_exponent(mode, white, false, false) - LINUX_GAMMA[1]).abs() < 1e-6, "Linux white {mode:?}");
        assert_eq!(
            coverage_exponent(mode, mid_grey, false, false),
            coverage_exponent(FontSmoothing::Off, mid_grey, false, false),
            "Linux mid-grey {mode:?} matches Off",
        );
        assert_eq!(coverage_exponent(mode, transparent, false, false), 1.0, "transparent {mode:?}");
    }

    // Windows keeps WINDOWS_GAMMA + windows_correction for Off and outline modes; DirectWrite/ClearType carry their own.
    for mode in [FontSmoothing::Off].into_iter().chain(chromium_outline) {
        assert!((coverage_exponent(mode, black, false, true) - WINDOWS_GAMMA[0]).abs() < 1e-6, "Windows black {mode:?}");
        assert!((coverage_exponent(mode, white, false, true) - WINDOWS_GAMMA[1]).abs() < 1e-6, "Windows white {mode:?}");
        let mid = coverage_exponent(mode, mid_grey, false, true);
        let linear = WINDOWS_GAMMA[0] + (WINDOWS_GAMMA[1] - WINDOWS_GAMMA[0]) * (92.0 / 255.0);
        assert!(mid > linear + 0.1, "Windows mid-grey keeps windows_correction for {mode:?}: {mid} vs {linear}");
    }
    for mode in [FontSmoothing::DirectWrite, FontSmoothing::ClearType] {
        assert_eq!(coverage_exponent(mode, white, false, true), 1.0, "Windows {mode:?} carries its own gamma");
    }

    // Apple keeps 1.0 for non-Chromium modes and WINDOWS_GAMMA (without windows_correction) for Chromium-weight outline modes.
    for mode in [FontSmoothing::On, FontSmoothing::Off, FontSmoothing::DirectWrite, FontSmoothing::ClearType, FontSmoothing::Windfoil] {
        assert_eq!(coverage_exponent(mode, white, true, false), 1.0, "Apple {mode:?}");
    }
    for mode in chromium_outline {
        assert!((coverage_exponent(mode, black, true, false) - WINDOWS_GAMMA[0]).abs() < 1e-6, "Apple black {mode:?}");
        assert!((coverage_exponent(mode, white, true, false) - WINDOWS_GAMMA[1]).abs() < 1e-6, "Apple white {mode:?}");
        let mid = coverage_exponent(mode, mid_grey, true, false);
        let linear = WINDOWS_GAMMA[0] + (WINDOWS_GAMMA[1] - WINDOWS_GAMMA[0]) * (92.0 / 255.0);
        assert!((mid - linear).abs() < 1e-6, "Apple mid-grey has no windows_correction for {mode:?}");
    }

    // On and Windfoil stay 1.0 on every platform.
    for (apple, windows) in [(false, false), (false, true), (true, false)] {
        for mode in [FontSmoothing::On, FontSmoothing::Windfoil] {
            assert_eq!(coverage_exponent(mode, white, apple, windows), 1.0, "{mode:?} ({apple}, {windows})");
        }
    }
}

#[test]
fn unbake_platform_mask_is_identity_on_apple_and_monotonic_elsewhere() {
    let ramp: [u8; 256] = std::array::from_fn(|i| i as u8);

    let mut apple = ramp;
    unbake_platform_mask(&mut apple, true, false);
    assert_eq!(apple, ramp, "Apple CoreText 2D canvas masks are already linear");

    for (label, windows) in [("Windows", true), ("Linux", false)] {
        let mut out = ramp;
        unbake_platform_mask(&mut out, false, windows);
        assert_eq!(out[0], 0, "{label} must map 0 -> 0");
        assert_eq!(out[255], 255, "{label} must map 255 -> 255");
        for i in 1..=255 {
            assert!(
                out[i] >= out[i - 1],
                "{label} LUT must be monotonic at {i}: {} < {}",
                out[i],
                out[i - 1],
            );
        }
    }
}

#[test]
fn unbake_platform_mask_inverts_windows_skia_bucket_7_and_linux_gamma() {
    // Windows: Skia's SkMaskGamma bucket 7 (`#fff`) reduces to pure sRGB encode (contrast = 0).
    let mut win_baked = crate::raster::windows::skia_gamma::table(7);
    assert_eq!(win_baked[64], 137, "expected sRGB-encoded bucket 7 coverage at raw = 64/255");
    unbake_platform_mask(&mut win_baked, false, true);
    for (raw, &recovered) in win_baked.iter().enumerate() {
        assert!(
            recovered.abs_diff(raw as u8) <= 1,
            "Windows round-trip drift at {raw}: got {recovered}",
        );
    }
    // Re-applying `coverage_exponent` to the recovered linear mask matches native Desktop weight.
    let raw_64 = win_baked[64] as f32 / 255.0;
    let dark_exp = coverage_exponent(FontSmoothing::Off, [1.0, 1.0, 1.0, 1.0], false, true);
    let light_exp = coverage_exponent(FontSmoothing::Off, [0.0, 0.0, 0.0, 1.0], false, true);
    assert!((raw_64.powf(dark_exp) - (64.0f32 / 255.0).powf(WINDOWS_GAMMA[1])).abs() < 0.01);
    assert!((raw_64.powf(light_exp) - (64.0f32 / 255.0).powf(WINDOWS_GAMMA[0])).abs() < 0.01);

    // Linux: inverse of Skia's white-on-dark `LINUX_GAMMA[1]` exponent.
    let mut linux_baked: [u8; 256] = std::array::from_fn(|i| {
        let v = (i as f32 / 255.0).powf(LINUX_GAMMA[1]);
        (255.0 * v + 0.5).floor().clamp(0.0, 255.0) as u8
    });
    unbake_platform_mask(&mut linux_baked, false, false);
    for (raw, &recovered) in linux_baked.iter().enumerate() {
        assert!(
            recovered.abs_diff(raw as u8) <= 1,
            "Linux round-trip drift at {raw}: got {recovered}",
        );
    }
}

#[test]
fn text_tuning_gamma_contrast_and_sanitization() {
    use crate::raster::windows::skia_gamma;

    assert!(TextTuning::DEFAULT.is_default());
    assert_eq!(TextTuning::DEFAULT.contrast_key(), 0);
    assert_eq!(TextTuning::new().contrast(1.0).contrast_key(), 0);
    assert_ne!(TextTuning::new().contrast(0.5).contrast_key(), 0);
    assert_ne!(
        TextTuning::new().contrast(0.5).contrast_key(),
        TextTuning::new().contrast(1.5).contrast_key(),
    );

    // Non-finite values are ignored; -0.0 normalizes to +0.0.
    let nan = TextTuning::new()
        .dilation_weight(f32::NAN)
        .gamma(1.0, f32::INFINITY)
        .contrast(f32::NEG_INFINITY);
    assert!(nan.is_default());
    assert_eq!(
        TextTuning::new().dilation_weight(-0.0).key_bits(),
        TextTuning::new().dilation_weight(0.0).key_bits(),
    );

    // Default gamma leaves coverage_exponent bit-for-bit unchanged; explicit gamma overrides it.
    let mid = [92.0 / 255.0, 92.0 / 255.0, 92.0 / 255.0, 1.0];
    assert_eq!(
        coverage_exponent_with_gamma(FontSmoothing::WindfoilChromium, mid, false, true, None).to_bits(),
        coverage_exponent(FontSmoothing::WindfoilChromium, mid, false, true).to_bits(),
    );
    let custom_black = coverage_exponent_with_gamma(
        FontSmoothing::WindfoilChromium,
        [0.0, 0.0, 0.0, 1.0],
        false,
        true,
        Some([1.4, 0.8]),
    );
    let custom_white = coverage_exponent_with_gamma(
        FontSmoothing::WindfoilChromium,
        [1.0, 1.0, 1.0, 1.0],
        false,
        true,
        Some([1.4, 0.8]),
    );
    assert!((custom_black - 1.4).abs() < 1e-6);
    assert!((custom_white - 0.8).abs() < 1e-6);
    assert!(
        (coverage_exponent_with_gamma(FontSmoothing::WindfoilChromium, mid, false, true, Some([1.0, 1.0])) - 1.0).abs()
            < 1e-6,
        "explicit gamma skips the built-in Windows mid-grey correction",
    );

    // Skia contrast table stays bit-identical at default 1.0 and shifts dark-text coverage otherwise.
    assert_eq!(skia_gamma::table(0), skia_gamma::table_with_contrast(0, skia_gamma::DEFAULT_CONTRAST));
    let low = skia_gamma::table_with_contrast(0, 0.0);
    let def = skia_gamma::table(0);
    let high = skia_gamma::table_with_contrast(0, 2.0);
    assert!(low[128] < def[128] && def[128] < high[128], "low={} def={} high={}", low[128], def[128], high[128]);

    // Changing mask-affecting knobs bumps the atlas global clock; gamma-only does not.
    let mut ts = TextSystem::default();
    ts.set_respect_user_font_smoothing(false);
    let c0 = ts.atlas.global_clock();
    let k0 = ts.emit_key();
    assert!(!ts.set_text_tuning(TextTuning::DEFAULT));
    assert!(ts.set_text_tuning(TextTuning::new().gamma(1.3, 0.7)));
    assert_eq!(ts.atlas.global_clock(), c0);
    assert_ne!(ts.emit_key(), k0);
    assert!(ts.set_text_tuning(TextTuning::new().gamma(1.3, 0.7).dilation_weight(0.5)));
    assert_ne!(ts.atlas.global_clock(), c0);
    let c1 = ts.atlas.global_clock();
    assert!(ts.set_text_tuning(TextTuning::new().gamma(1.3, 0.7).dilation_weight(0.5).contrast(0.5)));
    assert_ne!(ts.atlas.global_clock(), c1);
}

#[test]
fn system_font_smoothing_mapping_and_resolution() {
    use crate::raster::subpixel::{
        WINDOWS_SMOOTHING_CLEARTYPE, from_windows_font_smoothing,
        notify_system_font_smoothing_change, system_font_smoothing, system_font_smoothing_gen,
    };

    assert_eq!(from_windows_font_smoothing(true, WINDOWS_SMOOTHING_CLEARTYPE), FontSmoothing::ClearType);
    assert_eq!(from_windows_font_smoothing(true, 1), FontSmoothing::DirectWrite);
    assert_eq!(from_windows_font_smoothing(false, WINDOWS_SMOOTHING_CLEARTYPE), FontSmoothing::DirectWrite);
    assert_eq!(from_windows_font_smoothing(false, 0), FontSmoothing::DirectWrite);
    assert_ne!(system_font_smoothing(), FontSmoothing::System);

    let mut ts = TextSystem::default();
    ts.set_respect_user_font_smoothing(false);
    ts.set_font_smoothing(FontSmoothing::System);
    assert_eq!(ts.font_smoothing(), FontSmoothing::System);
    assert_ne!(ts.smoothing, FontSmoothing::System);
    let expected = if cfg!(target_os = "windows") {
        FontSmoothing::DirectWrite
    } else {
        FontSmoothing::default()
    };
    assert_eq!(ts.smoothing, expected);

    let before = system_font_smoothing_gen();
    notify_system_font_smoothing_change();
    assert!(system_font_smoothing_gen() > before);
    let (gen_changed, _) = ts.sync_system_font_smoothing_if_changed();
    assert!(gen_changed);
    assert_eq!(ts.sync_system_font_smoothing_if_changed(), (false, false));
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[test]
fn hinted_modes_report_fallback_on_wasm32() {
    for mode in [FontSmoothing::Hinted, FontSmoothing::HintedGpu] {
        assert!(
            matches!(mode.support(), crate::SmoothingSupport::Fallback(_)),
            "{mode:?} should report Fallback on wasm32",
        );
    }
}
