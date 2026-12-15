use rune::Env;
use rune::compose::{Compositor, Frame};
use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::runtime::Runtime;

use crate::knobs::{Scene, specs};
use crate::{Lab, ui};

use super::{LabGfx, LitRun, LitRunKind, apply_opacity, interleaved_lit_bounds, push_lit_run};

fn draw_on(gfx: &mut LabGfx, rt: &mut Runtime<Lab>, gpu: &Gpu, ui_ren: &mut Renderer, off: &Offscreen, dt: f64) {
    rt.frame(dt);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let mut frame = Frame {
        device: &gpu.device,
        queue: &gpu.queue,
        encoder: &mut encoder,
        target: &off.view,
        format: OFFSCREEN_FORMAT,
        size: (off.width, off.height),
        dt,
        update_ms: 0.0,
        rt,
        ui: ui_ren,
    };
    gfx.render(&mut frame);
    ui_ren.submit(&gpu.queue, encoder);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
}

static GPU_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn apply_opacity_preserves_windfoil_glyph_outline_record_in_border() {
    use rune::render::{Instance, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_RECT, NO_CLIP};

    let glyph = Instance {
        rect: [10.0, 20.0, 9.0, 14.0],
        radii: [10.5, 31.0, 0.006, 1.0],
        fill: [0.4, 0.8, 0.6, 1.0],
        border: [4172.0, 128.0, 0.25, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 0.6],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let faded_glyph = apply_opacity(&glyph, 0.5);
    assert_eq!(faded_glyph.fill, [0.2, 0.4, 0.3, 0.5]);
    assert_eq!(faded_glyph.border, glyph.border, "Windfoil outline record metadata in border must not be scaled by opacity");

    let wrapped_img = Instance {
        border: [12.0, 24.0, 64.0, 48.0],
        params: [0.0, KIND_IMAGE, 0.0, 3.0],
        ..glyph
    };
    assert_eq!(apply_opacity(&wrapped_img, 0.5).border, wrapped_img.border, "wrapped image placement rect in border must not be scaled");

    let box_inst = Instance {
        border: [0.2, 0.4, 0.6, 0.8],
        params: [1.0, KIND_RECT, 0.0, 1.0],
        ..glyph
    };
    let faded_box = apply_opacity(&box_inst, 0.5);
    assert_eq!(faded_box.border, [0.1, 0.2, 0.3, 0.4]);
    assert_eq!(faded_box.params[3], 0.5);

    let grad = Instance {
        border: [0.2, 0.4, 0.6, 0.8],
        uv: [0.8, 0.6, 0.4, 1.0],
        params: [1.0, KIND_GRADIENT, 0.0, 1.0],
        ..glyph
    };
    let faded_grad = apply_opacity(&grad, 0.5);
    assert_eq!(faded_grad.border, [0.1, 0.2, 0.3, 0.4]);
    assert_eq!(faded_grad.uv, [0.4, 0.3, 0.2, 0.5]);
    assert_eq!(faded_grad.params[3], 0.5);
}

#[test]
fn lab_gfx_rebuilds_resources_and_hdr_format_when_device_key_changes() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = (320, 200);
    let mut lab = Lab::new();
    lab.scene = Scene::Lens;
    let frost = specs(Scene::Lens).iter().position(|k| k.id == "frost").unwrap();
    lab.vals[Scene::Lens.idx()][frost] = 1.0;

    let mut rt = Runtime::new(lab, ui::view, (size.0 as f32, size.1 as f32), Env::default());
    rt.track_marks = true;

    let mut gfx = LabGfx::default();

    // First frame on device 1 (lens-frost scene).
    let Some(gpu1) = Gpu::test_headless() else { return };
    let mut ui1 = Renderer::new(&gpu1.device, OFFSCREEN_FORMAT);
    ui1.attach_text(&mut rt.text.atlas);
    let off1 = Offscreen::new(&gpu1.device, size.0, size.1);
    draw_on(&mut gfx, &mut rt, &gpu1, &mut ui1, &off1, 0.0);
    let key1 = ui1.device_key();
    assert_eq!(gfx.res.as_ref().unwrap().device_key, key1);

    // Replace the device and renderer at the same viewport size and target format,
    // then switch to the lit Lamp scene.
    let Some(gpu2) = Gpu::test_headless() else { return };
    let mut ui2 = Renderer::new(&gpu2.device, OFFSCREEN_FORMAT);
    let key2 = ui2.device_key();
    assert_ne!(key1, key2);
    let off2 = Offscreen::new(&gpu2.device, size.0, size.1);
    drop((off1, ui1, gpu1));
    rt.text.atlas.invalidate();
    rt.images.invalidate();
    ui2.attach_text(&mut rt.text.atlas);
    rt.state.scene = Scene::Lamp;
    rt.invalidate();

    draw_on(&mut gfx, &mut rt, &gpu2, &mut ui2, &off2, 1.0 / 60.0);
    assert_eq!(gfx.res.as_ref().unwrap().device_key, key2);
    assert!(!gpu2.is_lost());
}

