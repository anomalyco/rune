use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use rune::Env;
use rune::compose::{Compositor, Frame};
use rune::render::{Gpu, KIND_LAYER, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::runtime::Runtime;

use crate::{Cursed, Page, ui};

use super::{Gfx, apply_opacity};

enum TestGpu {
    Real(Gpu),
    Noop(rune_gpu::Device, rune_gpu::Queue),
}

impl TestGpu {
    fn open() -> Option<Self> {
        if let Some(gpu) = Gpu::test_headless() {
            return Some(Self::Real(gpu));
        }
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = rune_gpu::Backends::NOOP;
        desc.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(desc);
        let adapter = poll_ready(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))?.ok()?;
        let (device, queue) = poll_ready(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))?.ok()?;
        Some(Self::Noop(device, queue))
    }

    fn device(&self) -> &rune_gpu::Device {
        match self {
            Self::Real(gpu) => &gpu.device,
            Self::Noop(device, _) => device,
        }
    }

    fn queue(&self) -> &rune_gpu::Queue {
        match self {
            Self::Real(gpu) => &gpu.queue,
            Self::Noop(_, queue) => queue,
        }
    }
}

fn poll_ready<F: Future>(fut: F) -> Option<F::Output> {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(out) => Some(out),
        Poll::Pending => None,
    }
}

fn draw_with_device(gfx: &mut Gfx, rt: &mut Runtime<Cursed>, device: &rune_gpu::Device, queue: &rune_gpu::Queue, ui_ren: &mut Renderer, off: &Offscreen, dt: f64) {
    rt.frame(dt);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut frame = Frame {
        device,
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
    device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
}

fn draw_on(gfx: &mut Gfx, rt: &mut Runtime<Cursed>, gpu: &Gpu, ui_ren: &mut Renderer, off: &Offscreen, dt: f64) {
    draw_with_device(gfx, rt, &gpu.device, &gpu.queue, ui_ren, off, dt);
}

#[test]
fn cursed_gfx_rebuilds_resources_and_hdr_format_when_device_key_changes() {
    let size = (320, 200);
    let mut cursed = Cursed::new();
    cursed.page = Page::Appearance;
    cursed.p.appearance = 1;

    let mut rt = Runtime::new(cursed, ui::view, (size.0 as f32, size.1 as f32), Env::default());
    rt.track_marks = true;

    let mut gfx = Gfx::default();

    // First frame on device 1 (lit dark-mode scene, populating LightRenderer too).
    let Some(gpu1) = Gpu::test_headless() else { return };
    let mut ui1 = Renderer::new(&gpu1.device, OFFSCREEN_FORMAT);
    ui1.attach_text(&mut rt.text.atlas);
    let off1 = Offscreen::new(&gpu1.device, size.0, size.1);
    draw_on(&mut gfx, &mut rt, &gpu1, &mut ui1, &off1, 0.0);
    let key1 = ui1.device_key();
    assert_eq!(gfx.res.as_ref().unwrap().device_key, key1);

    // Replace the device and renderer at the same viewport size and target format,
    // then render both the lit scene and firewall effects on the new device.
    let Some(gpu2) = Gpu::test_headless() else { return };
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let errors = errors.clone();
        gpu2.device.on_uncaptured_error(Arc::new(move |e: rune_gpu::Error| {
            errors.lock().unwrap().push(e.to_string());
        }));
    }
    let mut ui2 = Renderer::new(&gpu2.device, OFFSCREEN_FORMAT);
    let key2 = ui2.device_key();
    assert_ne!(key1, key2);
    let off2 = Offscreen::new(&gpu2.device, size.0, size.1);
    drop((off1, ui1, gpu1));
    rt.text.atlas.invalidate();
    rt.images.invalidate();
    ui2.attach_text(&mut rt.text.atlas);
    rt.state.page = Page::Network;
    rt.state.p.firewall = true;
    rt.invalidate();

    draw_on(&mut gfx, &mut rt, &gpu2, &mut ui2, &off2, 1.0 / 60.0);
    assert_eq!(gfx.res.as_ref().unwrap().device_key, key2);
    let errors = errors.lock().unwrap();
    assert!(errors.is_empty(), "uncaptured GPU errors: {errors:?}");
    assert!(!gpu2.is_lost());
}

