//! Routing, rebatch, and headless GPU 0-LSB parity tests for the 14-vertex core-and-rim fast path
//! on pinned general `Kind::Rect` (`PINNED_SLOT_RECT`) and two-colour `Kind::Gradient`
//! (`PINNED_SLOT_GRADIENT`).

use bytemuck::Zeroable as _;

use super::draw::{LARGE_IMAGE_MIN_AREA, RunKind, RunPipeline, SpanRunPolicy, emit_span_draws};
use super::{Instance, KIND_GRADIENT, NO_CLIP, variant};
#[cfg(not(target_arch = "wasm32"))]
use super::{
    Blend, Gpu, KIND_RECT, Kind, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer,
    blend_state, dxbc, pack_clip_radii, pack_fade,
};

fn gradient_inst(w: f32, h: f32) -> Instance {
    Instance {
        rect: [0.0, 0.0, w, h],
        fill: [0.0, 0.0, 0.0, 0.0],
        uv: [0.05, 0.08, 0.12, 0.85],
        params: [0.0, KIND_GRADIENT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[test]
fn gradient_run_kind_classifies_routes_and_promotes_large_tiles() {
    let side = LARGE_IMAGE_MIN_AREA.sqrt().ceil() + 4.0;
    let small = gradient_inst(16.0, 16.0);
    let large = gradient_inst(side, side);
    assert_eq!(RunKind::of(&small), RunKind::Gradient);
    assert_eq!(RunKind::of(&large), RunKind::GradientLarge);

    let mut off = [false; variant::PINNED_SLOTS];
    off[variant::PINNED_SLOT_RECT] = true;
    for k in [RunKind::Gradient, RunKind::GradientLarge] {
        assert_eq!(k.pipeline(off, false), RunPipeline::General);
        assert_eq!(k.pipeline(off, true), RunPipeline::General);
    }

    let mut on = off;
    on[variant::PINNED_SLOT_GRADIENT] = true;
    for k in [RunKind::Gradient, RunKind::GradientLarge] {
        assert_eq!(k.pipeline(on, false), RunPipeline::PinnedGradient);
        assert_eq!(k.pipeline(on, true), RunPipeline::PinnedGradient);
    }

    // A busy span with many alternating small runs still promotes a large gradient scrim to
    // `PinnedGradient` under `VulkanWide` hybrid splitting.
    let mut kinds = vec![RunKind::GradientLarge];
    for i in 0..80 {
        kinds.push(if i % 2 == 0 { RunKind::Rect } else { RunKind::Other });
    }
    let mut draws = Vec::new();
    let split = emit_span_draws(
        &kinds,
        0..kinds.len() as u32,
        Some(on),
        false,
        false,
        SpanRunPolicy::VulkanWide,
        |r, s| draws.push((r, s)),
    );
    assert!(split, "expected hybrid split to promote large gradient");
    assert_eq!(draws.first(), Some(&(0..1, RunPipeline::PinnedGradient)));
}

#[cfg(not(target_arch = "wasm32"))]
fn count_magenta_in(px: &[u8], w: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
    let mut n = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let at = ((y * w + x) * 4) as usize;
            if px[at] == 255 && px[at + 1] == 0 && px[at + 2] == 255 {
                n += 1;
            }
        }
    }
    n
}

#[cfg(not(target_arch = "wasm32"))]
fn make_pipe(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    wgsl: &str,
    label: &str,
) -> rune_gpu::RenderPipeline {
    let sh = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some(label),
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    }));
    Renderer::pipeline_with(device, layout, &sh, format, "vs", label, blend_state(Blend::SourceOver))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_pinned_rect_and_gradient_core_rim_matches_full_and_uses_core() {
    let Some(gpu) = Gpu::test_headless() else { return };
    crate::gpu::register_wgsl_compiler();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (440u32, 320u32);
    let clear = [0.09, 0.12, 0.17, 1.0];
    let has_core_line = "has_core = (core.z - core.x) >= 4.0 && (core.w - core.y) >= 4.0;";
    let solid_mark_line = "if ((i.spatial_id & 0x100u) != 0u) {\n            return i.fill;\n        }";
    let grad_mark_line = "if (PINNED_KIND == 4.0 && (i.spatial_id & 0x200u) != 0u) {";

    let sp_fade_clip = [8.0, 8.0, 432.0, 312.0];
    let mut sp_fade = pack_fade([6.0, 8.0, 6.0, 8.0], sp_fade_clip, sp_fade_clip);
    sp_fade[3] = pack_clip_radii(sp_fade_clip, [-12.0; 4]);
    let nodes = [
        rune_paint::SpatialNode::IDENTITY,
        // Single-hop spatial node with offset, opacity, soft fade, and continuous rounded clip.
        rune_paint::SpatialNode {
            offset: [2.25, -3.5],
            opacity: 0.65,
            meta: 1,
            clip: sp_fade_clip,
            fade: sp_fade,
        },
        // Nested spatial node with `fade_parent = 1`: must disable core and stay bit-exact.
        rune_paint::SpatialNode {
            offset: [-1.5, 2.0],
            opacity: 0.8,
            meta: 1u32 << 8,
            clip: [12.0, 12.0, 428.0, 308.0],
            fade: [0; 4],
        },
    ];

    // 1. Pinned general `Kind::Rect` (`PINNED_SLOT_RECT`): continuous corners, hollow ring,
    //    per-side borders, soft-fade + continuous rounded clip, spatial nodes, slant, band, tiny.
    let rect_src = variant::pinned_classic_wgsl(Kind::Rect.as_u32())
        .expect("pinned classic rect")
        .replace("\r\n", "\n");
    assert_eq!(rect_src.matches(has_core_line).count(), 1);
    assert_eq!(rect_src.matches(solid_mark_line).count(), 1);
    let rect_no_core = rect_src.replacen(has_core_line, "has_core = false;", 1);
    let rect_marked = rect_src.replacen(
        solid_mark_line,
        "if ((i.spatial_id & 0x100u) != 0u) { return vec4<f32>(1.0, 0.0, 1.0, 1.0); }",
        1,
    );

    let rclip = [14.25, 114.5, 126.75, 186.25];
    let mut rfade = pack_fade([8.0, 10.0, -6.0, 8.0], rclip, rclip);
    rfade[3] = pack_clip_radii(rclip, [-14.0; 4]);

    let rect_scene = vec![
        // Continuous-corner translucent bordered card.
        Instance {
            rect: [10.0, 10.0, 120.0, 80.0],
            radii: [-20.0, -12.0, -24.0, -8.0],
            fill: [0.12, 0.35, 0.28, 0.55],
            border: [0.3, 0.25, 0.1, 0.45],
            params: [3.0, KIND_RECT, 0.0, 0.8],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Continuous-corner hollow border-only card (core must collapse to 0 fragments).
        Instance {
            rect: [150.0, 10.0, 120.0, 80.0],
            radii: [-18.0; 4],
            fill: [0.0; 4],
            border: [0.2, 0.6, 0.4, 0.9],
            params: [3.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Per-side border (top, right, bottom, left) with continuous corners.
        Instance {
            rect: [290.0, 10.0, 120.0, 80.0],
            radii: [-16.0; 4],
            fill: [0.22, 0.18, 0.42, 0.7],
            border: [0.5, 0.3, 0.1, 0.85],
            params: [8.0, KIND_RECT, 0.0, 1.0],
            uv: [4.0, 2.0, 6.0, 8.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Soft-fade + continuous-rounded-clipped translucent rect (`flat_fill` rounding path).
        Instance {
            rect: [10.3, 110.4, 120.0, 80.0],
            radii: [-14.0; 4],
            fill: [0.2, 0.15, 0.4, 0.47],
            params: [0.0, KIND_RECT, 2.0, 1.0],
            clip: rclip,
            fade: rfade,
            ..Instance::zeroed()
        },
        // Single-hop spatial-node continuous-corner rect with opacity + spatial fade.
        Instance {
            rect: [150.0, 110.0, 120.0, 80.0],
            radii: [-22.0; 4],
            fill: [0.15, 0.4, 0.2, 0.6],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1),
        // Nested spatial-node (`fade_parent != 0`) rect: core disabled.
        Instance {
            rect: [290.0, 110.0, 120.0, 80.0],
            radii: [-12.0; 4],
            fill: [0.3, 0.2, 0.1, 0.75],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(2),
        // Slanted rect: core disabled.
        Instance {
            rect: [10.0, 210.0, 120.0, 80.0],
            radii: [10.0; 4],
            fill: [0.25, 0.35, 0.15, 0.8],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.25, 0.0, 0.0, -1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Banded border-ring window (`uv.z < 0`): core disabled.
        Instance {
            rect: [150.0, 210.0, 120.0, 80.0],
            radii: [-14.0; 4],
            fill: [0.0; 4],
            border: [0.4, 0.5, 0.2, 0.9],
            params: [4.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0, 0.0, -120.0, 24.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Tiny continuous-corner rect: no core.
        Instance {
            rect: [290.0, 210.0, 6.0, 6.0],
            radii: [-2.0; 4],
            fill: [0.3, 0.5, 0.2, 0.7],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
    ];

    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let target = Offscreen::with_format(device, w, h, OFFSCREEN_FORMAT);
    let mut ren = Renderer::try_create(device, OFFSCREEN_FORMAT, false).expect("renderer");
    ren.pinned_building.cancel_and_join();
    let rp_core = make_pipe(device, &ren.layout, OFFSCREEN_FORMAT, &rect_src, "pinned rect core");
    let rp_full = make_pipe(device, &ren.layout, OFFSCREEN_FORMAT, &rect_no_core, "pinned rect no core");
    let rp_mark = make_pipe(device, &ren.layout, OFFSCREEN_FORMAT, &rect_marked, "pinned rect marked");

    let mut draw_slot = |ren: &mut Renderer,
                         tgt: &Offscreen,
                         scene: &[Instance],
                         slot: usize,
                         pipe: Option<&rune_gpu::RenderPipeline>| {
        let slots = match pipe {
            Some(p) => {
                let mut v: Vec<Option<rune_gpu::RenderPipeline>> =
                    (0..variant::PINNED_SLOTS).map(|_| None).collect();
                v[slot] = Some(p.clone());
                v
            }
            // Use `Some(Vec::new())` rather than `None` so `prepare` does not spawn the background
            // pinned-pipeline worker and overwrite `ren.pinned` on the next draw.
            None => Vec::new(),
        };
        ren.pinned_building.cancel_and_join();
        ren.pinned = Some(slots.clone());
        ren.set_spatial_nodes(&nodes);
        ren.prepare(device, queue, &mut text.atlas, scene, (w, h));
        ren.pinned = Some(slots);
        let mut enc = device.create_command_encoder(&Default::default());
        ren.draw(&mut enc, &tgt.view, clear);
        tgt.copy(&mut enc);
        ren.submit(queue, enc);
        tgt.read(device)
    };

    let r_core = draw_slot(&mut ren, &target, &rect_scene, variant::PINNED_SLOT_RECT, Some(&rp_core));
    let r_full = draw_slot(&mut ren, &target, &rect_scene, variant::PINNED_SLOT_RECT, Some(&rp_full));
    let r_uber = draw_slot(&mut ren, &target, &rect_scene, variant::PINNED_SLOT_RECT, None);
    let r_mark = draw_slot(&mut ren, &target, &rect_scene, variant::PINNED_SLOT_RECT, Some(&rp_mark));
    assert_eq!(r_core, r_full, "pinned rect core+rim must match disabled-core quad bit-for-bit");
    assert_eq!(r_core, r_uber, "pinned rect core+rim must match general uber shader bit-for-bit");
    let c_card = count_magenta_in(&r_mark, w, 10, 10, 130, 90);
    let c_sides = count_magenta_in(&r_mark, w, 290, 10, 410, 90);
    let c_fade = count_magenta_in(&r_mark, w, 10, 110, 130, 190);
    let c_sp = count_magenta_in(&r_mark, w, 150, 105, 275, 190);
    assert!(c_card > 4_500, "continuous-corner card must use core, got {c_card}");
    assert_eq!(count_magenta_in(&r_mark, w, 150, 10, 270, 90), 0, "hollow rect must collapse core");
    assert!(c_sides > 4_500, "per-side border card must use core, got {c_sides}");
    assert!(c_fade > 3_500, "soft-faded rounded-clipped rect must use core, got {c_fade}");
    assert!(c_sp > 5_000, "spatial-node rect must use core, got {c_sp}");
    assert_eq!(count_magenta_in(&r_mark, w, 285, 108, 415, 195), 0, "nested spatial-node rect must skip core");
    assert_eq!(count_magenta_in(&r_mark, w, 10, 210, 130, 290), 0, "slanted rect must skip core");
    assert_eq!(count_magenta_in(&r_mark, w, 150, 210, 270, 290), 0, "banded rect must skip core");

    // 2. Pinned two-colour `Kind::Gradient` (`PINNED_SLOT_GRADIENT`): sRGB & linear blend, dither
    //    on & off, continuous corners, soft-fade clip, spatial node, gradient border (solid and
    //    hollow), all-zero gradient collapse, and tiny gradient.
    let grad_src = variant::pinned_classic_wgsl(Kind::Gradient.as_u32())
        .expect("pinned classic gradient")
        .replace("\r\n", "\n");
    assert_eq!(grad_src.matches(has_core_line).count(), 1);
    assert_eq!(grad_src.matches(solid_mark_line).count(), 1);
    assert_eq!(grad_src.matches(grad_mark_line).count(), 1);
    let grad_no_core = grad_src.replacen(has_core_line, "has_core = false;", 1);
    let grad_marked = grad_src
        .replacen(
            solid_mark_line,
            "if ((i.spatial_id & 0x100u) != 0u) { return vec4<f32>(1.0, 0.0, 1.0, 1.0); }",
            1,
        )
        .replacen(
            grad_mark_line,
            "if (PINNED_KIND == 4.0 && (i.spatial_id & 0x200u) != 0u) { return vec4<f32>(1.0, 0.0, 1.0, 1.0); }\n        if (false) {",
            1,
        );

    let gclip = [154.5, 14.25, 265.25, 86.75];
    let mut gfade = pack_fade([6.0, 10.0, 6.0, 10.0], gclip, gclip);
    gfade[3] = pack_clip_radii(gclip, [-12.0; 4]);

    let grad_scene = vec![
        // Large translucent two-colour scrim with continuous corners.
        Instance {
            rect: [10.0, 10.0, 120.0, 80.0],
            radii: [-18.0; 4],
            fill: [0.0, 0.0, 0.0, 0.0],
            uv: [0.08, 0.14, 0.22, 0.82],
            params: [0.0, KIND_GRADIENT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Soft-fade + rounded-clipped opaque-ish gradient.
        Instance {
            rect: [150.25, 10.5, 120.0, 80.0],
            radii: [12.0; 4],
            fill: [0.18, 0.22, 0.30, 1.0],
            uv: [0.24, 0.32, 0.44, 1.0],
            params: [0.0, KIND_GRADIENT, 1.5, 1.0],
            clip: gclip,
            fade: gfade,
            ..Instance::zeroed()
        },
        // Spatial-node-scrolled gradient with opacity 0.65.
        Instance {
            rect: [290.0, 10.0, 120.0, 80.0],
            radii: [-14.0; 4],
            fill: [0.10, 0.30, 0.25, 0.4],
            uv: [0.35, 0.12, 0.28, 0.9],
            params: [0.0, KIND_GRADIENT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1),
        // Gradient-bordered box with solid fill (takes `0x100u` solid core).
        Instance {
            rect: [10.0, 110.0, 120.0, 80.0],
            radii: [-16.0; 4],
            fill: [0.14, 0.20, 0.28, 0.65],
            border: [0.5, 0.1, 0.2, 0.9],
            uv: [0.1, 0.4, 0.6, 0.9],
            params: [4.0, KIND_GRADIENT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Hollow gradient-bordered box (must collapse core to 0 fragments).
        Instance {
            rect: [150.0, 110.0, 120.0, 80.0],
            radii: [-16.0; 4],
            fill: [0.0; 4],
            border: [0.5, 0.1, 0.2, 0.9],
            uv: [0.1, 0.4, 0.6, 0.9],
            params: [4.0, KIND_GRADIENT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // All-zero gradient (must collapse core to 0 fragments).
        Instance {
            rect: [290.0, 110.0, 120.0, 80.0],
            radii: [8.0; 4],
            fill: [0.0; 4],
            uv: [0.0; 4],
            params: [0.0, KIND_GRADIENT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Tiny gradient: no core.
        Instance {
            rect: [10.0, 210.0, 6.0, 6.0],
            radii: [2.0; 4],
            fill: [0.1, 0.2, 0.3, 0.5],
            uv: [0.4, 0.3, 0.2, 0.9],
            params: [0.0, KIND_GRADIENT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
    ];

    for (format, srgb_blend) in [(OFFSCREEN_FORMAT, true), (OFFSCREEN_FORMAT_LINEAR, false)] {
        let mut gren = Renderer::try_create(device, format, false).expect("gradient renderer");
        gren.set_srgb_blend(srgb_blend);
        gren.pinned_building.cancel_and_join();
        let gp_core = make_pipe(device, &gren.layout, format, &grad_src, "pinned grad core");
        let gp_full = make_pipe(device, &gren.layout, format, &grad_no_core, "pinned grad no core");
        let gp_mark = make_pipe(device, &gren.layout, format, &grad_marked, "pinned grad marked");
        let tgt = Offscreen::with_format(device, w, h, format);

        for dither in [true, false] {
            gren.set_dither(dither);
            let g_core = draw_slot(&mut gren, &tgt, &grad_scene, variant::PINNED_SLOT_GRADIENT, Some(&gp_core));
            let g_full = draw_slot(&mut gren, &tgt, &grad_scene, variant::PINNED_SLOT_GRADIENT, Some(&gp_full));
            let g_uber = draw_slot(&mut gren, &tgt, &grad_scene, variant::PINNED_SLOT_GRADIENT, None);
            assert_eq!(g_core, g_full, "{format:?} dither={dither}: gradient core+rim must match disabled-core quad bit-for-bit");
            assert_eq!(g_core, g_uber, "{format:?} dither={dither}: gradient core+rim must match general uber shader bit-for-bit");
        }
        let g_mark = draw_slot(&mut gren, &tgt, &grad_scene, variant::PINNED_SLOT_GRADIENT, Some(&gp_mark));
        assert!(count_magenta_in(&g_mark, w, 10, 10, 130, 90) > 5_000, "{format:?}: scrim gradient must use core");
        assert!(count_magenta_in(&g_mark, w, 150, 10, 270, 90) > 3_500, "{format:?}: faded gradient must use core");
        assert!(count_magenta_in(&g_mark, w, 290, 5, 415, 90) > 5_000, "{format:?}: spatial gradient must use core");
        assert!(count_magenta_in(&g_mark, w, 10, 110, 130, 190) > 4_500, "{format:?}: gradient-bordered filled box must use solid core");
        assert_eq!(count_magenta_in(&g_mark, w, 150, 110, 270, 190), 0, "{format:?}: hollow gradient border must collapse core");
        assert_eq!(count_magenta_in(&g_mark, w, 290, 110, 410, 190), 0, "{format:?}: zero gradient must collapse core");
    }
    drop(draw_slot);

    // 3. Rebatch check: resizing a `Kind::Gradient` across `LARGE_IMAGE_MIN_AREA` updates `kinds`.
    let side = LARGE_IMAGE_MIN_AREA.sqrt().ceil() + 4.0;
    ren.prepare(device, queue, &mut text.atlas, &[gradient_inst(16.0, 16.0)], (w, h));
    assert_eq!(ren.kinds, vec![RunKind::Gradient]);
    ren.prepare(device, queue, &mut text.atlas, &[gradient_inst(side, side)], (w, h));
    assert_eq!(ren.kinds, vec![RunKind::GradientLarge]);
}
