//! Tests for `compose::Frame::instance`, `Frame::adapter`, and `Frame::restore_device_callbacks`.

use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}};

use crate::compose::{Compositor, DeviceKey, Frame};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::runtime::{Env, Runtime};
use crate::tooling::{AppSpec, Args};
use crate::{App, Color, Cx, El, WindowSpec, el};

#[derive(Default)]
struct ProbeResult {
    calls: usize,
    has_instance: bool,
    adapter_info: Option<rune_gpu::AdapterInfo>,
    device_adapter_info: Option<rune_gpu::AdapterInfo>,
    device_key: Option<DeviceKey>,
    handle_key: Option<DeviceKey>,
    cloned_ok: bool,
}

struct HostProbe(Arc<Mutex<ProbeResult>>);

impl Compositor<()> for HostProbe {
    fn render(&mut self, f: &mut Frame<'_, ()>) {
        let mut out = self.0.lock().unwrap();
        out.calls += 1;
        out.has_instance = f.instance().is_some();
        out.adapter_info = f.adapter().map(rune_gpu::Adapter::get_info);
        out.device_adapter_info = Some(f.device.adapter_info());
        out.device_key = Some(f.device_key());
        out.handle_key = f.gpu_handle().map(|gpu| gpu.key());
        if let (Some(inst), Some(adap)) = (f.instance(), f.adapter()) {
            let inst_clone = inst.clone();
            let adap_clone = adap.clone();
            out.cloned_ok = adap_clone.get_info() == f.device.adapter_info();
            drop((inst_clone, adap_clone));
        }
        f.restore_device_callbacks();
        f.draw_ui();
    }
}

fn plain_view(_: &(), _: &mut Cx<()>) -> El {
    el().size(64.0, 48.0).fill(Color::WHITE)
}

#[test]
fn headless_compositor_receives_instance_and_adapter_matching_device() {
    if !Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let probe = Arc::new(Mutex::new(ProbeResult::default()));
    let app = App::new(AppSpec::new("compose-probe", (64.0, 48.0), || (), plain_view))
        .compositor(HostProbe(Arc::clone(&probe)));
    let args = Args { scale: Some(1.0), ..Default::default() };
    crate::tooling::try_headless(app, args)
        .map_err(|e| e.message().to_owned())
        .expect("headless compositor run");
    let out = probe.lock().unwrap();
    assert!(out.calls >= 1, "compositor must render at least one frame");
    assert!(out.has_instance, "headless Frame::instance must be Some");
    assert_eq!(
        out.adapter_info,
        out.device_adapter_info,
        "headless Frame::adapter info must match Frame::device.adapter_info()",
    );
    assert!(out.cloned_ok, "cloned instance and adapter must stay valid and match the device");
    assert_eq!(out.handle_key, out.device_key, "Frame::gpu_handle lends the frame's device");
}

#[test]
fn virtual_desktop_compositor_receives_instance_and_adapter() {
    if !Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-compose-vdesktop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let backdrop = dir.join("backdrop.png");
    crate::tooling::test_png::RgbaImage::from_pixel(128, 96, [64, 64, 64, 255])
        .save(&backdrop)
        .unwrap();
    let probe_main = Arc::new(Mutex::new(ProbeResult::default()));
    let probe_aux = Arc::new(Mutex::new(ProbeResult::default()));
    let aux = App::new(AppSpec::new("aux", (48.0, 32.0), || (), plain_view))
        .compositor(HostProbe(Arc::clone(&probe_aux)));
    let mut app = App::new(AppSpec::new("main", (64.0, 48.0), || (), plain_view))
        .compositor(HostProbe(Arc::clone(&probe_main)));
    let _ = app.window(WindowSpec::from_app("aux", aux));
    let args = Args {
        desktop: Some(backdrop),
        scale: Some(1.0),
        ..Default::default()
    };
    let result = crate::tooling::try_headless(app, args).map_err(|e| e.message().to_owned());
    std::fs::remove_dir_all(&dir).ok();
    result.expect("virtual desktop compositor run");
    for (label, probe) in [("main", &probe_main), ("aux", &probe_aux)] {
        let out = probe.lock().unwrap();
        assert!(out.calls >= 1, "{label}: compositor must render at least one frame");
        assert!(out.has_instance, "{label}: virtual desktop Frame::instance must be Some");
        assert_eq!(
            out.adapter_info,
            out.device_adapter_info,
            "{label}: virtual desktop Frame::adapter info must match Frame::device.adapter_info()",
        );
        assert!(out.cloned_ok);
    }
}

