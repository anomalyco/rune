//! Live GPU 0-LSB pixel-parity and pipeline-bind reduction tests for bounded-lookahead disjoint
//! `Rect`/`Glyph` draw-run hoisting (`draw::runs::hoist`).

#![cfg(all(not(target_arch = "wasm32"), feature = "icons"))]

use bytemuck::Zeroable as _;

use super::GlyphPackStats;
use crate::render::{
    Gpu, Instance, KIND_GLYPH, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer,
};

const HOIST_GLYPH_ICON: crate::Icon = crate::Icon {
    name: "hoist_test_glyph",
    view: 16.0,
    body: r#"<path d="M2 14 L8 2 L14 14 Z" fill="currentColor"/>"#,
};

fn rect_opaque(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn rect_rounded(x: f32, y: f32, w: f32, h: f32, r: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [r; 4],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn gray_glyph(x: f32, y: f32, w: f32, h: f32, uv_x: f32, uv_y: f32, page: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_GLYPH, page, 1.0],
        uv: [uv_x, uv_y, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn seeded_text() -> (crate::text::TextSystem, [f32; 2], f32) {
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    text.begin_frame();
    let q = text.icon_quad(&HOIST_GLYPH_ICON, 16, [0.0, 0.0]).expect("page 0 glyph");
    let uv = q.atlas_uv();
    let page = q.atlas_page() as f32;
    (text, uv, page)
}

fn has_hoistable_rect_and_glyph_pipelines(renderer: &Renderer) -> bool {
    use crate::render::variant::{
        PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST,
        PINNED_SLOT_RECT_OPAQUE,
    };
    let has_compact_glyph = renderer.compact_glyphs.active().is_some();
    let has_pinned_rect = renderer.pinned.as_deref().is_some_and(|p| {
        p.get(PINNED_SLOT_RECT_FAST).and_then(Option::as_ref).is_some()
            || p.get(PINNED_SLOT_RECT_OPAQUE).and_then(Option::as_ref).is_some()
            || p.get(PINNED_SLOT_RECT).and_then(Option::as_ref).is_some()
    });
    let has_pinned_glyph = renderer.pinned.as_deref().is_some_and(|p| {
        p.get(PINNED_SLOT_GLYPH_ATLAS).and_then(Option::as_ref).is_some()
            || p.get(PINNED_SLOT_GLYPH).and_then(Option::as_ref).is_some()
    });
    has_compact_glyph || (has_pinned_rect && has_pinned_glyph)
}

fn render_with_hoist_stats(
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    atlas: &mut crate::text::Atlas,
    instances: &[Instance],
    hoist: bool,
    use_ui_prepare: bool,
) -> (Vec<u8>, GlyphPackStats, u16) {
    let size = (target.width, target.height);
    renderer.set_hoist_disjoint_runs(hoist);
    renderer.set_glyph_pack_telemetry(true);
    renderer.reset_glyph_pack_stats();
    if use_ui_prepare {
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
    } else {
        renderer.prepare(&gpu.device, &gpu.queue, atlas, instances, size);
    }
    renderer.wait_pinned();
    if renderer.compact_glyphs.is_building() {
        renderer.wait_compact_glyphs();
    }
    // Re-prepare once pinned + compact pipelines are ready so both paths measure steady-state binds.
    renderer.reset_glyph_pack_stats();
    renderer.reset_frame_draw_stats();
    if use_ui_prepare {
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
    } else {
        renderer.prepare(&gpu.device, &gpu.queue, atlas, instances, size);
    }
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.05, 0.06, 0.08, 1.0]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let stats = renderer.glyph_pack_stats();
    let draws = renderer.take_frame_draw_stats().draw_calls;
    let pixels = target.read(&gpu.device);
    (pixels, stats, draws)
}

fn render_with_hoist(
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    atlas: &mut crate::text::Atlas,
    instances: &[Instance],
    hoist: bool,
    use_ui_prepare: bool,
) -> (Vec<u8>, u64) {
    let (pixels, stats, _) =
        render_with_hoist_stats(gpu, renderer, target, atlas, instances, hoist, use_ui_prepare);
    (pixels, stats.pipeline_binds)
}

#[test]
fn disjoint_alternating_rect_and_glyph_runs_cut_pipeline_binds_with_zero_lsb_parity() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 384, 160);

    // Verify both active UI (`Baseline::Shadow`) and non-UI (`Baseline::Hashes` + `RunBound`) paths.
    for use_ui_prepare in [true, false] {
        let (mut text, [u0, v0], page) = seeded_text();
        // 6 disjoint rows, each with a rounded fast rect on the left and a disjoint 8-glyph compact
        // run on the right -> 12 alternating runs.
        let mut instances = Vec::new();
        for row in 0..6 {
            let y = 8.0 + (row as f32) * 24.0;
            let tint = [0.2 + (row as f32) * 0.1, 0.35, 0.75 - (row as f32) * 0.08, 1.0];
            instances.push(rect_rounded(8.0, y, 48.0, 18.0, 4.0, tint));
            for g in 0..8 {
                instances.push(gray_glyph(
                    80.0 + (g as f32) * 18.0,
                    y + 1.0,
                    16.0,
                    16.0,
                    u0,
                    v0,
                    page,
                    [0.95, 0.92, 0.88, 1.0],
                ));
            }
        }

        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let _ = render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, false, use_ui_prepare);
        let (unhoisted_px, unhoisted_binds) =
            render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, false, use_ui_prepare);
        let (hoisted_px, hoisted_binds) =
            render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, true, use_ui_prepare);

        assert_eq!(
            hoisted_px, unhoisted_px,
            "use_ui_prepare={use_ui_prepare}: disjoint Rect/Glyph hoisting must produce 0-LSB bit-identical GPU output"
        );
        if has_hoistable_rect_and_glyph_pipelines(&renderer) {
            assert!(
                hoisted_binds < unhoisted_binds,
                "use_ui_prepare={use_ui_prepare}: expected disjoint hoisting to reduce pipeline binds (unhoisted={unhoisted_binds}, hoisted={hoisted_binds})"
            );
        } else {
            assert!(
                hoisted_binds <= unhoisted_binds,
                "use_ui_prepare={use_ui_prepare}: hoisting must never increase pipeline binds (unhoisted={unhoisted_binds}, hoisted={hoisted_binds})"
            );
        }
    }
}

