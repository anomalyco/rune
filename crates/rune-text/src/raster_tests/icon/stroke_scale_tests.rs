use rune_core::color::Color;

use crate::icon::stroke_scale::{DEFAULT_STROKE_SCALE_Q, quantize};
use crate::icon::{Facing, Icon, icon_coverage, icon_coverage_scaled};
use crate::TextSystem;

/// Horizontal stroked line matching the reproducer in issue #2858, built with literal `Icon`
/// fields to guarantee struct-literal compatibility.
static STROKE_LINE: Icon = Icon {
    name: "stroke-line",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="butt"/>"#,
};

/// Stroked line relying on SVG's implicit default `stroke-width: 1`.
static DEFAULT_WIDTH_LINE: Icon = Icon {
    name: "default-width-line",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-linecap="butt"/>"#,
};

/// Inherited `stroke-width` across nested `<g>` groups must scale once, never squared.
static NESTED_GROUP_LINE: Icon = Icon {
    name: "nested-group-line",
    view: 24.0,
    body: r#"<g stroke="currentColor" stroke-width="2"><g><path d="M2 12H22" fill="none" stroke-linecap="butt"/></g></g>"#,
};

/// Two lines: top has `vector-effect="non-scaling-stroke"`, bottom scales normally.
static NON_SCALING_MONO: Icon = Icon {
    name: "non-scaling-mono",
    view: 24.0,
    body: r#"<path d="M2 6H22" fill="none" stroke="currentColor" stroke-width="2" vector-effect="non-scaling-stroke"/><path d="M2 18H22" fill="none" stroke="currentColor" stroke-width="2"/>"#,
};

/// Animated monochrome stroked line.
static ANIM_STROKE: Icon = Icon {
    name: "anim-stroke",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="butt"><animate attributeName="opacity" values="0.6;1;0.6" dur="1s" repeatCount="indefinite"/></path>"#,
};

fn vertical_thickness_cov(cov: &[u8], px: u32, y_range: std::ops::Range<usize>) -> f32 {
    let x = (px / 2) as usize;
    y_range.map(|y| cov[y * px as usize + x] as f32 / 255.0).sum()
}

#[test]
fn quantize_sanitizes_invalid_and_bounds_cache_keys() {
    for bad in [0.0, -0.0, -1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(quantize(bad), (DEFAULT_STROKE_SCALE_Q, 1.0), "bad scale {bad:?} must sanitize to 1.0");
    }
    assert_eq!(quantize(1.0), (DEFAULT_STROKE_SCALE_Q, 1.0));
    assert_eq!(quantize(1.0 + 1e-5), (DEFAULT_STROKE_SCALE_Q, 1.0), "near-identical scale reuses bucket");
    assert_eq!(quantize(0.5), (128, 0.5));
    assert_eq!(quantize(2.0), (512, 2.0));
    // Tiny positive scale stays strictly positive; huge scale caps cleanly.
    let (q_min, s_min) = quantize(1e-9);
    assert_eq!(q_min, 1);
    assert!(s_min > 0.0);
    let (q_max, s_max) = quantize(10_000.0);
    assert_eq!(q_max, 64 * 256);
    assert_eq!(s_max, 64.0);
}