#[test]
fn standalone_renderer_frame_returns_none_and_restore_is_noop() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new((), plain_view, (32.0, 32.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let target = Offscreen::new(&gpu.device, 32, 32);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let foreign_called = Arc::new(AtomicBool::new(false));
    let foreign_flag = Arc::clone(&foreign_called);
    gpu.device.set_device_lost_callback(move |_, _| {
        foreign_flag.store(true, Ordering::SeqCst);
    });
    let frame = Frame {
        device: &gpu.device,
        queue: &gpu.queue,
        encoder: &mut encoder,
        target: &target.view,
        format: OFFSCREEN_FORMAT,
        size: (32, 32),
        dt: 0.0,
        update_ms: 0.0,
        rt: &mut rt,
        ui: &mut renderer,
    };
    assert!(frame.instance().is_none(), "standalone Renderer::new must report None for Frame::instance");
    assert!(frame.adapter().is_none(), "standalone Renderer::new must report None for Frame::adapter");
    frame.restore_device_callbacks();
    drop(encoder);
    gpu.device.destroy();
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
    assert!(
        foreign_called.load(Ordering::SeqCst),
        "restore_device_callbacks on standalone Renderer::new must be a no-op",
    );
    assert!(
        !gpu.is_lost(),
        "standalone Renderer::new has no attached Gpu callbacks to restore",
    );
}

#[test]
fn attached_renderer_frame_restores_device_lost_callback() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut rt = Runtime::new((), plain_view, (32.0, 32.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let target = Offscreen::new(&gpu.device, 32, 32);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());

    let foreign_calls = Arc::new(AtomicUsize::new(0));
    let foreign_cb = Arc::clone(&foreign_calls);
    gpu.device.set_device_lost_callback(move |_, _| {
        foreign_cb.fetch_add(1, Ordering::SeqCst);
    });

    {
        let frame = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &target.view,
            format: OFFSCREEN_FORMAT,
            size: (32, 32),
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut renderer,
        };
        assert!(frame.instance().is_some());
        assert_eq!(
            frame.adapter().map(rune_gpu::Adapter::get_info),
            Some(frame.device.adapter_info()),
        );
        frame.restore_device_callbacks();
    }
    drop(encoder);
    assert!(!gpu.is_lost(), "live device must not report lost before destroy");
    gpu.device.destroy();
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
    assert!(
        gpu.is_lost(),
        "Gpu::is_lost must flip to true on device.destroy() after restore_device_callbacks",
    );
    assert_eq!(
        foreign_calls.load(Ordering::SeqCst),
        0,
        "overwritten foreign device-lost callback must no longer fire after restore_device_callbacks",
    );
}

#[test]
fn instance_effect_mark_decodes_full_u32_and_rejects_other_kinds() {
    use bytemuck::Zeroable;
    use crate::render::{
        Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END,
        KIND_RECT, KIND_SHADOW,
    };

    for mark in [0u32, 1, 42, 65_535, 65_536, 70_000, 0xDEAD_BEEF, u32::MAX] {
        let inst = Instance {
            border: [(mark & 0xFFFF) as f32, (mark >> 16) as f32, 0.0, 0.0],
            params: [0.0, KIND_EFFECT, 0.0, 1.0],
            ..Instance::zeroed()
        };
        assert_eq!(inst.effect_mark(), Some(mark), "mark {mark:#x} must round-trip");
    }

    for kind in [KIND_RECT, KIND_SHADOW, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END, KIND_BACKDROP_BLUR, 99.0, f32::NAN] {
        let inst = Instance {
            border: [42.0, 1.0, 0.0, 0.0],
            params: [0.0, kind, 0.0, 1.0],
            ..Instance::zeroed()
        };
        assert_eq!(inst.effect_mark(), None, "non-effect kind {kind:?} must return None");
    }
}

