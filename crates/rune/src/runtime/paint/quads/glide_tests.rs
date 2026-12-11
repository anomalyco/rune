use super::*;
use crate::render::cpu_boot::{CpuPainter, Scene, Target, attach_text};
use crate::text::{FontSmoothing, SubpixelOrder, note_dual_source};
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, Span, Spring, TextStyle, col, el, rich, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

/// Bit-exact comparison of all geometric and visual instance fields (excluding atlas shelf UV/page
/// placement order, which may differ when `whole_piece` pre-rasterizes ahead of `vis_lines`).
fn assert_instances_draw_bits_eq<S>(cached: &Runtime<S>, uncached: &Runtime<S>, ctx: &str) {
    assert_eq!(
        cached.instances.len(),
        uncached.instances.len(),
        "{ctx}: instance count mismatch"
    );
    for (idx, (a, b)) in cached.instances.iter().zip(&uncached.instances).enumerate() {
        assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits), "{ctx}[{idx}]: rect");
        assert_eq!(a.radii.map(f32::to_bits), b.radii.map(f32::to_bits), "{ctx}[{idx}]: radii");
        assert_eq!(a.fill.map(f32::to_bits), b.fill.map(f32::to_bits), "{ctx}[{idx}]: fill");
        assert_eq!(a.border.map(f32::to_bits), b.border.map(f32::to_bits), "{ctx}[{idx}]: border");
        assert_eq!(a.params[0].to_bits(), b.params[0].to_bits(), "{ctx}[{idx}]: params[0]");
        assert_eq!(a.params[1].to_bits(), b.params[1].to_bits(), "{ctx}[{idx}]: params[1]");
        assert_eq!(a.params[3].to_bits(), b.params[3].to_bits(), "{ctx}[{idx}]: params[3]");
        assert_eq!(a.clip.map(f32::to_bits), b.clip.map(f32::to_bits), "{ctx}[{idx}]: clip");
        assert_eq!(a.fade, b.fade, "{ctx}[{idx}]: fade");
    }
}

fn sidebar_view(x: &f32, _: &mut Cx<f32>) -> El {
    let spans = vec![
        Span { color: Some(rgb(0.92, 0.45, 0.25)), ..Span::new(0, 7) },
        Span { color: Some(rgb(0.35, 0.82, 0.58)), ..Span::new(8, 15) },
    ];
    el().size(320.0, 200.0).child(
        col()
            .key("sidebar-inner")
            .size(220.0, 180.0)
            .padding(10.0)
            .gap(8.0)
            .offset(*x, 0.0)
            .offset_motion(Spring::new(0.25, 0.0))
            .child(
                rich("Sidebar sliding smoothly across frames", spans)
                    .w(200.0)
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE)
                    .key("title"),
            )
            .child(
                text("Workspace navigation items keep exact glyph placement")
                    .w(200.0)
                    .wrap()
                    .font(TextStyle::new(12.0, 400.0))
                    .color(rgb(0.85, 0.88, 0.92))
                    .key("body"),
            ),
    )
}

