use super::{RestorePath, restore_via_copy, supports_scroll_blit};
use super::super::*;

fn last_restore(renderer: &Renderer) -> Option<RestorePath> {
    lock(&renderer.damage).last_restore.get()
}
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{Color, Cycle, Cx, El, Env, Runtime, el, text};

fn render_copy_dst_target(
    gpu: &Gpu,
    renderer: &mut Renderer,
    rt: &mut Runtime<u8>,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    rects: Option<&[[u32; 4]]>,
    arm_copy_dst: bool,
) -> (Vec<u8>, Drawn, Option<RestorePath>) {
    render_with_view_format(gpu, renderer, rt, size, format, format, rects, arm_copy_dst)
}

#[allow(clippy::too_many_arguments)]
fn render_with_view_format(
    gpu: &Gpu,
    renderer: &mut Renderer,
    rt: &mut Runtime<u8>,
    size: (u32, u32),
    tex_format: rune_gpu::TextureFormat,
    view_format: rune_gpu::TextureFormat,
    rects: Option<&[[u32; 4]]>,
    arm_copy_dst: bool,
) -> (Vec<u8>, Drawn, Option<RestorePath>) {
    let view_formats = if view_format != tex_format { &[view_format][..] } else { &[] };
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("damaged-restore-test-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: tex_format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::COPY_SRC,
        view_formats,
    });
    let view = texture.create_view(&rune_gpu::TextureViewDescriptor {
        format: (view_format != tex_format).then_some(view_format),
        ..Default::default()
    });
    let bpp = tex_format.block_copy_size(None).expect("color format bpp");
    let readback = rune_staging::Readback::new(&gpu.device, "damaged-restore-readback", size.0, size.1, bpp);
    let clear = rt.clear_color();
    renderer.set_fade_stops(rt.fade_stops());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    if let Some(rects) = rects {
        renderer.arm_damage(&gpu.device, &gpu.queue, rects, clear, size, tex_format, arm_copy_dst);
    }
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &view, clear);
    let restore = last_restore(renderer);
    let drawn = renderer.damage_drawn();
    readback.copy_from(&mut encoder, &texture);
    renderer.submit(&gpu.queue, encoder);
    (readback.read(&gpu.device), drawn, restore)
}

#[test]
fn restore_via_copy_disables_blit_encoder_on_metal_only() {
    use rune_gpu::{Backend, TextureUsages as U};

    let full_surface = U::RENDER_ATTACHMENT | U::COPY_SRC | U::COPY_DST | U::TEXTURE_BINDING;
    let copy_only = U::RENDER_ATTACHMENT | U::COPY_DST;
    let no_copy = U::RENDER_ATTACHMENT | U::COPY_SRC;

    // Metal must always restore via the fullscreen Blit render pipeline (#4136) so Apple Silicon's
    // AGX driver does not reserve its per-process blit-encoder memory pool.
    for usage in [U::empty(), no_copy, copy_only, full_surface, U::all()] {
        assert!(
            !restore_via_copy(usage, Backend::Metal),
            "Metal must never choose copy_texture_to_texture (usage={usage:?})",
        );
    }

    // All other backends preserve the existing COPY_DST check.
    for backend in [Backend::Dx12, Backend::Vulkan, Backend::Gl, Backend::BrowserWebGpu, Backend::Noop] {
        assert!(!restore_via_copy(U::empty(), backend), "{backend:?} without COPY_DST");
        assert!(!restore_via_copy(no_copy, backend), "{backend:?} without COPY_DST");
        assert!(restore_via_copy(copy_only, backend), "{backend:?} with COPY_DST");
        assert!(restore_via_copy(full_surface, backend), "{backend:?} with full surface usage");
    }
}

