use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use objc2::{
    MainThreadMarker,
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject},
};

use super::LayerHost;
use crate::compose::{Compositor, Frame};
use crate::render::KIND_EFFECT;
use crate::tooling::AppSpec;
use crate::{Cx, El, col, effect};

struct MarkProbe(Arc<AtomicU32>);

impl Compositor<()> for MarkProbe {
    fn render(&mut self, f: &mut Frame<'_, ()>) {
        for (idx, inst) in f.rt.instances.iter().enumerate() {
            if inst.params[1] == KIND_EFFECT {
                self.0.store(f.rt.marks.get(idx).copied().unwrap_or(0), Ordering::Relaxed);
            }
        }
        f.draw_ui();
    }
}

/// A fresh `CAMetalLayer` and the host core made on it, or `None` without a GPU.
#[allow(clippy::type_complexity)]
fn layer_core() -> Option<(Retained<AnyObject>, Box<super::LayerHostCore>, (f32, f32), f32, crate::time::Instant)> {
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    // SAFETY: `layer` is a valid retained `CAMetalLayer` the caller keeps alive past the core.
    let made = unsafe { super::LayerHostCore::from_core_animation_layer(Retained::as_ptr(&layer) as *mut std::ffi::c_void, (120.0, 80.0), 2.0) };
    let (core, size, scale, now) = made.ok()?;
    Some((layer, core, size, scale, now))
}

/// Polls Metal work to completion before and after presenting so tight test loops retire frames cleanly.
fn draw_frame<S: 'static>(host: &mut LayerHost<S>) -> super::EmbedFrame {
    let _ = host.core.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    let frame = host.frame();
    let _ = host.core.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    frame
}

#[test]
fn layer_host_keeps_srgb_blending_by_default() {
    let Some((layer, mut core, size, scale, now)) = layer_core() else { return };
    let view = |_: &(), _: &mut Cx<()>| -> El { col() };
    let mut rt = crate::Runtime::new((), view, size, crate::Env::new(true, scale));
    core.configure_runtime(rt.core_mut(), now);
    assert!(rt.srgb_blend());
    assert!(core.renderer.srgb_blend());
    let format = core.surface.as_ref().expect("attached").config.format;
    assert!(!crate::window::blend_target(format, true).is_srgb(), "sRGB blending renders through an unencoded view");
    drop(core);
    drop(layer);
}

#[test]
fn layer_host_keeps_a_runtime_that_blends_linear() {
    let Some((layer, mut core, size, scale, now)) = layer_core() else { return };
    let view = |_: &(), _: &mut Cx<()>| -> El { col() };
    let mut rt = crate::Runtime::new((), view, size, crate::Env::new(true, scale));
    // As `App::srgb_blend(false)` configures a runtime before the host readies it.
    rt.set_srgb_blend(false);
    core.configure_runtime(rt.core_mut(), now);
    assert!(!rt.srgb_blend(), "the host must not switch an app's linear blending back to sRGB");
    assert!(!core.renderer.srgb_blend());
    let format = core.surface.as_ref().expect("attached").config.format;
    assert!(format.is_srgb(), "linear blending needs an sRGB-encoding surface, got {format:?}");
    assert_eq!(crate::window::blend_target(format, false), format);
    drop(core);
    drop(layer);
}

