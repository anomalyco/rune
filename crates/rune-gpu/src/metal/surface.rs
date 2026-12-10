//! The CAMetalLayer a surface presents into, and its drawables. The layer comes from
//! raw-window-metal as wgpu-hal's does: a sublayer of the view's layer that follows the view's
//! bounds and the screen's scale as they change.

#![allow(unsafe_code)]

mod edr;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2::msg_send;
#[cfg(target_os = "macos")]
use objc2::rc::Weak;
use objc2::rc::{Retained, autoreleasepool};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2::runtime::{NSObject, NSObjectProtocol};
#[cfg(target_os = "macos")]
use objc2::runtime::ProtocolObject;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2::sel;
use objc2_core_foundation::{CFRetained, CGSize};
use objc2_core_graphics::CGColorSpace;
#[cfg(target_os = "macos")]
use objc2_quartz_core::CALayerDelegate;
use objc2_quartz_core::{CALayer, CAMetalDrawable, CAMetalLayer};
use parking_lot::Mutex;
use raw_window_metal::Layer;
use wgpu::custom::*;

use crate::surface_hdr::{
    ColorSpaceAction, SURFACE_FORMATS, format_color_spaces, validate_color_space,
};

use super::format::try_pixel_format;
use super::resource::{MetalTexture, TextureRaw};
use super::submit::{IN_FLIGHT, PaceWake};
use super::{MetalDevice, Obj, Shared, send_sync};

pub(super) use self::edr::{edr_metadata_available, set_edr_metadata};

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

/// Zeroing Objective-C weak references to a shallow (depth 0 or depth 1) hosting delegate and
/// `NSWindow` for a macOS `MetalSurface`. Steady-state `get_current_texture` calls validate
/// superlayer, delegate, and window identity directly without `respondsToSelector:` or ancestor
/// walks while immediately detecting reparenting, delegate swaps, view-to-window moves, and frees.
#[cfg(target_os = "macos")]
struct CachedWindow {
    /// `None` for a detached depth-0 host directly on `MetalSurface::layer`; `Some` when `layer`
    /// has no delegate and the hosting delegate sits on `layer.superlayer()` (depth 1).
    superlayer: Option<Weak<CALayer>>,
    delegate: Weak<ProtocolObject<dyn CALayerDelegate>>,
    window: Weak<NSObject>,
    responds_occlusion: bool,
}

#[cfg(target_os = "macos")]
impl std::fmt::Debug for CachedWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedWindow")
            .field("has_superlayer", &self.superlayer.is_some())
            .field("responds_occlusion", &self.responds_occlusion)
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct MetalSurface {
    id: u64,
    layer: Retained<CAMetalLayer>,
    configured: Mutex<Option<ConfiguredSurface>>,
    pace_wake: Mutex<Option<PaceWake>>,
    #[cfg(target_os = "macos")]
    window_cache: Mutex<Option<CachedWindow>>,
    last_timeout: AtomicU8,
    wake_armed: AtomicBool,
}

impl Drop for MetalSurface {
    fn drop(&mut self) {
        *self.pace_wake.get_mut() = None;
        #[cfg(target_os = "macos")]
        {
            *self.window_cache.get_mut() = None;
        }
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

enum ResolvedColorSpace {
    Preserve(Option<Retained<CGColorSpace>>),
    Tagged(CFRetained<CGColorSpace>),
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
        #[cfg(target_os = "macos")]
        window_cache: Mutex::new(None),
        last_timeout: AtomicU8::new(TIMEOUT_NONE),
        wake_armed: AtomicBool::new(false),
    })
}

impl MetalSurface {
    pub(super) fn layer(&self) -> &CAMetalLayer { &self.layer }