#[test]
fn side_by_side_badge_chips_cut_pipeline_binds_and_keep_text_on_top_zero_lsb() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 384, 160);
    let (mut text, [u0, v0], page) = seeded_text();

    // 4 disjoint rows: each row paints a badge rect FIRST, then 8 glyphs DIRECTLY ON TOP of that badge.
    // Within each row the glyph overlaps its own badge; across rows badges & labels are strictly disjoint.
    let mut instances = Vec::new();
    for row in 0..4 {
        let y = 10.0 + (row as f32) * 36.0;
        instances.push(rect_rounded(12.0, y, 180.0, 24.0, 6.0, [0.15, 0.3, 0.65, 1.0]));
        for g in 0..8 {
            instances.push(gray_glyph(
                24.0 + (g as f32) * 18.0,
                y + 4.0,
                16.0,
                16.0,
                u0,
                v0,
                page,
                [1.0, 0.96, 0.85, 1.0],
            ));
        }
    }

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, false, true);
    let (unhoisted_px, unhoisted_binds) =
        render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, false, true);
    let (hoisted_px, hoisted_binds) =
        render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, true, true);

    assert_eq!(
        hoisted_px, unhoisted_px,
        "disjoint chip rows must keep every glyph painted on top of its own badge with 0-LSB parity"
    );
    if has_hoistable_rect_and_glyph_pipelines(&renderer) {
        assert!(
            hoisted_binds < unhoisted_binds,
            "disjoint chip rows should hoist badges together (unhoisted={unhoisted_binds}, hoisted={hoisted_binds})"
        );
    } else {
        assert!(
            hoisted_binds <= unhoisted_binds,
            "hoisting must never increase pipeline binds (unhoisted={unhoisted_binds}, hoisted={hoisted_binds})"
        );
    }
}

