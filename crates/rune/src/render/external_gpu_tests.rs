//! Tests for `Gpu::try_from_wgpu` limit/device validation and `App::with_gpu` / `WindowSpec::with_gpu`
//! external wgpu device plumbing.

use super::Gpu;
use super::gpu_loss::validate_wgpu_limits;

#[test]
fn validate_wgpu_limits_accepts_default_downlevel_and_webgl2_profiles() {
    for (name, limits) in [
        ("default", rune_gpu::Limits::default()),
        ("downlevel_defaults", rune_gpu::Limits::downlevel_defaults()),
        ("downlevel_webgl2_defaults", rune_gpu::Limits::downlevel_webgl2_defaults()),
    ] {
        assert!(
            validate_wgpu_limits(&limits).is_ok(),
            "{name} must satisfy Rune's minimum renderer limits",
        );
    }
}

#[test]
fn validate_wgpu_limits_rejects_each_shortfall_with_limit_name() {
    let base = rune_gpu::Limits::downlevel_webgl2_defaults();
    type LimitMutator = Box<dyn Fn(&mut rune_gpu::Limits)>;
    let cases: Vec<(&str, LimitMutator)> = vec![
        ("max_texture_dimension_2d", Box::new(|l| l.max_texture_dimension_2d = 1024)),
        ("max_bind_groups", Box::new(|l| l.max_bind_groups = 0)),
        ("max_bindings_per_bind_group", Box::new(|l| l.max_bindings_per_bind_group = 4)),
        ("max_uniform_buffers_per_shader_stage", Box::new(|l| l.max_uniform_buffers_per_shader_stage = 1)),
        ("max_sampled_textures_per_shader_stage", Box::new(|l| l.max_sampled_textures_per_shader_stage = 2)),
        ("max_samplers_per_shader_stage", Box::new(|l| l.max_samplers_per_shader_stage = 0)),
        ("max_dynamic_uniform_buffers_per_pipeline_layout", Box::new(|l| l.max_dynamic_uniform_buffers_per_pipeline_layout = 0)),
        ("max_vertex_buffers", Box::new(|l| l.max_vertex_buffers = 0)),
        ("max_vertex_attributes", Box::new(|l| l.max_vertex_attributes = 7)),
        ("max_vertex_buffer_array_stride", Box::new(|l| l.max_vertex_buffer_array_stride = 64)),
        ("max_inter_stage_shader_variables", Box::new(|l| l.max_inter_stage_shader_variables = 8)),
        ("max_color_attachments", Box::new(|l| l.max_color_attachments = 0)),
        ("max_uniform_buffer_binding_size", Box::new(|l| l.max_uniform_buffer_binding_size = 1024)),
        ("max_buffer_size", Box::new(|l| l.max_buffer_size = 2048)),
        ("min_uniform_buffer_offset_alignment", Box::new(|l| l.min_uniform_buffer_offset_alignment = 512)),
        ("min_uniform_buffer_offset_alignment", Box::new(|l| l.min_uniform_buffer_offset_alignment = 0)),
    ];
    for (expected_name, mutate) in cases {
        let mut limits = base.clone();
        mutate(&mut limits);
        let err = validate_wgpu_limits(&limits)
            .expect_err(&format!("expected shortfall on {expected_name} to fail"));
        assert!(
            err.contains(expected_name),
            "error {err:?} should name {expected_name}",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn make_external_wgpu(
    required_limits: Option<rune_gpu::Limits>,
) -> Option<(rune_gpu::Instance, rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue)> {
    let base = Gpu::test_headless_wgpu()?;
    let instance = base.instance.clone();
    let adapter = base.adapter.clone();
    let limits = required_limits.unwrap_or_else(|| adapter.limits());
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
        label: Some("external-wgpu-test"),
        required_features: rune_gpu::Features::empty(),
        required_limits: limits,
        experimental_features: Default::default(),
        memory_hints: Default::default(),
        trace: Default::default(),
    }))
    .expect("external adapter.request_device");
    Some((instance, adapter, device, queue))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn try_from_wgpu_rejects_device_below_minimum_limits() {
    let mut low_limits = rune_gpu::Limits::downlevel_webgl2_defaults();
    low_limits.max_texture_dimension_2d = 1024;
    let Some((instance, adapter, device, queue)) = make_external_wgpu(Some(low_limits)) else {
        return;
    };
    let err = match Gpu::try_from_wgpu(instance, adapter, device, queue) {
        Ok(_) => panic!("device with max_texture_dimension_2d=1024 must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.contains("max_texture_dimension_2d"),
        "expected max_texture_dimension_2d in error, got: {err}",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn try_from_wgpu_adopts_external_headless_device_and_renders_a_frame() {
    use super::{OFFSCREEN_FORMAT, Offscreen, Renderer};
    use crate::{Color, Cx, El, Env, Runtime, el};

    let Some((instance, adapter, device, queue)) = make_external_wgpu(None) else {
        return;
    };
    let expected_info = adapter.get_info();
    let gpu = Gpu::try_from_wgpu(instance, adapter, device, queue)
        .expect("valid external wgpu device must be accepted");
    assert!(!gpu.is_lost(), "freshly adopted GPU must not be marked lost");
    assert!(
        gpu.has_surface_error_policy(),
        "Gpu::try_from_wgpu must install Rune's surface uncaptured-error policy",
    );
    assert_eq!(gpu.adapter.get_info(), expected_info);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(32.0, 32.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
    }

    let mut rt = Runtime::new((), view, (32.0, 32.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::new(&gpu.device, 32, 32);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (32, 32));
    renderer.draw(&mut encoder, &target.view, rt.clear_color());
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let px = target.read(&gpu.device);
    // Centre pixel (16, 16) in RGBA8 should be solid red.
    let center = (16 * 32 + 16) * 4;
    assert!(px[center] > 240, "expected red channel > 240, got {:?}", &px[center..center + 4]);
    assert!(px[center + 1] < 15, "expected green channel < 15, got {:?}", &px[center..center + 4]);
    assert!(px[center + 2] < 15, "expected blue channel < 15, got {:?}", &px[center..center + 4]);
    assert!(px[center + 3] > 240, "expected alpha > 240, got {:?}", &px[center..center + 4]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn app_with_gpu_renders_headless_on_the_exact_external_device() {
    use std::sync::{Arc, Mutex};
    use crate::compose::{Compositor, Frame};
    use crate::tooling::{AppSpec, Args};
    use crate::{App, Color, Cx, el};

    struct SameDeviceProbe {
        external_buf: rune_gpu::Buffer,
        seen_adapter: Arc<Mutex<Option<rune_gpu::AdapterInfo>>>,
        copied: Arc<Mutex<bool>>,
    }

    impl Compositor<()> for SameDeviceProbe {
        fn render(&mut self, frame: &mut Frame<'_, ()>) {
            // Copying from `self.external_buf` (allocated on the caller's device before `App::with_gpu`)
            // into a buffer allocated on `frame.device` through `frame.encoder` is strictly validated
            // by wgpu to require the exact same `wgpu::Device`.
            let dst = frame.device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("external-gpu-copy-dst"),
                size: 16,
                usage: rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            frame.encoder.copy_buffer_to_buffer(&self.external_buf, 0, &dst, 0, 16);
            *self.seen_adapter.lock().unwrap() = frame.adapter().map(rune_gpu::Adapter::get_info);
            *self.copied.lock().unwrap() = true;
            frame.draw_ui();
        }
    }

    let Some((instance, adapter, device, queue)) = make_external_wgpu(None) else {
        return;
    };
    let expected_info = adapter.get_info();
    let external_buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("external-gpu-copy-src"),
        size: 16,
        usage: rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let gpu = Gpu::try_from_wgpu(instance, adapter, device, queue).expect("adopt external GPU");

    let seen_adapter = Arc::new(Mutex::new(None));
    let copied = Arc::new(Mutex::new(false));
    let _turn = crate::tooling::headless_run::test_turn();
    let app = App::new(AppSpec::new("with-gpu-probe", (48.0, 32.0), || (), |_: &(), _: &mut Cx<()>| {
        el().size(48.0, 32.0).fill(Color::WHITE)
    }))
    .with_gpu(gpu)
    .compositor(SameDeviceProbe {
        external_buf,
        seen_adapter: Arc::clone(&seen_adapter),
        copied: Arc::clone(&copied),
    });
    crate::tooling::try_headless(app, Args { scale: Some(1.0), ..Default::default() })
        .map_err(|e| e.message().to_owned())
        .expect("headless run with App::with_gpu");

    assert!(*copied.lock().unwrap(), "compositor must have copied from external buffer on the same device");
    assert_eq!(seen_adapter.lock().unwrap().clone(), Some(expected_info));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn app_with_gpu_rejects_already_lost_device_in_headless_run() {
    use crate::tooling::{AppSpec, Args};
    use crate::{App, Color, Cx, el};

    let Some((instance, adapter, device, queue)) = make_external_wgpu(None) else {
        return;
    };
    let gpu = Gpu::try_from_wgpu(instance, adapter, device, queue).expect("adopt external GPU");
    gpu.mark_lost();

    let _turn = crate::tooling::headless_run::test_turn();
    let app = App::new(AppSpec::new("lost-gpu-probe", (32.0, 32.0), || (), |_: &(), _: &mut Cx<()>| {
        el().size(32.0, 32.0).fill(Color::WHITE)
    }))
    .with_gpu(gpu);
    let msg = crate::tooling::try_headless(app, Args { scale: Some(1.0), ..Default::default() })
        .expect_err("headless run with a lost external GPU must fail cleanly")
        .message();
    assert!(msg.contains("lost"), "expected 'lost' in error message, got: {msg}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn window_spec_with_gpu_plumbs_external_device_into_virtual_desktop() {
    use std::sync::{Arc, Mutex};
    use crate::compose::{Compositor, Frame};
    use crate::tooling::{AppSpec, Args};
    use crate::{App, Color, Cx, WindowSpec, el};

    struct SameDeviceCheck {
        external_buf: rune_gpu::Buffer,
        ran: Arc<Mutex<bool>>,
    }

    impl Compositor<()> for SameDeviceCheck {
        fn render(&mut self, frame: &mut Frame<'_, ()>) {
            let dst = frame.device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("vd-external-copy-dst"),
                size: 16,
                usage: rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            frame.encoder.copy_buffer_to_buffer(&self.external_buf, 0, &dst, 0, 16);
            *self.ran.lock().unwrap() = true;
            frame.draw_ui();
        }
    }

    let Some((instance, adapter, device, queue)) = make_external_wgpu(None) else {
        return;
    };
    let external_buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("vd-external-copy-src"),
        size: 16,
        usage: rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let gpu = Gpu::try_from_wgpu(instance, adapter, device, queue).expect("adopt external GPU");

    let ran = Arc::new(Mutex::new(false));
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-with-gpu-vdesktop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let backdrop = dir.join("backdrop.png");
    crate::tooling::test_png::RgbaImage::from_pixel(96, 64, [40, 40, 40, 255])
        .save(&backdrop)
        .unwrap();

    let spec = WindowSpec::new(
        "main",
        AppSpec::new("vd-gpu", (48.0, 32.0), || (), |_: &(), _: &mut Cx<()>| {
            el().size(48.0, 32.0).fill(Color::WHITE)
        }),
    )
    .with_gpu(gpu)
    .compositor(SameDeviceCheck {
        external_buf,
        ran: Arc::clone(&ran),
    });
    let app: App<()> = spec.app;
    let res = crate::tooling::try_headless(
        app,
        Args {
            desktop: Some(backdrop),
            scale: Some(1.0),
            ..Default::default()
        },
    )
    .map_err(|e| e.message().to_owned());
    std::fs::remove_dir_all(&dir).ok();
    res.expect("virtual desktop run with WindowSpec::with_gpu");
    assert!(*ran.lock().unwrap(), "virtual desktop compositor must run on the external device");
}