    pub(super) fn set_pace_wake(&self, wake: Option<PaceWake>) {
        let prev = std::mem::replace(&mut *self.pace_wake.lock(), wake);
        drop(prev);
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

    fn arm_pace_wake(&self, shared: &Arc<Shared>, target: u64) {
        let wake = self.pace_wake.lock().as_ref().map(PaceWake::arm);
        self.wake_armed.store(true, Ordering::Release);
        shared.arm_pace_wake(self.id, target, wake);
    }

    /// Whether the window hosting this surface's layer is fully covered or hidden, where
    /// `nextDrawable` would wait out its timeout for a vsync that never comes. On iOS the host
    /// stops its display link while the app is in the background, so there is nothing to check.
    #[cfg(target_os = "macos")]
    fn is_occluded(&self) -> bool {
        let Some(_mtm) = occlusion_main_thread() else {
            return false;
        };
        // SAFETY: `_mtm` proves main-thread access for AppKit views and windows.
        unsafe { self.is_occluded_on_main() }
    }

    /// Cached occlusion check running inside a single autorelease pool.
    ///
    /// # Safety
    /// Caller must hold main-thread access for real AppKit views/windows (or thread-safe test doubles).
    #[cfg(target_os = "macos")]
    unsafe fn is_occluded_on_main(&self) -> bool {
        autoreleasepool(|_| {
            let snapshot = {
                let guard = self.window_cache.lock();
                guard.as_ref().map(|c| (c.superlayer.as_ref().map(Weak::load), c.delegate.load(), c.window.load(), c.responds_occlusion))
            };
            if let Some((cached_sl, Some(cached_del), Some(cached_win), responds_occ)) = snapshot {
                let cur_del = match cached_sl {
                    Some(Some(exp_sl)) if self.layer.delegate().is_none() => self
                        .layer
                        .superlayer()
                        .filter(|sl| same_obj(sl, &exp_sl))
                        .and_then(|sl| sl.delegate()),
                    Some(_) => None,
                    None => self.layer.superlayer().is_none().then(|| self.layer.delegate()).flatten(),
                };
                if let Some(cur_del) = cur_del && same_obj(&cur_del, &cached_del) {
                    // SAFETY: `cur_del` matches `cached_del` (`window` selector verified on insert); main-thread gated.
                    let cur_win: Option<Retained<NSObject>> = unsafe { msg_send![&*cur_del, window] };
                    if let Some(cur_win) = cur_win && same_obj(&cur_win, &cached_win) {
                        // SAFETY: `responds_occ` verified on insert; caller holds main-thread access.
                        return responds_occ && unsafe { read_ns_window_occluded_unchecked(&cur_win) };
                    }
                }
            }

            // SAFETY: caller holds main-thread access (or uses thread-safe test doubles).
            let (resolved, next_cache) = unsafe { resolve_hosting_window_for_cache(&self.layer) };
            let prev = std::mem::replace(&mut *self.window_cache.lock(), next_cache);
            drop(prev);
            let Some((window, responds_occ)) = resolved else { return false };
            // SAFETY: `responds_occ` was just verified by `resolve_hosting_window_for_cache`.
            responds_occ && unsafe { read_ns_window_occluded_unchecked(&window) }
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn is_occluded(&self) -> bool { false }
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

/// Returns `MainThreadMarker` on the main thread, or logs once via `warn_once` and returns `None`
/// when called off the main thread.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn require_main_thread(
    warn_once: &std::sync::Once,
    method: &str,
    effect: &str,
) -> Option<objc2::MainThreadMarker> {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        return Some(mtm);
    }
    warn_once.call_once(|| {
        eprintln!(
            "rune: MetalSurface::{method}() was called off the main thread ({:?}); {effect}.",
            std::thread::current().id(),
        );
    });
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
    static WARN_ONCE: std::sync::Once = std::sync::Once::new();
    let mtm = require_main_thread(
        &WARN_ONCE,
        "display_hdr_info",
        "returning empty DisplayHdrInfo",
    )?;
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
    static WARN_ONCE: std::sync::Once = std::sync::Once::new();
    let mtm = require_main_thread(
        &WARN_ONCE,
        "display_hdr_info",
        "returning empty DisplayHdrInfo",
    )?;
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
                let scene_screen: Option<Retained<NSObject>> =
                    unsafe { msg_send![&*scene, screen] };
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

#[cfg(target_os = "macos")]
fn same_obj<T: objc2::Message>(a: &Retained<T>, b: &Retained<T>) -> bool {
    std::ptr::eq(Retained::as_ptr(a), Retained::as_ptr(b))
}

/// Resolves `layer`'s hosting `NSWindow` and `occlusionState` capability, returning a
/// [`CachedWindow`] only for shallow depth-0 (detached `layer`) or depth-1 (`layer.superlayer()`,
/// with no delegate on `layer`) hosts.
///
/// # Safety
/// Caller must hold main-thread access when `layer` is hosted by a real `NSView`/`NSWindow`.
#[cfg(target_os = "macos")]
unsafe fn resolve_hosting_window_for_cache(
    layer: &CALayer,
) -> (Option<(Retained<NSObject>, bool)>, Option<CachedWindow>) {
    let own_delegate = layer.delegate();
    if let Some(delegate) = &own_delegate && delegate.respondsToSelector(sel!(window)) {
        // SAFETY: `delegate` answers `window` and caller holds main-thread access.
        let window: Option<Retained<NSObject>> = unsafe { msg_send![&**delegate, window] };
        let Some(window) = window else { return (None, None) };
        let responds_occlusion = window.respondsToSelector(sel!(occlusionState));
        let cached = layer.superlayer().is_none().then(|| CachedWindow {
            superlayer: None, delegate: Weak::from_retained(delegate), window: Weak::from_retained(&window), responds_occlusion,
        });
        return (Some((window, responds_occlusion)), cached);
    }
    let Some(superlayer) = layer.superlayer() else { return (None, None) };
    if let Some(delegate) = superlayer.delegate() && delegate.respondsToSelector(sel!(window)) {
        // SAFETY: `delegate` answers `window` and caller holds main-thread access.
        let window: Option<Retained<NSObject>> = unsafe { msg_send![&*delegate, window] };
        let Some(window) = window else { return (None, None) };
        let responds_occlusion = window.respondsToSelector(sel!(occlusionState));
        let cached = own_delegate.is_none().then(|| CachedWindow {
            superlayer: Some(Weak::from_retained(&superlayer)), delegate: Weak::from_retained(&delegate),
            window: Weak::from_retained(&window), responds_occlusion,
        });
        return (Some((window, responds_occlusion)), cached);
    }
    let Some(parent) = superlayer.superlayer() else { return (None, None) };
    let Some(window) = hosting_window(&parent) else { return (None, None) };
    let responds_occlusion = window.respondsToSelector(sel!(occlusionState));
    (Some((window, responds_occlusion)), None)
}

/// Reads `-[NSWindow occlusionState]` from a macOS `NSWindow` (or test double) already known
/// to answer `occlusionState`.
///
/// # Safety
///
/// Caller must have verified `window.respondsToSelector(sel!(occlusionState))` and must hold
/// `MainThreadMarker` when `window` is a real AppKit `NSWindow`.
#[cfg(target_os = "macos")]
unsafe fn read_ns_window_occluded_unchecked(window: &NSObject) -> bool {
    // SAFETY: caller verified `window` responds to `occlusionState` (an `NSWindow` property
    // returning `NSWindowOcclusionState`, `NSUInteger` / `usize`) and holds main-thread access.
    let state: usize = unsafe { msg_send![window, occlusionState] };
    is_occlusion_state_occluded(state)
}

/// Reads `-[NSWindow occlusionState]` from a macOS `NSWindow` (or test double). Returns `false`
/// (non-occluded) when the object does not answer `occlusionState`.
///
/// Caller must ensure AppKit main-thread access when passing a real `NSWindow`.
#[cfg(all(test, target_os = "macos"))]
pub(super) fn read_ns_window_occluded(window: &NSObject) -> bool {
    if !window.respondsToSelector(sel!(occlusionState)) {
        return false;
    }
    // SAFETY: `window` was verified to respond to `occlusionState` above, and callers accessing
    // real AppKit windows gate on `MainThreadMarker`.
    unsafe { read_ns_window_occluded_unchecked(window) }
}

/// Shared main-thread witness for AppKit occlusion checks so off-thread calls log once.
#[cfg(target_os = "macos")]
fn occlusion_main_thread() -> Option<objc2::MainThreadMarker> {
    // `NSView` and `NSWindow` are main-thread-only; off-thread access is UB.
    static WARN_ONCE: std::sync::Once = std::sync::Once::new();
    require_main_thread(
        &WARN_ONCE,
        "get_current_texture",
        "skipping AppKit occlusion check",
    )
}

/// Whether the window hosting `layer` is fully covered or hidden, where `nextDrawable` would
/// wait out its timeout for a vsync that never comes.
///
/// AppKit's `-[NSView window]` and `-[NSWindow occlusionState]` are main-thread-only; calling
/// off the main thread skips AppKit and returns `false` (non-occluded) after logging once.
#[cfg(all(test, target_os = "macos"))]
pub(super) fn occluded(layer: &CALayer) -> bool {
    let Some(mtm) = occlusion_main_thread() else {
        return false;
    };
    autoreleasepool(|_| {
        let Some(window) = hosting_window_on_main(layer, mtm) else {
            return false;
        };
        read_ns_window_occluded(&window)
    })
}

impl SurfaceInterface for MetalSurface {
    fn get_capabilities(&self, _: &DispatchAdapter) -> wgpu::SurfaceCapabilities {
        let support = edr::color_space_support();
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
        let action = match validate_color_space(config.format, config.color_space, edr::color_space_support()) {
            Ok(action) => action,
            Err(message) => {
                device.shared.report(wgpu::ErrorFilter::Validation, message);
                return;
            }
        };
        let resolved_tagged = match action {
            ColorSpaceAction::PreserveAuto => None,
            ColorSpaceAction::Tag(key) => match edr::resolve_cg_color_space(key) {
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
        let (target_space, wants_edr, prev_configured) = {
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
            let prev = guard.replace(ConfiguredSurface {
                shared: device.shared.clone(),
                format: config.format,
                usage: config.usage,
                max_in_flight,
                overridden_auto_colorspace: saved,
            });
            (target, action.wants_edr(), prev)
        };
        #[cfg(target_os = "macos")]
        {
            let prev_window = self.window_cache.lock().take();
            drop(prev_window);
        }
        self.last_timeout.store(TIMEOUT_NONE, Ordering::Relaxed);
        self.wake_armed.store(false, Ordering::Release);
        if let Some(prev) = prev_configured {
            prev.shared.cancel_pace_wake(self.id);
            drop(prev);
        }

        layer.setDevice(Some(&device.shared.device));
        layer.setPixelFormat(mtl_format);
        edr::set_wants_edr(layer, wants_edr);
        if !wants_edr {
            edr::clear_edr_metadata_if_present(layer);
        }
        match target_space {
            ResolvedColorSpace::Preserve(saved) => layer.setColorspace(saved.as_deref()),
            ResolvedColorSpace::Tagged(space) => layer.setColorspace(Some(&space)),
        }
        layer.setFramebufferOnly(config.usage == wgpu::TextureUsages::RENDER_ATTACHMENT);
        match config.alpha_mode {
            wgpu::CompositeAlphaMode::Opaque => layer.setOpaque(true),
            wgpu::CompositeAlphaMode::PreMultiplied | wgpu::CompositeAlphaMode::PostMultiplied => layer.setOpaque(false),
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
        if self.is_occluded() { return none(wgpu::SurfaceStatus::Occluded, shared) }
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
                self.arm_pace_wake(shared, target);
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
                self.arm_pace_wake(shared, target);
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

#[cfg(all(test, target_os = "macos"))]
#[path = "surface_cache_tests.rs"]
mod surface_cache_tests;