#[test]
fn runtime_effect_slots_works_without_track_marks_and_excludes_backdrop_blur() {
    use crate::effect;

    const ID: f32 = f32::from_bits(0xDEAD_BEEF);
    const NAN: f32 = f32::from_bits(0x7FC0_1234);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 80.0)
            .child(
                effect(7)
                    .absolute(10.0, 20.0)
                    .size(40.0, 30.0)
                    .effect_data([1.0, ID, NAN, -0.5])
                    .effect_bleed(4.0)
                    .effect_backdrop(true),
            )
            .child(el().backdrop_blur(8.0).absolute(0.0, 0.0).size(20.0, 20.0))
            .child(
                el().opacity(0.5).child(
                    effect(70_000)
                        .absolute(60.0, 10.0)
                        .size(24.0, 16.0)
                        .scale(1.5),
                ),
            )
    }

    let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, 2.0));
    assert!(!rt.track_marks, "standalone Runtime starts with track_marks off");
    rt.frame(0.0);
    assert!(rt.marks.is_empty(), "Runtime::marks must remain empty when track_marks is off");

    let slots: Vec<_> = rt.effect_slots().collect();
    assert_eq!(slots.len(), 2, "must list only Kind::Effect slots, excluding backdrop_blur");

    let first = slots[0];
    assert_eq!(first.mark, 7);
    assert_eq!(first.instance.effect_mark(), Some(7));
    assert_eq!(first.rect, [20.0, 40.0, 80.0, 60.0]);
    assert_eq!(first.scale, 2.0);
    assert_eq!(first.opacity, 1.0);
    assert_eq!(first.bleed, 8.0);
    assert!(first.backdrop);
    assert_eq!(first.data.map(f32::to_bits), [1.0, ID, NAN, -0.5].map(f32::to_bits));

    let second = slots[1];
    assert_eq!(second.mark, 70_000);
    assert_eq!(second.instance.effect_mark(), Some(70_000));
    assert_eq!(second.scale, 3.0, "Env::scale (2.0) * El::scale (1.5)");
    assert_eq!(second.opacity, 1.0, "faded ancestor isolates slot; slot opacity stays 1.0");
    assert!(!second.backdrop);
    assert_eq!(second.bleed, 0.0);
    assert!((second.rect[2] - 72.0).abs() <= 1.0, "scaled width in device px: {:?}", second.rect);
    assert!((second.rect[3] - 48.0).abs() <= 1.0, "scaled height in device px: {:?}", second.rect);

    assert_eq!(rt.effect_slot(7).map(|s| s.index), Some(first.index));
    assert_eq!(rt.effect_slot(70_000).map(|s| s.index), Some(second.index));
    assert!(rt.effect_slot(999).is_none());
}

