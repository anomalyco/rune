#![cfg(target_os = "macos")]
#![allow(unsafe_code)]

use std::sync::OnceLock;

use rune_objc::quartz_core::CAMetalLayer;
use rune_objc::{AnyObject, Class, Imp, Retained, Sel, autoreleasepool, class, msg_send, register_once, sel};

use super::from_layer_direct;
use super::hosting::{
    HOST_OCCLUSION_AUTO, HOST_OCCLUSION_OCCLUDED, HOST_OCCLUSION_VISIBLE, resolve_host_occlusion,
};

unsafe extern "C-unwind" fn delegate_self(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    this
}

unsafe extern "C-unwind" fn delegate_occlusion_zero(_this: *mut AnyObject, _cmd: Sel) -> usize {
    0
}

fn new_occluded_delegate() -> Retained<AnyObject> {
    static SLOT: OnceLock<&'static Class> = OnceLock::new();
    let cls = register_once(&SLOT, class!(NSObject), c"RuneGpuTestOccludedWindowDelegate", |b| {
        // SAFETY: `delegate_self` matches `-(id)window` (`@@:`).
        let win_imp: Imp = unsafe {
            std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject, Imp>(
                delegate_self,
            )
        };
        // SAFETY: `delegate_occlusion_zero` matches `-(NSUInteger)occlusionState` (`Q@:`).
        let occ_imp: Imp = unsafe {
            std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> usize, Imp>(
                delegate_occlusion_zero,
            )
        };
        // SAFETY: Method IMPs match their Objective-C type encodings.
        unsafe {
            b.add_method(sel!(window), win_imp, c"@@:");
            b.add_method(sel!(occlusionState), occ_imp, c"Q@:");
        }
    });
    // SAFETY: `cls` is a registered `NSObject` subclass; `+new` returns `+1`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }.expect("+new returned null")
}