#[test]
fn monochrome_stroke_scale_scales_explicit_default_nested_and_respects_non_scaling() {
    let px = 48u32;
    let half = vertical_thickness_cov(&icon_coverage_scaled(&STROKE_LINE, px, 0.5), px, 0..px as usize);
    let one = vertical_thickness_cov(&icon_coverage_scaled(&STROKE_LINE, px, 1.0), px, 0..px as usize);
    let two = vertical_thickness_cov(&icon_coverage_scaled(&STROKE_LINE, px, 2.0), px, 0..px as usize);
    assert_eq!(icon_coverage(&STROKE_LINE, px), icon_coverage_scaled(&STROKE_LINE, px, 1.0));
    assert!((one - 4.0).abs() < 0.15, "expected ~4px stroke at 48px, got {one}");
    assert!((half - 2.0).abs() < 0.15, "expected ~2px stroke at 0.5x, got {half}");
    assert!((two - 8.0).abs() < 0.15, "expected ~8px stroke at 2.0x, got {two}");
    assert!(half < one && one < two);

    // Default SVG stroke-width (1.0 when omitted) also scales.
    let def_half = vertical_thickness_cov(&icon_coverage_scaled(&DEFAULT_WIDTH_LINE, px, 0.5), px, 0..px as usize);
    let def_one = vertical_thickness_cov(&icon_coverage_scaled(&DEFAULT_WIDTH_LINE, px, 1.0), px, 0..px as usize);
    let def_two = vertical_thickness_cov(&icon_coverage_scaled(&DEFAULT_WIDTH_LINE, px, 2.0), px, 0..px as usize);
    assert!(def_half < def_one && def_one < def_two, "default stroke-width must scale: {def_half} < {def_one} < {def_two}");

    // Nested groups scale stroke-width once, matching a flat element.
    assert_eq!(icon_coverage_scaled(&NESTED_GROUP_LINE, px, 0.5), icon_coverage_scaled(&STROKE_LINE, px, 0.5));
    assert_eq!(icon_coverage_scaled(&NESTED_GROUP_LINE, px, 2.0), icon_coverage_scaled(&STROKE_LINE, px, 2.0));

    // vector-effect="non-scaling-stroke" stays unscaled while its sibling scales.
    let ns_1 = icon_coverage_scaled(&NON_SCALING_MONO, px, 1.0);
    let ns_2 = icon_coverage_scaled(&NON_SCALING_MONO, px, 2.0);
    let top_1 = vertical_thickness_cov(&ns_1, px, 0..24);
    let top_2 = vertical_thickness_cov(&ns_2, px, 0..24);
    let bot_1 = vertical_thickness_cov(&ns_1, px, 24..48);
    let bot_2 = vertical_thickness_cov(&ns_2, px, 24..48);
    assert!((top_1 - top_2).abs() < 0.05, "non-scaling-stroke must not change: {top_1} vs {top_2}");
    assert!(bot_2 > bot_1 * 1.8, "normal sibling must scale: {bot_1} -> {bot_2}");
}

#[test]
fn monochrome_atlas_and_animated_cache_keys_distinguish_and_reuse_stroke_scales() {
    let mut text = TextSystem::default();
    let q_one = text.icon_quad_sized_scaled(&STROKE_LINE, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0).unwrap();
    assert_eq!(text.atlas.icons.len(), 1);

    // Identical, near-identical, and sanitized invalid scales reuse the 1.0 atlas entry.
    for s in [1.0, 1.0 + 1e-5, 0.0, -2.0, f32::NAN] {
        let q = text.icon_quad_sized_scaled(&STROKE_LINE, (32, 32.0), [0.0, 0.0], Facing::Upright, s).unwrap();
        assert_eq!(q.uv, q_one.uv, "scale {s:?} should reuse the 1.0 atlas entry");
    }
    assert_eq!(text.atlas.icons.len(), 1);

    // Distinct scales get distinct atlas entries.
    let q_half = text.icon_quad_sized_scaled(&STROKE_LINE, (32, 32.0), [0.0, 0.0], Facing::Upright, 0.5).unwrap();
    let q_two = text.icon_quad_sized_scaled(&STROKE_LINE, (32, 32.0), [0.0, 0.0], Facing::Upright, 2.0).unwrap();
    assert_ne!(q_half.uv, q_one.uv);
    assert_ne!(q_two.uv, q_one.uv);
    assert_ne!(q_half.uv, q_two.uv);
    assert_eq!(text.atlas.icons.len(), 3);

    // Animated monochrome icons honor stroke_scale in both rest coverage and live slots.
    let anim_half = vertical_thickness_cov(&icon_coverage_scaled(&ANIM_STROKE, 48, 0.5), 48, 0..48);
    let anim_two = vertical_thickness_cov(&icon_coverage_scaled(&ANIM_STROKE, 48, 2.0), 48, 0..48);
    assert!(anim_two > anim_half * 3.0, "animated rest coverage must scale: {anim_half} vs {anim_two}");

    assert_eq!(text.icon_kind(&ANIM_STROKE), crate::IconKind::AnimatedMono);
    let a1 = text.animated_icon_quad_scaled(&ANIM_STROKE, (32, 32.0), [0.0, 0.0], Facing::Upright, 1.0, 0.0, 0.0, 1).unwrap();
    let a2 = text.animated_icon_quad_scaled(&ANIM_STROKE, (32, 32.0), [0.0, 0.0], Facing::Upright, 2.0, 0.0, 0.0, 1).unwrap();
    assert_ne!(a1.quad.uv, a2.quad.uv, "animated slots must key by stroke_scale");
    assert!(text.icon_anim_slots_ready_scaled(&ANIM_STROKE, (32, 32.0), Facing::Upright, 2.0, 1));
}