#[test]
fn layer_host_runs_compositor_with_tracked_marks() {
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let seen = Arc::new(AtomicU32::new(0));
    let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0).child(effect(42).size(60.0, 20.0)) };
    let spec = AppSpec::new("embed-test", (120.0, 80.0), || (), view);
    // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host` (dropped before `layer`).
    let host = unsafe {
        LayerHost::from_core_animation_layer(
            Retained::as_ptr(&layer) as *mut std::ffi::c_void,
            &spec,
            (),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(mut host) = host else { return };
    host = host.with_compositor(MarkProbe(seen.clone()));
    let out = host.frame();
    assert!(out.drew);
    assert_eq!(seen.load(Ordering::Relaxed), 42);
}

#[test]
fn layer_host_compositor_receives_instance_and_adapter() {
    use std::sync::Mutex;
    #[derive(Default)]
    struct Seen {
        has_instance: bool,
        adapter_info: Option<wgpu::AdapterInfo>,
        device_info: Option<wgpu::AdapterInfo>,
    }
    struct HostProbe(Arc<Mutex<Seen>>);
    impl Compositor<()> for HostProbe {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            let mut seen = self.0.lock().unwrap();
            seen.has_instance = f.instance().is_some();
            seen.adapter_info = f.adapter().map(wgpu::Adapter::get_info);
            seen.device_info = Some(f.device.adapter_info());
            f.restore_device_callbacks();
            f.draw_ui();
        }
    }
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let seen = Arc::new(Mutex::new(Seen::default()));
    let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0) };
    let spec = AppSpec::new("embed-host-probe", (120.0, 80.0), || (), view);
    // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`.
    let host = unsafe {
        LayerHost::from_core_animation_layer(
            Retained::as_ptr(&layer) as *mut std::ffi::c_void,
            &spec,
            (),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(mut host) = host else { return };
    host = host.with_compositor(HostProbe(Arc::clone(&seen)));
    let out = host.frame();
    assert!(out.drew);
    let seen = seen.lock().unwrap();
    assert!(seen.has_instance, "LayerHost Frame::instance must be Some");
    assert_eq!(
        seen.adapter_info,
        seen.device_info,
        "LayerHost Frame::adapter info must match Frame::device.adapter_info()",
    );
}

#[test]
fn layer_host_configured_and_detach_reattach_preserve_state_and_blend_mode() {
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer1: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let layer2: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let view = |s: &u32, _: &mut Cx<u32>| -> El { col().size(100.0, 60.0).child(crate::text(format!("{s}"))) };
    let (_, state, _, mut cfg) = crate::App::new(AppSpec::new("embed-reattach", (100.0, 60.0), || 7u32, view))
        .srgb_blend(false)
        .into_parts(None);
    let spec = AppSpec::new("embed-reattach", (100.0, 60.0), || 7u32, view);
    // SAFETY: `layer1` is a valid retained `CAMetalLayer` outliving initial attachment.
    let host = unsafe {
        LayerHost::from_core_animation_layer_configured(
            Retained::as_ptr(&layer1) as *mut std::ffi::c_void,
            &spec,
            state,
            (100.0, 60.0),
            2.0,
            true,
            Arc::new(|| {}),
            Some(std::mem::take(&mut cfg)),
        )
    };
    let Ok(mut host) = host else { return };
    assert!(host.has_surface());
    assert!(!host.runtime().srgb_blend());
    assert!(host.frame().drew);

    host.runtime_mut().update(|s, _| *s = 42);
    host.detach_surface();
    assert!(!host.has_surface());
    assert!(!host.frame().drew, "detached surface skips drawing while keeping state");

    // SAFETY: `layer2` is a valid retained `CAMetalLayer` outliving `host`.
    unsafe {
        host.attach_core_animation_layer(Retained::as_ptr(&layer2) as *mut std::ffi::c_void, (140.0, 90.0), 2.0)
            .expect("reattach second CAMetalLayer");
    }
    assert!(host.has_surface());
    assert!(!host.runtime().srgb_blend(), "reattach preserves linear blend mode");
    assert_eq!(host.runtime().state, 42, "reattach preserves runtime state");
    assert!(host.frame().drew);
    drop(host);
    drop(layer2);
    drop(layer1);
}

#[test]
fn layer_host_preserves_framebuffer_only_and_upgrades_lazily_for_backdrop_blur() {
    use objc2::runtime::Bool;

    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let framebuffer_only = || -> bool {
        // SAFETY: `layer` is a live `CAMetalLayer`; `framebufferOnly` returns `BOOL`.
        let on: Bool = unsafe { msg_send![&*layer, framebufferOnly] };
        on.as_bool()
    };
    let view = |blur: &bool, _: &mut Cx<bool>| -> El {
        let root = col().size(120.0, 80.0);
        if *blur {
            root.child(crate::el().size(60.0, 40.0).backdrop_blur(4.0))
        } else {
            root
        }
    };
    let spec = AppSpec::new("embed-fb-only", (120.0, 80.0), || false, view);
    // SAFETY: `layer` outlives `host` (dropped before `layer`).
    let host = unsafe {
        LayerHost::from_core_animation_layer(
            Retained::as_ptr(&layer) as *mut std::ffi::c_void,
            &spec,
            false,
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(mut host) = host else { return };

    // Steady state without backdrop blur keeps framebufferOnly = YES and omits COPY_DST / COPY_SRC.
    assert!(framebuffer_only(), "initial LayerHost surface should keep framebufferOnly = YES");
    assert_eq!(
        host.core.surface.as_ref().expect("attached").config.usage,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    assert!(draw_frame(&mut host).drew);
    assert!(framebuffer_only(), "plain frame should keep framebufferOnly = YES");

    // Turning on backdrop_blur upgrades lazily inside the same frame without dropping it.
    host.runtime_mut().update(|blur, _| *blur = true);
    assert!(draw_frame(&mut host).drew, "frame introducing backdrop_blur must still present");
    let attached = host.core.surface.as_ref().expect("attached");
    let caps_usages = attached.surface.get_capabilities(&host.core.gpu.adapter).usages;
    assert_eq!(
        attached.config.usage,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | (caps_usages & wgpu::TextureUsages::TEXTURE_BINDING),
    );
    assert!(!framebuffer_only(), "backdrop_blur frame requires framebufferOnly = NO");

    // Turning backdrop_blur off holds COPY_SRC through cooldown, then restores framebufferOnly = YES.
    host.runtime_mut().update(|blur, _| *blur = false);
    for _ in 0..crate::window::COPY_SRC_IDLE_FRAMES {
        assert!(draw_frame(&mut host).drew);
        assert!(!framebuffer_only(), "cooldown prevents immediate drawable pool thrash");
    }
    assert!(draw_frame(&mut host).drew);
    assert_eq!(
        host.core.surface.as_ref().expect("attached").config.usage,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    assert!(framebuffer_only(), "LayerHost should restore framebufferOnly = YES after idle cooldown");

    drop(host);
    drop(layer);
}

#[test]
fn layer_host_partial_redraw_preserves_framebuffer_only_and_resets_on_lifecycle() {
    use objc2::runtime::Bool;

    use crate::Color;
    use crate::render::KeptDraw;

    #[derive(Clone, Copy)]
    struct Scene {
        caret_on: bool,
        blur: bool,
    }

    let make_layer = || -> Retained<AnyObject> {
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] }
    };
    let fb_only = |layer: &AnyObject| -> bool {
        // SAFETY: `layer` is a live `CAMetalLayer`; `framebufferOnly` returns `BOOL`.
        let on: Bool = unsafe { msg_send![layer, framebufferOnly] };
        on.as_bool()
    };
    let view = |s: &Scene, _: &mut Cx<Scene>| -> El {
        let bg = Color { r: 0.08, g: 0.08, b: 0.1, a: 1.0 };
        let caret = crate::el()
            .absolute(200.0, 200.0)
            .size(2.0, 20.0)
            .fill(if s.caret_on { Color::WHITE } else { bg });
        let root = crate::el().w_full().h_full().fill(bg).child(caret);
        if s.blur {
            root.child(
                crate::el()
                    .absolute(10.0, 10.0)
                    .size(40.0, 24.0)
                    .backdrop_blur(4.0)
                    .fill(Color { r: 0.2, g: 0.2, b: 0.25, a: 0.4 }),
            )
        } else {
            root
        }
    };
    let layer1 = make_layer();
    let spec = AppSpec::new("embed-partial", (240.0, 240.0), || Scene { caret_on: true, blur: false }, view);
    // SAFETY: `layer1` outlives the attached surface (detached/dropped before `layer1`).
    let host = unsafe {
        LayerHost::from_core_animation_layer(
            Retained::as_ptr(&layer1) as *mut std::ffi::c_void,
            &spec,
            Scene { caret_on: true, blur: false },
            (240.0, 240.0),
            1.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(mut host) = host else { return };

    let toggle = |host: &mut LayerHost<Scene>| {
        host.runtime_mut().update(|s, tx| {
            s.caret_on = !s.caret_on;
            tx.instant();
        });
        assert!(draw_frame(host).drew);
        host.core.damage.last_drawn()
    };

    // Frame 1 whole, Frame 2 prime Whole, Frame 3 catch-up Whole, Frame 4 Partial — all with framebufferOnly = YES.
    assert!(draw_frame(&mut host).drew);
    assert_eq!(host.core.damage.last_drawn(), Some(Err("not armed")));
    assert!(fb_only(&layer1));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert!(fb_only(&layer1));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Partial)));
    assert!(fb_only(&layer1), "partial redraw via fullscreen blit must preserve framebufferOnly = YES");

    // Redundant no-op resize keeps steady-state partial redraw intact.
    host.resize((240.0, 240.0), 1.0);
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Partial)));

    // Pixel-size resize drops stale retained texture, primes, catches up, then resumes partial.
    host.resize((260.0, 240.0), 1.0);
    assert_eq!(toggle(&mut host), Some(Err("not armed")));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Partial)));

    // Scale change at identical pixel size resets damage cleanly.
    host.resize((130.0, 120.0), 2.0);
    assert_eq!(toggle(&mut host), Some(Err("not armed")));

    // Zero-size pause + new pixel size drops stale retained texture and re-primes cleanly.
    host.resize((0.0, 0.0), 2.0);
    assert!(!host.frame().drew);
    host.resize((240.0, 240.0), 1.0);
    assert_eq!(toggle(&mut host), Some(Err("not armed")));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Partial)));

    // trim_memory(true) releases retained damage texture and resets baseline.
    host.trim_memory(true);
    assert_eq!(toggle(&mut host), Some(Err("not armed")));

    // detach_surface + attach_core_animation_layer resets baseline and resumes partial redraw.
    let layer2 = make_layer();
    host.detach_surface();
    // SAFETY: `layer2` outlives `host` (dropped after `host`).
    unsafe {
        host.attach_core_animation_layer(
            Retained::as_ptr(&layer2) as *mut std::ffi::c_void,
            (240.0, 240.0),
            1.0,
        )
        .expect("reattach CAMetalLayer");
    }
    assert_eq!(toggle(&mut host), Some(Err("not armed")));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Partial)));
    assert!(fb_only(&layer2));

    // Disjoint backdrop_blur upgrades COPY_SRC (resetting damage), then caret draws partial.
    host.runtime_mut().update(|s, tx| {
        s.blur = true;
        tx.instant();
    });
    assert!(draw_frame(&mut host).drew);
    assert_eq!(host.core.damage.last_drawn(), Some(Err("not armed")));
    assert!(!fb_only(&layer2));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Whole)));
    assert_eq!(toggle(&mut host), Some(Ok(KeptDraw::Partial)));

    drop(host);
    drop(layer2);
    drop(layer1);
}

