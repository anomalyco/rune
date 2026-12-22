//! Regression tests for adapter-aware `outline_gliding` policy and exact-integer `Emit::Atlas`
//! preservation on Windfoil text during fixed-scale glides vs live scale motion.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, Family, FontSmoothing, Live, Runtime, ScrollSpec, Spring, TextStyle, col,
    el, text,
};

fn glyph_instances<S>(rt: &Runtime<S>) -> Vec<&crate::render::Instance> {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect()
}

/// With `outline_gliding = false` (low-fill-rate legacy Intel iGPU / software GPU) and
/// `FontSmoothing::WindfoilChromium` on a GPU-capable outline store (`Support::Drawn`):
/// - Fixed-scale spring translation (`gliding`) and fractional wheel scroll (`rigid_gliding`) stay
///   on `Emit::Atlas` (`radii[3] == 0.0`) and hit `TextQuads` with zero outline quads.
/// - Actual scale changes (`ScaleMotion::Live`) still emit `Emit::Outline` (`radii[3] > 0.0`)
///   and land back on `Emit::Atlas` at rest.
#[test]
fn low_tier_outline_gliding_off_keeps_fixed_scale_glides_on_atlas_while_live_scale_uses_outlines() {
    fn sidebar_view(x: &f32, _: &mut Cx<f32>) -> El {
        el().size(320.0, 200.0).child(
            col()
                .key("sidebar")
                .size(220.0, 180.0)
                .padding(10.0)
                .gap(8.0)
                .offset(*x, 0.0)
                .offset_motion(Spring::new(0.25, 0.0))
                .child(
                    text("Sidebar sliding smoothly")
                        .w(200.0)
                        .font(TextStyle::new(13.0, 500.0))
                        .color(Color::WHITE)
                        .key("title"),
                ),
        )
    }

    // 1. Fixed-scale spring sidebar slide stays on Emit::Atlas and hits TextQuads.
    let mut rt = Runtime::new(-90.0f32, sidebar_view, (320.0, 200.0), Env::new(true, 1.5));
    assert!(rt.outline_gliding(), "outline_gliding defaults to true");
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_outline_gliding(false);
    assert!(!rt.outline_gliding());
    assert!(rt.text.draws_outlines(), "GPU WindfoilChromium still supports scale outlines");
    assert!(!rt.text.draws_outline_glides(), "outline_gliding=false disables fixed-scale outline glides");

    rt.frame(0.0);
    rt.update(|x, _| *x = 16.0);

    let mut spring_hits = 0u64;
    for step in 1..=24 {
        let before = rt.paint.quads_copied();
        rt.paint.keep.or_insert().off_once = true;
        rt.frame(1.0 / 120.0);
        let glyphs = glyph_instances(&rt);
        assert!(!glyphs.is_empty(), "spring step={step}: must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "spring step={step}: fixed-scale glide with outline_gliding=false must stay on Emit::Atlas"
        );
        spring_hits += rt.paint.quads_copied() - before;
        assert_eq!(rt.paint_keep_mismatches(), 0, "spring step={step}: PaintKeep mismatch");
    }
    assert!(spring_hits > 0, "fixed-scale spring glide must hit quantized TextQuads cache");

    // 2. Fixed-scale fractional wheel scroll (`rigid_gliding`) stays on Emit::Atlas + TextQuads.
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(220.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                let mut r = el().key(format!("r{i}")).size(200.0, 24.0);
                if i == 2 {
                    r = r.child(
                        text("Fractional wheel glide")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    );
                }
                r
            }))
    }

    let mut scroll_rt = Runtime::new((), scroll_view, (220.0, 180.0), Env::new(true, 1.5));
    scroll_rt.set_system_reduced_motion(false);
    scroll_rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    scroll_rt.text.atlas.outlines.set_support(Support::Drawn);
    scroll_rt.set_outline_gliding(false);
    scroll_rt.frame(0.0);

    let mut scroll_hits = 0u64;
    for step in 1..=12 {
        let before = scroll_rt.paint.quads_copied();
        // 0.22 pt @ 1.5x = 0.33 px fractional rigid glide.
        scroll_rt.wheel(100.0, 90.0, -0.22);
        scroll_rt.paint.keep.or_insert().off_once = true;
        scroll_rt.frame(1.0 / 160.0);
        let glyphs = glyph_instances(&scroll_rt);
        assert!(!glyphs.is_empty(), "scroll step={step}: must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "scroll step={step}: fractional rigid_gliding with outline_gliding=false must stay on Emit::Atlas"
        );
        scroll_hits += scroll_rt.paint.quads_copied() - before;
        assert_eq!(scroll_rt.paint_keep_mismatches(), 0, "scroll step={step}: PaintKeep mismatch");
    }
    assert!(scroll_hits > 0, "fractional wheel glide with outline_gliding=false must hit TextQuads");

    // 3. Actual scale motion (`ScaleMotion::Live`) still emits Emit::Outline even when
    // `outline_gliding == false`, and settles cleanly back to Emit::Atlas.
    struct ScaleState {
        tick: u32,
        live: Live<f32>,
    }
    fn scale_view(s: &ScaleState, _: &mut Cx<ScaleState>) -> El {
        col().w_full().h_full().child(
            col()
                .key("live-scaled")
                .size(180.0, 60.0)
                .live_scale(&s.live)
                .child(
                    text("Live zoom")
                        .key("zoom-lbl")
                        .font(TextStyle::new(14.0, 500.0))
                        .color(Color::WHITE),
                ),
        )
    }

    let mut scale_rt = Runtime::new(
        ScaleState { tick: 0, live: Live::new(1.0) },
        scale_view,
        (240.0, 140.0),
        Env::new(true, 1.5),
    );
    scale_rt.set_system_reduced_motion(false);
    scale_rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    scale_rt.text.atlas.outlines.set_support(Support::Drawn);
    scale_rt.set_outline_gliding(false);
    scale_rt.frame(0.0);
    let rest_glyphs = glyph_instances(&scale_rt);
    assert!(!rest_glyphs.is_empty());
    assert!(rest_glyphs.iter().all(|g| g.radii[3] == 0.0), "resting scaled text emits Emit::Atlas");

    let mut saw_outline = false;
    for step in 1..=6 {
        scale_rt.state.live.set(1.0 + 0.05 * step as f32);
        scale_rt.update(|s, _| s.tick += 1);
        scale_rt.frame(1.0 / 60.0);
        let glyphs = glyph_instances(&scale_rt);
        assert!(!glyphs.is_empty());
        if glyphs.iter().all(|g| g.radii[3] > 0.0) {
            saw_outline = true;
        }
    }
    assert!(
        saw_outline,
        "ScaleMotion::Live must still emit Emit::Outline (radii[3] > 0.0) when outline_gliding=false"
    );

    for _ in 0..24 {
        if !scale_rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let settled = glyph_instances(&scale_rt);
    assert!(!settled.is_empty());
    assert!(settled.iter().all(|g| g.radii[3] == 0.0), "settled ScaleMotion::Live returns to Emit::Atlas");
    assert_eq!(scale_rt.paint_keep_mismatches(), 0);
}

