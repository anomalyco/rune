//! The CAMetalLayer a surface presents into, and its drawables. The layer comes from
//! raw-window-metal as wgpu-hal's does: a sublayer of the view's layer that follows the view's
//! bounds and the screen's scale as they change.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2::runtime::NSObject;
use objc2::runtime::{AnyClass, NSObjectProtocol};
use objc2::sel;
use objc2_core_foundation::{CFRetained, CFString, CGSize};
use objc2_core_graphics::CGColorSpace;
use objc2_foundation::NSData;
use objc2_quartz_core::{CAEDRMetadata, CALayer, CAMetalDrawable, CAMetalLayer};
use parking_lot::Mutex;
use raw_window_metal::Layer;
use wgpu::custom::*;

use crate::surface_hdr::{
    CgColorSpaceKey, ColorSpaceAction, ColorSpaceSupport, EdrMetadata, SURFACE_FORMATS,
    format_color_spaces, validate_color_space,
};

use super::format::try_pixel_format;
use super::resource::{MetalTexture, TextureRaw};
use super::submit::{IN_FLIGHT, PaceWake};
use super::{MetalDevice, Obj, Shared, send_sync};

/// Monotonic surface identifier for per-surface in-flight pacing and completion wakes.
static NEXT_SURFACE_ID: AtomicU64 = AtomicU64::new(1);

const TIMEOUT_NONE: u8 = 0;
const TIMEOUT_SLOT_BUSY: u8 = 1;
const TIMEOUT_NEXT_DRAWABLE_NIL: u8 = 2;

struct ConfiguredSurface {
    shared: Arc<Shared>,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    /// Maximum in-flight GPU frames for this surface (`1` for 2-drawable double buffering, `2`
    /// for 3-drawable triple buffering), matching `CAMetalLayer.maximumDrawableCount - 1`.
    max_in_flight: usize,
    /// When `configure` explicitly tags the layer (`Srgb`, `DisplayP3`, `Extended*`, `Bt2100*`),
    /// keeps the layer's pre-override `colorspace` (`Some(cs)` or `None` for unmanaged) so a later
    /// `SurfaceColorSpace::Auto` reconfigure restores it instead of leaving an HDR tag behind.
    overridden_auto_colorspace: Option<Option<Retained<CGColorSpace>>>,
}

impl std::fmt::Debug for ConfiguredSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfiguredSurface")
            .field("format", &self.format)
            .field("max_in_flight", &self.max_in_flight)
            .field("has_overridden_colorspace", &self.overridden_auto_colorspace.is_some())
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct MetalSurface {
    id: u64,
    layer: Retained<CAMetalLayer>,
    configured: Mutex<Option<ConfiguredSurface>>,
    pace_wake: Mutex<Option<PaceWake>>,
    last_timeout: AtomicU8,
    wake_armed: AtomicBool,
}

impl Drop for MetalSurface {
    fn drop(&mut self) {
        *self.pace_wake.get_mut() = None;
        self.last_timeout.store(TIMEOUT_NONE, Ordering::Relaxed);
        self.wake_armed.store(false, Ordering::Relaxed);
        if let Some(cfg) = self.configured.get_mut().take() {
            cfg.shared.cancel_pace_wake(self.id);
        }
    }
}

#[derive(Debug)]
pub(crate) struct MetalOutput {
    pub(super) drawable: Option<Obj<dyn CAMetalDrawable>>,
    /// The layer's `presentsWithTransaction` when the drawable was acquired.
    pub(super) transaction: bool,
    pub(super) surface_id: u64,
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

fn set_wants_edr(layer: &CAMetalLayer, wants_edr: bool) {
    if objc2::available!(macos = 10.11, ios = 16.0, tvos = 16.0, visionos = 1.0)
        && layer.respondsToSelector(sel!(wantsExtendedDynamicRangeContent))
        && layer.respondsToSelector(sel!(setWantsExtendedDynamicRangeContent:))
        && layer.wantsExtendedDynamicRangeContent() != wants_edr
    {
        layer.setWantsExtendedDynamicRangeContent(wants_edr);
    }
}

fn clear_edr_metadata_if_present(layer: &CAMetalLayer) {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return;
    }
    if layer.respondsToSelector(sel!(EDRMetadata))
        && layer.respondsToSelector(sel!(setEDRMetadata:))
    {
        autoreleasepool(|_| {
            if layer.EDRMetadata().is_some() {
                layer.setEDRMetadata(None);
            }
        });
    }
}

/// Returns the live `CAEDRMetadata` class when the OS version, runtime class table, and
/// `CAEDRMetadata.isAvailable` all report support.
///
/// Gating on `available!` and `AnyClass::get` before calling typed `CAEDRMetadata::*` methods
/// avoids panicking inside `objc2`'s dynamic class lookup on older deployment targets (for
/// example iOS 15, below `CAEDRMetadata`'s iOS 16.0 introduction).
fn available_ca_edr_metadata_class() -> Option<&'static AnyClass> {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return None;
    }
    let cls = AnyClass::get(c"CAEDRMetadata")?;
    (cls.metaclass().responds_to(sel!(isAvailable)) && CAEDRMetadata::isAvailable()).then_some(cls)
}

