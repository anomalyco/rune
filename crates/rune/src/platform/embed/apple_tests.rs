//! Main-thread `CAMetalLayer` tests for [`LayerHost`] swap-chain frame latency (`App::frame_latency`
//! and [`LayerHostOptions::frame_latency`]) across initial attach, resize/scale changes, detach,
//! and reattach onto a fresh `CAMetalLayer`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::Arc;

use rune_objc::Retained;
use rune_objc::quartz_core::CAMetalLayer;

use super::{LayerHost, LayerHostOptions};
use crate::testing::MainThreadMarker;
use crate::app::AppSpec;
use crate::{App, WideColorBlend, WideColorDepth, col};

#[test]
fn layer_host_honors_frame_latency_across_resize_and_reattach() { crate::testing::on_main(); }

fn layer_host_honors_frame_latency_across_resize_and_reattach_on_main(_mtm: MainThreadMarker) {
    let make_layer = CAMetalLayer::new;
    let max_drawables = |layer: &CAMetalLayer| -> usize { layer.maximum_drawable_count() };
    let spec = || AppSpec::new("embed-frame-latency", (120.0, 80.0), || (), |_: &(), _| col());

    // 1. Default `App::new(spec)` keeps 3 drawables (`desired_maximum_frame_latency = 2`).
    let default_layer = make_layer();
    // SAFETY: `default_layer` is a valid retained `CAMetalLayer` outliving `host`.
    let host = unsafe {
        LayerHost::from_core_animation_layer_app(
            Retained::as_ptr(&default_layer) as *mut c_void,
            App::new(spec()),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(host) = host else { return };
    assert_eq!(host.core.surface.as_ref().expect("attached").config.desired_maximum_frame_latency, 2);
    assert_eq!(max_drawables(&default_layer), 3, "default LayerHost must keep 3 drawables");
    drop(host);
    drop(default_layer);

    // 2. `App::frame_latency(1)` sets 2 drawables and preserves it across resize, scale change,
    //    and detach + reattach onto a fresh `CAMetalLayer`.
    let layer1 = make_layer();
    // SAFETY: `layer1` is a valid retained `CAMetalLayer` outliving `host` until detached.
    let mut host = unsafe {
        LayerHost::from_core_animation_layer_app(
            Retained::as_ptr(&layer1) as *mut c_void,
            App::new(spec()).frame_latency(1),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    }
    .expect("frame_latency(1) LayerHost");
    assert_eq!(host.core.surface.as_ref().expect("attached").config.desired_maximum_frame_latency, 1);
    assert_eq!(max_drawables(&layer1), 2, "frame_latency(1) must set maximumDrawableCount = 2");

    // Resize and scale change (simulating iOS rotation / trait scale change) must preserve 2 drawables.
    host.resize((390.0, 844.0), 3.0);
    assert_eq!(host.core.surface.as_ref().expect("attached").config.desired_maximum_frame_latency, 1);
    assert_eq!(max_drawables(&layer1), 2, "resize must preserve maximumDrawableCount = 2");

    // Detach and reattach onto a fresh `CAMetalLayer` must still configure 2 drawables.
    host.detach_surface();
    let layer2 = make_layer();
    // SAFETY: `layer2` is a valid retained `CAMetalLayer` outliving `host`.
    unsafe {
        host.attach_core_animation_layer(
            Retained::as_ptr(&layer2) as *mut c_void,
            (844.0, 390.0),
            3.0,
        )
        .expect("reattach CAMetalLayer");
    }
    assert_eq!(host.core.surface.as_ref().expect("attached").config.desired_maximum_frame_latency, 1);
    assert_eq!(max_drawables(&layer2), 2, "reattach must preserve maximumDrawableCount = 2");
    drop(host);
    drop(layer2);
    drop(layer1);

    // 3. `from_core_animation_layer_configured_with` (used by iOS `RuneView`) and
    //    `LayerHostOptions::frame_latency` honour `1` -> 2 drawables and clamp `0` -> 2, `3` -> 3.
    let s = spec();
    for (requested, expected_latency, expected_drawables) in [
        (Some(0), 1, 2),
        (Some(1), 1, 2),
        (Some(2), 2, 3),
        (Some(3), 2, 3),
        (None, 2, 3),
    ] {
        let layer = make_layer();
        // SAFETY: `layer` is a valid retained `CAMetalLayer` outliving `host`.
        let host = unsafe {
            LayerHost::from_core_animation_layer_configured_with(
                Retained::as_ptr(&layer) as *mut c_void,
                &s,
                Box::new(()),
                (120.0, 80.0),
                3.0,
                true,
                Arc::new(|| {}),
                None,
                false,
                WideColorBlend::Linear,
                WideColorDepth::Float16,
                requested,
            )
        }
        .expect("configured LayerHost");
        assert_eq!(
            host.core.surface.as_ref().expect("attached").config.desired_maximum_frame_latency,
            expected_latency,
            "requested={requested:?}"
        );
        assert_eq!(max_drawables(&layer), expected_drawables, "requested={requested:?}");
        drop(host);
        drop(layer);
    }

    let opt_layer = make_layer();
    // SAFETY: `opt_layer` is a valid retained `CAMetalLayer` outliving `host`.
    let opt_host = unsafe {
        LayerHost::from_core_animation_layer_with_options(
            Retained::as_ptr(&opt_layer) as *mut c_void,
            &s,
            (),
            (120.0, 80.0),
            3.0,
            true,
            Arc::new(|| {}),
            LayerHostOptions::default().frame_latency(1),
        )
    }
    .expect("options frame_latency(1) LayerHost");
    assert_eq!(max_drawables(&opt_layer), 2, "LayerHostOptions::frame_latency(1) must set 2 drawables");
    drop(opt_host);
    drop(opt_layer);
}

/// Attaching a 256 KiB app state on the UI/main thread (matching `CAMetalLayer`'s thread contract)
/// must succeed and render cleanly through both public `from_core_animation_layer_app` and iOS's
/// `from_core_animation_layer_configured_with` + in-place clipboard/observability/compositor setup.
/// (1 MB spawned-thread stack bounds are verified on the pure-Rust `App::into_parts` +
/// `runtime_for_configured` path in `runtime::size_tests`.)
#[test]
fn layer_host_attaches_large_state_on_main_thread() { crate::testing::on_main(); }

fn layer_host_attaches_large_state_on_main_thread_on_main(_mtm: MainThreadMarker) {
    struct BigState {
        bytes: [u8; 256 * 1024],
    }

    struct PassThrough;
    impl crate::compose::Compositor<BigState> for PassThrough {
        fn render(&mut self, f: &mut crate::compose::Frame<'_, BigState>) {
            f.draw_ui();
        }
    }

    fn view(_: &BigState, _: &mut crate::Cx<BigState>) -> crate::El {
        col().size(120.0, 80.0)
    }

    let make_layer = CAMetalLayer::new;

    // 1. Public `from_core_animation_layer_app` path with a 256 KiB state.
    let layer_app = make_layer();
    let spec = AppSpec::new(
        "embed-large-app",
        (120.0, 80.0),
        || BigState { bytes: [7; 256 * 1024] },
        view,
    );
    // SAFETY: `layer_app` is a valid retained `CAMetalLayer` outliving `host`;
    // `on_main` guarantees execution on the process's real main thread.
    let mut host = unsafe {
        LayerHost::from_core_animation_layer_app(
            Retained::as_ptr(&layer_app) as *mut c_void,
            App::new(spec),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    }
    .expect("from_core_animation_layer_app with 256 KiB state");
    assert_eq!(host.runtime().state.bytes[0], 7);
    assert_eq!(host.runtime().state.bytes[256 * 1024 - 1], 7);
    assert!(host.frame().drew, "from_core_animation_layer_app must render a frame");
    drop(host);
    drop(layer_app);

    // 2. iOS `BoxedApp::attach_layer` path: `from_core_animation_layer_configured_with`
    //    followed by in-place clipboard, observability, and compositor setup.
    let layer_ios = make_layer();
    let spec = AppSpec::new(
        "embed-large-ios",
        (120.0, 80.0),
        || BigState { bytes: [9; 256 * 1024] },
        view,
    );
    let (spec, state, _shared, runtime_config) = App::new(spec).into_parts(None);
    // SAFETY: `layer_ios` is a valid retained `CAMetalLayer` outliving `host`;
    // `on_main` guarantees execution on the process's real main thread.
    let mut host = unsafe {
        LayerHost::from_core_animation_layer_configured_with(
            Retained::as_ptr(&layer_ios) as *mut c_void,
            &spec,
            state,
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
            Some(runtime_config),
            false,
            WideColorBlend::Linear,
            WideColorDepth::Float16,
            None,
        )
    }
    .expect("from_core_animation_layer_configured_with with 256 KiB state");
    host.enable_system_clipboard();
    host.set_observability(crate::frame::stage::WindowObservability::default(), Some("ios-main"));
    host.set_boxed_compositor(Box::new(PassThrough));
    assert!(host.clipboard.is_some());
    assert!(host.runtime().track_marks);
    assert_eq!(host.runtime().state.bytes[0], 9);
    assert_eq!(host.runtime().state.bytes[256 * 1024 - 1], 9);
    assert!(host.frame().drew, "configured LayerHost must render a frame");
    drop(host);
    drop(layer_ios);
}

#[test]
fn layer_host_app_with_gpu_reuses_device_and_queue() { crate::testing::on_main(); }

fn layer_host_app_with_gpu_reuses_device_and_queue_on_main(_mtm: MainThreadMarker) {
    use std::sync::Mutex;
    use crate::compose::{Compositor, Frame};
    use crate::render::Gpu;

    let Ok(gpu) = Gpu::try_for_display(Gpu::instance(), rune_gpu::Features::empty()) else {
        return;
    };
    let expected_key = gpu.device.key();
    let expected_queue = gpu.queue.try_raw_metal_queue_ptr().map(|p| p.addr());

    let seen = Arc::new(Mutex::new(None));
    struct QueueProbe(Arc<Mutex<Option<(rune_gpu::DeviceKey, Option<usize>)>>>);
    impl Compositor<()> for QueueProbe {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            *self.0.lock().unwrap() = Some((
                f.device.key(),
                f.queue.try_raw_metal_queue_ptr().map(|p| p.addr()),
            ));
            f.draw_ui();
        }
    }

    let layer = CAMetalLayer::new();
    let app = App::new(AppSpec::new("embed-with-gpu", (120.0, 80.0), || (), |_: &(), _| col()))
        .with_gpu(gpu)
        .compositor(QueueProbe(Arc::clone(&seen)));
    // SAFETY: `layer` is a live retained `CAMetalLayer` owned by this test and outlives `host`.
    let mut host = unsafe {
        LayerHost::from_core_animation_layer_app(
            Retained::as_ptr(&layer) as *mut c_void,
            app,
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    }
    .expect("LayerHost must adopt App::with_gpu");
    assert!(host.frame().drew, "first frame must draw on supplied GPU");
    assert_eq!(
        *seen.lock().unwrap(),
        Some((expected_key, expected_queue)),
        "Compositor::render must receive the exact device and Metal command queue from App::with_gpu",
    );
    drop(host);
    drop(layer);

    // A lost caller-supplied GPU must be rejected instead of silently falling back to SHARED_GPU.
    let Ok(lost_gpu) = Gpu::try_for_display(Gpu::instance(), rune_gpu::Features::empty()) else {
        return;
    };
    lost_gpu.device.destroy();
    let _ = lost_gpu.device.poll(rune_gpu::PollType::Poll);
    assert!(lost_gpu.is_lost());
    let lost_layer = CAMetalLayer::new();
    let lost_app = App::new(AppSpec::new("embed-lost-gpu", (120.0, 80.0), || (), |_: &(), _| col()))
        .with_gpu(lost_gpu);
    // SAFETY: `lost_layer` is a live retained `CAMetalLayer` owned by this test.
    let res = unsafe {
        LayerHost::from_core_animation_layer_app(
            Retained::as_ptr(&lost_layer) as *mut c_void,
            lost_app,
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let err = match res {
        Ok(_) => panic!("lost App::with_gpu must be rejected"),
        Err(err) => err.to_string(),
    };
    assert!(err.contains("lost"), "unexpected error: {err}");
    drop(lost_layer);
}

crate::testing::register_main_thread_tests! {
    layer_host_honors_frame_latency_across_resize_and_reattach => layer_host_honors_frame_latency_across_resize_and_reattach_on_main,
    layer_host_attaches_large_state_on_main_thread => layer_host_attaches_large_state_on_main_thread_on_main,
    layer_host_app_with_gpu_reuses_device_and_queue => layer_host_app_with_gpu_reuses_device_and_queue_on_main,
}
