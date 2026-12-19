//! Unit tests for `PoseLeaseEncoder` construction guards, `Send + Sync` bounds, and pixel parity
//! against `Renderer::draw_pose_only`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;
use rune_present::{
    FrameId, LayerContentKey, POSE_MAX_CHROME_QUADS, PoseChromeQuad, PosePlan, RetainedLayerId,
};
#[cfg(not(feature = "test-gpu-noop"))]
use rune_staging::Readback;

use rune_text::Atlas;

use super::PoseLeaseEncoder;
use crate::{Instance, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT, Renderer};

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
            label: Some("rune-render-pose-lease-test"),
            required_features: rune_gpu::backend::free_features(&pick.adapter),
            required_limits: limits,
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .ok()?;
    Some((device, queue))
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn base_plan(
    prefix_end: u32,
    retained_len: u32,
    suffix_len: u32,
    projection: [f32; 4],
    scissor_px: [u32; 4],
) -> PosePlan {
    PosePlan {
        encoded_frame_id: FrameId(1),
        layer_id: RetainedLayerId(1),
        content_key: LayerContentKey(7),
        prefix_end,
        retained_start: prefix_end,
        retained_end: prefix_end + retained_len,
        total_instances: prefix_end + retained_len + suffix_len,
        projection,
        scissor_px,
        chrome_count: 0,
        chrome: [PoseChromeQuad::default(); POSE_MAX_CHROME_QUADS],
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        fade_count: 0,
        fade_quads: PosePlan::ZERO_FADE_QUADS,
        rows_scissor_top_px: 0,
    }
}

#[cfg(not(feature = "test-gpu-noop"))]
fn readback_rgba(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    tex: &rune_gpu::Texture,
    w: u32,
    h: u32,
) -> Vec<u8> {
    let rb = Readback::new(device, "pose lease parity rb", w, h, 4);
    let mut enc = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
    rb.copy_from(&mut enc, tex);
    let _ = queue.submit([enc.finish()]);
    let slice = rb.buffer().slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let mapped = slice.get_mapped_range().expect("mapped");
    let padded = rb.padded_row() as usize;
    let row = rb.row_bytes();
    let mut out = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        out.extend_from_slice(&mapped[y * padded..y * padded + row]);
    }
    drop(mapped);
    rb.buffer().unmap();
    out
}

#[test]
fn pose_lease_encoder_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PoseLeaseEncoder>();
}

