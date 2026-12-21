//! GPU regression test for drawing compact glyph runs after idle CPU payload release
//! (`CompactGpuSync::SyncedIdle`) when a [`SpatialNode`] later activates fade or opacity.

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;
use rune_paint::{
    Instance, KIND_GLYPH, KIND_RECT, NO_CLIP, SPATIAL_FLAG_HAS_FADE, SPATIAL_FLAG_HAS_OPACITY,
    SpatialNode, pack_fade,
};

use super::draw::compact_glyph::CompactGpuSync;
use super::{Gpu, Offscreen, Renderer};
use crate::Icon;
use crate::text::TextSystem;

const TEST_ICON: Icon = Icon {
    name: "spatial_idle_compact_tri",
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
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn seed_glyph() -> (TextSystem, [f32; 2], f32) {
    let mut text = TextSystem::new(&[], ("Inter", "Inter"));
    text.begin_frame();
    let q = text.icon_quad(&TEST_ICON, 16, [0.0, 0.0]).expect("seed icon glyph");
    (text, q.atlas_uv(), q.atlas_page() as f32)
}

fn draw_once(gpu: &Gpu, renderer: &mut Renderer, target: &Offscreen) -> Vec<u8> {
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, CLEAR);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

#[test]
fn synced_idle_compact_glyphs_downgrade_safely_when_spatial_fade_enables() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let size = (256u32, 128u32);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let (mut text_uber, uv, page) = seed_glyph();
    let (mut text_fast, _, _) = seed_glyph();

    let mut insts = vec![rect(4.0, 4.0, 24.0, 24.0, [0.20, 0.45, 0.85, 1.0])];
    for i in 0..10u32 {
        insts.push(
            gray_glyph(8.0 + i as f32 * 18.0, 40.0, uv[0], uv[1], page, [0.95, 0.95, 0.95, 1.0])
                .with_spatial_id(1),
        );
    }
    insts.push(rect(40.0, 4.0, 16.0, 16.0, [0.30, 0.70, 0.40, 1.0]));
    for i in 0..10u32 {
        insts.push(gray_glyph(
            8.0 + i as f32 * 18.0,
            76.0,
            uv[0],
            uv[1],
            page,
            [0.85, 0.90, 0.98, 1.0],
        ));
    }

    let plain_nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [6.0, 4.0], ..SpatialNode::IDENTITY },
    ];
    let fade_clip = [10.0, 36.0, 196.0, 68.0];
    let faded_nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [6.0, 4.0],
            opacity: 0.5,
            meta: SPATIAL_FLAG_HAS_FADE | SPATIAL_FLAG_HAS_OPACITY,
            clip: fade_clip,
            fade: pack_fade([12.0, 12.0, 12.0, 12.0], [0.0; 4], fade_clip),
        },
    ];

    let make_renderer = |compact: bool| {
        let mut r = Renderer::try_create(&gpu.device, format, false).expect("renderer");
        r.set_srgb_blend(true);
        r.set_compact_glyphs_enabled(compact);
        r.set_glyph_pack_telemetry(compact);
        r.pinned_building.cancel_and_join();
        r.pinned = Some(Vec::new());
        r
    };

    let mut r_uber = make_renderer(false);
    r_uber.set_spatial_nodes(&plain_nodes);
    r_uber.prepare_ui(&gpu.device, &gpu.queue, &mut text_uber.atlas, &insts, size);
    let _ = draw_once(&gpu, &mut r_uber, &target);

    let mut r_fast = make_renderer(true);
    r_fast.set_spatial_nodes(&plain_nodes);
    r_fast.prepare_ui(&gpu.device, &gpu.queue, &mut text_fast.atlas, &insts, size);
    let mut gpu_fast_plain = draw_once(&gpu, &mut r_fast, &target);
    if !r_fast.compact_glyphs.is_active() {
        let _ = r_fast.take_glyph_pack_stats();
        if !r_fast.compact_glyphs.is_building() {
            r_fast.prepare_ui(&gpu.device, &gpu.queue, &mut text_fast.atlas, &insts, size);
            gpu_fast_plain = draw_once(&gpu, &mut r_fast, &target);
            let _ = r_fast.take_glyph_pack_stats();
        }
        if r_fast.compact_glyphs.is_building() {
            r_fast.wait_compact_glyphs();
            r_fast.prepare_ui(&gpu.device, &gpu.queue, &mut text_fast.atlas, &insts, size);
            gpu_fast_plain = draw_once(&gpu, &mut r_fast, &target);
        }
    }
    assert!(
        r_fast.take_glyph_pack_stats().compact_drawn_runs >= 2,
        "expected both sid=1 and sid=0 glyph runs to draw via compact stream"
    );

    {
        let cg = r_fast.compact_glyphs.active_mut().expect("active compact glyphs");
        assert_eq!(cg.sync, CompactGpuSync::SyncedWithShadow);
        assert!(cg.plan.runs.iter().all(|r| r.unfaded));
        cg.trim_cpu_shadow(None);
        assert_eq!(cg.sync, CompactGpuSync::SyncedIdle);
        assert!(cg.plan.glyphs.is_empty());
        assert!(!cg.plan.runs.is_empty());
    }

    r_uber.set_spatial_nodes(&faded_nodes);
    r_fast.set_spatial_nodes(&faded_nodes);
    let gpu_uber_direct = draw_once(&gpu, &mut r_uber, &target);
    let gpu_fast_direct = draw_once(&gpu, &mut r_fast, &target);
    assert_ne!(gpu_fast_direct, gpu_fast_plain, "spatial fade/opacity must update output");
    assert!(
        max_diff(&gpu_fast_direct, &gpu_uber_direct) <= 1,
        "direct idle draw max_diff={}",
        max_diff(&gpu_fast_direct, &gpu_uber_direct)
    );
    assert!(r_fast.take_glyph_pack_stats().compact_drawn_runs >= 2);
    {
        let cg = r_fast.compact_glyphs.active().expect("active after direct draw");
        assert_eq!(cg.sync, CompactGpuSync::SyncedIdle);
        assert!(cg.plan.glyphs.is_empty());
    }

    insts[0].fill = [0.85, 0.35, 0.20, 1.0];
    r_uber.prepare_ui(&gpu.device, &gpu.queue, &mut text_uber.atlas, &insts, size);
    r_fast.prepare_ui(&gpu.device, &gpu.queue, &mut text_fast.atlas, &insts, size);
    let gpu_uber_rect = draw_once(&gpu, &mut r_uber, &target);
    let gpu_fast_rect = draw_once(&gpu, &mut r_fast, &target);
    assert!(
        max_diff(&gpu_fast_rect, &gpu_uber_rect) <= 1,
        "rect-only prepare idle draw max_diff={}",
        max_diff(&gpu_fast_rect, &gpu_uber_rect)
    );
    assert!(r_fast.take_glyph_pack_stats().compact_drawn_runs >= 2);
    let cg = r_fast.compact_glyphs.active().expect("active after rect-only prepare");
    assert_eq!(cg.sync, CompactGpuSync::SyncedIdle);
    assert!(cg.plan.glyphs.is_empty());
}

