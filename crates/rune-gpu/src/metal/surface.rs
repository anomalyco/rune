//! The CAMetalLayer a surface presents into, and its drawables. The layer comes from
//! raw-window-metal as wgpu-hal's does: a sublayer of the view's layer that follows the view's
//! bounds and the screen's scale as they change.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::sync::{Arc, LazyLock};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CFRetained, CFString, CGSize};
use objc2_core_graphics::CGColorSpace;
use objc2_foundation::NSData;
use objc2_quartz_core::{CALayer, CAMetalDrawable, CAMetalLayer};
use parking_lot::Mutex;
use raw_window_metal::Layer;
use wgpu::custom::*;

use crate::surface_hdr::{
    CgColorSpaceKey, ColorSpaceAction, ColorSpaceSupport, EdrMetadata, SURFACE_FORMATS,
    format_color_spaces, validate_color_space,
};

use super::format::try_pixel_format;
use super::resource::{MetalTexture, TextureRaw};
use super::{MetalDevice, Obj, Shared, send_sync};

struct ConfiguredSurface {
    shared: Arc<Shared>,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    /// When `configure` explicitly tags the layer (`Srgb`, `DisplayP3`, `Extended*`, `Bt2100*`),
    /// keeps the layer's pre-override `colorspace` (`Some(cs)` or `None` for unmanaged) so a later
    /// `SurfaceColorSpace::Auto` reconfigure restores it instead of leaving an HDR tag behind.
    overridden_auto_colorspace: Option<Option<Retained<CGColorSpace>>>,
}

impl std::fmt::Debug for ConfiguredSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfiguredSurface")
            .field("format", &self.format)
            .field("has_overridden_colorspace", &self.overridden_auto_colorspace.is_some())
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct MetalSurface {
    layer: Retained<CAMetalLayer>,
    configured: Mutex<Option<ConfiguredSurface>>,
}

#[derive(Debug)]
pub(crate) struct MetalOutput {
    pub(super) drawable: Option<Obj<dyn CAMetalDrawable>>,
    /// The layer's `presentsWithTransaction` when the drawable was acquired.
    pub(super) transaction: bool,
    shared: Option<Arc<Shared>>,
}

send_sync!(MetalSurface, MetalOutput);

/// CoreGraphics `kCGColorSpace*` globals resolved dynamically to avoid hard-linking newer symbols
/// on older macOS/iOS deployment targets.
struct DynamicColorSpaces {
    extended_display_p3: Option<&'static CFString>,
    itur_2100_pq: Option<&'static CFString>,
    itur_2100_hlg: Option<&'static CFString>,
}

// SAFETY: CoreGraphics `kCGColorSpace*` globals are immutable process-lifetime `CFString` constants.
unsafe impl Send for DynamicColorSpaces {}
// SAFETY: CoreGraphics `kCGColorSpace*` globals are immutable process-lifetime `CFString` constants.
unsafe impl Sync for DynamicColorSpaces {}