#[test]
fn cursed_gfx_release_gpu_drops_resources_and_rebuilds_cleanly() {
    let size = (320, 200);
    let mut cursed = Cursed::new();
    cursed.page = Page::Appearance;
    cursed.p.appearance = 1;
    let mut rt = Runtime::new(cursed, ui::view, (size.0 as f32, size.1 as f32), Env::default());
    rt.track_marks = true;

    let mut gfx = Gfx::default();
    let Some(gpu1) = Gpu::test_headless() else { return };
    let mut ui1 = Renderer::new(&gpu1.device, OFFSCREEN_FORMAT);
    ui1.attach_text(&mut rt.text.atlas);
    let off1 = Offscreen::new(&gpu1.device, size.0, size.1);
    draw_on(&mut gfx, &mut rt, &gpu1, &mut ui1, &off1, 0.0);
    assert!(gfx.res.is_some());

    drop((off1, ui1, gpu1));
    gfx.release_gpu();
    assert!(gfx.res.is_none(), "release_gpu must drop cursed-settings Gfx::res");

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

#[test]
fn apply_opacity_preserves_non_colour_border_payloads() {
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
fn cursed_gfx_page_switch_with_active_effects_does_not_split_layer_scope() {
    let Some(gpu) = TestGpu::open() else { return };
    let size = (480, 640);
    for (appearance, reduce_motion) in [(0, false), (0, true), (1, false)] {
        let mut cursed = Cursed::new();
        cursed.page = Page::Network;
        cursed.p.appearance = appearance;
        cursed.p.firewall = true;
        cursed.p.static_ip = true;
        cursed.p.fence = true;
        cursed.p.hot_reload = true;
        cursed.p.reduce_motion = reduce_motion;

        let mut rt = Runtime::new(cursed, ui::view, (size.0 as f32, size.1 as f32), Env::default());
        rt.track_marks = true;

        let mut gfx = Gfx::default();
        let mut ui_ren = Renderer::new(gpu.device(), OFFSCREEN_FORMAT);
        ui_ren.attach_text(&mut rt.text.atlas);
        let off = Offscreen::new(gpu.device(), size.0, size.1);

        // Settle initial Network frame with Firewall + Static IP active.
        draw_with_device(&mut gfx, &mut rt, gpu.device(), gpu.queue(), &mut ui_ren, &off, 0.0);
        draw_with_device(&mut gfx, &mut rt, gpu.device(), gpu.queue(), &mut ui_ren, &off, 1.0 / 60.0);

        // Switch away to General while effects are active (including turning flags off mid-switch
        // while envelopes cool down), then switch across Security, Developer (with cache flush),
        // and back to Network so entering/exiting pages emit KIND_LAYER scopes around anchored nodes.
        let mut saw_layer = false;
        let transitions: &[(Page, bool, bool)] = &[
            (Page::General, false, false),
            (Page::Network, false, false),
            (Page::Security, false, false),
            (Page::Developer, true, false),
            (Page::Network, false, true),
            (Page::General, false, true),
        ];
        for &(next_page, request_flush, turn_off_firewall) in transitions {
            rt.state.page = next_page;
            if request_flush {
                rt.state.flush_requested = true;
            }
            if turn_off_firewall {
                rt.state.p.firewall = false;
            }
            rt.invalidate();
            for _ in 0..4 {
                draw_with_device(&mut gfx, &mut rt, gpu.device(), gpu.queue(), &mut ui_ren, &off, 1.0 / 60.0);
                saw_layer |= rt.instances.iter().any(|i| i.params[1] == KIND_LAYER);
                assert_eq!(ui_ren.layer_stats().targets, 0, "cursed-settings flattens KIND_LAYER scopes instead of leaving unencoded layer targets");
            }
        }
        assert!(saw_layer, "page switch must emit KIND_LAYER scopes (appearance={appearance}, reduce_motion={reduce_motion})");
    }
}