#[test]
fn supports_scroll_blit_matrix_across_backends_usages_base_vertex_and_formats() {
    use rune_gpu::{Backend, TextureFormat as F, TextureUsages as U};

    let usages = [
        U::empty(),
        U::RENDER_ATTACHMENT | U::COPY_SRC,
        U::RENDER_ATTACHMENT | U::COPY_DST,
        U::RENDER_ATTACHMENT | U::COPY_SRC | U::COPY_DST | U::TEXTURE_BINDING,
    ];
    let float_formats = [
        F::Rgba8Unorm,
        F::Rgba8UnormSrgb,
        F::Bgra8Unorm,
        F::Bgra8UnormSrgb,
        F::Rgba16Float,
        F::Rgb10a2Unorm,
    ];
    let non_float_formats = [F::Rgba8Uint, F::Rgba8Sint, F::Depth32Float, F::Stencil8];
    let backends = [
        Backend::Metal,
        Backend::Dx12,
        Backend::Vulkan,
        Backend::Gl,
        Backend::BrowserWebGpu,
        Backend::Noop,
    ];

    // Metal keeps restore_via_copy = false unconditionally while enabling render-pass ScrollBlit
    // whenever BASE_VERTEX (non-zero first_instance) and a float-sampleable view_format hold.
    for usage in usages {
        assert!(!restore_via_copy(usage, Backend::Metal));
        for fmt in float_formats {
            assert!(
                supports_scroll_blit(usage, Backend::Metal, true, fmt),
                "Metal with BASE_VERTEX + {fmt:?} (usage={usage:?}) must support ScrollBlit",
            );
            assert!(
                !supports_scroll_blit(usage, Backend::Metal, false, fmt),
                "Metal without BASE_VERTEX must fail closed for ScrollBlit ({fmt:?})",
            );
        }
        for fmt in non_float_formats {
            assert!(
                !supports_scroll_blit(usage, Backend::Metal, true, fmt),
                "Metal non-float {fmt:?} must fail closed for render-pass ScrollBlit",
            );
            assert!(
                !supports_scroll_blit(usage, Backend::Metal, false, fmt),
                "Metal non-float {fmt:?} without BASE_VERTEX must fail closed",
            );
        }
    }

    // Non-Metal backends allow COPY_DST copy-path unconditionally, and allow non-COPY_DST targets
    // (e.g. WebGPU/render-pass surfaces) only when BASE_VERTEX and float-sampleable format hold.
    for backend in backends.into_iter().filter(|&b| b != Backend::Metal) {
        for usage in usages {
            let can_copy = restore_via_copy(usage, backend);
            for first_instance in [false, true] {
                for fmt in float_formats {
                    assert_eq!(
                        supports_scroll_blit(usage, backend, first_instance, fmt),
                        can_copy || first_instance,
                        "{backend:?} usage={usage:?} first_instance={first_instance} fmt={fmt:?}",
                    );
                }
                for fmt in non_float_formats {
                    assert_eq!(
                        supports_scroll_blit(usage, backend, first_instance, fmt),
                        can_copy,
                        "{backend:?} non-float {fmt:?} usage={usage:?} first_instance={first_instance}",
                    );
                }
            }
        }
    }
}

