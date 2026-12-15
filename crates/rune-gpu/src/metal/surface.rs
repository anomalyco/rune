//! The CAMetalLayer a surface presents into, and its drawables. When the view's root layer is not
//! already a `CAMetalLayer`, `raw_layer` attaches a KVO-synchronized sublayer that follows the
//! view's bounds and the screen's scale as they change.

#![allow(unsafe_code)]

mod edr;
mod hosting;
pub(super) mod raw_layer;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use objc2::rc::{Retained, autoreleasepool};
use objc2_core_foundation::{CFRetained, CGSize};
use objc2_core_graphics::CGColorSpace;
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use rune_core::sync::Mutex;
use wgpu::custom::*;

use crate::surface_hdr::{
    ColorSpaceAction, SURFACE_FORMATS, format_color_spaces, resolve_compact_wide_color,
    validate_color_space,
};

use super::format::{compact_pixel_format, try_pixel_format};
use super::resource::{MetalTexture, TextureRaw};
use super::submit::{IN_FLIGHT, PaceWake};
use super::{MetalDevice, Obj, Shared, send_sync};

pub(super) use self::edr::{edr_metadata_available, set_edr_metadata};
#[cfg(target_os = "macos")]
use hosting::CachedWindow;
#[cfg(all(test, target_os = "macos"))]
use hosting::NS_WINDOW_OCCLUSION_STATE_VISIBLE;
#[cfg(all(test, target_os = "macos"))]
pub(super) use hosting::{
    hosting_window, is_occlusion_state_occluded, occluded, read_ns_screen_hdr_info,
    read_ns_window_occluded,
};

/// Monotonic surface identifier for per-surface in-flight pacing and completion wakes.
static NEXT_SURFACE_ID: AtomicU64 = AtomicU64::new(1);

const TIMEOUT_NONE: u8 = 0;
const TIMEOUT_SLOT_BUSY: u8 = 1;
const TIMEOUT_NEXT_DRAWABLE_NIL: u8 = 2;

struct ConfiguredSurface {
    shared: Arc<Shared>,
    format: wgpu::TextureFormat,
    compact: Option<crate::CompactWideColorFormat>,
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
    /// Serializes `configure`, `set_frame_latency`, and `get_current_texture` so `max_in_flight`,
    /// `CAMetalLayer.maximumDrawableCount`, and `nextDrawable()` + `acquired_drawables` stay
    /// mutually consistent.
    layer_lock: Mutex<()>,
    configured: Mutex<Option<ConfiguredSurface>>,
    /// Number of currently checked-out (`get_current_texture`) drawables whose `MetalOutput` has
    /// not yet been presented (and dropped after `Shared::frames` records the submission) or
    /// discarded.
    acquired_drawables: Arc<AtomicUsize>,
    pace_wake: Mutex<Option<PaceWake>>,
    #[cfg(target_os = "macos")]
    window_cache: Mutex<Option<CachedWindow>>,
    last_timeout: AtomicU8,
    wake_armed: AtomicBool,
    compact_wide_color: AtomicBool,
    /// Set when `configure` deferred mutating `CAMetalLayer` (device loss or pending external
    /// `MTLEvent` wait) so `get_current_texture` returns `Outdated` instead of `Good` with stale
    /// dimensions or format until reconfiguration succeeds.
    needs_reconfigure: AtomicBool,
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
        self.needs_reconfigure.store(false, Ordering::Relaxed);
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
    /// Surface's checked-out drawable counter, decremented on drop after `drawable` is released
    /// (and, on present, after `MetalQueue::present` has pushed the submission to `Shared::frames`).
    acquired_drawables: Option<Arc<AtomicUsize>>,
}