/// Whether Core Animation reports `CAEDRMetadata.isAvailable == true` on this OS and device.
pub(super) fn edr_metadata_available() -> bool {
    available_ca_edr_metadata_class().is_some()
}

fn build_ca_edr_metadata(metadata: &EdrMetadata) -> Option<Retained<CAEDRMetadata>> {
    if !metadata.is_valid() {
        return None;
    }
    let metaclass = available_ca_edr_metadata_class()?.metaclass();
    match metadata {
        EdrMetadata::Hdr10 {
            min_nits,
            max_nits,
            optical_output_scale,
        } => {
            let selector = sel!(HDR10MetadataWithMinLuminance:maxLuminance:opticalOutputScale:);
            if !metaclass.responds_to(selector) {
                return None;
            }
            Some(
                CAEDRMetadata::HDR10MetadataWithMinLuminance_maxLuminance_opticalOutputScale(
                    *min_nits,
                    *max_nits,
                    *optical_output_scale,
                ),
            )
        }
        EdrMetadata::Hdr10Raw {
            display_info,
            content_info,
            optical_output_scale,
        } => {
            let selector = sel!(HDR10MetadataWithDisplayInfo:contentInfo:opticalOutputScale:);
            if !metaclass.responds_to(selector) {
                return None;
            }
            let display_data = display_info.as_deref().map(NSData::with_bytes);
            let content_data = content_info.as_deref().map(NSData::with_bytes);
            Some(
                CAEDRMetadata::HDR10MetadataWithDisplayInfo_contentInfo_opticalOutputScale(
                    display_data.as_deref(),
                    content_data.as_deref(),
                    *optical_output_scale,
                ),
            )
        }
        EdrMetadata::Hlg => {
            if !metaclass.responds_to(sel!(HLGMetadata)) {
                return None;
            }
            Some(CAEDRMetadata::HLGMetadata())
        }
        EdrMetadata::HlgWithAmbientViewingEnvironment(bytes) => {
            let selector = sel!(HLGMetadataWithAmbientViewingEnvironment:);
            if !objc2::available!(macos = 14.0, ios = 17.0, tvos = 17.0, visionos = 1.0)
                || !metaclass.responds_to(selector)
            {
                return None;
            }
            let data = NSData::with_bytes(bytes);
            Some(CAEDRMetadata::HLGMetadataWithAmbientViewingEnvironment(
                &data,
            ))
        }
    }
}

fn apply_edr_metadata_to_layer(layer: &CAMetalLayer, metadata: Option<&EdrMetadata>) -> bool {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return false;
    }
    if !layer.respondsToSelector(sel!(setEDRMetadata:)) {
        return false;
    }
    autoreleasepool(|_| match metadata {
        None => {
            layer.setEDRMetadata(None);
            true
        }
        Some(meta) => {
            let Some(ca_meta) = build_ca_edr_metadata(meta) else {
                return false;
            };
            layer.setEDRMetadata(Some(&ca_meta));
            true
        }
    })
}

/// Attaches or clears `CAMetalLayer.EDRMetadata` on `surface` (works on both Rune's native Metal
/// backend and wgpu's Metal backend).
pub(super) fn set_edr_metadata(surface: &wgpu::Surface<'_>, metadata: Option<&EdrMetadata>) -> bool {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        crate::with_layer(surface, |layer| {
            layer
                .downcast_ref::<CAMetalLayer>()
                .is_some_and(|metal_layer| apply_edr_metadata_to_layer(metal_layer, metadata))
        })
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
///
/// # Safety
///
/// `target` must hold a valid, non-null, live `CALayer`, AppKit `NSView`, or UIKit `UIView`
/// handle for the duration of this call; AppKit and UIKit view targets must be created on the
/// main thread.
pub(super) unsafe fn create(target: wgpu::SurfaceTargetUnsafe) -> DispatchSurface {
    // SAFETY: caller guarantees `target` holds a live layer or view (on the main thread for AppKit/UIKit views).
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
    let id = NEXT_SURFACE_ID.fetch_add(1, Ordering::Relaxed);
    DispatchSurface::custom(MetalSurface {
        id,
        layer,
        configured: Mutex::new(None),
        pace_wake: Mutex::new(None),
        last_timeout: AtomicU8::new(TIMEOUT_NONE),
        wake_armed: AtomicBool::new(false),
    })
}

impl MetalSurface {
    pub(super) fn layer(&self) -> &CAMetalLayer { &self.layer }

    pub(super) fn set_pace_wake(&self, wake: Option<PaceWake>) {
        *self.pace_wake.lock() = wake;
        let shared = self.configured.lock().as_ref().map(|c| c.shared.clone());
        self.wake_armed.store(false, Ordering::Release);
        if let Some(shared) = shared {
            shared.cancel_pace_wake(self.id);
        }
    }