fn lookup_cg_color_space_symbol(handle: *mut c_void, name: &'static CStr) -> Option<&'static CFString> {
    // SAFETY: `handle` is `libc::RTLD_DEFAULT` or a retained CoreGraphics `dlopen` handle, and
    // `name` is a static NUL-terminated CoreGraphics color space constant name.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `sym` points to a static `const CFStringRef` (`*const CFString`) global inside
    // CoreGraphics; reading the pointer is sound and non-mutating.
    let cf_ptr = unsafe { *sym.cast::<*const CFString>() };
    // SAFETY: a non-null `kCGColorSpace*` constant stays alive for the entire process lifetime
    // because CoreGraphics is linked and any `dlopen` handle is kept open until process exit.
    unsafe { cf_ptr.as_ref() }
}

static DYNAMIC_COLOR_SPACES: LazyLock<DynamicColorSpaces> = LazyLock::new(|| {
    let mut extended_display_p3 =
        lookup_cg_color_space_symbol(libc::RTLD_DEFAULT, c"kCGColorSpaceExtendedDisplayP3");
    let mut itur_2100_pq =
        lookup_cg_color_space_symbol(libc::RTLD_DEFAULT, c"kCGColorSpaceITUR_2100_PQ");
    let mut itur_2100_hlg =
        lookup_cg_color_space_symbol(libc::RTLD_DEFAULT, c"kCGColorSpaceITUR_2100_HLG");

    if extended_display_p3.is_none() || itur_2100_pq.is_none() || itur_2100_hlg.is_none() {
        // SAFETY: static NUL-terminated Apple system framework path; `RTLD_LAZY | RTLD_LOCAL`
        // keeps the framework loaded for the process lifetime if not already in the default scope.
        let handle = unsafe {
            libc::dlopen(
                c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            )
        };
        if !handle.is_null() {
            if extended_display_p3.is_none() {
                extended_display_p3 =
                    lookup_cg_color_space_symbol(handle, c"kCGColorSpaceExtendedDisplayP3");
            }
            if itur_2100_pq.is_none() {
                itur_2100_pq = lookup_cg_color_space_symbol(handle, c"kCGColorSpaceITUR_2100_PQ");
            }
            if itur_2100_hlg.is_none() {
                itur_2100_hlg = lookup_cg_color_space_symbol(handle, c"kCGColorSpaceITUR_2100_HLG");
            }
        }
    }

    DynamicColorSpaces {
        extended_display_p3,
        itur_2100_pq,
        itur_2100_hlg,
    }
});

fn color_space_support() -> ColorSpaceSupport {
    let dyn_cs = &*DYNAMIC_COLOR_SPACES;
    let bt2100_os = objc2::available!(macos = 11.0, ios = 14.0, tvos = 14.0, visionos = 1.0);
    ColorSpaceSupport {
        bt2100: bt2100_os && dyn_cs.itur_2100_pq.is_some() && dyn_cs.itur_2100_hlg.is_some(),
        extended_display_p3: dyn_cs.extended_display_p3.is_some(),
    }
}

fn resolve_cg_color_space(key: CgColorSpaceKey) -> Option<CFRetained<CGColorSpace>> {
    let name: &'static CFString = match key {
        CgColorSpaceKey::Srgb => {
            // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceSRGB }
        }
        CgColorSpaceKey::DisplayP3 => {
            // SAFETY: `kCGColorSpaceDisplayP3` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceDisplayP3 }
        }
        CgColorSpaceKey::ExtendedSrgbLinear => {
            // SAFETY: `kCGColorSpaceExtendedLinearSRGB` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceExtendedLinearSRGB }
        }
        CgColorSpaceKey::ExtendedSrgb => {
            // SAFETY: `kCGColorSpaceExtendedSRGB` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceExtendedSRGB }
        }
        CgColorSpaceKey::ExtendedDisplayP3 => DYNAMIC_COLOR_SPACES.extended_display_p3?,
        CgColorSpaceKey::Bt2100Pq => DYNAMIC_COLOR_SPACES.itur_2100_pq?,
        CgColorSpaceKey::Bt2100Hlg => DYNAMIC_COLOR_SPACES.itur_2100_hlg?,
    };
    CGColorSpace::with_name(Some(name))
}

enum ResolvedColorSpace {
    Preserve(Option<Retained<CGColorSpace>>),
    Tagged(CFRetained<CGColorSpace>),
}

fn responds_raw(obj: &AnyObject, selector: Sel) -> bool {
    // SAFETY: `respondsToSelector:` is part of `NSObject` implemented by every Core Animation,
    // AppKit, and UIKit object passed here.
    unsafe { msg_send![obj, respondsToSelector: selector] }
}

fn set_wants_edr(layer: &CAMetalLayer, wants_edr: bool) {
    if objc2::available!(macos = 10.11, ios = 16.0, tvos = 16.0, visionos = 1.0)
        && responds_raw(layer, sel!(wantsExtendedDynamicRangeContent))
        && responds_raw(layer, sel!(setWantsExtendedDynamicRangeContent:))
        && layer.wantsExtendedDynamicRangeContent() != wants_edr
    {
        layer.setWantsExtendedDynamicRangeContent(wants_edr);
    }
}