#[test]
fn blit_request_is_honored_even_when_target_texture_has_copy_dst() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (128u32, 64u32);
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let left = if *phase == 0 {
            Color { r: 0.85, g: 0.2, b: 0.15, a: 1.0 }
        } else {
            Color { r: 0.15, g: 0.85, b: 0.25, a: 1.0 }
        };
        let right = if *phase == 0 {
            Color { r: 0.2, g: 0.35, b: 0.9, a: 1.0 }
        } else {
            Color { r: 1.25, g: -0.1, b: 0.6, a: 1.0 }
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.125, g: 0.125, b: 0.1875, a: 1.0 })
            .child(el().absolute(8.0, 12.0).size(36.0, 36.0).fill(left))
            .child(el().absolute(76.0, 12.0).size(36.0, 36.0).fill(right))
    }

    let cases = [
        (OFFSCREEN_FORMAT, true),
        (OFFSCREEN_FORMAT_LINEAR, false),
        (rune_gpu::TextureFormat::Rgba16Float, false),
    ];

    for (format, srgb_blend) in cases {
        let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.core_mut().set_srgb_blend(srgb_blend);
        rt.frame(0.0);

        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_retained_damage_policy(RetainedDamagePolicy::Standard);
        renderer.set_srgb_blend(srgb_blend);

        // Target has COPY_DST (like CAMetalDrawable on macOS), but arm passes copy_dst = false.
        // First armed frame primes directly without allocating retained texture; second allocates & blits.
        let (_, d0, r0) = render_copy_dst_target(
            &gpu, &mut renderer, &mut rt, size, format, Some(&[[72, 8, 44, 44]]), false,
        );
        assert_eq!(d0, Ok(KeptDraw::Whole), "{format:?}: first armed frame primes direct");
        assert_eq!(r0, None, "{format:?}: priming frame draws directly without restore");
        let (frame1, d1, r1) = render_copy_dst_target(
            &gpu, &mut renderer, &mut rt, size, format, Some(&[[72, 8, 44, 44]]), false,
        );
        assert_eq!(d1, Ok(KeptDraw::Whole), "{format:?}: second frame allocates and catches up whole");
        assert_eq!(r1, Some(RestorePath::Blit), "{format:?}: whole catch-up must use Blit, not Copy");

        let mut fresh_rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        fresh_rt.core_mut().set_srgb_blend(srgb_blend);
        fresh_rt.frame(0.0);
        let mut fresh_renderer = Renderer::new(&gpu.device, format);
        fresh_renderer.set_srgb_blend(srgb_blend);
        let (fresh1, _, _) = render_copy_dst_target(&gpu, &mut fresh_renderer, &mut fresh_rt, size, format, None, false);
        assert_eq!(frame1, fresh1, "{format:?}: blit catch-up matches fresh render byte-for-byte");

        // Update both boxes, arm only the right box: partial update must keep Blit path and clip.
        rt.update(|p, tx| {
            *p = 1;
            tx.instant();
        });
        rt.frame(0.0);
        let (frame2, d2, r2) = render_copy_dst_target(
            &gpu, &mut renderer, &mut rt, size, format, Some(&[[72, 8, 44, 44]]), false,
        );
        assert_eq!(d2, Ok(KeptDraw::Partial), "{format:?}: second frame redraws partially");
        assert_eq!(r2, Some(RestorePath::Blit), "{format:?}: partial frame must use Blit, not Copy");

        let bpp = format.block_copy_size(None).unwrap() as usize;
        let px_at = |x: u32, y: u32| {
            let at = (y * size.0 + x) as usize * bpp;
            at..at + bpp
        };
        assert_eq!(&frame2[px_at(24, 28)], &frame1[px_at(24, 28)], "{format:?}: left box stays untouched");
        assert_ne!(&frame2[px_at(94, 28)], &frame1[px_at(94, 28)], "{format:?}: right box updates");

        // Arm both boxes so retained matches a fresh phase-1 render byte-for-byte (including
        // extended-range out-of-gamut Rgba16Float channels without clamping).
        let (frame3, d3, r3) = render_copy_dst_target(
            &gpu, &mut renderer, &mut rt, size, format, Some(&[[4, 8, 44, 44], [72, 8, 44, 44]]), false,
        );
        assert_eq!(d3, Ok(KeptDraw::Partial));
        assert_eq!(r3, Some(RestorePath::Blit));

        fresh_rt.update(|p, tx| {
            *p = 1;
            tx.instant();
        });
        fresh_rt.frame(0.0);
        let (fresh2, _, _) = render_copy_dst_target(&gpu, &mut fresh_renderer, &mut fresh_rt, size, format, None, false);
        assert_eq!(frame3, fresh2, "{format:?}: partial blit update matches fresh render byte-for-byte");
    }
}

