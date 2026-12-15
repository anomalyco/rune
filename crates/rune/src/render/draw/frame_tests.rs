//! GPU regression tests for `draw_with_backdrop_load`, `draw_over_with_backdrop`, and disarming
//! retained partial-damage state on `LoadOp::Load` entry points.

use super::*;
use crate::{Color, Cx, El, Env, Runtime, effect, el};

fn red_blue_stripes(size: (u32, u32)) -> Vec<u8> {
    let mut bytes = vec![0u8; (size.0 * size.1 * 4) as usize];
    for y in 0..size.1 {
        for x in 0..size.0 {
            let i = ((y * size.0 + x) * 4) as usize;
            let px = if (x / 4) % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            bytes[i..i + 4].copy_from_slice(&px);
        }
    }
    bytes
}

fn solid_rgba(size: (u32, u32), rgba: [u8; 4]) -> Vec<u8> {
    let mut bytes = vec![0u8; (size.0 * size.1 * 4) as usize];
    for chunk in bytes.chunks_exact_mut(4) {
        chunk.copy_from_slice(&rgba);
    }
    bytes
}

fn seeded_target(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    size: (u32, u32),
    rgba: &[u8],
    label: &str,
) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some(label),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        rgba,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * 4),
            rows_per_image: Some(size.1),
        },
        rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
    );
    let view = tex.create_view(&Default::default());
    (tex, view)
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn channel_spread(rgba: &[u8], width: u32, y: u32, x0: u32, x1: u32, ch: usize) -> u8 {
    let (mut lo, mut hi) = (255u8, 0u8);
    for x in x0..x1 {
        let v = rgba[((y * width + x) * 4) as usize + ch];
        lo = lo.min(v);
        hi = hi.max(v);
    }
    hi.saturating_sub(lo)
}