fn new_metal_layer() -> Retained<CAMetalLayer> {
    // SAFETY: `+[CAMetalLayer new]` returns a `+1` retained `CAMetalLayer`.
    let raw: *mut CAMetalLayer = unsafe { msg_send![class!(CAMetalLayer), new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }.expect("CAMetalLayer +new returned null")
}

#[test]
fn resolve_host_occlusion_matrix() {
    assert_eq!(resolve_host_occlusion(HOST_OCCLUSION_AUTO, false), None);
    assert_eq!(resolve_host_occlusion(HOST_OCCLUSION_AUTO, true), Some(false));
    assert_eq!(resolve_host_occlusion(HOST_OCCLUSION_VISIBLE, false), Some(false));
    assert_eq!(resolve_host_occlusion(HOST_OCCLUSION_VISIBLE, true), Some(false));
    assert_eq!(resolve_host_occlusion(HOST_OCCLUSION_OCCLUDED, false), Some(true));
    assert_eq!(resolve_host_occlusion(HOST_OCCLUSION_OCCLUDED, true), Some(true));
}

#[test]
fn host_occlusion_override_applies_without_off_main_lease() {
    autoreleasepool(|| {
        let layer = new_metal_layer();
        let delegate = new_occluded_delegate();
        // SAFETY: `layer` is an unattached test `CAMetalLayer` and `delegate` outlives it.
        unsafe {
            let (): () = msg_send![layer.as_any_object(), setDelegate: delegate.as_ptr()];
        }
        let surface = from_layer_direct(layer);

        // SAFETY: `delegate` is a stateless thread-safe test double, not a real AppKit view.
        assert!(unsafe { surface.is_occluded_on_main() });

        surface.set_host_occluded(false);
        assert!(!surface.is_occluded(), "explicit false must count without an off-main lease");

        surface.set_host_occluded(true);
        assert!(surface.is_occluded(), "explicit true must count without an off-main lease");

        // SAFETY: Clear the unretained/weak delegate before `delegate` drops.
        unsafe {
            let (): () = msg_send![surface.layer().as_any_object(), setDelegate: std::ptr::null::<AnyObject>()];
        }
        drop(surface);
        drop(delegate);
    });
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn get_current_texture_honors_override_and_ignoring_occlusion_bypasses_it() {
    use crate::metal::exports;
    use crate::types::{
        CompositeAlphaMode, DeviceDescriptor, InstanceDescriptor, PresentMode,
        RequestAdapterOptions, SurfaceConfiguration, TextureFormat, TextureUsages,
    };

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let Ok((device, _queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };

    autoreleasepool(|| {
        let layer = new_metal_layer();
        // SAFETY: `layer` is a live `CAMetalLayer` retained by `Surface::from_ca_layer`.
        let surface = unsafe { exports::Surface::from_ca_layer(layer.as_ptr().cast()) }
            .expect("wrap CAMetalLayer as Surface");
        surface.configure(
            &device,
            &SurfaceConfiguration {
                usage: TextureUsages::RENDER_ATTACHMENT,
                format: TextureFormat::Bgra8Unorm,
                color_space: Default::default(),
                width: 64,
                height: 64,
                present_mode: PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: CompositeAlphaMode::Opaque,
                view_formats: Vec::new(),
            },
        );

        assert!(crate::set_metal_surface_occluded(&surface, true));
        assert!(
            matches!(surface.get_current_texture(), crate::CurrentSurfaceTexture::Occluded),
            "explicitly occluded surface must refuse normal acquire without a lease",
        );

        let forced = crate::metal::get_current_texture_ignoring_occlusion(&surface);
        assert!(
            matches!(forced, crate::CurrentSurfaceTexture::Success(_)),
            "ignoring occlusion must acquire a drawable, got {forced:?}",
        );
        drop(forced);

        assert!(crate::set_metal_surface_occluded(&surface, false));
        let unoccluded = surface.get_current_texture();
        assert!(
            matches!(unoccluded, crate::CurrentSurfaceTexture::Success(_)),
            "explicit false override must acquire without a lease, got {unoccluded:?}",
        );
        drop(unoccluded);

        assert_eq!(crate::metal::release_surface_drawables(&surface), Some(false));
        assert!(
            matches!(
                crate::metal::get_current_texture_ignoring_occlusion(&surface),
                crate::CurrentSurfaceTexture::Occluded,
            ),
            "ignoring occlusion must still respect release_surface_drawables suppression",
        );
        assert!(crate::metal::restore_surface_drawables(&surface, 64, 64));
    });
}

#[cfg(not(feature = "test-gpu-noop"))]
fn layer_residency(layer: &CAMetalLayer) -> Option<(usize, u64)> {
    // `CAMetalLayer.residencySet` is public API starting on macOS 15.
    // SAFETY: `CAMetalLayer` is an `NSObject` subclass and `layer` is a live reference.
    let obj = unsafe { &*layer.as_ptr().cast::<rune_objc::foundation::NSObject>() };
    if !obj.responds_to_selector(sel!(residencySet)) {
        return None;
    }
    // SAFETY: `layer` is a live `CAMetalLayer` verified to respond to `residencySet`.
    let rs: *mut AnyObject = unsafe { msg_send![layer.as_any_object(), residencySet] };
    if rs.is_null() {
        return None;
    }
    // SAFETY: `rs` is a live `id<MTLResidencySet>` returning `NSUInteger` and `uint64_t`.
    let (count, bytes): (usize, u64) = unsafe {
        (msg_send![rs, allocationCount], msg_send![rs, allocatedSize])
    };
    Some((count, bytes))
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn demoting_frame_latency_evicts_idle_drawables_and_preserves_layer_state() {
    use crate::metal::exports;
    use crate::types::{
        CompositeAlphaMode, DeviceDescriptor, InstanceDescriptor, PollType, PresentMode,
        RequestAdapterOptions, SurfaceColorSpace, SurfaceConfiguration, TextureFormat,
        TextureUsages,
    };

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let Ok((device, _queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };

    autoreleasepool(|| {
        let layer = new_metal_layer();
        // SAFETY: `layer` is a live `CAMetalLayer` retained by `Surface::from_ca_layer`.
        let surface = unsafe { exports::Surface::from_ca_layer(layer.as_ptr().cast()) }
            .expect("wrap CAMetalLayer as Surface");
        let (width, height) = (1024u32, 1024u32);
        let mut config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format: TextureFormat::Bgra8Unorm,
            color_space: SurfaceColorSpace::DisplayP3,
            width,
            height,
            present_mode: PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
        };
        surface.configure(&device, &config);
        assert_eq!(layer.maximum_drawable_count(), 3);

        let expected_size = rune_objc::CGSize::new(f64::from(width), f64::from(height));
        let expected_format = layer.pixel_format();
        let expected_fb_only = layer.framebuffer_only();
        let expected_colorspace = layer.colorspace().map(|cs| cs.as_ptr());

        // Acquire three drawables simultaneously so Core Animation populates all three slots.
        let mut held = Vec::with_capacity(3);
        for _ in 0..3 {
            match surface.get_current_texture() {
                crate::CurrentSurfaceTexture::Success(st) => held.push(st),
                other => panic!("expected drawable while populating pool, got {other:?}"),
            }
        }

        // Demotion must be refused while any drawable is still checked out.
        assert!(!crate::metal::set_surface_frame_latency(&surface, 1));
        assert_eq!(layer.maximum_drawable_count(), 3);
        assert_eq!(layer.drawable_size(), expected_size);

        for st in held {
            st.present();
        }
        device.poll(PollType::wait_indefinitely()).expect("poll device");

        let before = layer_residency(&layer);
        assert!(crate::metal::set_surface_frame_latency(&surface, 1));
        assert_eq!(layer.maximum_drawable_count(), 2);
        assert_eq!(layer.drawable_size(), expected_size);
        assert_eq!(layer.pixel_format(), expected_format);
        assert_eq!(layer.framebuffer_only(), expected_fb_only);
        assert_eq!(layer.colorspace().map(|cs| cs.as_ptr()), expected_colorspace);

        if let (Some((before_count, before_bytes)), Some((after_count, after_bytes))) =
            (before, layer_residency(&layer))
        {
            let one_drawable = u64::from(width) * u64::from(height) * 4;
            assert!(
                before_count >= 3,
                "expected 3 pooled drawables before demotion, got {before_count}",
            );
            assert!(
                after_count <= 2,
                "expected idle drawables evicted on demotion, got {after_count} (was {before_count})",
            );
            assert!(
                after_bytes + one_drawable <= before_bytes,
                "expected at least one full drawable ({one_drawable} B) released: {before_bytes} -> {after_bytes}",
            );
        }

        // Next frame after demotion receives a full-size drawable and can re-promote to 3.
        match surface.get_current_texture() {
            crate::CurrentSurfaceTexture::Success(st) => {
                assert_eq!((st.texture.width(), st.texture.height()), (width, height));
                drop(st);
            }
            other => panic!("expected full-size drawable after demotion, got {other:?}"),
        }
        assert!(crate::metal::set_surface_frame_latency(&surface, 2));
        assert_eq!(layer.maximum_drawable_count(), 3);

        // Suppressed (hidden) and 1×1 surfaces also demote cleanly without altering `drawableSize`.
        assert_eq!(crate::metal::release_surface_drawables(&surface), Some(false));
        assert!(crate::metal::set_surface_frame_latency(&surface, 1));
        assert_eq!(layer.drawable_size(), rune_objc::CGSize::new(1.0, 1.0));
        assert!(crate::metal::restore_surface_drawables(&surface, width, height));
        assert_eq!(layer.maximum_drawable_count(), 2);

        config.width = 1;
        config.height = 1;
        config.desired_maximum_frame_latency = 2;
        surface.configure(&device, &config);
        assert!(crate::metal::set_surface_frame_latency(&surface, 1));
        assert_eq!(layer.maximum_drawable_count(), 2);
        assert_eq!(layer.drawable_size(), rune_objc::CGSize::new(1.0, 1.0));
        assert!(!surface.raw.post_evict.is_active(), "1×1 demotion skips eviction and stays idle");
    });
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn demotion_and_hidden_restore_arm_post_evict_gate_until_first_present_settles() {
    use crate::metal::exports;
    use crate::types::{
        CompositeAlphaMode, DeviceDescriptor, InstanceDescriptor, PollType, PresentMode,
        RequestAdapterOptions, SurfaceConfiguration, TextureFormat, TextureUsages,
    };

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let Ok((device, _queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };

    autoreleasepool(|| {
        let layer = new_metal_layer();
        // SAFETY: `layer` is a live `CAMetalLayer` retained by `Surface::from_ca_layer`.
        let surface = unsafe { exports::Surface::from_ca_layer(layer.as_ptr().cast()) }
            .expect("wrap CAMetalLayer as Surface");
        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format: TextureFormat::Bgra8Unorm,
            color_space: Default::default(),
            width: 128,
            height: 128,
            present_mode: PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
        };
        surface.configure(&device, &config);
        assert!(!surface.raw.post_evict.is_active());

        // Demoting 3 -> 2 arms the one-shot gate; discarding the first drawable re-arms it.
        assert!(crate::metal::set_surface_frame_latency(&surface, 1));
        assert!(surface.raw.post_evict.is_armed());
        let discarded = match surface.get_current_texture() {
            crate::CurrentSurfaceTexture::Success(st) => st,
            other => panic!("expected first post-evict drawable, got {other:?}"),
        };
        assert!(!surface.raw.post_evict.is_armed());
        drop(discarded);
        assert!(surface.raw.post_evict.is_armed());

        // Presenting the first post-evict drawable transitions to `Presented` (and yields
        // `SlotBusy` if a second acquire arrives before `addPresentedHandler:` fires).
        let first = match surface.get_current_texture() {
            crate::CurrentSurfaceTexture::Success(st) => st,
            other => panic!("expected re-armed post-evict drawable, got {other:?}"),
        };
        first.present();
        device.poll(PollType::wait_indefinitely()).expect("poll device");
        match surface.get_current_texture() {
            crate::CurrentSurfaceTexture::Timeout => {
                assert_eq!(
                    surface.raw.take_last_timeout_reason(),
                    Some(crate::MetalTimeoutReason::SlotBusy),
                );
            }
            crate::CurrentSurfaceTexture::Success(st) => {
                assert!(!surface.raw.post_evict.is_active());
                drop(st);
            }
            other => panic!("unexpected second post-evict acquire result: {other:?}"),
        }

        // Hidden release resets the gate; restoring above 1×1 re-arms it; full configure resets it.
        assert_eq!(crate::metal::release_surface_drawables(&surface), Some(false));
        assert!(!surface.raw.post_evict.is_active());
        assert!(crate::metal::restore_surface_drawables(&surface, 128, 128));
        assert!(surface.raw.post_evict.is_armed());
        surface.configure(&device, &config);
        assert!(!surface.raw.post_evict.is_active());
    });
}