#[test]
fn mixed_srgb_texture_and_unorm_view_blits_exact_pixels() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (96u32, 48u32);
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let fg = if *phase == 0 {
            Color { r: 0.72, g: 0.34, b: 0.56, a: 1.0 }
        } else {
            Color { r: 0.22, g: 0.78, b: 0.44, a: 1.0 }
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.16, g: 0.18, b: 0.22, a: 1.0 })
            .child(el().absolute(12.0, 10.0).size(40.0, 28.0).fill(fg))
    }

    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    let (_, d0, r0) = render_with_view_format(
        &gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT, Some(&[[8, 6, 48, 36]]), false,
    );
    assert_eq!(d0, Ok(KeptDraw::Whole));
    assert_eq!(r0, None);
    let (f1, d1, r1) = render_with_view_format(
        &gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT, Some(&[[8, 6, 48, 36]]), false,
    );
    assert_eq!(d1, Ok(KeptDraw::Whole));
    assert_eq!(r1, Some(RestorePath::Blit));

    rt.update(|p, tx| {
        *p = 1;
        tx.instant();
    });
    rt.frame(0.0);
    let (f2, d2, r2) = render_with_view_format(
        &gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT, Some(&[[8, 6, 48, 36]]), false,
    );
    assert_eq!(d2, Ok(KeptDraw::Partial));
    assert_eq!(r2, Some(RestorePath::Blit));
    assert_ne!(f1, f2);

    let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (fresh, _, _) = render_with_view_format(
        &gpu, &mut fresh_renderer, &mut rt, size, OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT, None, false,
    );
    assert_eq!(f2, fresh, "mixed view-format blit must match fresh render byte-for-byte");
}

