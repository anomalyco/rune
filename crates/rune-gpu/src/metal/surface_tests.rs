//! Metal surface hosting-window resolution, wide-gamut / HDR color-space configuration,
//! `CAEDRMetadata` opt-in, and `display_hdr_info` tests on macOS (without visible GUI windows).

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{ClassType, MainThreadMarker, Message, define_class, msg_send};
use objc2_core_foundation::CGFloat;
use objc2_core_graphics::CGColorSpace;
use objc2_metal::MTLPixelFormat;
use objc2_quartz_core::{CALayer, CALayerDelegate, CAMetalLayer};

use super::EdrMetadata;
use super::surface::{
    hosting_window, is_occlusion_state_occluded, occluded, read_ns_screen_hdr_info,
    read_ns_window_occluded,
};

define_class!(
    /// A layer delegate that isn't a view: it has no `window`.
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestPlainLayerDelegate"]
    struct Plain;

    unsafe impl NSObjectProtocol for Plain {}
    unsafe impl CALayerDelegate for Plain {}
);

define_class!(
    /// A layer delegate standing in for a view, whose `window` is itself.
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestHostingLayerDelegate"]
    struct Hosting;

    unsafe impl NSObjectProtocol for Hosting {}
    unsafe impl CALayerDelegate for Hosting {}

    impl Hosting {
        #[unsafe(method_id(window))]
        fn window(&self) -> Retained<NSObject> { Retained::into_super(self.retain()) }
    }
);

define_class!(
    /// Mock `NSScreen` matching an idle Liquid Retina XDR panel (current 1.0, potential 16.0, reference 0.0).
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestIdleXdrScreen"]
    struct IdleXdrScreen;

    unsafe impl NSObjectProtocol for IdleXdrScreen {}

    impl IdleXdrScreen {
        #[unsafe(method(maximumExtendedDynamicRangeColorComponentValue))]
        fn current(&self) -> CGFloat { 1.0 }

        #[unsafe(method(maximumPotentialExtendedDynamicRangeColorComponentValue))]
        fn potential(&self) -> CGFloat { 16.0 }

        #[unsafe(method(maximumReferenceExtendedDynamicRangeColorComponentValue))]
        fn reference(&self) -> CGFloat { 0.0 }
    }
);

define_class!(
    /// Mock `NSScreen` matching an active HDR reference display preset (current 4.5, potential 16.0, reference 2.0).
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestActiveRefScreen"]
    struct ActiveRefScreen;

    unsafe impl NSObjectProtocol for ActiveRefScreen {}

    impl ActiveRefScreen {
        #[unsafe(method(maximumExtendedDynamicRangeColorComponentValue))]
        fn current(&self) -> CGFloat { 4.5 }

        #[unsafe(method(maximumPotentialExtendedDynamicRangeColorComponentValue))]
        fn potential(&self) -> CGFloat { 16.0 }

        #[unsafe(method(maximumReferenceExtendedDynamicRangeColorComponentValue))]
        fn reference(&self) -> CGFloat { 2.0 }
    }
);

define_class!(
    /// Mock view/window delegate whose `window` is itself and whose `screen` is `IdleXdrScreen`.
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestXdrWindowDelegate"]
    struct XdrWindowDelegate;

    unsafe impl NSObjectProtocol for XdrWindowDelegate {}
    unsafe impl CALayerDelegate for XdrWindowDelegate {}

    impl XdrWindowDelegate {
        #[unsafe(method_id(window))]
        fn window(&self) -> Retained<NSObject> { Retained::into_super(self.retain()) }

        #[unsafe(method_id(screen))]
        fn screen(&self) -> Retained<NSObject> {
            // SAFETY: `new` on an `NSObject` subclass with no ivars.
            let screen: Retained<IdleXdrScreen> = unsafe { msg_send![IdleXdrScreen::class(), new] };
            Retained::into_super(screen)
        }
    }
);

static OFF_MAIN_WINDOW_CALLS: AtomicUsize = AtomicUsize::new(0);
static OFF_MAIN_OCCLUSION_CALLS: AtomicUsize = AtomicUsize::new(0);

define_class!(
    /// Mock view delegate whose `window` selector returns `nil` (detached view).
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestNilWindowDelegate"]
    struct NilWindowDelegate;

    unsafe impl NSObjectProtocol for NilWindowDelegate {}
    unsafe impl CALayerDelegate for NilWindowDelegate {}

    impl NilWindowDelegate {
        #[unsafe(method_id(window))]
        fn window(&self) -> Option<Retained<NSObject>> { None }
    }
);

define_class!(
    /// Mock view/window delegate whose `occlusionState` clears `NSWindowOcclusionStateVisible` (`0`).
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestOccludedWindowDelegate"]
    struct OccludedWindowDelegate;

    unsafe impl NSObjectProtocol for OccludedWindowDelegate {}
    unsafe impl CALayerDelegate for OccludedWindowDelegate {}

    impl OccludedWindowDelegate {
        #[unsafe(method_id(window))]
        fn window(&self) -> Retained<NSObject> { Retained::into_super(self.retain()) }

        #[unsafe(method(occlusionState))]
        fn occlusion_state(&self) -> usize { 0 }
    }
);

define_class!(
    /// Mock view/window delegate whose `occlusionState` sets `NSWindowOcclusionStateVisible` (`1 << 1`).
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestVisibleWindowDelegate"]
    struct VisibleWindowDelegate;

    unsafe impl NSObjectProtocol for VisibleWindowDelegate {}
    unsafe impl CALayerDelegate for VisibleWindowDelegate {}

    impl VisibleWindowDelegate {
        #[unsafe(method_id(window))]
        fn window(&self) -> Retained<NSObject> { Retained::into_super(self.retain()) }

        #[unsafe(method(occlusionState))]
        fn occlusion_state(&self) -> usize { 1 << 1 }
    }
);