#[cfg(feature = "svg")]
mod color_svg {
    use super::*;

    static COLOR_EXPLICIT: Icon = Icon {
        name: "color-explicit",
        view: 24.0,
        body: r##"<path d="M2 12H22" fill="none" stroke="#ff0000" stroke-width="2" stroke-linecap="butt"/>"##,
    };

    static COLOR_DEFAULT: Icon = Icon {
        name: "color-default",
        view: 24.0,
        body: r##"<path d="M2 12H22" fill="none" stroke="#00ff00" stroke-linecap="butt"/>"##,
    };

    static COLOR_INLINE_STYLE: Icon = Icon::svg(
        "color-inline-style",
        r##"<svg viewBox="0 0 24 24"><path d="M2 12H22" stroke="#ff0000" style="fill:none;stroke-width:2px;"/></svg>"##,
    );

    static COLOR_CSS_BLOCK: Icon = Icon::svg(
        "color-css-block",
        r##"<svg viewBox="0 0 24 24"><style>.s { fill: none; stroke-width: 2; }</style><path class="s" stroke="#ff0000" d="M2 12H22"/></svg>"##,
    );

    static COLOR_NESTED_AND_NON_SCALING: Icon = Icon::svg(
        "color-nested-ns",
        r##"<svg viewBox="0 0 24 24"><g stroke="#ff0000" stroke-width="2"><path d="M2 6H22" fill="none" vector-effect="non-scaling-stroke"/><g><path d="M2 18H22" fill="none"/></g></g></svg>"##,
    );

    fn vertical_thickness_rgba(pixels: &rune_image::pixels::Pixels, y_range: std::ops::Range<usize>) -> f32 {
        let (w, _) = pixels.size();
        let x = (w / 2) as usize;
        let rgba = pixels.rgba();
        y_range.map(|y| rgba[(y * w as usize + x) * 4 + 3] as f32 / 255.0).sum()
    }