#[test]
fn lab_gfx_release_gpu_drops_resources_and_rebuilds_cleanly() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = (320, 200);
    let mut lab = Lab::new();
    lab.scene = Scene::Lens;
    let frost = specs(Scene::Lens).iter().position(|k| k.id == "frost").unwrap();
    lab.vals[Scene::Lens.idx()][frost] = 1.0;

    let mut rt = Runtime::new(lab, ui::view, (size.0 as f32, size.1 as f32), Env::default());
    rt.track_marks = true;

    let mut gfx = LabGfx::default();
    let Some(gpu1) = Gpu::test_headless() else { return };
    let mut ui1 = Renderer::new(&gpu1.device, OFFSCREEN_FORMAT);
    ui1.attach_text(&mut rt.text.atlas);
    let off1 = Offscreen::new(&gpu1.device, size.0, size.1);
    draw_on(&mut gfx, &mut rt, &gpu1, &mut ui1, &off1, 0.0);
    assert!(gfx.res.is_some());

    drop((off1, ui1, gpu1));
    gfx.release_gpu();
    assert!(gfx.res.is_none(), "release_gpu must drop LabGfx::res before a replacement device is created");

    let Some(gpu2) = Gpu::test_headless() else { return };
    let mut ui2 = Renderer::new(&gpu2.device, OFFSCREEN_FORMAT);
    rt.text.atlas.invalidate();
    rt.images.invalidate();
    ui2.attach_text(&mut rt.text.atlas);
    let off2 = Offscreen::new(&gpu2.device, size.0, size.1);
    draw_on(&mut gfx, &mut rt, &gpu2, &mut ui2, &off2, 1.0 / 60.0);
    assert_eq!(gfx.res.as_ref().unwrap().device_key, ui2.device_key());
    assert!(!gpu2.is_lost());
}