#[test]
fn overlapping_rect_glyph_rect_never_reorders_and_preserves_painter_order_zero_lsb() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 256, 96);
    let (mut text, [u0, v0], page) = seeded_text();

    // 1. Blue badge rect underneath.
    // 2. White 8-glyph label drawn ON TOP of the badge rect.
    // 3. Translucent red highlight rect + opaque green cover rect drawn ON TOP of the glyphs.
    // Reordering rect 3 ahead of the glyphs would visibly corrupt the blended pixels.
    let mut instances = Vec::new();
    instances.push(rect_opaque(16.0, 16.0, 180.0, 48.0, [0.1, 0.25, 0.85, 1.0]));
    for g in 0..8 {
        instances.push(gray_glyph(
            24.0 + (g as f32) * 18.0,
            30.0,
            16.0,
            16.0,
            u0,
            v0,
            page,
            [1.0, 1.0, 1.0, 1.0],
        ));
    }
    instances.push(rect_rounded(20.0, 26.0, 160.0, 22.0, 4.0, [0.9, 0.1, 0.1, 0.5]));
    instances.push(rect_opaque(96.0, 20.0, 80.0, 36.0, [0.15, 0.75, 0.2, 1.0]));

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, false, true);
    let (unhoisted_px, unhoisted_binds) =
        render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, false, true);
    let (hoisted_px, hoisted_binds) =
        render_with_hoist(&gpu, &mut renderer, &target, &mut text.atlas, &instances, true, true);

    assert_eq!(
        hoisted_px, unhoisted_px,
        "overlapping Rect/Glyph/Rect stack must NEVER reorder and must match painter order bit-for-bit"
    );
    assert_eq!(
        hoisted_binds, unhoisted_binds,
        "overlapping Rect/Glyph/Rect stack must not reorder (unhoisted={unhoisted_binds}, hoisted={hoisted_binds})"
    );
}