/// Sliding text (such as a spring-animated sidebar) under `Emit::Atlas` (`Support::MasksOnly`
/// Windfoil modes, `WindfoilRgb` RGB/BGR, `DirectWrite`, `ClearType`, and `On`) warms and hits
/// `TextQuads` across quantized glide phases without Parley re-walk while producing pixel-exact
/// glyph coordinates bit-for-bit identical to uncached emission.
#[test]
fn sliding_atlas_text_hits_text_quads_across_quantized_glide_phases() {
    note_dual_source(true);
    let configs: &[(FontSmoothing, SubpixelOrder, bool, f32)] = &[
        (FontSmoothing::WindfoilChromium, SubpixelOrder::Rgb, true, 1.0),
        (FontSmoothing::Windfoil, SubpixelOrder::Rgb, true, 1.5),
        (FontSmoothing::WindfoilRgb, SubpixelOrder::Rgb, true, 1.5),
        (FontSmoothing::WindfoilRgb, SubpixelOrder::Bgr, true, 1.5),
        (FontSmoothing::ClearType, SubpixelOrder::Rgb, false, 1.0),
        (FontSmoothing::DirectWrite, SubpixelOrder::Rgb, false, 1.5),
        (FontSmoothing::On, SubpixelOrder::Rgb, false, 1.5),
    ];

    for &(mode, order, masks_only, scale) in configs {
        let mut cached = Runtime::new(-90.0f32, sidebar_view, (320.0, 200.0), Env::new(true, scale));
        let mut uncached = Runtime::new(-90.0f32, sidebar_view, (320.0, 200.0), Env::new(true, scale));
        for rt in [&mut cached, &mut uncached] {
            rt.set_system_reduced_motion(false);
            let _c = rt.text.set_respect_user_font_smoothing(false);
            if masks_only {
                attach_text(&mut rt.text.atlas);
            }
            rt.set_font_smoothing(mode);
            let _o = rt.text.set_subpixel_order(order);
        }
        uncached.paint.text_quads.set_limits(0, 0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert_instances_draw_bits_eq(&cached, &uncached, "initial");

        // Trigger a spring slide crossing x = 0 from partially clipped (-90 pt) to resting (+16 pt).
        for rt in [&mut cached, &mut uncached] {
            rt.update(|x, _| *x = 16.0);
        }

        let mut total_hits = 0u64;
        let mut glided_frames = 0usize;
        let mut painter = CpuPainter::new(2);
        let (pw, ph) = ((320.0 * scale).round() as u32, (200.0 * scale).round() as u32);
        let mut buf = vec![0u8; (pw * ph * 4) as usize];

        for step in 1..=36 {
            let before_hits = cached.paint.quads_copied();
            for rt in [&mut cached, &mut uncached] {
                rt.paint.keep.off_once = true;
                rt.frame(1.0 / 120.0);
            }
            let glyphs: Vec<_> = cached.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
            assert!(!glyphs.is_empty(), "{mode:?}/{order:?} step={step}: must emit glyphs");
            assert!(
                glyphs.iter().all(|g| g.radii[3] == 0.0),
                "{mode:?}/{order:?} step={step}: must stay on Emit::Atlas"
            );
            assert_instances_draw_bits_eq(
                &cached,
                &uncached,
                &format!("{mode:?}/{order:?} scale={scale} step={step}"),
            );
            assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);

            if cached.paint.text_quads.glide_len() > 0 {
                glided_frames += 1;
            }
            total_hits += cached.paint.quads_copied() - before_hits;

            if masks_only {
                let _rep = painter.fill_masks(&mut cached.text.atlas);
                let scene = Scene::new(&cached.instances, &cached.text.atlas, &cached.images, (pw, ph), cached.clear_color())
                    .lcd(cached.text.atlas.lcd);
                assert_eq!(scene.needs_gpu(), None);
                painter
                    .paint(&scene, &mut Target::new(&mut buf, pw, ph))
                    .expect("CPU MasksOnly glided frame paints cleanly");
            }
        }

        assert!(
            glided_frames > 0,
            "{mode:?}/{order:?} scale={scale}: expected active quantized glide phase entries"
        );
        // After warming at most 4 phases per text leaf, subsequent frames hit TextQuads directly.
        assert!(
            total_hits >= 20,
            "{mode:?}/{order:?} scale={scale}: expected warm TextQuads hits across slide, got {total_hits}"
        );
    }
}

