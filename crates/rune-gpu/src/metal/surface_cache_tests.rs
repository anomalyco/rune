//! Unit and integration tests for `MetalSurface`'s shallow hosting-window occlusion cache on macOS.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::{Retained, Weak, autoreleasepool};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, Message, define_class, msg_send,
};
use objc2_quartz_core::{CALayer, CALayerDelegate, CAMetalLayer};
use crate::metal::Mutex;

use super::{MetalSurface, NS_WINDOW_OCCLUSION_STATE_VISIBLE};

struct CacheWindowIvars {
    occlusion: AtomicUsize,
    occlusion_calls: AtomicUsize,
}

define_class!(
    /// Mock `NSWindow` with mutable `occlusionState` and call counter.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "RuneGpuCacheTestWindow"]
    #[ivars = CacheWindowIvars]
    struct CacheTestWindow;

    unsafe impl NSObjectProtocol for CacheTestWindow {}

    impl CacheTestWindow {
        #[unsafe(method(occlusionState))]
        fn occlusion_state(&self) -> usize {
            self.ivars().occlusion_calls.fetch_add(1, Ordering::SeqCst);
            self.ivars().occlusion.load(Ordering::SeqCst)
        }
    }
);

define_class!(
    /// Mock window object that intentionally does not implement `occlusionState`.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "RuneGpuCacheTestBareWindow"]
    struct CacheTestBareWindow;

    unsafe impl NSObjectProtocol for CacheTestBareWindow {}
);

struct CacheViewIvars {
    window: Mutex<Option<Weak<NSObject>>>,
    window_calls: AtomicUsize,
}

define_class!(
    /// Mock backing `NSView` layer delegate whose `window` target can be reparented or cleared
    /// while holding only a weak reference so deallocation tests release the window immediately.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "RuneGpuCacheTestView"]
    #[ivars = CacheViewIvars]
    struct CacheTestView;

    unsafe impl NSObjectProtocol for CacheTestView {}
    unsafe impl CALayerDelegate for CacheTestView {}

    impl CacheTestView {
        #[unsafe(method_id(window))]
        fn window(&self) -> Option<Retained<NSObject>> {
            self.ivars().window_calls.fetch_add(1, Ordering::SeqCst);
            let loaded = {
                let guard = self.ivars().window.lock();
                guard.as_ref().and_then(Weak::load)
            };
            loaded
        }
    }
);

fn make_window(occlusion: usize) -> Retained<CacheTestWindow> {
    let alloc = CacheTestWindow::alloc().set_ivars(CacheWindowIvars {
        occlusion: AtomicUsize::new(occlusion),
        occlusion_calls: AtomicUsize::new(0),
    });
    // SAFETY: `CacheTestWindow` inherits directly from `NSObject`; `super.init` initializes it.
    unsafe { msg_send![super(alloc), init] }
}

fn make_bare_window() -> Retained<CacheTestBareWindow> {
    // SAFETY: `new` on an `NSObject` subclass with no ivars.
    unsafe { msg_send![CacheTestBareWindow::class(), new] }
}

fn make_view(window: Option<&NSObject>) -> Retained<CacheTestView> {
    let weak = window.map(|w| Weak::from_retained(&w.retain()));
    let alloc = CacheTestView::alloc().set_ivars(CacheViewIvars {
        window: Mutex::new(weak),
        window_calls: AtomicUsize::new(0),
    });
    // SAFETY: `CacheTestView` inherits directly from `NSObject`; `super.init` initializes it.
    unsafe { msg_send![super(alloc), init] }
}

fn set_view_window(view: &CacheTestView, window: Option<&NSObject>) {
    let next = window.map(|w| Weak::from_retained(&w.retain()));
    let prev = std::mem::replace(&mut *view.ivars().window.lock(), next);
    drop(prev);
}

fn offscreen_metal_surface() -> (Retained<CAMetalLayer>, wgpu::Surface<'static>, wgpu::Device) {
    let instance = crate::metal::instance();
    let layer = CAMetalLayer::new();
    let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(
        Retained::as_ptr(&layer)
            .cast_mut()
            .cast::<std::ffi::c_void>(),
    );
    // SAFETY: `layer` is returned alongside `surface` and callers drop `surface` before `layer`.
    let surface = unsafe { instance.create_surface_unsafe(target) }.expect("MetalSurface");
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: Some(&surface),
        ..Default::default()
    }))
    .expect("MetalAdapter");
    let (device, _queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");
    (layer, surface, device)
}

fn surface_config() -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: 64,
        height: 64,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: wgpu::SurfaceColorSpace::Auto,
    }
}