#[test]
fn idle_release_keeps_the_unfaded_pipeline_for_unfaded_safe_slots() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let size = (256u32, 96u32);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let (mut text, uv, page) = seed_glyph();

    // Slot 1 is unfaded-safe; slot 2 fades, so every compact run is checked against its slot.
    // The non-dyadic glyph origin and offset make the two compact shaders round a texel apart,
    // so a pipeline switch on the idle release shows up in the pixels.
    let fade_clip = [0.0, 0.0, 64.0, 32.0];
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [24.2, 3.0], ..SpatialNode::IDENTITY },
        SpatialNode {
            meta: SPATIAL_FLAG_HAS_FADE,
            clip: fade_clip,
            fade: pack_fade([8.0; 4], [0.0; 4], fade_clip),
            ..SpatialNode::IDENTITY
        },
    ];
    let insts: Vec<Instance> = (0..10u32)
        .map(|i| {
            gray_glyph(8.3 + i as f32 * 18.0, 40.0, uv[0], uv[1], page, [0.95, 0.95, 0.95, 1.0])
                .with_spatial_id(1)
        })
        .collect();

    let mut r = Renderer::try_create(&gpu.device, format, false).expect("renderer");
    r.set_srgb_blend(true);
    r.set_compact_glyphs_enabled(true);
    r.set_glyph_pack_telemetry(true);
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
    let _ = r.take_glyph_pack_stats();
    before = draw_once(&gpu, &mut r, &target);
    assert!(r.take_glyph_pack_stats().compact_drawn_runs >= 1);

    {
        let cg = r.compact_glyphs.active_mut().expect("active compact glyphs");
        assert!(cg.plan.runs.iter().all(|run| run.unfaded));
        cg.trim_cpu_shadow(None);
        assert_eq!(cg.sync, CompactGpuSync::SyncedIdle);
        assert!(cg.plan.glyphs.is_empty());
    }

    let after = draw_once(&gpu, &mut r, &target);
    assert!(r.take_glyph_pack_stats().compact_drawn_runs >= 1);
    assert!(after == before, "idle release changed the pixels of an unfaded-safe compact run");
}