    #[test]
    fn color_icon_scales_explicit_default_css_and_respects_non_scaling_and_cache() {
        let mut text = TextSystem::default();
        let px = 48u32;

        // Explicit stroke-width="2"
        let p_half = text.color_icon_scaled(&COLOR_EXPLICIT, px, Color::WHITE, false, 0.5).unwrap().clone();
        let p_one = text.color_icon_scaled(&COLOR_EXPLICIT, px, Color::WHITE, false, 1.0).unwrap().clone();
        let p_two = text.color_icon_scaled(&COLOR_EXPLICIT, px, Color::WHITE, false, 2.0).unwrap().clone();
        let t_half = vertical_thickness_rgba(&p_half, 0..px as usize);
        let t_one = vertical_thickness_rgba(&p_one, 0..px as usize);
        let t_two = vertical_thickness_rgba(&p_two, 0..px as usize);
        assert!((t_half - 2.0).abs() < 0.25, "0.5x color stroke expected ~2px, got {t_half}");
        assert!((t_one - 4.0).abs() < 0.25, "1.0x color stroke expected ~4px, got {t_one}");
        assert!((t_two - 8.0).abs() < 0.25, "2.0x color stroke expected ~8px, got {t_two}");
        assert_eq!(text.raster.color_icons.image_count(), 3);

        // Cache reuse for identical, near-identical, and sanitized scales.
        let one_sig = p_one.signature();
        for s in [1.0, 1.0 + 1e-5, 0.0, -1.0, f32::NAN] {
            let hit = text.color_icon_scaled(&COLOR_EXPLICIT, px, Color::WHITE, false, s).unwrap();
            assert_eq!(hit.signature(), one_sig, "scale {s:?} must hit cached 1.0 color image");
        }
        assert_eq!(text.raster.color_icons.image_count(), 3);

        // Default stroke-width (omitted, SVG default 1).
        let d_half = vertical_thickness_rgba(text.color_icon_scaled(&COLOR_DEFAULT, px, Color::WHITE, false, 0.5).unwrap(), 0..px as usize);
        let d_one = vertical_thickness_rgba(text.color_icon_scaled(&COLOR_DEFAULT, px, Color::WHITE, false, 1.0).unwrap(), 0..px as usize);
        let d_two = vertical_thickness_rgba(text.color_icon_scaled(&COLOR_DEFAULT, px, Color::WHITE, false, 2.0).unwrap(), 0..px as usize);
        assert!(d_half < d_one && d_one < d_two, "default color stroke must scale: {d_half} < {d_one} < {d_two}");

        // Inline style="..." and <style> block.
        for ic in [&COLOR_INLINE_STYLE, &COLOR_CSS_BLOCK] {
            let s_half = vertical_thickness_rgba(text.color_icon_scaled(ic, px, Color::WHITE, false, 0.5).unwrap(), 0..px as usize);
            let s_two = vertical_thickness_rgba(text.color_icon_scaled(ic, px, Color::WHITE, false, 2.0).unwrap(), 0..px as usize);
            assert!(s_two > s_half * 3.0, "{}: CSS stroke-width must scale: {s_half} vs {s_two}", ic.name);
        }

        // Nested group scales once (not squared) and vector-effect="non-scaling-stroke" stays unscaled.
        let ns_1 = text.color_icon_scaled(&COLOR_NESTED_AND_NON_SCALING, px, Color::WHITE, false, 1.0).unwrap().clone();
        let ns_2 = text.color_icon_scaled(&COLOR_NESTED_AND_NON_SCALING, px, Color::WHITE, false, 2.0).unwrap().clone();
        let top_1 = vertical_thickness_rgba(&ns_1, 0..24);
        let top_2 = vertical_thickness_rgba(&ns_2, 0..24);
        let bot_1 = vertical_thickness_rgba(&ns_1, 24..48);
        let bot_2 = vertical_thickness_rgba(&ns_2, 24..48);
        assert!((top_1 - top_2).abs() < 0.2, "non-scaling-stroke must keep inherited unscaled width: {top_1} vs {top_2}");
        assert!((bot_2 - bot_1 * 2.0).abs() < 0.35, "nested group must scale once (2x), not squared: {bot_1} -> {bot_2}");

        // icon_one_color + stroke_scale work together.
        let one_half = vertical_thickness_rgba(text.color_icon_scaled(&COLOR_EXPLICIT, px, Color::WHITE, true, 0.5).unwrap(), 0..px as usize);
        let one_two = vertical_thickness_rgba(text.color_icon_scaled(&COLOR_EXPLICIT, px, Color::WHITE, true, 2.0).unwrap(), 0..px as usize);
        assert!(one_two > one_half * 3.0, "one-color silhouette must honor stroke_scale: {one_half} vs {one_two}");
    }
}