/// Repeated visible queries hit the depth-1 weak cache; swapping the same superlayer's delegate
/// from visible to occluded (even while the old delegate stays alive) or clearing it to `nil`
/// invalidates the cache immediately.
#[test]
fn window_cache_hits_repeatedly_and_invalidates_on_delegate_swap_and_clear() {
    let (layer, surface, _device) = offscreen_metal_surface();
    let metal = surface.as_custom::<MetalSurface>().expect("MetalSurface");

    let win_visible = make_window(NS_WINDOW_OCCLUSION_STATE_VISIBLE);
    let win_occluded = make_window(0);
    let view_visible = make_view(Some(&win_visible));
    let view_occluded = make_view(Some(&win_occluded));

    let root = CALayer::new();
    root.addSublayer(&layer);
    root.setDelegate(Some(ProtocolObject::from_ref(&*view_visible)));

    for i in 1..=4usize {
        // SAFETY: `CacheTestView` and `CacheTestWindow` are `AnyThread` test doubles.
        assert!(
            !unsafe { metal.is_occluded_on_main() },
            "visible call {i} must return false"
        );
        assert_eq!(
            win_visible.ivars().occlusion_calls.load(Ordering::SeqCst),
            i
        );
        assert_eq!(view_visible.ivars().window_calls.load(Ordering::SeqCst), i);
        let guard = metal.window_cache.lock();
        let cached = guard.as_ref().expect("depth-1 host must stay cached");
        assert!(cached.superlayer.is_some());
        assert!(cached.responds_occlusion);
    }

    // Swap delegate on the same superlayer (`visible -> occluded`) while `view_visible` is alive.
    root.setDelegate(Some(ProtocolObject::from_ref(&*view_occluded)));
    // SAFETY: `AnyThread` test doubles.
    assert!(
        unsafe { metal.is_occluded_on_main() },
        "delegate swap to occluded must be seen"
    );
    assert_eq!(
        win_occluded.ivars().occlusion_calls.load(Ordering::SeqCst),
        1
    );

    // Clear delegate on the same superlayer (`occluded -> nil`) -> non-occluded and cache cleared.
    root.setDelegate(None);
    // SAFETY: `AnyThread` test doubles.
    assert!(
        !unsafe { metal.is_occluded_on_main() },
        "cleared delegate must report non-occluded"
    );
    assert!(
        metal.window_cache.lock().is_none(),
        "cleared delegate must evict stale cache"
    );

    drop(surface);
}

/// Reparenting the view between windows (`win_a -> win_b -> bare`) on the same superlayer and
/// delegate, or moving the layer to a new superlayer, immediately refreshes the cache.
#[test]
fn window_cache_detects_view_reparenting_and_superlayer_replacement() {
    let (layer, surface, _device) = offscreen_metal_surface();
    let metal = surface.as_custom::<MetalSurface>().expect("MetalSurface");

    let win_a = make_window(NS_WINDOW_OCCLUSION_STATE_VISIBLE);
    let win_b = make_window(0);
    let bare_win = make_bare_window();
    let view = make_view(Some(&win_a));

    let root_a = CALayer::new();
    root_a.addSublayer(&layer);
    root_a.setDelegate(Some(ProtocolObject::from_ref(&*view)));

    // SAFETY: `AnyThread` test doubles.
    assert!(
        !unsafe { metal.is_occluded_on_main() },
        "initial win_a is visible"
    );

    // Reparent `view` from `win_a` to `win_b` on the exact same `root_a` and `view` while `win_a`
    // stays alive.
    set_view_window(&view, Some(&win_b));
    // SAFETY: `AnyThread` test doubles.
    assert!(
        unsafe { metal.is_occluded_on_main() },
        "view reparenting to occluded win_b must miss"
    );
    assert_eq!(win_b.ivars().occlusion_calls.load(Ordering::SeqCst), 1);

    // Flip `win_b`'s occlusion state in place (cache hit reads live state).
    win_b
        .ivars()
        .occlusion
        .store(NS_WINDOW_OCCLUSION_STATE_VISIBLE, Ordering::SeqCst);
    // SAFETY: `AnyThread` test doubles.
    assert!(
        !unsafe { metal.is_occluded_on_main() },
        "win_b becoming visible must be seen"
    );
    assert_eq!(win_b.ivars().occlusion_calls.load(Ordering::SeqCst), 2);

    // Reparent `view` to a window lacking `occlusionState` -> re-evaluates selector capability.
    set_view_window(&view, Some(&bare_win));
    // SAFETY: `AnyThread` test doubles.
    assert!(
        !unsafe { metal.is_occluded_on_main() },
        "window without occlusionState is non-occluded"
    );
    assert!(
        !metal
            .window_cache
            .lock()
            .as_ref()
            .expect("bare window cached")
            .responds_occlusion,
        "reparenting to bare window must clear responds_occlusion"
    );

    // Move `layer` to a different superlayer `root_b` hosting an occluded window.
    let win_c = make_window(0);
    let view_c = make_view(Some(&win_c));
    let root_b = CALayer::new();
    root_b.setDelegate(Some(ProtocolObject::from_ref(&*view_c)));
    root_b.addSublayer(&layer);
    // SAFETY: `AnyThread` test doubles.
    assert!(
        unsafe { metal.is_occluded_on_main() },
        "superlayer replacement must invalidate cache"
    );

    root_a.setDelegate(None);
    root_b.setDelegate(None);
    drop(surface);
}

