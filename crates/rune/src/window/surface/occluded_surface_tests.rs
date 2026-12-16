//! A Metal surface whose window reports itself covered, with no window server needed: the layer's
//! delegate stands in for the backing view, and is its own window.

#![allow(unsafe_code)]

use std::ffi::CStr;
use std::mem;
use std::sync::{Arc, OnceLock, atomic::{AtomicUsize, Ordering}};
use std::time::Duration;

use rune_objc::foundation::NSNull;
use rune_objc::quartz_core::CAMetalLayer;
use rune_objc::{AnyObject, Class, Imp, Retained, Sel, class, msg_send, register_once, sel};

use super::*;
use crate::frame::surface_stats::SurfaceMeter;
use crate::render::Gpu;

/// The fake window's `occlusionState`: 0 covered, 2 (`NSWindowOcclusionStateVisible`) shown.
static OCCLUSION: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C-unwind" fn fake_window(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    this
}

unsafe extern "C-unwind" fn fake_occlusion_state(_this: *mut AnyObject, _cmd: Sel) -> usize {
    OCCLUSION.load(Ordering::Relaxed)
}

unsafe extern "C-unwind" fn covered_occlusion_state(_this: *mut AnyObject, _cmd: Sel) -> usize {
    0
}

fn new_fake_view(
    slot: &'static OnceLock<&'static Class>,
    name: &CStr,
    occlusion: unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> usize,
) -> Retained<AnyObject> {
    let cls = register_once(slot, class!(NSObject), name, |builder| {
        // SAFETY: `fake_window` matches `- (id)window` (`@@:`).
        let window_imp = unsafe {
            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject, Imp>(
                fake_window,
            )
        };
        // SAFETY: `occlusion` matches `- (NSUInteger)occlusionState` (`Q@:` on LP64).
        let occlusion_imp = unsafe {
            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> usize, Imp>(
                occlusion,
            )
        };
        // SAFETY: both IMPs and Objective-C type encodings match their selectors.
        unsafe {
            assert!(builder.add_method(sel!(window), window_imp, c"@@:"));
            assert!(builder.add_method(sel!(occlusionState), occlusion_imp, c"Q@:"));
        }
    });
    // SAFETY: `cls` is a registered `NSObject` subclass; `+new` returns a `+1` instance.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }.expect("+[NSObject new] returned NULL")
}

/// An hour covered costs no failed `get_current_texture` (each leaks a texture id in
/// wgpu-core 30.0.1) and a re-check at most every two seconds; uncovered, it draws.
#[test]
fn an_occluded_surface_never_asks_wgpu_and_draws_once_visible() {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let view = new_fake_view(&CLASS, c"RuneFakeOccludedView", fake_occlusion_state);
    let layer = CAMetalLayer::new();
    // SAFETY: `layer` and `view` are live ObjC objects owned by this test; `view` outlives `layer`.
    unsafe { layer.set_delegate(view.as_ptr()) };
    let instance = Gpu::instance();
    // SAFETY: `layer` is a live `CAMetalLayer` that outlives `surface` in this test.
    let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("a Metal layer surface");
    let gpu = match Gpu::try_new(instance, Some(&surface)) {
        Ok(gpu) => gpu,
        Err(error) => return eprintln!("skipped: {error}"),
    };
    let Some((config, _)) = surface_config(&surface, &gpu.adapter, (64, 64), false, false) else {
        return eprintln!("skipped: the adapter can't present to a Metal layer");
    };
    surface.configure(&gpu.device, &config);

    OCCLUSION.store(0, Ordering::Relaxed);
    // TODO(rune-objc): pass `layer.as_any_object()` directly once `platform::macos::layer_occluded`
    // migrates off `objc2`.
    // SAFETY: `layer` is a live `CAMetalLayer` whose delegate is the live `FakeView` above;
    // both `AnyObject` wrappers are align-1 opaque types borrowed (`+0`) for the call.
    assert!(unsafe {
        crate::platform::macos::layer_occluded(&*layer.as_objc_ptr().cast::<objc2::runtime::AnyObject>())
    });
    let mut meter = SurfaceMeter::new("occluded", Arc::default());
    let start = crate::time::now();
    let (mut at, mut backoff, mut checks) = (start, Backoff::default(), 0u64);
    while at < start + Duration::from_secs(3600) {
        if let Ok(_frame) = acquire(&surface, &gpu, &config, true, 1, &mut meter) { panic!("an occluded surface got a drawable"); }
        checks += 1;
        backoff.step(BackoffEvent::Missed { missed: Missed::Occluded, paced: false, now: at });
        at = backoff.deadline().expect("occlusion re-checks on a deadline");
    }
    let totals = meter.totals();
    assert_eq!(totals.failed(), 0, "wgpu was asked for drawables it refuses as occluded");
    assert_eq!(totals.skipped, checks);
    assert!(checks <= 3600 / 2 + 3, "{checks} re-checks in an hour occluded");

    OCCLUSION.store(2, Ordering::Relaxed);
    let frame = acquire(&surface, &gpu, &config, true, 1, &mut meter).expect("a visible surface gets a drawable");
    let target = frame.texture.create_view(&Default::default());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view: &target, depth_slice: None, resolve_target: None,
            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
        })],
        ..Default::default()
    });
    gpu.queue.submit([encoder.finish()]);
    gpu.queue.present(frame);
    meter.presented();
    assert_eq!((meter.totals().presents, meter.totals().failed()), (1, 0));
}