fn clear_edr_metadata_if_present(layer: &CAMetalLayer) {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return;
    }
    if responds_raw(layer, sel!(EDRMetadata)) && responds_raw(layer, sel!(setEDRMetadata:)) {
        autoreleasepool(|_| {
            // SAFETY: `layer` is a live `CAMetalLayer` verified to respond to `EDRMetadata`.
            let existing: Option<Retained<AnyObject>> = unsafe { msg_send![layer, EDRMetadata] };
            if existing.is_some() {
                let nil: Option<&AnyObject> = None;
                // SAFETY: `layer` is a live `CAMetalLayer` verified to respond to
                // `setEDRMetadata:`; passing `nil` clears system HDR tone-mapping metadata.
                unsafe {
                    let _: () = msg_send![layer, setEDRMetadata: nil];
                }
            }
        });
    }
}

/// Whether Core Animation reports `CAEDRMetadata.isAvailable == true` on this OS and device.
pub(super) fn edr_metadata_available() -> bool {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return false;
    }
    let Some(cls) = AnyClass::get(c"CAEDRMetadata") else {
        return false;
    };
    // SAFETY: `respondsToSelector:` is an `NSObject` class method; safe on any live `AnyClass`.
    let responds: bool = unsafe { msg_send![cls, respondsToSelector: sel!(isAvailable)] };
    if !responds {
        return false;
    }
    // SAFETY: `CAEDRMetadata.isAvailable` is a macOS 10.15+ / iOS 16.0+ class property returning
    // `BOOL`, verified via `available!` and `respondsToSelector:`.
    unsafe { msg_send![cls, isAvailable] }
}

fn build_ca_edr_metadata(metadata: &EdrMetadata) -> Option<Retained<AnyObject>> {
    if !metadata.is_valid() || !edr_metadata_available() {
        return None;
    }
    let cls = AnyClass::get(c"CAEDRMetadata")?;
    match metadata {
        EdrMetadata::Hdr10 { min_nits, max_nits, optical_output_scale } => {
            let selector = sel!(HDR10MetadataWithMinLuminance:maxLuminance:opticalOutputScale:);
            // SAFETY: `respondsToSelector:` is safe on the live `CAEDRMetadata` metaclass.
            let ok: bool = unsafe { msg_send![cls, respondsToSelector: selector] };
            if !ok {
                return None;
            }
            // SAFETY: `CAEDRMetadata` availability and selector verified above; luminance and
            // scale values passed `EdrMetadata::validate()`.
            unsafe {
                msg_send![
                    cls,
                    HDR10MetadataWithMinLuminance: *min_nits,
                    maxLuminance: *max_nits,
                    opticalOutputScale: *optical_output_scale
                ]
            }
        }
        EdrMetadata::Hdr10Raw { display_info, content_info, optical_output_scale } => {
            let selector = sel!(HDR10MetadataWithDisplayInfo:contentInfo:opticalOutputScale:);
            // SAFETY: `respondsToSelector:` is safe on the live `CAEDRMetadata` metaclass.
            let ok: bool = unsafe { msg_send![cls, respondsToSelector: selector] };
            if !ok {
                return None;
            }
            let display_data = display_info.as_deref().map(NSData::with_bytes);
            let content_data = content_info.as_deref().map(NSData::with_bytes);
            let display_ref: Option<&NSData> = display_data.as_deref();
            let content_ref: Option<&NSData> = content_data.as_deref();
            // SAFETY: `CAEDRMetadata` availability and selector verified above; optional SEI
            // payloads have validated SMPTE ST 2086 (24 B) / CTA-861.3 (4 B) lengths and finite
            // positive `optical_output_scale`.
            unsafe {
                msg_send![
                    cls,
                    HDR10MetadataWithDisplayInfo: display_ref,
                    contentInfo: content_ref,
                    opticalOutputScale: *optical_output_scale
                ]
            }
        }
        EdrMetadata::Hlg => {
            // SAFETY: `respondsToSelector:` is safe on the live `CAEDRMetadata` metaclass.
            let ok: bool = unsafe { msg_send![cls, respondsToSelector: sel!(HLGMetadata)] };
            if !ok {
                return None;
            }
            // SAFETY: `CAEDRMetadata` availability and selector verified above.
            unsafe { msg_send![cls, HLGMetadata] }
        }
        EdrMetadata::HlgWithAmbientViewingEnvironment(bytes) => {
            if !objc2::available!(macos = 14.0, ios = 17.0, tvos = 17.0, visionos = 1.0) {
                return None;
            }
            let selector = sel!(HLGMetadataWithAmbientViewingEnvironment:);
            // SAFETY: `respondsToSelector:` is safe on the live `CAEDRMetadata` metaclass.
            let ok: bool = unsafe { msg_send![cls, respondsToSelector: selector] };
            if !ok {
                return None;
            }
            let data = NSData::with_bytes(bytes);
            let data_ref: &NSData = &data;
            // SAFETY: macOS 14.0+ / iOS 17.0+ and selector verified above; `bytes` passed the
            // 8-byte ISO/IEC 23008-2 payload length check in `EdrMetadata::validate()`.
            unsafe { msg_send![cls, HLGMetadataWithAmbientViewingEnvironment: data_ref] }
        }
    }
}