#[test]
fn unpinned_web_and_macos_uber_rect_plus_compact_glyph_cards_cut_binds_and_draws_zero_lsb() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 512, 336);
    let build_cards = |u0: f32, v0: f32, page: f32, glyph_dx: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(16 * 25);
        for card in 0..16u32 {
            let cx = 8.0 + (card % 2) as f32 * 252.0;
            let cy = 8.0 + (card / 2) as f32 * 40.0;
            let tint = [
                0.14 + (card % 4) as f32 * 0.08,
                0.24 + (card / 4) as f32 * 0.07,
                0.58 - (card % 4) as f32 * 0.06,
                1.0,
            ];
            out.push(rect_rounded(cx, cy, 240.0, 34.0, 6.0, tint));
            for g in 0..24u32 {
                let gx = cx + 8.0 + (g % 12) as f32 * 18.0 + glyph_dx;
                let gy = cy + 2.0 + (g / 12) as f32 * 16.0;
                out.push(gray_glyph(gx, gy, 14.0, 14.0, u0, v0, page, [0.95, 0.94, 0.90, 1.0]));
            }
        }
        out
    };

    // Exercise both active UI (`Baseline::Shadow`) and non-UI (`Baseline::Hashes` + `RunBound`).
    for use_ui_prepare in [true, false] {
        let (mut text, [u0, v0], page) = seeded_text();
        let cards = build_cards(u0, v0, page, 0.0);

        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.pinned = Some(Vec::new());
        let _ = render_with_hoist_stats(&gpu, &mut renderer, &target, &mut text.atlas, &cards, false, use_ui_prepare);
        let (unhoisted_px, unhoisted_stats, unhoisted_draws) =
            render_with_hoist_stats(&gpu, &mut renderer, &target, &mut text.atlas, &cards, false, use_ui_prepare);
        let (hoisted_px, hoisted_stats, hoisted_draws) =
            render_with_hoist_stats(&gpu, &mut renderer, &target, &mut text.atlas, &cards, true, use_ui_prepare);

        assert!(
            renderer.compact_glyphs.is_active(),
            "use_ui_prepare={use_ui_prepare}: compact glyphs must be active on steady-state frame"
        );
        assert!(has_hoistable_rect_and_glyph_pipelines(&renderer));
        assert_eq!(
            hoisted_px, unhoisted_px,
            "use_ui_prepare={use_ui_prepare}: unpinned uber Rect + compact Glyph hoisting must preserve 0-LSB parity"
        );
        assert_eq!(
            unhoisted_stats.pipeline_binds, 32,
            "use_ui_prepare={use_ui_prepare}: 16 alternating unpinned cards should bind 32 times unhoisted"
        );
        assert!(
            hoisted_stats.pipeline_binds <= 6,
            "use_ui_prepare={use_ui_prepare}: expected <= 6 pipeline binds hoisted, got {}",
            hoisted_stats.pipeline_binds
        );
        assert!(
            hoisted_stats.vertex_buffer_binds < unhoisted_stats.vertex_buffer_binds,
            "use_ui_prepare={use_ui_prepare}: hoisting must cut vertex-buffer binds ({} vs {})",
            hoisted_stats.vertex_buffer_binds,
            unhoisted_stats.vertex_buffer_binds
        );
        assert!(
            hoisted_draws < unhoisted_draws,
            "use_ui_prepare={use_ui_prepare}: coalescing contiguous hoisted compact runs must cut GPU draws ({hoisted_draws} vs {unhoisted_draws})"
        );
        assert_eq!(hoisted_stats.compact_drawn_runs, 16);
        assert_eq!(hoisted_stats.compact_drawn_glyphs, 16 * 24);

        if use_ui_prepare {
            let size = (target.width, target.height);
            let step_ui = |renderer: &mut Renderer,
                           atlas: &mut crate::text::Atlas,
                           frame: &[Instance],
                           hoist: bool|
             -> (Vec<u8>, GlyphPackStats, u16) {
                renderer.set_hoist_disjoint_runs(hoist);
                renderer.reset_glyph_pack_stats();
                renderer.reset_frame_draw_stats();
                renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, frame, size);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut enc, &target.view, [0.05, 0.06, 0.08, 1.0]);
                target.copy(&mut enc);
                renderer.submit(&gpu.queue, enc);
                let stats = renderer.glyph_pack_stats();
                let draws = renderer.take_frame_draw_stats().draw_calls;
                (target.read(&gpu.device), stats, draws)
            };

            // Multi-card scroll: hoisting must match unhoisted wide uploads (zero degenerate wide-hole inflation).
            let scrolled = build_cards(u0, v0, page, 3.0);
            let (scroll_hoisted_px, scroll_hoisted_stats, scroll_hoisted_draws) =
                step_ui(&mut renderer, &mut text.atlas, &scrolled, true);
            let _ = step_ui(&mut renderer, &mut text.atlas, &cards, false);
            let (scroll_unhoisted_px, scroll_unhoisted_stats, scroll_unhoisted_draws) =
                step_ui(&mut renderer, &mut text.atlas, &scrolled, false);

            assert_eq!(
                scroll_hoisted_px, scroll_unhoisted_px,
                "multi-card compact scroll frame must preserve 0-LSB parity"
            );
            assert_eq!(
                scroll_hoisted_stats.actual_upload_bytes,
                scroll_unhoisted_stats.actual_upload_bytes,
                "hoisting must not inflate wide-buffer uploads on multi-card scroll"
            );
            assert_eq!(scroll_hoisted_stats.compact_upload_glyphs, 16 * 24);
            assert!(scroll_hoisted_stats.pipeline_binds <= 6);
            assert!(scroll_hoisted_draws < scroll_unhoisted_draws);

            // Isolated single-card compact-only scroll: zero interleaved dirty rects -> 0 B wide upload.
            let mut single_card_scrolled = scrolled.clone();
            for inst in &mut single_card_scrolled[1..25] {
                inst.rect[0] += 2.0;
            }
            let (single_hoisted_px, single_stats, single_draws) =
                step_ui(&mut renderer, &mut text.atlas, &single_card_scrolled, true);
            assert_eq!(
                single_stats.actual_upload_spans, 0,
                "isolated single-card compact scroll must stage 0 wide spans"
            );
            assert_eq!(
                single_stats.actual_upload_bytes, 0,
                "isolated single-card compact scroll must write 0 B wide bytes"
            );
            assert!(single_stats.compact_upload_glyphs >= 24);
            assert!(single_stats.pipeline_binds <= 6);
            assert!(single_draws < scroll_unhoisted_draws);

            let (single_unhoisted_px, _, _) =
                step_ui(&mut renderer, &mut text.atlas, &single_card_scrolled, false);
            assert_eq!(
                single_hoisted_px, single_unhoisted_px,
                "isolated single-card compact scroll must preserve 0-LSB parity"
            );
        }
    }
}
