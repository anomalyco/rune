//! GPU and `rune-cpu-boot` parity tests for Endgame #1 PR 2 (`SpatialNode` tagging,
//! shader evaluation, fast-path downgrades, dirty-slot staging, and CPU rasterization).

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;
use rune_paint::{
    Instance, KIND_DASHED, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_RADIAL,
    KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LayerSpec, MAX_SPATIAL_NODES,
    NO_CLIP, SPATIAL_FLAG_HAS_FADE, SPATIAL_FLAG_HAS_OPACITY, SPATIAL_FLAG_HAS_ROUND_CLIP,
    SPATIAL_PARAMS_TAG, SpatialNode, pack_clip_radii, pack_fade, pack_kind_spatial, pack_u64_f32,
    shader_consts, unpack_spatial_id,
};

use super::draw::compact_glyph::CompactGlyphPlan;
use super::{Blend, Gpu, Offscreen, Renderer, blend_state, cpu_boot, dxbc, variant};
use crate::Icon;
use crate::pixels::{ImageAtlas, Pixels};
use crate::text::TextSystem;

const TEST_ICON: Icon = Icon {
    name: "spatial_test_tri",
    view: 16.0,
    body: r#"<path d="M2 14 L8 2 L14 14 Z" fill="currentColor"/>"#,
};

const CLEAR: [f32; 4] = [0.06, 0.08, 0.12, 1.0];

