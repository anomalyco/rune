#![forbid(unsafe_code)]

use super::{
    Glass, GlassCapacityError, GlassLight, INITIAL_GLASS, INITIAL_GLIGHTS, MAX_SHADER_COUNT, max_storage_items,
    next_storage_capacity, plan_capacities, pyramid_mip_dims,
};
use crate::Prim;

fn limits_with_buffers(max_buffer_size: u64, max_storage_buffer_binding_size: u64) -> rune_gpu::Limits {
    let mut limits = rune_gpu::Limits::default();
    #[allow(clippy::field_reassign_with_default)]
    {
        limits.max_buffer_size = max_buffer_size;
        limits.max_storage_buffer_binding_size = max_storage_buffer_binding_size;
    }
    limits
}

#[test]
fn max_storage_items_respects_buffer_binding_and_f32_exact_count() {
    let glass_stride = std::mem::size_of::<Glass>();
    let light_stride = std::mem::size_of::<GlassLight>();

    // Default limits: 256 MiB buffer, 128 MiB storage binding.
    let def = rune_gpu::Limits::default();
    assert_eq!(max_storage_items(&def, glass_stride), (128 << 20) / glass_stride);
    assert_eq!(max_storage_items(&def, light_stride), (128 << 20) / light_stride);

    // Smaller of max_buffer_size and max_storage_buffer_binding_size governs.
    let tight_buf = limits_with_buffers(960, 4096);
    assert_eq!(max_storage_items(&tight_buf, glass_stride), 10);
    let tight_bind = limits_with_buffers(4096, 1000);
    assert_eq!(max_storage_items(&tight_bind, glass_stride), 10);
    assert_eq!(max_storage_items(&tight_bind, light_stride), 31);

    // Zero and sub-item ceilings yield 0; zero stride yields 0.
    assert_eq!(max_storage_items(&limits_with_buffers(0, 0), glass_stride), 0);
    assert_eq!(max_storage_items(&limits_with_buffers(95, 95), glass_stride), 0);
    assert_eq!(max_storage_items(&def, 0), 0);

    // Huge GPU limits are clamped to the exact IEEE-754 f32 consecutive integer bound (2^24).
    let huge = limits_with_buffers(u64::MAX, u64::MAX);
    assert_eq!(max_storage_items(&huge, glass_stride), MAX_SHADER_COUNT);
    assert_eq!(max_storage_items(&huge, light_stride), MAX_SHADER_COUNT);
    assert_eq!((MAX_SHADER_COUNT as f32) as usize, MAX_SHADER_COUNT);
    assert_ne!(((MAX_SHADER_COUNT + 1) as f32) as usize, MAX_SHADER_COUNT + 1);
}

#[test]
fn next_storage_capacity_grows_past_initial_bounds_and_clamps_to_max() {
    // Steady path never reallocates.
    assert_eq!(next_storage_capacity(INITIAL_GLASS, 0, INITIAL_GLASS, 1024), Some(8));
    assert_eq!(next_storage_capacity(INITIAL_GLASS, 8, INITIAL_GLASS, 1024), Some(8));
    assert_eq!(next_storage_capacity(INITIAL_GLIGHTS, 32, INITIAL_GLIGHTS, 1024), Some(32));

    // Power-of-two growth past the old 8-slab and 32-light fixed limits.
    assert_eq!(next_storage_capacity(INITIAL_GLASS, 9, INITIAL_GLASS, 1024), Some(16));
    assert_eq!(next_storage_capacity(16, 16, INITIAL_GLASS, 1024), Some(16));
    assert_eq!(next_storage_capacity(16, 17, INITIAL_GLASS, 1024), Some(32));
    assert_eq!(next_storage_capacity(INITIAL_GLIGHTS, 33, INITIAL_GLIGHTS, 1024), Some(64));
    assert_eq!(next_storage_capacity(64, 65, INITIAL_GLIGHTS, 1024), Some(128));

    // Power-of-two overshoot is clamped to max_cap rather than failing when needed <= max_cap.
    assert_eq!(next_storage_capacity(8, 9, INITIAL_GLASS, 10), Some(10));
    assert_eq!(next_storage_capacity(10, 10, INITIAL_GLASS, 10), Some(10));
    assert_eq!(next_storage_capacity(10, 11, INITIAL_GLASS, 10), None);
    assert_eq!(next_storage_capacity(8, MAX_SHADER_COUNT, INITIAL_GLASS, MAX_SHADER_COUNT), Some(MAX_SHADER_COUNT));
    assert_eq!(next_storage_capacity(8, usize::MAX, INITIAL_GLASS, MAX_SHADER_COUNT), None);

    // Zero ceiling still permits empty slices and rejects non-empty ones.
    assert_eq!(next_storage_capacity(0, 0, 0, 0), Some(0));
    assert_eq!(next_storage_capacity(0, 1, 0, 0), None);
    assert_eq!(next_storage_capacity(0, 0, INITIAL_GLASS, 0), Some(0));
    assert_eq!(next_storage_capacity(0, 1, INITIAL_GLASS, 0), None);
}

