use super::*;
use crate::render::OFFSCREEN_FORMAT;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::damaged::{KeptDraw, lock};
#[cfg(not(target_arch = "wasm32"))]
use crate::render::{Gpu, Renderer};
#[cfg(not(target_arch = "wasm32"))]
use crate::{Color, Cx, El, Env, Runtime, el};

fn spec(size: (u32, u32), format: wgpu::TextureFormat, needs_blit: bool) -> RetainedSpec {
    RetainedSpec { size, format, view_format: format, needs_blit }
}

fn arm(spec: RetainedSpec) -> RetainedEvent {
    RetainedEvent::Arm { spec, armed_pixels: 128 }
}

fn arm_px(spec: RetainedSpec, armed_pixels: u64) -> RetainedEvent {
    RetainedEvent::Arm { spec, armed_pixels }
}

#[test]
fn retained_state_machine_requires_two_consecutive_matching_frames_before_allocating() {
    let s1 = spec((1280, 720), OFFSCREEN_FORMAT, false);
    let s2 = spec((1440, 900), OFFSCREEN_FORMAT, false);
    let s1_blit = spec((1280, 720), OFFSCREEN_FORMAT, true);

    let mut st = RetainedState::Cold;
    // 1st arm -> Priming (no allocation); repeated arm without FinishDraw stays Priming.
    assert_eq!(st.step(arm(s1)).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s1));
    assert_eq!(st.step(arm(s1)).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s1));

    // Hazard abort / whole draw during Priming resets to Cold.
    assert_eq!(st.step(RetainedEvent::DrawFailedOrUnarmed).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));

    // Prime completes cleanly -> Primed; a whole frame resets Primed -> Cold (sparse boot / scroll).
    assert_eq!(st.step(arm(s1)).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Primed(p) if p == s1));
    assert_eq!(st.step(RetainedEvent::DrawFailedOrUnarmed).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));

    // Geometry or mode mismatch between frame 1 and frame 2 re-primes instead of allocating.
    assert_eq!(st.step(arm(s1)).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert_eq!(st.step(arm(s2)).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s2));
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert_eq!(st.step(arm(s1_blit)).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s1_blit));

    // Two consecutive matching frames trigger Allocate.
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert_eq!(st.step(arm(s1_blit)).0, RetainedEffect::Allocate);
    assert!(!st.is_allocated());

    // Release always resets to Cold.
    assert_eq!(st.step(RetainedEvent::Release).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));
}