define_class!(
    /// Mock view/window delegate that counts `window` and `occlusionState` sends so off-main-thread
    /// tests prove AppKit selectors are never dispatched when `MainThreadMarker::new()` is `None`.
    #[unsafe(super(NSObject))]
    #[name = "RuneGpuTestOffMainOcclusionProbeDelegate"]
    struct OffMainOcclusionProbeDelegate;

    unsafe impl NSObjectProtocol for OffMainOcclusionProbeDelegate {}
    unsafe impl CALayerDelegate for OffMainOcclusionProbeDelegate {}

    impl OffMainOcclusionProbeDelegate {
        #[unsafe(method_id(window))]
        fn window(&self) -> Retained<NSObject> {
            OFF_MAIN_WINDOW_CALLS.fetch_add(1, Ordering::SeqCst);
            Retained::into_super(self.retain())
        }

        #[unsafe(method(occlusionState))]
        fn occlusion_state(&self) -> usize {
            OFF_MAIN_OCCLUSION_CALLS.fetch_add(1, Ordering::SeqCst);
            0
        }
    }
);

fn plain() -> Retained<Plain> {
    // SAFETY: `new` on an NSObject subclass with no ivars.
    unsafe { msg_send![Plain::class(), new] }
}

fn hosting() -> Retained<Hosting> {
    // SAFETY: as above.
    unsafe { msg_send![Hosting::class(), new] }
}

fn is(window: Option<Retained<NSObject>>, hosting: &Hosting) -> bool {
    window.is_some_and(|w| std::ptr::eq(Retained::as_ptr(&w).cast::<u8>(), (hosting as *const Hosting).cast()))
}

fn layer_colorspace_name(layer: &CAMetalLayer) -> Option<String> {
    layer
        .colorspace()
        .and_then(|space| CGColorSpace::name(Some(&space)))
        .map(|name| name.to_string())
}

fn attach_offscreen_layer(instance: &wgpu::Instance) -> (Retained<CAMetalLayer>, wgpu::Surface<'static>) {
    let layer = CAMetalLayer::new();
    let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(
        Retained::as_ptr(&layer).cast_mut().cast::<std::ffi::c_void>(),
    );
    // SAFETY: `layer` is returned alongside `surface` and callers drop `surface` first.
    let surface = unsafe { instance.create_surface_unsafe(target) }.expect("MetalSurface");
    (layer, surface)
}

fn offscreen_surface_with_queue() -> (
    wgpu::Instance,
    Retained<CAMetalLayer>,
    wgpu::Surface<'static>,
    wgpu::Adapter,
    wgpu::Device,
    wgpu::Queue,
) {
    let instance = super::instance();
    let (layer, surface) = attach_offscreen_layer(&instance);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");
    (instance, layer, surface, adapter, device, queue)
}

fn offscreen_surface() -> (Retained<CAMetalLayer>, wgpu::Surface<'static>, wgpu::Adapter, wgpu::Device) {
    let (_instance, layer, surface, adapter, device, _queue) = offscreen_surface_with_queue();
    (layer, surface, adapter, device)
}

fn base_config(format: wgpu::TextureFormat, color_space: wgpu::SurfaceColorSpace) -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width: 64,
        height: 32,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space,
    }
}

/// A delegate that isn't a view, such as an app's own layer delegate, is passed over on the way
/// up instead of being sent `window`, which it doesn't answer.
#[test]
fn a_delegate_without_a_window_is_skipped() {
    let (plain, hosting) = (plain(), hosting());
    let (layer, middle, root) = (CALayer::new(), CALayer::new(), CALayer::new());
    root.addSublayer(&middle);
    middle.addSublayer(&layer);
    layer.setDelegate(Some(ProtocolObject::from_ref(&*plain)));
    assert!(hosting_window(&layer).is_none(), "no ancestor has a window");
    root.setDelegate(Some(ProtocolObject::from_ref(&*hosting)));
    assert!(is(hosting_window(&layer), &hosting), "the view above the plain delegate hosts the layer");
}

/// The nearest view wins, as before: its own layer's, or the first one above.
#[test]
fn the_nearest_view_hosts_the_layer() {
    let (near, far) = (hosting(), hosting());
    let (layer, root) = (CALayer::new(), CALayer::new());
    assert!(hosting_window(&layer).is_none(), "a lone layer has no window");
    root.addSublayer(&layer);
    root.setDelegate(Some(ProtocolObject::from_ref(&*far)));
    assert!(is(hosting_window(&layer), &far));
    layer.setDelegate(Some(ProtocolObject::from_ref(&*near)));
    assert!(is(hosting_window(&layer), &near));
}