#[test]
fn layer_host_default_enforces_opaque_metal_layer_across_resize() {
    crate::testing::on_main();
}

fn layer_host_default_enforces_opaque_metal_layer_across_resize_on_main(_mtm: MainThreadMarker) {
    use objc2::runtime::Bool;

    if !crate::render::Gpu::test_adapter_available() {
        return;
    }

    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    // SAFETY: `layer` is a live `CAMetalLayer`; `setOpaque:` takes `BOOL`.
    let _: () = unsafe { msg_send![&*layer, setOpaque: Bool::NO] };
    let is_opaque = || -> bool {
        // SAFETY: `layer` is a live `CAMetalLayer`; `isOpaque` returns `BOOL`.
        let opaque: Bool = unsafe { msg_send![&*layer, isOpaque] };
        opaque.as_bool()
    };

    let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0) };
    let spec = AppSpec::new("embed-opaque-default", (120.0, 80.0), || (), view);
    // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`;
    // `on_main` guarantees execution on the process's real main thread.
    let mut host = unsafe {
        LayerHost::from_core_animation_layer(
            Retained::as_ptr(&layer) as *mut std::ffi::c_void,
            &spec,
            (),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    }
    .unwrap_or_else(|err| panic!("default LayerHost setup failed despite an available Metal adapter: {err}"));

    assert!(!host.is_transparent());
    assert!(!host.runtime().transparent());
    assert_eq!(host.runtime().clear_color()[3], 1.0);
    assert_eq!(
        host.core.surface.as_ref().expect("attached").config.alpha_mode,
        wgpu::CompositeAlphaMode::Opaque,
    );
    assert!(is_opaque(), "default LayerHost must configure CAMetalLayer.isOpaque = YES");
    assert!(host.frame().drew);

    host.resize((160.0, 100.0), 2.0);
    assert!(host.frame().drew);
    assert!(!host.runtime().transparent());
    assert_eq!(
        host.core.surface.as_ref().expect("attached").config.alpha_mode,
        wgpu::CompositeAlphaMode::Opaque,
    );
    assert!(is_opaque(), "resize must preserve CAMetalLayer.isOpaque = YES for default LayerHost");

    drop(host);
    drop(layer);
}

