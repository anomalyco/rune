#![allow(unsafe_code)]

use super::*;
use rune_objc::app_kit::NSColorSpace;
use rune_objc::foundation::{NSDictionary, NSNull, NSObject};
use rune_objc::quartz_core::{CALayer, CAMetalLayer};
use rune_objc::{
    AnyObject, CGSize, Class, Imp, NSString, Retained, Sel, autoreleasepool, class, msg_send,
    register_once, sel,
};

fn layer_colorspace_name(layer: &CAMetalLayer) -> Option<String> {
    layer.colorspace().and_then(|s| s.name()).map(|n| n.to_string_utf8())
}

// TODO(rune-objc): Remove once `surface.rs` migrates off `objc2`.
fn retain_objc2_color_space(cs: Option<&objc2_app_kit::NSColorSpace>) -> Option<Retained<NSColorSpace>> {
    cs.and_then(|c| {
        // SAFETY: Both `NSColorSpace` types are align-1 opaque wrappers; `retain_raw` adds `+1`.
        unsafe { Retained::retain_raw(std::ptr::from_ref(c).cast_mut().cast()) }
    })
}

// TODO(rune-objc): Remove once `surface::layer_occluded` takes `&rune_objc::AnyObject`.
fn is_layer_occluded(layer: &CALayer) -> bool {
    // SAFETY: `CALayer` and `objc2::runtime::AnyObject` are align-1 opaque wrappers; `layer` is live.
    unsafe { layer_occluded(&*layer.as_ptr().cast::<objc2::runtime::AnyObject>()) }
}

/// A late drawable stays at the window's top left at its own size, rather than stretching
/// to a resized window: under winit's flipped view, and under an unflipped one.
#[test]
fn a_metal_layer_pins_its_contents_to_the_window_top_left() {
    for flipped in [true, false] {
        let (parent, layer) = (CALayer::new(), CAMetalLayer::new());
        parent.set_geometry_flipped(flipped);
        parent.add_sublayer(&layer);
        // SAFETY: the layer outlives the surface.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&crate::render::Gpu::instance(), layer.as_ptr().cast()) }.expect("a Metal layer surface");
        pin_contents_top_left(&surface, crate::MacColorSpace::Srgb, None);
        let gravity = layer.contents_gravity().expect("contentsGravity").to_string_utf8();
        assert_eq!(gravity, if flipped { "bottomLeft" } else { "topLeft" }, "flipped: {flipped}");
        assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceSRGB"), "the layer's contents are tagged sRGB");
        drop(surface);
    }
}

/// `pin_contents_top_left` clears `CAMetalLayer.colorspace` to `nil` for
/// `MacColorSpace::Unmanaged` while keeping its gravity and disabled implicit actions.
#[test]
fn a_metal_layer_clears_colorspace_for_unmanaged() {
    let (parent, layer) = (CALayer::new(), CAMetalLayer::new());
    parent.add_sublayer(&layer);
    // SAFETY: the layer outlives the surface.
    let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&crate::render::Gpu::instance(), layer.as_ptr().cast()) }.expect("a Metal layer surface");

    pin_contents_top_left(&surface, crate::MacColorSpace::Srgb, None);
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceSRGB"));

    pin_contents_top_left(&surface, crate::MacColorSpace::Unmanaged, None);
    assert_eq!(layer_colorspace_name(&layer), None, "Unmanaged clears CAMetalLayer.colorspace to nil");
    drop(surface);
}