/// `MetalSurface::get_capabilities` advertises Display P3, Extended Display P3, BT.2100 PQ, and
/// BT.2100 HLG on the matching formats, in parity with `wgpu-hal`.
#[test]
fn metal_surface_capabilities_advertise_wide_color_and_hdr_spaces() {
    use wgpu::{SurfaceColorSpaces as Flags, TextureFormat as F};
    let (_layer, surface, adapter, _device) = offscreen_surface();
    let caps = surface.get_capabilities(&adapter);
    let for_fmt = |format| {
        caps.format_capabilities
            .iter()
            .find(|fc| fc.format == format)
            .expect("advertised surface format")
            .color_spaces
    };

    assert_eq!(for_fmt(F::Bgra8Unorm), Flags::SRGB | Flags::DISPLAY_P3);
    assert_eq!(for_fmt(F::Bgra8UnormSrgb), Flags::SRGB | Flags::DISPLAY_P3);

    let rgb10 = for_fmt(F::Rgb10a2Unorm);
    assert!(rgb10.contains(Flags::SRGB | Flags::DISPLAY_P3));
    assert!(!rgb10.contains(Flags::EXTENDED_SRGB_LINEAR));
    assert!(!rgb10.contains(Flags::EXTENDED_DISPLAY_P3));
    if objc2::available!(macos = 11.0) {
        assert!(rgb10.contains(Flags::BT2100_PQ | Flags::BT2100_HLG));
    }

    let f16 = for_fmt(F::Rgba16Float);
    assert!(f16.contains(
        Flags::SRGB
            | Flags::DISPLAY_P3
            | Flags::EXTENDED_SRGB_LINEAR
            | Flags::EXTENDED_SRGB
            | Flags::EXTENDED_DISPLAY_P3
    ));
    if objc2::available!(macos = 11.0) {
        assert!(f16.contains(Flags::BT2100_PQ | Flags::BT2100_HLG));
    }
    drop(surface);
}

/// `MetalSurface::configure` tags `CAMetalLayer` with Display P3, Extended sRGB (linear &
/// encoded), Extended Display P3, BT.2100 PQ, BT.2100 HLG, and explicit sRGB, toggling
/// `wantsExtendedDynamicRangeContent` accurately and restoring the pre-override colorspace on
/// return to `Auto`.
#[test]
fn metal_surface_configure_supports_display_p3_extended_and_bt2100() {
    use wgpu::{SurfaceColorSpace as CS, TextureFormat as F};
    let (layer, surface, _adapter, device) = offscreen_surface();
    // Seed an unmanaged (`None`) initial layer so returning to `Auto` verifies restoration.
    layer.setColorspace(None);

    let cases: &[(F, CS, MTLPixelFormat, &str, bool)] = &[
        (F::Bgra8Unorm, CS::DisplayP3, MTLPixelFormat::BGRA8Unorm, "kCGColorSpaceDisplayP3", false),
        (F::Bgra8UnormSrgb, CS::DisplayP3, MTLPixelFormat::BGRA8Unorm_sRGB, "kCGColorSpaceDisplayP3", false),
        (F::Rgb10a2Unorm, CS::DisplayP3, MTLPixelFormat::RGB10A2Unorm, "kCGColorSpaceDisplayP3", false),
        (F::Rgba16Float, CS::ExtendedSrgbLinear, MTLPixelFormat::RGBA16Float, "kCGColorSpaceExtendedLinearSRGB", true),
        (F::Rgba16Float, CS::ExtendedSrgb, MTLPixelFormat::RGBA16Float, "kCGColorSpaceExtendedSRGB", true),
        (F::Rgba16Float, CS::ExtendedDisplayP3, MTLPixelFormat::RGBA16Float, "kCGColorSpaceExtendedDisplayP3", true),
        (F::Rgb10a2Unorm, CS::Bt2100Pq, MTLPixelFormat::RGB10A2Unorm, "kCGColorSpaceITUR_2100_PQ", true),
        (F::Rgba16Float, CS::Bt2100Pq, MTLPixelFormat::RGBA16Float, "kCGColorSpaceITUR_2100_PQ", true),
        (F::Rgb10a2Unorm, CS::Bt2100Hlg, MTLPixelFormat::RGB10A2Unorm, "kCGColorSpaceITUR_2100_HLG", true),
        (F::Rgba16Float, CS::Bt2100Hlg, MTLPixelFormat::RGBA16Float, "kCGColorSpaceITUR_2100_HLG", true),
        (F::Bgra8Unorm, CS::Srgb, MTLPixelFormat::BGRA8Unorm, "kCGColorSpaceSRGB", false),
    ];

    for &(format, space, expected_mtl, expected_cs, expected_edr) in cases {
        if matches!(space, CS::Bt2100Pq | CS::Bt2100Hlg) && !objc2::available!(macos = 11.0) {
            continue;
        }
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        surface.configure(&device, &base_config(format, space));
        let err = pollster::block_on(scope.pop());
        assert!(err.is_none(), "{format:?} + {space:?} reported validation error: {err:?}");
        assert_eq!(layer.pixelFormat(), expected_mtl, "{format:?} + {space:?}");
        assert_eq!(layer_colorspace_name(&layer).as_deref(), Some(expected_cs), "{format:?} + {space:?}");
        assert_eq!(layer.wantsExtendedDynamicRangeContent(), expected_edr, "{format:?} + {space:?}");
    }

    // Returning to `Auto` restores the initial pre-override (`None` / unmanaged) colorspace and
    // clears EDR instead of leaving `kCGColorSpaceSRGB` or an HDR tag stuck on the layer.
    surface.configure(&device, &base_config(F::Bgra8Unorm, CS::Auto));
    assert!(layer.colorspace().is_none(), "Auto restores pre-override unmanaged layer");
    assert!(!layer.wantsExtendedDynamicRangeContent());
    drop(surface);
}