/// Off-screen Windows D3D12 proof on an AMD hardware adapter: after `ID3D12Device5::RemoveDevice`,
/// D3D12 keeps the removed singleton device alive while `LabGfx::res` still holds resources on it,
/// blocking recreation on AMD; calling `Compositor::release_gpu` drops `LabGfx::res` so the next
/// device on the same AMD hardware adapter succeeds and renders cleanly without falling back to WARP.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[test]
fn amd_removed_device_recreation_needs_release_gpu() {
    use windows::Win32::Graphics::Direct3D12::ID3D12Device5;
    use windows::core::Interface;

    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let instance = Gpu::instance();
    let find_amd = || {
        rune_core::task::block_on(instance.enumerate_adapters(rune_gpu::Backends::DX12))
            .into_iter()
            .find(|a| {
                let info = a.get_info();
                info.vendor == 0x1002 && info.device_type != rune_gpu::DeviceType::Cpu
            })
    };
    let Some(amd1) = find_amd() else {
        eprintln!("skipped: no AMD DX12 hardware adapter on this machine");
        return;
    };

    let request_amd = |adapter: &rune_gpu::Adapter| -> Result<(rune_gpu::Device, rune_gpu::Queue), String> {
        let optional = rune_gpu::Features::TIMESTAMP_QUERY
            | rune_gpu::Features::DUAL_SOURCE_BLENDING
            | rune_gpu::Features::PASSTHROUGH_SHADERS;
        let required_features = adapter.features() & optional;
        let limits = adapter.limits();
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("lab-amd-release-test"),
            required_features,
            required_limits: rune_gpu::Limits::default()
                .using_resolution(limits.clone())
                .using_alignment(limits),
            experimental_features: Default::default(),
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            trace: Default::default(),
        }))
        .map_err(|e| e.to_string())
    };

    let device_removed_reason = |device: &rune_gpu::Device| -> Option<String> {
        // SAFETY: inspecting the live DX12 HAL device's removal reason.
        unsafe { device.as_hal::<rune_gpu::hal::api::Dx12>() }
            .and_then(|hal| unsafe { hal.raw_device().GetDeviceRemovedReason() }.err().map(|e| format!("{e:?}")))
    };
    let device_is_removed = |device: &rune_gpu::Device| -> bool {
        device_removed_reason(device).is_some()
    };

    let size = (320, 200);
    let mut lab = Lab::new();
    lab.scene = Scene::Lens;
    let frost = specs(Scene::Lens).iter().position(|k| k.id == "frost").unwrap();
    lab.vals[Scene::Lens.idx()][frost] = 1.0;

    let mut rt = Runtime::new(lab, ui::view, (size.0 as f32, size.1 as f32), Env::default());
    rt.track_marks = true;
    let mut gfx = LabGfx::default();

    // 1. Render a lens-frost frame on the real AMD hardware DX12 adapter.
    let (dev1, queue1) = request_amd(&amd1).expect("initial AMD device creation must succeed");
    let mut ui1 = Renderer::new(&dev1, OFFSCREEN_FORMAT);
    ui1.attach_text(&mut rt.text.atlas);
    let off1 = Offscreen::new(&dev1, size.0, size.1);
    rt.frame(0.0);
    {
        let mut encoder = dev1.create_command_encoder(&Default::default());
        let mut frame = Frame {
            device: &dev1,
            queue: &queue1,
            encoder: &mut encoder,
            target: &off1.view,
            format: OFFSCREEN_FORMAT,
            size: (off1.width, off1.height),
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut ui1,
        };
        gfx.render(&mut frame);
        ui1.submit(&queue1, encoder);
    }
    dev1.poll(rune_gpu::PollType::wait_indefinitely()).ok();
    assert!(gfx.res.is_some());

    // 2. Remove the AMD D3D12 device on purpose, then drop Rune's own surface/renderer/device
    // while LabGfx still owns LabGfx::res (the exact pre-fix Host::reattach state).
    // SAFETY: triggering intentional device removal on the test's own DX12 device.
    unsafe {
        let hal = dev1.as_hal::<rune_gpu::hal::api::Dx12>().expect("DX12 device");
        let dev5: ID3D12Device5 = hal.raw_device().cast().expect("ID3D12Device5");
        dev5.RemoveDevice();
    }
    // Drop the old adapter too, just like `self.gpu = None` drops `Gpu { adapter, device, queue }`:
    // `wgpu_hal::dx12::Adapter` holds an `ID3D12Device` ref, so reattach re-exposes the adapter.
    drop((off1, ui1, queue1, dev1, amd1));

    // While LabGfx::res is still held, re-exposing and creating a device on the same AMD adapter
    // either fails or hands back the removed singleton device.
    let blocked_while_held = match find_amd() {
        None => true,
        Some(probe_amd) => match request_amd(&probe_amd) {
            Err(_) => {
                drop(probe_amd);
                true
            }
            Ok((probe_dev, probe_q)) => {
                let removed = device_is_removed(&probe_dev);
                drop((probe_q, probe_dev, probe_amd));
                removed
            }
        },
    };
    assert!(blocked_while_held, "AMD D3D12 device recreation must be blocked while LabGfx::res holds removed-device resources");

    // 3. Call Compositor::release_gpu() (as Host::reattach now does after self.gpu = None), then
    // recreate on the same AMD hardware adapter and render cleanly.
    gfx.release_gpu();
    assert!(gfx.res.is_none(), "release_gpu must drop LabGfx::res");

    let amd2 = find_amd().expect("AMD adapter must be re-exposable after release_gpu");
    let (dev2, queue2) = request_amd(&amd2).expect("AMD device recreation must succeed after release_gpu");
    assert!(!device_is_removed(&dev2), "new AMD device must be live, not removed");
    let info2 = amd2.get_info();
    assert_eq!(info2.vendor, 0x1002);
    assert_ne!(info2.device_type, rune_gpu::DeviceType::Cpu, "recovered device must stay on hardware AMD, not WARP");

    let mut ui2 = Renderer::new(&dev2, OFFSCREEN_FORMAT);
    rt.text.atlas.invalidate();
    rt.images.invalidate();
    ui2.attach_text(&mut rt.text.atlas);
    let off2 = Offscreen::new(&dev2, size.0, size.1);
    // Render a lens-frost frame on the recovered AMD hardware device.
    rt.frame(1.0 / 60.0);
    {
        let mut encoder = dev2.create_command_encoder(&Default::default());
        let mut frame = Frame {
            device: &dev2,
            queue: &queue2,
            encoder: &mut encoder,
            target: &off2.view,
            format: OFFSCREEN_FORMAT,
            size: (off2.width, off2.height),
            dt: 1.0 / 60.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut ui2,
        };
        gfx.render(&mut frame);
        ui2.submit(&queue2, encoder);
    }
    dev2.poll(rune_gpu::PollType::wait_indefinitely()).ok();
    let reason = device_removed_reason(&dev2);
    assert!(reason.is_none(), "recovered AMD device failed to render lens-frost: {reason:?}");
    assert_eq!(gfx.res.as_ref().unwrap().device_key, ui2.device_key());
}

