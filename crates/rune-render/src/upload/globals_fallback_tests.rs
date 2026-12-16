//! Unit and GPU readback tests ensuring the trailing 16-byte fallback projection slot in
//! `Renderer::globals` and `scaled.rs` `blit_globals` is zeroed on Frame 1, when a prior flushed
//! encoder remains unsubmitted or is dropped (`Staging::lost()` / `resend_uploads`), and without
//! redundant writes on steady frames.

use crate::Globals;
use crate::layers::slab::PROJ_BYTES;
use crate::upload::Uploads;

use super::{ZERO_PROJECTION, globals_fallback_offset};

#[test]
fn uploads_default_leaves_globals_fallback_unzeroed() {
    let uploads = Uploads::default();
    assert!(!uploads.globals_fallback_zeroed());
    assert!(!uploads.globals_fallback_confirmed());
    assert_eq!(uploads.globals_fallback_writes, 0);
}

#[test]
fn globals_fallback_offset_targets_trailing_projection_slot() {
    assert_eq!(PROJ_BYTES, 16);
    assert_eq!(ZERO_PROJECTION, [0u8; 16]);
    assert_eq!(globals_fallback_offset(272), 256);
    assert_eq!(globals_fallback_offset(std::mem::size_of::<Globals>() as u64 + PROJ_BYTES), 32);
    assert_eq!(globals_fallback_offset(528), 512);
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu {
    use bytemuck::Zeroable as _;
    use rune_image::pixels::ImageAtlas;
    use rune_text::Atlas;

    use crate::layers::slab::PROJ_BYTES;
    use crate::{
        EffectPhase, EffectSite, Globals, Instance, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT,
        Offscreen, Renderer, ScaledPaint, ScaledPaintParts,
    };

    use super::globals_fallback_offset;

    const POISON_PROJECTION: [f32; 4] = [1246.0, 1241.0, 30.0, 29.0];
    const RED_FILL: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    const RED_RGBA: [u8; 4] = [255, 0, 0, 255];
    const BLACK_CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    const RECYCLE_SLOTS: usize = 16;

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
                label: Some("rune-render-globals-fallback-test"),
                required_features: rune_gpu::backend::free_features(&pick.adapter),
                required_limits: limits,
                memory_hints: rune_gpu::MemoryHints::MemoryUsage,
                ..Default::default()
            }))
            .expect("request_device failed for selected adapter");
        Some((device, queue))
    }

    fn expected_globals_size(device: &rune_gpu::Device) -> u64 {
        u64::from(device.limits().min_uniform_buffer_offset_alignment)
            .max(std::mem::size_of::<Globals>() as u64)
            + PROJ_BYTES
    }

    fn solid_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
        Instance {
            rect,
            fill,
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
    }

    fn submit_and_wait(device: &rune_gpu::Device, queue: &rune_gpu::Queue) {
        let encoder = device.create_command_encoder(&Default::default());
        queue.submit([encoder.finish()]);
        rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely())
            .expect("poll device");
    }

    fn poison_fallback_slot(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        buffer: &rune_gpu::Buffer,
    ) {
        let offset = globals_fallback_offset(buffer.size());
        queue.write_buffer(buffer, offset, bytemuck::cast_slice(&POISON_PROJECTION));
        submit_and_wait(device, queue);
    }

    fn recycle_dirty_globals_buffers(device: &rune_gpu::Device, queue: &rune_gpu::Queue, size: u64) {
        let offset = globals_fallback_offset(size);
        let mut payload = vec![0xAAu8; size as usize];
        payload[offset as usize..size as usize]
            .copy_from_slice(bytemuck::cast_slice(&POISON_PROJECTION));
        let mut dirty = Vec::with_capacity(RECYCLE_SLOTS);
        for _ in 0..RECYCLE_SLOTS {
            let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("dirty globals fallback recycle probe"),
                size,
                usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, &payload);
            dirty.push(buf);
        }
        submit_and_wait(device, queue);
        drop(dirty);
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
    fn recycled_dirty_globals_slot_renders_quad_on_fresh_renderer() {
        let Some((device, queue)) = test_gpu() else { return };
        let globals_size = expected_globals_size(&device);
        recycle_dirty_globals_buffers(&device, &queue, globals_size);

        let size = (825u32, 1017u32);
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        assert_eq!(renderer.globals.size(), globals_size);
        assert!(!renderer.uploads.globals_fallback_zeroed());

        let mut atlas = Atlas::new();
        let inst = [solid_rect([0.0, 0.0, size.0 as f32, size.1 as f32], RED_FILL)];
        let target = Offscreen::new(&device, size.0, size.1);
        renderer.prepare(&device, &queue, &mut atlas, &inst, size);
        assert!(renderer.uploads.globals_fallback_zeroed());
        assert_eq!(renderer.uploads.globals_fallback_writes, 1);

        let pixels = render_and_read(&device, &queue, &renderer, &target);
        assert!(renderer.uploads.globals_fallback_confirmed());
        assert_eq!(
            pixel_at(&pixels, size.0, 400, 500),
            RED_RGBA,
            "fresh renderer must zero a recycled globals fallback projection before Frame 1 draw",
        );

        // Also poison a fresh renderer's globals directly so backends that zero-initialize pooled
        // allocations still fail deterministically if Frame 1 stops clearing the fallback slot.
        let small = (64u32, 64u32);
        let mut poisoned = Renderer::new(&device, OFFSCREEN_FORMAT);
        poison_fallback_slot(&device, &queue, &poisoned.globals);
        let small_inst = [solid_rect([0.0, 0.0, small.0 as f32, small.1 as f32], RED_FILL)];
        let small_target = Offscreen::new(&device, small.0, small.1);
        poisoned.prepare(&device, &queue, &mut atlas, &small_inst, small);
        let small_pixels = render_and_read(&device, &queue, &poisoned, &small_target);
        assert_eq!(
            pixel_at(&small_pixels, small.0, 32, 32),
            RED_RGBA,
            "fresh renderer must overwrite a poisoned trailing fallback projection slot on Frame 1",
        );
    }

    #[test]
    fn dropped_unsubmitted_encoder_rezeroes_poisoned_globals_fallback() {
        let Some((device, queue)) = test_gpu() else { return };
        let size = (64u32, 64u32);
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let mut atlas = Atlas::new();
        let inst = [solid_rect([0.0, 0.0, size.0 as f32, size.1 as f32], RED_FILL)];
        let target = Offscreen::new(&device, size.0, size.1);

        poison_fallback_slot(&device, &queue, &renderer.globals);
        let lost_before = renderer.uploads.staging(&device, &queue).lost();
        let direct_before = renderer.uploads.stats().direct;

        // Frame 1 stages the fallback zero write, then drops the flushed encoder unsubmitted.
        renderer.prepare(&device, &queue, &mut atlas, &inst, size);
        assert!(renderer.uploads.globals_fallback_zeroed());
        assert_eq!(renderer.uploads.globals_fallback_writes, 1);
        {
            let mut abandoned = device.create_command_encoder(&Default::default());
            renderer.flush_uploads(&mut abandoned);
        }

        let lost_after = renderer.uploads.staging(&device, &queue).lost();
        let direct_after = renderer.uploads.stats().direct;
        if lost_after == lost_before {
            assert!(
                direct_after > direct_before,
                "dropping a flushed non-direct staging encoder must increment Staging::lost()",
            );
            // Unified-memory direct writes bypass staged chunks; exercise `resend_uploads` directly.
            poison_fallback_slot(&device, &queue, &renderer.globals);
            renderer.resend_uploads(&mut atlas);
            assert!(!renderer.uploads.globals_fallback_zeroed());
        } else {
            assert!(!renderer.uploads.globals_fallback_confirmed());
        }

        // Frame 2 keeps the same viewport and mode and must re-zero the fallback projection slot.
        renderer.prepare(&device, &queue, &mut atlas, &inst, size);
        assert!(renderer.uploads.globals_fallback_zeroed());
        assert_eq!(renderer.uploads.globals_fallback_writes, 2);
        let pixels = render_and_read(&device, &queue, &renderer, &target);
        assert!(renderer.uploads.globals_fallback_confirmed());
        assert_eq!(
            pixel_at(&pixels, size.0, 32, 32),
            RED_RGBA,
            "Staging::lost() recovery must re-zero the trailing fallback projection slot",
        );

        // Even when viewport and mode are unchanged (`GlobalsWritePlan::None`), clearing the state
        // alone must still stage and flush the fallback zero write without rewriting `Globals`.
        poison_fallback_slot(&device, &queue, &renderer.globals);
        renderer.uploads.reset_globals_fallback();
        let globals_writes_before = renderer.uploads.globals_writes;
        renderer.prepare(&device, &queue, &mut atlas, &inst, size);
        assert_eq!(renderer.uploads.globals_writes, globals_writes_before);
        assert!(renderer.uploads.globals_fallback_zeroed());
        assert_eq!(renderer.uploads.globals_fallback_writes, 3);
        let pixels = render_and_read(&device, &queue, &renderer, &target);
        assert_eq!(
            pixel_at(&pixels, size.0, 32, 32),
            RED_RGBA,
            "fallback zero write must run and flush even when GlobalsWritePlan is None",
        );
    }

    #[test]
    fn out_of_order_submit_while_frame1_encoder_held_unsubmitted_zeroes_frame2() {
        let Some((device, queue)) = test_gpu() else { return };
        let size = (64u32, 64u32);
        let mut atlas = Atlas::new();
        let inst = [solid_rect([0.0, 0.0, size.0 as f32, size.1 as f32], RED_FILL)];
        let target = Offscreen::new(&device, size.0, size.1);

        // 1. Fresh renderer: flushing Frame 1 into a held (unsubmitted, non-dropped) encoder leaves
        //    `Staging::lost()` unchanged, yet Frame 2 must re-stage `[0u8; 16]`.
        let mut fresh = Renderer::new(&device, OFFSCREEN_FORMAT);
        let fresh_lost = fresh.uploads.staging(&device, &queue).lost();
        let fresh_direct = fresh.uploads.stats().direct;
        fresh.prepare(&device, &queue, &mut atlas, &inst, size);
        let mut held_fresh = device.create_command_encoder(&Default::default());
        fresh.flush_uploads(&mut held_fresh);
        let is_direct = fresh.uploads.stats().direct > fresh_direct;
        assert_eq!(fresh.uploads.staging(&device, &queue).lost(), fresh_lost);
        if !is_direct {
            assert!(!fresh.uploads.globals_fallback_zeroed());
            assert!(!fresh.uploads.globals_fallback_confirmed());
        }
        fresh.prepare(&device, &queue, &mut atlas, &inst, size);
        assert_eq!(fresh.uploads.globals_fallback_writes, if is_direct { 1 } else { 2 });
        fresh.submit_uploads();
        drop(held_fresh);

        // 2. Full GPU readback: warm `viewport` + `inst` into VRAM, invalidate & poison the slot,
        //    record Frame 1 into `enc1` (do NOT submit), then prepare/record Frame 2 into `enc2`
        //    and submit `enc2` first while `enc1` is still alive.
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.prepare(&device, &queue, &mut atlas, &inst, size);
        let warm = render_and_read(&device, &queue, &renderer, &target);
        assert_eq!(pixel_at(&warm, size.0, 32, 32), RED_RGBA);
        assert!(renderer.uploads.globals_fallback_confirmed());

        renderer.resend_uploads(&mut atlas);
        poison_fallback_slot(&device, &queue, &renderer.globals);
        assert!(!renderer.uploads.globals_fallback_zeroed());
        let lost_before = renderer.uploads.staging(&device, &queue).lost();
        let direct_before = renderer.uploads.stats().direct;

        // Frame 1: recorded into `enc1`, held unsubmitted.
        renderer.prepare(&device, &queue, &mut atlas, &inst, size);
        assert_eq!(renderer.uploads.globals_fallback_writes, 2);
        let mut enc1 = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc1, &target.view, BLACK_CLEAR);
        let epoch_direct = renderer.uploads.stats().direct > direct_before;
        assert_eq!(renderer.uploads.staging(&device, &queue).lost(), lost_before);
        if !epoch_direct {
            assert!(!renderer.uploads.globals_fallback_zeroed());
            assert!(!renderer.uploads.globals_fallback_confirmed());
        }

        // Frame 2: prepared with unchanged viewport/mode and submitted ahead of `enc1`.
        renderer.prepare(&device, &queue, &mut atlas, &inst, size);
        assert_eq!(renderer.uploads.globals_fallback_writes, if epoch_direct { 2 } else { 3 });
        let mut enc2 = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc2, &target.view, BLACK_CLEAR);
        target.copy(&mut enc2);
        renderer.submit(&queue, enc2);
        let pixels = target.read(&device);
        assert_eq!(
            pixel_at(&pixels, size.0, 32, 32),
            RED_RGBA,
            "Frame 2 submitted ahead of unsubmitted Frame 1 must still zero fallback projection",
        );

        drop(enc1);
    }

    #[test]
    fn steady_state_and_resize_zero_globals_fallback_once_until_resend() {
        let Some((device, queue)) = test_gpu() else { return };
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let mut atlas = Atlas::new();
        let inst = [solid_rect([0.0, 0.0, 64.0, 64.0], RED_FILL)];
        let target = Offscreen::new(&device, 64, 64);

        assert!(!renderer.uploads.globals_fallback_zeroed());
        assert!(!renderer.uploads.globals_fallback_confirmed());
        assert_eq!(renderer.uploads.globals_fallback_writes, 0);

        // Back-to-back prepares without an intervening flush/submit share the pending staged write.
        renderer.prepare(&device, &queue, &mut atlas, &inst, (64, 64));
        assert!(renderer.uploads.globals_fallback_zeroed());
        assert_eq!(renderer.uploads.globals_fallback_writes, 1);

        renderer.prepare(&device, &queue, &mut atlas, &inst, (64, 64));
        assert_eq!(renderer.uploads.globals_fallback_writes, 1);

        // Full draw + submit confirms the write; subsequent steady frames and resizes skip it.
        render_and_read(&device, &queue, &renderer, &target);
        assert!(renderer.uploads.globals_fallback_confirmed());

        renderer.prepare(&device, &queue, &mut atlas, &inst, (64, 64));
        render_and_read(&device, &queue, &renderer, &target);
        assert_eq!(renderer.uploads.globals_fallback_writes, 1);

        let globals_before_resize = renderer.uploads.globals_writes;
        renderer.prepare(&device, &queue, &mut atlas, &inst, (128, 96));
        assert!(renderer.uploads.globals_writes > globals_before_resize);
        assert_eq!(renderer.uploads.globals_fallback_writes, 1);
        renderer.submit_uploads();

        // `resend_uploads` invalidates confirmation; the next prepare re-zeroes and `submit_uploads`
        // confirms it once more.
        renderer.resend_uploads(&mut atlas);
        assert!(!renderer.uploads.globals_fallback_zeroed());
        assert!(!renderer.uploads.globals_fallback_confirmed());
        renderer.prepare(&device, &queue, &mut atlas, &inst, (128, 96));
        assert!(renderer.uploads.globals_fallback_zeroed());
        assert_eq!(renderer.uploads.globals_fallback_writes, 2);
        renderer.submit_uploads();
        assert!(renderer.uploads.globals_fallback_confirmed());

        renderer.prepare(&device, &queue, &mut atlas, &inst, (128, 96));
        assert_eq!(renderer.uploads.globals_fallback_writes, 2);
        renderer.submit_uploads();
    }

    #[test]
    fn scaled_backdrop_crop_composite_zeroes_blit_globals_fallback() {
        let Some((device, queue)) = test_gpu() else { return };
        let size = (64u32, 64u32);
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let mut atlas = Atlas::new();
        let mut images = ImageAtlas::default();
        let target = Offscreen::new(&device, size.0, size.1);
        let scaled = ScaledPaint::from_parts(ScaledPaintParts {
            instances: vec![solid_rect([0.0, 0.0, size.0 as f32, size.1 as f32], RED_FILL)],
            marks: Vec::new(),
            surfaces: Vec::new(),
            size,
            scale: 1.0,
            srgb_blend: false,
            fade_stops: [0.0; 2],
            grayscale_text: true,
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_scroll_fade_blurs: Vec::new(),
            layer_drop_shadows: Vec::new(),
            backdrop_filters: Vec::new(),
            effect_backdrops: Vec::new(),
            backdrop_pad: [8, 8, 8, 8],
        });

        recycle_dirty_globals_buffers(&device, &queue, renderer.globals.size());
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut noop = |_phase: EffectPhase<'_, '_>, _site: &EffectSite<'_>| {};
        renderer.draw_scaled_target_range_with(
            &device,
            &queue,
            &mut encoder,
            &mut images,
            &mut atlas,
            &scaled,
            &target.view,
            OFFSCREEN_FORMAT,
            rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
            scaled.instance_range(),
            &mut noop,
        );
        target.copy(&mut encoder);
        renderer.submit(&queue, encoder);
        let pixels = target.read(&device);
        assert_eq!(
            pixel_at(&pixels, size.0, 32, 32),
            RED_RGBA,
            "scaled backdrop crop composite must zero blit_globals trailing fallback projection",
        );
    }
}