/// `apply_window_color_space_to` sets `NSColorSpace.sRGBColorSpace` for `MacColorSpace::Srgb`
/// (covering wgpu windows and overlay panels) and clears it to `nil` for
/// `MacColorSpace::Unmanaged` (covering both ordinary windows and adopted panels).
#[test]
fn window_color_space_seam_sets_srgb_and_clears_unmanaged() {
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct FakeWindow {
        space: RefCell<Option<Retained<NSColorSpace>>>,
        calls: Cell<usize>,
    }

    impl ColorSpaceTarget for FakeWindow {
        fn set_color_space(&self, color_space: Option<&objc2_app_kit::NSColorSpace>) {
            self.calls.set(self.calls.get() + 1);
            *self.space.borrow_mut() = retain_objc2_color_space(color_space);
        }
    }

    let win = FakeWindow::default();
    let eq_space = |expected: &NSColorSpace| {
        win.space.borrow().as_deref().is_some_and(|s| s.is_equal(Some(expected.as_any_object())))
    };
    apply_window_color_space_to(&win, crate::MacColorSpace::Srgb, false);
    assert_eq!(win.calls.get(), 1);
    assert!(eq_space(&NSColorSpace::srgb()));

    apply_window_color_space_to(&win, crate::MacColorSpace::Unmanaged, false);
    assert_eq!(win.calls.get(), 2);
    assert!(win.space.borrow().is_none(), "Unmanaged clears NSWindow.colorSpace to nil");

    apply_window_color_space_to(&win, crate::MacColorSpace::Srgb, false);
    assert_eq!(win.calls.get(), 3);
    assert!(eq_space(&NSColorSpace::srgb()));

    apply_window_color_space_to(&win, crate::MacColorSpace::Srgb, true);
    assert_eq!(win.calls.get(), 4);
    assert!(eq_space(&NSColorSpace::extended_srgb()));

    apply_window_color_space_to(&win, crate::MacColorSpace::Unmanaged, true);
    assert_eq!(win.calls.get(), 5);
    assert!(eq_space(&NSColorSpace::extended_srgb()));
}

/// Native Metal surface reconfiguration (as on resize or sRGB-blend pixel-format switches)
/// preserves both `kCGColorSpaceSRGB` (`MacColorSpace::Srgb`) and `nil` (`MacColorSpace::Unmanaged`).
#[cfg(feature = "metal-backend")]
#[test]
fn native_metal_surface_reconfigure_preserves_srgb_and_unmanaged_tags() {
    let layer = CAMetalLayer::new();
    let instance = crate::gpu::metal::instance();
    // SAFETY: `layer` outlives `surface`.
    let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("native Metal surface");
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
        compatible_surface: Some(&surface),
        ..Default::default()
    }))
    .expect("native Metal adapter");
    let (device, _queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).expect("native Metal device");
    let mut config = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        width: 64,
        height: 32,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: rune_gpu::SurfaceColorSpace::Auto,
    };
    surface.configure(&device, &config);

    pin_contents_top_left(&surface, crate::MacColorSpace::Srgb, None);
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceSRGB"));
    config.width = 128;
    config.height = 64;
    config.format = rune_gpu::TextureFormat::Bgra8UnormSrgb;
    surface.configure(&device, &config);
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceSRGB"), "Srgb survives resize and format switch");

    pin_contents_top_left(&surface, crate::MacColorSpace::Unmanaged, None);
    assert_eq!(layer_colorspace_name(&layer), None);
    config.width = 96;
    config.height = 48;
    config.format = rune_gpu::TextureFormat::Bgra8Unorm;
    surface.configure(&device, &config);
    assert_eq!(layer_colorspace_name(&layer), None, "Unmanaged survives resize and format switch");
    config.format = rune_gpu::TextureFormat::Bgra8UnormSrgb;
    surface.configure(&device, &config);
    assert_eq!(layer_colorspace_name(&layer), None, "Unmanaged survives sRGB pixel-format switch");
    drop(surface);
}

