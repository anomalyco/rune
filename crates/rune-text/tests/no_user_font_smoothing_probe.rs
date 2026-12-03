//! Verifies that constructing a `TextSystem`, using non-`On` smoothing modes, and rasterizing
//! in a headless `TextSystem` (`set_respect_user_font_smoothing(false)`) never query the host
//! macOS `AppleFontSmoothing` preference (which triggers `CFBundleGetMainBundle` directory
//! scanning on macOS), while a live `FontSmoothing::On` text system still queries it on first use.
//! Lives in its own integration test binary so the process-wide query latch starts unset.

use rune_core::tok::TextStyle;
use rune_text::coretext_match::user_font_smoothing_queried;
use rune_text::{ApplePipeline, FontSmoothing, GlyphQuad, TextSystem};

#[test]
fn headless_and_construction_never_query_user_font_smoothing_until_live_on_uses_it() {
    assert!(!user_font_smoothing_queried());

    // Constructing TextSystems (and calling non-On FontSmoothing::pipeline) must not query.
    let _default = TextSystem::default();
    let _new = TextSystem::new(&[], ("Inter", "ui-monospace"));
    let mut headless = TextSystem::for_window(&[], ("Inter", "ui-monospace"));
    assert_eq!(FontSmoothing::Off.pipeline(), ApplePipeline::UNSMOOTHED);
    assert_eq!(FontSmoothing::Windfoil.pipeline(), ApplePipeline::SMOOTHED);
    assert_eq!(FontSmoothing::WindfoilChromium.pipeline(), ApplePipeline::UNSMOOTHED);
    assert!(
        !user_font_smoothing_queried(),
        "TextSystem construction and non-On FontSmoothing::pipeline must not query AppleFontSmoothing",
    );

    // Headless path: disable user smoothing, select On, read pipeline / emit_key, and rasterize.
    headless.set_font_smoothing(FontSmoothing::On);
    assert!(!user_font_smoothing_queried());
    let _ = headless.set_respect_user_font_smoothing(false);
    assert_eq!(headless.apple_pipeline(), ApplePipeline::SMOOTHED);
    let _ = headless.emit_key();
    let mut quads = Vec::<GlyphQuad>::new();
    headless.glyphs("Hamburgefonstiv", TextStyle::new(13.0, 400.0), 2.0, [0.0, 0.0], &mut quads);
    assert!(!quads.is_empty());
    assert!(
        !user_font_smoothing_queried(),
        "headless TextSystem with respect_user_font_smoothing=false must never query AppleFontSmoothing",
    );

    // Live window path: respect_user_font_smoothing=true + FontSmoothing::On queries once on use.
    let mut live = TextSystem::for_window(&[], ("Inter", "ui-monospace"));
    live.set_font_smoothing(FontSmoothing::On);
    assert!(!user_font_smoothing_queried(), "set_font_smoothing(On) stays deferred until read");
    quads.clear();
    live.glyphs("Hamburgefonstiv", TextStyle::new(13.0, 400.0), 2.0, [0.0, 0.0], &mut quads);
    assert!(!quads.is_empty());
    assert!(
        user_font_smoothing_queried(),
        "live FontSmoothing::On text system must still query AppleFontSmoothing on first raster",
    );
}