#[test]
fn layer_host_transparent_panel_preserves_alpha_across_resize_reattach_and_non_lcd_text() {
    crate::testing::on_main();
}

fn layer_host_transparent_panel_preserves_alpha_across_resize_reattach_and_non_lcd_text_on_main(
    _mtm: MainThreadMarker,
) {
    use objc2::runtime::Bool;

    use crate::{Color, FontSmoothing, SubpixelOrder};
    use super::LayerHostOptions;

    if !crate::render::Gpu::test_adapter_available() {
        return;
    }

    let make_opaque_layer = || -> Retained<AnyObject> {
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        // SAFETY: `layer` is a live `CAMetalLayer`; `setOpaque:` takes `BOOL`.
        let _: () = unsafe { msg_send![&*layer, setOpaque: Bool::YES] };
        layer
    };
    let is_opaque = |layer: &AnyObject| -> bool {
        // SAFETY: `layer` is a live `CAMetalLayer`; `isOpaque` returns `BOOL`.
        let opaque: Bool = unsafe { msg_send![layer, isOpaque] };
        opaque.as_bool()
    };

    // Synthetic transparent panel: transparent outer margins around an opaque centered control.
    let view = |blur: &bool, _: &mut Cx<bool>| -> El {
        let control = col()
            .absolute(40.0, 28.0)
            .size(40.0, 24.0)
            .fill(Color { r: 0.2, g: 0.5, b: 0.9, a: 1.0 })
            .child(crate::text("OK"));
        let root = col().w_full().h_full().child(control);
        if *blur {
            root.child(crate::el().absolute(4.0, 4.0).size(24.0, 16.0).backdrop_blur(4.0))
        } else {
            root
        }
    };
    let spec = AppSpec::new("embed-transparent-panel", (120.0, 80.0), || false, view);
    let layer1 = make_opaque_layer();
    let options = LayerHostOptions::default().transparent(true);
    // SAFETY: `layer1` is a valid retained `CAMetalLayer` outliving `host` until detached/dropped;
    // `on_main` guarantees execution on the process's real main thread.
    let host = unsafe {
        LayerHost::from_core_animation_layer_with_options(
            Retained::as_ptr(&layer1) as *mut std::ffi::c_void,
            &spec,
            false,
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
            options,
        )
    };
    let mut host = match host {
        Ok(host) => host,
        Err(super::EmbedError::TransparentUnsupported) => {
            panic!("macOS Metal CAMetalLayer must support transparent alpha compositing");
        }
        Err(super::EmbedError::Surface(err)) => {
            panic!("transparent LayerHost setup failed despite an available Metal adapter: {err}");
        }
    };

    let assert_transparent = |host: &LayerHost<bool>, layer: &AnyObject, stage: &str| {
        assert!(host.is_transparent(), "{stage}: LayerHost::is_transparent must remain true");
        assert!(host.runtime().transparent(), "{stage}: Runtime::transparent must remain true");
        assert_eq!(host.runtime().clear_color(), [0.0, 0.0, 0.0, 0.0], "{stage}: clear_color must be transparent");
        assert_eq!(host.runtime().subpixel_order(), SubpixelOrder::Flat, "{stage}: subpixel order must stay Flat");
        assert!(!host.runtime().core().text.atlas.lcd, "{stage}: transparent surface must not enable LCD text");
        let alpha_mode = host.core.surface.as_ref().expect("attached").config.alpha_mode;
        assert!(
            matches!(alpha_mode, wgpu::CompositeAlphaMode::PreMultiplied | wgpu::CompositeAlphaMode::PostMultiplied),
            "{stage}: expected transparent alpha mode, got {alpha_mode:?}",
        );
        assert!(!is_opaque(layer), "{stage}: CAMetalLayer.isOpaque must stay NO");
    };

    assert_transparent(&host, &layer1, "initial");
    // Requesting LCD subpixel smoothing on a transparent LayerHost must keep grayscale text.
    host.runtime_mut().set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(draw_frame(&mut host).drew);
    assert_transparent(&host, &layer1, "after first frame + WindfoilRgb");

    // Resize & scale change preserve transparent alpha mode and CAMetalLayer.isOpaque = NO.
    host.resize((160.0, 100.0), 2.0);
    assert!(draw_frame(&mut host).drew);
    assert_transparent(&host, &layer1, "after resize");

    host.resize((160.0, 100.0), 1.0);
    assert!(draw_frame(&mut host).drew);
    assert_transparent(&host, &layer1, "after scale change");

    // Blend-mode switch preserves transparent alpha mode and CAMetalLayer.isOpaque = NO.
    host.runtime_mut().set_srgb_blend(false);
    assert!(draw_frame(&mut host).drew);
    assert_transparent(&host, &layer1, "after linear reblend");

    // Lazy COPY_SRC upgrade for backdrop_blur preserves transparent alpha mode and isOpaque = NO.
    host.runtime_mut().update(|blur, _| *blur = true);
    assert!(draw_frame(&mut host).drew);
    assert_transparent(&host, &layer1, "after COPY_SRC upgrade");

    // Detach and reattach onto a fresh opaque CAMetalLayer preserves transparency on layer2.
    let layer2 = make_opaque_layer();
    assert!(is_opaque(&layer2), "fresh CAMetalLayer starts opaque before attach");
    host.detach_surface();
    // SAFETY: `layer2` is a valid retained `CAMetalLayer` outliving `host` (dropped after `host`).
    unsafe {
        host.attach_core_animation_layer(
            Retained::as_ptr(&layer2) as *mut std::ffi::c_void,
            (140.0, 90.0),
            2.0,
        )
        .expect("reattach transparent CAMetalLayer");
    }
    assert!(draw_frame(&mut host).drew);
    assert_transparent(&host, &layer2, "after detach/reattach");

    drop(host);
    drop(layer2);
    drop(layer1);
}