impl Drop for MetalOutput {
    fn drop(&mut self) {
        // Release the `CAMetalDrawable` ref before decrementing `acquired_drawables` so a
        // concurrent `set_frame_latency(1)` observing `0` never races with a held drawable.
        let _ = self.drawable.take();
        if let Some(acquired) = self.acquired_drawables.take() {
            acquired.fetch_sub(1, Ordering::AcqRel);
        }
    }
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
/// Wraps a non-null `CALayer` / `CAMetalLayer` pointer into a retained `CAMetalLayer`.
///
/// # Safety
/// `ptr` must be a live `CALayer` / `CAMetalLayer` pointer.
pub(super) unsafe fn from_ca_layer_direct(ptr: std::ptr::NonNull<std::ffi::c_void>) -> Retained<CAMetalLayer> {
    // SAFETY: caller upholds live `CALayer` / `CAMetalLayer` pointer invariant.
    unsafe { raw_layer::from_ca_layer(ptr) }
}

pub(super) fn from_layer_direct(layer: Retained<CAMetalLayer>) -> MetalSurface {
    let id = NEXT_SURFACE_ID.fetch_add(1, Ordering::Relaxed);
    MetalSurface {
        id,
        layer,
        layer_lock: Mutex::new(()),
        configured: Mutex::new(None),
        acquired_drawables: Arc::new(AtomicUsize::new(0)),
        pace_wake: Mutex::new(None),
        #[cfg(target_os = "macos")]
        window_cache: Mutex::new(None),
        last_timeout: AtomicU8::new(TIMEOUT_NONE),
        wake_armed: AtomicBool::new(false),
        compact_wide_color: AtomicBool::new(false),
        needs_reconfigure: AtomicBool::new(false),
    }
}

pub(super) fn capabilities_direct() -> wgpu::SurfaceCapabilities {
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
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
    }
}

pub(super) fn display_hdr_info_direct(layer: &CAMetalLayer) -> wgpu::DisplayHdrInfo {
    hosting::display_hdr_info_for_layer(layer).unwrap_or_default()
}

#[cfg_attr(not(wgpu_backend), allow(dead_code))]
fn from_metal_layer(layer: Retained<CAMetalLayer>) -> DispatchSurface {
    DispatchSurface::custom(from_layer_direct(layer))
}

#[cfg_attr(not(wgpu_backend), allow(dead_code))]
pub(super) unsafe fn create(target: wgpu::SurfaceTargetUnsafe) -> DispatchSurface {
    // SAFETY: caller guarantees `target` holds a live layer or view (on the main thread for AppKit/UIKit views).
    let layer = unsafe {
        match target {
            #[cfg(feature = "wgpu-metal-fallback")]
            wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer) => raw_layer::from_ca_layer(std::ptr::NonNull::new(layer).expect("a CALayer")),
            wgpu::SurfaceTargetUnsafe::RawHandle { raw_window_handle: wgpu::rwh::RawWindowHandle::AppKit(handle), .. } => raw_layer::from_ns_view(handle.ns_view),
            wgpu::SurfaceTargetUnsafe::RawHandle { raw_window_handle: wgpu::rwh::RawWindowHandle::UiKit(handle), .. } => raw_layer::from_ui_view(handle.ui_view),
            _ => panic!("RUNE_GPU_BACKEND=metal needs an AppKit or UIKit view or a CALayer"),
        }
    };
    from_metal_layer(layer)
}

/// One-shot `InstanceInterface` wrapper used by [`create_surface_from_layer`] to construct a
/// `wgpu::Surface<'static>` directly from a `CALayer` pointer without `wgpu/metal`'s
/// `SurfaceTargetUnsafe::CoreAnimationLayer` variant.
#[cfg_attr(not(wgpu_backend), allow(dead_code))]
struct CaLayerSurfaceFactory(std::ptr::NonNull<std::ffi::c_void>);
send_sync!(CaLayerSurfaceFactory);
super::shader::debug_stub!(CaLayerSurfaceFactory);

impl InstanceInterface for CaLayerSurfaceFactory {
    fn new(_: wgpu::InstanceDescriptor) -> Self {
        unreachable!("CaLayerSurfaceFactory is only constructed directly")
    }
    unsafe fn create_surface(&self, _: wgpu::SurfaceTargetUnsafe) -> Result<DispatchSurface, wgpu::CreateSurfaceError> {
        // SAFETY: `create_surface_from_layer` requires caller to pass a live `CALayer` pointer.
        Ok(from_metal_layer(unsafe { raw_layer::from_ca_layer(self.0) }))
    }
    fn request_adapter(&self, _: &wgpu::RequestAdapterOptions<'_, '_>) -> std::pin::Pin<Box<dyn RequestAdapterFuture>> {
        unreachable!("CaLayerSurfaceFactory only creates surfaces")
    }
    fn poll_all_devices(&self, _: bool) -> bool { true }
    fn wgsl_language_features(&self) -> wgpu::WgslLanguageFeatures { wgpu::WgslLanguageFeatures::empty() }
    fn enumerate_adapters(&self, _: wgpu::Backends) -> std::pin::Pin<Box<dyn EnumerateAdapterFuture>> {
        unreachable!("CaLayerSurfaceFactory only creates surfaces")
    }
}