#[test]
fn next_storage_capacity_shrinks_at_4x_hysteresis_and_respects_floor() {
    // Below 4x hysteresis: keep current allocation warm without thrashing.
    assert_eq!(next_storage_capacity(16, 0, INITIAL_GLASS, 1024), Some(16));
    assert_eq!(next_storage_capacity(16, 8, INITIAL_GLASS, 1024), Some(16));
    assert_eq!(next_storage_capacity(31, 0, INITIAL_GLASS, 1024), Some(31));
    assert_eq!(next_storage_capacity(32, 9, INITIAL_GLASS, 1024), Some(32));
    assert_eq!(next_storage_capacity(64, 0, INITIAL_GLIGHTS, 1024), Some(64));
    assert_eq!(next_storage_capacity(127, 32, INITIAL_GLIGHTS, 1024), Some(127));
    assert_eq!(next_storage_capacity(128, 33, INITIAL_GLIGHTS, 1024), Some(128));

    // At or above 4x hysteresis: shrink down to `base` (floored at `initial.min(max_cap)`).
    assert_eq!(next_storage_capacity(32, 0, INITIAL_GLASS, 1024), Some(8));
    assert_eq!(next_storage_capacity(32, 8, INITIAL_GLASS, 1024), Some(8));
    assert_eq!(next_storage_capacity(64, 16, INITIAL_GLASS, 1024), Some(16));
    assert_eq!(next_storage_capacity(128, 0, INITIAL_GLIGHTS, 1024), Some(32));
    assert_eq!(next_storage_capacity(128, 32, INITIAL_GLIGHTS, 1024), Some(32));
    assert_eq!(next_storage_capacity(512, 65, INITIAL_GLIGHTS, 1024), Some(128));

    // Tight ceiling clamps the floor; overflow in `base * 4` does not spuriously shrink.
    assert_eq!(next_storage_capacity(16, 0, INITIAL_GLASS, 4), Some(4));
    assert_eq!(next_storage_capacity(4, 0, INITIAL_GLASS, 4), Some(4));
    assert_eq!(next_storage_capacity(64, 11, INITIAL_GLASS, 10), None);
    assert_eq!(next_storage_capacity(usize::MAX, usize::MAX / 2, INITIAL_GLASS, usize::MAX), Some(usize::MAX));

    // `plan_capacities` shrinks either or both buffers independently once >= 4x slack.
    assert_eq!(plan_capacities(64, 4, 1024, 256, 10, 1024), Ok((8, 32)));
    assert_eq!(plan_capacities(64, 17, 1024, 256, 10, 1024), Ok((64, 32)));
}

#[test]
fn plan_capacities_validates_both_buffers_atomically_and_formats_error() {
    assert_eq!(plan_capacities(8, 12, 64, 32, 40, 128), Ok((16, 64)));
    assert_eq!(plan_capacities(16, 4, 64, 64, 10, 128), Ok((16, 64)));

    // Glass overflows.
    let err = plan_capacities(8, 65, 64, 32, 10, 128).unwrap_err();
    assert_eq!(err, GlassCapacityError { glass: 65, max_glass: 64, lights: 10, max_lights: 128 });
    assert_eq!(err.to_string(), "glass render input exceeds capacity: 65 slabs (max 64), 10 lights (max 128)");

    // Lights overflow even when glass would have grown: returns Err with exact counts.
    let err = plan_capacities(8, 20, 64, 32, 129, 128).unwrap_err();
    assert_eq!(err, GlassCapacityError { glass: 20, max_glass: 64, lights: 129, max_lights: 128 });
    let _: &dyn std::error::Error = &err;
}

