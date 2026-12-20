use bytemuck::Zeroable as _;

use crate::draw::RunKind;
use crate::draw::compact_glyph::{CompactGlyphPlan, MIN_COMPACT_GLYPH_RUN};
use crate::instance::{
    ClipCurve, Instance, KIND_GLYPH, KIND_RECT, Kind, LayerSpec, NO_CLIP, STOP_FADE_BIAS,
    pack_clip_radii, pack_fade, unpack_clip_radii, unpack_fade,
};
use crate::layers_core::fx_hooks::{has_fx_renderer_hooks, with_fx_renderer_hooks_refused};
use crate::upload::image_fast::SpanImageScan;

use super::{FlatDirtyEffect, flatten_layers_into, reconcile_dirty_spans, should_flatten_layers};

fn solid_rect(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn gray_glyph(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 0.0, 0.0],
        clip,
        ..Instance::zeroed()
    }
}

#[test]
fn should_flatten_respects_refusal_and_flat_core() {
    let rect = [solid_rect([0.0, 0.0, 10.0, 10.0], [1.0; 4], NO_CLIP)];
    let layered = [
        Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LayerSpec::default()),
        rect[0],
        Instance::end_layer(),
    ];
    let stray = [Instance::end_layer()];

    with_fx_renderer_hooks_refused(|| {
        assert!(!has_fx_renderer_hooks());
        assert!(!should_flatten_layers(false, &rect));
        assert!(should_flatten_layers(false, &layered));
        assert!(should_flatten_layers(false, &stray));
    });
    assert!(should_flatten_layers(true, &layered));
    assert!(!should_flatten_layers(true, &rect));
}

#[test]
fn flattens_scroll_faded_filled_child_and_compacts_glyphs() {
    let clip = [0.0, 0.0, 120.0, 60.0];
    let fade = pack_fade([0.0, 0.0, 0.0, 14.0], clip, clip);
    let mut layer = Instance::begin_layer([0.0, 0.0, 120.0, 110.0], clip, LayerSpec::default());
    layer.fade = fade;

    let glyph_count = MIN_COMPACT_GLYPH_RUN + 2;
    let mut instances = Vec::with_capacity(glyph_count + 3);
    instances.push(layer);
    instances.push(solid_rect([0.0, 0.0, 120.0, 110.0], [0.0, 0.0, 1.0, 1.0], NO_CLIP));
    for i in 0..glyph_count {
        instances.push(gray_glyph(
            [12.0, 8.0 + (i as f32) * 10.0, 8.0, 6.0],
            [0.0, 1.0, 0.0, 1.0],
            NO_CLIP,
        ));
    }
    instances.push(Instance::end_layer());

    let mut out = Vec::new();
    let mut scopes = Vec::new();
    flatten_layers_into(&instances, &mut out, &mut scopes);

    assert_eq!(out.len(), instances.len());
    assert_eq!(scopes, vec![(0, (glyph_count + 2) as u32)]);

    for &marker_idx in &[0, glyph_count + 2] {
        let marker = &out[marker_idx];
        assert_eq!(marker.kind(), Some(Kind::Rect));
        assert_eq!(marker.clip, [0.0; 4]);
        assert_eq!(marker.rect, [0.0; 4]);
        assert_eq!(marker.fill, [0.0; 4]);
        assert_eq!(RunKind::of(marker), RunKind::RectFast);
    }

    let flat_rect = &out[1];
    assert_eq!(flat_rect.clip, clip);
    assert_eq!(flat_rect.fade, fade);
    assert_eq!(RunKind::of(flat_rect), RunKind::RectLarge);

    for g in &out[2..2 + glyph_count] {
        assert_eq!(g.kind(), Some(Kind::Glyph));
        assert_eq!(g.clip, clip);
        assert_eq!(g.fade, fade);
    }

    let mut plan = CompactGlyphPlan::default();
    plan.pack(&out);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.runs[0].wide_start, 2);
    assert_eq!(plan.runs[0].wide_end, (2 + glyph_count) as u32);
    assert!(!plan.runs[0].unfaded);
}

