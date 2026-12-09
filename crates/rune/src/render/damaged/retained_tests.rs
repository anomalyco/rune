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

#[test]
fn retained_state_machine_requires_two_consecutive_matching_frames_before_allocating() {
    let s1 = spec((1280, 720), OFFSCREEN_FORMAT, false);
    let s2 = spec((1440, 900), OFFSCREEN_FORMAT, false);
    let s1_blit = spec((1280, 720), OFFSCREEN_FORMAT, true);

    let mut st = RetainedState::Cold;
    // 1st arm -> Priming (no allocation); repeated arm without FinishDraw stays Priming.
    assert_eq!(st.step(RetainedEvent::Arm(s1)), RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s1));
    assert_eq!(st.step(RetainedEvent::Arm(s1)), RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s1));

    // Hazard abort / whole draw during Priming resets to Cold.
    assert_eq!(st.step(RetainedEvent::DrawFailedOrUnarmed), RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));

    // Prime completes cleanly -> Primed; a whole frame resets Primed -> Cold (sparse boot / scroll).
    assert_eq!(st.step(RetainedEvent::Arm(s1)), RetainedEffect::PrimeDirect);
    assert_eq!(st.step(RetainedEvent::FinishDraw), RetainedEffect::None);
    assert!(matches!(st, RetainedState::Primed(p) if p == s1));
    assert_eq!(st.step(RetainedEvent::DrawFailedOrUnarmed), RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));

    // Geometry or mode mismatch between frame 1 and frame 2 re-primes instead of allocating.
    assert_eq!(st.step(RetainedEvent::Arm(s1)), RetainedEffect::PrimeDirect);
    assert_eq!(st.step(RetainedEvent::FinishDraw), RetainedEffect::None);
    assert_eq!(st.step(RetainedEvent::Arm(s2)), RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s2));
    assert_eq!(st.step(RetainedEvent::FinishDraw), RetainedEffect::None);
    assert_eq!(st.step(RetainedEvent::Arm(s1_blit)), RetainedEffect::PrimeDirect);
    assert_eq!(st.priming_spec(), Some(s1_blit));

    // Two consecutive matching frames trigger Allocate.
    assert_eq!(st.step(RetainedEvent::FinishDraw), RetainedEffect::None);
    assert_eq!(st.step(RetainedEvent::Arm(s1_blit)), RetainedEffect::Allocate);
    assert!(!st.is_allocated());

    // Release always resets to Cold.
    assert_eq!(st.step(RetainedEvent::Release), RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));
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
