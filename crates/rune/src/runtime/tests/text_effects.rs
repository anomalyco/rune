//! Headless Runtime, Damage, PaintKeep, and CPU-boot pixel tests for `El::text_stroke`
//! and `El::text_shadow`.

use super::*;
use crate::color::Color;
use crate::el::{col, el, text};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{Env, TextShadow, TextStyle};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let clear = [0.0, 0.0, 0.0, 1.0];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), clear).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn glyph_instances<S: 'static>(rt: &Runtime<S>) -> Vec<&crate::render::Instance> {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect()
}

#[test]
fn text_stroke_and_shadow_builders_clamp_and_keep_plain_cold_empty() {
    let plain = text("plain");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());
    assert!(!plain.text.as_ref().unwrap().has_glyph_effects());
    assert_eq!(plain.text.as_ref().unwrap().effect_bleed_pt(), 0.0);

    // Invalid, non-positive, or transparent inputs leave cold unallocated.
    let noop = text("noop")
        .text_stroke(0.0, RED)
        .text_stroke(-2.0, RED)
        .text_stroke(f32::NAN, RED)
        .text_stroke(f32::INFINITY, RED)
        .text_stroke(2.0, Color::TRANSPARENT)
        .text_shadow(2.0, 2.0, 0.0, Color::TRANSPARENT)
        .text_shadow(f32::NAN, 2.0, 0.0, Color::BLACK)
        .text_shadow(2.0, f32::INFINITY, 0.0, Color::BLACK)
        .text_shadow(2.0, 2.0, f32::NAN, Color::BLACK);
    assert!(noop.text.as_ref().unwrap().cold.is_empty());
    assert!(!noop.text.as_ref().unwrap().has_glyph_effects());

    // Width clamps to 16pt; blur clamps to 0..=32pt; setters mutate in place.
    let mut styled = text("title")
        .text_stroke(40.0, RED)
        .text_shadow(4.0, -3.0, 99.0, Color::BLACK)
        .text_shadows([TextShadow::new(1.0, 2.0, -5.0, Color::WHITE)]);
    let spec = styled.text.as_ref().unwrap();
    assert_eq!(spec.cold.text_stroke.unwrap().width, 16.0);
    assert_eq!(spec.cold.text_shadows.len(), 2);
    assert_eq!(spec.cold.text_shadows[0].blur, 32.0);
    assert_eq!(spec.cold.text_shadows[1].blur, 0.0);
    assert!(spec.has_glyph_effects());
    assert!(spec.effect_bleed_pt() > 16.0);

    styled.set_text_stroke(0.0, RED);
    assert!(styled.text.as_ref().unwrap().cold.text_stroke.is_none());
    styled.clear_text_shadows();
    assert!(styled.text.as_ref().unwrap().cold.text_shadows.is_empty());
    assert!(!styled.text.as_ref().unwrap().has_glyph_effects());

    // Non-text elements ignore text_stroke and text_shadow cleanly.
    let box_el = el().text_stroke(2.0, RED).text_shadow(2.0, 2.0, 4.0, Color::BLACK);
    assert!(box_el.text.is_none());
}