#[test]
fn composes_nested_opacity_fade_origins_tags_rounded_clip_and_spatial_id() {
    let outer_clip = [0.0, 0.0, 100.0, 100.0];
    let outer_fade = pack_fade([STOP_FADE_BIAS + 20.0, -16.0, 0.0, 16.0], outer_clip, outer_clip);
    let mut outer = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        outer_clip,
        LayerSpec {
            opacity: 0.5,
            clip_radius: 12.0,
            clip_curve: ClipCurve::Circular,
            ..LayerSpec::default()
        },
    )
    .with_spatial_id(3);
    outer.fade = [outer_fade[0], outer_fade[1], outer_fade[2], outer.fade[3]];

    // Inner clip cuts inward 5 px on left (inside stops band), 8 px on top (inside linear band),
    // 4 px on bottom (inside smoothstep band), and trims the right edge to 80 (dropping tr/br
    // rounded corners while keeping tl/bl only if matching; here tl/bl are shifted too so all 4
    // outer corners drop).
    let inner_clip = [5.0, 8.0, 80.0, 96.0];
    let inner = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        inner_clip,
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    );

    let child_inherit = solid_rect([10.0, 10.0, 40.0, 40.0], [1.0, 0.5, 0.0, 1.0], NO_CLIP);
    let child_own_sid =
        solid_rect([10.0, 10.0, 40.0, 40.0], [1.0; 4], NO_CLIP).with_spatial_id(7);

    // Zero-opacity nested scope collapses clip to empty.
    let zero_layer = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity: 0.0, ..LayerSpec::default() },
    );
    let child_zero = solid_rect([10.0, 10.0, 40.0, 40.0], [1.0; 4], NO_CLIP);

    // Separate child directly inside outer keeping the top-left corner intact for rounded clip.
    let corner_clip = [0.0, 0.0, 60.0, 60.0];
    let child_corner = solid_rect([0.0, 0.0, 60.0, 60.0], [1.0; 4], corner_clip);

    let instances = [
        outer,
        inner,
        child_inherit,
        child_own_sid,
        zero_layer,
        child_zero,
        Instance::end_layer(),
        Instance::end_layer(),
        child_corner,
        Instance::end_layer(),
    ];

    let mut out = Vec::new();
    let mut scopes = Vec::new();
    flatten_layers_into(&instances, &mut out, &mut scopes);
    assert_eq!(scopes, vec![(0, 9), (1, 7), (4, 6)]);

    let c = &out[2];
    assert_eq!(c.clip, inner_clip);
    assert_eq!(c.spatial_id(), 3);
    assert!((c.fill[0] - 0.25).abs() < 1e-6);
    assert!((c.fill[3] - 0.25).abs() < 1e-6);
    let (widths, offsets) = unpack_fade(c.fade);
    assert!((widths[0] - 20.0).abs() < 0.05);
    assert_ne!(c.fade[2] & 0x80, 0, "left stops tag must survive inner hard clip");
    assert!((offsets[0] - 0.25).abs() < 0.02);
    assert!((widths[1] - (-16.0)).abs() < 0.05, "top linear sign must survive");
    assert!((offsets[1] - 0.5).abs() < 0.02);
    assert!((widths[3] - 16.0).abs() < 0.05);
    assert!((offsets[3] - 0.25).abs() < 0.02);
    assert_eq!(c.fade[3], 0, "all four trimmed outer corners must clear");

    assert_eq!(out[3].spatial_id(), 7, "non-zero child spatial_id must not be overwritten");

    assert_eq!(out[5].clip, [0.0; 4]);
    assert_eq!(out[5].fade, [0; 4]);
    assert_eq!(out[5].fill, [0.0; 4]);

    let cc = &out[8];
    assert_eq!(cc.clip, corner_clip);
    assert_eq!(unpack_clip_radii(cc.fade[3]), [12.0, 0.0, 0.0, 0.0]);
    assert_eq!(cc.fade[3], pack_clip_radii(corner_clip, [12.0, 0.0, 0.0, 0.0]));
}

#[test]
fn handles_stray_end_and_unclosed_layer_safely() {
    let rect = solid_rect([0.0, 0.0, 50.0, 50.0], [1.0; 4], NO_CLIP);
    let clip = [0.0, 0.0, 20.0, 20.0];
    let layer = Instance::begin_layer([0.0, 0.0, 50.0, 50.0], clip, LayerSpec::default());
    let instances = [Instance::end_layer(), rect, layer, rect];

    let mut out = Vec::new();
    let mut scopes = Vec::new();
    flatten_layers_into(&instances, &mut out, &mut scopes);

    assert_eq!(out.len(), 4);
    assert_eq!(scopes, vec![(2, 3)]);
    assert_eq!(out[0].kind(), Some(Kind::Rect));
    assert_eq!(out[0].clip, [0.0; 4]);
    assert_eq!(out[1].clip, NO_CLIP);
    assert_eq!(out[2].kind(), Some(Kind::Rect));
    assert_eq!(out[2].clip, [0.0; 4]);
    assert_eq!(out[3].clip, clip);
}