/// Incompatible `(format, color_space)` pairs emit a Validation error mentioning
/// `"surface color space"` without panicking or mutating the active layer configuration.
#[test]
fn metal_surface_configure_rejects_incompatible_format_color_space_pairs() {
    use wgpu::{SurfaceColorSpace as CS, TextureFormat as F};
    let (layer, surface, _adapter, device) = offscreen_surface();
    surface.configure(&device, &base_config(F::Bgra8Unorm, CS::DisplayP3));
    assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceDisplayP3"));

    let invalid = [
        (F::Bgra8Unorm, CS::Bt2100Pq),
        (F::Bgra8Unorm, CS::Bt2100Hlg),
        (F::Bgra8UnormSrgb, CS::Bt2100Pq),
        (F::Bgra8Unorm, CS::ExtendedSrgbLinear),
        (F::Bgra8Unorm, CS::ExtendedSrgb),
        (F::Bgra8Unorm, CS::ExtendedDisplayP3),
        (F::Rgb10a2Unorm, CS::ExtendedSrgbLinear),
        (F::Rgb10a2Unorm, CS::ExtendedDisplayP3),
    ];
    for (format, space) in invalid {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        surface.configure(&device, &base_config(format, space));
        let err = pollster::block_on(scope.pop());
        assert!(
            err.as_ref().is_some_and(|e| e.to_string().contains("surface color space")),
            "{format:?} + {space:?} expected validation error, got {err:?}"
        );
        // Active configuration must remain intact on rejected configure.
        assert_eq!(layer.pixelFormat(), MTLPixelFormat::BGRA8Unorm);
        assert_eq!(layer_colorspace_name(&layer).as_deref(), Some("kCGColorSpaceDisplayP3"));
        assert!(!layer.wantsExtendedDynamicRangeContent());
    }
    drop(surface);
}

/// `rune_gpu::metal::set_edr_metadata` attaches HDR10, raw HDR10 SEI, and HLG `CAEDRMetadata`,
/// rejects invalid metadata without mutating the layer, preserves metadata across HDR resizes,
/// and clears it on `None` or return to SDR.
#[test]
fn metal_surface_edr_metadata_hdr10_hlg_and_clear() {
    let (layer, surface, _adapter, device) = offscreen_surface();
    if !objc2::available!(macos = 11.0) {
        drop(surface);
        return;
    }
    let mut cfg = base_config(wgpu::TextureFormat::Rgb10a2Unorm, wgpu::SurfaceColorSpace::Bt2100Pq);
    surface.configure(&device, &cfg);
    assert!(layer.EDRMetadata().is_none(), "EDRMetadata is opt-in by default");

    let hdr10 = EdrMetadata::Hdr10 {
        min_nits: 0.005,
        max_nits: 1000.0,
        optical_output_scale: 100.0,
    };
    if !super::edr_metadata_available() {
        eprintln!("skipped CAEDRMetadata attachment assertions: CAEDRMetadata.isAvailable == false");
        assert!(!super::set_edr_metadata(&surface, Some(hdr10)));
        drop(surface);
        return;
    }

    assert!(super::set_edr_metadata(&surface, Some(hdr10.clone())));
    assert!(layer.EDRMetadata().is_some(), "HDR10 metadata attached");

    // Invalid metadata returns false and leaves the attached metadata intact.
    assert!(!super::set_edr_metadata(
        &surface,
        Some(EdrMetadata::Hdr10 { min_nits: 1000.0, max_nits: 500.0, optical_output_scale: 100.0 }),
    ));
    assert!(!super::set_edr_metadata(
        &surface,
        Some(EdrMetadata::Hdr10Raw {
            display_info: Some(vec![0; 12]),
            content_info: None,
            optical_output_scale: 100.0,
        }),
    ));
    assert!(layer.EDRMetadata().is_some(), "failed set_edr_metadata must not clear existing metadata");

    // Resizing an HDR surface preserves its opt-in `EDRMetadata`.
    cfg.width = 128;
    cfg.height = 64;
    surface.configure(&device, &cfg);
    assert!(layer.EDRMetadata().is_some(), "HDR resize preserves EDRMetadata");

    // Raw HDR10 SEI payloads (24-byte ST 2086 + 4-byte CTA-861.3).
    assert!(super::set_edr_metadata(
        &surface,
        Some(EdrMetadata::Hdr10Raw {
            display_info: Some(vec![0; 24]),
            content_info: Some(vec![0; 4]),
            optical_output_scale: 100.0,
        }),
    ));
    assert!(layer.EDRMetadata().is_some());

    // HLG and HLG with 8-byte ambient viewing environment (macOS 14.0+).
    assert!(super::set_edr_metadata(&surface, Some(EdrMetadata::Hlg)));
    assert!(layer.EDRMetadata().is_some());
    if objc2::available!(macos = 14.0) {
        assert!(super::set_edr_metadata(
            &surface,
            Some(EdrMetadata::HlgWithAmbientViewingEnvironment(vec![0; 8])),
        ));
        assert!(layer.EDRMetadata().is_some());
    }

    // Explicit `None` clears metadata.
    assert!(super::set_edr_metadata(&surface, None));
    assert!(layer.EDRMetadata().is_none());

    // Switching back to SDR clears any attached HDR metadata along with EDR.
    assert!(super::set_edr_metadata(&surface, Some(hdr10)));
    assert!(layer.EDRMetadata().is_some());
    surface.configure(&device, &base_config(wgpu::TextureFormat::Bgra8Unorm, wgpu::SurfaceColorSpace::Auto));
    assert!(layer.EDRMetadata().is_none(), "returning to SDR clears stale EDRMetadata");
    assert!(!layer.wantsExtendedDynamicRangeContent());
    drop(surface);
}