/// Off-screen Windows D3D12 proof on the AMD hardware adapter: 3 `ID3D12Device5::RemoveDevice`
/// removals separated by 10 s on a synthetic clock (with `release_gpu()` and a healthy `lens-frost`
/// frame between each) keep attempts 1-2 on AMD hardware, switch attempt 3 to WARP
/// (`DeviceType::Cpu`) via `rune_gpu::pick::pick_software` and render cleanly, and 3 subsequent
/// WARP removals 10 s apart reach `LossEffect::GiveUp`.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[test]
fn amd_repeated_removals_fall_back_to_warp_then_give_up() {
    use std::time::Duration;
    use rune_gpu::fallback::{GpuMode, LossEffect, LossEvent, LossState, Policy, step_loss};
    use windows::Win32::Graphics::Direct3D12::ID3D12Device5;
    use windows::core::Interface;

    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let instance = Gpu::instance();
    let find_amd = || {
        rune_core::task::block_on(instance.enumerate_adapters(rune_gpu::Backends::DX12))
            .into_iter()
            .find(|a| {
                let info = a.get_info();
                info.vendor == 0x1002 && info.device_type != rune_gpu::DeviceType::Cpu
            })
    };
    let Some(initial_amd) = find_amd() else {
        eprintln!("skipped: no AMD DX12 hardware adapter on this machine");
        return;
    };

    let open_device = |adapter: &rune_gpu::Adapter| -> (rune_gpu::Device, rune_gpu::Queue) {
        let optional = rune_gpu::Features::TIMESTAMP_QUERY
            | rune_gpu::Features::DUAL_SOURCE_BLENDING
            | rune_gpu::Features::PASSTHROUGH_SHADERS;
        let required_features = adapter.features() & optional;
        let limits = adapter.limits();
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("lab-amd-fallback-test"),
            required_features,
            required_limits: rune_gpu::Limits::default()
                .using_resolution(limits.clone())
                .using_alignment(limits),
            experimental_features: Default::default(),
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            trace: Default::default(),
        }))
        .expect("device creation must succeed")
    };

    let remove_d3d12 = |device: &rune_gpu::Device| {
        // SAFETY: triggering intentional device removal on the test's own DX12 device.
        unsafe {
            let hal = device.as_hal::<rune_gpu::hal::api::Dx12>().expect("DX12 device");
            let dev5: ID3D12Device5 = hal.raw_device().cast().expect("ID3D12Device5");
            dev5.RemoveDevice();
        }
    };

    let is_removed = |device: &rune_gpu::Device| -> bool {
        // SAFETY: inspecting the test's own DX12 device removal status.
        unsafe { device.as_hal::<rune_gpu::hal::api::Dx12>() }
            .is_some_and(|hal| unsafe { hal.raw_device().GetDeviceRemovedReason() }.is_err())
    };

    let size = (320, 200);
    let mut lab = Lab::new();
    lab.scene = Scene::Lens;
    let frost = specs(Scene::Lens).iter().position(|k| k.id == "frost").unwrap();
    lab.vals[Scene::Lens.idx()][frost] = 1.0;
    let mut rt = Runtime::new(lab, ui::view, (size.0 as f32, size.1 as f32), Env::default());
    rt.track_marks = true;
    let mut gfx = LabGfx::default();

    let render_frame = |gfx: &mut LabGfx, rt: &mut Runtime<Lab>, dev: &rune_gpu::Device, queue: &rune_gpu::Queue, ui_ren: &mut Renderer, off: &Offscreen, dt: f64| {
        rt.frame(dt);
        let mut encoder = dev.create_command_encoder(&Default::default());
        let mut frame = Frame {
            device: dev,
            queue,
            encoder: &mut encoder,
            target: &off.view,
            format: OFFSCREEN_FORMAT,
            size: (off.width, off.height),
            dt,
            update_ms: 0.0,
            rt,
            ui: ui_ren,
        };
        gfx.render(&mut frame);
        ui_ren.submit(queue, encoder);
        dev.poll(rune_gpu::PollType::wait_indefinitely()).ok();
        assert!(!is_removed(dev), "healthy frame must complete without device removal");
    };

    // Start healthy on AMD hardware.
    let mut adapter = initial_amd;
    let (mut dev, mut queue) = open_device(&adapter);
    let mut ui_ren = Renderer::new(&dev, OFFSCREEN_FORMAT);
    ui_ren.attach_text(&mut rt.text.atlas);
    let mut off = Offscreen::new(&dev, size.0, size.1);
    render_frame(&mut gfx, &mut rt, &dev, &queue, &mut ui_ren, &off, 0.0);

    let mut now = rune::time::now();
    let mut loss_state = LossState::default();

    // 3 AMD removals separated by 10 s with a healthy off-screen frame between each:
    // attempts 1-2 stay on AMD hardware, attempt 3 switches to WARP (DeviceType::Cpu).
    for attempt in 1u8..=3 {
        now += Duration::from_secs(10);
        remove_d3d12(&dev);
        drop((off, ui_ren, queue, dev, adapter));
        gfx.release_gpu();
        rt.text.atlas.invalidate();
        rt.images.invalidate();

        let effect = step_loss(
            &mut loss_state,
            LossEvent::Replace { now, policy: Policy::Automatic, software_available: true },
        )
        .into_iter()
        .next()
        .expect("step_loss must emit an effect");

        if attempt < 3 {
            assert_eq!(effect, LossEffect::Replace { mode: GpuMode::Hardware, switched_to_software: false });
            adapter = find_amd().expect("AMD adapter must recover after release_gpu");
            let info = adapter.get_info();
            assert_eq!(info.vendor, 0x1002);
            assert_ne!(info.device_type, rune_gpu::DeviceType::Cpu, "attempt {attempt} must stay on AMD hardware");
        } else {
            assert_eq!(effect, LossEffect::Replace { mode: GpuMode::Software, switched_to_software: true });
            let pick = rune_gpu::pick::pick_software(&instance, None)
                .expect("Windows DX12 must pick WARP on software fallback");
            adapter = pick.adapter;
            assert_eq!(adapter.get_info().device_type, rune_gpu::DeviceType::Cpu, "attempt 3 must switch to WARP");
        }

        let (next_dev, next_queue) = open_device(&adapter);
        dev = next_dev;
        queue = next_queue;
        ui_ren = Renderer::new(&dev, OFFSCREEN_FORMAT);
        ui_ren.attach_text(&mut rt.text.atlas);
        off = Offscreen::new(&dev, size.0, size.1);
        render_frame(&mut gfx, &mut rt, &dev, &queue, &mut ui_ren, &off, 1.0 / 60.0);
    }

    // 3 WARP removals separated by 10 s: attempts 1-2 stay on WARP, attempt 3 gives up.
    for warp_attempt in 1u8..=3 {
        now += Duration::from_secs(10);
        remove_d3d12(&dev);
        drop((off, ui_ren, queue, dev, adapter));
        gfx.release_gpu();
        rt.text.atlas.invalidate();
        rt.images.invalidate();

        let effect = step_loss(
            &mut loss_state,
            LossEvent::Replace { now, policy: Policy::Automatic, software_available: true },
        )
        .into_iter()
        .next()
        .expect("step_loss must emit an effect");

        if warp_attempt < 3 {
            assert_eq!(effect, LossEffect::Replace { mode: GpuMode::Software, switched_to_software: false });
            let pick = rune_gpu::pick::pick_software(&instance, None)
                .expect("WARP must remain available for retries");
            adapter = pick.adapter;
            assert_eq!(adapter.get_info().device_type, rune_gpu::DeviceType::Cpu);
            let (next_dev, next_queue) = open_device(&adapter);
            dev = next_dev;
            queue = next_queue;
            ui_ren = Renderer::new(&dev, OFFSCREEN_FORMAT);
            ui_ren.attach_text(&mut rt.text.atlas);
            off = Offscreen::new(&dev, size.0, size.1);
            render_frame(&mut gfx, &mut rt, &dev, &queue, &mut ui_ren, &off, 1.0 / 60.0);
        } else {
            assert_eq!(effect, LossEffect::GiveUp, "3rd WARP removal must reach GiveUp");
            assert_eq!(loss_state, LossState::GivenUp);
            break;
        }
    }
}