fn apply_edr_metadata_to_layer(layer: &AnyObject, metadata: Option<&EdrMetadata>) -> bool {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return false;
    }
    if !responds_raw(layer, sel!(setEDRMetadata:)) {
        return false;
    }
    autoreleasepool(|_| match metadata {
        None => {
            let nil: Option<&AnyObject> = None;
            // SAFETY: `layer` is a live `CAMetalLayer` verified to respond to `setEDRMetadata:`.
            unsafe {
                let _: () = msg_send![layer, setEDRMetadata: nil];
            }
            true
        }
        Some(meta) => {
            let Some(ca_meta) = build_ca_edr_metadata(meta) else {
                return false;
            };
            let meta_ref: Option<&AnyObject> = Some(&*ca_meta);
            // SAFETY: `layer` is a live `CAMetalLayer` verified to respond to `setEDRMetadata:`,
            // and `ca_meta` is a retained `CAEDRMetadata` object valid across the call.
            unsafe {
                let _: () = msg_send![layer, setEDRMetadata: meta_ref];
            }
            true
        }
    })
}

/// Attaches or clears `CAMetalLayer.EDRMetadata` on `surface` (works on both Rune's native Metal
/// backend and wgpu's Metal backend).
pub(super) fn set_edr_metadata(surface: &wgpu::Surface<'_>, metadata: Option<&EdrMetadata>) -> bool {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        crate::with_layer(surface, |layer| apply_edr_metadata_to_layer(layer, metadata))
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        surface
            .as_custom::<MetalSurface>()
            .is_some_and(|s| apply_edr_metadata_to_layer(s.layer(), metadata))
    }
}

/// A surface on a CAMetalLayer as given, or on one filling an AppKit or UIKit view (on the main thread).
pub(super) unsafe fn create(target: wgpu::SurfaceTargetUnsafe) -> DispatchSurface {
    // SAFETY: the caller hands a live layer or view.
    let layer = unsafe {
        match target {
            wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer) => Layer::from_ca_layer(std::ptr::NonNull::new(layer).expect("a CALayer")),
            wgpu::SurfaceTargetUnsafe::RawHandle { raw_window_handle: wgpu::rwh::RawWindowHandle::AppKit(handle), .. } => Layer::from_ns_view(handle.ns_view),
            wgpu::SurfaceTargetUnsafe::RawHandle { raw_window_handle: wgpu::rwh::RawWindowHandle::UiKit(handle), .. } => Layer::from_ui_view(handle.ui_view),
            _ => panic!("RUNE_GPU_BACKEND=metal needs an AppKit or UIKit view or a CALayer"),
        }
    };
    // SAFETY: `into_raw` hands over its retain of a CAMetalLayer.
    let layer = unsafe { Retained::from_raw(layer.into_raw().as_ptr().cast::<CAMetalLayer>()) }.expect("a CAMetalLayer");
    DispatchSurface::custom(MetalSurface { layer, configured: Mutex::new(None) })
}

impl MetalSurface {
    pub(super) fn layer(&self) -> &CAMetalLayer { &self.layer }
}

