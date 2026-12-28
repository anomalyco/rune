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
