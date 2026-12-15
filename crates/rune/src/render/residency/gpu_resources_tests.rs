//! Unit and headless-GPU tests for per-kind renderer GPU texture and buffer byte accounting.

use std::collections::HashSet;

use super::gpu_resources::{
    GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage,
};
use super::super::*;

#[test]
fn gpu_resource_kind_table_and_size_invariants_hold() {
    assert_eq!(std::mem::size_of::<crate::El>(), 160, "El must remain 160 bytes");
    assert_eq!(
        std::mem::size_of::<crate::runtime::Node>(),
        136,
        "Node must remain 136 bytes"
    );
    assert!(
        std::mem::size_of::<crate::Tx>() <= 400,
        "Tx grew to {} bytes (limit 400)",
        std::mem::size_of::<crate::Tx>()
    );

    assert_eq!(GpuResourceKind::ALL.len(), GpuResourceKind::COUNT);
    let mut names = HashSet::new();
    let mut tex_kinds = 0usize;
    let mut buf_kinds = 0usize;
    for (slot, kind) in GpuResourceKind::ALL.into_iter().enumerate() {
        assert_eq!(kind.index(), slot);
        assert!(names.insert(kind.as_str()), "duplicate kind name {}", kind.as_str());
        assert_ne!(kind.is_texture(), kind.is_buffer());
        match kind.class() {
            GpuResourceClass::Texture => {
                assert_eq!(kind.class().as_str(), "texture");
                assert!(kind.is_texture());
                tex_kinds += 1;
            }
            GpuResourceClass::Buffer => {
                assert_eq!(kind.class().as_str(), "buffer");
                assert!(kind.is_buffer());
                buf_kinds += 1;
            }
        }
    }
    assert_eq!(tex_kinds + buf_kinds, GpuResourceKind::COUNT);
    assert!(tex_kinds >= 10);
    assert_eq!(buf_kinds, 3);
}

#[test]
fn gpu_resource_usage_totals_layer_split_and_summary_format() {
    let mut usage = GpuResourceUsage::new(9, 42);
    assert_eq!(usage.device_epoch, 9);
    assert_eq!(usage.window_id, 42);
    assert!(usage.total().is_empty());
    assert!(usage.texture_totals().is_empty());
    assert!(usage.buffer_totals().is_empty());

    usage.kind_mut(GpuResourceKind::LayerTargetsLive).add(4 * 1024 * 1024, 2);
    usage.kind_mut(GpuResourceKind::LayerTargetsRetained).add(2 * 1024 * 1024, 1);
    usage.kind_mut(GpuResourceKind::LayerTargetsSpare).add(1024 * 1024, 1);
    usage.kind_mut(GpuResourceKind::DamageCopy).add(3 * 1024 * 1024, 1);
    usage.kind_mut(GpuResourceKind::GlyphAtlas).add(512 * 1024, 1);
    usage.kind_mut(GpuResourceKind::ImageAtlas).add(256 * 1024, 2);
    usage.kind_mut(GpuResourceKind::InstanceBuffers).add(64 * 1024, 3);
    usage.kind_mut(GpuResourceKind::UniformBuffers).add(4 * 1024, 5);
    usage.kind_mut(GpuResourceKind::StagingBuffers).add(128 * 1024, 2);

    assert_eq!(
        usage.layer_target_totals(),
        GpuResourceBytes { bytes: 7 * 1024 * 1024, count: 4 }
    );
    assert_eq!(
        usage.texture_totals(),
        GpuResourceBytes {
            bytes: (4 + 2 + 1 + 3) * 1024 * 1024 + (512 + 256) * 1024,
            count: 8,
        }
    );
    assert_eq!(
        usage.buffer_totals(),
        GpuResourceBytes { bytes: (64 + 4 + 128) * 1024, count: 10 }
    );
    assert_eq!(
        usage.total().bytes,
        usage.texture_totals().bytes + usage.buffer_totals().bytes
    );
    assert_eq!(
        usage.total().count,
        usage.texture_totals().count + usage.buffer_totals().count
    );
    assert_eq!(usage.bytes(GpuResourceKind::DamageCopy), 3 * 1024 * 1024);
    assert_eq!(usage.count(GpuResourceKind::DamageCopy), 1);

    let iter_sum = usage.iter().fold(GpuResourceBytes::ZERO, |mut acc, (_, v)| {
        acc.add_assign(v);
        acc
    });
    assert_eq!(iter_sum, usage.total());

    let summary = usage.format_summary();
    assert!(summary.contains("total="));
    assert!(summary.contains("textures="));
    assert!(summary.contains("buffers="));
    assert!(summary.contains("damage_copy="));
    assert!(summary.contains("layer_targets_live="));
    assert!(summary.contains("layer_targets_retained="));
    assert!(summary.contains("layer_targets_spare="));
    assert!(!summary.contains("native_surfaces="), "zero kinds stay omitted");

    // Saturating overflow safety.
    let mut sat = GpuResourceBytes { bytes: u64::MAX - 1, count: u32::MAX - 1 };
    sat.add(10, 10);
    assert_eq!(sat, GpuResourceBytes { bytes: u64::MAX, count: u32::MAX });
}