#[test]
fn reconcile_dirty_spans_expands_headers_and_marks_interior_edits() {
    let scopes = [(0u32, 5u32), (8, 12)];

    let mut dirty = vec![(0..1, SpanImageScan::ProvenNone), (14..16, SpanImageScan::ProvenNone)];
    assert_eq!(
        reconcile_dirty_spans(&mut dirty, &scopes, &scopes, true, true, 16),
        FlatDirtyEffect::Expanded(0),
    );
    assert_eq!(dirty, vec![(0..6, SpanImageScan::Unknown), (14..16, SpanImageScan::ProvenNone)]);

    let mut interior = vec![(2..3, SpanImageScan::ProvenNone)];
    assert_eq!(
        reconcile_dirty_spans(&mut interior, &scopes, &scopes, true, true, 16),
        FlatDirtyEffect::InteriorTouched,
    );
    assert_eq!(interior, vec![(2..3, SpanImageScan::Unknown)]);

    let mut outside = vec![(6..7, SpanImageScan::ProvenNone)];
    assert_eq!(
        reconcile_dirty_spans(&mut outside, &scopes, &scopes, true, true, 16),
        FlatDirtyEffect::None,
    );
    assert_eq!(outside, vec![(6..7, SpanImageScan::ProvenNone)]);

    let mut toggle = Vec::new();
    assert_eq!(
        reconcile_dirty_spans(&mut toggle, &scopes, &[], false, true, 16),
        FlatDirtyEffect::Full,
    );
    assert_eq!(toggle, vec![(0..16, SpanImageScan::Unknown)]);
}

#[cfg(all(not(target_arch = "wasm32"), feature = "uber-shaders"))]
mod gpu {
    use rune_image::pixels::ImageAtlas;
    use rune_text::Atlas;

    use crate::draw::compact_glyph::{MIN_COMPACT_GLYPH_RUN, supports_compact_glyphs};
    use crate::instance::{Instance, Kind, LayerSpec, NO_CLIP, pack_fade};
    use crate::layers_core::fx_hooks::with_fx_renderer_hooks_refused;
    use crate::{OFFSCREEN_FORMAT, Offscreen, Renderer};

    use super::{gray_glyph, solid_rect};