/// Interpolated `in.uv` emitted by `vs_down` at destination pixel centre `(ix + 0.5, iy + 0.5)`.
fn fullscreen_uv(ix: u32, iy: u32, dst_w: u32, dst_h: u32) -> (f64, f64) {
    // Clip-space triangle vertices for vi = 0, 1, 2:
    // p0 = (0, 0) -> clip (-1, -1), uv (0, 1)
    // p1 = (2, 0) -> clip ( 3, -1), uv (2, 1)
    // p2 = (0, 2) -> clip (-1,  3), uv (0, -1)
    let ndc_x = 2.0 * (f64::from(ix) + 0.5) / f64::from(dst_w) - 1.0;
    let ndc_y = 1.0 - 2.0 * (f64::from(iy) + 0.5) / f64::from(dst_h);
    let w1 = (ndc_x + 1.0) / 4.0;
    let w2 = (ndc_y + 1.0) / 4.0;
    let w0 = 1.0 - w1 - w2;
    let u = w0 * 0.0 + w1 * 2.0 + w2 * 0.0;
    let v = w0 * 1.0 + w1 * 1.0 - w2;
    (u, v)
}

#[test]
fn fs_down_uv_matches_legacy_on_even_transitions_and_stays_symmetric_on_odd_mips() {
    for &(w, h) in &[(1, 1), (64, 64), (96, 80), (101, 77), (127, 95), (1280, 720), (1920, 1080)] {
        let dims = pyramid_mip_dims(w, h);
        let mut src = (w, h);
        for (level, &(dw, dh)) in dims.iter().enumerate() {
            // Mirror symmetry and strict (0, 1) bounds (no overshoot on div_ceil(2) mip 0).
            for ix in [0, dw / 2, dw - 1] {
                let (u, _) = fullscreen_uv(ix, 0, dw, dh);
                let (u_mir, _) = fullscreen_uv(dw - 1 - ix, 0, dw, dh);
                assert!(u > 0.0 && u < 1.0, "{w}x{h} mip {level} ({dw}x{dh}) ix={ix}: u={u}");
                assert!((u + u_mir - 1.0).abs() < 1e-12, "{w}x{h} mip {level} x mirror: {u} + {u_mir}");
                if src.0 == dw * 2 {
                    let legacy = (f64::from(ix) + 0.5) * 2.0 / f64::from(src.0);
                    assert!((u - legacy).abs() < 1e-12, "{w}x{h} mip {level} even-x parity");
                }
            }
            for iy in [0, dh / 2, dh - 1] {
                let (_, v) = fullscreen_uv(0, iy, dw, dh);
                let (_, v_mir) = fullscreen_uv(0, dh - 1 - iy, dw, dh);
                assert!(v > 0.0 && v < 1.0, "{w}x{h} mip {level} ({dw}x{dh}) iy={iy}: v={v}");
                assert!((v + v_mir - 1.0).abs() < 1e-12, "{w}x{h} mip {level} y mirror: {v} + {v_mir}");
                if src.1 == dh * 2 {
                    let legacy = (f64::from(iy) + 0.5) * 2.0 / f64::from(src.1);
                    assert!((v - legacy).abs() < 1e-12, "{w}x{h} mip {level} even-y parity");
                }
            }
            if dw % 2 == 1 {
                let (uc, _) = fullscreen_uv(dw / 2, 0, dw, dh);
                assert!((uc - 0.5).abs() < 1e-12, "{w}x{h} mip {level} odd-w center: {uc}");
            }
            if dh % 2 == 1 {
                let (_, vc) = fullscreen_uv(0, dh / 2, dw, dh);
                assert!((vc - 0.5).abs() < 1e-12, "{w}x{h} mip {level} odd-h center: {vc}");
            }
            src = (dw, dh);
        }
    }
}

#[test]
fn pyramid_mip_dims_match_odd_and_16_9_chains() {
    assert_eq!(pyramid_mip_dims(101, 77), vec![(51, 39), (25, 19), (12, 9), (6, 4), (3, 2), (1, 1)]);
    assert_eq!(pyramid_mip_dims(127, 95), vec![(64, 48), (32, 24), (16, 12), (8, 6), (4, 3), (2, 1), (1, 1)]);
    assert_eq!(
        pyramid_mip_dims(1280, 720),
        vec![(640, 360), (320, 180), (160, 90), (80, 45), (40, 22), (20, 11), (10, 5)]
    );
}