/// Fractional vertical scroll glide under `Support::MasksOnly` and `ClearType` / `DirectWrite`
/// hits `TextQuads` across quantized y-glide phases, matches uncached emission bit-for-bit, and
/// produces zero `PaintKeep` mismatches.
#[test]
fn vertical_fractional_scroll_glide_hits_text_quads_under_masks_only_and_cleartype() {
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(220.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..16).map(|i| {
                el().key(format!("r{i}"))
                    .size(200.0, 24.0)
                    .child(text(format!("Row {i:02} fractional vertical glide")).font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
            }))
    }

    for &(mode, masks_only) in &[
        (FontSmoothing::WindfoilChromium, true),
        (FontSmoothing::ClearType, false),
        (FontSmoothing::On, false),
    ] {
        let mut cached = Runtime::new((), scroll_view, (220.0, 160.0), Env::new(true, 1.5));
        let mut uncached = Runtime::new((), scroll_view, (220.0, 160.0), Env::new(true, 1.5));
        for rt in [&mut cached, &mut uncached] {
            rt.set_system_reduced_motion(false);
            let _c = rt.text.set_respect_user_font_smoothing(false);
            if masks_only {
                attach_text(&mut rt.text.atlas);
            }
            rt.set_font_smoothing(mode);
        }
        uncached.paint.text_quads.set_limits(0, 0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert_instances_draw_bits_eq(&cached, &uncached, "scroll initial");

        let mut total_hits = 0u64;
        for step in 1..=20 {
            let before = cached.paint.quads_copied();
            for rt in [&mut cached, &mut uncached] {
                rt.wheel(100.0, 80.0, -0.22);
                rt.paint.keep.off_once = true;
                rt.frame(1.0 / 160.0);
            }
            assert_instances_draw_bits_eq(&cached, &uncached, &format!("{mode:?} scroll step={step}"));
            assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
            total_hits += cached.paint.quads_copied() - before;
        }
        assert!(
            total_hits >= 40,
            "{mode:?}: expected TextQuads hits across fractional vertical scroll glide, got {total_hits}"
        );

        // Re-enable PaintKeep and verify zero mismatches during continued fractional scroll.
        for _ in 0..8 {
            cached.wheel(100.0, 80.0, -0.22);
            cached.frame(1.0 / 160.0);
            assert_eq!(cached.paint_keep_mismatches(), 0, "{mode:?}: PaintKeep mismatch during glide");
        }
    }
}