    const BLACK_CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        #[cfg(target_os = "windows")]
        {
            desc.backends = rune_gpu::Backends::DX12;
        }
        desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
        let instance = rune_gpu::Instance::new(desc);
        let pick = match rune_gpu::pick::pick(&instance, None, false) {
            Ok(pick) => pick,
            Err(err) => {
                rune_gpu::skip_test_without_gpu(&err);
                return None;
            }
        };
        let limits = rune_gpu::Limits::downlevel_defaults()
            .using_resolution(pick.adapter.limits())
            .using_alignment(pick.adapter.limits());
        let (device, queue) =
            rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
                label: Some("rune-render-flat-layers-test"),
                required_features: rune_gpu::backend::free_features(&pick.adapter),
                required_limits: limits,
                memory_hints: rune_gpu::MemoryHints::MemoryUsage,
                ..Default::default()
            }))
            .expect("request_device failed for flat_layers GPU test");
        Some((device, queue))
    }

    fn pixel_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * width + x) * 4) as usize;
        pixels[at..at + 4].try_into().expect("pixel in bounds")
    }

    fn render_and_read(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        renderer: &Renderer,
        target: &Offscreen,
    ) -> Vec<u8> {
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, BLACK_CLEAR);
        target.copy(&mut encoder);
        renderer.submit(queue, encoder);
        target.read(device)
    }

    #[test]
    fn offscreen_scroll_fade_layer_flattens_clips_and_updates_on_header_mutation() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        with_fx_renderer_hooks_refused(|| {
            let size = (120u32, 120u32);
            let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
            let mut atlas = Atlas::new();

            // Populate image atlas page 0 with bright magenta so any stray `KIND_LAYER` sampling
            // page 0 would bleed visibly into the target.
            let mut images = ImageAtlas::default();
            let magenta: Vec<u8> = [255u8, 0, 255, 255].into_iter().cycle().take(128 * 128 * 4).collect();
            let poison = rune_image::Pixels::from_rgba(128, 128, magenta);
            assert!(images.place(&poison, [128.0, 128.0]).is_some());
            renderer.upload_images(&device, &queue, &mut images);

            // Populate a solid 8x8 white glyph coverage tile at (0, 0) in glyph atlas page 0.
            let glyph_tile = [255u8; 8 * 8];
            queue.write_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: renderer.atlas.as_ref(),
                    mip_level: 0,
                    origin: rune_gpu::Origin3d { x: 0, y: 0, z: 0 },
                    aspect: rune_gpu::TextureAspect::All,
                },
                &glyph_tile,
                rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(8),
                    rows_per_image: Some(8),
                },
                rune_gpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
            );
            renderer.uploads.note_external_atlas_rows(0, 8);

            let clip1 = [0.0, 0.0, 120.0, 60.0];
            let mut layer =
                Instance::begin_layer([0.0, 0.0, 120.0, 110.0], clip1, LayerSpec::default());
            layer.fade = pack_fade([0.0, 0.0, 0.0, 14.0], clip1, clip1);

            let glyph_count = MIN_COMPACT_GLYPH_RUN + 2;
            let mut instances = Vec::with_capacity(glyph_count + 3);
            instances.push(layer);
            instances.push(solid_rect([0.0, 0.0, 120.0, 110.0], [0.0, 0.0, 1.0, 1.0], NO_CLIP));
            for i in 0..glyph_count {
                instances.push(gray_glyph(
                    [12.0, 8.0 + (i as f32) * 10.0, 8.0, 6.0],
                    [0.0, 1.0, 0.0, 1.0],
                    NO_CLIP,
                ));
            }
            instances.push(Instance::end_layer());

            let target = Offscreen::new(&device, size.0, size.1);
            renderer.note_first_frame_submitted();
            renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
            if renderer.compact_glyphs.is_building() {
                renderer.wait_compact_glyphs();
                renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
            }
            if supports_compact_glyphs(&device) {
                assert!(renderer.compact_glyphs.is_active(), "expected compact glyph pipeline active");
            }
            assert_eq!(
                renderer.last_instances().and_then(|s| s.first()).and_then(Instance::kind),
                Some(Kind::Layer),
                "raw baseline must retain Kind::Layer for Damage and held_instances",
            );

            let frame1 = render_and_read(&device, &queue, &renderer, &target);
            let f1_glyph = pixel_at(&frame1, size.0, 15, 10);
            let f1_rect = pixel_at(&frame1, size.0, 80, 20);
            let f1_fade_mid = pixel_at(&frame1, size.0, 80, 52);
            let f1_fade_low = pixel_at(&frame1, size.0, 80, 58);
            let f1_glyph_fade = pixel_at(&frame1, size.0, 15, 52);
            assert!(f1_glyph[0] == 0 && f1_glyph[1] >= 240, "f1 glyph={f1_glyph:?}");
            assert!(f1_rect[0] == 0 && f1_rect[1] == 0 && f1_rect[2] >= 240, "f1 rect={f1_rect:?}");
            assert!(
                f1_fade_mid[2] > 20 && f1_fade_mid[2] < 235 && f1_fade_mid[0] == 0,
                "f1 rect mid-fade={f1_fade_mid:?}",
            );
            assert!(f1_fade_low[2] < f1_fade_mid[2], "f1 rect fade must decay toward clip edge");
            assert!(
                f1_glyph_fade[1] > 20 && f1_glyph_fade[1] < f1_glyph[1] && f1_glyph_fade[0] == 0,
                "f1 glyph mid-fade={f1_glyph_fade:?}",
            );
            for y in 62..size.1 {
                for x in [15u32, 60, 100] {
                    let px = pixel_at(&frame1, size.0, x, y);
                    assert_eq!([px[0], px[1], px[2]], [0, 0, 0], "leak at ({x}, {y})={px:?}");
                }
            }

            // Frame 2: mutate ONLY instances[0] (layer clip, fade, and opacity); keep 1.. identical.
            let clip2 = [0.0, 0.0, 120.0, 32.0];
            instances[0].clip = clip2;
            instances[0].fade = pack_fade([0.0, 0.0, 0.0, 8.0], clip2, clip2);
            instances[0].fill[3] = 0.5;
            renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);

            let frame2 = render_and_read(&device, &queue, &renderer, &target);
            let f2_glyph = pixel_at(&frame2, size.0, 15, 10);
            let f2_rect = pixel_at(&frame2, size.0, 80, 20);
            let f2_fade = pixel_at(&frame2, size.0, 80, 28);
            assert!(
                f2_rect[0] == 0 && f2_rect[1] == 0 && f2_rect[2] > 80 && f2_rect[2] < 175,
                "f2 rect opacity should halve: {f2_rect:?}",
            );
            assert!(
                f2_glyph[0] == 0 && f2_glyph[1] > 80 && f2_glyph[1] < f1_glyph[1],
                "f2 compacted glyph opacity should halve: {f2_glyph:?}",
            );
            assert!(
                f2_fade[2] > 5 && f2_fade[2] < f2_rect[2],
                "f2 rect should fade near updated clip edge: {f2_fade:?}",
            );
            for y in 34..size.1 {
                for x in [15u32, 80] {
                    let px = pixel_at(&frame2, size.0, x, y);
                    assert_eq!([px[0], px[1], px[2]], [0, 0, 0], "f2 leak at ({x}, {y})={px:?}");
                }
            }
        });
    }
}