/// Querying `display_hdr_info` on a detached layer or from a background thread returns empty
/// `DisplayHdrInfo::default()` cleanly without panicking.
#[test]
fn metal_surface_display_hdr_info_detached_and_off_main_thread_is_empty() {
    let (_layer, surface, adapter, _device) = offscreen_surface();
    assert_eq!(surface.display_hdr_info(&adapter), wgpu::DisplayHdrInfo::default());

    let bg = std::thread::spawn(move || {
        assert!(MainThreadMarker::new().is_none(), "spawned thread is not main");
        let info = surface.display_hdr_info(&adapter);
        drop(surface);
        info
    })
    .join()
    .expect("background thread must not panic");
    assert_eq!(bg, wgpu::DisplayHdrInfo::default());
}

/// `read_ns_screen_hdr_info` reads Apple `NSScreen` EDR selectors via Objective-C `msg_send!`,
/// maps `reference == 0.0` to `None`, derives `high_dynamic_range` from `current > 1.0`, and
/// returns `None` for objects without EDR selectors.
#[test]
fn metal_surface_read_ns_screen_hdr_info_maps_edr_selectors() {
    // SAFETY: `new` on `NSObject` subclasses with no ivars.
    let idle: Retained<IdleXdrScreen> = unsafe { msg_send![IdleXdrScreen::class(), new] };
    let idle_info = read_ns_screen_hdr_info(&idle).expect("idle XDR screen info");
    let idle_hr = idle_info.headroom.expect("headroom");
    assert_eq!(idle_hr.current, Some(1.0));
    assert_eq!(idle_hr.potential, Some(16.0));
    assert_eq!(idle_hr.reference, None, "0.0 reference preset must map to None");
    assert_eq!(idle_info.coarse.expect("coarse").high_dynamic_range, Some(false));

    // SAFETY: `new` on `NSObject` subclass with no ivars.
    let active: Retained<ActiveRefScreen> = unsafe { msg_send![ActiveRefScreen::class(), new] };
    let active_info = read_ns_screen_hdr_info(&active).expect("active ref screen info");
    let active_hr = active_info.headroom.expect("headroom");
    assert_eq!(active_hr.current, Some(4.5));
    assert_eq!(active_hr.potential, Some(16.0));
    assert_eq!(active_hr.reference, Some(2.0));
    assert_eq!(active_info.coarse.expect("coarse").high_dynamic_range, Some(true));

    // Plain object without EDR selectors safely yields `None`.
    let plain_obj = plain();
    assert!(read_ns_screen_hdr_info(&plain_obj).is_none());
}

/// End-to-end `Surface::display_hdr_info` on a hosted `CAMetalLayer`: returns `Some(headroom)` on
/// the main thread (e.g. `--test-threads=1`) and safely returns `DisplayHdrInfo::default()` when
/// called from a libtest worker thread.
#[test]
fn metal_surface_display_hdr_info_hosted_layer_respects_main_thread_gate() {
    let (layer, surface, adapter, _device) = offscreen_surface();
    // SAFETY: `new` on `NSObject` subclass with no ivars.
    let host: Retained<XdrWindowDelegate> = unsafe { msg_send![XdrWindowDelegate::class(), new] };
    let root = CALayer::new();
    root.setDelegate(Some(ProtocolObject::from_ref(&*host)));
    root.addSublayer(&layer);

    let info = surface.display_hdr_info(&adapter);
    if MainThreadMarker::new().is_some() {
        let hr = info.headroom.expect("main-thread hosted layer returns headroom");
        assert_eq!(hr.current, Some(1.0));
        assert_eq!(hr.potential, Some(16.0));
        assert_eq!(hr.reference, None);
        assert_eq!(info.coarse.expect("coarse").high_dynamic_range, Some(false));

        // If AppKit is loaded in this test binary and a physical display is attached, also verify
        // real `NSScreen.mainScreen` produces `current >= 1.0`.
        if let Some(ns_screen_cls) = AnyClass::get(c"NSScreen") {
            // SAFETY: main-thread gated above; `+[NSScreen mainScreen]` returns nullable `NSScreen*`.
            let main_screen: Option<Retained<NSObject>> = unsafe { msg_send![ns_screen_cls, mainScreen] };
            if let Some(screen) = main_screen {
                let real = read_ns_screen_hdr_info(&screen).expect("NSScreen.mainScreen HDR info");
                let real_current = real.headroom.and_then(|h| h.current).expect("current EDR headroom");
                assert!(real_current >= 1.0, "expected NSScreen headroom >= 1.0, got {real_current}");
            }
        }
    } else {
        assert_eq!(info, wgpu::DisplayHdrInfo::default(), "off-main-thread query returns empty info");
    }

    drop(surface);
}

