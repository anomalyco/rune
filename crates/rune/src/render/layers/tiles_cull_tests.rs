//! Per-tile instance bounds and dirty-tile culling tests, CPU and GPU seam parity.

use super::*;

fn test_rect(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance { rect, radii: [0.0; 4], fill, border: [0.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip, fade: [0; 4] }
}

fn test_shadow(rect: [f32; 4], sigma: f32, fill: [f32; 4]) -> Instance {
    Instance { rect, radii: [4.0; 4], fill, border: [0.0; 4], params: [0.0, KIND_SHADOW, sigma, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4] }
}

fn test_rotated_glyph(rect: [f32; 4], angle: f32, fill: [f32; 4]) -> Instance {
    Instance { rect, radii: [0.0; 4], fill, border: [0.0; 4], params: [angle, KIND_GLYPH, 0.0, 1.0], uv: [0.0, 0.0, 16.0, 16.0], clip: NO_CLIP, fade: [0; 4] }
}

#[test]
fn instance_tile_bounds_covers_shadows_rotated_glyphs_clips_and_unknowns() {
    let r = test_rect([10.0, 20.0, 40.0, 30.0], [1.0; 4], NO_CLIP);
    assert_eq!(instance_tile_bounds(&r), TileBounds::Box([8.0, 18.0, 52.0, 52.0]));
    let sh = test_shadow([490.0, 490.0, 15.0, 15.0], 10.0, [0.0, 0.0, 0.0, 0.6]);
    assert_eq!(instance_tile_bounds(&sh), TileBounds::Box([458.0, 458.0, 537.0, 537.0]));
    let rg = test_rotated_glyph([500.0, 100.0, 12.0, 40.0], std::f32::consts::FRAC_PI_2, [1.0; 4]);
    let TileBounds::Box(b) = instance_tile_bounds(&rg) else { panic!("expected finite box") };
    assert!(b[0] <= 485.1 && b[2] >= 526.9, "rotated glyph must cross x=512 seam: {b:?}");
    let clipped = test_rect([0.0, 0.0, 1024.0, 1024.0], [1.0; 4], [600.0, 600.0, 700.0, 700.0]);
    assert_eq!(instance_tile_bounds(&clipped), TileBounds::Box([599.0, 599.0, 701.0, 701.0]));
    let empty_clip = test_rect([0.0, 0.0, 100.0, 100.0], [1.0; 4], [200.0, 0.0, 100.0, 100.0]);
    assert_eq!(instance_tile_bounds(&empty_clip), TileBounds::Empty);
    assert_eq!(instance_tile_bounds(&Instance { params: [0.0, 99.0, 0.0, 1.0], ..r }), TileBounds::Unbounded);
    assert_eq!(instance_tile_bounds(&test_rect([f32::NAN, 0.0, 10.0, 10.0], [1.0; 4], NO_CLIP)), TileBounds::Unbounded);
    let runs = [2..5, 10..15, 30..31];
    assert!(!has_visible_in_range(&runs, &(0..2)) && has_visible_in_range(&runs, &(4..6)));
    assert!(!has_visible_in_range(&runs, &(5..10)) && has_visible_in_range(&runs, &(12..13)));
    assert!(!has_visible_in_range(&runs, &(31..50)) && !has_visible_in_range(&runs, &(10..10)));
}

#[test]
fn dirty_tile_runs_cull_disjoint_instances_preserve_seams_and_skip_markers() {
    let grid = TileGrid::compute([0.0, 0.0, 1024.0, 6000.0], [0.0, 0.0, 1024.0, 1024.0], 512).unwrap();
    let coords = [(0, 0), (1, 0), (0, 1), (1, 1)];
    let mut unknown = test_rect([10.0, 10.0, 10.0, 10.0], [1.0; 4], NO_CLIP);
    unknown.params[1] = 99.0;
    let instances = vec![
        Instance::begin_layer([0.0, 0.0, 1024.0, 6000.0], NO_CLIP, LayerSpec::default()),
        test_rect([16.0, 16.0, 64.0, 64.0], [1.0; 4], NO_CLIP),          // 1: tile (0,0)
        test_rect([120.0, 40.0, 64.0, 64.0], [1.0; 4], NO_CLIP),         // 2: tile (0,0) -> coalesced 1..3
        test_rect([600.0, 40.0, 64.0, 64.0], [1.0; 4], NO_CLIP),         // 3: tile (1,0)
        test_rect([600.0, 600.0, 64.0, 64.0], [1.0; 4], NO_CLIP),        // 4: tile (1,1)
        test_rect([40.0, 1200.0, 64.0, 64.0], [1.0; 4], NO_CLIP),        // 5: offscreen row 2
        test_shadow([490.0, 490.0, 15.0, 15.0], 10.0, [0.0, 0.0, 0.0, 0.7]), // 6: bleeds into all 4 tiles
        test_rotated_glyph([500.0, 100.0, 12.0, 40.0], std::f32::consts::FRAC_PI_2, [1.0; 4]), // 7: (0,0)+(1,0)
        Instance::begin_layer([0.0, 520.0, 400.0, 200.0], [0.0, 520.0, 400.0, 720.0], LayerSpec::default()), // 8
        test_rect([40.0, 560.0, 80.0, 80.0], [1.0; 4], NO_CLIP),         // 9: inline child in (0,1)
        Instance::end_layer(),                                           // 10
        Instance::begin_layer([0.0, 0.0, 200.0, 200.0], NO_CLIP, LayerSpec { opacity: 0.0, ..Default::default() }), // 11
        test_rect([20.0, 20.0, 50.0, 50.0], [1.0; 4], NO_CLIP),          // 12: hidden child -> skipped
        Instance::end_layer(),                                           // 13
        unknown,                                                         // 14: unbounded -> all 4 tiles
        Instance::end_layer(),                                           // 15
    ];
    let plan = vec![
        Layer { edges: [0.0, 0.0, 1024.0, 6000.0], vis: [0.0, 0.0, 1024.0, 1024.0], ..dummy_layer(0, 15, None) },
        Layer { clip: [0.0, 520.0, 400.0, 720.0], ..dummy_layer(8, 10, Some(0)) },
        Layer { opacity: 0.0, planned: Planned::Hidden, ..dummy_layer(11, 13, Some(0)) },
    ];
    let runs = compute_dirty_tile_runs(&instances, &plan, 0, &grid, &coords);
    assert_eq!(runs[0], vec![1..3, 6..8, 14..15], "tile (0,0)");
    assert_eq!(runs[1], vec![3..4, 6..8, 14..15], "tile (1,0)");
    assert_eq!(runs[2], vec![6..7, 9..10, 14..15], "tile (0,1)");
    assert_eq!(runs[3], vec![4..5, 6..7, 14..15], "tile (1,1)");
}

#[test]
fn gpu_tiled_el_cache_culls_disjoint_instances_with_bit_exact_seam_parity() {
    // 1020x6000 expands to 1022x6002 with 1 px `GROW_RECT_PAD`, yielding 2x2 = 4 visible 512x512 tiles.
    const W: u32 = 1020;
    const H: u32 = 1020;
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        let mut sheet = crate::el()
            .size(1020.0, 6000.0)
            .cache()
            .fill(crate::Color { r: 0.12, g: 0.16, b: 0.24, a: 1.0 });
        for q in 0..4u32 {
            let (ox, oy) = ((q & 1) as f32 * 512.0, (q >> 1) as f32 * 512.0);
            for i in 0..40u32 {
                let (x, y) = (ox + 20.0 + (i % 8) as f32 * 52.0, oy + 20.0 + (i / 8) as f32 * 76.0);
                sheet = sheet.child(crate::el().absolute(x, y).size(36.0, 36.0).fill(crate::Color {
                    r: 0.2 + 0.18 * q as f32, g: 0.25 + 0.015 * i as f32, b: 0.85 - 0.15 * q as f32, a: 1.0,
                }));
            }
        }
        for i in 0..160u32 {
            sheet = sheet.child(
                crate::el()
                    .absolute(24.0 + (i % 10) as f32 * 90.0, 1200.0 + (i / 10) as f32 * 260.0)
                    .size(48.0, 48.0)
                    .fill(crate::Color { r: 0.9, g: 0.5, b: 0.1, a: 1.0 }),
            );
        }
        // Shadow in tile (0,0) bleeding across x=511/512 and y=511/512, bordered rect, and clipped sublayer.
        sheet = sheet
            .child(
                crate::el().absolute(484.0, 484.0).size(22.0, 22.0).radius(6.0)
                    .shadow(4.0, 14.0, crate::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.85 })
                    .fill(crate::Color { r: 0.95, g: 0.35, b: 0.15, a: 1.0 }),
            )
            .child(
                crate::el().absolute(492.0, 220.0).size(44.0, 64.0).radius(10.0)
                    .border(4.0, crate::Color { r: 0.95, g: 0.9, b: 0.2, a: 1.0 })
                    .fill(crate::Color { r: 0.15, g: 0.65, b: 0.85, a: 0.9 }),
            )
            .child(
                crate::el().absolute(460.0, 720.0).size(120.0, 80.0).clip_soft(0.0).child(
                    crate::el().absolute(-20.0, -10.0).size(160.0, 100.0)
                        .fill(crate::Color { r: 0.2, g: 0.85, b: 0.45, a: 0.8 }),
                ),
            );
        crate::el().size(W as f32, H as f32).fill(crate::Color { r: 0.05, g: 0.06, b: 0.08, a: 1.0 }).child(sheet)
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out_c = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_u = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let (mut culled, mut unculled) = (Renderer::new(&gpu.device, fmt), Renderer::new(&gpu.device, fmt));
    unculled.layers_fx_mut().tiled.disable_spatial_cull = true;
    let mut rt_c = crate::Runtime::new((), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    let mut rt_u = crate::Runtime::new((), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt_c.set_srgb_blend(true);
    rt_u.set_srgb_blend(true);
    rt_c.frame(0.0);
    rt_u.frame(0.0);

    culled.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_c, &mut rt_c);
    unculled.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_u, &mut rt_u);
    assert_eq!((culled.layer_stats().extra_passes, unculled.layer_stats().extra_passes), (4, 4));
    let (dc, du) = (
        culled.layers_fx().tiled.drawn_instances.load(Ordering::Relaxed),
        unculled.layers_fx().tiled.drawn_instances.load(Ordering::Relaxed),
    );
    assert!(dc * 4 < du, "spatial tile culling must slash submitted instances: culled={dc} unculled={du}");
    assert_eq!(out_c.read(&gpu.device), out_u.read(&gpu.device), "culled tiled render must be bit-identical");
}