#[test]
fn toggling_copy_dst_on_same_renderer_switches_restore_path_and_reuses_retained() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (96u32, 48u32);
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let color = Color { r: 0.2 + f32::from(*phase) * 0.2, g: 0.5, b: 0.8, a: 1.0 };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 })
            .child(el().absolute(10.0, 10.0).size(32.0, 24.0).fill(color))
    }

    let rect = [[8, 8, 36, 28]];
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // 1. Copy path primes directly, then allocates retained without a Blit pipeline.
    let (_, d0, r0) = render_copy_dst_target(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&rect), true);
    assert_eq!(d0, Ok(KeptDraw::Whole));
    assert_eq!(r0, None);
    let (_, d1, r1) = render_copy_dst_target(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&rect), true);
    assert_eq!(d1, Ok(KeptDraw::Whole));
    assert_eq!(r1, Some(RestorePath::Copy));
    assert!(lock(&renderer.damage).blit.is_none(), "copy path must leave blit pipeline unallocated");

    // 2. Switching true -> false builds Blit and reallocates retained with TEXTURE_BINDING (Whole).
    rt.update(|p, tx| { *p = 1; tx.instant(); });
    rt.frame(0.0);
    let (_, d2, r2) = render_copy_dst_target(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&rect), false);
    assert_eq!(d2, Ok(KeptDraw::Whole), "true -> false reallocates retained texture with TEXTURE_BINDING");
    assert_eq!(r2, Some(RestorePath::Blit));
    assert!(lock(&renderer.damage).blit.is_some());

    // 3. Switching false -> true reuses retained texture (COPY_SRC already set -> Partial).
    rt.update(|p, tx| { *p = 2; tx.instant(); });
    rt.frame(0.0);
    let (_, d3, r3) = render_copy_dst_target(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&rect), true);
    assert_eq!(d3, Ok(KeptDraw::Partial), "false -> true reuses retained texture");
    assert_eq!(r3, Some(RestorePath::Copy));

    // 4. Switching true -> false again reuses cached Blit and retained blit_bind (Partial).
    rt.update(|p, tx| { *p = 3; tx.instant(); });
    rt.frame(0.0);
    let (f4, d4, r4) = render_copy_dst_target(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&rect), false);
    assert_eq!(d4, Ok(KeptDraw::Partial), "second true -> false reuses cached blit_bind");
    assert_eq!(r4, Some(RestorePath::Blit));

    let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (fresh, _, _) = render_copy_dst_target(&gpu, &mut fresh_renderer, &mut rt, size, OFFSCREEN_FORMAT, None, false);
    assert_eq!(f4, fresh);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn translucent_target_with_copy_dst_blits_without_ghosting_and_handles_backdrop_blur() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (160u32, 64u32);
    #[derive(Clone)]
    struct State {
        label: &'static str,
        blur: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().w_full().h_full().fill(Color::TRANSPARENT);
        if s.blur {
            root = root.child(
                el().absolute(4.0, 4.0)
                    .size(48.0, 48.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 0.5 })
                    .backdrop_blur(8.0),
            );
        }
        root.child(text(s.label).color(Color::WHITE))
    }

    let step = |renderer: &mut Renderer, rt: &mut Runtime<State>, arm: bool| -> (Vec<u8>, Drawn, Option<RestorePath>) {
        let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("damaged-translucent-blit-target"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_DST
                | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let readback = rune_staging::Readback::new(&gpu.device, "damaged-translucent-readback", size.0, size.1, 4);
        let clear = rt.clear_color();
        renderer.set_fade_stops(rt.fade_stops());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        if arm {
            renderer.arm_damage_culled(
                &gpu.device, &gpu.queue, &rt.instances, &[[0, 0, size.0, size.1]], clear, size, OFFSCREEN_FORMAT, false,
            );
        }
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &view, clear);
        let restore = last_restore(renderer);
        let drawn = renderer.damage_drawn();
        readback.copy_from(&mut encoder, &texture);
        renderer.submit(&gpu.queue, encoder);
        (readback.read(&gpu.device), drawn, restore)
    };

    let mut rt = Runtime::new(State { label: "LongLabel", blur: false }, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.core_mut().transparent = true;
    rt.frame(0.0);
    assert_eq!(rt.clear_color(), [0.0; 4]);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_retained_damage_policy(RetainedDamagePolicy::Standard);

    // Frame 1 primes directly; frame 2 catches up whole into retained and blits into COPY_DST target.
    let (_, d_prime, r_prime) = step(&mut renderer, &mut rt, true);
    assert_eq!(d_prime, Ok(KeptDraw::Whole));
    assert_eq!(r_prime, None);
    let (f2, d2, r2) = step(&mut renderer, &mut rt, true);
    assert_eq!(d2, Ok(KeptDraw::Whole));
    assert_eq!(r2, Some(RestorePath::Blit));

    // Frame 3: shorten text over transparent root -> partial clear + blit erases old glyphs cleanly.
    rt.update(|s, tx| { s.label = "Hi"; tx.instant(); });
    rt.frame(0.0);
    let (f3, d3, r3) = step(&mut renderer, &mut rt, true);
    assert_eq!(d3, Ok(KeptDraw::Partial));
    assert_eq!(r3, Some(RestorePath::Blit));
    assert_ne!(f2, f3);

    let mut fresh_rt = Runtime::new(State { label: "Hi", blur: false }, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    fresh_rt.core_mut().transparent = true;
    fresh_rt.frame(0.0);
    let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (fresh, _, _) = step(&mut fresh_renderer, &mut fresh_rt, false);
    assert_eq!(f3, fresh, "translucent blit partial redraw must not ghost previous glyphs");

    // Frame 4: introducing a backdrop_blur over the current retained frame declines partial damage
    // and draws whole directly without restoring.
    rt.update(|s, tx| { s.blur = true; tx.instant(); });
    rt.frame(0.0);
    let (_, d4, r4) = step(&mut renderer, &mut rt, true);
    assert!(matches!(d4, Err("effect" | "backdrop blur")), "backdrop_blur must decline partial damage, got {d4:?}");
    assert_eq!(r4, None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn arm_loop_and_give_back_respect_restore_via_copy_on_copy_dst_target() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(
                el().key("spin")
                    .absolute(12.0, 12.0)
                    .size(24.0, 24.0)
                    .fill(Color { r: 0.9, g: 0.25, b: 0.2, a: 1.0 })
                    .a11y_hidden()
                    .cycle(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: Cycle::DISPLAY_RATE }),
            )
            .child(el().absolute(72.0, 12.0).size(24.0, 24.0).fill(Color { r: 0.2, g: 0.65, b: 0.9, a: 1.0 }))
    }

    let size = (120u32, 48u32);
    let surface_usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::COPY_DST;
    let host_copy_dst = restore_via_copy(surface_usage, gpu.backend());
    let expected_host_restore = if gpu.backend() == rune_gpu::Backend::Metal {
        RestorePath::Blit
    } else {
        RestorePath::Copy
    };

    for (arm_copy_dst, expected_restore) in [(false, RestorePath::Blit), (host_copy_dst, expected_host_restore)] {
        let start = crate::time::now();
        let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.wall_start = Some(start);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut damage = Damage::default();

        let step_loop = |rt: &mut Runtime<u8>, renderer: &mut Renderer, damage: &mut Damage, ms: u64, try_loop: bool| -> (Vec<u8>, Drawn, Option<RestorePath>, bool) {
            let looped = if try_loop {
                rt.wall_start = Some(start - std::time::Duration::from_millis(ms));
                Some(rt.core_mut().loop_step(1.0 / 60.0).expect("loop_step"))
            } else {
                rt.frame(0.0);
                None
            };
            let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("damaged-loop-restore-target"),
                size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage: surface_usage,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let readback = rune_staging::Readback::new(&gpu.device, "damaged-loop-readback", size.0, size.1, 4);
            let clear = rt.clear_color();
            renderer.set_fade_stops(rt.fade_stops());
            renderer.next_instances(rt.core().paint_count(), looped.clone(), &rt.instances);
            let atlas = GlyphAtlas::of(&rt.text.atlas);
            let mut used_loop = false;
            if let Some(p) = looped.as_deref()
                && damage.can_patch_loop(renderer.last_instances(), &rt.instances, p, size, clear, 1, atlas, rt.fade_stops()).is_ok()
                && renderer.arm_loop(&gpu.device, &gpu.queue, rt.core().paint_count(), &rt.instances, p, clear, size, OFFSCREEN_FORMAT, arm_copy_dst).is_ok()
            {
                used_loop = true;
            } else if let Plan::Part { draw, .. } = damage.plan(renderer.last_instances(), &rt.instances, size, clear, 1, atlas, rt.fade_stops(), true) {
                renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &draw, clear, size, OFFSCREEN_FORMAT, arm_copy_dst);
            }
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut encoder, &view, clear);
            let restore = last_restore(renderer);
            let drawn = renderer.damage_drawn();
            readback.copy_from(&mut encoder, &tex);
            renderer.submit(&gpu.queue, encoder);
            (readback.read(&gpu.device), drawn, restore, used_loop)
        };

        // Frame 1 baseline, frame 2 arm_loop primes direct, frame 3 allocates & catches up, frame 4 Partial.
        let (_, _, _, l1) = step_loop(&mut rt, &mut renderer, &mut damage, 0, false);
        assert!(!l1);
        let (_, dp, rp, lp) = step_loop(&mut rt, &mut renderer, &mut damage, 125, true);
        assert!(lp && dp == Ok(KeptDraw::Whole) && rp.is_none());
        let (_, d2, r2, l2) = step_loop(&mut rt, &mut renderer, &mut damage, 250, true);
        assert!(l2);
        assert_eq!(d2, Ok(KeptDraw::Whole));
        assert_eq!(r2, Some(expected_restore));
        let (px3, d3, r3, l3) = step_loop(&mut rt, &mut renderer, &mut damage, 500, true);
        assert!(l3);
        assert_eq!(d3, Ok(KeptDraw::Partial));
        assert_eq!(r3, Some(expected_restore));

        // Compare frame 3 against a fresh whole render at the same phase.
        let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let (whole3, _, _) = render_copy_dst_target(&gpu, &mut fresh_renderer, &mut rt, size, OFFSCREEN_FORMAT, None, arm_copy_dst);
        assert_eq!(px3, whole3);

        // Unseen give_back(true) drops retained texture while keeping Blit cached when created.
        {
            let core = rt.core_mut();
            renderer.give_back(true, &mut core.text.atlas.resident_caches, &core.images);
        }
        assert!(!renderer.has_retained_damage());
        assert_eq!(lock(&renderer.damage).blit.is_some(), expected_restore == RestorePath::Blit);

        // Resize + wake primes directly, then catches up cleanly via expected restore path.
        let size2 = (144u32, 64u32);
        rt.set_viewport((size2.0 as f32, size2.1 as f32), 1.0);
        rt.frame(0.75);
        let (woke0, d_wake0, r_wake0) = render_copy_dst_target(
            &gpu, &mut renderer, &mut rt, size2, OFFSCREEN_FORMAT, Some(&[[8, 8, 32, 32]]), arm_copy_dst,
        );
        assert_eq!(d_wake0, Ok(KeptDraw::Whole));
        assert_eq!(r_wake0, None);
        let (woke, d_wake, r_wake) = render_copy_dst_target(
            &gpu, &mut renderer, &mut rt, size2, OFFSCREEN_FORMAT, Some(&[[8, 8, 32, 32]]), arm_copy_dst,
        );
        assert_eq!(d_wake, Ok(KeptDraw::Whole));
        assert_eq!(r_wake, Some(expected_restore));
        assert_eq!(woke0, woke);
        let (fresh_wake, _, _) = render_copy_dst_target(
            &gpu, &mut fresh_renderer, &mut rt, size2, OFFSCREEN_FORMAT, None, arm_copy_dst,
        );
        assert_eq!(woke, fresh_wake);
    }
}