#[test]
fn build_pose_lease_encoder_rejects_unarmed_and_chrome_or_effect_scenes() {
    let Some((device, queue)) = test_gpu() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let clear = [0.04, 0.05, 0.07, 1.0];

    // Unarmed renderer returns None.
    assert!(
        renderer
            .build_pose_lease_encoder(&device, &queue, OFFSCREEN_FORMAT, clear)
            .is_none()
    );

    let (w, h) = (128u32, 96u32);
    let prefix = [rect_inst([0.0, 0.0, w as f32, h as f32], clear)];
    let retained = [rect_inst([10.0, 12.0, 32.0, 24.0], [0.2, 0.5, 0.9, 1.0])];
    let suffix = [rect_inst([96.0, 0.0, 32.0, h as f32], [0.8, 0.2, 0.3, 1.0])];
    let plan = base_plan(1, 1, 1, [0.0; 4], [0, 0, w, h]);
    assert!(renderer.arm_pose_ui(
        &device, &queue, &mut atlas, &prefix, &retained, &suffix, (w, h), plan
    ));

    // Plain armed scene succeeds and preserves armed layout & target size.
    let lease = renderer
        .build_pose_lease_encoder(&device, &queue, OFFSCREEN_FORMAT, clear)
        .expect("plain armed single-layer scene must build PoseLeaseEncoder");
    assert_eq!(lease.target_size(), [w, h]);
    assert_eq!(lease.armed_layout().total_instances, 3);

    // Non-empty effects rejects construction.
    renderer.effects.push((0, prefix[0]));
    assert!(
        renderer
            .build_pose_lease_encoder(&device, &queue, OFFSCREEN_FORMAT, clear)
            .is_none()
    );
    renderer.effects.clear();

    // Resident scroll chrome rejects construction.
    if let Some(pose) = renderer.pose.as_deref_mut() {
        pose.chrome_resident[0] = Some((0, prefix[0]));
    }
    assert!(
        renderer
            .build_pose_lease_encoder(&device, &queue, OFFSCREEN_FORMAT, clear)
            .is_none()
    );
    if let Some(pose) = renderer.pose.as_deref_mut() {
        pose.chrome_resident[0] = None;
    }

    // Mismatched layer_id or non-zero chrome_count fails closed in encode_to_view.
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("lease reject target"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&rune_gpu::TextureViewDescriptor::default());
    let mut bad_chrome = plan;
    bad_chrome.chrome_count = 1;
    assert!(!lease.encode_to_view(&view, &bad_chrome));
    let mut bad_layer = plan;
    bad_layer.layer_id = RetainedLayerId(99);
    assert!(!lease.encode_to_view(&view, &bad_layer));
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn pose_lease_encoder_matches_renderer_draw_pose_only_pixels_across_translations() {
    let Some((device, queue)) = test_gpu() else { return };
    let format = OFFSCREEN_FORMAT;
    let (w, h) = (160u32, 96u32);
    let clear = [0.05, 0.06, 0.09, 1.0];
    let prefix = [rect_inst([0.0, 0.0, w as f32, h as f32], clear)];
    let retained = [rect_inst([16.0, 20.0, 44.0, 32.0], [0.18, 0.48, 0.90, 1.0])];
    let suffix = [rect_inst([124.0, 8.0, 24.0, 80.0], [0.85, 0.30, 0.35, 1.0])];

    let mut renderer = Renderer::new(&device, format);
    let mut atlas = Atlas::new();
    let init = base_plan(1, 1, 1, [0.0; 4], [0, 0, w, h]);
    assert!(renderer.arm_pose_ui(
        &device, &queue, &mut atlas, &prefix, &retained, &suffix, (w, h), init
    ));
    let lease = renderer
        .build_pose_lease_encoder(&device, &queue, format, clear)
        .expect("build PoseLeaseEncoder");

    let make_target = |label| {
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some(label),
            size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    };
    let ref_tex = make_target("pose-ref");
    let lease_tex = make_target("pose-lease");
    let ref_view = ref_tex.create_view(&rune_gpu::TextureViewDescriptor::default());
    let lease_view = lease_tex.create_view(&rune_gpu::TextureViewDescriptor::default());

    let cases = [
        ([0.0, 0.0, 0.0, 0.0], [0, 0, w, h]),
        ([-24.0, -8.0, 0.0, 0.0], [0, 0, w, h]),
        ([-60.5, 4.25, 0.0, 0.0], [12, 10, 130, 76]),
        ([-96.0, 0.0, 0.0, 0.0], [20, 16, 112, 64]),
    ];
    for (idx, (proj, scissor)) in cases.into_iter().enumerate() {
        let mut plan = base_plan(1, 1, 1, proj, scissor);
        plan.encoded_frame_id = FrameId((idx + 2) as u64);

        let mut enc = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
        assert!(renderer.draw_pose_only(&device, &queue, &mut enc, &ref_view, clear, plan));
        let _ = renderer.submit(&queue, enc);

        // Exercise worker-thread invocation directly via std::thread::scope.
        let ok = std::thread::scope(|s| {
            s.spawn(|| lease.encode_to_view(&lease_view, &plan))
                .join()
                .expect("worker thread")
        });
        assert!(ok, "lease encode failed for case {idx}");

        let expected = readback_rgba(&device, &queue, &ref_tex, w, h);
        let actual = readback_rgba(&device, &queue, &lease_tex, w, h);
        assert_eq!(actual, expected, "pixel mismatch for pose case {idx} ({proj:?}, {scissor:?})");
    }
}

#[test]
fn retained_subspan_partition_alternates_pose_and_normal_and_rejects_invalid() {
    let mut plan = base_plan(2, 10, 3, [0.0, -4.5, 0.0, 0.0], [0, 0, 100, 100]);
    assert!(plan.has_valid_stationary_spans());
    plan.stationary_span_count = 2;
    plan.stationary_spans[0] = [4, 6];
    plan.stationary_spans[1] = [10, 12];
    assert!(plan.has_valid_stationary_spans());
    let mut got = Vec::new();
    super::encode::for_each_retained_subspan(&plan, false, true, |r, mode, opaque| {
        got.push((r, matches!(mode, super::types::PoseBindMode::Normal), opaque));
    });
    assert_eq!(
        got,
        vec![
            (2..4, false, false),
            (4..6, true, true),
            (6..10, false, false),
            (10..12, true, true),
        ]
    );
    // Out-of-bounds or overlapping spans fail closed.
    let mut bad = plan;
    bad.stationary_spans[1] = [5, 8];
    assert!(!bad.has_valid_stationary_spans());
    bad.stationary_spans[1] = [10, 13];
    assert!(!bad.has_valid_stationary_spans());
    bad.stationary_span_count = 5;
    assert!(!bad.has_valid_stationary_spans());
}

#[test]
fn retained_draw_steps_hoist_fade_scrims_before_clamped_stationary_spans() {
    // prefix [0..2), retained [2..12), fade scrims [12..14), suffix [14..17).
    let mut plan = base_plan(2, 10, 5, [0.0, -4.0, 0.0, 0.0], [10, 20, 100, 200]);
    plan.stationary_span_count = 2;
    plan.stationary_spans[0] = [4, 6];
    plan.stationary_spans[1] = [10, 12];
    plan.fade_count = 2;
    plan.rows_scissor_top_px = 60;
    assert!(plan.has_valid_fade_quads());
    assert_eq!(plan.fade_end(), 14);
    let mut steps = Vec::new();
    let sc = [10, 20, 110, 220];
    super::encode::for_each_retained_draw_step(&plan, sc, false, true, |r_sc, r, mode, opaque| {
        steps.push((r_sc, r, matches!(mode, super::types::PoseBindMode::Normal), opaque));
    });
    let rows_sc = [10, 60, 110, 220];
    assert_eq!(
        steps,
        vec![
            (rows_sc, 2..4, false, false),
            (rows_sc, 6..10, false, false),
            (rows_sc, 12..14, true, true),
            (sc, 4..6, true, true),
            (sc, 10..12, true, true),
        ]
    );
    let mut bad = plan;
    bad.fade_count = 1;
    assert!(!bad.has_valid_fade_quads());
    bad.fade_count = 2;
    bad.rows_scissor_top_px = 19;
    assert!(!bad.has_valid_fade_quads());
    bad.rows_scissor_top_px = 221;
    assert!(!bad.has_valid_fade_quads());
    bad.rows_scissor_top_px = 60;
    bad.total_instances = 13;
    assert!(!bad.has_valid_fade_quads());
}

#[test]
fn fade_resident_dirty_tracking_writes_zero_on_interior_and_patches_on_ramp() {
    let Some((device, queue)) = test_gpu() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let (w, h) = (128u32, 96u32);
    let bg = [0.08, 0.10, 0.14, 1.0];
    let prefix = [rect_inst([0.0, 0.0, w as f32, h as f32], bg)];
    let retained = [rect_inst([0.0, 0.0, w as f32, 240.0], [0.25, 0.45, 0.85, 1.0])];
    let suffix = [rect_inst([120.0, 0.0, 8.0, h as f32], [0.7, 0.7, 0.7, 1.0])];

    let spec = rune_present::RetainedScrollFadeSpec {
        top: rune_present::RetainedScrollFadeEdge {
            width_pt: 16.0,
            full_at_pt: 1.0,
            feather: false,
            linear: true,
            backdrop_fill: bg,
        },
        bottom: rune_present::RetainedScrollFadeEdge::default(),
        top_hidden_origin_y: 0.0,
        scroll_max_y: 200.0,
        top_inset_px: 0.0,
        dpi_scale: 1.0,
    };
    let rows_rect = [0.0, 0.0, w as f32, h as f32];
    // prefix(1) + retained(1) + fade(2) + suffix(1) = 5.
    let mut plan = base_plan(1, 1, 3, [0.0; 4], [0, 0, w, h]);
    plan.fade_count = 2;
    plan.rows_scissor_top_px = 0;
    plan.fade_quads = spec.evaluate(0.0, rows_rect);
    assert!(renderer.arm_pose_ui(
        &device, &queue, &mut atlas, &prefix, &retained, &suffix, (w, h), plan
    ));
    // Lease encoder rejects active fade slots.
    assert!(
        renderer
            .build_pose_lease_encoder(&device, &queue, OFFSCREEN_FORMAT, bg)
            .is_none()
    );
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("fade resident target"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&rune_gpu::TextureViewDescriptor::default());

    let draw = |r: &mut Renderer, p: PosePlan| {
        let mut enc = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
        let submit = r
            .draw_pose_only_with_stats(&device, &queue, &mut enc, &view, bg, p)
            .expect("draw_pose_only_with_stats must succeed");
        let _ = queue.submit([enc.finish()]);
        submit
    };

    // Initial arm frame: already uploaded during arm_pose_ui -> 0 writes.
    let s0 = draw(&mut renderer, plan);
    assert_eq!(s0.chrome_quads_written, 0);
    assert_eq!(renderer.pose_chrome_bytes(), 0);

    // Mid-ramp frame (y = 0.5): top scrim slot 2 changes (bottom slot stays zeroed) -> 128 B write.
    plan.encoded_frame_id = FrameId(2);
    plan.projection = [0.0, 0.5, 0.0, 0.0];
    plan.fade_quads = spec.evaluate(0.5, rows_rect);
    let s1 = draw(&mut renderer, plan);
    assert_eq!(s1.chrome_quads_written, 1);
    assert_eq!(s1.chrome_bytes_written, 128);
    assert_eq!(renderer.kinds[2], crate::draw::RunKind::of(&plan.fade_quads[0]));

    // Full ramp frame (y = 1.0): top scrim changes again -> 128 B write.
    plan.encoded_frame_id = FrameId(3);
    plan.projection = [0.0, 1.0, 0.0, 0.0];
    plan.fade_quads = spec.evaluate(1.0, rows_rect);
    let s2 = draw(&mut renderer, plan);
    assert_eq!(s2.chrome_quads_written, 1);
    assert_eq!(s2.chrome_bytes_written, 128);

    // Interior frame (y = 40.0): saturated scrim is bit-identical -> 0 bytes written.
    plan.encoded_frame_id = FrameId(4);
    plan.projection = [0.0, 40.0, 0.0, 0.0];
    plan.fade_quads = spec.evaluate(40.0, rows_rect);
    let s3 = draw(&mut renderer, plan);
    assert_eq!(s3.chrome_quads_written, 0);
    assert_eq!(s3.chrome_bytes_written, 0);

    // Disarming resets PoseGpuState (including fade_resident).
    renderer.disarm_pose();
    assert!(!renderer.is_pose_armed());
}