/// Deterministic unit checks for `NSWindowOcclusionState` bitmask decoding, `read_ns_window_occluded`
/// selector dispatch, and `nil`-returning view delegates in `hosting_window`.
#[test]
fn metal_surface_occluded_bitmask_and_selector_unit_mapping() {
    const VISIBLE: usize = 1 << 1;
    assert!(is_occlusion_state_occluded(0), "0 has Visible bit clear -> occluded");
    assert!(is_occlusion_state_occluded(1), "bit 0 alone has Visible bit clear -> occluded");
    assert!(
        is_occlusion_state_occluded(usize::MAX & !VISIBLE),
        "all other bits without Visible -> occluded"
    );
    assert!(!is_occlusion_state_occluded(VISIBLE), "NSWindowOcclusionStateVisible -> visible");
    assert!(!is_occlusion_state_occluded(VISIBLE | 1), "Visible plus lower bit -> visible");
    assert!(!is_occlusion_state_occluded(VISIBLE | (1 << 4)), "Visible plus upper bit -> visible");
    assert!(!is_occlusion_state_occluded(usize::MAX), "all bits including Visible -> visible");

    // SAFETY: `new` on `NSObject` subclasses with no ivars.
    let occluded_win: Retained<OccludedWindowDelegate> =
        unsafe { msg_send![OccludedWindowDelegate::class(), new] };
    // SAFETY: `new` on `NSObject` subclass with no ivars.
    let visible_win: Retained<VisibleWindowDelegate> =
        unsafe { msg_send![VisibleWindowDelegate::class(), new] };
    let bare_win = hosting();
    let plain_obj = plain();

    assert!(read_ns_window_occluded(&occluded_win), "occlusionState == 0 reads occluded");
    assert!(!read_ns_window_occluded(&visible_win), "occlusionState == Visible reads visible");
    assert!(
        !read_ns_window_occluded(&bare_win),
        "window lacking occlusionState selector reads non-occluded"
    );
    assert!(
        !read_ns_window_occluded(&plain_obj),
        "plain object lacking occlusionState selector reads non-occluded"
    );

    // A backing view delegate whose `window` returns `nil` stops the walk with `None`.
    // SAFETY: `new` on `NSObject` subclass with no ivars.
    let nil_view: Retained<NilWindowDelegate> =
        unsafe { msg_send![NilWindowDelegate::class(), new] };
    let (layer, root) = (CALayer::new(), CALayer::new());
    root.addSublayer(&layer);
    root.setDelegate(Some(ProtocolObject::from_ref(&*bare_win)));
    layer.setDelegate(Some(ProtocolObject::from_ref(&*nil_view)));
    assert!(
        hosting_window(&layer).is_none(),
        "detached view delegate returning nil window yields None"
    );
    layer.setDelegate(None);
    root.setDelegate(None);
}

/// Calling `occluded` or `Surface::get_current_texture` off the main thread never sends
/// `-[NSView window]` or `-[NSWindow occlusionState]` and safely falls back to non-occluded
/// (`false` / does not return `CurrentSurfaceTexture::Occluded`).
#[test]
fn metal_surface_occluded_off_main_thread_skips_appkit_and_returns_false() {
    let window_before = OFF_MAIN_WINDOW_CALLS.load(Ordering::SeqCst);
    let state_before = OFF_MAIN_OCCLUSION_CALLS.load(Ordering::SeqCst);

    std::thread::spawn(|| {
        assert!(MainThreadMarker::new().is_none(), "spawned thread must not be main");
        // SAFETY: `new` on `NSObject` subclass with no ivars.
        let probe: Retained<OffMainOcclusionProbeDelegate> =
            unsafe { msg_send![OffMainOcclusionProbeDelegate::class(), new] };
        let (root, layer) = (CALayer::new(), CALayer::new());
        root.setDelegate(Some(ProtocolObject::from_ref(&*probe)));
        root.addSublayer(&layer);

        assert!(!occluded(&layer), "off-main-thread occluded() must return false");

        root.setDelegate(None);
    })
    .join()
    .expect("direct off-main-thread occluded() check must not panic");

    assert_eq!(
        OFF_MAIN_WINDOW_CALLS.load(Ordering::SeqCst),
        window_before,
        "occluded() must not send `window` off the main thread"
    );
    assert_eq!(
        OFF_MAIN_OCCLUSION_CALLS.load(Ordering::SeqCst),
        state_before,
        "occluded() must not send `occlusionState` off the main thread"
    );

    // End-to-end `Surface::get_current_texture()` on a background thread with a hosted layer.
    let (layer, surface, _adapter, device) = offscreen_surface();
    surface.configure(
        &device,
        &base_config(wgpu::TextureFormat::Bgra8Unorm, wgpu::SurfaceColorSpace::Auto),
    );
    // SAFETY: `new` on `NSObject` subclass with no ivars.
    let probe: Retained<OffMainOcclusionProbeDelegate> =
        unsafe { msg_send![OffMainOcclusionProbeDelegate::class(), new] };
    let root = CALayer::new();
    root.setDelegate(Some(ProtocolObject::from_ref(&*probe)));
    root.addSublayer(&layer);

    let was_occluded = std::thread::spawn(move || {
        assert!(MainThreadMarker::new().is_none(), "spawned thread must not be main");
        let acquired = surface.get_current_texture();
        let is_occluded = matches!(acquired, wgpu::CurrentSurfaceTexture::Occluded);
        drop(acquired);
        drop(surface);
        is_occluded
    })
    .join()
    .expect("background get_current_texture() must not panic");

    root.setDelegate(None);
    assert!(
        !was_occluded,
        "off-main-thread get_current_texture() must not report Occluded"
    );
    assert_eq!(
        OFF_MAIN_WINDOW_CALLS.load(Ordering::SeqCst),
        window_before,
        "get_current_texture() must not send `window` off the main thread"
    );
    assert_eq!(
        OFF_MAIN_OCCLUSION_CALLS.load(Ordering::SeqCst),
        state_before,
        "get_current_texture() must not send `occlusionState` off the main thread"
    );
}