#[test]
fn gpu_draw_with_backdrop_load_and_draw_over_with_backdrop_preserve_preexisting_target_pixels() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (192u32, 96u32);
    let stripes = red_blue_stripes(size);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(192.0, 96.0)
            .child(
                el().absolute(16.0, 16.0)
                    .size(72.0, 64.0)
                    .backdrop_blur(8.0)
                    .fill(Color::TRANSPARENT),
            )
            .child(effect(1).effect_backdrop(true).absolute(104.0, 16.0).size(72.0, 64.0))
    }

    let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(false, 1.0));
    rt.set_srgb_blend(true);
    rt.set_transparent(true);
    rt.frame(0.0);

    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.set_srgb_blend(true);
    let core = rt.core_mut();
    renderer.set_fade_stops(core.fade_stops());
    renderer.set_backdrop_filters(core.backdrop_filters());
    renderer.prepare_ui(device, queue, &mut core.text.atlas, &core.instances, size);

    for use_over_helper in [false, true] {
        let label = if use_over_helper {
            "draw_over_with_backdrop"
        } else {
            "draw_with_backdrop_load(LoadOp::Load)"
        };
        let (target, view) = seeded_target(device, queue, size, &stripes, label);
        let target_rb = rune_staging::Readback::new(device, "frame target readback", size.0, size.1, 4);
        let backdrop_rb = rune_staging::Readback::new(device, "frame backdrop readback", size.0, size.1, 4);
        let mut backdrop_calls = 0usize;
        let mut draw_calls = 0usize;
        let mut enc = device.create_command_encoder(&Default::default());
        let mut hook = |phase: EffectPhase<'_, '_>, site: &EffectSite<'_>| match phase {
            EffectPhase::Backdrop(encoder) => {
                backdrop_calls += 1;
                let bd = site.backdrop.expect("effect_backdrop(true) must receive backdrop view");
                backdrop_rb.copy_from(encoder, bd.texture());
            }
            EffectPhase::Draw(_) => {
                draw_calls += 1;
                assert!(site.backdrop.is_some(), "{label}: draw phase must expose backdrop view");
            }
        };
        if use_over_helper {
            renderer.draw_over_with_backdrop(&mut enc, &view, &mut hook);
        } else {
            renderer.draw_with_backdrop_load(&mut enc, &view, rune_gpu::LoadOp::Load, &mut hook);
        }
        target_rb.copy_from(&mut enc, &target);
        renderer.submit(queue, enc);

        assert_eq!(backdrop_calls, 1, "{label}: expected one EffectPhase::Backdrop callback");
        assert_eq!(draw_calls, 1, "{label}: expected one EffectPhase::Draw callback");
        let target_px = target_rb.read(device);
        let backdrop_px = backdrop_rb.read(device);

        // Untouched corners keep the exact pre-existing red/blue stripe pixels.
        assert_eq!(pixel_at(&target_px, size.0, 1, 4), [255, 0, 0, 255], "{label}: top-left red");
        assert_eq!(pixel_at(&target_px, size.0, 5, 4), [0, 0, 255, 255], "{label}: top-left blue");
        assert_eq!(pixel_at(&target_px, size.0, 185, 92), [255, 0, 0, 255], "{label}: bottom-right red");
        assert_eq!(pixel_at(&target_px, size.0, 189, 92), [0, 0, 255, 255], "{label}: bottom-right blue");

        // Backdrop blur sampled and blurred the pre-existing red/blue stripes instead of clearing.
        let blur_mid = pixel_at(&target_px, size.0, 52, 48);
        let r_spread = channel_spread(&target_px, size.0, 48, 32, 72, 0);
        assert!(
            r_spread <= 8,
            "{label}: blurred stripes must smooth high-contrast red/blue spread (spread={r_spread})",
        );
        assert!(
            blur_mid[0] >= 80 && blur_mid[0] <= 220 && blur_mid[2] >= 80 && blur_mid[2] <= 220 && blur_mid[1] <= 8,
            "{label}: blurred region must blend pre-existing red+blue stripes, got {blur_mid:?}",
        );

        // `El::effect_backdrop(true)` received the pre-existing red/blue stripes in `site.backdrop`.
        assert_eq!(
            pixel_at(&backdrop_px, size.0, 105, 48),
            [255, 0, 0, 255],
            "{label}: effect backdrop must contain pre-existing red stripe",
        );
        assert_eq!(
            pixel_at(&backdrop_px, size.0, 109, 48),
            [0, 0, 255, 255],
            "{label}: effect backdrop must contain pre-existing blue stripe",
        );
    }

    // `LoadOp::Clear` parity: `draw_with_backdrop_load(..., LoadOp::Clear(c), ...)` must match
    // `draw_with_backdrop(..., clear, ...)` pixel-for-pixel and clear pre-existing target stripes.
    let clear = [0.2, 0.4, 0.6, 1.0];
    let clear_color = rune_gpu::Color {
        r: clear[0] as f64,
        g: clear[1] as f64,
        b: clear[2] as f64,
        a: clear[3] as f64,
    };
    let (tex_a, view_a) = seeded_target(device, queue, size, &stripes, "clear parity a");
    let (tex_b, view_b) = seeded_target(device, queue, size, &stripes, "clear parity b");
    let rb_a = rune_staging::Readback::new(device, "clear parity rb a", size.0, size.1, 4);
    let rb_b = rune_staging::Readback::new(device, "clear parity rb b", size.0, size.1, 4);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw_with_backdrop(&mut enc, &view_a, clear, &mut |_, _| {});
    renderer.draw_with_backdrop_load(&mut enc, &view_b, rune_gpu::LoadOp::Clear(clear_color), &mut |_, _| {});
    rb_a.copy_from(&mut enc, &tex_a);
    rb_b.copy_from(&mut enc, &tex_b);
    renderer.submit(queue, enc);
    let px_a = rb_a.read(device);
    let px_b = rb_b.read(device);
    assert_eq!(px_a, px_b, "LoadOp::Clear must match draw_with_backdrop pixel-for-pixel");
    assert_ne!(pixel_at(&px_b, size.0, 1, 4), [255, 0, 0, 255], "LoadOp::Clear must clear pre-existing stripes");
}