/// Creates a native Metal `wgpu::Surface<'static>` directly from a non-null `CALayer` /
/// `CAMetalLayer` pointer without requiring `wgpu/metal`.
///
/// # Safety
///
/// `layer` must be a valid, live `CALayer` / `CAMetalLayer` pointer that outlives the returned
/// surface.
#[cfg_attr(not(wgpu_backend), allow(dead_code))]
pub(crate) unsafe fn create_surface_from_layer(layer: *mut std::ffi::c_void) -> Result<wgpu::Surface<'static>, String> {
    let Some(ptr) = std::ptr::NonNull::new(layer) else {
        return Err("null CAMetalLayer pointer".into());
    };
    let factory = wgpu::Instance::from_custom(CaLayerSurfaceFactory(ptr));
    let dummy = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: None,
        raw_window_handle: wgpu::rwh::RawWindowHandle::AppKit(wgpu::rwh::AppKitWindowHandle::new(ptr)),
    };
    // SAFETY: `CaLayerSurfaceFactory::create_surface` ignores `dummy` and forwards `ptr` to
    // `raw_layer::from_ca_layer`, which the caller guarantees is a valid live `CALayer`.
    unsafe { factory.create_surface_unsafe(dummy) }.map_err(|e| format!("create_surface_unsafe: {e}"))
}

impl MetalSurface {
    pub(super) fn layer(&self) -> &CAMetalLayer { &self.layer }

    pub(super) fn set_compact_wide_color(&self, compact: bool) {
        self.compact_wide_color.store(compact, Ordering::Release);
    }

    pub(super) fn active_compact_wide_color(&self) -> Option<crate::CompactWideColorFormat> {
        self.configured.lock().as_ref().and_then(|c| c.compact)
    }

    /// Updates `max_in_flight` (`1` for 2 drawables, `2` for 3 drawables) and
    /// `CAMetalLayer.maximumDrawableCount` atomically under `layer_lock` without running a full
    /// `Surface::configure`.
    ///
    /// Raising `1 -> 2` applies immediately so active motion unlocks 3 drawables without blocking
    /// or resetting swap-chain state. Lowering `2 -> 1` requires both `acquired_drawables == 0`
    /// and zero presented in-flight GPU frames (after reaping completed submissions) so
    /// `CAMetalLayer.setMaximumDrawableCount:` never runs while a drawable is checked out or in
    /// flight.
    pub(super) fn set_frame_latency(&self, max_in_flight: u32) -> bool {
        let clamped = max_in_flight.clamp(1, 2) as usize;
        let _layer_guard = self.layer_lock.lock();
        if self.needs_reconfigure.load(Ordering::Acquire) {
            return false;
        }
        let (shared, prev) = {
            let guard = self.configured.lock();
            let Some(cfg) = guard.as_ref() else {
                return false;
            };
            (cfg.shared.clone(), cfg.max_in_flight)
        };
        if clamped == prev {
            return true;
        }
        if clamped < prev {
            if self.acquired_drawables.load(Ordering::Acquire) != 0 {
                return false;
            }
            shared.reap();
            if shared.oldest_in_flight_surface(self.id).is_some()
                || self.acquired_drawables.load(Ordering::Acquire) != 0
            {
                return false;
            }
        }
        {
            let mut guard = self.configured.lock();
            let Some(cfg) = guard.as_mut() else {
                return false;
            };
            cfg.max_in_flight = clamped;
        }
        self.layer.setMaximumDrawableCount(clamped + 1);
        true
    }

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
}