#[test]
fn runtime_effect_slot_updates_in_same_frame_on_resize() {
    use crate::effect;

    const VIEWPORT_MARK: u32 = 101;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().grow(1.0).child(effect(VIEWPORT_MARK).grow(1.0))
    }

    let mut rt = Runtime::new((), view, (100.0, 50.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let slot = rt.effect_slot(VIEWPORT_MARK).expect("slot present on initial frame");
    assert_eq!(slot.rect, [0.0, 0.0, 200.0, 100.0]);
    assert_eq!(slot.scale, 2.0);

    rt.set_viewport((160.0, 90.0), 2.0);
    rt.frame(1.0 / 60.0);
    let resized = rt.effect_slot(VIEWPORT_MARK).expect("slot present on resized frame");
    assert_eq!(resized.rect, [0.0, 0.0, 320.0, 180.0], "resized slot rect must be available in the same frame");
    assert_eq!(resized.scale, 2.0);

    rt.set_viewport((160.0, 90.0), 1.5);
    rt.frame(2.0 / 60.0);
    let rescaled = rt.effect_slot(VIEWPORT_MARK).expect("slot present on rescaled frame");
    assert_eq!(rescaled.rect, [0.0, 0.0, 240.0, 135.0], "rescaled slot rect must be available in the same frame");
    assert_eq!(rescaled.scale, 1.5);
}

#[test]
fn frame_effect_slots_before_prepare_match_draw_with_sites() {
    use crate::effect;

    const SCENE_MARK: u32 = 10;
    const FADED_MARK: u32 = 80_000;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(96.0, 64.0)
            .child(
                effect(SCENE_MARK)
                    .absolute(4.0, 6.0)
                    .size(40.0, 24.0)
                    .effect_data([0.25, 0.5, 0.75, 1.0]),
            )
            .child(
                effect(FADED_MARK)
                    .absolute(48.0, 8.0)
                    .size(32.0, 20.0)
                    .opacity(0.5)
                    .effect_data([2.0, 3.0, 4.0, 5.0]),
            )
    }

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new((), view, (96.0, 64.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let size = (192, 128);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let scratch = Offscreen::new(&gpu.device, 32, 32);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());

    let frame = Frame {
        device: &gpu.device,
        queue: &gpu.queue,
        encoder: &mut encoder,
        target: &target.view,
        format: OFFSCREEN_FORMAT,
        size,
        dt: 0.0,
        update_ms: 0.0,
        rt: &mut rt,
        ui: &mut renderer,
    };

    // Inspect slots BEFORE calling f.ui.prepare or opening any passes.
    #[allow(clippy::type_complexity)]
    let pre_slots: Vec<(u32, u32, [f32; 4], f32, [u32; 4])> = frame
        .effect_slots()
        .map(|s| (s.index, s.mark, s.rect, s.scale, s.data.map(f32::to_bits)))
        .collect();
    assert_eq!(pre_slots.len(), 2);
    assert_eq!(frame.effect_slot(SCENE_MARK).map(|s| s.rect), Some([8.0, 12.0, 80.0, 48.0]));
    assert_eq!(frame.effect_slot(FADED_MARK).map(|s| s.rect), Some([96.0, 16.0, 64.0, 40.0]));

    // Iterating frame.rt.effect_slots() leaves frame.encoder unborrowed for compositor passes.
    let mut offscreen_passes = 0usize;
    for _slot in frame.rt.effect_slots() {
        let _pass = frame.encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("compositor-offscreen"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &scratch.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        offscreen_passes += 1;
    }
    assert_eq!(offscreen_passes, 2);

    // Prepare and draw Rune's pass, confirming every pre-pass slot matches EffectSite.
    let clear = frame.rt.clear_color();
    frame.ui.prepare(frame.device, frame.queue, &mut frame.rt.text.atlas, &frame.rt.instances, frame.size);
    #[allow(clippy::type_complexity)]
    let mut draw_sites: Vec<(u32, u32, [f32; 4], f32, [u32; 4], bool)> = Vec::new();
    frame.ui.draw_with(frame.encoder, frame.target, clear, &mut |_pass, site| {
        draw_sites.push((
            site.index,
            site.mark,
            site.instance.rect,
            site.scale,
            site.data.map(f32::to_bits),
            site.in_layer,
        ));
    });
    gpu.queue.submit([encoder.finish()]);

    // Isolated layers draw before the frame pass, so sort by painter index to compare.
    draw_sites.sort_by_key(|s| s.0);
    assert_eq!(draw_sites.len(), pre_slots.len());
    for (pre, draw) in pre_slots.iter().zip(draw_sites.iter()) {
        assert_eq!(pre.0, draw.0, "index must match EffectSite::index");
        assert_eq!(pre.1, draw.1, "mark must match EffectSite::mark");
        assert_eq!(pre.2, draw.2, "rect must match EffectSite::instance.rect");
        assert_eq!(pre.3, draw.3, "scale must match EffectSite::scale");
        assert_eq!(pre.4, draw.4, "data must match EffectSite::data bit for bit");
    }
    assert!(!draw_sites[0].5, "plain slot draws on frame target");
    assert!(draw_sites[1].5, "faded slot draws inside isolated layer");
}

#[cfg(feature = "media")] #[test]
fn compositor_samples_native_surface_in_effect_slot_and_reuses_cache_across_adopt() {
    use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface, SurfaceDraw, SurfaceFit};
    use crate::render::NO_CLIP;

    let Some(gpu) = Gpu::test_headless() else { return };
    let surface = NativeSurface::new();
    // BGRA: B=20, G=180, R=240, A=255.
    let pixels: Vec<u8> = [20u8, 180, 240, 255].into_iter().cycle().take(8 * 8 * 4).collect();
    surface
        .push_bytes(
            ByteFrame { width: 8, height: 8, format: Format::Bgra, color: ColorInfo::default(), planes: [pixels, Vec::new()] },
            42,
        )
        .unwrap();

    struct SurfaceEffect {
        surface: NativeSurface,
        device_key: Option<DeviceKey>,
        revision: Option<u64>,
        pipeline: Option<rune_gpu::RenderPipeline>,
        sampler: Option<rune_gpu::Sampler>,
        bind: Option<rune_gpu::BindGroup>,
        seen_revs: Vec<u64>,
        last_tex: Option<rune_gpu::Texture>,
    }

    impl Compositor<()> for SurfaceEffect {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            let imported = f.surface_texture(&self.surface).expect("import surface").expect("frame present");
            assert_eq!(imported.frame_id(), 42);
            assert_eq!(imported.format(), Format::Bgra);
            assert_eq!(imported.planes().len(), 1);
            self.seen_revs.push(imported.revision());
            if self.device_key != Some(f.device_key()) {
                crate::gpu::register_wgsl_compiler();
                let shader = f.device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                    label: Some("comp-surface-test"),
                    source: rune_gpu::ShaderSource::Wgsl(
                        r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(pos[i], 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return textureSample(tex, samp, vec2(0.5, 0.5));
}
"#
                        .into(),
                    ),
                });
                let bgl = f.device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                    label: Some("comp-surface-test"),
                    entries: &[
                        rune_gpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: rune_gpu::ShaderStages::FRAGMENT,
                            ty: rune_gpu::BindingType::Texture {
                                sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                                view_dimension: rune_gpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        rune_gpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: rune_gpu::ShaderStages::FRAGMENT,
                            ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                });
                let layout = f.device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                    label: Some("comp-surface-test"),
                    bind_group_layouts: &[Some(&bgl)],
                    immediate_size: 0,
                });
                self.pipeline = Some(f.device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
                    label: Some("comp-surface-test"),
                    layout: Some(&layout),
                    vertex: rune_gpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &[],
                    },
                    fragment: Some(rune_gpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(rune_gpu::ColorTargetState {
                            format: f.format,
                            blend: None,
                            write_mask: rune_gpu::ColorWrites::ALL,
                        })],
                    }),
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    multiview_mask: None,
                    cache: None,
                }));
                self.sampler = Some(f.device.create_sampler(&Default::default()));
                self.device_key = Some(f.device_key());
                self.revision = None;
            }
            if self.revision != Some(imported.revision()) {
                let view = imported.texture().create_view(&Default::default());
                let layout = self.pipeline.as_ref().unwrap().get_bind_group_layout(0);
                self.bind = Some(f.device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                    label: Some("comp-surface-test"),
                    layout: &layout,
                    entries: &[
                        rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&view) },
                        rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(self.sampler.as_ref().unwrap()) },
                    ],
                }));
                self.revision = Some(imported.revision());
                self.last_tex = Some(imported.texture().clone());
            }
            let clear = f.rt.clear_color();
            f.ui.prepare_ui(f.device, f.queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
            let pipeline = self.pipeline.as_ref().unwrap();
            let bind = self.bind.as_ref().unwrap();
            f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, _site| {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            });
        }
    }

    let mut comp = SurfaceEffect {
        surface: surface.clone(),
        device_key: None,
        revision: None,
        pipeline: None,
        sampler: None,
        bind: None,
        seen_revs: Vec::new(),
        last_tex: None,
    };

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(
        (),
        |_, _| crate::effect(1).size(32.0, 32.0),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let target = Offscreen::new(&gpu.device, 32, 32);

    // Frame 1: compositor samples `surface` without any `El::native_surface` in the tree.
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut frame = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &target.view,
            format: OFFSCREEN_FORMAT,
            size: (32, 32),
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut renderer,
        };
        comp.render(&mut frame);
    }
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let px = target.read(&gpu.device);
    let center = ((16 * 32 + 16) * 4) as usize;
    let [r, g, b, a] = [px[center], px[center + 1], px[center + 2], px[center + 3]];
    assert!(r > g && g > b && a == 255, "effect slot must display sampled BGRA surface, got [{r}, {g}, {b}, {a}]");
    let tex_before_adopt = comp.last_tex.clone().expect("texture cached");

    // Frame 2: introducing an `El::native_surface` draw adopts the existing SurfaceImporter
    // and keeps the exact same cached wgpu::Texture for `surface`.
    let draw = SurfaceDraw {
        surface: surface.clone(),
        fit: SurfaceFit::Fit,
        place: crate::native_surface::SurfacePlace::CENTRED,
        filter: crate::native_surface::ImageFilter::Linear,
        before_instance: 0,
        rect: [0.0, 0.0, 32.0, 32.0],
        radii: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
    };
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &[draw], (32, 32));
    let after_adopt = renderer
        .surface_texture(&gpu.device, &gpu.queue, &surface)
        .expect("import after adopt")
        .expect("frame present");
    assert_eq!(
        after_adopt.texture(),
        &tex_before_adopt,
        "adopting SurfaceImporter into SurfaceRenderer must preserve cached textures",
    );
}