/// The `NSWindow` (macOS) or `UIWindow` (iOS) hosting `layer`: the first ancestor layer whose
/// delegate answers `window` is the backing view, and its window is returned. Other delegates are
/// skipped.
///
/// Caller must ensure AppKit / UIKit main-thread access when walking a layer hosted by a real
/// `NSView` or `UIView` (production callers go through [`hosting_window_on_main`]).
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(super) fn hosting_window(layer: &CALayer) -> Option<Retained<NSObject>> {
    use objc2::Message;
    let mut current = Some(layer.retain());
    while let Some(layer) = current {
        if let Some(delegate) = layer.delegate()
            && delegate.respondsToSelector(sel!(window))
        {
            // SAFETY: a layer's delegate that answers `window` is its backing NSView / UIView,
            // returning a nullable `NSWindow*` / `UIWindow*`; callers accessing real views gate
            // on `MainThreadMarker`.
            return unsafe { msg_send![&*delegate, window] };
        }
        current = layer.superlayer();
    }
    None
}

/// Main-thread-witnessed wrapper around [`hosting_window`] so AppKit / UIKit callers prove
/// `MainThreadMarker` before messaging a view delegate.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn hosting_window_on_main(
    layer: &CALayer,
    _mtm: objc2::MainThreadMarker,
) -> Option<Retained<NSObject>> {
    hosting_window(layer)
}

/// Reads EDR headroom selectors from a macOS `NSScreen` (or test double). Caller must ensure
/// AppKit main-thread access when passing a real `NSScreen`.
#[cfg(target_os = "macos")]
pub(super) fn read_ns_screen_hdr_info(screen: &NSObject) -> Option<wgpu::DisplayHdrInfo> {
    use objc2_core_foundation::CGFloat;
    if !screen.respondsToSelector(sel!(maximumExtendedDynamicRangeColorComponentValue)) {
        return None;
    }
    // SAFETY: `screen` was verified to respond to `maximumExtendedDynamicRangeColorComponentValue`
    // (macOS 10.11+, returning `CGFloat`), and callers accessing real AppKit screens gate on
    // `MainThreadMarker`.
    let current: CGFloat =
        unsafe { msg_send![screen, maximumExtendedDynamicRangeColorComponentValue] };

    // `maximumPotential...` and `maximumReference...` are macOS 10.15+.
    let (potential, reference) = if objc2::available!(macos = 10.15) {
        let potential = screen
            .respondsToSelector(sel!(maximumPotentialExtendedDynamicRangeColorComponentValue))
            .then(|| {
                // SAFETY: macOS 10.15+ and selector verified above; returns `CGFloat`.
                let v: CGFloat = unsafe {
                    msg_send![screen, maximumPotentialExtendedDynamicRangeColorComponentValue]
                };
                f64::from(v)
            });
        let reference = screen
            .respondsToSelector(sel!(maximumReferenceExtendedDynamicRangeColorComponentValue))
            .then(|| {
                // SAFETY: macOS 10.15+ and selector verified above; returns `CGFloat`.
                let v: CGFloat = unsafe {
                    msg_send![screen, maximumReferenceExtendedDynamicRangeColorComponentValue]
                };
                f64::from(v)
            });
        (potential, reference)
    } else {
        (None, None)
    };

    Some(crate::surface_hdr::display_hdr_info_from_headroom(
        f64::from(current),
        potential,
        reference,
    ))
}

#[cfg(target_os = "macos")]
fn display_hdr_info_for_layer(layer: &CALayer) -> Option<wgpu::DisplayHdrInfo> {
    // `NSWindow` and `NSScreen` are main-thread-only; off-thread access is UB.
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        static WARN_ONCE: std::sync::Once = std::sync::Once::new();
        WARN_ONCE.call_once(|| {
            eprintln!(
                "rune: MetalSurface::display_hdr_info() was called off the main thread ({:?}); returning empty DisplayHdrInfo.",
                std::thread::current().id(),
            );
        });
        return None;
    };
    let screen: Retained<NSObject> = autoreleasepool(|_| {
        let window = hosting_window_on_main(layer, mtm)?;
        if !window.respondsToSelector(sel!(screen)) {
            return None;
        }
        // SAFETY: main-thread gated above and `window` responds to `screen` (`-[NSWindow screen]`,
        // nullable `NSScreen*`).
        unsafe { msg_send![&*window, screen] }
    })?;
    read_ns_screen_hdr_info(&screen)
}