#[test]
fn apple_tbdr_bypasses_retained_damage_above_32_mib_and_keeps_small_overlays_fast() {
    assert_eq!(APPLE_TBDR_RETAINED_MAX_BYTES, 32 << 20);
    assert_eq!(APPLE_TBDR_GATE_MIN_BYTES, 8 << 20);
    assert_eq!(APPLE_TBDR_SMALL_AREA_FRAMES, 8);
    assert_eq!(APPLE_TBDR_BEHIND_RELEASE_FRAMES, 30);
    assert_eq!(IS_APPLE_SILICON_TBDR, cfg!(all(target_vendor = "apple", target_arch = "aarch64")));
    let small_popup = spec((1280, 720), wgpu::TextureFormat::Bgra8Unorm, true);
    let exact_gate = spec((2048, 1024), wgpu::TextureFormat::Bgra8Unorm, true);
    let exact_cap = spec((4096, 2048), wgpu::TextureFormat::Bgra8Unorm, true);
    let macbook_air = spec((2940, 1847), wgpu::TextureFormat::Bgra8Unorm, true);
    let macbook_pro_14 = spec((3024, 1964), wgpu::TextureFormat::Bgra8Unorm, true);
    let uhd_4k_sdr = spec((3840, 2160), wgpu::TextureFormat::Bgra8Unorm, true);
    let retina_5k = spec((5120, 2696), wgpu::TextureFormat::Bgra8Unorm, true);
    let uhd_4k_hdr = spec((3840, 2160), wgpu::TextureFormat::Rgba16Float, true);

    assert_eq!(exact_gate.logical_bytes(), APPLE_TBDR_GATE_MIN_BYTES);
    assert!(!small_popup.exceeds_apple_tbdr_gate());
    assert!(!exact_gate.exceeds_apple_tbdr_gate());
    assert!(macbook_air.exceeds_apple_tbdr_gate());
    assert_eq!(exact_cap.logical_bytes(), APPLE_TBDR_RETAINED_MAX_BYTES);
    assert!(!exact_cap.exceeds_apple_tbdr_cap());
    assert!(!macbook_air.exceeds_apple_tbdr_cap());
    assert!(!macbook_pro_14.exceeds_apple_tbdr_cap());
    assert!(!uhd_4k_sdr.exceeds_apple_tbdr_cap());
    assert!(retina_5k.exceeds_apple_tbdr_cap());
    assert!(uhd_4k_hdr.exceeds_apple_tbdr_cap());

    // Apple Silicon TBDR bypasses retained allocation on > 32 MiB targets across consecutive arms.
    let mut st = RetainedState::Cold;
    for target in [retina_5k, uhd_4k_hdr] {
        for _ in 0..3 {
            let (effect, retired) = st.step_with_apple_tbdr(arm(target), true);
            assert_eq!(effect, RetainedEffect::None);
            assert!(retired.is_none());
            assert!(matches!(st, RetainedState::Cold));
        }
    }

    // Small <= 8 MiB popups/overlays stay on the untouched 2-frame priming path even on Apple TBDR.
    for target in [small_popup, exact_gate] {
        let full_px = u64::from(target.size.0) * u64::from(target.size.1);
        assert_eq!(st.step_with_apple_tbdr(arm_px(target, full_px), true).0, RetainedEffect::PrimeDirect);
        assert_eq!(st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true).0, RetainedEffect::None);
        assert_eq!(st.step_with_apple_tbdr(arm_px(target, full_px), true).0, RetainedEffect::Allocate);
        st.step_with_apple_tbdr(RetainedEvent::Release, true);
    }

    // Non-Apple / Intel Mac / Windows / Linux backends keep 2-frame partial damage even at 5K & full area.
    let mut non_apple = RetainedState::Cold;
    let full_5k = u64::from(retina_5k.size.0) * u64::from(retina_5k.size.1);
    assert_eq!(non_apple.step_with_apple_tbdr(arm_px(retina_5k, full_5k), false).0, RetainedEffect::PrimeDirect);
    assert_eq!(non_apple.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, false).0, RetainedEffect::None);
    assert_eq!(non_apple.step_with_apple_tbdr(arm_px(retina_5k, full_5k), false).0, RetainedEffect::Allocate);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn apple_tbdr_resize_above_32_mib_retires_existing_retained_texture_to_cold() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("apple-tbdr-retire-test"),
        size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let mut st = RetainedState::Cold;
    st.install(Retained {
        texture: tex,
        view,
        view_format: OFFSCREEN_FORMAT,
        blit_bind: None,
        hazards: RetainedHazards::default(),
        scroll_back: None,
    });
    assert_eq!(st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true).0, RetainedEffect::None);
    assert!(st.is_current());

    let retina_5k = spec((5120, 2696), wgpu::TextureFormat::Bgra8Unorm, true);
    let (effect, retired) = st.step_with_apple_tbdr(arm(retina_5k), true);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_some(), "resizing onto a 5K Apple TBDR display must retire the smaller texture");
    assert!(matches!(st, RetainedState::Cold));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn retained_behind_expires_to_cold_after_threshold_and_resets_on_recovery() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let s1 = spec((64, 64), OFFSCREEN_FORMAT, false);
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("retained-behind-test"),
        size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let mut st = RetainedState::Cold;
    st.install(Retained {
        texture: tex,
        view,
        view_format: OFFSCREEN_FORMAT,
        blit_bind: None,
        hazards: RetainedHazards::default(),
        scroll_back: None,
    });
    assert_eq!(st.behind_frames(), Some(0));
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert!(st.is_current());
    assert_eq!(st.behind_frames(), None);

    // Whole-frame burst below threshold keeps the texture warm, and a clean partial draw resets it.
    let mid = BEHIND_RELEASE_FRAMES / 2;
    for expected in 1..=mid {
        let (effect, retired) = st.step(RetainedEvent::DrawFailedOrUnarmed);
        assert_eq!(effect, RetainedEffect::None);
        assert!(retired.is_none());
        assert!(st.is_allocated());
        assert_eq!(st.behind_frames(), Some(expected));
    }
    assert_eq!(st.step(arm(s1)).0, RetainedEffect::Reuse);
    assert_eq!(st.step(RetainedEvent::BeginDraw).0, RetainedEffect::None);
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert!(st.is_current());
    assert_eq!(st.behind_frames(), None);

    // Sustained BEHIND_RELEASE_FRAMES consecutive whole frames expire Behind -> Cold and return
    // the retired GPU handle so the caller drops it outside the damage mutex.
    for expected in 1..BEHIND_RELEASE_FRAMES {
        let (effect, retired) = st.step(RetainedEvent::DrawFailedOrUnarmed);
        assert_eq!(effect, RetainedEffect::None);
        assert!(retired.is_none(), "frame {expected} must not retire below threshold");
        assert!(st.is_allocated(), "frame {expected} must remain allocated below threshold");
        assert_eq!(st.behind_frames(), Some(expected));
    }
    let (effect, retired) = st.step(RetainedEvent::DrawFailedOrUnarmed);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_some(), "expiry must hand back the retired GPU handle to drop outside the mutex");
    assert!(matches!(st, RetainedState::Cold), "reaching BEHIND_RELEASE_FRAMES must drop to Cold");
    assert!(!st.is_allocated());
    assert_eq!(st.behind_frames(), None);
    // After expiry, a single partial frame re-primes instead of allocating immediately.
    assert_eq!(st.step(arm(s1)).0, RetainedEffect::PrimeDirect);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn disarm_damage_clears_pending_rects_without_advancing_behind_frames() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full().h_full().fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
    }
    let size = (64u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("disarm-damage-target"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());
    let clear = rt.clear_color();
    // Reach Current.
    for _ in 0..2 {
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.arm_damage(&gpu.device, &gpu.queue, &[[0, 0, 16, 16]], clear, size, OFFSCREEN_FORMAT, true);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc);
    }
    assert!(lock(&renderer.damage).retained.is_current());

    // Arm, then disarm before a forced whole draw (Win32 drag-resize path): disarm clears armed
    // rects without advancing Behind.frames, so damage_drawn counts exactly 1 frame.
    renderer.arm_damage(&gpu.device, &gpu.queue, &[[0, 0, 16, 16]], clear, size, OFFSCREEN_FORMAT, true);
    assert!(renderer.armed());
    renderer.disarm_damage();
    assert!(!renderer.armed(), "disarm_damage must clear pending armed rects");
    assert!(lock(&renderer.damage).retained.is_current(), "disarm_damage must not demote Current or increment Behind");
    assert_eq!(renderer.damage_drawn(), Err("not armed"));
    assert_eq!(lock(&renderer.damage).retained.behind_frames(), Some(1));
    renderer.disarm_damage();
    assert_eq!(lock(&renderer.damage).retained.behind_frames(), Some(1), "repeated disarm must not increment Behind");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sustained_whole_frames_expire_renderer_retained_damage_texture() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(el().absolute(8.0, 8.0).size(24.0, 24.0).fill(Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }))
    }
    let size = (64u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("behind-expire-target"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());
    let draw_once = |renderer: &mut Renderer, rt: &mut Runtime<u8>, arm: bool| {
        let clear = rt.clear_color();
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        if arm {
            renderer.arm_damage_culled(
                &gpu.device,
                &gpu.queue,
                &rt.instances,
                &[[4, 4, 32, 32]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                true,
            );
        }
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&gpu.queue, enc);
        drawn
    };

    // Prime + allocate + verify Current.
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Partial));
    assert!(renderer.has_retained_damage());

    // BEHIND_RELEASE_FRAMES - 1 consecutive whole frames keep it allocated.
    for _ in 1..BEHIND_RELEASE_FRAMES {
        assert_eq!(draw_once(&mut renderer, &mut rt, false), Err("not armed"));
        assert!(renderer.has_retained_damage());
    }
    // The BEHIND_RELEASE_FRAMES-th consecutive whole frame drops the stale retained texture.
    assert_eq!(draw_once(&mut renderer, &mut rt, false), Err("not armed"));
    assert!(!renderer.has_retained_damage(), "sustained whole-frame draws must release stale retained damage");

    // Partial damage cleanly re-primes and resumes after two consecutive matching arms.
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert!(!renderer.has_retained_damage());
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert!(renderer.has_retained_damage());
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Partial));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sparse_boot_and_whole_frame_bursts_never_allocate_retained_damage_texture() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let color = if (*phase).is_multiple_of(2) {
            Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }
        } else {
            Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 }
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(el().absolute(8.0, 8.0).size(32.0, 24.0).fill(color))
    }

    let size = (128u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).expect("baseline poll");

    #[cfg(feature = "test-gpu-counters")]
    let base_textures = gpu.device.get_internal_counters().hal.textures.read();

    let draw_once = |renderer: &mut Renderer, rt: &mut Runtime<u8>, arm: bool| {
        let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("defer-damage-target"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let tex_view = tex.create_view(&Default::default());
        let clear = rt.clear_color();
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        if arm {
            renderer.arm_damage_culled(
                &gpu.device,
                &gpu.queue,
                &rt.instances,
                &[[4, 4, 40, 32]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                true,
            );
        }
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&gpu.queue, enc);
        drawn
    };

    // Alternating single partial frame + whole frame (sparse updates / scroll bursts): never allocates.
    for cycle in 0..3u8 {
        rt.update(|p, tx| { *p = cycle; tx.instant(); });
        rt.frame(0.0);
        assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
        assert!(!renderer.has_retained_damage(), "cycle {cycle}: single eligible frame must not allocate");
        assert!(lock(&renderer.damage).blit.is_none());
        assert_eq!(draw_once(&mut renderer, &mut rt, false), Err("not armed"));
        assert!(!renderer.has_retained_damage(), "cycle {cycle}: whole frame resets priming");
    }
    #[cfg(feature = "test-gpu-counters")]
    {
        gpu.device.poll(wgpu::PollType::wait_indefinitely()).expect("idle poll");
        assert_eq!(
            gpu.device.get_internal_counters().hal.textures.read(),
            base_textures,
            "sparse partial frames interleaved with whole frames must allocate zero retained textures",
        );
    }

    // Two consecutive eligible partial frames allocate retained texture; 3rd draws Partial.
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert!(!renderer.has_retained_damage());
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert!(renderer.has_retained_damage());
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Partial));
}