    pub(super) fn take_last_timeout_reason(&self) -> Option<crate::MetalTimeoutReason> {
        match self.last_timeout.swap(TIMEOUT_NONE, Ordering::AcqRel) {
            TIMEOUT_SLOT_BUSY => Some(crate::MetalTimeoutReason::SlotBusy),
            TIMEOUT_NEXT_DRAWABLE_NIL => Some(crate::MetalTimeoutReason::NextDrawableNil),
            _ => None,
        }
    }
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
        let max_in_flight = config.desired_maximum_frame_latency.clamp(1, 2) as usize;
        let current_colorspace = layer.colorspace();
        let (target_space, wants_edr, prev_shared) = {
            let mut guard = self.configured.lock();
            let prev_shared = guard.as_ref().map(|c| c.shared.clone());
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
                max_in_flight,
                overridden_auto_colorspace: saved,
            });
            (target, action.wants_edr(), prev_shared)
        };
        self.last_timeout.store(TIMEOUT_NONE, Ordering::Relaxed);
        self.wake_armed.store(false, Ordering::Release);
        if let Some(prev) = prev_shared {
            prev.cancel_pace_wake(self.id);
        }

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
        layer.setMaximumDrawableCount(max_in_flight + 1);
        layer.setDrawableSize(CGSize::new(f64::from(config.width), f64::from(config.height)));
        // Allow `nextDrawable()` to time out cleanly into `SurfaceStatus::Timeout` instead of
        // blocking the AppKit main thread indefinitely if WindowServer holds all drawables.
        #[cfg(target_os = "macos")]
        {
            layer.setAllowsNextDrawableTimeout(true);
            layer.setDisplaySyncEnabled(!matches!(config.present_mode, wgpu::PresentMode::Immediate | wgpu::PresentMode::AutoNoVsync));
        }
    }

    fn get_current_texture(&self) -> (Option<DispatchTexture>, wgpu::SurfaceStatus, DispatchSurfaceOutputDetail) {
        self.last_timeout.store(TIMEOUT_NONE, Ordering::Relaxed);
        let (shared, format, usage, max_in_flight) = match self.configured.lock().as_ref() {
            Some(cfg) => (Some(cfg.shared.clone()), cfg.format, cfg.usage, cfg.max_in_flight),
            None => (None, wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureUsages::RENDER_ATTACHMENT, IN_FLIGHT),
        };
        let surface_id = self.id;
        let none = |status, shared| {
            (None, status, DispatchSurfaceOutputDetail::custom(MetalOutput { drawable: None, transaction: false, surface_id, shared }))
        };
        if occluded(&self.layer) { return none(wgpu::SurfaceStatus::Occluded, shared) }
        let transaction = self.layer.presentsWithTransaction();
        if let Some(shared) = &shared {
            // Drop completed `CAMetalDrawable`s before asking the layer for a new one.
            shared.reap();
            if transaction {
                // Synchronous Core Animation transaction (`presentsWithTransaction = YES`: live
                // resize, native materials, first frame, DotCycle handoff): wait for an in-flight
                // frame to retire so the transaction acquires its drawable in order.
                shared.pace_surface(surface_id, max_in_flight);
            } else if let Err(target) = shared.try_pace_surface(surface_id, max_in_flight) {
                // Non-transactional frame: yield immediately as `Timeout` instead of stalling the
                // AppKit main thread, while retiring the oldest in-flight frame and waking off-thread.
                self.last_timeout.store(TIMEOUT_SLOT_BUSY, Ordering::Release);
                let wake = self.pace_wake.lock().as_ref().map(PaceWake::arm);
                self.wake_armed.store(true, Ordering::Release);
                shared.arm_pace_wake(surface_id, target, wake);
                return none(wgpu::SurfaceStatus::Timeout, Some(shared.clone()));
            }
        }
        let Some((drawable, raw_texture)) = autoreleasepool(|_| {
            let drawable = self.layer.nextDrawable()?;
            let texture = drawable.texture();
            Some((drawable, texture))
        }) else {
            self.last_timeout.store(TIMEOUT_NEXT_DRAWABLE_NIL, Ordering::Release);
            if !transaction
                && let Some(shared) = &shared
                && let Some(target) = shared.oldest_in_flight_surface(surface_id)
            {
                let wake = self.pace_wake.lock().as_ref().map(PaceWake::arm);
                self.wake_armed.store(true, Ordering::Release);
                shared.arm_pace_wake(surface_id, target, wake);
            }
            return none(wgpu::SurfaceStatus::Timeout, shared);
        };
        if self.wake_armed.swap(false, Ordering::AcqRel)
            && let Some(shared) = &shared
        {
            shared.cancel_pace_wake(surface_id);
        }
        let texture = MetalTexture { raw: Arc::new(TextureRaw::drawable(raw_texture, format, usage)), shared: None };
        let output = MetalOutput { drawable: Some(drawable), transaction: self.layer.presentsWithTransaction(), surface_id, shared };
        (Some(DispatchTexture::custom(texture)), wgpu::SurfaceStatus::Good, DispatchSurfaceOutputDetail::custom(output))
    }
}

impl SurfaceOutputDetailInterface for MetalOutput {
    fn texture_discard(&self) {
        if let Some(shared) = &self.shared { shared.flush(); }
    }
    fn texture_release(&self) {}
}
