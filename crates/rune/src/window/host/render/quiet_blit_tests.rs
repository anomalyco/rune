//! Unit and headless GPU parity tests for the empty-damage unchanged-instances cached blit path.

use super::{EmptyDamageBlitGate, try_draw_empty_damage_blit_core};
use crate::render::{Gpu, KeptDraw, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};
use crate::{Color, Cx, El, Env, Runtime, col, el, text};

fn valid_gate() -> EmptyDamageBlitGate {
    EmptyDamageBlitGate {
        pose_only: false,
        ui_prepared: true,
        has_alpha: false,
        synthetic_present: true,
        has_single_pixel_part: true,
        loop_check_on: false,
        dirty_images_none: true,
        surfaces_empty: true,
        effects_empty: true,
        has_gpu_timer: false,
        extra_layer_passes: 0,
    }
}

#[test]
fn empty_damage_blit_gate_fails_closed_on_every_ineligible_input() {
    assert!(valid_gate().eligible());
    assert!(!EmptyDamageBlitGate { pose_only: true, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { ui_prepared: false, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { has_alpha: true, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { synthetic_present: false, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { has_single_pixel_part: false, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { loop_check_on: true, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { dirty_images_none: false, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { surfaces_empty: false, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { effects_empty: false, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { has_gpu_timer: true, ..valid_gate() }.eligible());
    assert!(!EmptyDamageBlitGate { extra_layer_passes: 1, ..valid_gate() }.eligible());
}

fn demo_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .w_full()
        .h_full()
        .fill(Color::srgb_u8(30, 36, 46))
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .child(el().size(96.0, 28.0).radius(6.0).fill(Color::srgb_u8(62, 143, 224)))
        .child(text("Quiet cached blit").color(Color::srgb_u8(242, 245, 250)))
}

#[test]
fn empty_damage_blit_matches_retained_pixels_with_single_pass_and_fails_closed() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (160u32, 96u32);

    for (copy_dst, expected_passes, expected_draws) in [(false, 1u8, 1u16), (true, 0u8, 0u16)] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut rt = Runtime::new((), demo_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.frame(0.0);
        let clear = rt.clear_color();
        renderer.set_fade_stops(rt.fade_stops());

        let make_target = |label: &'static str, sz: (u32, u32), fmt: rune_gpu::TextureFormat| {
            let mut usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
            if copy_dst {
                usage |= rune_gpu::TextureUsages::COPY_DST;
            }
            let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some(label),
                size: rune_gpu::Extent3d { width: sz.0, height: sz.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: fmt,
                usage,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            (tex, view)
        };

        // Prime (frame 0) and catch up (frame 1) so `RetainedState::Current` holds the scene.
        let mut reference = Vec::new();
        for step in 0..2 {
            let (tex, view) = make_target("seed", size, OFFSCREEN_FORMAT);
            let readback = rune_staging::Readback::new(&gpu.device, "seed-rb", size.0, size.1, 4);
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            renderer.arm_damage_culled(
                &gpu.device,
                &gpu.queue,
                &rt.instances,
                &[[0, 0, 1, 1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                copy_dst,
            );
            // Before `RetainedState::Current` is reached, the fast path MUST fail closed.
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            assert!(
                !try_draw_empty_damage_blit_core(
                    &renderer,
                    &mut enc,
                    &view,
                    OFFSCREEN_FORMAT,
                    OFFSCREEN_FORMAT,
                    size,
                    clear,
                ),
                "step {step} (copy_dst={copy_dst}): non-Current retained state must fail closed",
            );
            assert!(renderer.draw_armed(&mut enc, &view));
            assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
            readback.copy_from(&mut enc, &tex);
            renderer.submit(&gpu.queue, enc);
            reference = readback.read(&gpu.device);
        }

        // Steady unchanged frame: arm synthetic [0, 0, 1, 1] and verify fail-closed mismatches first.
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.arm_damage_culled(
            &gpu.device,
            &gpu.queue,
            &rt.instances,
            &[[0, 0, 1, 1]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            copy_dst,
        );
        {
            let (_, wrong_sz_view) = make_target("wrong-sz", (size.0 / 2, size.1 / 2), OFFSCREEN_FORMAT);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            assert!(!try_draw_empty_damage_blit_core(
                &renderer,
                &mut enc,
                &wrong_sz_view,
                OFFSCREEN_FORMAT,
                OFFSCREEN_FORMAT,
                size,
                clear,
            ));
            let (_, view) = make_target("wrong-fmt", size, OFFSCREEN_FORMAT);
            assert!(!try_draw_empty_damage_blit_core(
                &renderer,
                &mut enc,
                &view,
                OFFSCREEN_FORMAT_LINEAR,
                OFFSCREEN_FORMAT,
                size,
                clear,
            ));
            assert!(!try_draw_empty_damage_blit_core(
                &renderer,
                &mut enc,
                &view,
                OFFSCREEN_FORMAT,
                OFFSCREEN_FORMAT,
                size,
                [1.0, 0.0, 0.0, 1.0],
            ));
        }

        // Exact match takes the single-pass blit (or copy) path with pixel-exact output.
        let (tex, view) = make_target("quiet-blit", size, OFFSCREEN_FORMAT);
        let readback = rune_staging::Readback::new(&gpu.device, "quiet-rb", size.0, size.1, 4);
        renderer.core.reset_frame_draw_stats();
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(
            try_draw_empty_damage_blit_core(
                &renderer,
                &mut enc,
                &view,
                OFFSCREEN_FORMAT,
                OFFSCREEN_FORMAT,
                size,
                clear,
            ),
            "copy_dst={copy_dst}: Current empty-damage frame must take cached blit fast path",
        );
        let stats = renderer.core.take_frame_draw_stats();
        assert_eq!(
            (stats.render_passes, stats.draw_calls),
            (expected_passes, expected_draws),
            "copy_dst={copy_dst}: unexpected pass/draw counts",
        );
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
        readback.copy_from(&mut enc, &tex);
        renderer.submit(&gpu.queue, enc);
        let got = readback.read(&gpu.device);
        assert_eq!(got, reference, "copy_dst={copy_dst}: cached blit pixels must match retained frame exactly");

        // Non-synthetic armed rect (> 1x1) must fail closed even when RetainedState is Current.
        renderer.arm_damage_culled(
            &gpu.device,
            &gpu.queue,
            &rt.instances,
            &[[0, 0, 16, 16]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            copy_dst,
        );
        let (_, view2) = make_target("non-empty", size, OFFSCREEN_FORMAT);
        let mut enc2 = gpu.device.create_command_encoder(&Default::default());
        assert!(
            !try_draw_empty_damage_blit_core(
                &renderer,
                &mut enc2,
                &view2,
                OFFSCREEN_FORMAT,
                OFFSCREEN_FORMAT,
                size,
                clear,
            ),
            "copy_dst={copy_dst}: non-synthetic damage rect must fail closed",
        );
        assert_eq!(renderer.damage_drawn(), Err("drawn by the compositor"));
    }
}

#[test]
fn unfocused_quiet_blit_probe_fails_closed_on_every_ineligible_input() {
    use super::prepare::UnfocusedQuietBlitProbe;

    let valid = UnfocusedQuietBlitProbe {
        whole_none: true,
        compositor_active: false,
        corners_zero: true,
        looped_none: true,
        dirty_images_none: true,
        surfaces_empty: true,
        effects_empty: true,
        loop_check_on: false,
        actively_paced: true,
    };
    assert!(valid.eligible());
    assert!(!UnfocusedQuietBlitProbe { whole_none: false, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { compositor_active: true, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { corners_zero: false, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { looped_none: false, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { dirty_images_none: false, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { surfaces_empty: false, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { effects_empty: false, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { loop_check_on: true, ..valid }.eligible());
    assert!(!UnfocusedQuietBlitProbe { actively_paced: false, ..valid }.eligible());
}

#[test]
fn active_unfocused_synthetic_present_primes_blits_and_releases_on_idle_rest() {
    use super::prepare::{UnfocusedQuietArm, prepare_unfocused_synthetic_quiet_blit};
    use rune_render_core::damaged::retained::UNFOCUSED_RETAINED_RELEASE_AFTER;
    use rune_render_core::damaged::{RetainedDamagePolicy, RetainedState};
    use std::time::Duration;

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let size = (160u32, 96u32);
    let mut rt = Runtime::new((), demo_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let clear = rt.clear_color();

    for (copy_dst, expected_passes, expected_draws) in [(false, 1u8, 1u16), (true, 0u8, 0u16)] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.set_fade_stops(rt.fade_stops());
        // Anchor synthetic timestamps after Renderer::new so prepare_ui's wall-clock
        // maybe_trim_unfocused_resources check does not expire Retained after slow WARP init.
        let t0 = crate::time::now();
        renderer.core.set_window_focused_at(false, t0);
        assert!(renderer.core.is_damage_suppressed_unfocused());

        // Non-synthetic partial damage while unfocused remains suppressed with zero allocation.
        renderer.arm_damage_culled(
            &gpu.device,
            &gpu.queue,
            &rt.instances,
            &[[0, 0, 32, 32]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            copy_dst,
        );
        assert_eq!(renderer.damage_drawn(), Err("unfocused"));
        assert!(!renderer.core.has_retained_damage());

        let make_target = |label: &'static str| {
            let mut usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
            if copy_dst {
                usage |= rune_gpu::TextureUsages::COPY_DST;
            }
            let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some(label),
                size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            (tex, view)
        };

        // Frame 1 (active unfocused synthetic present): primes directly without allocating.
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                copy_dst,
                t1,
            ),
            UnfocusedQuietArm::ArmedDirectly,
        );
        assert!(!renderer.core.has_retained_damage());
        let (_, view1) = make_target("unfocused-prime-1");
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        let mut enc1 = gpu.device.create_command_encoder(&Default::default());
        assert!(!try_draw_empty_damage_blit_core(
            &renderer,
            &mut enc1,
            &view1,
            OFFSCREEN_FORMAT,
            OFFSCREEN_FORMAT,
            size,
            clear,
        ));
        assert!(renderer.draw_armed(&mut enc1, &view1));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc1);
        assert!(matches!(renderer.core.lock_damage().retained, RetainedState::PrimedUnfocused { .. }));

        // If >= 2 s elapses before Frame 2, stale PrimedUnfocused re-primes without allocating.
        let t_reprime = crate::time::now().max(t1 + UNFOCUSED_RETAINED_RELEASE_AFTER);
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                copy_dst,
                t_reprime,
            ),
            UnfocusedQuietArm::ArmedDirectly,
        );
        assert!(!renderer.core.has_retained_damage());
        let (_, view1b) = make_target("unfocused-reprime");
        let mut enc1b = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_armed(&mut enc1b, &view1b));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc1b);

        // Frame 2 (within 2 s): allocates Retained -> Behind -> Current.
        let t2 = t_reprime + Duration::from_millis(16);
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                copy_dst,
                t2,
            ),
            UnfocusedQuietArm::ArmedDirectly,
        );
        assert!(renderer.core.has_retained_damage());
        let (_, view2) = make_target("unfocused-prime-2");
        let mut enc2 = gpu.device.create_command_encoder(&Default::default());
        assert!(!try_draw_empty_damage_blit_core(
            &renderer,
            &mut enc2,
            &view2,
            OFFSCREEN_FORMAT,
            OFFSCREEN_FORMAT,
            size,
            clear,
        ));
        assert!(renderer.draw_armed(&mut enc2, &view2));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc2);
        assert!(renderer.core.lock_damage().retained.is_current());

        // Frame 3+ across > 2 s of sustained active unfocused quiet frames: refreshes unfocused
        // clock and takes the single-pass cached blit path every frame.
        let mut last_active = t2;
        for step in 1..=4u64 {
            last_active = t2 + Duration::from_millis(step * 600);
            assert_eq!(
                prepare_unfocused_synthetic_quiet_blit(
                    &renderer,
                    &gpu.device,
                    &[[0, 0, 1, 1]],
                    clear,
                    size,
                    OFFSCREEN_FORMAT,
                    copy_dst,
                    last_active,
                ),
                UnfocusedQuietArm::NotApplicable,
            );
            renderer.arm_damage_culled_with_synthetic(
                &gpu.device,
                &gpu.queue,
                &rt.instances,
                &[[0, 0, 1, 1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                copy_dst,
                true,
            );
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            let (_, view_q) = make_target("unfocused-quiet-blit");
            renderer.core.reset_frame_draw_stats();
            let mut enc_q = gpu.device.create_command_encoder(&Default::default());
            assert!(
                try_draw_empty_damage_blit_core(
                    &renderer,
                    &mut enc_q,
                    &view_q,
                    OFFSCREEN_FORMAT,
                    OFFSCREEN_FORMAT,
                    size,
                    clear,
                ),
                "copy_dst={copy_dst} step={step}: active unfocused quiet frame must take cached blit"
            );
            let stats = renderer.core.take_frame_draw_stats();
            assert_eq!((stats.render_passes, stats.draw_calls), (expected_passes, expected_draws));
            assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
            renderer.submit(&gpu.queue, enc_q);
        }

        // Stopping active pacing for < 2 s keeps Retained; >= 2 s idle releases it to ColdUnfocused.
        assert!(!renderer.core.trim_unfocused_resources(
            last_active + UNFOCUSED_RETAINED_RELEASE_AFTER - Duration::from_millis(1),
        ));
        assert!(renderer.core.has_retained_damage());
        assert!(renderer.core.trim_unfocused_resources(
            last_active + UNFOCUSED_RETAINED_RELEASE_AFTER,
        ));
        assert!(!renderer.core.has_retained_damage());
        assert!(matches!(renderer.core.lock_damage().retained, RetainedState::ColdUnfocused { .. }));

        // Apple TBDR size cap (> 8 MiB) still rejects unfocused quiet blits without allocating.
        renderer.core.lock_damage().policy = RetainedDamagePolicy::AppleTbdr;
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                (5120, 2696),
                OFFSCREEN_FORMAT,
                copy_dst,
                last_active + Duration::from_secs(5),
            ),
            UnfocusedQuietArm::Rejected("apple tbdr size"),
        );
        assert!(!renderer.core.has_retained_damage());

        // Apple TBDR within 8 MiB (e.g. 1800x1100 = 7.55 MiB) primes in 2 frames for
        // synthetic_present just like focused RetainedState::arm.
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                (1800, 1100),
                OFFSCREEN_FORMAT,
                copy_dst,
                last_active + Duration::from_secs(6),
            ),
            UnfocusedQuietArm::ArmedDirectly,
        );
        assert!(!renderer.core.has_retained_damage());

        // Mobile TBDR > 8 MiB (e.g. 2048x1280 = 10 MiB) must NOT bypass TBDR's 8-frame admission
        // gate on unfocused synthetic presents, while <= 8 MiB still primes cleanly.
        renderer.core.lock_damage().policy = RetainedDamagePolicy::MobileTbdr;
        renderer.core.set_window_focused_at(false, last_active + Duration::from_secs(7));
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                (2048, 1280),
                OFFSCREEN_FORMAT,
                copy_dst,
                last_active + Duration::from_secs(7),
            ),
            UnfocusedQuietArm::Rejected("unfocused"),
        );
        assert!(!renderer.core.has_retained_damage());
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                copy_dst,
                last_active + Duration::from_secs(7),
            ),
            UnfocusedQuietArm::ArmedDirectly,
        );
    }
}

#[test]
fn unchanged_present_blit_matches_retained_pixels_and_fails_closed_when_armed_or_mismatched() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (160u32, 96u32);

    for (copy_dst, expected_passes, expected_draws) in [(false, 1u8, 1u16), (true, 0u8, 0u16)] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut rt = Runtime::new((), demo_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.frame(0.0);
        let clear = rt.clear_color();
        renderer.set_fade_stops(rt.fade_stops());

        let make_target = |label: &'static str, sz: (u32, u32)| {
            let mut usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
            if copy_dst { usage |= rune_gpu::TextureUsages::COPY_DST; }
            let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some(label),
                size: rune_gpu::Extent3d { width: sz.0, height: sz.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            (tex, view)
        };

        // Prime (frame 0) and catch up (frame 1) so `RetainedState::Current` holds the scene.
        let mut reference = Vec::new();
        for _ in 0..2 {
            let (tex, view) = make_target("seed", size);
            let readback = rune_staging::Readback::new(&gpu.device, "seed-rb", size.0, size.1, 4);
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            renderer.arm_damage_culled(
                &gpu.device, &gpu.queue, &rt.instances, &[[0, 0, 1, 1]], clear, size, OFFSCREEN_FORMAT, copy_dst,
            );
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            assert!(renderer.draw_armed(&mut enc, &view));
            readback.copy_from(&mut enc, &tex);
            renderer.submit(&gpu.queue, enc);
            reference = readback.read(&gpu.device);
        }

        // Now `d.armed` is empty and `d.retained` is Current -> UnchangedPresentBlit is ready.
        let (dst_tex, dst_view) = make_target("unchanged-blit", size);
        assert!(super::retained_ready_for_unchanged_blit(
            &renderer, &dst_tex, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, size, clear, crate::time::now(),
        ));
        assert!(!super::retained_ready_for_unchanged_blit(
            &renderer, &dst_tex, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, size, [1.0, 0.0, 0.0, 1.0], crate::time::now(),
        ));
        assert!(!super::retained_ready_for_unchanged_blit(
            &renderer, &dst_tex, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, (size.0 + 1, size.1), clear, crate::time::now(),
        ));

        let readback = rune_staging::Readback::new(&gpu.device, "blit-rb", size.0, size.1, 4);
        renderer.core.reset_frame_draw_stats();
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(
            super::try_draw_unchanged_present_blit_core(
                &renderer, &mut enc, &dst_view, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, size, clear,
            ),
            "UnchangedPresentBlit must succeed for copy_dst={copy_dst}"
        );
        let stats = renderer.core.take_frame_draw_stats();
        assert_eq!((stats.render_passes, stats.draw_calls), (expected_passes, expected_draws));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
        readback.copy_from(&mut enc, &dst_tex);
        renderer.submit(&gpu.queue, enc);
        assert_eq!(readback.read(&gpu.device), reference, "UnchangedPresentBlit pixels must match retained frame");

        // Non-empty `d.armed` must fail closed on UnchangedPresentBlit.
        renderer.arm_damage_culled(
            &gpu.device, &gpu.queue, &rt.instances, &[[0, 0, 16, 16]], clear, size, OFFSCREEN_FORMAT, copy_dst,
        );
        let (dst2, view2) = make_target("armed-reject", size);
        assert!(!super::retained_ready_for_unchanged_blit(
            &renderer, &dst2, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, size, clear, crate::time::now(),
        ));
        let mut enc2 = gpu.device.create_command_encoder(&Default::default());
        assert!(!super::try_draw_unchanged_present_blit_core(
            &renderer, &mut enc2, &view2, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, size, clear,
        ));
        // Independent GPU baseline proof rejects mismatched target format or stale paint baseline.
        assert!(!super::ui_baseline_ready_for_unchanged_draw(
            rt.core(), &renderer, rune_gpu::TextureFormat::Rgba8Unorm,
        ));
    }
}

#[test]
fn unchanged_present_blit_fallback_clears_synthetic_part_and_presents_whole() {
    let mut part = Some(super::damage::RectList::single([0, 0, 1, 1]));
    let mut synthetic_present = true;
    super::quiet_blit::reset_unchanged_blit_fallback_present(&mut part, &mut synthetic_present);
    assert!(part.is_none());
    assert!(!synthetic_present);
    let mut present_rect = None;
    for drawn in [
        Ok(KeptDraw::Partial),
        Ok(KeptDraw::PartialWholePresent),
        Ok(KeptDraw::Whole),
        Err("effect"),
    ] {
        match (drawn, part.take()) {
            (Ok(KeptDraw::Partial), p) => present_rect = p,
            (Err(_), Some(p)) => present_rect = Some(p),
            (Ok(KeptDraw::PartialWholePresent | KeptDraw::Whole) | Err(_), _) => {}
        }
        assert!(present_rect.is_none(), "stale {drawn:?} must not populate present_rect after fallback");
    }
}

#[test]
fn partial_whole_present_drops_present_rect_without_kept_behind_telemetry() {
    let rect = [0, 0, 120, 80];
    let part = || Some(super::damage::RectList::single(rect));

    let (present, why) =
        super::resolve_kept_draw_present(Ok(KeptDraw::PartialWholePresent), part(), false, None);
    assert!(
        present.is_none(),
        "Present1 must still present the whole frame"
    );
    assert_eq!(why, Some("whole present"));

    let mut snap = crate::DamageFastPathSnapshot::new().with_producer(1);
    snap.record_frame(100, why);
    assert_eq!(snap.whole_reasons.kept_behind_or_init, 0);
    assert_eq!(snap.whole_reasons.other, 1);

    let (present_whole, why_whole) =
        super::resolve_kept_draw_present(Ok(KeptDraw::Whole), part(), false, None);
    assert!(present_whole.is_none());
    assert_eq!(why_whole, Some("kept behind"));
    snap.record_frame(100, why_whole);
    assert_eq!(snap.whole_reasons.kept_behind_or_init, 1);

    let (present_part, why_part) =
        super::resolve_kept_draw_present(Ok(KeptDraw::Partial), part(), false, None);
    assert_eq!(present_part.as_deref(), Some(&[rect][..]));
    assert_eq!(why_part, None);

    let (present_preserved, why_err) =
        super::resolve_kept_draw_present(Err("effect"), part(), true, None);
    assert_eq!(present_preserved.as_deref(), Some(&[rect][..]));
    assert_eq!(why_err, Some("effect"));

    let (present_unarmed, why_unarmed) = super::resolve_kept_draw_present(
        Ok(KeptDraw::PartialWholePresent),
        None,
        false,
        Some("many changed"),
    );
    assert!(present_unarmed.is_none());
    assert_eq!(why_unarmed, Some("many changed"));
}

#[test]
fn unfocused_partial_cadence_probe_fails_closed_on_every_ineligible_input() {
    use super::prepare::UnfocusedPartialCadenceProbe;

    let valid = UnfocusedPartialCadenceProbe {
        whole_none: true,
        compositor_active: false,
        visible: true,
        not_rested: true,
    };
    assert!(valid.eligible());
    assert!(!UnfocusedPartialCadenceProbe { whole_none: false, ..valid }.eligible());
    assert!(!UnfocusedPartialCadenceProbe { compositor_active: true, ..valid }.eligible());
    assert!(!UnfocusedPartialCadenceProbe { visible: false, ..valid }.eligible());
    assert!(!UnfocusedPartialCadenceProbe { not_rested: false, ..valid }.eligible());
}

#[test]
fn unfocused_partial_cadence_rearms_cold_renderer_and_preserves_quiet_blit_lease() {
    use super::prepare::{
        UnfocusedQuietArm, prepare_unfocused_partial_cadence,
        prepare_unfocused_synthetic_quiet_blit,
    };
    use rune_render_core::damaged::retained::{
        UNFOCUSED_RETAINED_RELEASE_AFTER, UnfocusedCadence,
    };
    use rune_render_core::damaged::{RetainedDamagePolicy, RetainedState};
    use std::time::Duration;

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let size = (160u32, 96u32);
    let mut rt = Runtime::new((), demo_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let clear = rt.clear_color();
    let t0 = crate::time::now();
    let rect = [[0u32, 0, 32, 32]];

    for copy_dst in [false, true] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.set_fade_stops(rt.fade_stops());
        renderer.core.set_window_focused_at(false, t0);
        assert!(renderer.core.is_damage_suppressed_unfocused());

        let make_target = |label: &'static str| {
            let mut usage =
                rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
            if copy_dst {
                usage |= rune_gpu::TextureUsages::COPY_DST;
            }
            let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some(label),
                size: rune_gpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            (tex, view)
        };

        // Empty damage and slow 500 ms caret-blink frames stay cold with zero allocation.
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(
            prepare_unfocused_partial_cadence(
                &renderer, &gpu.device, &[], clear, size, OFFSCREEN_FORMAT, copy_dst, t1,
            ),
            UnfocusedQuietArm::Rejected("unfocused"),
        );
        for t in [t1, t1 + Duration::from_millis(500)] {
            assert_eq!(
                prepare_unfocused_partial_cadence(
                    &renderer, &gpu.device, &rect, clear, size, OFFSCREEN_FORMAT, copy_dst, t,
                ),
                UnfocusedQuietArm::Rejected("unfocused"),
            );
            assert_eq!(renderer.damage_drawn(), Err("unfocused"));
            assert!(!renderer.core.has_retained_damage());
        }
        assert!(matches!(
            renderer.core.lock_damage().retained,
            RetainedState::UnfocusedCadence(UnfocusedCadence::Observed { since, .. }) if since == t0
        ));

        // Frame 2 (100 ms gap): primes directly without allocating.
        let t2 = t1 + Duration::from_millis(600);
        assert_eq!(
            prepare_unfocused_partial_cadence(
                &renderer, &gpu.device, &rect, clear, size, OFFSCREEN_FORMAT, copy_dst, t2,
            ),
            UnfocusedQuietArm::ArmedDirectly,
        );
        assert!(!renderer.core.has_retained_damage());
        let (_, view2) = make_target("cadence-prime");
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        let mut enc2 = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_armed(&mut enc2, &view2));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc2);

        // Frame 3 (100 ms gap): allocates and installs `Behind` with `cadence_keep_until = t3 + 2 s`.
        let t3 = t2 + Duration::from_millis(100);
        assert_eq!(
            prepare_unfocused_partial_cadence(
                &renderer, &gpu.device, &rect, clear, size, OFFSCREEN_FORMAT, copy_dst, t3,
            ),
            UnfocusedQuietArm::ArmedDirectly,
        );
        assert!(renderer.core.has_retained_damage());
        let (_, view3) = make_target("cadence-alloc");
        let mut enc3 = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_armed(&mut enc3, &view3));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc3);
        assert!(renderer.core.lock_damage().retained.is_current());
        assert!(!renderer.core.is_damage_suppressed_unfocused());
        assert!(renderer.core.is_damage_sustained_unfocused_at(t3));

        // Cadence lease keeps retained damage alive until 2 s idle, then drops to `ColdUnfocused`.
        assert!(!renderer.core.trim_unfocused_resources(
            t3 + UNFOCUSED_RETAINED_RELEASE_AFTER - Duration::from_millis(1),
        ));
        // Synthetic quiet-blit probe respects active `cadence_keep_until` past `t0 + 2 s` without
        // evicting the live `Current` texture or resetting `unfocused_since`.
        let quiet_at = t3 + Duration::from_millis(500);
        assert_eq!(
            prepare_unfocused_synthetic_quiet_blit(
                &renderer,
                &gpu.device,
                &[[0, 0, 1, 1]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                copy_dst,
                quiet_at,
            ),
            UnfocusedQuietArm::NotApplicable,
        );
        assert!(matches!(
            renderer.core.lock_damage().retained,
            RetainedState::Current {
                unfocused_since,
                cadence_keep_until,
                ..
            } if unfocused_since == Some(t0)
                && cadence_keep_until == Some(quiet_at + UNFOCUSED_RETAINED_RELEASE_AFTER)
        ));
        assert!(renderer.core.is_damage_sustained_unfocused_at(quiet_at));

        // Subsequent partial frame now renders `KeptDraw::Partial`, and 2 s idle after `quiet_at`
        // releases retained damage cleanly while preserving `unfocused_since == t0`.
        renderer.arm_damage_culled_with_synthetic(
            &gpu.device, &gpu.queue, &rt.instances, &rect, clear, size, OFFSCREEN_FORMAT, copy_dst, false,
        );
        let (_, view4) = make_target("cadence-partial");
        let mut enc4 = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_armed(&mut enc4, &view4));
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
        renderer.submit(&gpu.queue, enc4);
        assert!(renderer.core.trim_unfocused_resources(quiet_at + UNFOCUSED_RETAINED_RELEASE_AFTER));
        assert!(!renderer.core.has_retained_damage());
        assert!(matches!(
            renderer.core.lock_damage().retained,
            RetainedState::ColdUnfocused { since } if since == t0
        ));

        // Apple TBDR and Mobile TBDR > 8 MiB remain rejected with zero allocation.
        renderer.core.lock_damage().policy = RetainedDamagePolicy::AppleTbdr;
        assert_eq!(
            prepare_unfocused_partial_cadence(
                &renderer, &gpu.device, &rect, clear, (5120, 2696), OFFSCREEN_FORMAT, copy_dst, t3,
            ),
            UnfocusedQuietArm::Rejected("apple tbdr size"),
        );
        renderer.core.lock_damage().policy = RetainedDamagePolicy::MobileTbdr;
        assert_eq!(
            prepare_unfocused_partial_cadence(
                &renderer, &gpu.device, &rect, clear, (2048, 1280), OFFSCREEN_FORMAT, copy_dst, t3,
            ),
            UnfocusedQuietArm::Rejected("unfocused"),
        );
        assert!(!renderer.core.has_retained_damage());
    }
}