fn rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn gray_glyph(x: f32, y: f32, u: f32, v: f32, page: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 16.0, 16.0],
        fill,
        params: [0.0, KIND_GLYPH, page, 1.0],
        uv: [u, v, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn max_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

fn diff_count(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

fn seed_assets() -> (TextSystem, [f32; 2], f32, ImageAtlas, crate::pixels::Placed) {
    let mut text = TextSystem::new(&[], ("Inter", "Inter"));
    text.begin_frame();
    let q = text
        .icon_quad(&TEST_ICON, 16, [0.0, 0.0])
        .expect("seed icon glyph");
    let uv = q.atlas_uv();
    let page = q.atlas_page() as f32;

    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u8 {
        for x in 0..16u8 {
            rgba.extend_from_slice(&[
                x.wrapping_mul(16),
                y.wrapping_mul(16),
                (x ^ y).wrapping_mul(15),
                255,
            ]);
        }
    }
    let px = Pixels::from_rgba(16, 16, rgba);
    let mut images = ImageAtlas::default();
    let placed = images.place(&px, [16.0, 16.0]).expect("place test image");
    (text, uv, page, images, placed)
}

fn build_fast_pinned_slots(
    device: &rune_gpu::Device,
    renderer: &Renderer,
    format: rune_gpu::TextureFormat,
) -> Vec<Option<rune_gpu::RenderPipeline>> {
    crate::gpu::register_wgsl_compiler();
    let compile = |wgsl: &str, label: &str, blend: Option<rune_gpu::BlendState>| {
        let shader = dxbc::Shaders::one(device.create_shader_module(
            rune_gpu::ShaderModuleDescriptor {
                label: Some(label),
                source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
            },
        ));
        Renderer::pipeline_with_blend(
            device,
            &renderer.layout,
            &shader,
            format,
            renderer.vertex_entry,
            label,
            blend,
        )
    };
    let over = Some(blend_state(Blend::SourceOver));
    let mut slots: Vec<Option<rune_gpu::RenderPipeline>> =
        (0..variant::PINNED_SLOTS).map(|_| None).collect();
    slots[variant::PINNED_SLOT_RECT] = Some(compile(
        &variant::pinned_classic_wgsl(Kind::Rect.as_u32()).expect("pinned rect"),
        "spatial test pinned rect",
        over,
    ));
    slots[variant::PINNED_SLOT_RECT_OPAQUE] = Some(compile(
        variant::rect_opaque_wgsl(),
        "spatial test rect opaque",
        None,
    ));
    slots[variant::PINNED_SLOT_RECT_FAST] = Some(compile(
        variant::rect_fast_wgsl(),
        "spatial test rect fast",
        over,
    ));
    slots[variant::PINNED_SLOT_IMAGE] = Some(compile(
        &variant::pinned_classic_wgsl(Kind::Image.as_u32()).expect("pinned image"),
        "spatial test pinned image",
        over,
    ));
    slots[variant::PINNED_SLOT_IMAGE_FAST] = Some(compile(
        variant::image_fast_wgsl(),
        "spatial test image fast",
        over,
    ));
    slots
}

fn render_cpu(
    instances: &[Instance],
    nodes: &[SpatialNode],
    text: &TextSystem,
    images: &ImageAtlas,
    size: (u32, u32),
) -> Vec<u8> {
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let scene =
        cpu_boot::Scene::new(instances, &text.atlas, images, size, CLEAR).spatial_nodes(nodes);
    cpu_boot::paint(
        &scene,
        &mut cpu_boot::Target::new(&mut buf, size.0, size.1),
        1,
    )
    .expect("cpu paint");
    buf
}

fn draw_once(gpu: &Gpu, renderer: &mut Renderer, target: &Offscreen) -> Vec<u8> {
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, CLEAR);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

fn make_all_kinds(
    uv: [f32; 2],
    page: f32,
    placed: crate::pixels::Placed,
    sid: u16,
) -> Vec<Instance> {
    let mut out = vec![
        // Opaque flat large rect (`rect_opaque`).
        rect(4.0, 4.0, 68.0, 68.0, [0.18, 0.36, 0.72, 1.0]).with_spatial_id(sid),
        // Circular-rounded rect with border (`rect_fast`).
        Instance {
            radii: [10.0; 4],
            border: [0.9, 0.8, 0.2, 1.0],
            params: [2.0, KIND_RECT, 0.0, 1.0],
            ..rect(80.0, 4.0, 68.0, 68.0, [0.22, 0.54, 0.34, 1.0])
        }
        .with_spatial_id(sid),
        // Shadow.
        Instance {
            rect: [160.0, 12.0, 44.0, 44.0],
            radii: [6.0; 4],
            fill: [0.0, 0.0, 0.0, 0.5],
            params: [0.0, KIND_SHADOW, 4.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
        // Inset shadow.
        Instance {
            rect: [220.0, 8.0, 48.0, 48.0],
            radii: [6.0; 4],
            fill: [0.1, 0.1, 0.2, 0.6],
            params: [0.0, KIND_INSET, 3.0, 1.0],
            uv: [2.0, 2.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
        // Gradient.
        Instance {
            rect: [4.0, 84.0, 56.0, 40.0],
            radii: [4.0; 4],
            fill: [0.8, 0.2, 0.2, 1.0],
            params: [0.0, KIND_GRADIENT, 0.0, 1.0],
            uv: [0.2, 0.2, 0.8, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
        // Segment.
        Instance {
            rect: [68.0, 84.0, 48.0, 40.0],
            radii: [72.0, 88.0, 112.0, 120.0],
            fill: [0.9, 0.5, 0.1, 1.0],
            params: [2.5, KIND_SEGMENT, 1.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
        // Triangle.
        Instance {
            rect: [124.0, 84.0, 48.0, 40.0],
            radii: [128.0, 120.0, 148.0, 88.0],
            fill: [0.3, 0.8, 0.7, 1.0],
            params: [7.0, KIND_TRIANGLE, 0.0, 1.0],
            uv: [168.0, 120.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
        // Image (`image_fast`, scaled so neither baseline nor spatial promotes to nearest).
        Instance {
            rect: [180.0, 84.0, 68.0, 68.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [
                placed.page as f32,
                KIND_IMAGE,
                shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32,
                0.0,
            ],
            uv: placed.rect.map(|v| v as f32),
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
        // Dashed border.
        Instance {
            rect: [4.0, 136.0, 56.0, 36.0],
            radii: [4.0; 4],
            fill: [0.7, 0.3, 0.9, 1.0],
            border: [0.3, 0.7, 0.9, 1.0],
            params: [2.0, KIND_DASHED, 0.5, 1.0],
            uv: [6.0, 4.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
        // Radial gradient.
        Instance {
            rect: [68.0, 136.0, 52.0, 44.0],
            radii: [8.0; 4],
            fill: [0.95, 0.85, 0.2, 1.0],
            border: [0.2, 0.1, 0.5, 1.0],
            params: [0.0, KIND_RADIAL, 0.5, 1.0],
            uv: [26.0, 22.0, 24.0, 20.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(sid),
    ];
    // Contiguous run of 10 gray glyphs (triggers 24 B `CompactGlyph` packing).
    for i in 0..10u32 {
        out.push(
            gray_glyph(
                4.0 + i as f32 * 18.0,
                190.0,
                uv[0],
                uv[1],
                page,
                [0.92, 0.95, 0.98, 1.0],
            )
            .with_spatial_id(sid),
        );
    }
    // Isolated layer containing a spatially shifted child rect (bounds cover both positions).
    out.push(Instance::begin_layer(
        [256.0, 132.0, 80.0, 80.0],
        NO_CLIP,
        LayerSpec {
            opacity: 0.75,
            ..LayerSpec::default()
        },
    ));
    out.push(rect(260.0, 136.0, 36.0, 36.0, [0.85, 0.30, 0.45, 1.0]).with_spatial_id(sid));
    out.push(Instance::end_layer());
    out
}

#[test]
fn spatial_id_tagging_unknown_kind_and_compact_plan_invariants() {
    for k in 0..Kind::COUNT as u8 {
        let kind = Kind::from_u8(k).expect("kind");
        assert_eq!(
            pack_kind_spatial(kind, 0).to_bits(),
            kind.as_f32().to_bits()
        );
        let tagged = pack_kind_spatial(kind, 255);
        assert_eq!(Kind::from_f32(tagged), Some(kind));
        assert_eq!(unpack_spatial_id(tagged), 255);
    }
    assert_eq!(Kind::from_f32(99.0), None);
    assert_eq!(Kind::from_f32(f32::NAN), None);
    assert_eq!(Kind::from_f32(f32::from_bits(SPATIAL_PARAMS_TAG)), None);
    assert_eq!(unpack_spatial_id(99.0), 0);
    assert_eq!(
        unpack_spatial_id(pack_kind_spatial(Kind::Rect, u16::MAX)),
        u16::MAX
    );

    let mut glyphs: Vec<Instance> = (0..10u32)
        .map(|i| gray_glyph(i as f32 * 16.0, 0.0, 0.0, 0.0, 0.0, [1.0; 4]).with_spatial_id(5))
        .collect();
    let mut plan = CompactGlyphPlan::default();
    plan.pack_with_lcd(&glyphs, false);
    assert_eq!(plan.runs.len(), 1);
    assert!(plan.glyphs.iter().all(|g| g.style_index == (5u32 << 8)));

    // Style-only clip edit preserves packed `spatial_id` via `try_reclip_runs`.
    for g in &mut glyphs {
        g.clip = [0.0, 0.0, 120.0, 20.0];
    }
    let _ = plan.pack_from_with_lcd(&glyphs, 0, false);
    assert!(plan.glyphs.iter().all(|g| g.style_index == (5u32 << 8)));

    // Changing `spatial_id` repacks cleanly to the new id.
    glyphs[3] = glyphs[3].with_spatial_id(9);
    let _ = plan.pack_from_with_lcd(&glyphs, 3, false);
    assert_eq!(plan.glyphs[3].style_index, 9u32 << 8);
    assert_eq!(plan.glyphs[2].style_index, 5u32 << 8);
}

#[test]
fn spatial_node_parity_all_kinds_fast_paths_clips_and_clamping() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    rune_render_fx::layers::register_layer_effects();
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let size = (352u32, 240u32);
    let (mut text, uv, page, mut images, placed) = seed_assets();

    let offset = [17.0_f32, 13.0_f32];
    let sp_clip = [20.0, 16.0, 340.0, 224.0];
    let bogus_zero = SpatialNode {
        offset: [500.0, 500.0],
        opacity: 0.0,
        ..SpatialNode::IDENTITY
    };
    let nodes = [
        bogus_zero,
        SpatialNode {
            offset,
            opacity: 1.0,
            meta: 0,
            clip: sp_clip,
            fade: [0; 4],
        },
    ];

    let spatial_insts = make_all_kinds(uv, page, placed, 1);
    let mut base_insts = make_all_kinds(uv, page, placed, 0);
    for inst in &mut base_insts {
        if !matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
            inst.translate(offset[0], offset[1]);
            inst.clip = sp_clip;
        }
    }

    // 1. CPU-boot: integer offset matches pre-translated baseline 0 bytes.
    let cpu_base = render_cpu(&base_insts, &[SpatialNode::IDENTITY], &text, &images, size);
    let cpu_spatial = render_cpu(&spatial_insts, &nodes, &text, &images, size);
    assert_eq!(
        diff_count(&cpu_spatial, &cpu_base),
        0,
        "cpu integer spatial must match baseline 0 bytes"
    );

    // 2. GPU uber (wide): integer offset matches pre-translated baseline 0 bytes.
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let make_renderer = |compact: bool| {
        let mut r = Renderer::try_create(&gpu.device, format, false).expect("renderer");
        r.set_srgb_blend(true);
        r.set_compact_glyphs_enabled(compact);
        r.set_glyph_pack_telemetry(compact);
        r.uploads.retain_cpu_for_handover = true;
        r.pinned_building.cancel_and_join();
        r
    };

    let mut r_base = make_renderer(false);
    r_base.pinned = Some(Vec::new());
    r_base.prepare_ui(&gpu.device, &gpu.queue, &mut text.atlas, &base_insts, size);
    r_base.upload_images(&gpu.device, &gpu.queue, &mut images);
    let gpu_base = draw_once(&gpu, &mut r_base, &target);

    let (mut text_uber, _, _, mut images_uber, _) = seed_assets();
    let mut r_uber = make_renderer(false);
    r_uber.pinned = Some(Vec::new());
    r_uber.set_spatial_nodes(&nodes);
    r_uber.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut text_uber.atlas,
        &spatial_insts,
        size,
    );
    r_uber.upload_images(&gpu.device, &gpu.queue, &mut images_uber);
    let gpu_uber = draw_once(&gpu, &mut r_uber, &target);
    assert_eq!(
        diff_count(&gpu_uber, &gpu_base),
        0,
        "gpu uber integer spatial must match baseline 0 bytes"
    );

    // 3. GPU specialized fast paths (`rect_opaque`, `rect_fast`, `image_fast`, `CompactGlyph`).
    let (mut text_fast, _, _, mut images_fast, _) = seed_assets();
    let mut r_fast = make_renderer(true);
    r_fast.pinned = Some(build_fast_pinned_slots(&gpu.device, &r_fast, format));
    r_fast.set_spatial_nodes(&nodes);
    r_fast.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut text_fast.atlas,
        &spatial_insts,
        size,
    );
    r_fast.upload_images(&gpu.device, &gpu.queue, &mut images_fast);
    let mut gpu_fast = draw_once(&gpu, &mut r_fast, &target);
    if !r_fast.compact_glyphs.is_active() {
        let _ = r_fast.take_glyph_pack_stats();
        if !r_fast.compact_glyphs.is_building() {
            r_fast.prepare_ui(
                &gpu.device,
                &gpu.queue,
                &mut text_fast.atlas,
                &spatial_insts,
                size,
            );
            gpu_fast = draw_once(&gpu, &mut r_fast, &target);
            let _ = r_fast.take_glyph_pack_stats();
        }
        if r_fast.compact_glyphs.is_building() {
            r_fast.wait_compact_glyphs();
            r_fast.prepare_ui(
                &gpu.device,
                &gpu.queue,
                &mut text_fast.atlas,
                &spatial_insts,
                size,
            );
            gpu_fast = draw_once(&gpu, &mut r_fast, &target);
        }
    }
    let stats = r_fast.take_glyph_pack_stats();
    assert!(
        stats.compact_drawn_runs >= 1,
        "expected compact glyph run for spatial-tagged glyphs"
    );
    // Scaled bilinear `image_fast` can differ from `shader.wgsl` by 1 LSB on hardware sampling.
    assert!(
        max_diff(&gpu_fast, &gpu_uber) <= 1,
        "gpu fast paths must match uber within 1 LSB (max_diff={}, diff_bytes={})",
        max_diff(&gpu_fast, &gpu_uber),
        diff_count(&gpu_fast, &gpu_uber)
    );

    // 4. `clip_fade`, uniform & mixed continuous `clip_radius`, nested `fade_parent`, `opacity`,
    //    `sid == 0` identity, `unknown_kind = 99.0`, and out-of-range `sid` clamping.
    let fx_size = (256u32, 160u32);
    let fx_target = Offscreen::with_format(&gpu.device, fx_size.0, fx_size.1, format);
    let c_fade = [20.0, 20.0, 84.0, 72.0];
    let f_fade = pack_fade([10.0, 10.0, 10.0, 10.0], [0.0; 4], c_fade);
    let c_round = [100.0, 20.0, 164.0, 72.0];
    let mut f_round = [0u32; 4];
    f_round[3] = pack_clip_radii(c_round, [12.0; 4]);
    let c_cont = [180.0, 20.0, 244.0, 72.0];
    let mut f_cont = [0u32; 4];
    f_cont[3] = pack_clip_radii(c_cont, [-6.0, -12.0, -4.0, -8.0]);
    let c_parent = [16.0, 90.0, 110.0, 148.0];
    let f_parent = pack_fade([0.0, 12.0, 0.0, 12.0], [0.0; 4], c_parent);
    let c_child = [32.0, 96.0, 96.0, 142.0];
    let f_child = pack_fade([12.0, 0.0, 12.0, 0.0], [0.0; 4], c_child);

    let fx_nodes = [
        bogus_zero,
        SpatialNode {
            offset: [10.0, 10.0],
            opacity: 1.0,
            meta: SPATIAL_FLAG_HAS_FADE,
            clip: c_fade,
            fade: f_fade,
        },
        SpatialNode {
            offset: [10.0, 10.0],
            opacity: 1.0,
            meta: SPATIAL_FLAG_HAS_ROUND_CLIP,
            clip: c_round,
            fade: f_round,
        },
        SpatialNode {
            offset: [10.0, 10.0],
            opacity: 1.0,
            meta: SPATIAL_FLAG_HAS_ROUND_CLIP,
            clip: c_cont,
            fade: f_cont,
        },
        SpatialNode {
            offset: [0.0, 0.0],
            opacity: 1.0,
            meta: SPATIAL_FLAG_HAS_FADE,
            clip: c_parent,
            fade: f_parent,
        },
        SpatialNode {
            offset: [8.0, 6.0],
            opacity: 0.5,
            meta: SPATIAL_FLAG_HAS_FADE | SPATIAL_FLAG_HAS_OPACITY | (4 << 8),
            clip: c_child,
            fade: f_child,
        },
        SpatialNode {
            offset: [0.0, 0.0],
            opacity: 0.0,
            meta: SPATIAL_FLAG_HAS_OPACITY,
            clip: NO_CLIP,
            fade: [0; 4],
        },
    ];
    let mut bad_kind = rect(140.0, 100.0, 20.0, 20.0, [1.0, 0.0, 1.0, 1.0]);
    bad_kind.params[1] = 99.0;
    let mut fx_insts = vec![
        rect(10.0, 10.0, 68.0, 56.0, [0.85, 0.25, 0.20, 1.0]).with_spatial_id(1),
        rect(90.0, 10.0, 68.0, 56.0, [0.20, 0.75, 0.35, 1.0]).with_spatial_id(2),
        rect(170.0, 10.0, 68.0, 56.0, [0.20, 0.45, 0.90, 1.0]).with_spatial_id(3),
        rect(16.0, 84.0, 90.0, 68.0, [0.90, 0.75, 0.20, 1.0]).with_spatial_id(5),
        // Hidden (`opacity == 0.0`) must draw nothing.
        rect(120.0, 90.0, 120.0, 60.0, [1.0, 0.0, 0.0, 1.0]).with_spatial_id(6),
        // `sid == 0`, out-of-slice (`sid == 50`), and out-of-table (`256`, `u16::MAX`) all resolve to identity.
        rect(130.0, 100.0, 16.0, 16.0, [0.4, 0.2, 0.2, 0.5]).with_spatial_id(0),
        rect(152.0, 100.0, 16.0, 16.0, [0.4, 0.2, 0.2, 0.5]).with_spatial_id(50),
        rect(174.0, 100.0, 16.0, 16.0, [0.4, 0.2, 0.2, 0.5])
            .with_spatial_id(MAX_SPATIAL_NODES as u16),
        rect(196.0, 100.0, 16.0, 16.0, [0.4, 0.2, 0.2, 0.5]).with_spatial_id(u16::MAX),
    ];
    // Faded + opacity compact glyph run (must downgrade from unfaded to `glyph_compact.wgsl`).
    for i in 0..8u32 {
        fx_insts.push(
            gray_glyph(
                18.0 + i as f32 * 8.0,
                108.0,
                uv[0],
                uv[1],
                page,
                [0.95, 0.95, 0.95, 1.0],
            )
            .with_spatial_id(5),
        );
    }
    let mut fx_gpu_insts = fx_insts.clone();
    fx_gpu_insts.push(bad_kind);

    let bad_scene = cpu_boot::Scene::new(
        std::slice::from_ref(&bad_kind),
        &text.atlas,
        &images,
        (32, 32),
        CLEAR,
    );
    assert_eq!(bad_scene.needs_gpu(), Some(cpu_boot::NeedsGpu::UnknownKind));
    let cpu_fx = render_cpu(&fx_insts, &fx_nodes, &text, &images, fx_size);

    let (mut text_fx_uber, _, _, _, _) = seed_assets();
    let mut r_fx_uber = make_renderer(false);
    r_fx_uber.pinned = Some(Vec::new());
    r_fx_uber.set_spatial_nodes(&fx_nodes);
    r_fx_uber.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut text_fx_uber.atlas,
        &fx_gpu_insts,
        fx_size,
    );
    let gpu_fx_uber = draw_once(&gpu, &mut r_fx_uber, &fx_target);
    assert_eq!(r_fx_uber.uploads.spatial_write_bytes, 6 * 48);

    let (mut text_fx_fast, _, _, _, _) = seed_assets();
    let mut r_fx_fast = make_renderer(true);
    r_fx_fast.pinned = Some(build_fast_pinned_slots(&gpu.device, &r_fx_fast, format));
    r_fx_fast.set_spatial_nodes(&fx_nodes);
    r_fx_fast.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut text_fx_fast.atlas,
        &fx_gpu_insts,
        fx_size,
    );
    let mut gpu_fx_fast = draw_once(&gpu, &mut r_fx_fast, &fx_target);
    if !r_fx_fast.compact_glyphs.is_active() {
        if !r_fx_fast.compact_glyphs.is_building() {
            r_fx_fast.prepare_ui(
                &gpu.device,
                &gpu.queue,
                &mut text_fx_fast.atlas,
                &fx_gpu_insts,
                fx_size,
            );
            gpu_fx_fast = draw_once(&gpu, &mut r_fx_fast, &fx_target);
        }
        if r_fx_fast.compact_glyphs.is_building() {
            r_fx_fast.wait_compact_glyphs();
            r_fx_fast.prepare_ui(
                &gpu.device,
                &gpu.queue,
                &mut text_fx_fast.atlas,
                &fx_gpu_insts,
                fx_size,
            );
            gpu_fx_fast = draw_once(&gpu, &mut r_fx_fast, &fx_target);
        }
    }

    assert_eq!(
        diff_count(&gpu_fx_fast, &gpu_fx_uber),
        0,
        "downgraded fast paths must match uber 0 bytes"
    );
    assert!(
        max_diff(&gpu_fx_uber, &cpu_fx) <= 1,
        "gpu vs cpu spatial effects max_diff={}",
        max_diff(&gpu_fx_uber, &cpu_fx)
    );
    // Verify the 4 identity/clamped rects at x = 130, 152, 174, 196 have identical center pixels.
    let px_at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * fx_size.0 + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    let want_id = px_at(&gpu_fx_uber, 138, 108);
    assert_ne!(
        want_id,
        px_at(&gpu_fx_uber, 240, 150),
        "identity rect must be visible"
    );
    for x in [160u32, 182, 204] {
        assert_eq!(
            px_at(&gpu_fx_uber, x, 108),
            want_id,
            "out-of-range sid at x={x} must match identity"
        );
    }

    // 5. Dirty-slot staging (`0 B` unchanged, `48 B` single-slot) + draw-without-prepare update.
    let bytes_before = r_fx_uber.uploads.spatial_write_bytes;
    r_fx_uber.set_spatial_nodes(&fx_nodes);
    assert_eq!(
        r_fx_uber.uploads.spatial_write_bytes, bytes_before,
        "unchanged table must stage 0 B"
    );
    let mut moved_nodes = fx_nodes;
    moved_nodes[1].offset = [14.0, 10.0];
    r_fx_uber.set_spatial_nodes(&moved_nodes);
    assert_eq!(
        r_fx_uber.uploads.spatial_write_bytes - bytes_before,
        48,
        "single-slot change must stage 48 B"
    );
    let gpu_fx_moved = draw_once(&gpu, &mut r_fx_uber, &fx_target);
    assert_ne!(
        gpu_fx_moved, gpu_fx_uber,
        "draw without prepare must pick up updated 48 B spatial slot"
    );

    // 6. `1/64 px` fractional offset parity (`<= 1 LSB`) on GPU and CPU-boot + retained `CpuPainter`.
    let frac_off = [11.0 + 19.0 / 64.0, 7.0 + 41.0 / 64.0];
    let frac_nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: frac_off,
            ..SpatialNode::IDENTITY
        },
    ];
    let frac_sp = vec![
        Instance {
            radii: [6.0; 4],
            ..rect(12.0, 12.0, 48.0, 36.0, [0.4, 0.2, 0.2, 0.5])
        }
        .with_spatial_id(1),
        gray_glyph(80.0, 20.0, uv[0], uv[1], page, [0.9, 0.9, 0.9, 1.0]).with_spatial_id(1),
    ];
    let mut frac_base = vec![
        Instance {
            radii: [6.0; 4],
            ..rect(12.0, 12.0, 48.0, 36.0, [0.4, 0.2, 0.2, 0.5])
        },
        gray_glyph(80.0, 20.0, uv[0], uv[1], page, [0.9, 0.9, 0.9, 1.0]),
    ];
    for inst in &mut frac_base {
        inst.translate(frac_off[0], frac_off[1]);
    }
    let f_size = (128u32, 80u32);
    let f_target = Offscreen::with_format(&gpu.device, f_size.0, f_size.1, format);
    let (mut text_fbase, _, _, _, _) = seed_assets();
    let mut r_fbase = make_renderer(false);
    r_fbase.pinned = Some(Vec::new());
    r_fbase.prepare_ui(&gpu.device, &gpu.queue, &mut text_fbase.atlas, &frac_base, f_size);
    let gpu_fbase = draw_once(&gpu, &mut r_fbase, &f_target);

    let (mut text_fsp, _, _, _, _) = seed_assets();
    let mut r_fsp = make_renderer(false);
    r_fsp.pinned = Some(build_fast_pinned_slots(&gpu.device, &r_fsp, format));
    r_fsp.set_spatial_nodes(&frac_nodes);
    r_fsp.prepare_ui(&gpu.device, &gpu.queue, &mut text_fsp.atlas, &frac_sp, f_size);
    let gpu_fsp = draw_once(&gpu, &mut r_fsp, &f_target);
    assert!(
        max_diff(&gpu_fsp, &gpu_fbase) <= 1,
        "gpu 1/64 px fractional offset max_diff={}",
        max_diff(&gpu_fsp, &gpu_fbase)
    );

    let cpu_fbase = render_cpu(&frac_base, &[SpatialNode::IDENTITY], &text, &images, f_size);
    let mut retained = cpu_boot::CpuPainter::new(1);
    let mut retained_buf = vec![0u8; (f_size.0 * f_size.1 * 4) as usize];
    let s1 = cpu_boot::Scene::new(&frac_sp, &text.atlas, &images, f_size, CLEAR)
        .spatial_nodes(&[SpatialNode::IDENTITY]);
    retained
        .paint(
            &s1,
            &mut cpu_boot::Target::new(&mut retained_buf, f_size.0, f_size.1),
        )
        .expect("retained f1");
    let s2 = cpu_boot::Scene::new(&frac_sp, &text.atlas, &images, f_size, CLEAR)
        .spatial_nodes(&frac_nodes);
    retained
        .paint(
            &s2,
            &mut cpu_boot::Target::new(&mut retained_buf, f_size.0, f_size.1),
        )
        .expect("retained f2");
    assert!(
        max_diff(&retained_buf, &cpu_fbase) <= 1,
        "cpu retained 1/64 px fractional offset max_diff={}",
        max_diff(&retained_buf, &cpu_fbase)
    );
}

#[test]
fn retained_cpu_painter_repaints_shifted_clip_on_mutate_and_delete() {
    let size = (96u32, 64u32);
    let text = TextSystem::new(&[], ("Inter", "Inter"));
    let images = ImageAtlas::default();
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [120.0, 0.0], ..SpatialNode::IDENTITY },
    ];
    let closed_clip = [-110.0, 10.0, -64.0, 54.0];
    let f1 = [Instance { clip: closed_clip, ..rect(-108.0, 12.0, 40.0, 40.0, [0.9, 0.1, 0.1, 1.0]) }
        .with_spatial_id(1)];
    let f2 = [Instance { clip: closed_clip, ..rect(-108.0, 12.0, 40.0, 40.0, [0.1, 0.9, 0.1, 1.0]) }
        .with_spatial_id(1)];

    let mut painter = cpu_boot::CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    let s1 = cpu_boot::Scene::new(&f1, &text.atlas, &images, size, CLEAR).spatial_nodes(&nodes);
    painter.paint(&s1, &mut cpu_boot::Target::new(&mut buf, size.0, size.1)).expect("f1");
    assert_eq!(diff_count(&buf, &render_cpu(&f1, &nodes, &text, &images, size)), 0);

    // Mutate fill while keeping spatial_nodes unchanged.
    let s2 = cpu_boot::Scene::new(&f2, &text.atlas, &images, size, CLEAR).spatial_nodes(&nodes);
    let p2 = painter.paint(&s2, &mut cpu_boot::Target::new(&mut buf, size.0, size.1)).expect("f2");
    assert!(p2.dirty_tiles > 0, "mutated shifted-clip instance must dirty its tile");
    assert_eq!(diff_count(&buf, &render_cpu(&f2, &nodes, &text, &images, size)), 0);

    // Delete instance while keeping spatial_nodes unchanged.
    let s3 = cpu_boot::Scene::new(&[], &text.atlas, &images, size, CLEAR).spatial_nodes(&nodes);
    let p3 = painter.paint(&s3, &mut cpu_boot::Target::new(&mut buf, size.0, size.1)).expect("f3");
    assert!(p3.dirty_tiles > 0, "deleted shifted-clip instance must dirty its tile");
    assert_eq!(diff_count(&buf, &render_cpu(&[], &nodes, &text, &images, size)), 0);
}

#[test]
fn tagged_kind_layer_bypasses_flat_and_applies_offset_opacity_and_cache_invalidation() {
    let size = (112u32, 96u32);
    let mut text = TextSystem::new(&[], ("Inter", "Inter"));
    let images = ImageAtlas::default();
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [16.0, 12.0], opacity: 0.5, meta: SPATIAL_FLAG_HAS_OPACITY, clip: NO_CLIP, fade: [0; 4] },
        SpatialNode { offset: [0.0, 0.0], opacity: 0.5, meta: SPATIAL_FLAG_HAS_OPACITY, clip: NO_CLIP, fade: [0; 4] },
    ];
    let tagged = [
        Instance::begin_layer([12.0, 12.0, 40.0, 40.0], [12.0, 12.0, 52.0, 52.0], LayerSpec::default()).with_spatial_id(1),
        rect(16.0, 16.0, 32.0, 32.0, [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    let rebased = [
        Instance::begin_layer([28.0, 24.0, 40.0, 40.0], [28.0, 24.0, 68.0, 64.0], LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
        rect(32.0, 28.0, 32.0, 32.0, [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    let scene = cpu_boot::Scene::new(&tagged, &text.atlas, &images, size, CLEAR).spatial_nodes(&nodes);
    assert_eq!(cpu_boot::bin::Bins::of(&scene).layers[0].show, cpu_boot::bin::Show::Render);

    let cpu_tagged = render_cpu(&tagged, &nodes, &text, &images, size);
    let cpu_rebased = render_cpu(&rebased, &[SpatialNode::IDENTITY], &text, &images, size);
    assert!(max_diff(&cpu_tagged, &cpu_rebased) <= 1, "cpu tagged vs rebased max_diff={}", max_diff(&cpu_tagged, &cpu_rebased));
    let px = |buf: &[u8], x: u32, y: u32| {
        let i = ((y * size.0 + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    assert_eq!(px(&cpu_tagged, 20, 20), px(&cpu_tagged, 2, 2), "unshifted origin must stay clear");
    assert_ne!(px(&cpu_tagged, 48, 44), px(&cpu_tagged, 2, 2), "shifted layer must be painted");

    // Zero-offset tagged Kind::Layer (open/close path) matches rebased byte-for-byte.
    let tagged0 = [
        Instance::begin_layer([12.0, 12.0, 40.0, 40.0], [12.0, 12.0, 52.0, 52.0], LayerSpec::default()).with_spatial_id(2),
        rect(16.0, 16.0, 32.0, 32.0, [0.0, 0.0, 1.0, 1.0]),
        Instance::end_layer(),
    ];
    let rebased0 = [
        Instance::begin_layer([12.0, 12.0, 40.0, 40.0], [12.0, 12.0, 52.0, 52.0], LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
        rect(16.0, 16.0, 32.0, 32.0, [0.0, 0.0, 1.0, 1.0]),
        Instance::end_layer(),
    ];
    assert_eq!(
        diff_count(&render_cpu(&tagged0, &nodes, &text, &images, size), &render_cpu(&rebased0, &[SpatialNode::IDENTITY], &text, &images, size)),
        0,
        "zero-offset tagged layer must match rebased 0 bytes",
    );

    // GPU parity against CPU-rebased Kind::Layer (rune-render-fx expects CPU-rebased headers).
    if let Some(gpu) = Gpu::test_headless() {
        rune_render_fx::layers::register_layer_effects();
        let format = rune_gpu::TextureFormat::Bgra8Unorm;
        let mut r = Renderer::try_create(&gpu.device, format, false).expect("renderer");
        r.set_srgb_blend(true);
        r.set_compact_glyphs_enabled(false);
        r.uploads.retain_cpu_for_handover = true;
        r.pinned_building.cancel_and_join();
        r.pinned = Some(Vec::new());
        r.prepare_ui(&gpu.device, &gpu.queue, &mut text.atlas, &rebased, size);
        let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
        let gpu_rebased = draw_once(&gpu, &mut r, &target);
        assert!(max_diff(&cpu_tagged, &gpu_rebased) <= 1, "cpu tagged vs gpu rebased max_diff={}", max_diff(&cpu_tagged, &gpu_rebased));
    }

    // El::cache() layer with a spatially-tagged child must update when spatial_nodes changes.
    let mut cached_begin = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
    cached_begin.params[3] = 1.0;
    cached_begin.radii = pack_u64_f32(1);
    cached_begin.uv = pack_u64_f32(42);
    let cached_insts = [
        cached_begin,
        rect(4.0, 4.0, 16.0, 16.0, [0.2, 0.8, 0.2, 1.0]).with_spatial_id(1),
        Instance::end_layer(),
    ];
    let n_a = [SpatialNode::IDENTITY, SpatialNode { offset: [0.0, 0.0], ..SpatialNode::IDENTITY }];
    let n_b = [SpatialNode::IDENTITY, SpatialNode { offset: [24.0, 24.0], ..SpatialNode::IDENTITY }];
    let mut painter = cpu_boot::CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let sa = cpu_boot::Scene::new(&cached_insts, &text.atlas, &images, size, CLEAR).spatial_nodes(&n_a);
    painter.paint(&sa, &mut cpu_boot::Target::new(&mut buf, size.0, size.1)).expect("cache f1");
    let sb = cpu_boot::Scene::new(&cached_insts, &text.atlas, &images, size, CLEAR).spatial_nodes(&n_b);
    painter.paint(&sb, &mut cpu_boot::Target::new(&mut buf, size.0, size.1)).expect("cache f2");
    assert_eq!(diff_count(&buf, &render_cpu(&cached_insts, &n_b, &text, &images, size)), 0);

    // Non-zero-offset PlusLighter Kind::Layer escalates to NeedsGpu::TurnedLayer; zero-offset stays CPU.
    let add_spec = LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() };
    let add_moved = [
        Instance::begin_layer([12.0, 12.0, 40.0, 40.0], NO_CLIP, add_spec).with_spatial_id(1),
        rect(16.0, 16.0, 20.0, 20.0, [1.0; 4]),
        Instance::end_layer(),
    ];
    let add_still = [
        Instance::begin_layer([12.0, 12.0, 40.0, 40.0], NO_CLIP, add_spec).with_spatial_id(2),
        rect(16.0, 16.0, 20.0, 20.0, [1.0; 4]),
        Instance::end_layer(),
    ];
    assert_eq!(
        cpu_boot::Scene::new(&add_moved, &text.atlas, &images, size, CLEAR).spatial_nodes(&nodes).needs_gpu(),
        Some(cpu_boot::NeedsGpu::TurnedLayer),
    );
    assert_eq!(
        cpu_boot::Scene::new(&add_still, &text.atlas, &images, size, CLEAR).spatial_nodes(&nodes).needs_gpu(),
        None,
    );

    // Moved Kind::Layer at non-zero origin (t = [12, 12, 52, 52]) shifts child sn.clip into target space.
    let nested_nodes = [
        nodes[0],
        nodes[1],
        nodes[2],
        SpatialNode { clip: [20.0, 20.0, 36.0, 36.0], ..SpatialNode::IDENTITY },
    ];
    let nested = [
        Instance::begin_layer([12.0, 12.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()).with_spatial_id(1),
        rect(16.0, 16.0, 32.0, 32.0, [1.0, 0.0, 0.0, 1.0]).with_spatial_id(3),
        Instance::end_layer(),
    ];
    let nested_rebased = [
        Instance::begin_layer([28.0, 24.0, 40.0, 40.0], NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
        Instance { clip: [36.0, 32.0, 52.0, 48.0], ..rect(32.0, 28.0, 32.0, 32.0, [1.0, 0.0, 0.0, 1.0]) },
        Instance::end_layer(),
    ];
    let cpu_nested = render_cpu(&nested, &nested_nodes, &text, &images, size);
    let cpu_nested_want = render_cpu(&nested_rebased, &[SpatialNode::IDENTITY], &text, &images, size);
    assert!(max_diff(&cpu_nested, &cpu_nested_want) <= 1, "nested child sn.clip max_diff={}", max_diff(&cpu_nested, &cpu_nested_want));
    assert_ne!(px(&cpu_nested, 40, 36), px(&cpu_nested, 2, 2), "shifted child clip interior must draw");
    assert_eq!(px(&cpu_nested, 56, 52), px(&cpu_nested, 2, 2), "unshifted child clip region must stay clear");
}

#[test]
fn faded_spatial_compact_run_redraws_after_idle_cpu_payload_release() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let size = (160u32, 48u32);
    let (mut text, uv, page, _, _) = seed_assets();
    let clip = [0.0, 0.0, 160.0, 48.0];
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [4.0, 4.0],
            opacity: 1.0,
            meta: SPATIAL_FLAG_HAS_FADE,
            clip,
            fade: pack_fade([8.0; 4], [0.0; 4], clip),
        },
    ];
    let insts: Vec<Instance> = (0..8u32)
        .map(|i| gray_glyph(8.0 + i as f32 * 16.0, 8.0, uv[0], uv[1], page, [0.95; 4]).with_spatial_id(1))
        .collect();
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let mut r = Renderer::try_create(&gpu.device, format, false).expect("renderer");
    r.set_srgb_blend(true);
    r.set_compact_glyphs_enabled(true);
    r.pinned_building.cancel_and_join();
    r.pinned = Some(Vec::new());
    r.set_spatial_nodes(&nodes);
    r.prepare_ui(&gpu.device, &gpu.queue, &mut text.atlas, &insts, size);
    let mut before = draw_once(&gpu, &mut r, &target);
    for _ in 0..2 {
        if r.compact_glyphs.is_active() {
            break;
        }
        r.wait_compact_glyphs();
        r.prepare_ui(&gpu.device, &gpu.queue, &mut text.atlas, &insts, size);
        before = draw_once(&gpu, &mut r, &target);
    }

    // Idle rest drops the CPU compact payload; `runs` keep drawing from the GPU vertex buffer.
    let cg = r.compact_glyphs.active_mut().expect("compact glyphs active");
    cg.trim_cpu_shadow(None);
    assert!(!cg.plan.runs.is_empty() && cg.plan.runs.iter().all(|run| run.unfaded));
    assert!(cg.plan.glyphs.is_empty(), "idle trim must release the CPU glyph payload");

    // Draw without prepare (pure scroll, damage redraw) must not read the released payload.
    let after = draw_once(&gpu, &mut r, &target);
    assert_eq!(diff_count(&after, &before), 0, "redraw after idle release must match");
}