#[test]
fn gpu_draw_with_backdrop_load_disarms_retained_damage_instead_of_clobbering_loaded_target() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (128u32, 64u32);
    let red_clear = [1.0, 0.0, 0.0, 1.0];
    let blue_seed = solid_rgba(size, [0, 0, 255, 255]);

    fn badge_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(128.0, 64.0).child(
            el().absolute(48.0, 20.0)
                .size(32.0, 24.0)
                .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
        )
    }

    let mut rt = Runtime::new((), badge_view, (size.0 as f32, size.1 as f32), Env::new(false, 1.0));
    rt.set_transparent(true);
    rt.frame(0.0);

    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.set_retained_damage_policy(damaged::RetainedDamagePolicy::Standard);
    let core = rt.core_mut();
    renderer.prepare_ui(device, queue, &mut core.text.atlas, &core.instances, size);

    // Prime and populate the renderer's `Retained` buffer with a solid red background.
    let whole = [[0, 0, size.0, size.1]];
    for step in 0..2 {
        let (_tex, view) = seeded_target(device, queue, size, &blue_seed, "prime retained");
        renderer.arm_for_compositor(true);
        renderer.arm_damage(device, queue, &whole, red_clear, size, OFFSCREEN_FORMAT, true);
        renderer.effects_unchanged();
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw_with_backdrop(&mut enc, &view, red_clear, &mut |_, _| {});
        assert_eq!(
            renderer.damage_drawn(),
            Ok(KeptDraw::Whole),
            "prime step {step} must bring retained buffer current",
        );
        renderer.submit(queue, enc);
    }

    // All non-clear entry points (`LoadOp::Load`, `LoadOp::DontCare`, `draw_over_with`, and
    // `draw_over`) must disarm armed partial damage instead of running the retained fast path,
    // while still claiming active GPU timestamp writes when a timer slot is armed.
    #[derive(Clone, Copy)]
    enum DisarmCase {
        BackdropLoad,
        BackdropDontCare,
        DrawOverWith,
        DrawOver,
    }
    let cases = [
        (DisarmCase::BackdropLoad, "draw_with_backdrop_load(LoadOp::Load)", true),
        (DisarmCase::BackdropDontCare, "draw_with_backdrop_load(LoadOp::DontCare)", false),
        (DisarmCase::DrawOverWith, "draw_over_with", true),
        (DisarmCase::DrawOver, "draw_over", true),
    ];
    let badge_rect = [[48, 20, 32, 24]];
    for (idx, (case, label, preserves_target)) in cases.into_iter().enumerate() {
        renderer.arm_for_compositor(true);
        renderer.arm_damage(device, queue, &badge_rect, red_clear, size, OFFSCREEN_FORMAT, true);
        renderer.effects_unchanged();
        assert!(renderer.armed(), "{label}: precondition requires armed partial damage");

        let timer_armed = renderer.begin_gpu_timer(device, queue, (idx + 1) as u64, true);
        if timer_armed {
            assert!(
                renderer.active_gpu_post_pass_end_writes().is_none(),
                "{label}: timestamp writes must not be marked before draw",
            );
        }

        let (target, view) = seeded_target(device, queue, size, &blue_seed, label);
        let readback = rune_staging::Readback::new(device, "disarm readback", size.0, size.1, 4);
        let mut enc = device.create_command_encoder(&Default::default());
        match case {
            DisarmCase::BackdropLoad => {
                renderer.draw_with_backdrop_load(
                    &mut enc,
                    &view,
                    rune_gpu::LoadOp::Load,
                    &mut |_, _| {},
                );
            }
            DisarmCase::BackdropDontCare => {
                #[allow(unsafe_code)]
                // SAFETY: test exercises `LoadOp::DontCare` on an initialized target texture.
                let load = rune_gpu::LoadOp::DontCare(unsafe { rune_gpu::LoadOpDontCare::enabled() });
                renderer.draw_with_backdrop_load(&mut enc, &view, load, &mut |_, _| {});
            }
            DisarmCase::DrawOverWith => {
                renderer.draw_over_with(&mut enc, &view, &mut |_, _| {});
            }
            DisarmCase::DrawOver => {
                renderer.draw_over(&mut enc, &view);
            }
        }
        assert!(!renderer.armed(), "{label}: must disarm pending partial damage");
        assert_eq!(
            renderer.damage_drawn(),
            Err("not armed"),
            "{label}: disarming must skip the retained partial-damage draw path",
        );
        if timer_armed {
            assert!(
                renderer.active_gpu_post_pass_end_writes().is_some(),
                "{label}: must claim active GPU timestamp writes",
            );
            renderer.abort_gpu_timer();
        }
        readback.copy_from(&mut enc, &target);
        renderer.submit(queue, enc);

        let px = readback.read(device);
        if preserves_target {
            assert_eq!(
                pixel_at(&px, size.0, 8, 8),
                [0, 0, 255, 255],
                "{label}: pre-existing blue pixels outside badge must survive instead of being clobbered by retained red",
            );
        }
        assert_eq!(
            pixel_at(&px, size.0, 64, 32),
            [0, 255, 0, 255],
            "{label}: green badge must still draw over the target",
        );
    }
}