/// End-to-end `occluded` and `Surface::get_current_texture` on a hosted `CAMetalLayer`: respects
/// `occlusionState` on the main thread (e.g. `--test-threads=1`) and safely returns non-occluded
/// when executed on a libtest worker thread.
#[test]
fn metal_surface_occluded_hosted_layer_respects_main_thread_gate() {
    let detached = CALayer::new();
    assert!(!occluded(&detached), "detached layer is never occluded");

    let (layer, surface, _adapter, device) = offscreen_surface();
    surface.configure(
        &device,
        &base_config(wgpu::TextureFormat::Bgra8Unorm, wgpu::SurfaceColorSpace::Auto),
    );
    // SAFETY: `new` on `NSObject` subclasses with no ivars.
    let occluded_host: Retained<OccludedWindowDelegate> =
        unsafe { msg_send![OccludedWindowDelegate::class(), new] };
    // SAFETY: `new` on `NSObject` subclass with no ivars.
    let visible_host: Retained<VisibleWindowDelegate> =
        unsafe { msg_send![VisibleWindowDelegate::class(), new] };
    // SAFETY: `new` on `NSObject` subclass with no ivars.
    let nil_host: Retained<NilWindowDelegate> =
        unsafe { msg_send![NilWindowDelegate::class(), new] };
    let bare_host = hosting();

    let root = CALayer::new();
    root.addSublayer(&layer);

    root.setDelegate(Some(ProtocolObject::from_ref(&*occluded_host)));
    if MainThreadMarker::new().is_some() {
        assert!(occluded(&layer), "main-thread occluded host returns true");
        assert!(
            matches!(surface.get_current_texture(), wgpu::CurrentSurfaceTexture::Occluded),
            "main-thread get_current_texture() returns Occluded for occluded window"
        );
    } else {
        assert!(!occluded(&layer), "off-main-thread occluded() returns false");
    }

    root.setDelegate(Some(ProtocolObject::from_ref(&*visible_host)));
    assert!(!occluded(&layer), "visible window returns false");
    if MainThreadMarker::new().is_some() {
        let acquired = surface.get_current_texture();
        assert!(
            !matches!(acquired, wgpu::CurrentSurfaceTexture::Occluded),
            "main-thread get_current_texture() acquires drawable for visible window"
        );
        drop(acquired);
    }

    root.setDelegate(Some(ProtocolObject::from_ref(&*nil_host)));
    assert!(!occluded(&layer), "nil window delegate returns false");

    root.setDelegate(Some(ProtocolObject::from_ref(&*bare_host)));
    assert!(!occluded(&layer), "window without occlusionState returns false");

    root.setDelegate(None);
    drop(surface);
}

struct SignalOnDrop(super::Obj<dyn objc2_metal::MTLSharedEvent>);

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        use objc2_metal::MTLSharedEvent;
        self.0.setSignaledValue(1);
    }
}

fn present_frame(
    surface: &wgpu::Surface<'_>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    wait_gate: Option<&SignalOnDrop>,
) {
    let frame = match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
        other => panic!("expected drawable acquisition to succeed, got {other:?}"),
    };
    let view = frame.texture.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    if let Some(gate) = wait_gate {
        let ev = ProtocolObject::<dyn objc2_metal::MTLEvent>::from_ref(&*gate.0);
        assert!(super::wait_for_event(&mut enc, ev, 1));
    }
    {
        let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    queue.submit([enc.finish()]);
    queue.present(frame);
}

/// `MetalSurface::configure` enables `allowsNextDrawableTimeout` on macOS so `nextDrawable()`
/// never deadlocks indefinitely, and configures 3 drawables for triple buffering (`latency = 2`)
/// and 2 drawables for double buffering (`latency = 1`).
#[test]
fn metal_surface_configure_enables_next_drawable_timeout_and_drawable_count() {
    let (layer, surface, _adapter, device) = offscreen_surface();
    let mut cfg = base_config(wgpu::TextureFormat::Bgra8Unorm, wgpu::SurfaceColorSpace::Auto);
    cfg.desired_maximum_frame_latency = 2;
    surface.configure(&device, &cfg);
    assert_eq!(layer.maximumDrawableCount(), 3);
    assert!(layer.allowsNextDrawableTimeout(), "macOS MetalSurface must allow nextDrawable timeout");

    cfg.desired_maximum_frame_latency = 1;
    surface.configure(&device, &cfg);
    assert_eq!(layer.maximumDrawableCount(), 2);
    assert!(layer.allowsNextDrawableTimeout(), "double-buffered MetalSurface must allow nextDrawable timeout");
    drop(surface);
}