#[test]
fn lab_gfx_records_fx_uploads_into_frame_encoder() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = (320, 200);
    let mut lab = Lab::new();
    lab.scene = Scene::Lens;
    let frost = specs(Scene::Lens).iter().position(|k| k.id == "frost").unwrap();
    lab.vals[Scene::Lens.idx()][frost] = 1.0;

    let mut rt = Runtime::new(lab, ui::view, (size.0 as f32, size.1 as f32), Env::default());
    rt.track_marks = true;

    let mut gfx = LabGfx::default();
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut ui_ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    ui_ren.attach_text(&mut rt.text.atlas);
    let off = Offscreen::new(&gpu.device, size.0, size.1);

    draw_on(&mut gfx, &mut rt, &gpu, &mut ui_ren, &off, 0.0);
    draw_on(&mut gfx, &mut rt, &gpu, &mut ui_ren, &off, 1.0 / 60.0);

    let stats = gfx.res.as_ref().unwrap().fx.upload_stats().unwrap();
    assert_eq!(stats.submits, 0, "lab must record fx uploads into the frame encoder: {stats:?}");
    assert!(stats.writes >= 2, "expected fx uploads across frames: {stats:?}");
    assert!(stats.direct == stats.writes || stats.flushes >= 2, "staged uploads must flush into encoder: {stats:?}");
    assert!(!gpu.is_lost());
}