#[test]
fn tx_read_gpu_resources_and_release_damage_copy_work_on_runtime() {
    use crate::{Cx, El, Env, Runtime, Tx, el};

    #[derive(Default)]
    struct State {
        typed: Option<Option<GpuResourceUsage>>,
        erased: Option<Option<GpuResourceUsage>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("btn")
            .size(80.0, 40.0)
            .on_press(|_: &mut State, tx: &mut Tx| {
                tx.read_gpu_resources(|s: &mut State, usage, _| {
                    s.typed = Some(usage);
                });
                tx.read_gpu_resources_erased(|s, usage, _| {
                    if let Some(s) = s.cast::<State>() {
                        s.erased = Some(usage);
                    }
                });
                tx.release_damage_copy();
            })
    }

    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.gpu_resource_usage(), None);

    // Without a GPU host snapshot, both typed and erased callbacks receive None and release_damage_copy latches.
    rt.click("btn");
    assert_eq!(rt.state.typed, Some(None));
    assert_eq!(rt.state.erased, Some(None));
    assert!(rt.core().take_release_damage_copy());
    assert!(!rt.core().take_release_damage_copy(), "flag clears once taken");

    // Seed a GPU snapshot on RuntimeCore; Runtime::gpu_resource_usage and Tx::read_gpu_resources both see it.
    let mut seeded = GpuResourceUsage::new(3, 77);
    seeded.kind_mut(GpuResourceKind::DamageCopy).add(4 * 1024 * 1024, 1);
    rt.core().set_gpu_resource_usage(Some(seeded));
    assert_eq!(rt.gpu_resource_usage(), Some(seeded));

    rt.state.typed = None;
    rt.state.erased = None;
    rt.click("btn");
    assert_eq!(rt.state.typed, Some(Some(seeded)));
    assert_eq!(rt.state.erased, Some(Some(seeded)));

    // Hosted mode queues reads for the host to sample live instead of running inline during dispatch.
    rt.core().set_gpu_resources_hosted(true);
    rt.state.typed = None;
    rt.state.erased = None;
    rt.click("btn");
    assert_eq!(rt.state.typed, None);
    assert_eq!(rt.state.erased, None);
    assert!(rt.core().has_pending_gpu_resource_reads());

    let mut host_sample = GpuResourceUsage::new(3, 77);
    host_sample.kind_mut(GpuResourceKind::GlyphAtlas).add(512 * 1024, 1);
    let delivered = rt.deliver_gpu_resource_reads_for_test(Some(host_sample));
    assert!(delivered);
    assert!(!rt.core().has_pending_gpu_resource_reads());
    assert_eq!(rt.state.typed, Some(Some(host_sample)));
    assert_eq!(rt.state.erased, Some(Some(host_sample)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn renderer_gpu_resource_usage_tracks_creation_growth_retention_and_release() {
    use crate::{Color, Env, Runtime, el, text};

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);

    // 1. Fresh renderer baseline: glyph atlas page 0, 1x1 image stand-in, instance + uniform buffers.
    let initial = renderer.gpu_resource_usage_for(11);
    assert_eq!(initial.device_epoch, renderer.device_key().as_u64());
    assert_eq!(initial.window_id, 11);
    assert_eq!(
        initial.total().bytes,
        initial.texture_totals().bytes + initial.buffer_totals().bytes
    );
    assert_eq!(
        initial.total().count,
        initial.texture_totals().count + initial.buffer_totals().count
    );
    assert!(initial.bytes(GpuResourceKind::GlyphAtlas) >= 512 * 1024);
    assert_eq!(initial.count(GpuResourceKind::GlyphAtlas), 1);
    assert_eq!(initial.bytes(GpuResourceKind::ImageAtlas), 4);
    assert_eq!(initial.count(GpuResourceKind::ImageAtlas), 1);
    assert!(initial.bytes(GpuResourceKind::InstanceBuffers) > 0);
    assert!(initial.bytes(GpuResourceKind::UniformBuffers) > 0);
    assert!(initial.layer_target_totals().is_empty());
    assert!(initial.kind(GpuResourceKind::DamageCopy).is_empty());

    struct Scene {
        show_cached: bool,
        show_transient: bool,
        show_blur: bool,
        img: crate::Pixels,
    }
    fn view(s: &Scene, _: &mut crate::Cx<Scene>) -> crate::El {
        let mut root = el()
            .size(200.0, 200.0)
            .fill(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 })
            .pixels(&s.img)
            .child(text("GPU resource kind breakdown 0123456789"));
        if s.show_cached {
            root = root.child(
                el().absolute(0.0, 24.0)
                    .size(120.0, 80.0)
                    .fill(Color { r: 0.8, g: 0.2, b: 0.2, a: 1.0 })
                    .opacity(0.95)
                    .key("cached-box")
                    .cache()
                    .child(el().size(64.0, 40.0).fill(Color::WHITE)),
            );
        }
        if s.show_transient {
            root = root.child(
                el().absolute(0.0, 108.0)
                    .size(80.0, 80.0)
                    .fill(Color { r: 0.2, g: 0.8, b: 0.3, a: 1.0 })
                    .opacity(0.5)
                    .rotate(0.05)
                    .blur(4.0)
                    .child(el().size(40.0, 40.0).fill(Color::WHITE)),
            );
        }
        if s.show_blur {
            root = root.child(
                el().absolute(90.0, 108.0)
                    .size(100.0, 60.0)
                    .fill(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.2 })
                    .backdrop_blur(12.0),
            );
        }
        root
    }

    let img = crate::Pixels::new();
    img.set(64, 64, vec![220u8; 64 * 64 * 4]);
    let mut rt = Runtime::new(
        Scene { show_cached: true, show_transient: true, show_blur: true, img },
        view,
        (200.0, 200.0),
        Env::default(),
    );

    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("gpu-res-target"),
        size: rune_gpu::Extent3d { width: 200, height: 200, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view_tex = target.create_view(&Default::default());

    let draw_step = |rt: &mut Runtime<Scene>, renderer: &mut Renderer, t: f64| {
        rt.invalidate();
        rt.frame(t);
        {
            let core = rt.core_mut();
            renderer.upload_images(device, queue, &mut core.images);
            renderer.prepare_ui(device, queue, &mut core.text.atlas, &core.instances, (200, 200));
        }
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &view_tex, rt.clear_color());
        queue.submit([enc.finish()]);
        rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();
    };

    // 2. Active frame: cached layer + blurred transient layer + image + backdrop blur.
    draw_step(&mut rt, &mut renderer, 0.0);
    let active = renderer.gpu_resource_usage();
    assert!(active.total().bytes > initial.total().bytes);
    assert!(active.count(GpuResourceKind::LayerTargetsLive) >= 2);
    assert!(active.bytes(GpuResourceKind::LayerTargetsLive) > 0);
    assert_eq!(active.count(GpuResourceKind::LayerTargetsRetained), 0);
    assert!(active.bytes(GpuResourceKind::LayerBlurScratch) > 0);
    assert!(active.count(GpuResourceKind::LayerBlurScratch) >= 1);
    assert!(active.bytes(GpuResourceKind::BackdropCopies) > 0);
    assert!(active.bytes(GpuResourceKind::BackdropBlurPyramid) > 0);
    assert!(active.bytes(GpuResourceKind::ImageAtlas) > initial.bytes(GpuResourceKind::ImageAtlas));
    assert!(active.bytes(GpuResourceKind::UniformBuffers) > initial.bytes(GpuResourceKind::UniformBuffers));
    assert_eq!(
        active.total().bytes,
        active.texture_totals().bytes + active.buffer_totals().bytes
    );

    // 3. Hide cached & transient layers + blur -> cached moves to retained, transient moves to spare.
    rt.state.show_cached = false;
    rt.state.show_transient = false;
    rt.state.show_blur = false;
    draw_step(&mut rt, &mut renderer, 1.0);
    draw_step(&mut rt, &mut renderer, 2.0);
    let parked = renderer.gpu_resource_usage();
    assert_eq!(parked.count(GpuResourceKind::LayerTargetsLive), 0);
    assert!(
        parked.count(GpuResourceKind::LayerTargetsRetained) >= 1,
        "hidden El::cache target must appear in LayerTargetsRetained: {parked:?}"
    );
    assert!(
        parked.count(GpuResourceKind::LayerTargetsSpare) >= 1,
        "dropped transient layer target must park in LayerTargetsSpare: {parked:?}"
    );
    assert_eq!(
        parked.layer_target_totals().bytes,
        parked.bytes(GpuResourceKind::LayerTargetsLive)
            + parked.bytes(GpuResourceKind::LayerTargetsRetained)
            + parked.bytes(GpuResourceKind::LayerTargetsSpare)
    );

    // 4. Full rest (`give_back(true)` + `trim_uploads()`): retained, spare, blurs, backdrops, staging drop.
    {
        let core = rt.core_mut();
        core.rest();
        renderer.give_back(true, &mut core.text.atlas.resident_caches, &core.images);
        rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();
        renderer.trim_uploads();
    }
    let rested = renderer.gpu_resource_usage();
    assert!(rested.layer_target_totals().is_empty(), "rest drops all layer targets: {rested:?}");
    assert!(rested.kind(GpuResourceKind::LayerBlurScratch).is_empty());
    assert!(rested.kind(GpuResourceKind::BackdropCopies).is_empty());
    assert!(rested.kind(GpuResourceKind::StagingBuffers).is_empty());
    assert!(rested.total().bytes < parked.total().bytes);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn renderer_gpu_resource_usage_tracks_damage_copy_allocation_resize_and_release() {
    use crate::{Color, Env, Runtime, el};

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);

    let mut rt = Runtime::new(
        (),
        |_, _| el().w_full().h_full().fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 }),
        (160.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    let make_target = |w: u32, h: u32| {
        let tex = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("gpu-res-dmg-target"),
            size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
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

    let draw_armed = |rt: &mut Runtime<()>, renderer: &mut Renderer, view: &rune_gpu::TextureView, size: (u32, u32)| {
        let clear = rt.clear_color();
        {
            let core = rt.core_mut();
            renderer.prepare_ui(device, queue, &mut core.text.atlas, &core.instances, size);
        }
        renderer.arm_damage(device, queue, &[[0, 0, 16, 16]], clear, size, OFFSCREEN_FORMAT, true);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(queue, enc);
        rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();
        drawn
    };

    // Frame 1 (priming): deferred retention keeps DamageCopy at 0 B.
    let (_t1, v1) = make_target(160, 100);
    assert_eq!(draw_armed(&mut rt, &mut renderer, &v1, (160, 100)), Ok(KeptDraw::Whole));
    assert_eq!(renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy), GpuResourceBytes::ZERO);

    // Frame 2 (matching size): allocates 160x100 RGBA8 damage copy (64,000 B, count 1).
    assert_eq!(draw_armed(&mut rt, &mut renderer, &v1, (160, 100)), Ok(KeptDraw::Whole));
    assert_eq!(
        renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy),
        GpuResourceBytes { bytes: 160 * 100 * 4, count: 1 }
    );
    assert!(
        renderer.gpu_resource_usage().layer_target_totals().is_empty(),
        "DamageCopy must be reported separately from layer targets"
    );

    // Frame 3 (partial redraw): reuses the same 160x100 damage copy without growing.
    assert_eq!(draw_armed(&mut rt, &mut renderer, &v1, (160, 100)), Ok(KeptDraw::Partial));
    assert_eq!(
        renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy),
        GpuResourceBytes { bytes: 160 * 100 * 4, count: 1 }
    );

    // Resize to 320x200: first frame drops stale copy (0 B), second allocates 320x200 RGBA8 (256,000 B).
    rt.set_viewport((320.0, 200.0), 1.0);
    rt.frame(1.0);
    let (_t2, v2) = make_target(320, 200);
    assert_eq!(draw_armed(&mut rt, &mut renderer, &v2, (320, 200)), Ok(KeptDraw::Whole));
    assert_eq!(renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy), GpuResourceBytes::ZERO);

    assert_eq!(draw_armed(&mut rt, &mut renderer, &v2, (320, 200)), Ok(KeptDraw::Whole));
    assert_eq!(
        renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy),
        GpuResourceBytes { bytes: 320 * 200 * 4, count: 1 }
    );

    // Explicit release drops the retained damage copy cleanly without rebuilding the renderer.
    renderer.release_damage_copy();
    assert_eq!(renderer.gpu_resource_usage().kind(GpuResourceKind::DamageCopy), GpuResourceBytes::ZERO);
}