const DOUBLE: &str = r#"
@group(0) @binding(0) var<storage, read_write> v: array<u32>;
@compute @workgroup_size(4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) { v[id.x] = v[id.x] * 2u + 1u; }
"#;

/// A worker uploads, compiles a compute pipeline (through a pipeline cache when the device has
/// them) and submits on `gpu` through its handle while this thread submits on the same queue;
/// returns what the worker's dispatch wrote and whether the cache had data to save.
fn worker_builds_on(gpu: Gpu) -> (Vec<u32>, bool) {
    use rune_gpu::BufferUsages as B;
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let handle = renderer.gpu_handle().expect("an attached renderer lends its device");
    assert_eq!(handle.key(), renderer.device_key());
    let finished = Arc::new(AtomicBool::new(false));
    let worker = std::thread::spawn({
        let finished = Arc::clone(&finished);
        move || handle.with(|device, queue| {
            crate::gpu::register_wgsl_compiler();
            let module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor { label: Some("double"), source: rune_gpu::ShaderSource::Wgsl(DOUBLE.into()) });
            // SAFETY: no data, so nothing for the backend to trust.
            #[allow(unsafe_code)]
            let cache = device.features().contains(rune_gpu::Features::PIPELINE_CACHE).then(|| unsafe {
                device.create_pipeline_cache(&rune_gpu::PipelineCacheDescriptor { label: None, data: None, fallback: true })
            });
            let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                label: Some("double"),
                entries: &[rune_gpu::BindGroupLayoutEntry {
                    binding: 0, visibility: rune_gpu::ShaderStages::COMPUTE, count: None,
                    ty: rune_gpu::BindingType::Buffer { ty: rune_gpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
                }],
            });
            let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: Some("double"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
            let pipeline = device.create_compute_pipeline(&rune_gpu::ComputePipelineDescriptor {
                label: Some("double"), layout: Some(&layout), module: &module, entry_point: Some("main"), compilation_options: Default::default(), cache: cache.as_ref(),
            });
            let values = device.create_buffer(&rune_gpu::BufferDescriptor { label: None, size: 16, usage: B::STORAGE | B::COPY_DST | B::COPY_SRC, mapped_at_creation: false });
            queue.write_buffer(&values, 0, bytemuck::cast_slice(&[1u32, 2, 3, 4]));
            let group = device.create_bind_group(&rune_gpu::BindGroupDescriptor { label: None, layout: &bgl,
                entries: &[rune_gpu::BindGroupEntry { binding: 0, resource: values.as_entire_binding() }] });
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            queue.submit([encoder.finish()]);
            // The main thread's polls may run the callback: wait for it, not for the poll.
            let (done, finished_work) = std::sync::mpsc::channel();
            queue.on_submitted_work_done(move || { done.send(()).ok(); });
            device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
            finished_work.recv_timeout(std::time::Duration::from_secs(30)).expect("the worker waits for its own work off the frame");
            finished.store(true, Ordering::Release);
            (values, cache.and_then(|cache| cache.get_data()).is_some())
        })
    });
    let busy = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: None, size: 256, usage: rune_gpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    while !finished.load(Ordering::Acquire) && !worker.is_finished() {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.clear_buffer(&busy, 0, None);
        gpu.queue.submit([encoder.finish()]);
        gpu.device.poll(rune_gpu::PollType::Poll).ok();
    }
    let (values, cached) = worker.join().unwrap().expect("the device is live");
    let out = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_DST | B::MAP_READ, mapped_at_creation: false });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&values, 0, &out, 0, 16);
    gpu.queue.submit([encoder.finish()]);
    out.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    (bytemuck::cast_slice(&out.slice(..).get_mapped_range().unwrap()).to_vec(), cached)
}