#[test]
fn glass_light_from_emitter_clamps_negative_area_and_rejects_non_finite() {
    let neg_area = Prim::rect(10.0, 20.0, -4.0, 9.0).emissive([1.0, 0.5, 0.25]);
    let gl = GlassLight::from_emitter(&neg_area, 12.0, 2.0).unwrap();
    assert_eq!(gl.pos, [8.0, 24.5, 12.0, 0.0]);
    assert_eq!(gl.color, [2.0, 1.0, 0.5, 0.0]);

    let huge = Prim::rect(0.0, 0.0, f32::MAX, f32::MAX).emissive([1.0, 0.0, 0.0]);
    let gl_huge = GlassLight::from_emitter(&huge, 0.0, 1.0).unwrap();
    assert!(gl_huge.pos.iter().all(|v| v.is_finite()));
    assert!(gl_huge.pos[3] > 0.0);

    let ok = Prim::rect(0.0, 0.0, 16.0, 9.0).emissive([1.0, 0.5, 0.25]);
    assert_eq!(GlassLight::from_emitter(&ok, 4.0, 1.0).unwrap().pos[3], 6.0);
    assert!(GlassLight::from_emitter(&ok, f32::NAN, 1.0).is_none());
    assert!(GlassLight::from_emitter(&ok, 4.0, f32::INFINITY).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(f32::NAN, 0.0, 4.0, 4.0).emissive([1.0; 3]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, f32::INFINITY, 4.0).emissive([1.0; 3]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, 4.0, 4.0).emissive([f32::INFINITY, 0.0, 0.0]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, 4.0, 4.0).emissive([1.0, f32::NAN, 0.0]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(f32::MAX, 0.0, f32::MAX, 1.0).emissive([1.0; 3]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, 4.0, 4.0).emissive([f32::MAX, 0.0, 0.0]), 0.0, 2.0).is_none());
}