/// `pin_contents_top_left` suppresses Core Animation's default 0.25 s implicit animations on
/// `contentsScale` and geometry via the layer's `actions` dictionary (leaving `delegate` unset
/// so occlusion walks still reach the hosting `NSView`), and `sync_contents_scale` updates
/// `contentsScale` immediately while ignoring non-positive or non-finite values.
#[test]
fn a_metal_layer_disables_implicit_scale_and_geometry_animations() {
    let (parent, layer) = (CALayer::new(), CAMetalLayer::new());
    parent.add_sublayer(&layer);
    layer.set_contents_scale(1.0);
    // SAFETY: `layer` outlives `surface`.
    let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&crate::render::Gpu::instance(), layer.as_ptr().cast()) }.expect("a Metal layer surface");
    pin_contents_top_left(&surface, crate::MacColorSpace::Srgb, None);

    assert!(layer.delegate().is_none(), "pin_contents_top_left must leave delegate unset for occlusion walks");
    let null = NSNull::null();
    // SAFETY: `layer` is a live `CAMetalLayer`; `actions` returns an `NSDictionary *` (or null).
    let actions_raw: *mut NSDictionary = unsafe { msg_send![&*layer, actions] };
    // SAFETY: Retains the returned `NSDictionary`.
    let actions = unsafe { Retained::retain_raw(actions_raw) }.expect("pin_contents_top_left sets an actions dictionary");
    for key in ["contentsScale", "bounds", "position", "contents", "contentsGravity"] {
        let ns_key = NSString::from_str(key);
        // SAFETY: `ns_key` is a valid non-null `NSString *`.
        let entry = unsafe { actions.object_for_key(ns_key.as_objc_ptr()) };
        let entry_ptr = entry.as_ref().map_or(std::ptr::null(), |e| e.as_ptr().cast_const());
        assert_eq!(entry_ptr, null.as_objc_ptr().cast_const(), "actions[{key}] should be NSNull");
    }

    sync_contents_scale(&surface, 2.0);
    assert_eq!(layer.contents_scale(), 2.0);
    sync_contents_scale(&surface, 1.0);
    assert_eq!(layer.contents_scale(), 1.0);
    for invalid in [0.0, -2.0, f32::NAN, f32::INFINITY] {
        sync_contents_scale(&surface, invalid);
    }
    assert_eq!(layer.contents_scale(), 1.0, "non-positive and non-finite scales are ignored");
    drop(surface);
}
/// Overlay panel options carry `OverlaySpec::macos_color_space` through
/// `overlay_panel_native_options` into `apply_window_color_space_to` and `pin_contents_top_left`,
/// keeping default overlays sRGB and letting `MacColorSpace::Unmanaged` clear both the panel
/// and its off-screen `CAMetalLayer` to `nil`.
#[test]
fn overlay_panel_color_space_options_drive_panel_seam_and_metal_layer() {
    use std::cell::RefCell;

    #[derive(Default)]
    struct FakePanel {
        space: RefCell<Option<Retained<NSColorSpace>>>,
    }
    impl ColorSpaceTarget for FakePanel {
        fn set_color_space(&self, color_space: Option<&objc2_app_kit::NSColorSpace>) {
            *self.space.borrow_mut() = retain_objc2_color_space(color_space);
        }
    }

    let layer = CAMetalLayer::new();
    // SAFETY: `layer` outlives `surface`.
    let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&crate::render::Gpu::instance(), layer.as_ptr().cast()) }.expect("overlay Metal layer surface");
    let panel = FakePanel::default();
    let eq_space = |expected: &NSColorSpace| {
        panel.space.borrow().as_deref().is_some_and(|s| s.is_equal(Some(expected.as_any_object())))
    };

    let srgb_opts = super::super::overlay_panel_native_options(crate::OverlayLevel::Status, crate::MacColorSpace::Srgb);
    assert_eq!(srgb_opts.shadow, Some(false));
    assert_eq!(srgb_opts.level, Some(25));
    assert_eq!(srgb_opts.color_space, crate::MacColorSpace::Srgb);
    apply_window_color_space_to(&panel, srgb_opts.color_space, false);
    assert!(eq_space(&NSColorSpace::srgb()));
    pin_contents_top_left(&surface, srgb_opts.color_space, None);
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceSRGB"));

    let unmanaged_opts = super::super::overlay_panel_native_options(crate::OverlayLevel::AboveOverlays, crate::MacColorSpace::Unmanaged);
    assert_eq!(unmanaged_opts.shadow, Some(false));
    assert_eq!(unmanaged_opts.level, Some(27));
    assert_eq!(unmanaged_opts.color_space, crate::MacColorSpace::Unmanaged);
    apply_window_color_space_to(&panel, unmanaged_opts.color_space, false);
    assert!(panel.space.borrow().is_none(), "Unmanaged overlay panel clears NSWindow.colorSpace to nil");
    pin_contents_top_left(&surface, unmanaged_opts.color_space, None);
    assert_eq!(layer_colorspace_name(&layer), None, "Unmanaged overlay clears CAMetalLayer.colorspace to nil");

    apply_window_color_space_to(&panel, srgb_opts.color_space, true);
    assert!(eq_space(&NSColorSpace::extended_srgb()));
    pin_contents_top_left(&surface, srgb_opts.color_space, Some(rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear));
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceExtendedLinearSRGB"));
    assert!(layer.wants_extended_dynamic_range_content(), "wide_color linear enables CAMetalLayer.wantsExtendedDynamicRangeContent");

    pin_contents_top_left(&surface, srgb_opts.color_space, Some(rune_gpu::SurfaceColorSpace::ExtendedSrgb));
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceExtendedSRGB"));
    assert!(layer.wants_extended_dynamic_range_content(), "wide_color ExtendedSrgb keeps CAMetalLayer.wantsExtendedDynamicRangeContent");

    apply_wide_color_layer(&surface, rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear);
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceExtendedLinearSRGB"));
    apply_wide_color_layer(&surface, rune_gpu::SurfaceColorSpace::ExtendedSrgb);
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceExtendedSRGB"));
    drop(surface);
}
/// Verifies on a standalone off-screen `CAMetalLayer` (never attached to any `NSWindow` or
/// `NSView`) that `frame_latency` and `DrawableCountPolicy` (`LaunchDrawables`) drive
/// `maximumDrawableCount` as specified on both Rune's native Metal backend and wgpu's Metal
/// backend: default (`None`) starts at 2 drawables across Frame 1 idle, promotes to 3 on
/// continuous motion / gesture (via the native fast path without `Surface::configure` on native
/// Metal), demotes back to 2 on idle rest on native Metal, and `Some(1)` stays at 2 permanently.
#[test]
fn metal_layer_maximum_drawable_count_follows_frame_latency_and_launch_drawables() {
    use crate::window::{LaunchDrawables, frame_latency};

    let check_instance = |instance: rune_gpu::Instance, is_native: bool, label: &str| {
        let layer = CAMetalLayer::new();
        assert!(layer.superlayer().is_none(), "{label}: off-screen layer must stay detached");
        // SAFETY: `layer` outlives `surface`.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("Metal surface");
        let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("Metal adapter");
        let (device, _queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).expect("Metal device");
        let mut config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            format: rune_gpu::TextureFormat::Bgra8Unorm,
            width: 64,
            height: 32,
            present_mode: rune_gpu::PresentMode::Fifo,
            desired_maximum_frame_latency: frame_latency(None),
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: rune_gpu::SurfaceColorSpace::Auto,
        };
        let max_drawables = || layer.maximum_drawable_count();

        // Default (`None` -> ceiling 2): starts at 2 drawables through Frame 1 idle.
        let mut policy = LaunchDrawables::cap(&mut config);
        surface.configure(&device, &config);
        assert_eq!(max_drawables(), 2, "{label}: launch starts at 2 drawables");
        assert_eq!(policy.settle_frame(false, false), None, "{label}: Frame 1 idle stays at 2");
        assert_eq!(max_drawables(), 2, "{label}: idle reading keeps 2 drawables");

        // Continuous motion promotes Two -> TwoWarm -> Three (3 drawables).
        assert_eq!(policy.settle_frame(true, false), None, "{label}: 1 active frame warms without allocating");
        let promoted = policy.settle_frame(true, false).expect("2 consecutive active frames promote to 3 drawables");
        assert_eq!(promoted, 2);
        config.desired_maximum_frame_latency = promoted;
        if is_native {
            assert!(crate::gpu::set_metal_surface_frame_latency(&surface, promoted));
        } else {
            assert!(!crate::gpu::set_metal_surface_frame_latency(&surface, promoted));
            surface.configure(&device, &config);
        }
        assert_eq!(max_drawables(), 3, "{label}: continuous motion holds 3 drawables");

        // Idle rest demotes Three -> Two on native Metal via fast path; wgpu stays at 3.
        if is_native {
            let demoted = policy.idle_rest(true, true).expect("native Metal demotes on drained idle rest");
            assert_eq!(demoted, 1);
            assert!(crate::gpu::set_metal_surface_frame_latency(&surface, demoted));
            assert_eq!(max_drawables(), 2, "{label}: idle rest returns to 2 drawables");
        } else {
            assert_eq!(policy.idle_rest(true, false), None, "{label}: wgpu skips idle demote");
            assert_eq!(max_drawables(), 3, "{label}: wgpu keeps 3 drawables without reconfigure");
        }

        // Opt-in `frame_latency(1)`: stays FixedTwo and keeps 2 drawables even during gestures.
        config.desired_maximum_frame_latency = frame_latency(Some(1));
        let mut fixed = LaunchDrawables::cap(&mut config);
        surface.configure(&device, &config);
        assert_eq!(max_drawables(), 2, "{label}: frame_latency(1) keeps 2 drawables");
        assert_eq!(fixed.settle_frame(true, true), None);
        assert_eq!(fixed.idle_rest(true, is_native), None);
        assert_eq!(max_drawables(), 2, "{label}: frame_latency(1) stays at 2 during motion");

        // Clamping: 0 -> 1 (2 drawables), 3 -> 2 (3 drawables).
        config.desired_maximum_frame_latency = frame_latency(Some(0));
        surface.configure(&device, &config);
        assert_eq!(max_drawables(), 2, "{label}: 0 clamps to 2 drawables");
        config.desired_maximum_frame_latency = frame_latency(Some(3));
        surface.configure(&device, &config);
        assert_eq!(max_drawables(), 3, "{label}: 3 clamps to 3 drawables");
        drop(surface);
    };

    #[cfg(feature = "metal-backend")]
    check_instance(crate::gpu::metal::instance(), true, "native-metal");

    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::METAL;
    let wgpu_instance = rune_gpu::Instance::new(desc);
    let is_native = {
        #[cfg(feature = "metal-backend")]
        {
            crate::gpu::metal::owns_instance(&wgpu_instance)
        }
        #[cfg(not(feature = "metal-backend"))]
        {
            false
        }
    };
    if !is_native {
        check_instance(wgpu_instance, false, "wgpu-metal");
    }
}
/// Driving a standalone detached `CAMetalLayer` (never attached to any `NSWindow` or `NSView`)
/// and `Renderer` through 24 live-resize (`presentsWithTransaction`) size changes followed by
/// macOS idle rest (`poll(Poll)` + `give_back(false)`) empties the Metal retire queue (releasing
/// held `CAMetalDrawable` and command-buffer references), returns live HAL texture and bind-group
/// counts to the single-size baseline, keeps HAL buffers within Metal `Store`'s 3x ring bound,
/// and frees every resource on teardown.
#[cfg(feature = "metal-backend")]
#[test]
fn detached_metal_layer_retires_presented_drawables_on_idle_poll_and_bounds_resize_textures() {
    use std::time::Duration;

    autoreleasepool(|| {
        let instance = crate::gpu::metal::instance();
        let layer = CAMetalLayer::new();
        assert!(layer.superlayer().is_none(), "off-screen layer must never attach to a window");
        // SAFETY: `layer` outlives `surface`.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("Metal surface");
        let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("Metal adapter");
        let (device, queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).expect("Metal device");
        let mut config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            format: rune_gpu::TextureFormat::Bgra8Unorm,
            width: 800,
            height: 600,
            present_mode: rune_gpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: rune_gpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        let mut renderer = crate::render::Renderer::new(&device, rune_gpu::TextureFormat::Bgra8Unorm);
        renderer.set_srgb_blend(true);
        let view_fn = |_s: &(), _cx: &mut crate::Cx<()>| {
            crate::col().w_full().h_full().fill(crate::Color::BLACK)
                .child(crate::el().key("card").w_full().h(100.0).radius(8.0).opacity(0.95).fill(crate::Color::WHITE.alpha(0.2)).child(crate::text("Resize")))
                .child(crate::el().key("blur").size(96.0, 32.0).radius(8.0).backdrop_blur(8.0).fill(crate::Color::WHITE.alpha(0.12)))
                .child(crate::el().key("cached").w_full().h(64.0).cache().fill(crate::Color::WHITE.alpha(0.15)).child(crate::text("Cached")))
        };
        let mut rt = crate::Runtime::new((), view_fn, (400.0, 300.0), crate::Env::new(true, 2.0));
        rt.set_srgb_blend(true);

        let draw_one = |rt: &mut crate::Runtime<()>, renderer: &mut crate::render::Renderer, config: &rune_gpu::SurfaceConfiguration, surface: &rune_gpu::Surface<'_>| {
            autoreleasepool(|| {
                rt.set_viewport((config.width as f32 / 2.0, config.height as f32 / 2.0), 2.0);
                rt.frame(1.0 / 60.0);
                let frame = match surface.get_current_texture() {
                    rune_gpu::CurrentSurfaceTexture::Success(f) | rune_gpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                    other => panic!("drawable: {other:?}"),
                };
                let view = frame.texture.create_view(&Default::default());
                let mut enc = device.create_command_encoder(&Default::default());
                renderer.upload_images(&device, &queue, &mut rt.images);
                renderer.prepare(&device, &queue, &mut rt.text.atlas, &rt.instances, (config.width, config.height));
                renderer.draw(&mut enc, &view, rt.clear_color());
                renderer.before_submit(&mut enc);
                queue.submit([enc.finish()]);
                queue.present(frame);
            });
        };

        draw_one(&mut rt, &mut renderer, &config, &surface);
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("baseline poll");
        rt.text.rest();
        rt.images.rest();
        renderer.give_back(false, &mut rt.text.atlas.resident_caches, &rt.images);
        #[cfg(feature = "test-gpu-counters")]
        let base = {
            let c = device.get_internal_counters().hal;
            (c.textures.read(), c.buffers.read(), c.bind_groups.read())
        };

        // 24 rapid live-resize steps ending back at the initial size.
        layer.set_presents_with_transaction(true);
        for i in 1..=23u32 {
            config.width = 640 + (i * 53) % 480;
            config.height = 420 + (i * 41) % 360;
            surface.configure(&device, &config);
            draw_one(&mut rt, &mut renderer, &config, &surface);
        }
        config.width = 800;
        config.height = 600;
        surface.configure(&device, &config);
        draw_one(&mut rt, &mut renderer, &config, &surface);
        layer.set_presents_with_transaction(false);

        // Retire the final GPU pass strictly through the non-blocking idle-rest poll path (bounded
        // wait so a busy CI runner whose Metal pass takes >80 ms does not flake, without falling
        // back to `PollType::Wait`).
        assert!(crate::window::rest::should_poll_on_idle_rest(true, false));
        let deadline = crate::time::now() + Duration::from_secs(5);
        let status = loop {
            let status = device.poll(rune_gpu::PollType::Poll).expect("non-blocking Metal poll");
            if status == rune_gpu::PollStatus::QueueEmpty || crate::time::now() >= deadline {
                break status;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(status, rune_gpu::PollStatus::QueueEmpty, "idle poll retires all completed Metal command buffers and drawables");
        rt.text.rest();
        rt.images.rest();
        renderer.give_back(false, &mut rt.text.atlas.resident_caches, &rt.images);
        assert_eq!(renderer.spare_layers(), 0);
        #[cfg(feature = "test-gpu-counters")]
        {
            let c = device.get_internal_counters().hal;
            assert_eq!(
                (c.textures.read(), c.bind_groups.read()),
                (base.0, base.2),
                "HAL texture and bind-group counters return to single-size baseline after 24 resizes + idle rest"
            );
            // Rapid back-to-back submits overlap with in-flight GPU work, so Metal's
            // `Store` keeps up to `SPARES` (2) warm ring buffers per live written buffer.
            let buffers = c.buffers.read();
            assert!(
                (base.1..=base.1 * 3).contains(&buffers),
                "HAL buffer counter stays bounded by Metal Store ring depth (1..=3x baseline {}): got {}",
                base.1,
                buffers
            );
        }
        drop(renderer);
        drop(surface);
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("teardown poll");
        #[cfg(feature = "test-gpu-counters")]
        {
            let c = device.get_internal_counters().hal;
            assert_eq!(
                (c.textures.read(), c.buffers.read(), c.bind_groups.read()),
                (0, 0, 0),
                "dropping renderer and surface frees every Metal resource including Store spares"
            );
        }
    });
}

/// Shrinking a detached `CAMetalLayer`'s `drawableSize` to `1×1` while hidden and restoring its
/// configured dimensions before the next show works on both Rune's native Metal backend and
/// wgpu's Metal backend, and the next acquired drawable matches the restored full size.
#[test]
fn metal_layer_shrinks_drawable_size_while_hidden_and_restores_before_draw() {
    let check_instance = |instance: rune_gpu::Instance, label: &str| {
        autoreleasepool(|| {
            let layer = CAMetalLayer::new();
            // SAFETY: `layer` outlives `surface`.
            let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("Metal surface");
            let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
            .expect("Metal adapter");
            let (device, queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).expect("Metal device");
            let config = rune_gpu::SurfaceConfiguration {
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
                format: rune_gpu::TextureFormat::Bgra8Unorm,
                width: 320,
                height: 200,
                present_mode: rune_gpu::PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
                view_formats: vec![],
                color_space: rune_gpu::SurfaceColorSpace::Auto,
            };
            surface.configure(&device, &config);
            let drawable_size = || layer.drawable_size();
            let present_one = || -> rune_gpu::Extent3d {
                autoreleasepool(|| {
                    let frame = match surface.get_current_texture() {
                        rune_gpu::CurrentSurfaceTexture::Success(f) | rune_gpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                        other => panic!("{label}: drawable: {other:?}"),
                    };
                    let size = frame.texture.size();
                    let enc = device.create_command_encoder(&Default::default());
                    queue.submit([enc.finish()]);
                    queue.present(frame);
                    size
                })
            };

            assert_eq!(drawable_size(), CGSize::new(320.0, 200.0), "{label}: initial configured size");
            assert_eq!(present_one(), rune_gpu::Extent3d { width: 320, height: 200, depth_or_array_layers: 1 });
            assert_eq!(present_one(), rune_gpu::Extent3d { width: 320, height: 200, depth_or_array_layers: 1 });
            device.poll(rune_gpu::PollType::wait_indefinitely()).expect("retire before hide");

            // Hide: shrink to 1×1 (clamping 0 to 1 as well).
            set_drawable_size(&surface, 0, 0);
            assert_eq!(drawable_size(), CGSize::new(1.0, 1.0), "{label}: 0×0 clamps to 1×1");
            set_drawable_size(&surface, 1, 1);
            assert_eq!(drawable_size(), CGSize::new(1.0, 1.0), "{label}: shrunk while hidden");

            // Show: restore full size before next acquire and verify full-size drawable.
            set_drawable_size(&surface, config.width, config.height);
            assert_eq!(drawable_size(), CGSize::new(320.0, 200.0), "{label}: restored before show");
            assert_eq!(present_one(), rune_gpu::Extent3d { width: 320, height: 200, depth_or_array_layers: 1 });
            device.poll(rune_gpu::PollType::wait_indefinitely()).expect("retire after wake");
            drop(surface);
        });
    };

    #[cfg(feature = "metal-backend")]
    check_instance(crate::gpu::metal::instance(), "native-metal");

    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::METAL;
    check_instance(rune_gpu::Instance::new(desc), "wgpu-metal");
}

/// Verifies on a standalone detached `CAMetalLayer` (never attached to any `NSWindow` or
/// `NSView`) that `surface_config_with(..., vsync)` drives `CAMetalLayer.displaySyncEnabled`
/// (`true` -> synced `AutoVsync`, `false` -> unsynced `AutoNoVsync`) on both Rune's native Metal
/// backend and wgpu's Metal backend.
#[test]
fn metal_layer_display_sync_follows_vsync_setting() {
    let check_instance = |instance: rune_gpu::Instance, label: &str| {
        let layer = CAMetalLayer::new();
        // SAFETY: `layer` outlives `surface`.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("Metal surface");
        let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("Metal adapter");
        let (device, _queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).expect("Metal device");
        let display_sync = || layer.display_sync_enabled();

        let (synced, _) = crate::window::surface_config_with(&surface, &adapter, (64, 32), true, false, false, true)
            .expect("synced surface config");
        assert_eq!(synced.present_mode, rune_gpu::PresentMode::AutoVsync, "{label}: default vsync uses AutoVsync");
        surface.configure(&device, &synced);
        assert!(display_sync(), "{label}: default vsync enables CAMetalLayer.displaySyncEnabled");

        let (unsynced, _) = crate::window::surface_config_with(&surface, &adapter, (64, 32), true, false, false, false)
            .expect("unsynced surface config");
        assert_eq!(unsynced.present_mode, rune_gpu::PresentMode::AutoNoVsync, "{label}: vsync(false) uses AutoNoVsync");
        surface.configure(&device, &unsynced);
        assert!(!display_sync(), "{label}: vsync(false) disables CAMetalLayer.displaySyncEnabled");
        drop(surface);
    };

    #[cfg(feature = "metal-backend")]
    check_instance(crate::gpu::metal::instance(), "native-metal");

    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::METAL;
    check_instance(rune_gpu::Instance::new(desc), "wgpu-metal");
}

unsafe extern "C-unwind" fn delegate_self(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject { this }
unsafe extern "C-unwind" fn delegate_occlusion_zero(_this: *mut AnyObject, _cmd: Sel) -> usize { 0 }

fn new_test_delegate(slot: &'static std::sync::OnceLock<&'static Class>, name: &std::ffi::CStr, with_occlusion: bool) -> Retained<AnyObject> {
    let cls = register_once(slot, class!(NSObject), name, |b| {
        // SAFETY: `delegate_self` matches `-(id)window` (`@@:`).
        let win_imp: Imp = unsafe { std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject, Imp>(delegate_self) };
        // SAFETY: `win_imp` matches `@@:`.
        unsafe { b.add_method(sel!(window), win_imp, c"@@:"); }
        if with_occlusion {
            // SAFETY: `delegate_occlusion_zero` matches `-(NSUInteger)occlusionState` (`Q@:`).
            let occ_imp: Imp = unsafe { std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> usize, Imp>(delegate_occlusion_zero) };
            // SAFETY: `occ_imp` matches `Q@:`.
            unsafe { b.add_method(sel!(occlusionState), occ_imp, c"Q@:"); }
        }
    });
    // SAFETY: `cls` is a registered `NSObject` subclass; `+new` returns `+1`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }.expect("+new returned null")
}

/// `layer_occluded` sends `window` and `occlusionState` only to objects that answer them: a
/// delegate that isn't a view is passed over for the next one up the tree, and a window without
/// an occlusion state reads as on screen, where either send would raise an exception.
#[test]
fn layer_occluded_skips_delegates_without_a_window() {
    static COVERED_CLS: std::sync::OnceLock<&'static Class> = std::sync::OnceLock::new();
    static BARE_CLS: std::sync::OnceLock<&'static Class> = std::sync::OnceLock::new();
    let (parent, layer) = (CALayer::new(), CALayer::new());
    parent.add_sublayer(&layer);
    let plain = NSObject::new();
    let covered = new_test_delegate(&COVERED_CLS, c"RuneTestCoveredWindow", true);
    let bare = new_test_delegate(&BARE_CLS, c"RuneTestBareWindow", false);
    // SAFETY: Delegates outlive the walks and are cleared to null below.
    unsafe {
        layer.set_delegate(plain.as_objc_ptr());
        assert!(!is_layer_occluded(&layer), "no window anywhere up the tree");
        parent.set_delegate(covered.as_ptr());
        assert!(is_layer_occluded(&layer), "the walk passes a delegate without a window");
        layer.set_delegate(bare.as_ptr());
        assert!(!is_layer_occluded(&layer), "a window without an occlusion state reads as on screen");
        layer.set_delegate(covered.as_ptr());
        assert!(is_layer_occluded(&layer), "the first view's window decides");
        layer.set_delegate(std::ptr::null());
        parent.set_delegate(std::ptr::null());
    }
}

/// Verifies on a standalone detached `CAMetalLayer` (never attached to any `NSWindow` or
/// `NSView`) that `surface_config_with` omits both `COPY_DST` and `COPY_SRC` on Metal so
/// `CAMetalLayer.framebufferOnly` starts `true` (preserving Apple Silicon AFBC), flips to
/// `false` when lazily upgraded to `COPY_SRC`, exposes `COPY_SRC` (without `COPY_DST`) on the
/// acquired drawable, and restores `framebufferOnly == true` when reverted to
/// `RENDER_ATTACHMENT` — on both Rune's native Metal backend and wgpu's Metal backend (#4388).
#[test]
fn metal_layer_starts_framebuffer_only_and_upgrades_copy_src_lazily() {
    let check_instance = |instance: rune_gpu::Instance, label: &str| {
        let layer = CAMetalLayer::new();
        // SAFETY: `layer` outlives `surface`.
        let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("Metal surface");
        let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("Metal adapter");
        let (device, _queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).expect("Metal device");
        let framebuffer_only = || layer.framebuffer_only();

        let (mut config, _) = crate::window::surface_config_with(&surface, &adapter, (64, 32), true, false, false, true)
            .expect("Metal surface config");
        assert_eq!(
            config.usage,
            rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            "{label}: steady-state Metal config omits COPY_DST and defers COPY_SRC",
        );
        surface.configure(&device, &config);
        assert!(framebuffer_only(), "{label}: steady-state Metal layer keeps framebufferOnly = YES (AFBC)");

        // Lazy upgrade to COPY_SRC disables framebufferOnly without adding dead COPY_DST.
        config.usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
        surface.configure(&device, &config);
        assert!(!framebuffer_only(), "{label}: upgraded COPY_SRC layer sets framebufferOnly = NO");
        if let rune_gpu::CurrentSurfaceTexture::Success(frame) | rune_gpu::CurrentSurfaceTexture::Suboptimal(frame) =
            surface.get_current_texture()
        {
            assert!(frame.texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC), "{label}: drawable exposes COPY_SRC");
            assert!(!frame.texture.usage().contains(rune_gpu::TextureUsages::COPY_DST), "{label}: drawable omits dead COPY_DST");
            drop(frame);
        }

        // Revert to RENDER_ATTACHMENT after cooldown restores framebufferOnly = YES.
        config.usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT;
        surface.configure(&device, &config);
        assert!(framebuffer_only(), "{label}: reverted Metal layer restores framebufferOnly = YES (AFBC)");
        drop(surface);
    };

    #[cfg(feature = "metal-backend")]
    check_instance(crate::gpu::metal::instance(), "native-metal");

    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::METAL;
    check_instance(rune_gpu::Instance::new(desc), "wgpu-metal");
}