/// Even when `outline_gliding == true` (Apple Silicon / discrete GPUs), fixed-scale text whose
/// origin sits on exact integer device pixels (`glide == [0.0; 2]`) — such as height-only
/// streaming growth or exact integer-pixel scroll steps — stays on `Emit::Atlas` + `TextQuads`.
#[test]
fn stationary_height_growth_and_integer_scroll_stay_on_atlas_with_outline_gliding_enabled() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false); // EG1-PR8: EG1-PR5B emits Emit::Outline during active rigid scroll glide even on integer steps
    // 1. Stationary height-only streaming growth (`by_line().reveal(...)`).
    #[derive(Clone)]
    struct StreamState {
        content: String,
    }
    fn stream_view(s: &StreamState, _: &mut Cx<StreamState>) -> El {
        col().w(320.0).h(320.0).child(
            text(s.content.clone())
                .key("stream")
                .w_full()
                .wrap()
                .by_line()
                .font(TextStyle {
                    family: Family::Mono,
                    ..TextStyle::new(13.0, 400.0)
                })
                .color(Color::WHITE)
                .reveal(0.16),
        )
    }

    let mut stream_rt = Runtime::new(
        StreamState { content: "line zero\nline one".to_owned() },
        stream_view,
        (360.0, 340.0),
        Env::new(true, 2.0),
    );
    assert!(stream_rt.outline_gliding());
    stream_rt.set_system_reduced_motion(false);
    stream_rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    stream_rt.text.atlas.outlines.set_support(Support::Drawn);
    stream_rt.frame(0.0);

    stream_rt.update(|s, _| s.content.push_str("\nline two\nline three"));
    let mut stream_hits = 0u64;
    for step in 0..6 {
        let before = stream_rt.paint.quads_copied();
        stream_rt.paint.keep.or_insert().off_once = true;
        stream_rt.frame(1.0 / 120.0);
        let glyphs = glyph_instances(&stream_rt);
        assert!(!glyphs.is_empty(), "stream step={step}: must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "stream step={step}: stationary height growth must stay on Emit::Atlas"
        );
        stream_hits += stream_rt.paint.quads_copied() - before;
    }
    assert!(stream_hits > 0, "settled prefix lines during height growth must hit TextQuads");

    // 2. Exact integer device-pixel scroll steps at 1x scale stay on Emit::Atlas + TextQuads.
    fn int_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(220.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                el().key(format!("row-{i}"))
                    .size(200.0, 24.0)
                    .child(text("Exact integer step").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
            }))
    }

    let mut scroll_rt = Runtime::new((), int_scroll_view, (220.0, 180.0), Env::new(true, 1.0));
    scroll_rt.set_system_reduced_motion(false);
    scroll_rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    scroll_rt.text.atlas.outlines.set_support(Support::Drawn);
    scroll_rt.frame(0.0);

    let mut int_hits = 0u64;
    for step in 1..=6 {
        let before = scroll_rt.paint.quads_copied();
        scroll_rt.wheel(100.0, 90.0, -4.0);
        scroll_rt.paint.keep.or_insert().off_once = true;
        scroll_rt.frame(1.0 / 120.0);
        let glyphs = glyph_instances(&scroll_rt);
        assert!(!glyphs.is_empty(), "int scroll step={step}: must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "int scroll step={step}: exact integer scroll must stay on Emit::Atlas"
        );
        int_hits += scroll_rt.paint.quads_copied() - before;
        assert_eq!(scroll_rt.paint_keep_mismatches(), 0, "int scroll step={step}: PaintKeep mismatch");
    }
    assert!(int_hits > 0, "exact integer scroll steps must hit TextQuads");
}