#[cfg(target_os = "windows")]
#[test]
fn give_back_clears_dx12_hal_shader_cache_while_keeping_pipelines_valid() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if gpu.backend() != wgpu::Backend::Dx12 {
        return;
    }

    // Compile a tiny WGSL shader into a pipeline so wgpu-hal's DX12 `shader_cache` holds entries.
    let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("dx12-shader-cache-test"),
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> { return vec4(0.0, 0.0, 0.0, 1.0); } \
             @fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }"
                .into(),
        ),
    });
    let layout = gpu.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("dx12-shader-cache-test-layout"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let pipeline = gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("dx12-shader-cache-test-pso"),
        layout: Some(&layout),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(OFFSCREEN_FORMAT.into())],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    // `Renderer::give_back` clears the attached GPU's DX12 HAL shader_cache via `drop_shader_modules`.
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut resident = std::collections::HashMap::new();
    renderer.give_back(false, &mut resident, &crate::pixels::ImageAtlas::default());

    assert_eq!(
        Renderer::clear_dx12_shader_cache(&gpu.device),
        0,
        "give_back must have already drained wgpu-hal's DX12 shader_cache",
    );

    // Pre-eviction compiled pipeline remains valid and draws cleanly after cache eviction.
    let rt_tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("dx12-shader-cache-post-evict-rt"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let rt_view = rt_tex.create_view(&Default::default());
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("dx12-shader-cache-post-evict"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    gpu.queue.submit([enc.finish()]);
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).expect("post-eviction draw");

    // Compiling a fresh WGSL shader repopulates the cache, and direct clear drains >= 2 entries (vs + fs).
    let module2 = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("dx12-shader-cache-test-2"),
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs2(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> { return vec4(0.5, 0.0, 0.0, 1.0); } \
             @fragment fn fs2() -> @location(0) vec4<f32> { return vec4(0.5); }"
                .into(),
        ),
    });
    let _pipeline2 = gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("dx12-shader-cache-test-pso-2"),
        layout: Some(&layout),
        vertex: wgpu::VertexState { module: &module2, entry_point: Some("vs2"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &module2,
            entry_point: Some("fs2"),
            compilation_options: Default::default(),
            targets: &[Some(OFFSCREEN_FORMAT.into())],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    assert!(
        Renderer::clear_dx12_shader_cache(&gpu.device) >= 2,
        "fresh WGSL pipeline must populate DX12 shader_cache and clear_dx12_shader_cache must evict it",
    );
    assert_eq!(Renderer::clear_dx12_shader_cache(&gpu.device), 0);
}

#[test]
fn retained_state_machine_idle_trim_and_active_trim_unallocated_transitions() {
    assert_eq!(ACTIVE_TRIM_RELEASE_FRAMES, BEHIND_RELEASE_FRAMES);
    let s1 = spec((1280, 720), OFFSCREEN_FORMAT, false);

    // ActiveTrim leaves unallocated states untouched.
    let mut st = RetainedState::Cold;
    let (effect, retired) = st.step(RetainedEvent::ActiveTrim);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_none());
    assert!(matches!(st, RetainedState::Cold));

    assert_eq!(st.step(arm(s1)).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.step(RetainedEvent::ActiveTrim).0, RetainedEffect::None);
    assert_eq!(st.priming_spec(), Some(s1));

    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert_eq!(st.step(RetainedEvent::ActiveTrim).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Primed(p) if p == s1));

    // IdleTrim resets priming/primed states back to Cold without retiring a texture.
    let (effect, retired) = st.step(RetainedEvent::IdleTrim);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_none());
    assert!(matches!(st, RetainedState::Cold));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn retained_state_machine_idle_and_active_trim_retire_allocated_textures() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let s1 = spec((64, 64), OFFSCREEN_FORMAT, false);
    let make_retained = || {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("retained-trim-test"),
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Retained {
            texture,
            view,
            view_format: OFFSCREEN_FORMAT,
            blit_bind: None,
            hazards: RetainedHazards::default(),
            scroll_back: None,
        }
    };

    // ActiveTrim keeps Current below ACTIVE_TRIM_RELEASE_FRAMES, resets on partial FinishDraw,
    // and retires Current once frames_since_partial reaches ACTIVE_TRIM_RELEASE_FRAMES.
    let mut st = RetainedState::Cold;
    st.install(make_retained());
    assert_eq!(st.frames_since_partial(), Some(0));
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: true }).0, RetainedEffect::None);
    assert!(st.is_current());
    assert_eq!(st.frames_since_partial(), Some(0));

    // Oscillate Current -> Behind(1) -> Current (whole catch-up) 179 times = 358 non-partial frames.
    for _ in 0..(ACTIVE_TRIM_RELEASE_FRAMES / 2 - 1) {
        assert_eq!(st.step(RetainedEvent::DrawFailedOrUnarmed).0, RetainedEffect::None);
        assert_eq!(st.step(arm(s1)).0, RetainedEffect::Reuse);
        assert_eq!(st.step(RetainedEvent::BeginDraw).0, RetainedEffect::None);
        assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    }
    assert!(st.is_current());
    assert_eq!(st.frames_since_partial(), Some(ACTIVE_TRIM_RELEASE_FRAMES - 2));
    let (effect, retired) = st.step(RetainedEvent::ActiveTrim);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_none());
    assert!(st.is_current());

    // One more non-partial pair hits ACTIVE_TRIM_RELEASE_FRAMES while still Current -> ActiveTrim retires it.
    assert_eq!(st.step(RetainedEvent::DrawFailedOrUnarmed).0, RetainedEffect::None);
    assert_eq!(st.step(arm(s1)).0, RetainedEffect::Reuse);
    assert_eq!(st.step(RetainedEvent::BeginDraw).0, RetainedEffect::None);
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert!(st.is_current());
    assert_eq!(st.frames_since_partial(), Some(ACTIVE_TRIM_RELEASE_FRAMES));
    let (effect, retired) = st.step(RetainedEvent::ActiveTrim);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_some());
    assert!(matches!(st, RetainedState::Cold));
    assert_eq!(st.frames_since_partial(), None);

    // Partial draw resets frames_since_partial to 0 even right before threshold.
    st.install(make_retained());
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: false }).0, RetainedEffect::None);
    assert_eq!(st.frames_since_partial(), Some(1));
    assert_eq!(st.step(RetainedEvent::BeginDraw).0, RetainedEffect::None);
    assert_eq!(st.step(RetainedEvent::FinishDraw { partial: true }).0, RetainedEffect::None);
    assert_eq!(st.frames_since_partial(), Some(0));

    // IdleTrim drops both Current and Behind to Cold and hands back the retired GPU texture.
    let (effect, retired) = st.step(RetainedEvent::IdleTrim);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_some());
    assert!(matches!(st, RetainedState::Cold));

    st.install(make_retained());
    let (effect, retired) = st.step(RetainedEvent::IdleTrim);
    assert_eq!(effect, RetainedEffect::None);
    assert!(retired.is_some());
    assert!(matches!(st, RetainedState::Cold));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_false_releases_retained_damage_on_all_platforms_and_keeps_psos_warm() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .child(el().absolute(8.0, 8.0).size(24.0, 24.0).fill(Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }))
    }
    let size = (64u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("idle-trim-damage-target"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());
    let clear = [0.0f32; 4];

    let draw_armed_once = |renderer: &mut Renderer, rt: &mut Runtime<u8>| {
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.arm_damage(&gpu.device, &gpu.queue, &[[4, 4, 32, 32]], clear, size, OFFSCREEN_FORMAT, false);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&gpu.queue, enc);
        drawn
    };

    assert_eq!(draw_armed_once(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed_once(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert_eq!(draw_armed_once(&mut renderer, &mut rt), Ok(KeptDraw::Partial));
    assert!(renderer.has_retained_damage());
    assert!(renderer.retained_damage_residency().is_some());
    {
        let d = lock(&renderer.damage);
        assert!(d.retained.is_current());
        assert!(d.blit.is_some());
        assert!(d.clear_transparent.is_some());
    }

    // Visible idle rest releases `DamageState::retained` on every platform (including Windows and
    // Linux) without dropping the warm Blit / Clear PSOs, and reports whether damage was dropped.
    let dropped_first = {
        let core = rt.core_mut();
        renderer.give_back(false, &mut core.text.atlas.resident_caches, &core.images)
    };
    assert!(dropped_first, "first give_back(false) must report releasing retained damage");
    assert!(!renderer.has_retained_damage(), "give_back(false) must release retained damage on all platforms");
    assert!(renderer.retained_damage_residency().is_none());
    {
        let d = lock(&renderer.damage);
        assert!(matches!(d.retained, RetainedState::Cold));
        assert_eq!(d.retained.frames_since_partial(), None);
        assert!(d.blit.is_some(), "give_back(false) must keep Blit PSO warm");
        assert!(d.clear_transparent.is_some(), "give_back(false) must keep Clear PSO warm");
    }
    let dropped_second = {
        let core = rt.core_mut();
        renderer.give_back(false, &mut core.text.atlas.resident_caches, &core.images)
    };
    assert!(!dropped_second, "repeat give_back(false) with no retained damage must report false");
    assert!(renderer.residency().check_invariants());

    // Subsequent partial-damage wake cleanly re-primes in two frames and resumes Partial on frame 3.
    assert_eq!(draw_armed_once(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert!(!renderer.has_retained_damage());
    assert_eq!(draw_armed_once(&mut renderer, &mut rt), Ok(KeptDraw::Whole));
    assert!(renderer.has_retained_damage());
    assert_eq!(draw_armed_once(&mut renderer, &mut rt), Ok(KeptDraw::Partial));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trim_unused_expires_current_after_360_non_partial_frames_and_keeps_active_partial() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(el().absolute(8.0, 8.0).size(24.0, 24.0).fill(Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }))
    }
    let size = (64u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("active-trim-damage-target"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());
    let draw_once = |renderer: &mut Renderer, rt: &mut Runtime<u8>, arm: bool| {
        let clear = rt.clear_color();
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        if arm {
            renderer.arm_damage_culled(
                &gpu.device,
                &gpu.queue,
                &rt.instances,
                &[[4, 4, 32, 32]],
                clear,
                size,
                OFFSCREEN_FORMAT,
                true,
            );
        }
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &tex_view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&gpu.queue, enc);
        drawn
    };

    // Prime, allocate, and establish an active partial-damage window (`frames_since_partial == Some(0)`).
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Partial));
    assert_eq!(lock(&renderer.damage).retained.frames_since_partial(), Some(0));

    // Periodic trim_unused preserves Current while partial draws are active.
    {
        let core = rt.core_mut();
        renderer.trim_unused(&mut core.text.atlas.resident_caches, &core.images);
    }
    assert!(renderer.has_retained_damage());
    assert!(lock(&renderer.damage).retained.is_current());

    // Alternating unarmed + whole catch-up frames keep returning to Current (so Behind.frames never
    // exceeds 1), while `frames_since_partial` climbs with zero KeptDraw::Partial draws.
    for _ in 0..(ACTIVE_TRIM_RELEASE_FRAMES / 2 - 1) {
        assert_eq!(draw_once(&mut renderer, &mut rt, false), Err("not armed"));
        assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    }
    assert!(lock(&renderer.damage).retained.is_current());
    assert_eq!(
        lock(&renderer.damage).retained.frames_since_partial(),
        Some(ACTIVE_TRIM_RELEASE_FRAMES - 2),
    );
    {
        let core = rt.core_mut();
        renderer.trim_unused(&mut core.text.atlas.resident_caches, &core.images);
    }
    assert!(renderer.has_retained_damage(), "trim_unused must keep Current below 360 non-partial frames");
    assert!(lock(&renderer.damage).retained.is_current());

    // Reaching 360 non-partial frames while still in Current lets trim_unused expire Current cleanly.
    assert_eq!(draw_once(&mut renderer, &mut rt, false), Err("not armed"));
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert!(lock(&renderer.damage).retained.is_current());
    assert_eq!(
        lock(&renderer.damage).retained.frames_since_partial(),
        Some(ACTIVE_TRIM_RELEASE_FRAMES),
    );
    {
        let core = rt.core_mut();
        renderer.trim_unused(&mut core.text.atlas.resident_caches, &core.images);
    }
    assert!(!renderer.has_retained_damage(), "trim_unused must expire Current at 360 non-partial frames");
    assert!(matches!(lock(&renderer.damage).retained, RetainedState::Cold));
    assert_eq!(lock(&renderer.damage).retained.frames_since_partial(), None);

    // Resuming partial damage cleanly re-primes and re-allocates.
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert!(!renderer.has_retained_damage());
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Whole));
    assert!(renderer.has_retained_damage());
    assert_eq!(draw_once(&mut renderer, &mut rt, true), Ok(KeptDraw::Partial));
    assert_eq!(lock(&renderer.damage).retained.frames_since_partial(), Some(0));
}