#[test]
fn lit_runs_coalesce_and_detect_interleaving() {
    let build = |kinds: &[LitRunKind]| {
        let mut runs = Vec::new();
        for (i, &k) in kinds.iter().enumerate() {
            push_lit_run(&mut runs, k, i as u32);
        }
        runs
    };

    assert_eq!(interleaved_lit_bounds(&build(&[])), None);

    let only_base = build(&[LitRunKind::Base, LitRunKind::Base]);
    assert_eq!(only_base, vec![LitRun { kind: LitRunKind::Base, start: 0, end: 2 }]);
    assert_eq!(interleaved_lit_bounds(&only_base), None);

    let only_text = build(&[LitRunKind::Text, LitRunKind::Text]);
    assert_eq!(only_text, vec![LitRun { kind: LitRunKind::Text, start: 0, end: 2 }]);
    assert_eq!(interleaved_lit_bounds(&only_text), None);

    // card -> label does not require two-bucket merge.
    let card_then_label = build(&[LitRunKind::Base, LitRunKind::Base, LitRunKind::Text]);
    assert_eq!(
        card_then_label,
        vec![
            LitRun { kind: LitRunKind::Base, start: 0, end: 2 },
            LitRun { kind: LitRunKind::Text, start: 2, end: 3 },
        ]
    );
    assert_eq!(interleaved_lit_bounds(&card_then_label), None);

    // label -> card requires two-bucket merge.
    let label_then_card = build(&[LitRunKind::Text, LitRunKind::Base]);
    assert_eq!(interleaved_lit_bounds(&label_then_card), Some((0, 1)));

    // card -> label -> card -> trailing label bounds only the interleaved span.
    let interleaved = build(&[
        LitRunKind::Base,
        LitRunKind::Text,
        LitRunKind::Text,
        LitRunKind::Base,
        LitRunKind::Text,
    ]);
    assert_eq!(
        interleaved,
        vec![
            LitRun { kind: LitRunKind::Base, start: 0, end: 1 },
            LitRun { kind: LitRunKind::Text, start: 1, end: 3 },
            LitRun { kind: LitRunKind::Base, start: 3, end: 4 },
            LitRun { kind: LitRunKind::Text, start: 4, end: 5 },
        ]
    );
    assert_eq!(interleaved_lit_bounds(&interleaved), Some((1, 2)));
}

#[test]
fn two_bucket_porter_duff_matches_direct_painter_order() {
    let irr = [0.62_f32, 0.63, 0.70];
    let diff = [0.18_f32, 0.14, 0.10];
    let albedo_floor = 0.07_f32;
    let spec = [0.12_f32, 0.11, 0.09];
    let tf = [0.82_f32, 0.82, 0.82];
    let text_spec = 0.15_f32;
    let airc = [0.05_f32, 0.04, 0.03];

    let lit_base = |rgb: [f32; 3]| -> [f32; 3] {
        std::array::from_fn(|c| rgb[c] * irr[c] + (rgb[c] + albedo_floor) * diff[c] + spec[c])
    };
    let lit_text_straight = |rgb: [f32; 3]| -> [f32; 3] {
        std::array::from_fn(|c| rgb[c] * tf[c] + spec[c] * text_spec)
    };
    let src_over = |dst: [f32; 4], src: [f32; 4]| -> [f32; 4] {
        let inv = 1.0 - src[3];
        [
            src[0] + dst[0] * inv,
            src[1] + dst[1] * inv,
            src[2] + dst[2] * inv,
            src[3] + dst[3] * inv,
        ]
    };
    let dst_out = |dst: [f32; 4], a: f32| -> [f32; 4] {
        let inv = 1.0 - a;
        [dst[0] * inv, dst[1] * inv, dst[2] * inv, dst[3] * inv]
    };

    let stage = [0.05_f32, 0.10, 0.90];
    let cases: &[(&str, &[(LitRunKind, [f32; 3], f32)])] = &[
        ("label -> opaque card", &[
            (LitRunKind::Text, [1.0, 0.0, 0.0], 1.0),
            (LitRunKind::Base, [0.0, 1.0, 0.0], 1.0),
        ]),
        ("card -> label", &[
            (LitRunKind::Base, [0.0, 1.0, 0.0], 1.0),
            (LitRunKind::Text, [1.0, 0.0, 0.0], 0.75),
        ]),
        ("opaque label -> half-alpha card", &[
            (LitRunKind::Text, [1.0, 0.0, 0.0], 1.0),
            (LitRunKind::Base, [0.0, 1.0, 0.0], 0.5),
        ]),
        ("fractional label -> half-alpha card", &[
            (LitRunKind::Text, [1.0, 0.2, 0.1], 0.4),
            (LitRunKind::Base, [0.1, 0.9, 0.2], 0.5),
        ]),
        ("card -> label -> half-alpha card -> trailing label", &[
            (LitRunKind::Base, [0.2, 0.2, 0.8], 0.8),
            (LitRunKind::Text, [1.0, 0.0, 0.0], 1.0),
            (LitRunKind::Base, [0.0, 1.0, 0.0], 0.5),
            (LitRunKind::Text, [0.9, 0.8, 0.1], 0.5),
        ]),
    ];

    for &(name, layers) in cases {
        // Direct painter-order reference under single-layer lighting.
        let mut expected: [f32; 3] = std::array::from_fn(|c| lit_base(stage)[c] + airc[c]);
        for &(kind, rgb, a) in layers {
            let fg: [f32; 3] = match kind {
                LitRunKind::Base => std::array::from_fn(|c| lit_base(rgb)[c] + airc[c]),
                LitRunKind::Text => std::array::from_fn(|c| lit_text_straight(rgb)[c] + airc[c] * 0.4),
            };
            expected = std::array::from_fn(|c| fg[c] * a + expected[c] * (1.0 - a));
        }

        // Two-bucket algorithm (including trailing-text direct draw skipping base_vis erase).
        let mut runs = Vec::new();
        for (i, &(kind, _, _)) in layers.iter().enumerate() {
            push_lit_run(&mut runs, kind, i as u32);
        }
        let mut base_vis = [stage[0], stage[1], stage[2], 1.0];
        let mut text_vis = [0.0_f32; 4];
        if let Some((first_text, last_base)) = interleaved_lit_bounds(&runs) {
            for run in &runs[..first_text] {
                for &(_, rgb, a) in &layers[run.start as usize..run.end as usize] {
                    base_vis = src_over(base_vis, [rgb[0] * a, rgb[1] * a, rgb[2] * a, a]);
                }
            }
            for (idx, run) in runs.iter().enumerate().skip(first_text) {
                let mut scratch = [0.0_f32; 4];
                for &(_, rgb, a) in &layers[run.start as usize..run.end as usize] {
                    scratch = src_over(scratch, [rgb[0] * a, rgb[1] * a, rgb[2] * a, a]);
                }
                if idx > last_base {
                    text_vis = src_over(text_vis, scratch);
                    continue;
                }
                match run.kind {
                    LitRunKind::Base => {
                        base_vis = src_over(base_vis, scratch);
                        text_vis = dst_out(text_vis, scratch[3]);
                    }
                    LitRunKind::Text => {
                        text_vis = src_over(text_vis, scratch);
                        base_vis = dst_out(base_vis, scratch[3]);
                    }
                }
            }
        } else {
            for &(kind, rgb, a) in layers {
                let p = [rgb[0] * a, rgb[1] * a, rgb[2] * a, a];
                match kind {
                    LitRunKind::Base => base_vis = src_over(base_vis, p),
                    LitRunKind::Text => text_vis = src_over(text_vis, p),
                }
            }
        }
        let base_straight = if base_vis[3] > 0.0001 {
            [base_vis[0] / base_vis[3], base_vis[1] / base_vis[3], base_vis[2] / base_vis[3]]
        } else {
            [0.0; 3]
        };
        let col_base = lit_base(base_straight);
        let actual: [f32; 3] = std::array::from_fn(|c| {
            col_base[c] * (1.0 - text_vis[3])
                + text_vis[c] * tf[c]
                + spec[c] * text_vis[3] * text_spec
                + airc[c] * (1.0 - 0.6 * text_vis[3])
        });

        for c in 0..3 {
            assert!(
                (actual[c] - expected[c]).abs() < 1e-5,
                "{name}: channel {c} mismatch: actual={actual:?} expected={expected:?}",
            );
        }
    }
}