/// Glided `TextQuads` entries strictly invalidate on atlas reset, scale change, smoothing change,
/// and subpixel order change; drop non-zero glide phases on idle `rest()`, stale `trim_unused()`,
/// and `remove()`; and handle carry transitions and negative-zero `y` guards cleanly.
#[test]
fn glided_text_quads_strictly_invalidates_and_trims_cleanly() {
    note_dual_source(true);

    // 1. Unit checks on `quantize_glide` and `TextQuads` glide-phase lifecycle.
    assert_eq!(quantize_glide([0.0, 0.0]), Some(GlideKey::REST));
    assert_eq!(quantize_glide([f32::NAN, 0.0]), None);
    assert_eq!(quantize_glide([0.0, f32::INFINITY]), None);
    assert_eq!(quantize_glide([0.0, -0.05]), Some(GlideKey::REST));
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let pos_half = quantize_glide([0.5, 0.0]).expect("+0.5 glide");
        let neg_half = quantize_glide([-0.5, 0.0]).expect("-0.5 glide");
        assert_eq!(pos_half.phase, neg_half.phase, "+2 and -2 share phase bucket 2");
        assert_eq!(pos_half.carry, [0, 0]);
        assert_eq!(neg_half.carry, [-1, 0]);
    }

    let sample = Instance {
        rect: [20.0, 30.0, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [4.0, 8.0, 0.0, 0.0],
        clip: [0.0, 0.0, 400.0, 400.0],
        fade: [0; 4],
    };
    let meta = QuadMeta {
        key: 77,
        origin: [20.0, 30.0],
        cull: [28.0, 42.0, 20.0, 30.0],
        bounds: [20.0, 30.0, 28.0, 42.0],
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.1, 0.1],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    };
    let clip = [0.0, 0.0, 400.0, 400.0];
    let lid = LayoutId::default();
    let mut tq = TextQuads::new();
    let g_pos2 = GlideKey { phase: 2, carry: [0, 0] };
    let g_neg2 = GlideKey { phase: 2, carry: [-1, 0] };

    tq.begin_frame();
    tq.insert_glided(NodeId(1), 0, GlideKey::REST, lid, meta, true, &[sample], &[(0, 8)]);
    tq.insert_glided(NodeId(1), 0, g_pos2, lid, meta, true, &[sample], &[(0, 8)]);
    assert_eq!(tq.len(), 2);
    assert_eq!(tq.glide_len(), 1);

    // Carry transition (+2 at origin 20 -> -2 at origin 21) yields exact net delta [0, 0].
    let hit = tq
        .get_glided(NodeId(1), 0, g_neg2, lid, 77, [21.0, 30.0], clip, 1.0, 1.0)
        .expect("same phase with carry shift hits");
    assert_eq!(hit.delta, [0.0, 0.0]);

    // Active trim keeps warm glide phase within ACTIVE_STALE_PIECE_FRAMES, then drops once stale.
    tq.trim_unused(|_| true, |_| true);
    assert_eq!(tq.glide_len(), 1, "active glide phase survives trim while fresh");
    for _ in 0..ACTIVE_STALE_PIECE_FRAMES {
        tq.begin_frame();
    }
    assert!(tq.get(NodeId(1), 0, lid, 77, [20.0, 30.0], clip, 1.0, 1.0).is_some());
    tq.trim_unused(|_| true, |_| true);
    assert_eq!(tq.glide_len(), 0, "stale superseded glide phase drops on trim_unused");
    assert_eq!(tq.len(), 1, "resting phase 0 stays warm");

    // Idle rest immediately drops non-zero glide phases while keeping resting phase 0 warm.
    tq.insert_glided(NodeId(1), 0, g_pos2, lid, meta, true, &[sample], &[(0, 8)]);
    assert_eq!(tq.glide_len(), 1);
    tq.rest(true, |_| true);
    assert_eq!(tq.glide_len(), 0, "idle rest drops all non-zero glide phases");
    assert_eq!(tq.len(), 1);

    // `remove(node, piece)` removes resting and all glide-phase entries together.
    tq.insert_glided(NodeId(1), 0, g_pos2, lid, meta, true, &[sample], &[(0, 8)]);
    assert_eq!(tq.len(), 2);
    tq.remove(NodeId(1), 0);
    assert_eq!(tq.len(), 0);
    assert_eq!(tq.glide_len(), 0);

    // 2. End-to-end invalidation during active glide (atlas reset, scale, smoothing, subpixel order).
    let mut cached = Runtime::new(0.0f32, sidebar_view, (320.0, 200.0), Env::new(true, 1.5));
    let mut uncached = Runtime::new(0.0f32, sidebar_view, (320.0, 200.0), Env::new(true, 1.5));
    for rt in [&mut cached, &mut uncached] {
        rt.set_system_reduced_motion(false);
        let _c = rt.text.set_respect_user_font_smoothing(false);
        attach_text(&mut rt.text.atlas);
        rt.set_font_smoothing(FontSmoothing::WindfoilRgb);
    }
    uncached.paint.text_quads.set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    for rt in [&mut cached, &mut uncached] {
        rt.update(|x, _| *x = 40.0);
    }
    for _ in 0..10 {
        for rt in [&mut cached, &mut uncached] {
            rt.paint.keep.off_once = true;
            rt.frame(1.0 / 120.0);
        }
    }
    assert!(cached.paint.text_quads.glide_len() > 0);

    let warm_slide = |cached: &mut Runtime<f32>, uncached: &mut Runtime<f32>, target: f32| {
        for rt in [&mut *cached, &mut *uncached] {
            rt.update(|x, _| *x = target);
        }
        for _ in 0..8 {
            for rt in [&mut *cached, &mut *uncached] {
                rt.paint.keep.off_once = true;
                rt.frame(1.0 / 120.0);
            }
        }
    };

    // 2a. Atlas reset invalidates cached glide entries cleanly.
    let hits_before = cached.paint.quads_copied();
    cached.text.release_masks();
    uncached.text.release_masks();
    for rt in [&mut cached, &mut uncached] {
        rt.paint.keep.off_once = true;
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(cached.paint.quads_copied(), hits_before, "atlas reset must invalidate TextQuads");
    assert_instances_draw_bits_eq(&cached, &uncached, "after atlas reset");

    // 2b. Subpixel order change (RGB -> BGR) invalidates warm glide entries cleanly.
    warm_slide(&mut cached, &mut uncached, 10.0);
    let hits_before = cached.paint.quads_copied();
    for rt in [&mut cached, &mut uncached] {
        assert!(rt.text.set_subpixel_order(SubpixelOrder::Bgr));
        rt.paint.keep.off_once = true;
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(cached.paint.quads_copied(), hits_before, "subpixel order change must invalidate TextQuads");
    assert_instances_draw_bits_eq(&cached, &uncached, "after RGB -> BGR");

    // 2c. Font smoothing change invalidates warm glide entries cleanly.
    warm_slide(&mut cached, &mut uncached, 60.0);
    let hits_before = cached.paint.quads_copied();
    for rt in [&mut cached, &mut uncached] {
        rt.set_font_smoothing(FontSmoothing::On);
        rt.paint.keep.off_once = true;
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(cached.paint.quads_copied(), hits_before, "smoothing change must invalidate TextQuads");
    assert_instances_draw_bits_eq(&cached, &uncached, "after smoothing change");
    warm_slide(&mut cached, &mut uncached, 20.0);

    // 2d. Scale change invalidates cleanly.
    let hits_before = cached.paint.quads_copied();
    for rt in [&mut cached, &mut uncached] {
        rt.set_viewport((320.0, 200.0), 2.0);
        rt.paint.keep.off_once = true;
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(cached.paint.quads_copied(), hits_before, "scale change must invalidate TextQuads");
    assert_instances_draw_bits_eq(&cached, &uncached, "after scale change");

    // 2e. Idle rest drops all non-zero glide phases.
    for _ in 0..80 {
        if !cached.frame(1.0 / 120.0) {
            break;
        }
    }
    cached.rest();
    assert_eq!(cached.paint.text_quads.glide_len(), 0, "Runtime::rest() drops glide-phase entries");
}

/// Regression test: nonnegative piece origin (`[0.0, 0.0]`), glyph pen Y `-0.25` (with zero top
/// bearing), and Y glides `0.0` vs `-0.05` share `GlideKey::REST` and must emit bit-for-bit
/// identical `+0.0` `Instance::rect[1]` bits across both fresh and cached `TextQuads` paths.
#[test]
fn signed_zero_negative_pen_y_with_nonnegative_origin_and_neg_glide_matches_fresh() {
    use crate::text::{RichLayoutOptions, SpanStyle, TextSystem};

    let origin = [0.0f32, 0.0];
    let clip = [-64.0, -64.0, 400.0, 400.0];
    let fade = [0u32; 4];

    let g_rest = quantize_glide([0.0, 0.0]).expect("0.0 glide");
    let g_neg = quantize_glide([0.0, -0.05]).expect("-0.05 glide");
    assert_eq!(g_rest, GlideKey::REST);
    assert_eq!(g_neg, GlideKey::REST);

    // 1. Cached path canonicalizes even a synthetic `-0.0` rect[1] to `+0.0` under `dy == 0.0`.
    let neg_zero_inst = Instance {
        rect: [0.0, -0.0, 8.0, 10.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [4.0, 8.0, 0.0, 0.0],
        clip,
        fade,
    };
    let meta = QuadMeta {
        key: 91,
        origin,
        cull: [8.0, 10.0, 0.0, 0.0],
        bounds: [0.0, 0.0, 8.0, 10.0],
        margin: 32.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.2, 0.2],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    };
    let lid = LayoutId::default();
    let mut tq = TextQuads::new();
    tq.begin_frame();
    tq.insert_glided(NodeId(9), 0, g_rest, lid, meta, true, &[neg_zero_inst], &[(0, 80)]);
    let hit = tq
        .get_glided(NodeId(9), 0, g_neg, lid, 91, origin, clip, 1.0, 1.0)
        .expect("0.0 and -0.05 share GlideKey::REST");
    let mut cached_out = Vec::new();
    let mut cycles = crate::runtime::paint::keep::cycle::CyclePaint::default();
    assert_eq!(hit.emit_into(&mut cached_out, &mut cycles, clip, fade), 1);
    assert_eq!(cached_out[0].rect[1].to_bits(), 0.0f32.to_bits());

    // 2. Real `TextSystem` layout with nonnegative origin `[0.0, 0.0]` and baseline shifted to
    //    `-0.25`: fresh `glide = [0.0, 0.0]` vs fresh `glide = [0.0, -0.05]` vs cached `TextQuads`
    //    must produce bit-for-bit identical `Instance`s with zero `-0.0` rect bits.
    let style = TextStyle::new(14.0, 400.0);
    let mut ts = TextSystem::default();
    let base = ts.layout_rich("_,.g", &[], style, 1.0, None);
    let b0 = base
        .get(0)
        .and_then(|line| {
            line.items().find_map(|item| match item {
                parley::PositionedLayoutItem::GlyphRun(run) => Some(run.baseline()),
                _ => None,
            })
        })
        .expect("shaped glyph run baseline");
    let shifted = ts.layout_rich_styled(
        "_,.g",
        &[],
        &[SpanStyle::new(0, 4).baseline_offset(b0 + 0.25)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );

    let mut quads_rest = Vec::new();
    ts.set_glide([0.0, 0.0]);
    ts.glyphs_in_lines_cached(&shifted, 0..shifted.len(), origin, 1.0, false, &mut quads_rest);
    let mut quads_neg = Vec::new();
    ts.set_glide([0.0, -0.05]);
    ts.glyphs_in_lines_cached(&shifted, 0..shifted.len(), origin, 1.0, false, &mut quads_neg);
    ts.set_glide([0.0, 0.0]);

    assert!(!quads_rest.is_empty());
    assert_eq!(quads_rest.len(), quads_neg.len());
    let to_inst = |q: &crate::text::GlyphQuad| {
        crate::runtime::paint::blend::glyph(q, [1.0; 4], clip, [0.0; 4])
    };
    let inst_rest: Vec<Instance> = quads_rest.iter().map(to_inst).collect();
    let inst_neg: Vec<Instance> = quads_neg.iter().map(to_inst).collect();

    tq.insert_glided(NodeId(10), 0, g_rest, lid, meta, true, &inst_rest, &[(0, 80)]);
    let hit = tq
        .get_glided(NodeId(10), 0, g_neg, lid, 91, origin, clip, 1.0, 1.0)
        .expect("nonnegative origin + -0.05 glide hits cached REST entry");
    cached_out.clear();
    assert_eq!(hit.emit_into(&mut cached_out, &mut cycles, clip, fade), inst_neg.len());
    for (idx, (cached_i, fresh_i)) in cached_out.iter().zip(&inst_neg).enumerate() {
        assert_eq!(
            cached_i.rect.map(f32::to_bits),
            fresh_i.rect.map(f32::to_bits),
            "glyph[{idx}]: cached vs fresh rect bits mismatch for pen_y=-0.25 + glide=-0.05"
        );
        assert_ne!(
            fresh_i.rect[1].to_bits(),
            (-0.0f32).to_bits(),
            "glyph[{idx}]: fresh rect[1] must never emit -0.0"
        );
    }
}