#[test]
fn live_scale_clamps_raster_bucket_without_snapping_to_unit_masks() {
    const INTER: &[u8] = include_bytes!("../../../../../assets/Inter-Regular.ttf");
    const ALNUM: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

    fn smoothed_text() -> crate::text::TextSystem {
        let mut ts = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
        ts.set_respect_user_font_smoothing(false);
        ts.set_font_smoothing(FontSmoothing::On);
        ts
    }

    // 1. Low-zoom boundary (2^-4.125 ≈ 0.0573): stepping 0.06 -> 0.058 -> 0.057 -> 0.058 -> 0.057
    //    and settling stays on the 1/16x bucket with zero extra masks, misses, or page resets.
    fn low_zoom_view(zoom: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let rows = (60..=160).step_by(2).enumerate().map(|(idx, px)| {
            text(ALNUM)
                .nowrap()
                .font(TextStyle::new(px as f32, 400.0))
                .color(Color::WHITE)
                .absolute(40.0, 40.0 + idx as f32 * 220.0)
        });
        el().w_full().h_full().child(
            el().absolute(0.0, 0.0)
                .size(8000.0, 12000.0)
                .origin(0.0, 0.0)
                .live_scale(zoom)
                .children(rows),
        )
    }

    let expected_low = 51 * ALNUM.len();
    let low_zoom = Live::new(0.06f32);
    let mut low_rt = Runtime::with_text(
        low_zoom.clone(),
        low_zoom_view,
        (1024.0, 800.0),
        Env::new(true, 1.0),
        smoothed_text(),
    );
    low_rt.frame(0.0);
    let low_base = low_rt.text.atlas.rasterized();
    assert!(low_base > 0, "initial 0.06x frame must populate glyph masks");
    assert_eq!(glyph_instances(&low_rt).len(), expected_low);
    assert_eq!(low_rt.text.atlas.missed(), 0);
    assert_eq!(low_rt.text.atlas.resets(), 0);
    assert_eq!(low_rt.text.atlas.page_count(), 1);

    for (step, z) in [0.058f32, 0.057, 0.058, 0.057].into_iter().enumerate() {
        low_zoom.set(z);
        low_rt.frame(1.0 / 120.0);
        let a = &low_rt.text.atlas;
        assert_eq!(glyph_instances(&low_rt).len(), expected_low, "low step={step} z={z}");
        assert_eq!(a.rasterized(), low_base, "low step={step} z={z}: unexpected new glyph masks");
        assert_eq!(a.missed(), 0, "low step={step} z={z}: missed placements");
        assert_eq!(a.resets(), 0, "low step={step} z={z}: atlas page resets");
        assert_eq!(a.page_count(), 1, "low step={step} z={z}: atlas page growth");
    }
    for _ in 0..32 {
        if !low_rt.frame(1.0 / 120.0) {
            break;
        }
    }
    assert_eq!(glyph_instances(&low_rt).len(), expected_low, "low settled glyph count");
    assert_eq!(low_rt.text.atlas.rasterized(), low_base, "low settled must stay on 1/16x masks");
    assert_eq!(low_rt.text.atlas.missed(), 0, "low settled missed placements");
    assert_eq!(low_rt.text.atlas.resets(), 0, "low settled atlas resets");
    assert_eq!(low_rt.text.atlas.page_count(), 1, "low settled atlas pages");

    // 2. High-zoom boundary (2^2.125 ≈ 4.362): stepping across 4.3 -> 4.5 -> 4.3 stays clamped
    //    to the 4.0x live bucket instead of dropping to 1.0x and rasterizing fresh masks.
    const SAMPLE: &str = "AaBbCcDd0123";
    fn high_zoom_view(zoom: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let rows = [14.0f32, 16.0, 18.0, 20.0].into_iter().enumerate().map(|(idx, px)| {
            text(SAMPLE)
                .nowrap()
                .font(TextStyle::new(px, 400.0))
                .color(Color::WHITE)
                .absolute(10.0, 10.0 + idx as f32 * 32.0)
        });
        el().w_full().h_full().child(
            el().absolute(0.0, 0.0)
                .size(400.0, 220.0)
                .origin(0.0, 0.0)
                .live_scale(zoom)
                .children(rows),
        )
    }

    let expected_high = 4 * SAMPLE.len();
    let high_zoom = Live::new(4.0f32);
    let mut high_rt = Runtime::with_text(
        high_zoom.clone(),
        high_zoom_view,
        (1600.0, 900.0),
        Env::new(true, 1.0),
        smoothed_text(),
    );
    high_rt.frame(0.0);
    let high_base = high_rt.text.atlas.rasterized();
    let high_pages = high_rt.text.atlas.page_count();
    assert!(high_base > 0, "initial 4.0x frame must populate glyph masks");
    assert_eq!(glyph_instances(&high_rt).len(), expected_high);

    for (step, z) in [4.3f32, 4.5, 4.3].into_iter().enumerate() {
        high_zoom.set(z);
        high_rt.frame(1.0 / 120.0);
        let a = &high_rt.text.atlas;
        assert_eq!(glyph_instances(&high_rt).len(), expected_high, "high step={step} z={z}");
        assert_eq!(a.rasterized(), high_base, "high step={step} z={z}: dropped out of 4.0x bucket");
        assert_eq!(a.missed(), 0, "high step={step} z={z}: missed placements");
        assert_eq!(a.resets(), 0, "high step={step} z={z}: atlas page resets");
        assert_eq!(a.page_count(), high_pages, "high step={step} z={z}: atlas page growth");
    }
}