#[test]
fn gpu_handle_builds_and_uploads_from_a_worker_thread() {
    for gpu in [Gpu::test_headless(), Gpu::test_headless_wgpu()].into_iter().flatten() {
        let backend = gpu.device.adapter_info().driver;
        let supports_cache = gpu.device.features().contains(rune_gpu::Features::PIPELINE_CACHE);
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        let native = crate::gpu::metal::raw_device(&gpu.device).is_some();
        #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
        let native = false;
        let (values, cached) = worker_builds_on(gpu);
        assert_eq!(values, [3, 5, 7, 9], "on {backend:?}");
        assert!(
            cached || !(native && supports_cache),
            "Rune's native Metal device with PIPELINE_CACHE saves pipeline caches from the worker"
        );
    }
}

#[test]
fn gpu_handle_lets_go_with_its_gpu() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let handle = renderer.gpu_handle().unwrap();
    assert!(!handle.is_lost());
    assert!(handle.with(|_, _| ()).is_some());
    drop(gpu);
    assert!(handle.is_lost(), "Rune dropped its GPU");
    assert!(handle.with(|_, _| ()).is_none(), "a handle never brings the device back");
    assert!(renderer.gpu_handle().unwrap().is_lost(), "and neither does the renderer's");
}

#[test]
fn gpu_handle_reports_a_lost_device() {
    for gpu in [Gpu::test_headless(), Gpu::test_headless_wgpu()].into_iter().flatten() {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let handle = renderer.gpu_handle().unwrap();
        gpu.device.destroy();
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
        assert!(handle.is_lost(), "lost while Rune still holds the GPU");
        assert!(handle.with(|_, _| ()).is_none());
    }
}