#[test]
fn layer_host_with_options_rejects_null_layer_pointer() {
    use super::{EmbedError, LayerHostOptions};

    let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0) };
    let spec = AppSpec::new("embed-null-layer", (120.0, 80.0), || (), view);
    // SAFETY: passing null specifically exercises the non-null pointer guard before FFI.
    let err = unsafe {
        LayerHost::from_core_animation_layer_with_options(
            std::ptr::null_mut(),
            &spec,
            (),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
            LayerHostOptions::default().transparent(true),
        )
    };
    assert!(matches!(err, Err(EmbedError::Surface(_))));
}

fn layer_host_reattach_preserves_compact_wide_color_depth_on_main(_mtm: MainThreadMarker) {
    use crate::platform::embed_frame::EmbedSurface;
    use crate::{Color, WideColorBlend, WideColorDepth};

    if !crate::render::Gpu::test_adapter_available() {
        return;
    }

    let make_layer = || -> Retained<AnyObject> {
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] }
    };
    let pixel_format = |layer: &AnyObject| -> usize {
        // SAFETY: `layer` is a live `CAMetalLayer`; `pixelFormat` returns `MTLPixelFormat` (`NSUInteger`).
        unsafe { msg_send![layer, pixelFormat] }
    };

    let view = |_: &(), _: &mut Cx<()>| -> El {
        col().w_full().h_full().fill(Color::p3(1.0, 0.0, 0.0))
    };
    let spec = AppSpec::new("embed-wide-compact-reattach", (120.0, 80.0), || (), view);
    let layer1 = make_layer();
    // SAFETY: `layer1` is a valid retained `CAMetalLayer` outliving `host` until detached/dropped;
    // `on_main` guarantees execution on the process's real main thread.
    let mut host = unsafe {
        LayerHost::from_core_animation_layer_configured_with(
            Retained::as_ptr(&layer1) as *mut std::ffi::c_void,
            &spec,
            Box::new(()),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
            None,
            true,
            WideColorBlend::Linear,
            WideColorDepth::Compact,
            None,
        )
    }
    .expect("wide-color compact LayerHost");

    #[cfg(feature = "metal-backend")]
    let supports_xr = crate::gpu::metal::supports_bgr10_xr(&host.core.gpu.device);
    #[cfg(not(feature = "metal-backend"))]
    let supports_xr = false;

    let assert_compact_state = |host: &LayerHost<()>, layer: &AnyObject, expected: WideColorDepth, stage: &str| {
        assert_eq!(host.core.wide_color_depth, expected, "{stage}: cached wide_color_depth mismatch");
        assert_eq!(host.runtime().wide_color_depth(), expected, "{stage}: runtime wide_color_depth mismatch");
        assert!(!host.needs_depth_reblend(), "{stage}: depth should already match attached surface");
        if supports_xr {
            let attached = host.core.surface.as_ref().expect("surface attached");
            let active = crate::gpu::surface_compact_wide_color(&attached.surface);
            if expected == WideColorDepth::Compact {
                assert_eq!(
                    active,
                    Some(crate::gpu::CompactWideColorFormat::Bgr10XrSrgb),
                    "{stage}: replacement surface must be configured with BGR10_XR_sRGB"
                );
                assert_eq!(
                    pixel_format(layer),
                    crate::gpu::CompactWideColorFormat::Bgr10XrSrgb.metal_raw_value(),
                    "{stage}: CAMetalLayer.pixelFormat must be BGR10_XR_sRGB (555)"
                );
            } else {
                assert_eq!(active, None, "{stage}: Float16 surface must not use BGR10_XR");
                assert_ne!(
                    pixel_format(layer),
                    crate::gpu::CompactWideColorFormat::Bgr10XrSrgb.metal_raw_value(),
                    "{stage}: CAMetalLayer.pixelFormat must not be BGR10_XR_sRGB"
                );
            }
        }
    };

    assert_compact_state(&host, &layer1, WideColorDepth::Compact, "initial attach");
    assert!(host.frame().drew);
    assert_compact_state(&host, &layer1, WideColorDepth::Compact, "after first frame");

    // Detach and reattach onto a fresh CAMetalLayer (simulating iOS background/foreground):
    // replacement surface must immediately inherit WideColorDepth::Compact instead of Float16.
    host.detach_surface();
    assert_eq!(host.core.wide_color_depth, WideColorDepth::Float16, "detach resets cached depth");
    let layer2 = make_layer();
    // SAFETY: `layer2` is a valid retained `CAMetalLayer` outliving `host` until detached/dropped.
    unsafe {
        host.attach_core_animation_layer(
            Retained::as_ptr(&layer2) as *mut std::ffi::c_void,
            (140.0, 90.0),
            2.0,
        )
        .expect("reattach compact CAMetalLayer");
    }
    assert_compact_state(&host, &layer2, WideColorDepth::Compact, "immediately after reattach");
    assert!(host.frame().drew);
    assert_compact_state(&host, &layer2, WideColorDepth::Compact, "after frame on reattached layer");

    // Changing depth while detached must also apply cleanly on the next reattach.
    host.detach_surface();
    host.runtime_mut().set_wide_color_depth(WideColorDepth::Float16);
    let layer3 = make_layer();
    // SAFETY: `layer3` is a valid retained `CAMetalLayer` outliving `host` until dropped.
    unsafe {
        host.attach_core_animation_layer(
            Retained::as_ptr(&layer3) as *mut std::ffi::c_void,
            (140.0, 90.0),
            2.0,
        )
        .expect("reattach float16 CAMetalLayer");
    }
    assert_compact_state(&host, &layer3, WideColorDepth::Float16, "after detached switch to Float16");

    drop(host);
    drop(layer3);
    drop(layer2);
    drop(layer1);
}