#[test]
fn preserving_three_buffer_ring_subrect_copy_matches_fresh_render_byte_for_byte() {
    use rune_render_core::damaged::{CopyPlan, CopyRingTarget};

    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (160u32, 96u32);
    fn box_color(step: u8, idx: u8) -> Color {
        let changed = match idx {
            0 if step >= 6 => 2u8,
            0 if step >= 2 => 1,
            1 if step >= 3 => 1,
            2 if step >= 4 => 1,
            3 if step >= 5 => 1,
            _ => 0,
        };
        let base = if step >= 1 { 0.25 } else { 0.15 };
        Color {
            r: (base + 0.15 * f32::from(idx) + 0.25 * f32::from(changed)).min(1.0),
            g: (0.8 - 0.12 * f32::from(idx) - 0.15 * f32::from(changed)).max(0.1),
            b: (0.25 + 0.2 * f32::from(changed)).min(1.0),
            a: 1.0,
        }
    }
    fn view(step: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.12, b: 0.15, a: 1.0 })
            .child(el().absolute(10.0, 10.0).size(20.0, 20.0).fill(box_color(*step, 0)))
            .child(el().absolute(50.0, 10.0).size(20.0, 20.0).fill(box_color(*step, 1)))
            .child(el().absolute(90.0, 10.0).size(20.0, 20.0).fill(box_color(*step, 2)))
            .child(el().absolute(130.0, 10.0).size(20.0, 20.0).fill(box_color(*step, 3)))
    }

    let make_bb = |label: &str| {
        let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some(label),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_DST
                | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        (tex, view)
    };
    let ring_buffers = [make_bb("ring-bb-0"), make_bb("ring-bb-1"), make_bb("ring-bb-2")];
    let bpp = OFFSCREEN_FORMAT.block_copy_size(None).expect("color format bpp");
    let readback = rune_staging::Readback::new(&gpu.device, "ring-subrect-readback", size.0, size.1, bpp);

    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = CopyRingTarget::Preserving { generation: 1, buffer_count: 3 };

    let box_rects: [[u32; 4]; 4] = [
        [8, 8, 24, 24],
        [48, 8, 24, 24],
        [88, 8, 24, 24],
        [128, 8, 24, 24],
    ];

    // Steps 0..=6 rotate across the 3 persistent back buffers:
    // - Frame 0: priming whole direct to BB0
    // - Frame 1: allocate kept & catch-up whole copy to BB1 (seeded = 1)
    // - Frame 2: partial box 0, whole copy to BB2 (seeded = 2)
    // - Frame 3: partial box 1, whole copy to BB0 (seeded = 3)
    // - Frame 4: partial box 2 -> BB1 receives SubRects(box 0, box 1, box 2)
    // - Frame 5: partial box 3 -> BB2 receives SubRects(box 1, box 2, box 3)
    // - Frame 6: partial box 0 -> BB0 receives SubRects(box 0, box 2, box 3)
    for frame in 0u8..=6 {
        rt.update(|p, tx| {
            *p = frame;
            tx.instant();
        });
        rt.frame(f64::from(frame) * 0.016);
        let clear = rt.clear_color();
        renderer.set_fade_stops(rt.fade_stops());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.set_damage_copy_target(target);
        let rect = match frame {
            0 | 1 => [0, 0, size.0, size.1],
            2 => box_rects[0],
            3 => box_rects[1],
            4 => box_rects[2],
            5 => box_rects[3],
            _ => box_rects[0],
        };
        renderer.arm_damage(&gpu.device, &gpu.queue, &[rect], clear, size, OFFSCREEN_FORMAT, true);

        let bb = usize::from(frame % 3);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &ring_buffers[bb].1, clear);
        let plan = lock(&renderer.damage).last_copy_plan.get();
        let drawn = renderer.damage_drawn();
        readback.copy_from(&mut encoder, &ring_buffers[bb].0);
        renderer.submit(&gpu.queue, encoder);
        let got = readback.read(&gpu.device);

        let (fresh, _, _) = render_copy_dst_target(
            &gpu, &mut fresh_renderer, &mut rt, size, OFFSCREEN_FORMAT, None, true,
        );
        assert_eq!(got, fresh, "frame {frame} (bb={bb}, plan={plan:?}) must match fresh whole render");

        match frame {
            0 | 1 => {
                assert_eq!(drawn, Ok(KeptDraw::Whole));
                assert_eq!(plan, Some(CopyPlan::Whole));
            }
            2 | 3 => {
                // Preserving CopyPlan::Whole after a partial kept draw must report PartialWholePresent
                // so Present1 presents the full frame without marking the kept frame "kept behind".
                assert_eq!(drawn, Ok(KeptDraw::PartialWholePresent));
                assert_eq!(plan, Some(CopyPlan::Whole));
            }
            4 => {
                assert_eq!(drawn, Ok(KeptDraw::Partial));
                let Some(CopyPlan::SubRects(list)) = plan else {
                    panic!("frame 4 must use CopyPlan::SubRects, got {plan:?}");
                };
                assert_eq!(list.as_slice(), &[box_rects[0], box_rects[1], box_rects[2]]);
            }
            5 => {
                assert_eq!(drawn, Ok(KeptDraw::Partial));
                let Some(CopyPlan::SubRects(list)) = plan else {
                    panic!("frame 5 must use CopyPlan::SubRects, got {plan:?}");
                };
                assert_eq!(list.as_slice(), &[box_rects[1], box_rects[2], box_rects[3]]);
            }
            6 => {
                assert_eq!(drawn, Ok(KeptDraw::Partial));
                let Some(CopyPlan::SubRects(list)) = plan else {
                    panic!("frame 6 must use CopyPlan::SubRects, got {plan:?}");
                };
                assert_eq!(list.as_slice(), &[box_rects[0], box_rects[2], box_rects[3]]);
            }
            _ => unreachable!(),
        }
    }
}