#[test]
fn reexported_wgpu_types_match_compose_api() {
    struct ReexportCompositor;

    impl Compositor<()> for ReexportCompositor {
        fn features(&self) -> crate::wgpu::Features {
            crate::wgpu::Features::empty()
        }

        fn render(&mut self, f: &mut Frame<'_, ()>) {
            let _device: &crate::wgpu::Device = f.device;
            let _queue: &crate::wgpu::Queue = f.queue;
            let _encoder: &mut crate::wgpu::CommandEncoder = f.encoder;
            let _target: &crate::wgpu::TextureView = f.target;
            let _format: crate::wgpu::TextureFormat = f.format;
            let _instance: Option<&crate::wgpu::Instance> = f.instance();
            let _adapter: Option<&crate::wgpu::Adapter> = f.adapter();
            if let Some(handle) = f.gpu_handle() {
                handle.with(|device: &crate::wgpu::Device, queue: &crate::wgpu::Queue| {
                    let _ = (device, queue);
                });
            }
        }

        fn summary(&mut self, _device: &crate::wgpu::Device) -> Option<String> {
            None
        }
    }

    let compositor = ReexportCompositor;
    assert_eq!(compositor.features(), crate::wgpu::Features::empty());
}

#[test]
fn frame_request_redraw_schedules_one_follow_up_frame_then_returns_to_idle() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 32, 32);
    let mut rt = Runtime::new((), |_, _| crate::el().size(32.0, 32.0), (32.0, 32.0), Env::default());
    rt.frame(0.0);

    struct OneShot { renders: usize }
    impl Compositor<()> for OneShot {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            self.renders += 1;
            if self.renders == 1 {
                f.request_redraw();
            }
            f.draw_ui();
        }
        fn animating(&self) -> bool { false }
    }

    let mut comp = OneShot { renders: 0 };
    let run_once = |comp: &mut OneShot, rt: &mut Runtime<()>, renderer: &mut Renderer| -> bool {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let keep_going = crate::frame::compositor::render(
            Some(comp),
            rt,
            crate::frame::compositor::CompositorArgs {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut encoder,
                target: &target.view,
                format: OFFSCREEN_FORMAT,
                size: (32, 32),
                dt: 0.0,
                update_ms: 0.0,
                ui: renderer,
            },
        );
        let _ = renderer.submit(&gpu.queue, encoder);
        keep_going
    };

    // Frame 1 requests a single follow-up redraw while `animating()` stays false.
    assert!(run_once(&mut comp, &mut rt, &mut renderer), "request_redraw schedules one follow-up frame");
    assert!(rt.core().frame.compositor_redraw_requested(), "pending until follow-up render begins");
    assert!(!comp.animating());

    // Frame 2 consumes the request and returns to idle automatically.
    assert!(!run_once(&mut comp, &mut rt, &mut renderer), "follow-up frame returns to idle without request_redraw");
    assert!(!rt.core().frame.compositor_redraw_requested());
    assert_eq!(comp.renders, 2);
}