/// Non-transactional `get_current_texture()` returns `Timeout` immediately without blocking
/// when the surface's in-flight frame budget is full, wakes off-thread once the in-flight GPU
/// frame completes and retires, and recovers cleanly on the next acquire.
#[test]
fn metal_surface_nonblocking_pace_returns_timeout_wakes_and_recovers() {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    use objc2_metal::{MTLDevice, MTLSharedEvent};

    let (_instance, _layer, surface, _adapter, device, queue) = offscreen_surface_with_queue();
    let mut cfg = base_config(wgpu::TextureFormat::Bgra8Unorm, wgpu::SurfaceColorSpace::Auto);
    cfg.desired_maximum_frame_latency = 1;
    surface.configure(&device, &cfg);

    let (wake_tx, wake_rx) = mpsc::channel();
    assert!(super::set_frame_slot_wake(
        &surface,
        Some(Arc::new(move || {
            if wake_tx.send(()).is_err() {}
        })),
    ));

    let gate = SignalOnDrop(
        super::raw_device(&device)
            .expect("Metal device")
            .newSharedEvent()
            .expect("MTLSharedEvent"),
    );
    present_frame(&surface, &device, &queue, Some(&gate));

    // Second non-transactional acquire must return `Timeout` promptly without blocking 1000 ms.
    let (done_tx, done_rx) = mpsc::channel();
    let timed_out = std::thread::scope(|s| {
        let handle = s.spawn(|| {
            let status = surface.get_current_texture();
            let is_timeout = matches!(status, wgpu::CurrentSurfaceTexture::Timeout);
            drop(status);
            if done_tx.send(is_timeout).is_err() {}
        });
        let is_timeout = done_rx
            .recv_timeout(Duration::from_millis(250))
            .expect("non-blocking pace must return Timeout well before 1000 ms");
        handle.join().expect("acquire thread");
        is_timeout
    });
    assert!(timed_out, "contended non-transactional acquire must return Timeout");
    assert_eq!(
        super::take_frame_timeout_reason(&surface),
        Some(super::MetalTimeoutReason::SlotBusy),
        "contended non-transactional pace must attribute Timeout to SlotBusy"
    );
    assert_eq!(super::take_frame_timeout_reason(&surface), None, "timeout reason clears on read");
    assert!(wake_rx.try_recv().is_err(), "wake must not fire while frame is still parked on GPU");

    // Releasing the parked GPU frame retires it off-thread and fires the wake callback.
    gate.0.setSignaledValue(1);
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("completion wake must fire once in-flight frame retires");

    // Recovery succeeds immediately without requiring an explicit device poll.
    present_frame(&surface, &device, &queue, None);
    assert_eq!(super::take_frame_timeout_reason(&surface), None);
    // Clearing the wake cancels any armed waiter cleanly on reconfigure/detach.
    assert!(super::set_frame_slot_wake(&surface, None));
    device.poll(wgpu::PollType::wait_indefinitely()).expect("poll to idle");
    drop(surface);
}

/// Triple-buffered (`desired_maximum_frame_latency = 2`, 3 drawables) surfaces admit 2 in-flight
/// frames before returning non-blocking `Timeout` on the 3rd, and contention on one surface
/// does not block another surface sharing the same Metal device.
#[test]
fn metal_surface_triple_buffer_admits_two_in_flight_and_isolates_surfaces() {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    use objc2_metal::{MTLDevice, MTLSharedEvent};

    let (instance, _layer_a, surface_a, _adapter, device, queue) = offscreen_surface_with_queue();
    let (_layer_b, surface_b) = attach_offscreen_layer(&instance);
    let mut cfg = base_config(wgpu::TextureFormat::Bgra8Unorm, wgpu::SurfaceColorSpace::Auto);
    cfg.desired_maximum_frame_latency = 2;
    surface_a.configure(&device, &cfg);
    cfg.desired_maximum_frame_latency = 1;
    surface_b.configure(&device, &cfg);

    let (wake_tx, wake_rx) = mpsc::channel();
    assert!(super::set_frame_slot_wake(
        &surface_a,
        Some(Arc::new(move || {
            if wake_tx.send(()).is_err() {}
        })),
    ));

    let gate = SignalOnDrop(
        super::raw_device(&device)
            .expect("Metal device")
            .newSharedEvent()
            .expect("MTLSharedEvent"),
    );
    // Frame 1 is parked on `gate`; Frame 2 is admitted under triple buffering and queued behind it.
    present_frame(&surface_a, &device, &queue, Some(&gate));
    present_frame(&surface_a, &device, &queue, None);

    // Frame 3 hits the 2-in-flight cap and returns `Timeout` immediately.
    let status = surface_a.get_current_texture();
    assert!(matches!(status, wgpu::CurrentSurfaceTexture::Timeout), "3rd in-flight acquire must time out");
    drop(status);

    // A sibling surface on the same device with 0 in-flight frames still acquires immediately.
    let sibling = surface_b.get_current_texture();
    assert!(
        matches!(sibling, wgpu::CurrentSurfaceTexture::Success(_) | wgpu::CurrentSurfaceTexture::Suboptimal(_)),
        "sibling surface must not be stalled by surface_a contention: {sibling:?}"
    );
    drop(sibling);

    gate.0.setSignaledValue(1);
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("completion wake must fire for surface_a");
    present_frame(&surface_a, &device, &queue, None);
    device.poll(wgpu::PollType::wait_indefinitely()).expect("poll to idle");
    drop(surface_b);
    drop(surface_a);
}

/// Transactional (`presentsWithTransaction = YES`) frames preserve synchronous pacing and wait
/// for an in-flight frame to retire instead of returning `Timeout`.
#[test]
fn metal_surface_transactional_acquire_waits_for_in_flight_frame() {
    use std::time::Duration;
    use objc2_metal::{MTLDevice, MTLSharedEvent};

    let (_instance, layer, surface, _adapter, device, queue) = offscreen_surface_with_queue();
    let mut cfg = base_config(wgpu::TextureFormat::Bgra8Unorm, wgpu::SurfaceColorSpace::Auto);
    cfg.desired_maximum_frame_latency = 1;
    surface.configure(&device, &cfg);

    let gate = SignalOnDrop(
        super::raw_device(&device)
            .expect("Metal device")
            .newSharedEvent()
            .expect("MTLSharedEvent"),
    );
    present_frame(&surface, &device, &queue, Some(&gate));

    // Switch to synchronous Core Animation transaction presentation (live resize / native
    // materials / first frame / DotCycle handoff).
    layer.setPresentsWithTransaction(true);
    let gate_clone = gate.0.clone();
    let signaler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        gate_clone.setSignaledValue(1);
    });

    present_frame(&surface, &device, &queue, None);
    signaler.join().expect("signaler thread");

    layer.setPresentsWithTransaction(false);
    device.poll(wgpu::PollType::wait_indefinitely()).expect("poll to idle");
    drop(surface);
}