#[test]
fn gpu_tiled_cull_matches_unculled_for_rotated_glyphs_shadows_and_inline_scissors() {
    const W: u32 = 1024;
    const H: u32 = 512;
    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out_c = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_u = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let (mut culled, mut unculled) = (Renderer::new(&gpu.device, fmt), Renderer::new(&gpu.device, fmt));
    unculled.layers_fx_mut().tiled.disable_spatial_cull = true;

    let mut atlas_c = crate::text::Atlas::new();
    atlas_c.data.resize((crate::text::ATLAS_SIZE * crate::text::ATLAS_SIZE) as usize, 0);
    for y in 0..16usize {
        for x in 0..16usize {
            atlas_c.data[y * crate::text::ATLAS_SIZE as usize + x] = ((x * 15 + y * 9) & 0xff) as u8;
        }
    }
    atlas_c.dirty = Some((0, 16));
    let mut atlas_u = crate::text::Atlas::new();
    atlas_u.data = atlas_c.data.clone();
    atlas_u.dirty = Some((0, 16));

    // Oversized 1024x6000 cached layer -> 2 visible 512x512 tiles with seam at x=511/512.
    let mut open = Instance::begin_layer([0.0, 0.0, 1024.0, 6000.0], NO_CLIP, LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(77);
    open.uv = pack_u64_f32(1);
    let mut instances = vec![
        open,
        test_rect([2.0, 2.0, 1020.0, 5996.0], [0.1, 0.14, 0.2, 1.0], NO_CLIP),
        test_shadow([485.0, 120.0, 20.0, 40.0], 12.0, [0.0, 0.0, 0.0, 0.85]),
        test_rotated_glyph([500.0, 240.0, 12.0, 48.0], std::f32::consts::FRAC_PI_2, [0.95, 0.85, 0.2, 1.0]),
        Instance::begin_layer([460.0, 320.0, 104.0, 80.0], [460.0, 320.0, 564.0, 400.0], LayerSpec::default()),
        test_rect([420.0, 300.0, 180.0, 120.0], [0.2, 0.8, 0.5, 1.0], NO_CLIP),
        Instance::end_layer(),
        Instance::begin_layer([40.0, 40.0, 100.0, 100.0], NO_CLIP, LayerSpec { opacity: 0.0, ..Default::default() }),
        test_rect([40.0, 40.0, 100.0, 100.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP),
        Instance::end_layer(),
    ];
    for i in 0..80u32 {
        instances.push(test_rect([20.0, 900.0 + i as f32 * 50.0, 40.0, 30.0], [0.8, 0.2, 0.2, 1.0], NO_CLIP));
    }
    instances.push(Instance::end_layer());

    let clear = [0.0, 0.0, 0.0, 1.0];
    culled.prepare(&gpu.device, &gpu.queue, &mut atlas_c, &instances, (W, H));
    let mut enc_c = gpu.device.create_command_encoder(&Default::default());
    culled.draw(&mut enc_c, &out_c.view, clear);
    out_c.copy(&mut enc_c);
    let _ = culled.submit(&gpu.queue, enc_c);

    unculled.prepare(&gpu.device, &gpu.queue, &mut atlas_u, &instances, (W, H));
    let mut enc_u = gpu.device.create_command_encoder(&Default::default());
    unculled.draw(&mut enc_u, &out_u.view, clear);
    out_u.copy(&mut enc_u);
    let _ = unculled.submit(&gpu.queue, enc_u);

    assert_eq!(culled.layer_stats().extra_passes, 2);
    let (dc, du) = (
        culled.layers_fx().tiled.drawn_instances.load(Ordering::Relaxed),
        unculled.layers_fx().tiled.drawn_instances.load(Ordering::Relaxed),
    );
    assert!(dc < 20 && du > 150, "offscreen instances must be culled: culled={dc} unculled={du}");
    assert_eq!(out_c.read(&gpu.device), out_u.read(&gpu.device), "seam render must be bit-identical");
}