#[test]
fn apple_tbdr_large_viewport_gates_on_8_small_area_frames_and_resets_on_large_or_whole() {
    let air = spec((2940, 1847), wgpu::TextureFormat::Bgra8Unorm, true);
    let viewport_px = u64::from(air.size.0) * u64::from(air.size.1);
    let exact_20_pct = viewport_px / 5;
    let over_20_pct = exact_20_pct + 1;
    assert_eq!(armed_rect_pixels(&[[0, 0, 4, 32], [2938, 1845, 20, 20]], air.size), 128 + 4);
    assert!(air.is_small_area(128));
    assert!(air.is_small_area(exact_20_pct));
    assert!(!air.is_small_area(over_20_pct));
    assert!(!air.is_small_area(0));

    // > 20% dirty / scroll frames stay Cold with zero allocation.
    let mut st = RetainedState::Cold;
    for px in [over_20_pct, viewport_px, 0] {
        assert_eq!(st.step_with_apple_tbdr(arm_px(air, px), true).0, RetainedEffect::None);
        assert!(matches!(st, RetainedState::Cold));
    }

    // 7 consecutive small-area frames stay in TbdrGate; a > 20% frame resets to Cold.
    for expected in 1..APPLE_TBDR_SMALL_AREA_FRAMES {
        assert_eq!(st.step_with_apple_tbdr(arm_px(air, exact_20_pct), true).0, RetainedEffect::PrimeDirect);
        assert_eq!(st.priming_spec(), Some(air));
        assert_eq!(st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true).0, RetainedEffect::None);
        assert!(matches!(st, RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: s, streak }) if s == air && streak == expected));
    }
    assert_eq!(st.step_with_apple_tbdr(arm_px(air, over_20_pct), true).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));

    // A whole/unarmed draw mid-streak also resets to Cold.
    assert_eq!(st.step_with_apple_tbdr(arm_px(air, 128), true).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true).0, RetainedEffect::None);
    assert_eq!(st.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, true).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));

    // 8 consecutive <= 20% small-area frames unlock Allocate on the next matching small-area arm.
    for expected in 1..=APPLE_TBDR_SMALL_AREA_FRAMES {
        assert_eq!(st.step_with_apple_tbdr(arm_px(air, 128), true).0, RetainedEffect::PrimeDirect);
        assert_eq!(st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true).0, RetainedEffect::None);
        assert!(matches!(st, RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: s, streak }) if s == air && streak == expected));
    }
    assert_eq!(st.step_with_apple_tbdr(arm_px(air, 128), true).0, RetainedEffect::Allocate);

    // Non-TBDR (Windows/Linux/Android) allocates the same > 8 MiB viewport in 2 frames even at > 20%.
    let mut desktop = RetainedState::Cold;
    assert_eq!(desktop.step_with_apple_tbdr(arm_px(air, over_20_pct), false).0, RetainedEffect::PrimeDirect);
    assert_eq!(desktop.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, false).0, RetainedEffect::None);
    assert_eq!(desktop.step_with_apple_tbdr(arm_px(air, over_20_pct), false).0, RetainedEffect::Allocate);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn apple_tbdr_large_behind_releases_after_30_frames_while_non_tbdr_keeps_360() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    // 2048 × 1025 × 4 B = 8.01 MiB (> APPLE_TBDR_GATE_MIN_BYTES, <= 2048 dim limit).
    let size = (2048u32, 1025u32);
    let make_large = || {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("apple-tbdr-behind-30-test"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Retained { texture, view, view_format: OFFSCREEN_FORMAT, blit_bind: None, hazards: RetainedHazards::default(), scroll_back: None }
    };

    // Apple TBDR releases > 8 MiB Behind after APPLE_TBDR_BEHIND_RELEASE_FRAMES (30) whole frames.
    let mut tbdr = RetainedState::Cold;
    tbdr.install(make_large());
    tbdr.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true);
    for expected in 1..APPLE_TBDR_BEHIND_RELEASE_FRAMES {
        let (_, retired) = tbdr.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, true);
        assert!(retired.is_none() && tbdr.behind_frames() == Some(expected));
    }
    let (_, retired) = tbdr.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, true);
    assert!(retired.is_some() && matches!(tbdr, RetainedState::Cold));

    // Small <= 8 MiB Apple TBDR overlays keep the standard 360-frame Behind release.
    let small_tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("apple-tbdr-small-behind-360-test"),
        size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let small_view = small_tex.create_view(&Default::default());
    let mut small_tbdr = RetainedState::Cold;
    small_tbdr.install(Retained { texture: small_tex, view: small_view, view_format: OFFSCREEN_FORMAT, blit_bind: None, hazards: RetainedHazards::default(), scroll_back: None });
    small_tbdr.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true);
    for expected in 1..BEHIND_RELEASE_FRAMES {
        let (_, retired) = small_tbdr.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, true);
        assert!(retired.is_none() && small_tbdr.behind_frames() == Some(expected));
    }
    let (_, retired) = small_tbdr.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, true);
    assert!(retired.is_some() && matches!(small_tbdr, RetainedState::Cold));

    // Non-TBDR keeps the same > 8 MiB texture allocated across 30 frames and retires at 360.
    let mut non_tbdr = RetainedState::Cold;
    non_tbdr.install(make_large());
    non_tbdr.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, false);
    for expected in 1..BEHIND_RELEASE_FRAMES {
        let (_, retired) = non_tbdr.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, false);
        assert!(retired.is_none() && non_tbdr.behind_frames() == Some(expected));
    }
    let (_, retired) = non_tbdr.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, false);
    assert!(retired.is_some() && matches!(non_tbdr, RetainedState::Cold));
}
