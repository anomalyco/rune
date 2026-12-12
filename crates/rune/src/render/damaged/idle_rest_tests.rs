#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::pixels::ImageAtlas;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::OFFSCREEN_FORMAT;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::damaged::{KeptDraw, lock};
#[cfg(not(target_arch = "wasm32"))]
use crate::render::{Gpu, Renderer};
#[cfg(not(target_arch = "wasm32"))]
use crate::window::rest::{REST_AFTER, step as step_rest};
#[cfg(not(target_arch = "wasm32"))]
use crate::window::{Rest, RestEffect, RestEvent};
#[cfg(not(target_arch = "wasm32"))]
use crate::{Color, Cx, El, Env, Runtime, el};

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn idle_rest_give_back_releases_current_and_behind_retained_damage_and_keeps_pipelines_warm() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };

    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let accent = match *phase % 3 {
            0 => Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 },
            1 => Color { r: 0.2, g: 0.85, b: 0.3, a: 1.0 },
            _ => Color { r: 0.2, g: 0.4, b: 0.95, a: 1.0 },
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 })
            .child(el().absolute(8.0, 8.0).size(16.0, 16.0).fill(accent))
    }

    let size = (64u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("idle-rest-retained-target"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());
    let images = ImageAtlas::default();
    let mut resident = HashMap::new();

    let draw_armed = |renderer: &mut Renderer, rt: &mut Runtime<u8>, copy_dst: bool| {
        let clear = rt.clear_color();
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.arm_damage_culled(
            &gpu.device,
            &gpu.queue,
            &rt.instances,
            &[[8, 8, 16, 16]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            copy_dst,
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&gpu.queue, enc);
        drawn
    };

    // Prime + allocate with `copy_dst = false` so the blit pipeline is compiled and cached.
    assert_eq!(draw_armed(&mut renderer, &mut rt, false), Ok(KeptDraw::Whole));
    assert!(!renderer.has_retained_damage(), "first priming frame must not allocate");
    assert_eq!(draw_armed(&mut renderer, &mut rt, false), Ok(KeptDraw::Whole));
    assert!(lock(&renderer.damage).retained.is_current(), "second armed frame allocates Current");
    assert!(lock(&renderer.damage).blit.is_some(), "blit pipeline compiled for non-COPY_DST target");
    assert!(renderer.retained_damage_residency().is_some());

    // Drive `window::state::rest` through visible idle rest (`REST_AFTER = 10 s`).
    let t0 = crate::time::now();
    let mut rest = Rest::default();
    assert!(step_rest(&mut rest, RestEvent::Drew { now: t0, low: false }).is_empty());
    assert!(step_rest(&mut rest, RestEvent::Woke { now: t0 + REST_AFTER - Duration::from_millis(1) }).is_empty());
    let effects: Vec<_> = step_rest(&mut rest, RestEvent::Woke { now: t0 + REST_AFTER })
        .into_iter()
        .collect();
    assert_eq!(effects, vec![RestEffect::GiveBackUnused]);
    assert_eq!(rest, Rest::Idle);

    // `give_back(false)` releases `RetainedState::Current` while keeping compiled blit PSOs warm.
    assert!(renderer.give_back(false, &mut resident, &images));
    assert_eq!(renderer.retained_damage_residency(), None);
    assert!(!renderer.has_retained_damage());
    assert!(
        lock(&renderer.damage).blit.is_some(),
        "visible idle give_back(false) must keep blit pipeline warm"
    );

    // Re-prime -> allocate -> mark `Behind` via an unarmed whole draw, then idle-rest again.
    assert_eq!(draw_armed(&mut renderer, &mut rt, false), Ok(KeptDraw::Whole));
    assert!(!renderer.has_retained_damage(), "first frame after idle rest re-primes directly");
    assert_eq!(draw_armed(&mut renderer, &mut rt, false), Ok(KeptDraw::Whole));
    assert!(lock(&renderer.damage).retained.is_current());

    let clear = rt.clear_color();
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &tex_view, clear);
    assert_eq!(renderer.damage_drawn(), Err("not armed"));
    renderer.submit(&gpu.queue, enc);
    assert_eq!(lock(&renderer.damage).retained.behind_frames(), Some(1));

    let t1 = t0 + Duration::from_secs(20);
    assert!(step_rest(&mut rest, RestEvent::Drew { now: t1, low: false }).is_empty());
    let effects: Vec<_> = step_rest(&mut rest, RestEvent::Woke { now: t1 + REST_AFTER })
        .into_iter()
        .collect();
    assert_eq!(effects, vec![RestEffect::GiveBackUnused]);
    assert!(renderer.give_back(false, &mut resident, &images));
    assert_eq!(renderer.retained_damage_residency(), None);
    assert!(
        lock(&renderer.damage).blit.is_some(),
        "releasing Behind on idle rest must still keep blit pipeline warm"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn idle_rest_recovery_renders_pixel_identical_partial_frames_after_give_back_false() {
    let Some(gpu) = Gpu::test_headless() else { return };

    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let swatch = match *phase {
            0 => Color { r: 0.90, g: 0.20, b: 0.20, a: 1.0 },
            1 => Color { r: 0.15, g: 0.85, b: 0.30, a: 1.0 },
            2 => Color { r: 0.20, g: 0.45, b: 0.95, a: 1.0 },
            _ => Color { r: 0.95, g: 0.80, b: 0.15, a: 1.0 },
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.10, g: 0.12, b: 0.15, a: 1.0 })
            .child(
                el().absolute(4.0, 4.0)
                    .size(20.0, 20.0)
                    .fill(Color { r: 0.35, g: 0.35, b: 0.45, a: 1.0 }),
            )
            .child(el().absolute(36.0, 36.0).size(16.0, 16.0).fill(swatch))
    }

    let size = (64u32, 64u32);
    let make_target = |label: &'static str| {
        let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        (tex, view)
    };

    let (tex_partial, view_partial) = make_target("idle-rest-partial");
    let (tex_ref, view_ref) = make_target("idle-rest-reference");
    let rb_partial = rune_staging::Readback::new(&gpu.device, "idle-rest-rb-p", size.0, size.1, 4);
    let rb_ref = rune_staging::Readback::new(&gpu.device, "idle-rest-rb-r", size.0, size.1, 4);

    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut reference = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let images = ImageAtlas::default();
    let mut resident = HashMap::new();

    let render_pair = |phase: u8,
                       rt: &mut Runtime<u8>,
                       renderer: &mut Renderer,
                       reference: &mut Renderer|
     -> (crate::render::Drawn, Vec<u8>, Vec<u8>) {
        rt.update(|s, _| *s = phase);
        rt.frame(0.016);
        let clear = rt.clear_color();

        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.arm_damage_culled(
            &gpu.device,
            &gpu.queue,
            &rt.instances,
            &[[36, 36, 16, 16]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            true,
        );
        let mut enc_p = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc_p, &view_partial, clear);
        let drawn = renderer.damage_drawn();
        rb_partial.copy_from(&mut enc_p, &tex_partial);
        renderer.submit(&gpu.queue, enc_p);

        reference.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        let mut enc_r = gpu.device.create_command_encoder(&Default::default());
        reference.draw(&mut enc_r, &view_ref, clear);
        let _ = reference.damage_drawn();
        rb_ref.copy_from(&mut enc_r, &tex_ref);
        reference.submit(&gpu.queue, enc_r);

        (drawn, rb_partial.read(&gpu.device), rb_ref.read(&gpu.device))
    };

    // Prime -> allocate -> partial draw.
    let (d0, p0, r0) = render_pair(0, &mut rt, &mut renderer, &mut reference);
    assert_eq!(d0, Ok(KeptDraw::Whole));
    assert_eq!(p0, r0);
    let (d1, p1, r1) = render_pair(1, &mut rt, &mut renderer, &mut reference);
    assert_eq!(d1, Ok(KeptDraw::Whole));
    assert_eq!(p1, r1);
    let (d2, p2, r2) = render_pair(2, &mut rt, &mut renderer, &mut reference);
    assert_eq!(d2, Ok(KeptDraw::Partial));
    assert_eq!(p2, r2);

    // Visible idle rest frees `"last frame"`.
    assert!(renderer.give_back(false, &mut resident, &images));
    assert_eq!(renderer.retained_damage_residency(), None);

    // Subsequent priming + allocation + partial frames match whole-frame reference byte-for-byte.
    let (d3, p3, r3) = render_pair(3, &mut rt, &mut renderer, &mut reference);
    assert_eq!(d3, Ok(KeptDraw::Whole));
    assert_eq!(p3, r3, "re-priming frame after idle rest must match whole-frame reference");
    let (d4, p4, r4) = render_pair(1, &mut rt, &mut renderer, &mut reference);
    assert_eq!(d4, Ok(KeptDraw::Whole));
    assert_eq!(p4, r4, "re-allocating catch-up frame after idle rest must match reference");
    let (d5, p5, r5) = render_pair(2, &mut rt, &mut renderer, &mut reference);
    assert_eq!(d5, Ok(KeptDraw::Partial));
    assert_eq!(p5, r5, "resumed partial frame after idle rest must match reference");
}