impl MetalSurface {
    pub(super) fn configure_direct(&self, device: &MetalDevice, config: &wgpu::SurfaceConfiguration) {
        if config.format.is_compressed() {
            device.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("compressed texture format {:?} cannot be used as a surface format", config.format),
            );
            return;
        }
        let Some(mut mtl_format) = try_pixel_format(config.format) else {
            device.shared.report(
                wgpu::ErrorFilter::Validation,
                super::unsupported_message(format_args!("surface format {:?}", config.format)),
            );
            return;
        };
        let mut action = match validate_color_space(config.format, config.color_space, edr::color_space_support()) {
            Ok(action) => action,
            Err(message) => {
                device.shared.report(wgpu::ErrorFilter::Validation, message);
                return;
            }
        };
        let compact = resolve_compact_wide_color(
            self.compact_wide_color.load(Ordering::Acquire),
            device.shared.supports_bgr10_xr,
            config.format,
            config.alpha_mode,
            config.color_space,
        );
        if let Some((compact_fmt, cg_key)) = compact {
            mtl_format = compact_pixel_format(compact_fmt);
            action = ColorSpaceAction::Tag(cg_key);
        }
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
        let (prev_shared, prev_configured) = 'configure: {
            let _layer_guard = self.layer_lock.lock();
            if device.shared.is_lost() {
                let prev_shared = self.configured.lock().as_ref().map(|c| c.shared.clone());
                if let Some(p) = &prev_shared {
                    p.cancel_pace_wake(self.id);
                }
                self.needs_reconfigure.store(true, Ordering::Release);
                break 'configure (prev_shared, None);
            }
            let prev_shared = self.configured.lock().as_ref().map(|c| c.shared.clone());
            if let Some(prev) = &prev_shared {
                prev.cancel_pace_wake(self.id);
                match prev.drain_surface(self.id) {
                    super::submit::DrainOutcome::Drained => {}
                    super::submit::DrainOutcome::DeviceLost
                        if !Arc::ptr_eq(prev, &device.shared) => {}
                    super::submit::DrainOutcome::DeviceLost => {
                        let old = self.configured.lock().take();
                        self.needs_reconfigure.store(true, Ordering::Release);
                        break 'configure (prev_shared, old);
                    }
                    super::submit::DrainOutcome::ExternalWait => {
                        self.needs_reconfigure.store(true, Ordering::Release);
                        break 'configure (prev_shared, None);
                    }
                }
            }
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
                    compact: compact.map(|(fmt, _)| fmt),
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
            self.needs_reconfigure.store(false, Ordering::Release);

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
                wgpu::CompositeAlphaMode::Auto | wgpu::CompositeAlphaMode::Opaque => layer.setOpaque(true),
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
            (prev_shared, prev_configured)
        };
        drop(prev_configured);
        drop(prev_shared);
    }

    pub(super) fn get_current_texture_direct(&self) -> (Option<MetalTexture>, wgpu::SurfaceStatus, MetalOutput) {
        self.last_timeout.store(TIMEOUT_NONE, Ordering::Relaxed);
        let surface_id = self.id;
        let none = |status, shared| {
            (
                None,
                status,
                MetalOutput {
                    drawable: None,
                    transaction: false,
                    surface_id,
                    shared,
                    acquired_drawables: None,
                },
            )
        };
        let layer_guard = self.layer_lock.lock();
        if self.needs_reconfigure.load(Ordering::Acquire) {
            drop(layer_guard);
            return none(wgpu::SurfaceStatus::Outdated, None);
        }
        let (shared, format, usage, max_in_flight) = match self.configured.lock().as_ref() {
            Some(cfg) => (Some(cfg.shared.clone()), cfg.format, cfg.usage, cfg.max_in_flight),
            None => (None, wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureUsages::RENDER_ATTACHMENT, IN_FLIGHT),
        };
        if self.is_occluded() {
            drop(layer_guard);
            return none(wgpu::SurfaceStatus::Occluded, shared);
        }
        let transaction = self.layer.presentsWithTransaction();
        if let Some(shared) = &shared {
            // Drop completed `CAMetalDrawable`s before asking the layer for a new one.
            shared.reap();
            if transaction {
                // Synchronous Core Animation transaction (`presentsWithTransaction = YES`: live
                // resize, native materials, first frame, DotCycle handoff): drain any unretired
                // non-transactional frames so an older async present cannot overtake this
                // transaction, and pace in-flight transactional frames in order.
                if let Some(target) = shared.pace_transactional_surface(surface_id, max_in_flight) {
                    drop(layer_guard);
                    self.last_timeout.store(TIMEOUT_SLOT_BUSY, Ordering::Release);
                    self.arm_pace_wake(shared, target);
                    return none(wgpu::SurfaceStatus::Timeout, Some(shared.clone()));
                }
            } else if let Err(target) = shared.try_pace_surface(surface_id, max_in_flight) {
                // Non-transactional frame: yield immediately as `Timeout` instead of stalling the
                // AppKit main thread, while retiring the oldest in-flight frame and waking off-thread.
                drop(layer_guard);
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
            drop(layer_guard);
            self.last_timeout.store(TIMEOUT_NEXT_DRAWABLE_NIL, Ordering::Release);
            if !transaction
                && let Some(shared) = &shared
                && let Some(target) = shared.oldest_in_flight_surface(surface_id)
            {
                self.arm_pace_wake(shared, target);
            }
            return none(wgpu::SurfaceStatus::Timeout, shared);
        };
        self.acquired_drawables.fetch_add(1, Ordering::AcqRel);
        let output_transaction = self.layer.presentsWithTransaction();
        let output = MetalOutput {
            drawable: Some(drawable),
            transaction: output_transaction,
            surface_id,
            shared: shared.clone(),
            acquired_drawables: Some(Arc::clone(&self.acquired_drawables)),
        };
        drop(layer_guard);
        if self.wake_armed.swap(false, Ordering::AcqRel)
            && let Some(shared) = &shared
        {
            shared.cancel_pace_wake(surface_id);
        }
        let raw = match &shared {
            Some(s) => s.pool.make_drawable_texture(raw_texture, format, usage),
            None => Arc::new(TextureRaw::drawable(raw_texture, format, usage)),
        };
        let texture = MetalTexture { raw, shared };
        (Some(texture), wgpu::SurfaceStatus::Good, output)
    }
}