const SOLID_GLYPH: rune::Icon = rune::Icon {
    name: "lab-test-solid-glyph",
    view: 16.0,
    body: r#"<rect x="0" y="0" width="16" height="16" fill="currentColor"/>"#,
};

fn ambient_only_lamp() -> Lab {
    let mut lab = Lab::new();
    lab.scene = Scene::Lamp;
    lab.lamp = [5000.0, 5000.0];
    let set = |lab: &mut Lab, id: &str, v: f32| {
        let idx = specs(Scene::Lamp).iter().position(|k| k.id == id).unwrap();
        lab.vals[Scene::Lamp.idx()][idx] = v;
    };
    set(&mut lab, "intensity", 0.0);
    set(&mut lab, "fill", 0.0);
    set(&mut lab, "bounce", 0.0);
    lab
}

fn draw_and_read(gfx: &mut LabGfx, rt: &mut Runtime<Lab>, gpu: &Gpu, ui_ren: &mut Renderer, off: &Offscreen, dt: f64) -> Vec<u8> {
    rt.frame(dt);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let mut frame = Frame {
        device: &gpu.device,
        queue: &gpu.queue,
        encoder: &mut encoder,
        target: &off.view,
        format: OFFSCREEN_FORMAT,
        size: (off.width, off.height),
        dt,
        update_ms: 0.0,
        rt,
        ui: ui_ren,
    };
    gfx.render(&mut frame);
    off.copy(&mut encoder);
    ui_ren.submit(&gpu.queue, encoder);
    off.read(&gpu.device)
}

fn assert_rgb_near(actual: [u8; 4], expected: [u8; 3], tol: u8, label: &str) {
    assert_eq!(actual[3], 255, "{label}: expected opaque output alpha, got {actual:?}");
    for (ch, name) in [(0, "R"), (1, "G"), (2, "B")] {
        assert!(
            actual[ch].abs_diff(expected[ch]) <= tol,
            "{label}: channel {name} expected {} ± {tol}, got {} (actual={actual:?})",
            expected[ch],
            actual[ch],
        );
    }
}