/// A window's first frame draws before the window server reports the window on screen:
/// `PresumeShown` gets it a drawable from wgpu, and puts the layer's own delegate back.
#[test]
fn a_presumed_shown_surface_gets_its_first_drawable_while_reported_covered() {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let view = new_fake_view(&CLASS, c"RuneFakeCoveredView", covered_occlusion_state);
    let layer = CAMetalLayer::new();
    // SAFETY: `layer` and `view` are live ObjC objects owned by this test; `view` outlives `layer`.
    unsafe { layer.set_delegate(view.as_ptr()) };
    let instance = Gpu::instance();
    // SAFETY: `layer` is a live `CAMetalLayer` that outlives `surface` in this test.
    let surface = unsafe { crate::gpu::create_metal_surface_from_layer(&instance, layer.as_ptr().cast()) }.expect("a Metal layer surface");
    let gpu = match Gpu::try_new(instance, Some(&surface)) {
        Ok(gpu) => gpu,
        Err(error) => return eprintln!("skipped: {error}"),
    };
    let Some((config, _)) = surface_config(&surface, &gpu.adapter, (64, 64), false, false) else {
        return eprintln!("skipped: the adapter can't present to a Metal layer");
    };
    surface.configure(&gpu.device, &config);
    let mut meter = SurfaceMeter::new("first", Arc::default());
    assert!(acquire(&surface, &gpu, &config, true, 1, &mut meter).is_err(), "a covered window gets no drawable");

    let shown = crate::platform::macos::PresumeShown::new(&surface).expect("a Metal surface");
    assert!(!crate::platform::macos::surface_occluded(&surface));
    let stand_in = layer.delegate().expect("PresumeShown installed a stand-in delegate");
    let null = NSNull::null();
    // SAFETY: `stand_in` is the live `ShownWindow` delegate installed by `PresumeShown::new`.
    let action: *const AnyObject = unsafe {
        msg_send![
            &stand_in,
            actionForLayer: layer.as_objc_ptr(),
            forKey: std::ptr::null::<AnyObject>()
        ]
    };
    assert!(
        std::ptr::eq(action, null.as_objc_ptr()),
        "PresumeShown suppresses implicit Core Animation actions",
    );
    drop(stand_in);
    let frame = acquire(&surface, &gpu, &config, true, 1, &mut meter).expect("the first frame's drawable");
    drop(frame);
    drop(shown);

    let delegate = layer.delegate();
    assert!(
        delegate.is_some_and(|d| std::ptr::eq(d.as_ptr(), view.as_ptr())),
        "the layer's delegate is back",
    );
    assert!(crate::platform::macos::surface_occluded(&surface));
    assert_eq!(meter.totals().failed(), 0, "wgpu was never asked while covered");
}