fn layer_host_from_core_animation_layer_app_recovers_view_panic_on_main(_mtm: MainThreadMarker) {
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    use crate::{App, PanicPhase, text};

    // 1. Null CAMetalLayer fails fast with EmbedError::Surface without running App::init.
    let init_ran = Arc::new(AtomicBool::new(false));
    let init_flag = Arc::clone(&init_ran);
    let null_spec = AppSpec::new("null-embed", (120.0, 80.0), || (), |_: &(), _| col());
    let null_app = App::new_with(null_spec, move || {
        init_flag.store(true, Ordering::SeqCst);
    });
    // SAFETY: passing null pointer specifically to verify the null-pointer rejection guard.
    let err = unsafe {
        LayerHost::from_core_animation_layer_app(
            std::ptr::null_mut(),
            null_app,
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    assert!(matches!(err, Err(super::EmbedError::Surface(_))));
    assert!(!init_ran.load(Ordering::SeqCst), "invalid CAMetalLayer must not run App::init");

    // 2. Real CAMetalLayer with App-configured panic recovery, opt-in location, compositor, and srgb_blend(false).
    struct EmbedPanicState {
        broken: bool,
        panic_line: Cell<u32>,
        reports: Arc<Mutex<Vec<(PanicPhase, String, Option<String>, Option<String>)>>>,
    }
    struct CountCompositor(Arc<AtomicU32>);
    impl Compositor<EmbedPanicState> for CountCompositor {
        fn render(&mut self, f: &mut Frame<'_, EmbedPanicState>) {
            self.0.fetch_add(1, Ordering::Relaxed);
            f.draw_ui();
        }
    }

    fn embed_view(s: &EmbedPanicState, _: &mut Cx<EmbedPanicState>) -> El {
        if s.broken {
            s.panic_line.set(line!() + 1);
            panic!("embed view boom");
        }
        col().key("embed-healthy").size(120.0, 80.0).child(text("ok"))
    }

    let reports = Arc::new(Mutex::new(Vec::new()));
    let reports_init = Arc::clone(&reports);
    let compositor_calls = Arc::new(AtomicU32::new(0));
    let spec = AppSpec::new(
        "embed-app-panic",
        (120.0, 80.0),
        || unreachable!("App::new_with supplies init"),
        embed_view,
    );
    let app = App::new_with(spec, move || EmbedPanicState {
        broken: true,
        panic_line: Cell::new(0),
        reports: reports_init,
    })
    .srgb_blend(false)
    .capture_panic_location(true)
    .compositor(CountCompositor(Arc::clone(&compositor_calls)))
    .on_panic(|s: &mut EmbedPanicState, report, _tx| {
        s.reports.lock().unwrap().push((
            report.phase(),
            report.message().to_owned(),
            report.context().map(str::to_owned),
            report.location().map(str::to_owned),
        ));
    })
    .recover_panics_with(|_, report, _| {
        col().key("embed-custom-fallback").size(120.0, 80.0).child(text(report.details()))
    });

    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and dropped after `host`.
    let host = unsafe {
        LayerHost::from_core_animation_layer_app(
            Retained::as_ptr(&layer) as *mut std::ffi::c_void,
            app,
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(mut host) = host else { return };
    assert!(!host.runtime().srgb_blend(), "App::srgb_blend(false) must flow into LayerHost");
    host.runtime_mut().set_window_key(Some("embed-ios"));

    let out = host.frame();
    assert!(out.drew, "LayerHost must survive a view panic and draw fallback UI");
    assert!(compositor_calls.load(Ordering::Relaxed) >= 1, "App::compositor must attach on LayerHost");

    let recorded = reports.lock().unwrap();
    assert_eq!(recorded.len(), 1, "App::on_panic must fire once for the recovered view panic");
    let (phase, msg, ctx, loc) = &recorded[0];
    assert_eq!(*phase, PanicPhase::View);
    assert_eq!(msg, "embed view boom");
    assert_eq!(ctx.as_deref(), Some("window=embed-ios"));
    let loc = loc.as_deref().expect("capture_panic_location(true) must populate location");
    assert!(
        loc.contains("embed_tests.rs:") && loc.contains(&format!(":{}:", host.runtime().state.panic_line.get())),
        "unexpected embedded view panic location {loc:?}"
    );
    drop(recorded);

    // Fix state, recover, and verify healthy rendering resumes.
    host.runtime_mut().state.broken = false;
    host.runtime_mut().recover_panic();
    let recovered = host.frame();
    assert!(recovered.drew);
    assert!(host.runtime().panic_report().is_none());

    drop(host);
    drop(layer);
}

#[test]
fn layer_host_frame_emits_balanced_runtime_before_acquire_stages() { crate::testing::on_main(); }

fn layer_host_frame_emits_balanced_runtime_before_acquire_stages_on_main(_mtm: MainThreadMarker) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::frame::stage::{FrameStage, StageBoundary, new_host_observability};

    let events: Rc<RefCell<Vec<(FrameStage, StageBoundary, Option<u64>)>>> = Rc::new(RefCell::new(Vec::new()));
    let outer_events: Rc<RefCell<Vec<FrameStage>>> = Rc::new(RefCell::new(Vec::new()));
    let (cb, outer_cb) = (Rc::clone(&events), Rc::clone(&outer_events));
    let app = crate::App::new(AppSpec::new("embed-stage-obs", (120.0, 80.0), || (), |_, _| col().size(120.0, 80.0)))
        .on_frame_stage(move |e| cb.borrow_mut().push((e.stage(), e.boundary(), e.seq())));
    let mut outer_app = crate::App::new(AppSpec::new("outer-win", (120.0, 80.0), || (), |_, _| col()))
        .on_frame_stage(move |e| outer_cb.borrow_mut().push(e.stage()));
    let outer_obs = new_host_observability(outer_app.observability.take(), Some("outer"));

    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    // SAFETY: `layer` outlives `host` (dropped before `layer`); `on_main` guarantees UI thread.
    let host = unsafe { LayerHost::from_core_animation_layer_app(Retained::as_ptr(&layer) as *mut std::ffi::c_void, app, (120.0, 80.0), 2.0, true, Arc::new(|| {})) };
    let Ok(mut host) = host else { return };

    {
        let _outer = outer_obs.scope_stages(Some(99));
        assert!(host.frame().drew);
    }
    assert!(outer_events.borrow().is_empty(), "embedded frame must stay isolated from outer stage observer");
    let top: Vec<_> = events.borrow().iter().copied().filter(|(s, _, _)| matches!(s, FrameStage::Runtime | FrameStage::Acquire)).collect();
    assert_eq!(top, [
        (FrameStage::Runtime, StageBoundary::Begin, Some(0)),
        (FrameStage::Runtime, StageBoundary::End, Some(0)),
        (FrameStage::Acquire, StageBoundary::Begin, Some(0)),
        (FrameStage::Acquire, StageBoundary::End, Some(0)),
    ]);

    events.borrow_mut().clear();
    host.detach_surface();
    assert!(!host.frame().drew);
    assert!(events.borrow().is_empty(), "detached frame must skip before Runtime/Acquire stages");

    drop(host);
    drop(layer);
}

#[test]
fn layer_host_prestep_backdrop_blur_and_srgb_blend_switch_present_cleanly() { crate::testing::on_main(); }

fn layer_host_prestep_backdrop_blur_and_srgb_blend_switch_present_cleanly_on_main(_mtm: MainThreadMarker) {
    use objc2::runtime::Bool;

    use crate::platform::embed_frame::EmbedSurface;

    #[derive(Default)]
    struct SwitchState { blur: bool, switch_linear: bool }

    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let framebuffer_only = || -> bool {
        // SAFETY: `layer` is a live `CAMetalLayer`; `framebufferOnly` returns `BOOL`.
        let on: Bool = unsafe { msg_send![&*layer, framebufferOnly] };
        on.as_bool()
    };
    let view = |s: &SwitchState, _: &mut Cx<SwitchState>| -> El {
        let root = col().size(120.0, 80.0);
        if s.blur { root.child(crate::el().size(60.0, 40.0).backdrop_blur(4.0)) } else { root }
    };
    let spec = AppSpec::new("embed-prestep-switch", (120.0, 80.0), SwitchState::default, view);
    // SAFETY: `layer` outlives `host` (dropped before `layer`); `on_main` guarantees UI thread.
    let host = unsafe { LayerHost::from_core_animation_layer(Retained::as_ptr(&layer) as *mut std::ffi::c_void, &spec, SwitchState::default(), (120.0, 80.0), 2.0, true, Arc::new(|| {})) };
    let Ok(mut host) = host else { return };
    host.runtime_mut().poll = Some(|s, _, tx| {
        if std::mem::take(&mut s.switch_linear) { tx.set_srgb_blend(false); }
        false
    });
    assert!(host.steps_before_acquire(), "Apple Metal LayerHost must opt into Gate::PreStepped");
    assert!(host.frame().drew && host.runtime().srgb_blend() && host.core.renderer.srgb_blend() && framebuffer_only());

    // Simultaneous in-frame backdrop_blur(4.0) + tx.set_srgb_blend(false) reblends and upgrades
    // COPY_SRC before acquiring a single drawable without dropping the frame.
    host.runtime_mut().update(|s, tx| { s.blur = true; s.switch_linear = true; tx.instant(); });
    let out = host.frame();
    assert!(out.drew, "simultaneous pre-step backdrop_blur + srgb_blend(false) must present");
    assert!(!host.runtime().srgb_blend() && !host.core.renderer.srgb_blend());
    let attached = host.core.surface.as_ref().expect("attached");
    assert!(attached.config.format.is_srgb(), "linear blend requires an sRGB-encoding surface");
    assert!(attached.config.usage.contains(wgpu::TextureUsages::COPY_SRC) && !framebuffer_only());

    drop(host);
    drop(layer);
}

crate::testing::register_main_thread_tests! {
    layer_host_default_enforces_opaque_metal_layer_across_resize => layer_host_default_enforces_opaque_metal_layer_across_resize_on_main,
    layer_host_transparent_panel_preserves_alpha_across_resize_reattach_and_non_lcd_text => layer_host_transparent_panel_preserves_alpha_across_resize_reattach_and_non_lcd_text_on_main,
    layer_host_reattach_preserves_compact_wide_color_depth => layer_host_reattach_preserves_compact_wide_color_depth_on_main,
    layer_host_from_core_animation_layer_app_recovers_view_panic => layer_host_from_core_animation_layer_app_recovers_view_panic_on_main,
    layer_host_frame_emits_balanced_runtime_before_acquire_stages => layer_host_frame_emits_balanced_runtime_before_acquire_stages_on_main,
    layer_host_prestep_backdrop_blur_and_srgb_blend_switch_present_cleanly => layer_host_prestep_backdrop_blur_and_srgb_blend_switch_present_cleanly_on_main,
}