#[test]
fn lit_lab_preserves_painter_order_for_covered_glyphs() {
    use rune::compose::is_glyph;
    use rune::{Color, Cx, El, el, icon};

    use crate::stage;

    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::test_headless() else { return };

    const STAGE_BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

    fn glyph(x: f32, a: f32) -> El {
        icon(&SOLID_GLYPH, 32.0)
            .absolute(x, 16.0)
            .color(Color { r: 1.0, g: 0.0, b: 0.0, a })
            .mark(stage::mk(Scene::Lamp, 0, 0))
    }

    fn card(x: f32, a: f32) -> El {
        el().absolute(x, 16.0)
            .size(32.0, 32.0)
            .fill(Color { r: 0.0, g: 1.0, b: 0.0, a })
            .mark(stage::mk(Scene::Lamp, stage::mat::FLAT, 0))
    }

    fn interleaved_view(_s: &Lab, _cx: &mut Cx<Lab>) -> El {
        el().key("stage")
            .size(208.0, 64.0)
            .fill(STAGE_BLUE)
            .mark(stage::STAGE_MARK)
            .child(
                el().key("canvas-lamp")
                    .size(208.0, 64.0)
                    .mark(stage::mk(Scene::Lamp, 0, 0))
                    .children(vec![
                        // Tile 0 (x=8): opaque glyph -> opaque card (card wins completely).
                        glyph(8.0, 1.0),
                        card(8.0, 1.0),
                        // Tile 1 (x=48): opaque card -> opaque glyph (glyph stays on top).
                        card(48.0, 1.0),
                        glyph(48.0, 1.0),
                        // Tile 2 (x=88): opaque glyph -> half-alpha card (50/50 glyph & card, zero stage blue leak).
                        glyph(88.0, 1.0),
                        card(88.0, 0.5),
                        // Tile 3 (x=128): half-alpha glyph -> half-alpha card (25% glyph, 50% card, 25% blue stage).
                        glyph(128.0, 0.5),
                        card(128.0, 0.5),
                        // Tile 4 (x=168): opaque glyph -> half-alpha card -> trailing half-alpha glyph (75% glyph, 25% card).
                        glyph(168.0, 1.0),
                        card(168.0, 0.5),
                        glyph(168.0, 0.5),
                    ]),
            )
    }

    fn glyph_only_view(_s: &Lab, _cx: &mut Cx<Lab>) -> El {
        el().key("stage")
            .size(64.0, 64.0)
            .fill(STAGE_BLUE)
            .mark(stage::STAGE_MARK)
            .child(
                el().key("canvas-lamp")
                    .size(64.0, 64.0)
                    .mark(stage::mk(Scene::Lamp, 0, 0))
                    .child(glyph(16.0, 1.0)),
            )
    }

    let size = (208_u32, 64_u32);
    let mut rt = Runtime::new(ambient_only_lamp(), interleaved_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.track_marks = true;
    let mut ui_ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    ui_ren.attach_text(&mut rt.text.atlas);
    let off = Offscreen::new(&gpu.device, size.0, size.1);
    let mut gfx = LabGfx::default();

    let rgba = draw_and_read(&mut gfx, &mut rt, &gpu, &mut ui_ren, &off, 0.0);
    assert!(!gpu.is_lost());
    assert!(gfx.res.as_ref().unwrap().light.is_some(), "expected lit pass to run");
    assert_eq!(rt.instances.iter().filter(|i| is_glyph(i)).count(), 6, "expected 6 glyph instances");

    let px = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * size.0 + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };

    // Scene::Lamp ambient = [0.62, 0.63, 0.70]; default TextPolicy floor = 0.82 (shoulder(0.82) ~= 0.819).
    assert_rgb_near(px(4, 4), [0, 0, 179], 4, "bare blue stage");
    assert_rgb_near(px(24, 32), [0, 161, 0], 4, "label -> opaque card");
    assert_rgb_near(px(64, 32), [209, 0, 0], 4, "opaque card -> label");
    assert_rgb_near(px(104, 32), [105, 80, 0], 4, "opaque label -> half-alpha card");
    assert_rgb_near(px(144, 32), [52, 80, 45], 4, "half-alpha label -> half-alpha card");
    assert_rgb_near(px(184, 32), [157, 40, 0], 4, "opaque label -> half-alpha card -> trailing half-alpha label");

    // Non-interleaved glyph-only lit canvas still lights and renders the glyph.
    let mut rt_text = Runtime::new(ambient_only_lamp(), glyph_only_view, (64.0, 64.0), Env::new(true, 1.0));
    rt_text.track_marks = true;
    let mut ui_text = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    ui_text.attach_text(&mut rt_text.text.atlas);
    let off_text = Offscreen::new(&gpu.device, 64, 64);
    let rgba_text = draw_and_read(&mut gfx, &mut rt_text, &gpu, &mut ui_text, &off_text, 0.0);
    let px_text = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * 64 + x) * 4) as usize;
        [rgba_text[i], rgba_text[i + 1], rgba_text[i + 2], rgba_text[i + 3]]
    };
    assert_rgb_near(px_text(4, 4), [0, 0, 179], 4, "glyph-only bare stage");
    assert_rgb_near(px_text(32, 32), [209, 0, 0], 4, "glyph-only lit label");
    assert!(!gpu.is_lost());
}