/// `configure()`, cached window deallocation, and depth-0-to-depth-1 layer attachment transitions
/// all invalidate or refresh `window_cache` cleanly.
#[test]
fn window_cache_invalidates_on_configure_window_dealloc_and_depth0_attach() {
    let (layer, surface, device) = offscreen_metal_surface();
    let metal = surface.as_custom::<MetalSurface>().expect("MetalSurface");

    let view = make_view(None);
    let root = CALayer::new();
    root.addSublayer(&layer);
    root.setDelegate(Some(ProtocolObject::from_ref(&*view)));

    // Populate cache with an ephemeral window, verify `configure()` clears it, repopulate, then
    // drop the window and verify the zeroing weak ref clears cleanly.
    autoreleasepool(|_| {
        let ephemeral = make_window(NS_WINDOW_OCCLUSION_STATE_VISIBLE);
        set_view_window(&view, Some(&ephemeral));
        // SAFETY: `AnyThread` test doubles.
        assert!(!unsafe { metal.is_occluded_on_main() });
        assert!(metal.window_cache.lock().is_some());

        surface.configure(&device, &surface_config());
        assert!(
            metal.window_cache.lock().is_none(),
            "configure() must clear window_cache"
        );

        // SAFETY: `AnyThread` test doubles.
        assert!(!unsafe { metal.is_occluded_on_main() });
        assert!(metal.window_cache.lock().is_some());
        set_view_window(&view, None);
    });
    // `ephemeral` is now deallocated; the cached weak ref must have zeroed.
    assert!(
        metal
            .window_cache
            .lock()
            .as_ref()
            .expect("entry still present before next check")
            .window
            .load()
            .is_none(),
        "deallocated window must zero its Weak<NSObject> entry"
    );
    // SAFETY: `AnyThread` test doubles.
    assert!(!unsafe { metal.is_occluded_on_main() });
    assert!(
        metal.window_cache.lock().is_none(),
        "dead window check must clear stale cache"
    );

    // Depth-0 detached layer caches with `superlayer == None`, then invalidates when attached to
    // a superlayer.
    layer.removeFromSuperlayer();
    let win_depth0 = make_window(NS_WINDOW_OCCLUSION_STATE_VISIBLE);
    set_view_window(&view, Some(&win_depth0));
    layer.setDelegate(Some(ProtocolObject::from_ref(&*view)));
    // SAFETY: `AnyThread` test doubles.
    assert!(!unsafe { metal.is_occluded_on_main() });
    assert!(
        metal
            .window_cache
            .lock()
            .as_ref()
            .expect("depth-0 cached")
            .superlayer
            .is_none(),
        "depth-0 cache entry must record superlayer = None"
    );

    let win_occluded = make_window(0);
    let view_occluded = make_view(Some(&win_occluded));
    layer.setDelegate(None);
    root.setDelegate(Some(ProtocolObject::from_ref(&*view_occluded)));
    root.addSublayer(&layer);
    // SAFETY: `AnyThread` test doubles.
    assert!(
        unsafe { metal.is_occluded_on_main() },
        "attaching to superlayer must miss depth-0 cache"
    );

    root.setDelegate(None);
    drop(surface);
}

/// End-to-end `Surface::get_current_texture()` observes reparenting and same-superlayer delegate
/// swaps when running on the main thread (e.g. `--test-threads=1`).
#[test]
fn window_cache_end_to_end_get_current_texture_on_main_thread() {
    let (layer, surface, device) = offscreen_metal_surface();
    surface.configure(&device, &surface_config());

    let win_visible = make_window(NS_WINDOW_OCCLUSION_STATE_VISIBLE);
    let win_occluded = make_window(0);
    let view = make_view(Some(&win_visible));
    let view_visible = make_view(Some(&win_visible));

    let root = CALayer::new();
    root.addSublayer(&layer);
    root.setDelegate(Some(ProtocolObject::from_ref(&*view)));

    if MainThreadMarker::new().is_some() {
        let first = surface.get_current_texture();
        assert!(!matches!(first, wgpu::CurrentSurfaceTexture::Occluded));
        drop(first);

        // Reparent `view` to `win_occluded` while `win_visible` stays alive -> must return Occluded.
        set_view_window(&view, Some(&win_occluded));
        assert!(matches!(
            surface.get_current_texture(),
            wgpu::CurrentSurfaceTexture::Occluded
        ));

        // Swap delegate on the same `root` to `view_visible` -> must acquire again.
        root.setDelegate(Some(ProtocolObject::from_ref(&*view_visible)));
        let recovered = surface.get_current_texture();
        assert!(!matches!(recovered, wgpu::CurrentSurfaceTexture::Occluded));
        drop(recovered);
    }

    root.setDelegate(None);
    drop(surface);
}