#[cfg(target_os = "ios")]
fn display_hdr_info_for_layer(layer: &CALayer) -> Option<wgpu::DisplayHdrInfo> {
    use objc2_core_foundation::CGFloat;
    // `UIView`, `UIWindow`, `UIWindowScene`, and `UIScreen` are main-thread-only.
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        static WARN_ONCE: std::sync::Once = std::sync::Once::new();
        WARN_ONCE.call_once(|| {
            eprintln!(
                "rune: MetalSurface::display_hdr_info() was called off the main thread ({:?}); returning empty DisplayHdrInfo.",
                std::thread::current().id(),
            );
        });
        return None;
    };
    // `UIScreen.currentEDRHeadroom` and `potentialEDRHeadroom` were introduced in iOS 16.0.
    if !objc2::available!(ios = 16.0) {
        return None;
    }
    let screen: Retained<NSObject> = autoreleasepool(|_| {
        let window = hosting_window_on_main(layer, mtm)?;
        if window.respondsToSelector(sel!(windowScene)) {
            // SAFETY: main-thread gated above; `window` responds to `windowScene`.
            let scene: Option<Retained<NSObject>> = unsafe { msg_send![&*window, windowScene] };
            if let Some(scene) = scene
                && scene.respondsToSelector(sel!(screen))
            {
                // SAFETY: main-thread gated above; `scene` responds to `screen`.
                let scene_screen: Option<Retained<NSObject>> = unsafe { msg_send![&*scene, screen] };
                if scene_screen.is_some() {
                    return scene_screen;
                }
            }
        }
        if !window.respondsToSelector(sel!(screen)) {
            return None;
        }
        // SAFETY: main-thread gated above; `window` responds to `screen`.
        unsafe { msg_send![&*window, screen] }
    })?;
    if !screen.respondsToSelector(sel!(currentEDRHeadroom)) {
        return None;
    }
    // SAFETY: main-thread gated, iOS 16.0+, and selector verified above; returns `CGFloat`.
    let current: CGFloat = unsafe { msg_send![&*screen, currentEDRHeadroom] };
    let potential = screen.respondsToSelector(sel!(potentialEDRHeadroom)).then(|| {
        // SAFETY: main-thread gated, iOS 16.0+, and selector verified above; returns `CGFloat`.
        let v: CGFloat = unsafe { msg_send![&*screen, potentialEDRHeadroom] };
        f64::from(v)
    });
    Some(crate::surface_hdr::display_hdr_info_from_headroom(
        f64::from(current),
        potential,
        None,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn display_hdr_info_for_layer(_: &CALayer) -> Option<wgpu::DisplayHdrInfo> {
    None
}

/// `NSWindowOcclusionStateVisible` (`1 << 1`) in AppKit's `NSWindowOcclusionState` bitmask.
#[cfg(target_os = "macos")]
const NS_WINDOW_OCCLUSION_STATE_VISIBLE: usize = 1 << 1;

/// Returns `true` when an `NSWindowOcclusionState` bitmask lacks the `Visible` bit (`1 << 1`).
#[cfg(target_os = "macos")]
pub(super) const fn is_occlusion_state_occluded(state: usize) -> bool {
    state & NS_WINDOW_OCCLUSION_STATE_VISIBLE == 0
}

/// Reads `-[NSWindow occlusionState]` from a macOS `NSWindow` (or test double). Returns `false`
/// (non-occluded) when the object does not answer `occlusionState`.
///
/// Caller must ensure AppKit main-thread access when passing a real `NSWindow`.
#[cfg(target_os = "macos")]
pub(super) fn read_ns_window_occluded(window: &NSObject) -> bool {
    if !window.respondsToSelector(sel!(occlusionState)) {
        return false;
    }
    // SAFETY: `window` was verified to respond to `occlusionState` (an `NSWindow` property
    // returning `NSWindowOcclusionState`, `NSUInteger` / `usize`), and callers accessing real
    // AppKit windows gate on `MainThreadMarker`.
    let state: usize = unsafe { msg_send![window, occlusionState] };
    is_occlusion_state_occluded(state)
}

/// Whether the window hosting `layer` is fully covered or hidden, where `nextDrawable` would
/// wait out its timeout for a vsync that never comes. On iOS the host stops its display link
/// while the app is in the background, so there is nothing to check.
///
/// AppKit's `-[NSView window]` and `-[NSWindow occlusionState]` are main-thread-only; calling
/// off the main thread skips AppKit and returns `false` (non-occluded) after logging once.
#[cfg(target_os = "macos")]
pub(super) fn occluded(layer: &CALayer) -> bool {
    // `NSView` and `NSWindow` are main-thread-only; off-thread access is UB.
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        static WARN_ONCE: std::sync::Once = std::sync::Once::new();
        WARN_ONCE.call_once(|| {
            eprintln!(
                "rune: MetalSurface::get_current_texture() was called off the main thread ({:?}); skipping AppKit occlusion check.",
                std::thread::current().id(),
            );
        });
        return false;
    };
    autoreleasepool(|_| {
        let Some(window) = hosting_window_on_main(layer, mtm) else {
            return false;
        };
        read_ns_window_occluded(&window)
    })
}

#[cfg(not(target_os = "macos"))]
fn occluded(_: &CALayer) -> bool { false }

impl SurfaceInterface for MetalSurface {
    fn get_capabilities(&self, _: &DispatchAdapter) -> wgpu::SurfaceCapabilities {
        let support = color_space_support();
        let formats = SURFACE_FORMATS.to_vec();
        wgpu::SurfaceCapabilities {
            format_capabilities: formats
                .iter()
                .map(|&format| wgpu::SurfaceFormatCapabilities {
                    format,
                    color_spaces: format_color_spaces(format, support),
                })
                .collect(),
            formats,
            present_modes: vec![wgpu::PresentMode::Fifo, wgpu::PresentMode::Immediate],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque, wgpu::CompositeAlphaMode::PostMultiplied],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        }
    }

    fn display_hdr_info(&self, _: &DispatchAdapter) -> wgpu::DisplayHdrInfo {
        display_hdr_info_for_layer(&self.layer).unwrap_or_default()
    }

    fn configure(&self, device: &DispatchDevice, config: &wgpu::SurfaceConfiguration) {
        let device = device.as_custom::<MetalDevice>().expect("a Metal device");
        if config.format.is_compressed() {
            device.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("compressed texture format {:?} cannot be used as a surface format", config.format),
            );
            return;
        }
        let Some(mtl_format) = try_pixel_format(config.format) else {
            device.shared.report(
                wgpu::ErrorFilter::Validation,
                super::unsupported_message(format_args!("surface format {:?}", config.format)),
            );
            return;
        };
        let action = match validate_color_space(config.format, config.color_space, color_space_support()) {
            Ok(action) => action,
            Err(message) => {
                device.shared.report(wgpu::ErrorFilter::Validation, message);
                return;
            }
        };
        let resolved_tagged = match action {
            ColorSpaceAction::PreserveAuto => None,
            ColorSpaceAction::Tag(key) => match resolve_cg_color_space(key) {
                Some(space) => Some(space),
                None => {
                    device.shared.report(
                        wgpu::ErrorFilter::Validation,
                        format!(
                            "RUNE_GPU_BACKEND=metal: failed to create CoreGraphics surface color space {} for {:?}",
                            key.symbol_name(),
                            config.color_space,
                        ),
                    );
                    return;
                }
            },
        };

        let layer = &self.layer;
        // Preserve the colour space the window gave the layer (`pin_contents_top_left`) for
        // `Auto` configurations: `setPixelFormat` resets `colorspace` to the format's default on
        // macOS, which would otherwise silently re-tag an `Unmanaged` (`nil`) layer on resize.
        // When explicitly tagging the layer (`Srgb`, `DisplayP3`, `Extended*`, `Bt2100*`), save
        // the pre-override `colorspace` so returning to `Auto` restores it cleanly.
        let current_colorspace = layer.colorspace();
        let (target_space, wants_edr) = {
            let mut guard = self.configured.lock();
            let prev_override = guard.as_mut().and_then(|c| c.overridden_auto_colorspace.take());
            let (target, saved) = match resolved_tagged {
                None => (
                    ResolvedColorSpace::Preserve(prev_override.unwrap_or(current_colorspace)),
                    None,
                ),
                Some(space) => (
                    ResolvedColorSpace::Tagged(space),
                    Some(prev_override.unwrap_or(current_colorspace)),
                ),
            };
            *guard = Some(ConfiguredSurface {
                shared: device.shared.clone(),
                format: config.format,
                usage: config.usage,
                overridden_auto_colorspace: saved,
            });
            (target, action.wants_edr())
        };

        layer.setDevice(Some(&device.shared.device));
        layer.setPixelFormat(mtl_format);
        set_wants_edr(layer, wants_edr);
        if !wants_edr {
            clear_edr_metadata_if_present(layer);
        }
        match target_space {
            ResolvedColorSpace::Preserve(saved) => layer.setColorspace(saved.as_deref()),
            ResolvedColorSpace::Tagged(space) => layer.setColorspace(Some(&space)),
        }
        layer.setFramebufferOnly(config.usage == wgpu::TextureUsages::RENDER_ATTACHMENT);
        match config.alpha_mode {
            wgpu::CompositeAlphaMode::Opaque => layer.setOpaque(true),
            wgpu::CompositeAlphaMode::PostMultiplied => layer.setOpaque(false),
            _ => {}
        }
        layer.setMaximumDrawableCount(config.desired_maximum_frame_latency.clamp(1, 2) as usize + 1);
        layer.setDrawableSize(CGSize::new(f64::from(config.width), f64::from(config.height)));
        // iOS layers are always display-synced, and keep the drawable timeout as wgpu-hal does: with
        // no occlusion check, a host that misses a background transition gets a skipped frame
        // rather than a main thread waiting forever.
        #[cfg(target_os = "macos")]
        {
            layer.setAllowsNextDrawableTimeout(false);
            layer.setDisplaySyncEnabled(!matches!(config.present_mode, wgpu::PresentMode::Immediate | wgpu::PresentMode::AutoNoVsync));
        }
    }

    fn get_current_texture(&self) -> (Option<DispatchTexture>, wgpu::SurfaceStatus, DispatchSurfaceOutputDetail) {
        let (shared, format, usage) = match self.configured.lock().as_ref() {
            Some(cfg) => (Some(cfg.shared.clone()), cfg.format, cfg.usage),
            None => (None, wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureUsages::RENDER_ATTACHMENT),
        };
        let none = |status, shared| (None, status, DispatchSurfaceOutputDetail::custom(MetalOutput { drawable: None, transaction: false, shared }));
        if occluded(&self.layer) { return none(wgpu::SurfaceStatus::Occluded, shared) }
        if let Some(shared) = &shared {
            // Drop completed `CAMetalDrawable`s before asking the layer for a new one.
            shared.reap();
            shared.pace();
        }
        let Some((drawable, raw_texture)) = autoreleasepool(|_| {
            let drawable = self.layer.nextDrawable()?;
            let texture = drawable.texture();
            Some((drawable, texture))
        }) else {
            return none(wgpu::SurfaceStatus::Timeout, shared);
        };
        let texture = MetalTexture { raw: Arc::new(TextureRaw::drawable(raw_texture, format, usage)), shared: None };
        let output = MetalOutput { drawable: Some(drawable), transaction: self.layer.presentsWithTransaction(), shared };
        (Some(DispatchTexture::custom(texture)), wgpu::SurfaceStatus::Good, DispatchSurfaceOutputDetail::custom(output))
    }
}

impl SurfaceOutputDetailInterface for MetalOutput {
    fn texture_discard(&self) {
        if let Some(shared) = &self.shared { shared.flush(); }
    }
    fn texture_release(&self) {}
}