#[cfg(not(target_arch = "wasm32"))]
fn target_view(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> rune_gpu::TextureView {
    device
        .create_texture(&rune_gpu::TextureDescriptor {
            label: None,
            size: rune_gpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn glass_renderer_shrinks_oversized_buffers_and_invalidates_uploads() {
    use super::{GlassRenderer, GlassSettings};

    let Some(gpu) = rune::render::Gpu::test_headless() else {
        return;
    };
    let backdrop = target_view(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let fluence = target_view(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let target = target_view(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut renderer = GlassRenderer::new(&gpu.device, 32, 32, rune_gpu::TextureFormat::Rgba8Unorm);
    if renderer.max_glass() < 64 || renderer.max_lights() < 256 {
        return;
    }
    assert_eq!((renderer.glass_capacity(), renderer.light_capacity()), (8, 32));

    let slabs = vec![Glass::rounded(2.0, 2.0, 8.0, 8.0, 2.0); 40];
    let lights = vec![GlassLight { pos: [16.0, 16.0, 20.0, 4.0], color: [1.0, 1.0, 1.0, 0.0] }; 150];
    let render_once = |r: &mut GlassRenderer, gs: &[Glass], ls: &[GlassLight]| {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        r.try_render(&gpu.device, &gpu.queue, &mut enc, gs, ls, GlassSettings::default(), &backdrop, &fluence, &target)
            .expect("try_render failed");
        gpu.queue.submit([enc.finish()]);
    };

    render_once(&mut renderer, &slabs, &lights);
    assert_eq!((renderer.glass_capacity(), renderer.light_capacity()), (64, 256));
    assert!(renderer.uploads.a.is_some() && renderer.uploads.b.is_some());
    let glass_burst = renderer.glass.clone();
    let lights_burst = renderer.lights.clone();

    // Hysteresis band (17 -> base 32, 65 -> base 128): stays allocated at (64, 256).
    render_once(&mut renderer, &slabs[..17], &lights[..65]);
    assert_eq!((renderer.glass_capacity(), renderer.light_capacity()), (64, 256));
    assert!(renderer.glass == glass_burst && renderer.lights == lights_burst);

    // Dropping to empty hits >= 4x slack: reallocates back to (8, 32) and clears upload digests.
    render_once(&mut renderer, &[], &[]);
    assert_eq!((renderer.glass_capacity(), renderer.light_capacity()), (8, 32));
    assert!(renderer.glass != glass_burst && renderer.lights != lights_burst);
    assert!(renderer.uploads.a.is_none() && renderer.uploads.b.is_none());
    let glass_floor = renderer.glass.clone();
    let lights_floor = renderer.lights.clone();

    // Steady frame at floor repopulates uploads without thrashing buffers.
    render_once(&mut renderer, &slabs[..2], &lights[..4]);
    assert_eq!((renderer.glass_capacity(), renderer.light_capacity()), (8, 32));
    assert!(renderer.glass == glass_floor && renderer.lights == lights_floor);
    assert!(renderer.uploads.a.is_some() && renderer.uploads.b.is_some());
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn light_renderer_shrinks_prims_on_lit_and_unlit_frames_and_rebinds() {
    use crate::{INITIAL_PRIMS, Light, LightRenderer, PRIM_MIN_BYTES, Scene, Settings};

    assert_eq!(INITIAL_PRIMS, 256);
    assert_eq!(PRIM_MIN_BYTES, (256 * std::mem::size_of::<Prim>()) as u64);
    let floor_cap =
        usize::try_from(PRIM_MIN_BYTES.next_power_of_two().div_ceil(std::mem::size_of::<Prim>() as u64)).unwrap();

    let Some(gpu) = rune::render::Gpu::test_headless() else {
        return;
    };
    let base = target_view(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let text = target_view(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let target = target_view(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut light = LightRenderer::new(&gpu.device, &gpu.queue, 32, 32, rune_gpu::TextureFormat::Rgba8Unorm);
    let burst: Vec<Prim> = (0..1024).map(|i| Prim::rect((i % 8) as f32 * 2.0, 2.0, 4.0, 4.0)).collect();
    let one_light = [Light::point(16.0, 16.0, 40.0)];

    let run = |l: &mut LightRenderer, ps: &[Prim], lit: bool| -> bool {
        let lights: &[Light] = if lit { &one_light } else { &[] };
        let scene = Scene { prims: ps, lights, settings: Settings::default(), emission: None };
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        let drawn = l.render(&gpu.device, &gpu.queue, &mut enc, &scene, &base, &text, &target);
        if drawn {
            gpu.queue.submit([enc.finish()]);
        }
        drawn
    };

    assert!(run(&mut light, &burst[..8], true));
    assert_eq!(light.prims.capacity(), INITIAL_PRIMS);

    // Burst to 1024 prims (96 KiB = 4x the 24 KiB floor).
    assert!(run(&mut light, &burst, true));
    assert_eq!(light.prims.capacity(), 1024);
    let buf_burst = light.prims.buffer().clone();
    let gbuf_burst = light.gbuf_bg.clone();
    let field_burst = light.t.field_bg.clone();

    // 300 prims stay above the 256-prim immediate 4x shrink threshold on the first quiet frame.
    assert!(run(&mut light, &burst[..300], true));
    assert!(light.prims.buffer() == &buf_burst);
    assert!(light.gbuf_bg == gbuf_burst && light.t.field_bg == field_burst);

    // Lit empty frame triggers immediate shrink, rebinds `gbuf_bg`/`field_bg`, and clears `uploads.a`.
    assert!(run(&mut light, &[], true));
    assert_eq!(light.prims.capacity(), floor_cap);
    assert!(light.prims.buffer() != &buf_burst);
    assert!(light.gbuf_bg != gbuf_burst && light.t.field_bg != field_burst);
    assert!(light.t.uploads.a.is_none());
    let buf_floor = light.prims.buffer().clone();
    let gbuf_floor = light.gbuf_bg.clone();

    // Repeat at floor does not thrash; non-empty frame repopulates `uploads.a`.
    assert!(run(&mut light, &[], true));
    assert!(light.prims.buffer() == &buf_floor && light.gbuf_bg == gbuf_floor);
    assert!(run(&mut light, &burst[..8], true));
    assert!(light.t.uploads.a.is_some() && light.prims.buffer() == &buf_floor);

    // Re-burst then drop to unlit early return: still shrinks, rebinds, and clears `uploads.a`.
    assert!(run(&mut light, &burst, true));
    assert_eq!(light.prims.capacity(), 1024);
    let buf_burst2 = light.prims.buffer().clone();
    let gbuf_burst2 = light.gbuf_bg.clone();
    let field_burst2 = light.t.field_bg.clone();
    assert!(!run(&mut light, &burst[..8], false));
    assert_eq!(light.prims.capacity(), floor_cap);
    assert!(light.prims.buffer() != &buf_burst2);
    assert!(light.gbuf_bg != gbuf_burst2 && light.t.field_bg != field_burst2);
    assert!(light.t.uploads.a.is_none());
    let buf_unlit = light.prims.buffer().clone();
    assert!(!run(&mut light, &burst[..8], false));
    assert!(light.prims.buffer() == &buf_unlit);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}