#[test]
fn compositor_sees_playground_stage_appearance_override() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 640, 240);

    #[derive(Default)]
    struct Stage {
        view_dark: std::cell::Cell<Option<bool>>,
    }

    fn stage_view(s: &Stage, cx: &mut Cx<Stage>) -> El {
        s.view_dark.set(Some(cx.system_dark()));
        el().key("dot").size(20.0, 20.0).mark(1)
    }

    let playground = crate::Playground::<()>::new()
        .enabled(true)
        .story(crate::Story::new("Cards/Dot", Stage::default, stage_view));
    let mut rt = App::new(AppSpec::new("pg-compose-dark", (640.0, 240.0), || (), plain_view))
        .playground(playground)
        .headless_runtime((640.0, 240.0), Env::new(false, 1.0));
    rt.frame(0.0);

    #[derive(Default)]
    struct DarkProbe {
        window_dark: Vec<bool>,
        stage_env: Vec<Option<(bool, f32)>>,
    }

    impl Compositor<()> for DarkProbe {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            self.window_dark.push(f.rt.env.system_dark);
            self.stage_env.push(f.rt.playground_env().map(|env| (env.system_dark, env.scale)));
            f.draw_ui();
        }
    }

    let mut comp = DarkProbe::default();
    let render_once = |comp: &mut DarkProbe, rt: &mut Runtime<()>, renderer: &mut Renderer| {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        assert!(!crate::frame::compositor::render(
            Some(comp),
            rt,
            crate::frame::compositor::CompositorArgs {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut encoder,
                target: &target.view,
                format: OFFSCREEN_FORMAT,
                size: (640, 240),
                dt: 0.0,
                update_ms: 0.0,
                ui: renderer,
            },
        ));
        let _ = renderer.submit(&gpu.queue, encoder);
    };

    let click_theme = |rt: &mut Runtime<()>| {
        let r = rt.elements().into_iter()
            .find(|e| e.key.as_deref() == Some("playground-theme") && !e.exiting)
            .expect("playground-theme button")
            .rect;
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    };

    // Closed playground: compositor receives None and the light host window.
    render_once(&mut comp, &mut rt, &mut renderer);

    // Open story in a light window: stage starts light, matching the story view.
    rt.open_playground("Cards/Dot", None);
    assert_eq!(rt.playground_state::<Stage>().and_then(|s| s.view_dark.get()), Some(false));
    render_once(&mut comp, &mut rt, &mut renderer);

    // Click playground-theme to switch the stage dark while the host window stays light.
    click_theme(&mut rt);
    assert_eq!(rt.playground_state::<Stage>().and_then(|s| s.view_dark.get()), Some(true));
    render_once(&mut comp, &mut rt, &mut renderer);

    // Click playground-theme again to switch the stage back to light.
    click_theme(&mut rt);
    assert_eq!(rt.playground_state::<Stage>().and_then(|s| s.view_dark.get()), Some(false));
    render_once(&mut comp, &mut rt, &mut renderer);

    // Closing the playground returns playground_env() to None.
    rt.update(|_, tx| tx.close_playground());
    rt.frame(1.0 / 60.0);
    render_once(&mut comp, &mut rt, &mut renderer);

    assert_eq!(comp.window_dark, vec![false, false, false, false, false]);
    assert_eq!(
        comp.stage_env,
        vec![None, Some((false, 1.0)), Some((true, 1.0)), Some((false, 1.0)), None],
    );
}