#[test]
fn emission_order_puts_shadows_before_strokes_before_fills() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(40.0).child(
            text("AB")
                .key("t")
                .font(TextStyle::new(28.0, 700.0))
                .color(Color::WHITE)
                .text_stroke(3.0, RED)
                .text_shadow(8.0, 6.0, 0.0, BLUE),
        )
    }
    let mut rt = Runtime::new((), view, (240.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let glyphs = glyph_instances(&rt);
    // 2 glyphs × 3 passes (shadow, stroke, fill) = 6 instances.
    assert_eq!(glyphs.len(), 6, "expected 2 shadow + 2 stroke + 2 fill glyph instances, got {}", glyphs.len());

    // Pass 1 (indices 0..2): blue shadow, shifted right & down relative to fill.
    for g in &glyphs[0..2] {
        assert!(g.fill[2] > 0.9 && g.fill[0] < 0.05 && g.fill[1] < 0.05, "expected blue shadow, got {:?}", g.fill);
        assert_eq!(g.params[3], 1.0, "shadow mask uses linear coverage");
    }
    // Pass 2 (indices 2..4): red stroke, wider and taller than fill.
    for g in &glyphs[2..4] {
        assert!(g.fill[0] > 0.9 && g.fill[1] < 0.05 && g.fill[2] < 0.05, "expected red stroke, got {:?}", g.fill);
        assert_eq!(g.params[3], 1.0, "stroke mask uses linear coverage");
    }
    // Pass 3 (indices 4..6): white fill on top.
    for g in &glyphs[4..6] {
        assert!(g.fill[0] > 0.9 && g.fill[1] > 0.9 && g.fill[2] > 0.9, "expected white fill, got {:?}", g.fill);
    }
    // Shadow rect is shifted right (+8) and down (+6) compared to stroke rect.
    assert!((glyphs[0].rect[0] - glyphs[2].rect[0] - 8.0).abs() <= 1.5);
    assert!((glyphs[0].rect[1] - glyphs[2].rect[1] - 6.0).abs() <= 1.5);
    // Stroke rect surrounds fill rect on all sides.
    assert!(glyphs[2].rect[0] < glyphs[4].rect[0]);
    assert!(glyphs[2].rect[1] < glyphs[4].rect[1]);
    assert!(glyphs[2].rect[0] + glyphs[2].rect[2] > glyphs[4].rect[0] + glyphs[4].rect[2]);
    assert!(glyphs[2].rect[1] + glyphs[2].rect[3] > glyphs[4].rect[1] + glyphs[4].rect[3]);
}

#[test]
fn cpu_boot_renders_crisp_stroke_hard_shadow_and_blurred_shadow_pixels() {
    fn stroke_view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(40.0).child(
            text("H")
                .font(TextStyle::new(36.0, 700.0))
                .color(Color::WHITE)
                .text_stroke(4.0, RED),
        )
    }
    let mut rt = Runtime::new((), stroke_view, (160.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let px = render_cpu(&rt, 160, 140);
    let (mut red_only, mut white_px) = (0usize, 0usize);
    // BGRA8 layout in cpu_boot: [B, G, R, A].
    for chunk in px.as_chunks::<4>().0 {
        let (b, g, r) = (chunk[0], chunk[1], chunk[2]);
        if r > 180 && g < 40 && b < 40 {
            red_only += 1;
        }
        if r > 200 && g > 200 && b > 200 {
            white_px += 1;
        }
    }
    assert!(red_only > 80, "expected visible red stroke halo pixels (got {red_only})");
    assert!(white_px > 80, "expected white fill pixels drawn over stroke (got {white_px})");

    // Soft blurred drop shadow: intermediate blue halo values + wider footprint than hard shadow.
    fn shadow_view(&blur: &f32, _: &mut Cx<f32>) -> El {
        col().padding(40.0).child(
            text("H")
                .font(TextStyle::new(36.0, 700.0))
                .color(Color::WHITE)
                .text_shadow(14.0, 12.0, blur, BLUE),
        )
    }
    let make_shadow = |blur: f32| {
        let mut r = Runtime::new(blur, shadow_view, (180.0, 160.0), Env::new(true, 1.0));
        r.frame(0.0);
        render_cpu(&r, 180, 160)
    };
    let hard_px = make_shadow(0.0);
    let soft_px = make_shadow(10.0);
    let count_blue = |buf: &[u8]| -> (usize, usize) {
        let (mut total, mut mid) = (0usize, 0usize);
        for chunk in buf.as_chunks::<4>().0 {
            let (b, g, r) = (chunk[0], chunk[1], chunk[2]);
            if b > 10 && r < 40 && g < 40 {
                total += 1;
                if b < 220 {
                    mid += 1;
                }
            }
        }
        (total, mid)
    };
    let (hard_total, _) = count_blue(&hard_px);
    let (soft_total, soft_mid) = count_blue(&soft_px);
    assert!(hard_total > 60, "expected hard blue shadow pixels (got {hard_total})");
    assert!(soft_total > hard_total + 100, "blurred shadow must cover a wider footprint than hard shadow (soft={soft_total}, hard={hard_total})");
    assert!(soft_mid > 100, "blurred shadow must produce smooth intermediate alpha falloff (mid={soft_mid})");
}

#[test]
fn damage_plan_expands_to_cover_stroke_and_blurred_shadow_and_paint_keep_reuses() {
    struct S {
        stroke: bool,
        shadow: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut t = text("Hi")
            .key("label")
            .font(TextStyle::new(28.0, 600.0))
            .color(Color::WHITE);
        if s.stroke {
            t = t.text_stroke(6.0, RED);
        }
        if s.shadow {
            t = t.text_shadow(24.0, 18.0, 8.0, BLUE);
        }
        col().padding(40.0).child(t)
    }
    let size = (240u32, 160u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut rt = Runtime::new(S { stroke: false, shadow: false }, view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let plain_glyphs = glyph_instances(&rt);
    let plain_max_x = plain_glyphs.iter().map(|g| g.rect[0] + g.rect[2]).fold(0.0f32, f32::max);
    let plain_max_y = plain_glyphs.iter().map(|g| g.rect[1] + g.rect[3]).fold(0.0f32, f32::max);

    let mut damage = Damage::default();
    let _ = damage.plan(None, &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true);
    let prev = rt.instances.clone();

    // Enable offset + blurred shadow and stroke; damage rect must expand to cover the full shadow.
    rt.state.stroke = true;
    rt.state.shadow = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let plan = damage.plan(Some(&prev), &rt.instances, size, clear, 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true);
    let Plan::Part { draw, .. } = plan else {
        panic!("expected partial damage plan on toggling text effects, got {plan:?}");
    };
    let dirty_max_x = draw.iter().map(|r| (r[0] + r[2]) as f32).fold(0.0f32, f32::max);
    let dirty_max_y = draw.iter().map(|r| (r[1] + r[3]) as f32).fold(0.0f32, f32::max);
    assert!(
        dirty_max_x >= plain_max_x + 24.0,
        "damage rect right {dirty_max_x} must cover shifted + blurred shadow past {plain_max_x}",
    );
    assert!(
        dirty_max_y >= plain_max_y + 18.0,
        "damage rect bottom {dirty_max_y} must cover shifted + blurred shadow past {plain_max_y}",
    );

    // Subsequent unchanged frame reuses cleanly via PaintKeep and stays idle.
    let want_next = rt.frame(2.0 / 60.0);
    assert!(!want_next, "settled stroked/shadowed text must ask for no frame");
}

#[test]
fn shadow_bleed_prevents_premature_viewport_culling_and_exports_css() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Place text above the top of the viewport (`y = -36`), with a +48pt downward shadow
        // so the glyphs themselves are offscreen but their shadow lands inside `y > 0`.
        col().child(
            text("H")
                .offset(20.0, -36.0)
                .font(TextStyle::new(28.0, 700.0))
                .color(Color::WHITE)
                .text_stroke(2.0, RED)
                .text_shadow(0.0, 48.0, 4.0, BLUE),
        )
    }
    let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let px = render_cpu(&rt, 120, 80);
    let blue_px = px.as_chunks::<4>().0.iter().filter(|c| c[0] > 20 && c[2] < 40).count();
    assert!(blue_px > 30, "downward shadow of offscreen-top text must still paint inside viewport (blue_px={blue_px})");

    let mut export_rt = Runtime::new((), view, (120.0, 80.0), Env::default());
    export_rt.page_mode();
    export_rt.frame(0.0);
    let nodes = export_rt.export_nodes();
    let text_node = nodes.iter().find(|n| n.inner == "H").expect("exported H node");
    assert!(text_node.decls.iter().any(|d| d.0 == "-webkit-text-stroke"), "exported decls must include -webkit-text-stroke: {:?}", text_node.decls);
    assert!(text_node.decls.contains(&("paint-order", "stroke fill".into())), "exported decls must include paint-order:stroke fill: {:?}", text_node.decls);
    assert!(text_node.decls.iter().any(|d| d.0 == "text-shadow"), "exported decls must include text-shadow: {:?}", text_node.decls);
}

#[test]
fn plain_text_keeps_text_quads_fast_path_with_zero_overhead() {
    fn view(s: &u32, _: &mut Cx<u32>) -> El {
        col()
            .padding(20.0)
            .child(text("Hello world").key("plain").font(TextStyle::new(16.0, 400.0)).color(Color::WHITE))
            .child(text(format!("tick {s}")).key("tick"))
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let copies = rt.paint.quads_copied();
    rt.update(|s, _| *s += 1);
    rt.frame(2.0 / 60.0);
    assert!(rt.paint.quads_copied() > copies, "plain text must continue using TextQuads copy cache");
}
#[test]
fn per_range_stroke_and_shadow_builders_override_suppress_and_order_passes() {
    const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

    // Invalid, empty, non-char-boundary, or transparent/zero overrides on plain text do not allocate.
    let noop = text("éx")
        .text_stroke_range(0..1, 2.0, RED) // splits UTF-8 'é'
        .text_stroke_range(2..2, 2.0, RED)
        .text_stroke_range(0..2, 0.0, RED)
        .text_stroke_range(0..2, f32::NAN, RED)
        .text_stroke_range(0..2, 2.0, Color::TRANSPARENT)
        .text_shadow_range(0..1, 2.0, 2.0, 0.0, BLUE)
        .text_shadow_range(0..2, 2.0, 2.0, 0.0, Color::TRANSPARENT)
        .text_shadow_range(0..2, f32::INFINITY, 2.0, 0.0, BLUE);
    assert!(noop.text.as_ref().unwrap().cold.is_empty());
    assert!(!noop.text.as_ref().unwrap().has_glyph_effects());

    // Range-only effects enable `has_glyph_effects`, clamp width/blur, and report bleed.
    let ranged = text("AB")
        .text_stroke_range(0..1, 50.0, RED)
        .text_shadow_range(1..2, 6.0, 4.0, 99.0, BLUE);
    let spec = ranged.text.as_ref().unwrap();
    assert!(spec.has_glyph_effects());
    assert_eq!(spec.cold.text_stroke_ranges[0].2.unwrap().width, 16.0);
    assert_eq!(spec.cold.text_shadow_ranges[0].2.unwrap().blur, 32.0);
    assert!(spec.effect_bleed_pt() > 48.0);

    // "ABC": base stroke RED (2pt) + base shadow BLUE (4, 4).
    // - 'A' (0..1): keeps base RED stroke + base BLUE shadow.
    // - 'B' (1..2): overrides stroke to GREEN (4pt), suppresses shadow (transparent).
    // - 'C' (2..3): suppresses stroke (0pt), overrides shadow to GREEN (8, 6).
    fn view(flip: &bool, _: &mut Cx<bool>) -> El {
        let b_stroke = if *flip { BLUE } else { GREEN };
        col().padding(40.0).child(
            text("ABC")
                .key("t")
                .font(TextStyle::new(28.0, 700.0))
                .color(Color::WHITE)
                .text_stroke(2.0, RED)
                .text_shadow(4.0, 4.0, 0.0, BLUE)
                .text_stroke_range(1..2, 4.0, b_stroke)
                .text_stroke_range(2..3, 0.0, RED)
                .text_shadow_range(1..2, 0.0, 0.0, 0.0, Color::TRANSPARENT)
                .text_shadow_range(2..3, 8.0, 6.0, 0.0, GREEN),
        )
    }

    let mut rt = Runtime::new(false, view, (260.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let glyphs = glyph_instances(&rt);
    // 2 shadows (A: blue, C: green) + 2 strokes (A: red, B: green) + 3 fills (A, B, C: white) = 7.
    assert_eq!(glyphs.len(), 7, "expected 2 shadows + 2 strokes + 3 fills, got {}", glyphs.len());
    let is_red = |f: [f32; 4]| f[0] > 0.9 && f[1] < 0.05 && f[2] < 0.05;
    let is_green = |f: [f32; 4]| f[1] > 0.9 && f[0] < 0.05 && f[2] < 0.05;
    let is_blue = |f: [f32; 4]| f[2] > 0.9 && f[0] < 0.05 && f[1] < 0.05;
    let is_white = |f: [f32; 4]| f[0] > 0.9 && f[1] > 0.9 && f[2] > 0.9;

    assert!(is_blue(glyphs[0].fill), "shadow 0 should be A's blue base shadow: {:?}", glyphs[0].fill);
    assert!(is_green(glyphs[1].fill), "shadow 1 should be C's green range shadow: {:?}", glyphs[1].fill);
    assert!(is_red(glyphs[2].fill), "stroke 0 should be A's red base stroke: {:?}", glyphs[2].fill);
    assert!(is_green(glyphs[3].fill), "stroke 1 should be B's green range stroke: {:?}", glyphs[3].fill);
    for g in &glyphs[4..7] {
        assert!(is_white(g.fill), "fills must sit on top in white: {:?}", g.fill);
    }

    // Mutating only a per-range stroke invalidates keep_epoch and repaints the new colour.
    rt.update(|flip, _| *flip = true);
    rt.frame(1.0 / 60.0);
    let glyphs2 = glyph_instances(&rt);
    assert_eq!(glyphs2.len(), 7);
    assert!(is_blue(glyphs2[3].fill), "updated B stroke should repaint blue: {:?}", glyphs2[3].fill);
}
