//! Main-thread `CAMetalLayer` tests for `LayerHost` `framebufferOnly` preservation, lazy
//! `COPY_SRC` upgrades for `backdrop_blur`, and partial-redraw lifecycle resets.

#![allow(unsafe_code)]

use std::sync::Arc;

use objc2::{
    MainThreadMarker,
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool},
};

use super::LayerHost;
use crate::render::KeptDraw;
use crate::tooling::AppSpec;
use crate::{Color, Cx, El, col};

/// Polls Metal work to completion before and after presenting so tight test loops retire frames cleanly.
fn draw_frame<S: 'static>(host: &mut LayerHost<S>) -> super::EmbedFrame {
    let _ = host.core.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    let frame = host.frame();
    let _ = host.core.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    frame
}

#[test]
fn layer_host_preserves_framebuffer_only_and_upgrades_lazily_for_backdrop_blur() {
    crate::testing::on_main();
}

fn layer_host_preserves_framebuffer_only_and_upgrades_lazily_for_backdrop_blur_on_main(
    _mtm: MainThreadMarker,
) {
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
    // SAFETY: `layer` outlives `host` (dropped before `layer`); `on_main` guarantees UI thread.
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
    crate::testing::on_main();
}

fn layer_host_partial_redraw_preserves_framebuffer_only_and_resets_on_lifecycle_on_main(
    _mtm: MainThreadMarker,
) {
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
    // SAFETY: `layer1` outlives the attached surface (detached/dropped before `layer1`);
    // `on_main` guarantees execution on the process's real main thread.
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

crate::testing::register_main_thread_tests! {
    layer_host_preserves_framebuffer_only_and_upgrades_lazily_for_backdrop_blur
        => layer_host_preserves_framebuffer_only_and_upgrades_lazily_for_backdrop_blur_on_main,
    layer_host_partial_redraw_preserves_framebuffer_only_and_resets_on_lifecycle
        => layer_host_partial_redraw_preserves_framebuffer_only_and_resets_on_lifecycle_on_main,
}