impl SurfaceInterface for MetalSurface {
    fn get_capabilities(&self, _: &DispatchAdapter) -> wgpu::SurfaceCapabilities {
        capabilities_direct()
    }

    fn display_hdr_info(&self, _: &DispatchAdapter) -> wgpu::DisplayHdrInfo {
        display_hdr_info_direct(&self.layer)
    }

    fn configure(&self, device: &DispatchDevice, config: &wgpu::SurfaceConfiguration) {
        let device = device.as_custom::<MetalDevice>().expect("a Metal device");
        self.configure_direct(device, config);
    }

    fn get_current_texture(&self) -> (Option<DispatchTexture>, wgpu::SurfaceStatus, DispatchSurfaceOutputDetail) {
        let (tex, status, output) = self.get_current_texture_direct();
        (tex.map(DispatchTexture::custom), status, DispatchSurfaceOutputDetail::custom(output))
    }
}

impl SurfaceOutputDetailInterface for MetalOutput {
    fn texture_discard(&self) {
        if let Some(shared) = &self.shared { shared.flush(); }
    }
    fn texture_release(&self) {}
}

/// Fast-path update of `max_in_flight` and `CAMetalLayer.maximumDrawableCount` for a
/// configured Rune native Metal surface without running a full `Surface::configure`.
pub fn set_surface_frame_latency(surface: &crate::Surface<'_>, max_in_flight: u32) -> bool {
    #[cfg(direct_metal)]
    {
        surface.raw.set_frame_latency(max_in_flight)
    }
    #[cfg(wgpu_backend)]
    {
        surface
            .as_custom::<MetalSurface>()
            .is_some_and(|metal| metal.set_frame_latency(max_in_flight))
    }
    #[cfg(not(any(direct_metal, wgpu_backend)))]
    {
        let _ = (surface, max_in_flight);
        false
    }
}

#[cfg(all(test, wgpu_backend, target_os = "macos"))]
#[path = "surface_cache_tests.rs"]
mod surface_cache_tests;

#[cfg(all(test, wgpu_backend, target_os = "macos"))]
#[path = "surface_latency_tests.rs"]
mod surface_latency_tests;
